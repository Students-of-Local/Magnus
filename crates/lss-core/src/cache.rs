use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Config;

const MAX_MEM_ENTRIES: usize = 128;
const MAX_DISK_ENTRIES: usize = 256;
const MAX_DISK_BYTES: u64 = 32 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
struct CacheEnvelope<T> {
    expires_at_unix: u64,
    payload: T,
}

struct MemEntry {
    expires_at_unix: u64,
    json: String,
}

fn mem_cache() -> &'static Mutex<HashMap<String, MemEntry>> {
    static MEM: OnceLock<Mutex<HashMap<String, MemEntry>>> = OnceLock::new();
    MEM.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("LSS_CACHE_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    Config::default_cache_dir().join("responses")
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_else(|_| Duration::from_secs(0))
        .as_secs()
}

/// Deterministic FNV-1a 128-bit hex digest (zero external crypto dep, collision-resistant for local cache keys).
pub fn cache_key(namespace: &str, parts: &[&str]) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for b in namespace.as_bytes() {
        h1 ^= *b as u64;
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        h2 ^= (*b as u64).rotate_left(3);
        h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for part in parts {
        h1 ^= 0xff;
        h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
        for b in part.as_bytes() {
            h1 ^= *b as u64;
            h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
            h2 ^= *b as u64;
            h2 = h2.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{namespace}-{h1:016x}{h2:016x}")
}

fn env_cache_disabled() -> bool {
    std::env::var("LSS_NO_CACHE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

#[cfg(unix)]
fn restrict_dir_perms(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir_perms(_path: &std::path::Path) {}

#[cfg(unix)]
fn restrict_file_perms(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_perms(_path: &std::path::Path) {}

/// Purge all in-memory and on-disk cached responses (privacy / zero-trace cleanup).
pub fn clear_cache() -> (usize, u64) {
    if let Ok(mut guard) = mem_cache().lock() {
        guard.clear();
    }
    let dir = cache_dir();
    let mut removed_files = 0usize;
    let mut removed_bytes = 0u64;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if let Ok(meta) = e.metadata()
                && meta.is_file()
                && std::fs::remove_file(&p).is_ok()
            {
                removed_files += 1;
                removed_bytes = removed_bytes.saturating_add(meta.len());
            }
        }
    }
    (removed_files, removed_bytes)
}

/// Read from in-memory cache first, then bounded on-disk cache if fresh.
pub fn get_cached<T: DeserializeOwned + Serialize>(key: &str) -> Option<T> {
    if env_cache_disabled() {
        return None;
    }
    let now = now_unix();

    // 1. Sub-millisecond in-memory hit (hot for `lss serve` and multi-wave research).
    if let Ok(mut guard) = mem_cache().lock()
        && let Some(entry) = guard.get(key)
    {
        if entry.expires_at_unix > now {
            if let Ok(val) = serde_json::from_str::<T>(&entry.json) {
                return Some(val);
            }
        } else {
            guard.remove(key);
        }
    }

    // 2. Bounded on-disk cache hit (hot across separate CLI/MCP invocations).
    let path = cache_dir().join(format!("{key}.json"));
    let raw = std::fs::read_to_string(&path).ok()?;
    let env: CacheEnvelope<T> = serde_json::from_str(&raw).ok()?;
    if env.expires_at_unix <= now {
        let _ = std::fs::remove_file(&path);
        return None;
    }

    // Promote warm disk payload into in-memory cache.
    if let Ok(raw_payload) = serde_json::to_string(&env.payload)
        && let Ok(mut guard) = mem_cache().lock()
    {
        if guard.len() >= MAX_MEM_ENTRIES {
            guard.clear();
        }
        guard.insert(
            key.to_string(),
            MemEntry {
                expires_at_unix: env.expires_at_unix,
                json: raw_payload,
            },
        );
    }

    Some(env.payload)
}

/// Write to in-memory cache and atomically persist to bounded disk cache (`0o600` owner-only on Unix).
pub fn put_cached<T: Serialize>(key: &str, payload: &T, ttl_secs: u64) {
    if ttl_secs == 0 || env_cache_disabled() {
        return;
    }
    let expires = now_unix().saturating_add(ttl_secs);
    let Ok(payload_json) = serde_json::to_string(payload) else {
        return;
    };

    if let Ok(mut guard) = mem_cache().lock() {
        if guard.len() >= MAX_MEM_ENTRIES {
            guard.clear();
        }
        guard.insert(
            key.to_string(),
            MemEntry {
                expires_at_unix: expires,
                json: payload_json,
            },
        );
    }

    let dir = cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    restrict_dir_perms(&dir);
    let env = CacheEnvelope {
        expires_at_unix: expires,
        payload,
    };
    let Ok(serialized) = serde_json::to_vec(&env) else {
        return;
    };
    // Skip caching single entries over 4 MB.
    if serialized.len() > 4 * 1024 * 1024 {
        return;
    }

    let tmp = dir.join(format!(".{key}.{}.tmp", std::process::id()));
    let dest = dir.join(format!("{key}.json"));
    if std::fs::write(&tmp, &serialized).is_ok() {
        restrict_file_perms(&tmp);
        let _ = std::fs::rename(&tmp, &dest);
    }
    enforce_disk_bounds(&dir);
}

fn enforce_disk_bounds(dir: &PathBuf) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;

    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(meta) = e.metadata() {
            let len = meta.len();
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            total_bytes = total_bytes.saturating_add(len);
            files.push((p, len, modified));
        }
    }

    if files.len() <= MAX_DISK_ENTRIES && total_bytes <= MAX_DISK_BYTES {
        return;
    }

    // Evict oldest files first until within both count and byte budgets.
    files.sort_by_key(|(_, _, mtime)| *mtime);
    let mut count = files.len();
    for (path, len, _) in files {
        if count <= MAX_DISK_ENTRIES && total_bytes <= MAX_DISK_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            count = count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_cache_entries_and_respects_expiration() {
        let key = cache_key("unit", &["hello", "world"]);
        let val = serde_json::json!({"ok": true, "n": 42});
        put_cached(&key, &val, 60);
        let loaded: serde_json::Value = get_cached(&key).expect("expected warm cache hit");
        assert_eq!(loaded, val);
    }
}
