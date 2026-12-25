//! Fixed public monthly series. Preserve the reported decimals and reporting periods.
use super::{NaiveDate, SearchHit, Value, clean, hit, json};
use chrono::Datelike;

pub(crate) const SOURCE: &str = "builtin:prices";
const API: &str = "https://api.bls.gov/publicAPI/v1/timeseries/data/";

struct Series {
    id: &'static str,
    label: &'static str,
    unit: &'static str,
    month: Option<String>,
}
impl Series {
    fn url(&self) -> String {
        format!("{API}{}", self.id)
    }
}

fn series(q: &str) -> Option<Series> {
    let q = q.trim().to_ascii_lowercase();
    let (key, month) = match q.rsplit_once(' ') {
        Some((key, tail)) if tail.contains('-') && tail.as_bytes()[0].is_ascii_digit() => {
            let d = NaiveDate::parse_from_str(&format!("{tail}-01"), "%Y-%m-%d").ok()?;
            if d.format("%Y-%m").to_string() != tail {
                return None;
            }
            (key, Some(tail.into()))
        }
        _ => (q.as_str(), None),
    };
    let (id, label, unit) = match key {
        "eggs" => ("APU0000708111", "Large Grade A eggs", "USD/dozen"),
        "milk" => ("APU0000709112", "Fortified fresh whole milk", "USD/gallon"),
        "bread" => ("APU0000702111", "White pan bread", "USD/lb"),
        "gasoline" | "gas" => ("APU000074714", "Regular unleaded gasoline", "USD/gallon"),
        "cpi" | "cpi-u" | "consumer price index" => {
            ("CUUR0000SA0", "All items CPI-U", "index (1982-84=100)")
        }
        "unemployment" | "unemployment rate" => ("LNS14000000", "US unemployment rate", "percent"),
        _ => return None,
    };
    Some(Series {
        id,
        label,
        unit,
        month,
    })
}
pub(super) fn request(q: &str) -> Option<String> {
    Some(series(q)?.url())
}

pub(super) fn parse(q: &str, today: NaiveDate, data: &Value) -> Option<Vec<SearchHit>> {
    let spec = series(q)?;
    if data["status"] != "REQUEST_SUCCEEDED" || !data["message"].as_array()?.is_empty() {
        return None;
    }
    let [result] = data["Results"]["series"].as_array()?.as_slice() else {
        return None;
    };
    let rows = result["data"].as_array()?;
    if result["seriesID"] != spec.id || rows.len() > 60 || rows.is_empty() {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut hits = Vec::new();
    for row in rows {
        let year = row["year"].as_str()?;
        let m = row["period"].as_str()?.strip_prefix('M')?;
        if m == "13" {
            continue;
        }
        let date = NaiveDate::from_ymd_opt(year.parse().ok()?, m.parse().ok()?, 1)?;
        let month = date.format("%Y-%m").to_string();
        if month != format!("{year}-{m}") || !seen.insert(date) {
            return None;
        }
        if date > today
            || date.year() < today.year() - 3
            || spec.month.as_ref().is_some_and(|p| p != &month)
        {
            continue;
        }
        let value = row["value"].as_str()?;
        if matches!(value, "-" | "") {
            continue;
        }
        if value.len() > 24
            || !value
                .split('.')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            || value.matches('.').count() > 1
        {
            return None;
        }
        let mut flags = Vec::new();
        for note in row["footnotes"].as_array()? {
            if note.as_object()?.is_empty() {
                continue;
            }
            let mut parts = Vec::new();
            for key in ["code", "text"] {
                if let Some(field) = note.get(key) {
                    let value = field.as_str()?.trim();
                    if !value.is_empty() {
                        parts.push(value);
                    }
                }
            }
            if parts.is_empty() {
                return None;
            }
            flags.push(clean(&parts.join(" "), 120));
        }
        let area = if spec.id == "LNS14000000" {
            "US, seasonally adjusted"
        } else {
            "US city average, not seasonally adjusted"
        };
        let mut lead = hit(
            SOURCE,
            "monthly_observation",
            &format!("{} | {month} | {value} {}", spec.label, spec.unit),
            format!(
                "{}#:~:text=%22year%22%3A%22{year}%22%2C%22period%22%3A%22M{m}%22",
                spec.url()
            ),
            &format!(
                "BLS {}. {area}. Monthly observation. {}",
                spec.id,
                flags.join(" / ")
            ),
        )?;
        for (key, val) in [
            ("series_id", spec.id),
            ("period", &month),
            ("value", value),
            ("unit", spec.unit),
            ("basis", area),
            ("data_url", &spec.url()),
        ] {
            lead.meta.insert(key.into(), json!(val));
        }
        lead.meta.insert("footnotes".into(), json!(flags));
        hits.push(lead);
    }
    hits.sort_by(|a, b| b.meta["period"].as_str().cmp(&a.meta["period"].as_str()));
    Some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn known_series_only() {
        for (q, id, unit) in [
            ("eggs", "APU0000708111", "USD/dozen"),
            ("milk", "APU0000709112", "USD/gallon"),
            ("bread", "APU0000702111", "USD/lb"),
            ("gasoline", "APU000074714", "USD/gallon"),
            ("consumer price index", "CUUR0000SA0", "index (1982-84=100)"),
            (
                "consumer price index 2025-07",
                "CUUR0000SA0",
                "index (1982-84=100)",
            ),
            ("unemployment rate", "LNS14000000", "percent"),
        ] {
            let s = series(q).unwrap();
            assert_eq!((s.id, s.unit), (id, unit));
        }
        for bad in [
            "eggs 2026-13",
            "milk 2026-2",
            "eggs OR gas",
            "gas/foo",
            "eggs 2025-00",
        ] {
            assert!(request(bad).is_none())
        }
    }
    #[test]
    fn reported_month_and_unit_stay_attached() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let mut data = json!({"status":"REQUEST_SUCCEEDED","message":[],"Results":{"series":[{"seriesID":"APU0000708111","data":[
            {"year":"2026","period":"M10","value":"2.201","footnotes":[{"text":" ","code":"R"}]},
            {"year":"2027","period":"M01","value":"3","footnotes":[{}]},
            {"year":"2026","period":"M11","value":"2.300","footnotes":[{"text":"Preliminary","code":"P"}]}
        ]}]}});
        let get = |q, d: &Value| parse(q, today, d);
        let h = get("eggs", &data).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].meta["value"], "2.300");
        assert_eq!(h[0].meta["footnotes"], json!(["P Preliminary"]));
        assert_eq!(h[1].meta["footnotes"], json!(["R"]));
        assert_ne!(h[0].url, h[1].url);
        assert!(h[0].url.ends_with("%22M11%22"));
        assert!(h[1].url.ends_with("%22M10%22"));
        assert_eq!(
            get("eggs 2026-10", &data).unwrap()[0].meta["value"],
            "2.201"
        );
        assert!(get("eggs 2027-01", &data).unwrap().is_empty());
        assert!(get("eggs 2026-09", &data).unwrap().is_empty());
        assert!(get("milk", &data).is_none());
        data["status"] = json!("REQUEST_FAILED");
        assert!(get("eggs", &data).is_none());
        data["status"] = json!("REQUEST_SUCCEEDED");
        data["message"] = json!(["no series"]);
        assert!(get("eggs", &data).is_none());
        data["message"] = json!([]);
        data["Results"]["series"][0]["data"][0]["period"] = json!("M11");
        assert!(get("eggs", &data).is_none());
    }
}
