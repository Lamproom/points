//! The waybar line: one JSON object per change, for a `custom` module with
//! `"return-type": "json"`. The lamp names the device you are hearing and
//! its volume ("Desk 50%"), dims while muted and turns amber when sound
//! goes somewhere you cannot hear it.

use crate::model::{Level, Snapshot};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct BarLine {
    pub text: String,
    /// The level: `quiet`, `muted`, `amber` or `offline`.
    pub class: Vec<String>,
    pub alt: String,
    pub tooltip: String,
    /// The volume, for waybar's `{percentage}`.
    pub percentage: u32,
    /// The muted workspaces, by id or name, for a bar that marks them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub muted_workspaces: Vec<String>,
}

pub const SPEAKER: &str = "\u{f04c3}";
pub const HEADPHONES: &str = "\u{f02cb}";
pub const HEADSET: &str = "\u{f02ce}";
pub const MONITOR: &str = "\u{f0841}";
pub const BLUETOOTH: &str = "\u{f00b0}";
pub const MUTED: &str = "\u{f075f}";
pub const NOWHERE: &str = "\u{f0581}";
pub const MIC: &str = "\u{f036c}";
pub const MIC_OFF: &str = "\u{f036d}";

/// The glyph for an endpoint's icon name.
pub fn glyph(icon: &str, muted: bool) -> &'static str {
    match (icon, muted) {
        ("mic", false) => MIC,
        ("mic", true) => MIC_OFF,
        (_, true) => MUTED,
        ("silent", _) => NOWHERE,
        ("headphones", _) => HEADPHONES,
        ("headset", _) => HEADSET,
        ("monitor", _) => MONITOR,
        ("bluetooth", _) => BLUETOOTH,
        _ => SPEAKER,
    }
}

pub fn line(s: &Snapshot, cfg: &crate::config::BarConfig) -> BarLine {
    if !s.live || s.level == Level::Offline {
        return offline();
    }
    let Some(out) = s.output() else {
        return BarLine {
            text: format!("{NOWHERE} nothing"),
            class: vec!["amber".into()],
            alt: "amber".into(),
            tooltip: "No output device".into(),
            percentage: 0,
            muted_workspaces: s.muted_workspaces.clone(),
        };
    };
    let pct = out.percent().unwrap_or(0);
    let text = if out.muted {
        format!("{} {} muted", glyph(&out.icon, true), out.label)
    } else if cfg.show_volume {
        format!("{} {} {pct}%", glyph(&out.icon, false), out.label)
    } else {
        format!("{} {}", glyph(&out.icon, false), out.label)
    };
    BarLine {
        text,
        class: vec![s.level.as_str().into()],
        alt: s.level.as_str().into(),
        tooltip: tooltip(s),
        percentage: pct,
        muted_workspaces: s.muted_workspaces.clone(),
    }
}

fn tooltip(s: &Snapshot) -> String {
    let mut lines = vec![];
    if let Some(why) = s.amber_reason() {
        lines.push(why);
    }
    if let Some(o) = s.output() {
        let vol = o.percent().map(|p| format!(" at {p}%")).unwrap_or_default();
        let muted = if o.muted { ", muted" } else { "" };
        lines.push(format!("Output: {}{vol}{muted}", o.description));
    }
    if let Some(i) = s.input() {
        let vol = i.percent().map(|p| format!(" at {p}%")).unwrap_or_default();
        let muted = if i.muted { ", muted" } else { "" };
        lines.push(format!("Input: {}{vol}{muted}", i.description));
    }
    let playing: Vec<&str> = s
        .apps
        .iter()
        .filter(|a| !a.capture && a.running)
        .map(|a| a.app.as_str())
        .collect();
    if !playing.is_empty() {
        lines.push(format!("Playing: {}", playing.join(", ")));
    }
    if !s.muted_workspaces.is_empty() {
        lines.push(format!(
            "Muted workspaces: {}",
            s.muted_workspaces.join(", ")
        ));
    }
    if let Some(l) = s.log.last() {
        lines.push(format!(
            "Last: {} {} ({})",
            crate::journal::clock(l.at),
            l.what,
            l.why
        ));
    }
    lines.join("\n")
}

/// What the bar shows while the daemon is away.
pub fn offline() -> BarLine {
    BarLine {
        text: format!("{NOWHERE} \u{2026}"),
        class: vec!["offline".into()],
        alt: "offline".into(),
        tooltip: "Points is not running".into(),
        percentage: 0,
        muted_workspaces: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Endpoint;

    fn snap(out: Endpoint, level: Level) -> Snapshot {
        Snapshot {
            outputs: vec![out],
            level,
            live: true,
            ..Default::default()
        }
    }

    #[test]
    fn names_the_device() {
        let desk = Endpoint {
            label: "Desk".into(),
            description: "Scarlett Solo".into(),
            volume: Some(0.5),
            default: true,
            icon: "speaker".into(),
            ..Default::default()
        };
        let cfg = crate::config::BarConfig::default();
        let l = line(&snap(desk.clone(), Level::Quiet), &cfg);
        assert_eq!(l.text, format!("{SPEAKER} Desk 50%"));
        assert_eq!(l.percentage, 50);
        assert_eq!(l.class, ["quiet"]);
        assert!(l.tooltip.contains("Output: Scarlett Solo at 50%"));
        let hidden = crate::config::BarConfig {
            show_volume: false,
            ..cfg.clone()
        };
        let l = line(&snap(desk.clone(), Level::Quiet), &hidden);
        assert_eq!(l.text, format!("{SPEAKER} Desk"));
        assert_eq!(l.percentage, 50);
        let l = line(
            &snap(
                Endpoint {
                    muted: true,
                    ..desk.clone()
                },
                Level::Muted,
            ),
            &hidden,
        );
        assert_eq!(l.text, format!("{MUTED} Desk muted"));
        let l = line(
            &snap(
                Endpoint {
                    muted: true,
                    ..desk.clone()
                },
                Level::Muted,
            ),
            &cfg,
        );
        assert_eq!(l.text, format!("{MUTED} Desk muted"));
        let agents = Endpoint {
            label: "Agents".into(),
            silent: true,
            icon: "silent".into(),
            ..desk
        };
        let l = line(&snap(agents, Level::Amber), &cfg);
        assert_eq!(l.class, ["amber"]);
        assert!(l.tooltip.starts_with("Agents plays to nowhere"));
        assert_eq!(line(&Snapshot::default(), &cfg).class, ["offline"]);
        let none = Snapshot {
            live: true,
            level: Level::Amber,
            ..Default::default()
        };
        assert_eq!(line(&none, &cfg).tooltip, "No output device");
    }
}
