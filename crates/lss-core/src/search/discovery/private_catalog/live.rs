use super::{DateTime, SearchHit, Utc, Value, hit};
use crate::security::is_private_or_reserved_ip;
use chrono::{Duration, NaiveDateTime};
use std::{collections::HashSet, net::IpAddr};

fn point(q: &str) -> Option<(f64, f64)> {
    let number = |s: &str, max: f64| {
        let s = s.trim();
        let n = s.parse::<f64>().ok()?;
        (s.bytes().all(|b| b.is_ascii_digit() || b"-.".contains(&b))
            && n.abs() <= max
            && !s.split_once('.').is_some_and(|(_, d)| d.len() > 4))
        .then_some(n)
    };
    let (lat, lon) = q.split_once(',')?;
    Some((number(lat, 90.)?, number(lon, 180.)?))
}

pub(super) fn request(source: &str, q: &str) -> Option<String> {
    if source == "ip" {
        let ip = q.parse::<IpAddr>().ok()?;
        if is_private_or_reserved_ip(ip)
            || match ip {
                IpAddr::V4(v) => v.octets()[0] == 0,
                IpAddr::V6(v) => !(0x2000..0x4000).contains(&v.segments()[0]),
            }
        {
            return None;
        }
        return Some(format!(
            "https://stat.ripe.net/data/prefix-overview/data.json?resource={ip}"
        ));
    }
    let (lat, lon) = point(q)?;
    match source {
        "weather" => Some(format!(
            "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,precipitation,wind_speed_10m&timezone=UTC"
        )),
        "alerts" => Some(format!(
            "https://api.weather.gov/alerts/active?point={lat}%2C{lon}"
        )),
        _ => None,
    }
}

fn stamp(v: &Value) -> Option<DateTime<Utc>> {
    Some(DateTime::parse_from_rfc3339(v.as_str()?).ok()?.to_utc())
}

fn alert_url(id: &str) -> Option<String> {
    let oid = id.strip_prefix("urn:oid:")?;
    if id.len() > 512
        || oid.is_empty()
        || !oid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return None;
    }
    Some(format!("https://api.weather.gov/alerts/{id}"))
}

pub(super) fn parse(
    source: &str,
    q: &str,
    d: &Value,
    now: DateTime<Utc>,
) -> Option<Vec<SearchHit>> {
    let fresh = |time, minutes| {
        (now - Duration::minutes(minutes)..=now + Duration::minutes(5)).contains(&time)
    };
    if source == "ip" {
        return network(q, d);
    }
    if source == "weather" {
        let c = &d["current"];
        let u = &d["current_units"];
        let time = NaiveDateTime::parse_from_str(c["time"].as_str()?, "%Y-%m-%dT%H:%M")
            .ok()?
            .and_utc();
        let (lat, lon) = point(q)?;
        if !fresh(time, 60)
            || d["utc_offset_seconds"] != 0
            || u["interval"] != "seconds"
            || c["interval"].as_u64()? == 0
            || u["temperature_2m"] != "°C"
            || u["precipitation"] != "mm"
            || u["wind_speed_10m"] != "km/h"
            || (d["latitude"].as_f64()? - lat).abs() > 1.
            || (d["longitude"].as_f64()? - lon).abs() > 1.
        {
            return None;
        }
        let info = format!(
            "Open-Meteo estimate at {time}. {} °C, precipitation {} mm over {} s, wind {} km/h.",
            c["temperature_2m"].as_f64()?,
            c["precipitation"].as_f64()?,
            c["interval"].as_u64()?,
            c["wind_speed_10m"].as_f64()?
        );
        return Some(vec![hit(
            source,
            source,
            &format!("Weather near {lat}, {lon}"),
            request(source, q)?,
            &info,
        )?]);
    }
    if source != "alerts" || d["type"] != "FeatureCollection" || !fresh(stamp(&d["updated"])?, 30) {
        return None;
    }
    let mut hits = vec![];
    let mut cancelled = HashSet::new();
    for row in d["features"].as_array()? {
        let p = &row["properties"];
        let status = p["status"].as_str()?;
        let kind = p["messageType"].as_str()?;
        if !matches!(status, "Actual" | "Exercise" | "System" | "Test" | "Draft")
            || !matches!(kind, "Alert" | "Update" | "Cancel" | "Ack" | "Error")
        {
            return None;
        }
        let effective = stamp(&p["effective"])?;
        let expires = stamp(&p["expires"])?;
        if expires <= effective {
            return None;
        }
        if status == "Actual" && kind == "Cancel" {
            let refs = p["references"].as_array()?;
            if refs.is_empty() {
                return None;
            }
            for prior in refs {
                let url = alert_url(prior["identifier"].as_str()?)?;
                if prior.get("@id").is_some_and(|link| link != &url) {
                    return None;
                }
                if effective <= now {
                    cancelled.insert(url);
                }
            }
        }
        if status != "Actual"
            || !matches!(kind, "Alert" | "Update")
            || effective > now
            || expires <= now
            || (!p["ends"].is_null() && stamp(&p["ends"])? <= now)
        {
            continue;
        }
        let url = alert_url(p["id"].as_str()?)?;
        if row["id"] != url {
            return None;
        }
        let info = format!(
            "NWS {}. Expires {}. {}",
            p["severity"].as_str()?,
            expires,
            p["description"].as_str()?
        );
        let mut warning = hit(
            source,
            source,
            p["headline"].as_str().or_else(|| p["event"].as_str())?,
            url,
            &info,
        )?;
        warning
            .meta
            .insert("effective_at".into(), effective.to_rfc3339().into());
        warning
            .meta
            .insert("expires_at".into(), expires.to_rfc3339().into());
        hits.push(warning);
    }
    // A cancellation can precede or follow its original bulletin.
    hits.retain(|hit| !cancelled.contains(&hit.url));
    Some(hits)
}

fn network(q: &str, d: &Value) -> Option<Vec<SearchHit>> {
    let data = &d["data"];
    if d["status"] != "ok" || d["data_call_name"] != "prefix-overview" || data["announced"] != true
    {
        return None;
    }
    let prefix = data["resource"].as_str()?;
    let (base, n) = prefix.split_once('/')?;
    let bits = n.parse::<u32>().ok()?;
    let same = match (q.parse::<IpAddr>().ok()?, base.parse::<IpAddr>().ok()?) {
        (IpAddr::V4(ip), IpAddr::V4(net)) if (1..=32).contains(&bits) => {
            (ip.to_bits() ^ net.to_bits()) >> (32 - bits) == 0
        }
        (IpAddr::V6(ip), IpAddr::V6(net)) if (1..=128).contains(&bits) => {
            (ip.to_bits() ^ net.to_bits()) >> (128 - bits) == 0
        }
        _ => false,
    };
    if !same {
        return None;
    }
    let at = data["query_time"].as_str()?.parse::<NaiveDateTime>().ok()?;
    let info = format!(
        "RIPEstat route for {prefix} at {at} UTC. An origin network does not identify a user."
    );
    let networks = data["asns"].as_array()?;
    if networks.is_empty() {
        return None;
    }
    networks
        .iter()
        .map(|r| {
            let title = format!("AS{} {}", r["asn"].as_u64()?, r["holder"].as_str()?);
            hit(
                "ip",
                "network",
                &title,
                format!("https://stat.ripe.net/{q}"),
                &info,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_public_addresses_and_matching_networks() {
        for q in [
            "127.0.0.1",
            "10.0.0.3",
            "::ffff:127.0.0.1",
            "::1",
            "1.1.1.1&name=x",
            "example.org",
        ] {
            assert!(request("ip", q).is_none());
        }
        let data = json!({"status":"ok","data_call_name":"prefix-overview","data":{"announced":true,"resource":"2606:4700::/32","query_time":"2026-12-21T00:00:00","asns":[{"asn":13335,"holder":"Example"}]}});
        assert_eq!(network("2606:4700::1", &data).unwrap().len(), 1);
        assert!(network("2606:4701::1", &data).is_none());
    }

    #[test]
    fn cancellations_suppress_prior_warnings_in_either_order() {
        let now = "2026-12-21T12:00:00Z".parse().unwrap();
        let message = |id, kind| {
            json!({"id":format!("https://api.weather.gov/alerts/urn:oid:{id}"),
            "properties":{"id":format!("urn:oid:{id}"),"messageType":kind,"status":"Actual","event":"Wind","description":"Example",
            "severity":"Severe","effective":"2026-12-21T11:00:00Z","expires":"2026-12-21T12:01:00Z"}})
        };
        let alerts = |rows: Value| {
            parse(
                "alerts",
                "1,2",
                &json!({"type":"FeatureCollection",
            "updated":"2026-12-21T11:59:00Z","features":rows}),
                now,
            )
        };
        let mut cancel = message(2, "Cancel");
        let old = message(1, "Alert");
        let active = message(3, "Alert");
        cancel["properties"]["references"] = json!([{"identifier":"urn:oid:1"}]);
        for rows in [json!([cancel, old, active]), json!([old, active, cancel])] {
            let hits = alerts(rows).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].url, active["id"]);
        }
        for bad in [
            json!([]),
            json!([{}]),
            json!([{"identifier":"bad"}]),
            Value::Null,
        ] {
            cancel["properties"]["references"] = bad;
            assert!(alerts(json!([old, cancel])).is_none());
        }
    }

    #[test]
    fn reject_bad_coordinates_and_old_or_future_data() {
        for q in [
            "91,0",
            "0,-181",
            "0,0,0",
            "NaN,0",
            "0,1e2",
            "1.12345,2",
            "0,0&x",
        ] {
            assert!(request("weather", q).is_none() && request("alerts", q).is_none());
        }
        let now = "2026-12-21T12:00:00Z".parse().unwrap();
        let mut w = json!({"latitude":1,"longitude":2,"utc_offset_seconds":0,"current_units":{"interval":"seconds","temperature_2m":"°C","wind_speed_10m":"km/h","precipitation":"mm"},"current":{"time":"2026-12-21T11:00","temperature_2m":3,"wind_speed_10m":4,"precipitation":5,"interval":900}});
        assert!(
            parse("weather", "1,2", &w, now).unwrap()[0]
                .snippet
                .contains("3 °C")
        );
        for unit in [json!("minutes"), Value::Null] {
            let mut bad = w.clone();
            bad["current_units"]["interval"] = unit;
            assert!(parse("weather", "1,2", &bad, now).is_none());
        }
        let mut zero = w.clone();
        zero["current"]["interval"] = json!(0);
        assert!(parse("weather", "1,2", &zero, now).is_none());
        for t in ["2026-12-21T10:59", "2026-12-21T12:06", "bad"] {
            w["current"]["time"] = json!(t);
            assert!(parse("weather", "1,2", &w, now).is_none());
        }
        let mut a = json!({"type":"FeatureCollection","updated":"2026-12-21T11:30:00Z","features":[{"id":"https://api.weather.gov/alerts/urn:oid:1","properties":{"id":"urn:oid:1","status":"Actual","messageType":"Alert","effective":"2026-12-21T11:00:00Z","expires":"2026-12-21T12:01:00Z","severity":"Severe","event":"Wind","description":"Example"}}]});
        let alerts = |a: &Value| parse("alerts", "1,2", a, now);
        assert_eq!(alerts(&a).unwrap().len(), 1);
        for field in ["status", "messageType"] {
            let mut bad = a.clone();
            bad["features"][0]["properties"][field] = json!("unknown");
            assert!(alerts(&bad).is_none());
        }
        let mut future = a.clone();
        future["features"][0]["properties"]["effective"] = json!("2026-12-21T12:00:30Z");
        assert!(alerts(&future).unwrap().is_empty());
        future["features"][0]["properties"]["expires"] = json!("2026-12-21T11:00:00Z");
        assert!(alerts(&future).is_none());
        a["features"][0]["properties"]["messageType"] = json!("Update");
        a["features"][0]["properties"]["expires"] = json!("2026-12-21T12:00:00Z");
        assert!(alerts(&a).unwrap().is_empty());
        a["updated"] = json!("2026-12-21T11:29:59Z");
        assert!(alerts(&a).is_none());
    }
}
