//! WirePlumber's own state files, read and never written:
//! `default-nodes` (the stack of devices it falls back through) and
//! `stream-properties` (the volume and mute it gives each app's next
//! stream). Both are GKeyFile text in `$XDG_STATE_HOME/wireplumber/`.

use serde::{Deserialize, Serialize};

/// GKeyFile keys as WirePlumber escapes them: a space is `\s`, `=` is
/// `\e`, `[` and `]` are `\o` and `\c`, a backslash is doubled.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('e') => out.push('='),
            Some('o') => out.push('['),
            Some('c') => out.push(']'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// The `key=value` lines of one `[section]`.
fn section<'t>(text: &'t str, name: &str) -> Vec<(&'t str, &'t str)> {
    let mut inside = false;
    let mut out = vec![];
    for line in text.lines() {
        let line = line.trim_end();
        if line.starts_with('[') && line.ends_with(']') {
            inside = &line[1..line.len() - 1] == name;
            continue;
        }
        if !inside || line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            out.push((k, v));
        }
    }
    out
}

/// The fallback stack for `audio.sink` (or `audio.source`): the configured
/// default first, then `.0`, `.1` and on, stopping at the first gap as
/// WirePlumber does. When the configured device leaves, the first one in
/// this list that is there becomes the default.
pub fn fallback_stack(text: &str, kind: &str) -> Vec<String> {
    let lines = section(text, "default-nodes");
    let base = format!("default.configured.{kind}");
    let get = |key: &str| {
        lines
            .iter()
            .find(|(k, _)| unescape(k) == key)
            .map(|(_, v)| v.to_string())
    };
    let mut out = vec![];
    let mut key = base.clone();
    let mut i = 0;
    while let Some(v) = get(&key) {
        out.push(v);
        key = format!("{base}.{i}");
        i += 1;
    }
    out
}

/// One app's (or role's) stored stream settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Stored {
    /// Stored for a recording stream rather than a playing one.
    pub input: bool,
    /// What it is stored under: `application.name`, `application.id` or
    /// `media.role`.
    pub key: String,
    pub value: String,
    pub mute: bool,
}

/// Every stream entry in `stream-properties`.
pub fn stream_properties(text: &str) -> Vec<Stored> {
    let mut out = vec![];
    for (k, v) in section(text, "stream-properties") {
        let k = unescape(k);
        let Some((class, rest)) = k.split_once(':') else {
            continue;
        };
        let input = match class {
            "Output/Audio" => false,
            "Input/Audio" => true,
            _ => continue,
        };
        let Some((key, value)) = rest.split_once(':') else {
            continue;
        };
        let json: serde_json::Value = serde_json::from_str(v).unwrap_or_default();
        out.push(Stored {
            input,
            key: key.to_string(),
            value: value.to_string(),
            mute: json.get("mute").and_then(|m| m.as_bool()).unwrap_or(false),
        });
    }
    out
}

/// The apps WirePlumber will start muted.
pub fn start_muted(text: &str) -> Vec<Stored> {
    stream_properties(text)
        .into_iter()
        .filter(|s| s.mute)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODES: &str = "[default-nodes]
default.configured.audio.sink=desk
default.configured.audio.source=yeti
default.configured.audio.sink.0=hdmi
default.configured.audio.sink.2=agents_mute
default.configured.audio.sink.1=arctis
default.configured.audio.sink.4=orphan
";

    #[test]
    fn the_fallback_stack_in_order() {
        assert_eq!(
            fallback_stack(NODES, "audio.sink"),
            ["desk", "hdmi", "arctis", "agents_mute"]
        );
        assert_eq!(fallback_stack(NODES, "audio.source"), ["yeti"]);
        assert!(fallback_stack("", "audio.sink").is_empty());
    }

    #[test]
    fn stored_mutes() {
        let text = r#"[stream-properties]
Audio/Sink:node.name:auto_null={"mute":true}
Output/Audio:media.role:Notification={"mute":false, "volume":1.000000}
Output/Audio:application.name:Detour\s33={"mute":true, "volume":1.000000}
Output/Audio:application.id:mpv={"channelMap":["FL", "FR"], "mute":true}
Input/Audio:application.name:Google\sChrome\sinput={"mute":true}
Output/Audio:application.name:a\eb:c={"mute":false}
"#;
        let all = stream_properties(text);
        assert_eq!(all.len(), 5, "{all:?}");
        assert_eq!(all[3].value, "Google Chrome input");
        assert_eq!(all[4].value, "a=b:c");
        let muted = start_muted(text);
        let names: Vec<&str> = muted.iter().map(|s| s.value.as_str()).collect();
        assert_eq!(names, ["Detour 33", "mpv", "Google Chrome input"]);
        assert_eq!(muted[1].key, "application.id");
        assert!(muted[2].input);
    }
}
