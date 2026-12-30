//! Hardware interface controls (Focusrite Scarlett, Logitech Yeti X, and
//! Arctis Nova Pro Wireless bridged from Coupler).
//!
//! No I/O happens here: this module parses `amixer -c <card> contents` output
//! into typed structs, normalizes actions, and converts percentages to raw
//! ALSA values so every invariant has a pure unit test.

use serde::{Deserialize, Serialize};

/// State of every attached hardware audio interface Points exposes in the
/// Tier 5 Mixer & Patchbay window and `points hw`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HardwareState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scarlett: Option<ScarlettState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yeti: Option<YetiState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arctis: Option<ArctisState>,
}

impl HardwareState {
    pub fn is_empty(&self) -> bool {
        self.scarlett.is_none() && self.yeti.is_none() && self.arctis.is_none()
    }
}

/// Focusrite Scarlett USB audio interface state (Solo / 2i2 / 4i4 4th Gen).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ScarlettState {
    pub card: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<u32>,
    #[serde(default)]
    pub sync_locked: bool,
    /// Exact ALSA control name for 48V phantom power, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phantom_control: Option<String>,
    #[serde(default)]
    pub phantom_48v: bool,
    /// Exact ALSA control name for Air mode, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_control: Option<String>,
    #[serde(default)]
    pub air: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub air_options: Vec<String>,
    /// Exact ALSA control name for Safe mode, when hardware exposes one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_control: Option<String>,
    /// `None` on models whose kernel driver omits Safe mode (e.g. Solo 4th Gen).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_mode: Option<bool>,
    /// Exact ALSA control name for Line/Inst switch, when found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inst_control: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inst_level: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inst_options: Vec<String>,
    #[serde(default)]
    pub direct_monitor: bool,
    /// 0..=100 mapped from `Monitor Mix A Input 03 Playback Volume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_monitor_mix: Option<u8>,
    /// 0..=100 mapped from `Mix A Input 01 Playback Volume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_mix: Option<u8>,
    /// Max raw integer value for mix controls (184 on Solo 4th Gen).
    #[serde(default = "default_mix_max")]
    pub mix_max: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pcm_input: Option<String>,
}

fn default_mix_max() -> u32 {
    184
}

impl ScarlettState {
    pub fn raw_for_mix_percent(&self, percent: u8) -> u32 {
        percent_to_raw(percent, 0, self.mix_max.max(1))
    }
}

/// Logitech / Blue Yeti X hardware mixer state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct YetiState {
    pub card: u32,
    pub name: String,
    /// True when the hardware `Mic Capture Switch` is off.
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub gain: u32,
    #[serde(default)]
    pub gain_min: u32,
    #[serde(default = "default_yeti_max")]
    pub gain_max: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db_max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headphone_muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headphone_percent: Option<u8>,
}

fn default_yeti_max() -> u32 {
    21
}

impl YetiState {
    pub fn gain_percent(&self) -> u8 {
        raw_to_percent(self.gain, self.gain_min, self.gain_max)
    }

    pub fn raw_for_percent(&self, percent: u8) -> u32 {
        percent_to_raw(percent, self.gain_min, self.gain_max)
    }

    pub fn gain_db_for_raw(&self, raw: u32) -> Option<f64> {
        let (min_db, max_db) = (self.gain_db_min?, self.gain_db_max?);
        if self.gain_max <= self.gain_min {
            return Some(min_db);
        }
        let frac = (raw.clamp(self.gain_min, self.gain_max) - self.gain_min) as f64
            / (self.gain_max - self.gain_min) as f64;
        Some(min_db + frac * (max_db - min_db))
    }
}

/// Arctis Nova Pro Wireless state bridged from Coupler's daemon snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ArctisState {
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charging: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidetone: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<u8>,
    #[serde(default)]
    pub can_tune: bool,
}

/// A hardware mixer control request sent over Points' socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HardwareAction {
    ScarlettPhantom {
        on: bool,
    },
    ScarlettAir {
        mode: String,
    },
    ScarlettSafe {
        on: bool,
    },
    ScarlettInst {
        mode: String,
    },
    ScarlettDirectMonitor {
        on: bool,
    },
    ScarlettMonitorMix {
        percent: u8,
    },
    ScarlettOutputMix {
        percent: u8,
    },
    YetiMute {
        on: bool,
    },
    /// Gain as percentage (0..=100) when `is_percent` is true, else raw ALSA step (dB).
    YetiGain {
        value: u32,
        #[serde(default = "default_true")]
        is_percent: bool,
    },
    ArctisSidetone {
        level: u8,
    },
    ArctisEq {
        slot: u8,
    },
}

fn default_true() -> bool {
    true
}

/// One control parsed from `amixer -c <card> contents`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AlsaControl {
    pub name: String,
    pub iface: String,
    pub items: Vec<String>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub value_raw: String,
    pub db_min: Option<f64>,
    pub db_max: Option<f64>,
}

impl AlsaControl {
    pub fn as_bool(&self) -> Option<bool> {
        match self.value_raw.trim() {
            "on" | "1" | "true" => Some(true),
            "off" | "0" | "false" => Some(false),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.value_raw.split(',').next()?.trim().parse().ok()
    }

    pub fn enum_label(&self) -> Option<String> {
        let idx = self.as_i64()? as usize;
        self.items.get(idx).cloned()
    }
}

/// Parses `amixer -c <card> contents` output into structured controls.
pub fn parse_amixer_controls(text: &str) -> Vec<AlsaControl> {
    let mut out = Vec::new();
    let mut cur: Option<AlsaControl> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("numid=") {
            if let Some(c) = cur.take() {
                out.push(c);
            }
            let iface = field_after(trimmed, "iface=")
                .map(|s| s.split(',').next().unwrap_or(s).to_string())
                .unwrap_or_default();
            let name = quoted_after(trimmed, "name=").unwrap_or_default();
            cur = Some(AlsaControl {
                name,
                iface,
                ..Default::default()
            });
            continue;
        }
        let Some(c) = cur.as_mut() else {
            continue;
        };
        if let Some(rest) = trimmed.strip_prefix(';') {
            if let Some(item) = rest.trim().strip_prefix("Item #")
                && let Some(label) = extract_single_quoted(item)
            {
                c.items.push(label);
            } else {
                for part in rest.split(',') {
                    let p = part.trim();
                    if let Some(v) = p.strip_prefix("min=") {
                        c.min = v.parse().ok();
                    } else if let Some(v) = p.strip_prefix("max=") {
                        c.max = v.parse().ok();
                    }
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix(':') {
            if let Some(v) = rest.trim().strip_prefix("values=") {
                c.value_raw = v.trim().to_string();
            }
        } else if let Some(rest) = trimmed.strip_prefix('|') {
            let r = rest.trim();
            if let Some(body) = r.strip_prefix("dBminmax-") {
                for part in body.split(',') {
                    let p = part.trim();
                    if let Some(v) = p.strip_prefix("min=") {
                        c.db_min = parse_db(v);
                    } else if let Some(v) = p.strip_prefix("max=") {
                        c.db_max = parse_db(v);
                    }
                }
            }
        }
    }
    if let Some(c) = cur {
        out.push(c);
    }
    out
}

fn field_after<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let i = s.find(key)?;
    Some(&s[i + key.len()..])
}

fn quoted_after(s: &str, key: &str) -> Option<String> {
    let after = field_after(s, key)?;
    extract_single_quoted(after)
}

fn extract_single_quoted(s: &str) -> Option<String> {
    let start = s.find('\'')?;
    let rest = &s[start + 1..];
    let end = rest.find('\'')?;
    Some(rest[..end].to_string())
}

fn parse_db(s: &str) -> Option<f64> {
    s.trim().trim_end_matches("dB").parse().ok()
}

pub fn raw_to_percent(raw: u32, min: u32, max: u32) -> u8 {
    if max <= min {
        return 0;
    }
    let clamped = raw.clamp(min, max);
    (((clamped - min) as f64 / (max - min) as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

pub fn percent_to_raw(percent: u8, min: u32, max: u32) -> u32 {
    if max <= min {
        return min;
    }
    let p = percent.min(100) as f64 / 100.0;
    (min as f64 + p * (max - min) as f64).round() as u32
}

/// Parses a Focusrite Scarlett card's `amixer -c <N> contents` output.
pub fn parse_scarlett(card: u32, name: &str, contents: &str) -> ScarlettState {
    let controls = parse_amixer_controls(contents);
    let mut st = ScarlettState {
        card,
        name: name.to_string(),
        mix_max: 184,
        ..Default::default()
    };
    for c in &controls {
        let lower = c.name.to_ascii_lowercase();
        if c.name == "Firmware Version" {
            st.firmware = c.as_i64().and_then(|v| u32::try_from(v).ok());
        } else if c.name == "Sync Status" {
            st.sync_locked = c.enum_label().is_some_and(|l| l == "Locked");
        } else if st.phantom_control.is_none()
            && lower.contains("phantom power")
            && lower.contains("switch")
        {
            st.phantom_control = Some(c.name.clone());
            st.phantom_48v = c.as_bool().unwrap_or(false);
        } else if st.air_control.is_none() && lower.contains("air") && !c.items.is_empty() {
            st.air_control = Some(c.name.clone());
            st.air_options = c.items.clone();
            st.air = c.enum_label().unwrap_or_else(|| "Off".into());
        } else if st.safe_control.is_none() && lower.contains("safe") && lower.contains("switch") {
            st.safe_control = Some(c.name.clone());
            st.safe_mode = c.as_bool();
        } else if st.inst_control.is_none()
            && lower.contains("level")
            && lower.contains("enum")
            && c.items.iter().any(|i| i.eq_ignore_ascii_case("Inst"))
        {
            st.inst_control = Some(c.name.clone());
            st.inst_options = c.items.clone();
            st.inst_level = c.enum_label();
        } else if c.name == "Direct Monitor Playback Switch" {
            st.direct_monitor = c.as_bool().unwrap_or(false);
        } else if c.name == "Monitor Mix A Input 03 Playback Volume" {
            let max = c.max.unwrap_or(184).max(1) as u32;
            let min = c.min.unwrap_or(0).max(0) as u32;
            st.mix_max = max;
            if let Some(v) = c.as_i64() {
                st.direct_monitor_mix = Some(raw_to_percent(v.max(0) as u32, min, max));
            }
        } else if c.name == "Mix A Input 01 Playback Volume" {
            let max = c.max.unwrap_or(184).max(1) as u32;
            let min = c.min.unwrap_or(0).max(0) as u32;
            st.mix_max = max;
            if let Some(v) = c.as_i64() {
                st.output_mix = Some(raw_to_percent(v.max(0) as u32, min, max));
            }
        } else if c.name == "PCM Input Capture Switch" {
            st.pcm_input = c.enum_label();
        }
    }
    st
}

/// Parses a Blue / Logitech Yeti X card's `amixer -c <N> contents` output.
pub fn parse_yeti(card: u32, name: &str, contents: &str) -> YetiState {
    let controls = parse_amixer_controls(contents);
    let mut st = YetiState {
        card,
        name: name.to_string(),
        gain_min: 0,
        gain_max: 21,
        ..Default::default()
    };
    for c in &controls {
        match c.name.as_str() {
            "Mic Capture Switch" => {
                // Switch is enabled=unmuted, disabled=muted.
                st.muted = c.as_bool().map(|on| !on).unwrap_or(false);
            }
            "Mic Capture Volume" => {
                let min = c.min.unwrap_or(0).max(0) as u32;
                let max = c.max.unwrap_or(21).max(min as i64) as u32;
                let raw = c.as_i64().unwrap_or(min as i64).max(0) as u32;
                st.gain_min = min;
                st.gain_max = max;
                st.gain = raw.clamp(min, max);
                st.gain_db_min = c.db_min;
                st.gain_db_max = c.db_max;
                st.gain_db = st.gain_db_for_raw(st.gain);
            }
            "PCM Playback Switch" => {
                st.headphone_muted = c.as_bool().map(|on| !on);
            }
            "PCM Playback Volume" => {
                let min = c.min.unwrap_or(0).max(0) as u32;
                let max = c.max.unwrap_or(96).max(min as i64) as u32;
                if let Some(raw) = c.as_i64() {
                    st.headphone_percent = Some(raw_to_percent(raw.max(0) as u32, min, max));
                }
            }
            _ => {}
        }
    }
    st
}

/// Normalizes a user-supplied Scarlett Air mode name against available ALSA
/// enum items (e.g. `"drive"` -> `"Presence + Drive"`).
pub fn normalize_air_mode<'a>(input: &str, options: &'a [String]) -> Result<&'a str, String> {
    let q = input.trim().to_ascii_lowercase().replace("  ", " ");
    let compact = q.replace([' ', '+'], "");
    if let Some(hit) = options
        .iter()
        .find(|opt| opt.to_ascii_lowercase() == q || opt.to_ascii_lowercase().replace([' ', '+'], "") == compact)
    {
        return Ok(hit.as_str());
    }
    let want = match compact.as_str() {
        "off" | "0" | "none" => "off",
        "presence" | "1" | "on" => "presence",
        "drive" | "presencedrive" | "presence+drive" | "2" => "drive",
        _ => {
            return Err(format!(
                "Air mode `{input}` is not one of {}",
                options.join(", ")
            ));
        }
    };
    options
        .iter()
        .find(|opt| {
            let l = opt.to_ascii_lowercase();
            match want {
                "off" => l == "off",
                "presence" => l == "presence",
                "drive" => l.contains("drive"),
                _ => false,
            }
        })
        .map(String::as_str)
        .ok_or_else(|| format!("Air mode `{input}` is not one of {}", options.join(", ")))
}

/// Normalizes a user-supplied Scarlett Line/Inst level against ALSA enum items.
pub fn normalize_inst_mode<'a>(input: &str, options: &'a [String]) -> Result<&'a str, String> {
    let q = input.trim().to_ascii_lowercase();
    options
        .iter()
        .find(|opt| {
            let l = opt.to_ascii_lowercase();
            l == q || (q == "instrument" && l == "inst")
        })
        .map(String::as_str)
        .ok_or_else(|| {
            format!(
                "input level `{input}` is not one of {}",
                options.join(", ")
            )
        })
}

/// Formats `on`/`off`/`true`/`false`/`toggle` flags for CLI hardware helpers.
pub fn parse_toggle(s: &str, current: Option<bool>) -> Result<bool, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Ok(true),
        "off" | "0" | "false" | "no" => Ok(false),
        "toggle" => current
            .map(|c| !c)
            .ok_or_else(|| "cannot toggle without current state".into()),
        other => Err(format!("expected on, off, or toggle, not `{other}`")),
    }
}

/// Parses Yeti X gain values like `"12db"`, `"12 dB"`, `"60%"`, or `"60"`.
/// Values ending in `db` are raw ALSA steps (0..=21 on Yeti X); `%` or bare
/// numbers are percentages (0..=100).
pub fn parse_yeti_gain(s: &str) -> Result<(u32, bool), String> {
    let raw = s.trim().to_ascii_lowercase();
    if let Some(db) = raw.strip_suffix("db") {
        let v: f64 = db
            .trim()
            .parse()
            .map_err(|_| format!("invalid gain `{s}`"))?;
        if v < 0.0 {
            return Err("gain dB must be >= 0".into());
        }
        return Ok((v.round() as u32, false));
    }
    let pct = raw.strip_suffix('%').unwrap_or(&raw).trim();
    let v: u32 = pct
        .parse()
        .map_err(|_| format!("invalid gain `{s}` (use e.g. 60% or 12db)"))?;
    if v > 100 {
        return Err("gain percent must be 0 to 100".into());
    }
    Ok((v, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from FROSTYARCH's Focusrite Scarlett Solo 4th Gen (card 5).
    const SCARLETT_SOLO_4TH: &str = "\
numid=4,iface=CARD,name='Firmware Version'
  ; type=INTEGER,access=r-------,values=1,min=0,max=0,step=0
  : values=2417
numid=6,iface=MIXER,name='Line In 1 Level Capture Enum'
  ; type=ENUMERATED,access=rw------,values=1,items=2
  ; Item #0 'Line'
  ; Item #1 'Inst'
  : values=0
numid=7,iface=MIXER,name='Line In 2 Air Capture Enum'
  ; type=ENUMERATED,access=rw------,values=1,items=3
  ; Item #0 'Off'
  ; Item #1 'Presence'
  ; Item #2 'Presence + Drive'
  : values=1
numid=8,iface=MIXER,name='Line In 2 Phantom Power Capture Switch'
  ; type=BOOLEAN,access=rw------,values=1
  : values=on
numid=9,iface=MIXER,name='PCM Input Capture Switch'
  ; type=ENUMERATED,access=rw------,values=1,items=2
  ; Item #0 'Direct'
  ; Item #1 'Mixer'
  : values=0
numid=22,iface=MIXER,name='Mix A Input 01 Playback Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=184,step=1
  : values=160
  | dBminmax-min=-80.00dB,max=12.00dB
numid=48,iface=MIXER,name='Direct Monitor Playback Switch'
  ; type=BOOLEAN,access=rw------,values=1
  : values=on
numid=51,iface=MIXER,name='Monitor Mix A Input 03 Playback Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=184,step=1
  : values=154
  | dBminmax-min=-80.00dB,max=12.00dB
numid=47,iface=MIXER,name='Sync Status'
  ; type=ENUMERATED,access=r-------,values=1,items=2
  ; Item #0 'Unlocked'
  ; Item #1 'Locked'
  : values=1
";

    /// Captured from FROSTYARCH's Logitech Yeti X (card 4).
    const YETI_X: &str = "\
numid=3,iface=MIXER,name='PCM Playback Switch'
  ; type=BOOLEAN,access=rw------,values=1
  : values=on
numid=4,iface=MIXER,name='PCM Playback Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=96,step=0
  : values=73
  | dBminmax-min=-96.00dB,max=0.00dB
numid=5,iface=MIXER,name='Mic Capture Switch'
  ; type=BOOLEAN,access=rw------,values=1
  : values=off
numid=6,iface=MIXER,name='Mic Capture Volume'
  ; type=INTEGER,access=rw---R--,values=1,min=0,max=21,step=0
  : values=9
  | dBminmax-min=0.00dB,max=21.00dB
";

    #[test]
    fn parses_frostyarch_scarlett_solo_and_yeti_x() {
        let sc = parse_scarlett(5, "Scarlett Solo 4th Gen", SCARLETT_SOLO_4TH);
        assert_eq!(sc.card, 5);
        assert_eq!(sc.firmware, Some(2417));
        assert!(sc.sync_locked);
        assert!(sc.phantom_48v);
        assert_eq!(sc.phantom_control.as_deref(), Some("Line In 2 Phantom Power Capture Switch"));
        assert_eq!(sc.air, "Presence");
        assert_eq!(sc.air_options, vec!["Off", "Presence", "Presence + Drive"]);
        // Solo 4th Gen does not expose Safe mode in the kernel driver.
        assert_eq!(sc.safe_mode, None);
        assert_eq!(sc.safe_control, None);
        assert_eq!(sc.inst_level.as_deref(), Some("Line"));
        assert!(sc.direct_monitor);
        assert_eq!(sc.direct_monitor_mix, Some(84));
        assert_eq!(sc.output_mix, Some(87));
        assert_eq!(sc.pcm_input.as_deref(), Some("Direct"));

        let yeti = parse_yeti(4, "Yeti X", YETI_X);
        assert!(yeti.muted);
        assert_eq!(yeti.gain, 9);
        assert_eq!(yeti.gain_min, 0);
        assert_eq!(yeti.gain_max, 21);
        assert_eq!(yeti.gain_db, Some(9.0));
        assert_eq!(yeti.gain_percent(), 43);
        assert_eq!(yeti.raw_for_percent(43), 9);
        assert_eq!(yeti.headphone_muted, Some(false));
        assert_eq!(yeti.headphone_percent, Some(76));
    }

    #[test]
    fn detects_safe_switch_on_models_that_expose_it() {
        let with_safe = format!(
            "{SCARLETT_SOLO_4TH}numid=60,iface=MIXER,name='Line In 1 Safe Capture Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=on\n"
        );
        let sc = parse_scarlett(5, "Scarlett 2i2 4th Gen", &with_safe);
        assert_eq!(
            sc.safe_control.as_deref(),
            Some("Line In 1 Safe Capture Switch")
        );
        assert_eq!(sc.safe_mode, Some(true));
    }

    #[test]
    fn normalizes_modes_and_gain_strings() {
        let air_opts = vec![
            "Off".to_string(),
            "Presence".to_string(),
            "Presence + Drive".to_string(),
        ];
        assert_eq!(normalize_air_mode("off", &air_opts).unwrap(), "Off");
        assert_eq!(
            normalize_air_mode("presence", &air_opts).unwrap(),
            "Presence"
        );
        assert_eq!(
            normalize_air_mode("drive", &air_opts).unwrap(),
            "Presence + Drive"
        );
        assert_eq!(
            normalize_air_mode("presence+drive", &air_opts).unwrap(),
            "Presence + Drive"
        );
        assert!(normalize_air_mode("turbo", &air_opts).is_err());

        let inst_opts = vec!["Line".to_string(), "Inst".to_string()];
        assert_eq!(normalize_inst_mode("instrument", &inst_opts).unwrap(), "Inst");
        assert_eq!(normalize_inst_mode("line", &inst_opts).unwrap(), "Line");
        assert!(normalize_inst_mode("mic", &inst_opts).is_err());

        assert_eq!(parse_yeti_gain("60%").unwrap(), (60, true));
        assert_eq!(parse_yeti_gain("45").unwrap(), (45, true));
        assert_eq!(parse_yeti_gain("12db").unwrap(), (12, false));
        assert_eq!(parse_yeti_gain("9 dB").unwrap(), (9, false));
        assert!(parse_yeti_gain("101%").is_err());
        assert!(parse_yeti_gain("-2db").is_err());
    }
}
