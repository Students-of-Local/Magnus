//! Safe pure-Rust PE / ELF / Mach-O binary structural analyzer powered by `goblin`.
//!
//! Performs:
//! - PE section extraction + exact `(section_size, MD5)` computation for ClamAV `.mdb` matching
//! - RWX (Simultaneously Readable + Writable + Executable) section/segment detection
//! - High-entropy packed executable section detection + known packer section names (UPX, ASPack, MPRESS)
//! - Suspicious Windows process-injection API import combination detection
//!   (`VirtualAllocEx` + `WriteProcessMemory` + `CreateRemoteThread`, `NtUnmapViewOfSection`, etc.)

use goblin::Object;
use std::collections::HashSet;

use crate::scanner::clamav_db::{CustomSigDb, md5_hex_of};
use crate::scanner::{ThreatCategory, ThreatFinding, ThreatSeverity, fast_shannon_entropy};

/// Structural inspection result for an executable binary.
#[derive(Debug, Default)]
pub struct BinaryAnalysis {
    /// `(section_name, raw_size, md5_hex)` for every PE section (used for ClamAV `.mdb`).
    pub pe_sections: Vec<(String, u64, String)>,
}

const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
const IMAGE_SCN_RWX: u32 = IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE;

/// Inspect PE / ELF / Mach-O headers, match PE sections against ClamAV `.mdb`, and flag
/// structural anomalies (RWX segments, packed sections, process-injection import chains).
pub fn analyze_binary(
    data: &[u8],
    custom_db: Option<&CustomSigDb>,
    container_path: Option<&str>,
    findings: &mut Vec<ThreatFinding>,
    seen: &mut HashSet<String>,
) -> BinaryAnalysis {
    let mut analysis = BinaryAnalysis::default();
    let Ok(obj) = Object::parse(data) else {
        return analysis;
    };

    match obj {
        Object::PE(pe) => {
            for sec in &pe.sections {
                let sec_name = sec.name().unwrap_or("<non-utf8>").to_string();
                let start = sec.pointer_to_raw_data as usize;
                let size = sec.size_of_raw_data as usize;
                let slice = if start < data.len() {
                    let end = start.saturating_add(size).min(data.len());
                    &data[start..end]
                } else {
                    &[]
                };

                if !slice.is_empty() {
                    let md5 = md5_hex_of(slice);
                    analysis
                        .pe_sections
                        .push((sec_name.clone(), slice.len() as u64, md5));
                }

                // 1. RWX PE section (classic shellcode / self-modifying packer stub).
                if (sec.characteristics & IMAGE_SCN_RWX) == IMAGE_SCN_RWX
                    && seen.insert(format!(
                        "Binary.PE.RwxSection:{sec_name}:{}",
                        container_path.unwrap_or("")
                    ))
                {
                    findings.push(ThreatFinding {
                        rule: "Binary.PE.RwxSection".to_string(),
                        category: ThreatCategory::SuspiciousBinary,
                        severity: ThreatSeverity::High,
                        detail: format!(
                            "PE section '{sec_name}' has READ+WRITE+EXECUTE permissions (0x{:08x})",
                            sec.characteristics
                        ),
                        offset: Some(start),
                        container_path: container_path.map(ToOwned::to_owned),
                    });
                }

                // 2. Known packer section names or very high entropy executable section.
                let upper = sec_name.to_ascii_uppercase();
                let known_packer = upper.starts_with("UPX")
                    || upper.starts_with(".ASPACK")
                    || upper.starts_with(".MPRESS")
                    || upper.starts_with(".THEMIDA")
                    || upper.starts_with(".VMP");
                let ent = if slice.len() >= 1024 {
                    fast_shannon_entropy(slice)
                } else {
                    0.0
                };
                if (known_packer
                    || ((sec.characteristics & IMAGE_SCN_MEM_EXECUTE) != 0 && ent > 7.35))
                    && seen.insert(format!(
                        "Binary.PE.PackedSection:{sec_name}:{}",
                        container_path.unwrap_or("")
                    ))
                {
                    findings.push(ThreatFinding {
                        rule: "Binary.PE.PackedOrEncryptedSection".to_string(),
                        category: ThreatCategory::SuspiciousBinary,
                        severity: ThreatSeverity::Medium,
                        detail: format!(
                            "PE section '{sec_name}' appears packed (entropy {ent:.2}, {} bytes)",
                            slice.len()
                        ),
                        offset: Some(start),
                        container_path: container_path.map(ToOwned::to_owned),
                    });
                }
            }

            // 3. Match PE sections against ClamAV `.mdb` rules.
            if let Some(db) = custom_db {
                db.check_pe_sections(&analysis.pe_sections, container_path, findings, seen);
            }

            // 4. Suspicious process-injection import chains.
            let imports: HashSet<String> = pe
                .imports
                .iter()
                .map(|i| i.name.to_ascii_lowercase())
                .collect();
            let has_alloc =
                imports.contains("virtualallocex") || imports.contains("ntallocatevirtualmemory");
            let has_write =
                imports.contains("writeprocessmemory") || imports.contains("ntwritevirtualmemory");
            let has_exec = imports.contains("createremotethread")
                || imports.contains("ntcreatethreadex")
                || imports.contains("queueuserapc")
                || imports.contains("setthreadcontext");
            if has_alloc
                && has_write
                && has_exec
                && seen.insert(format!(
                    "Binary.PE.ProcessInjectionImports:{}",
                    container_path.unwrap_or("")
                ))
            {
                findings.push(ThreatFinding {
                    rule: "Binary.PE.ProcessInjectionImportChain".to_string(),
                    category: ThreatCategory::SuspiciousBinary,
                    severity: ThreatSeverity::Critical,
                    detail: "PE imports remote memory allocation + write + thread execution APIs (process injection chain)".to_string(),
                    offset: None,
                    container_path: container_path.map(ToOwned::to_owned),
                });
            }
        }
        Object::Elf(elf) => {
            // Flag RWX PT_LOAD segments (PF_R=4, PF_W=2, PF_X=1 -> 7).
            for (idx, ph) in elf.program_headers.iter().enumerate() {
                if ph.p_type == goblin::elf::program_header::PT_LOAD
                    && (ph.p_flags & 0x7) == 0x7
                    && seen.insert(format!(
                        "Binary.ELF.RwxSegment:{idx}:{}",
                        container_path.unwrap_or("")
                    ))
                {
                    findings.push(ThreatFinding {
                        rule: "Binary.ELF.RwxLoadSegment".to_string(),
                        category: ThreatCategory::SuspiciousBinary,
                        severity: ThreatSeverity::High,
                        detail: format!(
                            "ELF PT_LOAD segment #{idx} maps memory with READ+WRITE+EXECUTE (PF_R|PF_W|PF_X)"
                        ),
                        offset: Some(ph.p_offset as usize),
                        container_path: container_path.map(ToOwned::to_owned),
                    });
                }
            }
        }
        Object::Mach(goblin::mach::Mach::Binary(bin)) => {
            // VM_PROT_READ=1, VM_PROT_WRITE=2, VM_PROT_EXECUTE=4 -> 7.
            for seg in &bin.segments {
                let seg_name = seg.name().unwrap_or("<non-utf8>");
                if (seg.initprot & 0x7) == 0x7
                    && seen.insert(format!(
                        "Binary.MachO.RwxSegment:{seg_name}:{}",
                        container_path.unwrap_or("")
                    ))
                {
                    findings.push(ThreatFinding {
                        rule: "Binary.MachO.RwxSegment".to_string(),
                        category: ThreatCategory::SuspiciousBinary,
                        severity: ThreatSeverity::High,
                        detail: format!(
                            "Mach-O segment '{seg_name}' has initial VM_PROT_READ|WRITE|EXECUTE"
                        ),
                        offset: Some(seg.fileoff as usize),
                        container_path: container_path.map(ToOwned::to_owned),
                    });
                }
            }
        }
        _ => {}
    }

    analysis
}
