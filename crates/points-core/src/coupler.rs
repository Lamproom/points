//! Coupler owns the headset: `coupler watch --json` prints one line per
//! change, `coupler devices --json` the whole list, each device as
//! `{id, kind, name, connected, battery_percent, charging}`. Points reads
//! only `connected`, for each `present = "headset"` device whose `coupler`
//! names it.
//!
//! When Coupler is not installed or its stream dies, the daemon falls back
//! to asking the base station itself ([`parse_headsetcontrol`]), no more
//! than every 10 seconds.

use crate::config::{Config, Presence};
use crate::route::Heard;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CouplerDevice {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub connected: bool,
}

/// One line of `coupler watch --json` (a device), or the array `coupler
/// devices --json` prints.
pub fn parse(line: &str) -> Vec<CouplerDevice> {
    let line = line.trim();
    if line.starts_with('[') {
        serde_json::from_str(line).unwrap_or_default()
    } else {
        serde_json::from_str(line)
            .map(|d| vec![d])
            .unwrap_or_default()
    }
}

/// The device keys this Coupler device speaks for.
pub fn keys_for<'c>(cfg: &'c Config, dev: &CouplerDevice) -> Vec<&'c str> {
    let id = dev.id.to_lowercase();
    let name = dev.name.to_lowercase();
    cfg.device
        .iter()
        .filter(|(_, d)| d.present == Presence::Headset && !d.coupler.is_empty())
        .filter(|(_, d)| {
            let want = d.coupler.to_lowercase();
            id.contains(&want) || name.contains(&want)
        })
        .map(|(k, _)| k.as_str())
        .collect()
}

/// Folds Coupler devices into what Points has heard. Returns whether
/// anything changed.
pub fn hear(cfg: &Config, heard: &mut Heard, devices: &[CouplerDevice]) -> bool {
    let mut changed = false;
    for d in devices {
        for k in keys_for(cfg, d) {
            if heard.insert(k.to_string(), d.connected) != Some(d.connected) {
                changed = true;
            }
        }
    }
    changed
}

/// Reads `headsetcontrol -o json`: the first device's battery status
/// says whether the headset is linked to its base station. `None` when
/// the answer says nothing (no device, a failed read).
pub fn parse_headsetcontrol(json: &str) -> Option<bool> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let status = v
        .get("devices")?
        .get(0)?
        .get("battery")?
        .get("status")?
        .as_str()?;
    match status {
        "BATTERY_AVAILABLE" | "BATTERY_CHARGING" => Some(true),
        "BATTERY_UNAVAILABLE" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(
            "[device.arctis]\nsink = [\"x*\"]\npresent = \"headset\"\ncoupler = \"arctis\"\n[device.desk]\nsink = [\"y\"]",
        )
        .unwrap()
    }

    #[test]
    fn hears_the_headset() {
        let c = cfg();
        let mut h = Heard::new();
        let line = r#"{"id":"arctis-nova-pro","kind":"headset","name":"Arctis Nova Pro","connected":true,"battery_percent":72,"charging":null}"#;
        assert!(hear(&c, &mut h, &parse(line)));
        assert!(h["arctis"]);
        assert!(
            !hear(&c, &mut h, &parse(line)),
            "the same again is no change"
        );
        let list = r#"[{"id":"mx","kind":"mouse","name":"MX Master 3S","connected":true,"battery_percent":80,"charging":false},
                       {"id":"hs","kind":"headset","name":"SteelSeries Arctis Nova Pro","connected":false,"battery_percent":null,"charging":null}]"#;
        assert!(hear(&c, &mut h, &parse(&list.replace('\n', ""))));
        assert!(!h["arctis"]);
        assert!(parse("not json").is_empty());
    }

    #[test]
    fn headsetcontrol_answers() {
        let on = r#"{"devices":[{"battery":{"status":"BATTERY_AVAILABLE","level":80}}]}"#;
        let off = r#"{"devices":[{"battery":{"status":"BATTERY_UNAVAILABLE","level":-1}}]}"#;
        assert_eq!(parse_headsetcontrol(on), Some(true));
        assert_eq!(parse_headsetcontrol(off), Some(false));
        assert_eq!(parse_headsetcontrol(r#"{"devices":[]}"#), None);
        assert_eq!(parse_headsetcontrol(""), None);
    }
}
