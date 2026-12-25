//! The check before a meeting: Timetable says one with a link starts soon,
//! so the meeting devices should be on and the mic not muted.

use crate::config::Config;
use crate::model::Endpoint;
use serde::{Deserialize, Serialize};

/// A meeting about to start, from Timetable's snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upcoming {
    pub title: String,
    /// Unix seconds.
    pub start: i64,
}

/// The meeting a check is for: the first timed event with a link, not your
/// own time and not joined yet, that starts within `ahead` seconds or
/// started less than 5 minutes ago. `snapshot` is Timetable's.
pub fn next_meeting(snapshot: &serde_json::Value, ahead: i64) -> Option<Upcoming> {
    let now = snapshot.get("now")?.as_f64()? as i64;
    let joined: Vec<&str> = snapshot
        .get("joined")
        .and_then(|j| j.as_array())
        .map(|a| a.iter().filter_map(|k| k.as_str()).collect())
        .unwrap_or_default();
    let flag = |e: &serde_json::Value, k: &str| e.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    snapshot
        .get("events")?
        .as_array()?
        .iter()
        .filter(|e| !flag(e, "all_day") && !flag(e, "own"))
        .filter(|e| e.get("link").is_some_and(|l| l.is_string()))
        .filter_map(|e| {
            let start = e.get("start")?.as_i64()?;
            let uid = e.get("uid").and_then(|u| u.as_str()).unwrap_or("");
            let key = format!("{uid}@{start}");
            (start - now <= ahead && now - start < 300 && !joined.contains(&key.as_str())).then(
                || Upcoming {
                    title: e
                        .get("title")
                        .and_then(|t| t.as_str())
                        .unwrap_or("A meeting")
                        .to_string(),
                    start,
                },
            )
        })
        .min_by_key(|u| u.start)
}

/// What is wrong for the meeting, in a few words, or `None` when all is
/// well: no `[meeting]` device on (else no output that can be heard), or
/// the mic muted.
pub fn problem(cfg: &Config, outputs: &[Endpoint], inputs: &[Endpoint]) -> Option<String> {
    let usable = |e: &&Endpoint| !e.silent && e.present != Some(false) && !e.asleep;
    let check = |keys: &[String], list: &[Endpoint], what: &str| -> Option<String> {
        if keys.is_empty() {
            let d = list.iter().find(|e| e.default);
            return match d {
                None => Some(format!("no {what}")),
                Some(e) if !usable(&e) => Some(format!("{} is off", e.label)),
                Some(_) => None,
            };
        }
        let on = keys.iter().any(|k| {
            list.iter()
                .any(|e| e.key.as_deref() == Some(k.as_str()) && usable(&e))
        });
        if on {
            return None;
        }
        let first = &keys[0];
        let name = cfg
            .device
            .get(first)
            .map(|d| d.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| first.clone());
        Some(format!("{name} is off"))
    };
    let mut wrong: Vec<String> = vec![];
    wrong.extend(check(&cfg.meeting.output, outputs, "output"));
    wrong.extend(check(&cfg.meeting.input, inputs, "mic"));
    if inputs.iter().any(|e| e.default && e.muted) {
        wrong.push("the mic is muted".into());
    }
    (!wrong.is_empty()).then(|| wrong.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_next_meeting_with_a_link() {
        let snap = json!({
            "now": 1000.0,
            "joined": ["c@1300"],
            "events": [
                {"uid": "a", "title": "Lunch", "start": 1100, "end": 2000},
                {"uid": "b", "title": "PTO", "start": 0, "end": 9000, "all_day": true, "link": "x"},
                {"uid": "c", "title": "Joined", "start": 1300, "end": 2000, "link": "https://meet"},
                {"uid": "d", "title": "Standup", "start": 1500, "end": 2000, "link": "https://zoom"},
                {"uid": "e", "title": "Later", "start": 9000, "end": 9900, "link": "https://zoom"}
            ]
        });
        let up = next_meeting(&snap, 900).unwrap();
        assert_eq!((up.title.as_str(), up.start), ("Standup", 1500));
        assert!(next_meeting(&snap, 60).is_none());
        let started = json!({"now": 1700.0, "events": [
            {"uid": "d", "title": "Standup", "start": 1500, "end": 2000, "link": "https://zoom"}]});
        assert!(
            next_meeting(&started, 900).is_some(),
            "started 200 s ago still counts"
        );
    }

    #[test]
    fn what_is_wrong_for_it() {
        let cfg = Config::parse(
            "[device.arctis]\nname = \"Arctis\"\nsink = [\"a\"]\nsource = [\"am\"]\n[meeting]\noutput = [\"arctis\"]",
        )
        .unwrap();
        let ep = |key: Option<&str>, label: &str, default: bool| Endpoint {
            key: key.map(String::from),
            label: label.into(),
            default,
            ..Default::default()
        };
        let outs = vec![
            Endpoint {
                present: Some(false),
                ..ep(Some("arctis"), "Arctis", false)
            },
            ep(None, "Desk", true),
        ];
        let ins = vec![Endpoint {
            muted: true,
            ..ep(None, "Yeti X", true)
        }];
        assert_eq!(
            problem(&cfg, &outs, &ins).unwrap(),
            "Arctis is off, the mic is muted"
        );
        let ins = vec![ep(None, "Yeti X", true)];
        let outs = vec![ep(Some("arctis"), "Arctis", false)];
        assert_eq!(problem(&cfg, &outs, &ins), None);
    }
}
