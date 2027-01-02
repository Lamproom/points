//! `~/.config/points/config.toml`. Every key has a default, so a missing
//! file is a working setup: no short names, no route, workspace 10 muted.
//!
//! ```toml
//! [device.arctis]
//! name = "Arctis"
//! sink = ["alsa_output.usb-SteelSeries_Arctis_Nova_Pro*"]
//! present = "headset"     # node (default), headset or always
//! coupler = "arctis"      # the Coupler device that says it is on
//!
//! [route]
//! output = ["arctis", "desk", "monitor"]
//! ```

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Presence {
    /// There while its node is: a Bluetooth sink, a USB card.
    #[default]
    Node,
    /// A node that stays while the headset on the other end is off (a
    /// wireless base station): Coupler, or the fallback probe, says
    /// whether the headset is on.
    Headset,
    /// Always there while its node is, and never asked.
    Always,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DeviceConfig {
    /// The short name the lamp, the pop-up and `points pick` use.
    pub name: String,
    /// `node.name` patterns for its output, first match wins (`*` is any
    /// run of characters).
    pub sink: Vec<String>,
    /// `node.name` patterns for its input.
    pub source: Vec<String>,
    pub present: Presence,
    /// With `present = "headset"`: a Coupler device whose id or name
    /// contains this (any case) says whether it is on.
    pub coupler: String,
    /// Plays to nowhere on purpose (the Agents sink). Never a fallback, and
    /// the lamp turns amber while it is the output.
    pub silent: bool,
    /// A glyph name: speaker, headphones, headset, monitor, mic. Empty
    /// guesses from the device.
    pub icon: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct RouteConfig {
    /// Device keys in order: the first one present is where sound goes
    /// when a device comes or goes. Empty: Points never moves the output.
    pub output: Vec<String>,
    /// The same for the microphone.
    pub input: Vec<String>,
}

/// `[[rule]]`: sends a stream to a device by its app, media role or
/// workspace. Every key given must match; the first rule that does wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Rule {
    /// The app's name (`application.name`, else its binary), `*` globs,
    /// any case.
    pub app: String,
    /// `media.role`: Music, Movie, Game, Communication, Notification...
    pub role: String,
    /// The workspace (id or name) its window is on.
    pub workspace: String,
    /// For apps that record: send them to an input instead.
    pub input: bool,
    /// The device key it goes to.
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresenceConfig {
    /// Whether to hear the headset from Coupler, over its daemon's socket;
    /// empty for not.
    pub coupler: String,
    /// What to run when Coupler is not there: `headsetcontrol`, or empty
    /// for nothing.
    pub fallback: String,
    /// Seconds between fallback probes, at least 10.
    pub every: u64,
}

impl Default for PresenceConfig {
    fn default() -> Self {
        PresenceConfig {
            coupler: "coupler".into(),
            fallback: "headsetcontrol".into(),
            every: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspacesConfig {
    /// Workspaces (id or name) whose apps play to nowhere. `points
    /// mute-workspace` changes the live set, which is kept across restarts.
    pub muted: Vec<String>,
    /// Where their apps go: a device key (the Agents sink), `mute` to mute
    /// them instead, or empty for the first `silent` device, else muting.
    pub to: String,
    /// Cgroup path globs (`*`) whose playback streams are held even with no
    /// window. Empty by default.
    pub muted_cgroups: Vec<String>,
    /// Hold playback streams whose process or an ancestor was launched
    /// through `xvfb-run`.
    pub mute_xvfb: bool,
}

impl Default for WorkspacesConfig {
    fn default() -> Self {
        WorkspacesConfig {
            muted: vec!["10".into()],
            to: String::new(),
            muted_cgroups: vec![],
            mute_xvfb: true,
        }
    }
}

impl WorkspacesConfig {
    /// The device key held apps are sent to, or `None` to mute them.
    pub fn sink_key<'c>(&'c self, cfg: &'c Config) -> Option<&'c str> {
        match self.to.as_str() {
            "mute" => None,
            "" => cfg
                .device
                .iter()
                .find(|(_, d)| d.silent && !d.sink.is_empty())
                .map(|(k, _)| k.as_str()),
            key => Some(key),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VolumeConfig {
    /// Percent per `points vol up` and per key in the drawer.
    pub step: u32,
    /// The most a key or slider sets, in percent.
    pub max: u32,
}

impl Default for VolumeConfig {
    fn default() -> Self {
        VolumeConfig { step: 5, max: 100 }
    }
}

/// `[meeting]`: where sound goes while a meeting is on (Logbook records
/// one), and the checks before one (Timetable's next event).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MeetingConfig {
    /// Device keys for the output during a meeting, the first one present
    /// wins; empty leaves the output alone.
    pub output: Vec<String>,
    /// The same for the microphone.
    pub input: Vec<String>,
    /// Follow Logbook: a meeting it records is on air.
    pub logbook: bool,
    /// Check the meeting devices and the mic before a Timetable meeting
    /// with a link.
    pub timetable: bool,
}

impl Default for MeetingConfig {
    fn default() -> Self {
        MeetingConfig {
            output: vec![],
            input: vec![],
            logbook: true,
            timetable: true,
        }
    }
}

/// `[cards]`: route changes as notifications (Telegraph's cards), with an
/// action that undoes them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CardsConfig {
    /// A card when Points moves the output or input on its own.
    pub route: bool,
    /// Optional sender override taking `notify-send` flags. Empty (or legacy
    /// `"notify-send"`) sends natively over D-Bus `org.freedesktop.Notifications`.
    pub program: String,
}

impl Default for CardsConfig {
    fn default() -> Self {
        CardsConfig {
            route: true,
            program: String::new(),
        }
    }
}

/// `[duck]`: music turned down while a voice stream plays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DuckConfig {
    /// Music plays at this percent of its volume during a call; 100 turns
    /// ducking off.
    pub percent: u32,
    /// `media.role`s that are voice (`*` globs, any case).
    pub voice_roles: Vec<String>,
    /// Apps that are voice whatever their role: the meeting app.
    pub voice_apps: Vec<String>,
    /// `media.role`s that are music.
    pub music_roles: Vec<String>,
    /// Apps that are music whatever their role: the players.
    pub music_apps: Vec<String>,
}

impl Default for DuckConfig {
    fn default() -> Self {
        DuckConfig {
            percent: 30,
            voice_roles: vec!["Communication".into(), "Phone".into()],
            voice_apps: vec![],
            music_roles: vec!["Music".into()],
            music_apps: vec![],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OsdConfig {
    /// How long the pop-up stays after the last change, in milliseconds.
    pub timeout_ms: u64,
    /// `bottom` or `top`.
    pub position: String,
    /// Pixels from that edge.
    pub margin: i32,
}

impl Default for OsdConfig {
    fn default() -> Self {
        OsdConfig {
            timeout_ms: 1400,
            position: "bottom".into(),
            margin: 96,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DrawerConfig {
    pub width: f64,
    pub max_height: f64,
    pub gap: f64,
}

impl Default for DrawerConfig {
    fn default() -> Self {
        DrawerConfig {
            width: 440.0,
            max_height: 0.8,
            gap: 8.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BarConfig {
    /// The bar's layer namespace, to place the drawer next to it.
    pub namespace: String,
    /// Show the output volume percentage beside the device name.
    pub show_volume: bool,
}

impl Default for BarConfig {
    fn default() -> Self {
        BarConfig {
            namespace: "waybar".into(),
            show_volume: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeConfig {
    pub font: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub device: BTreeMap<String, DeviceConfig>,
    pub route: RouteConfig,
    pub meeting: MeetingConfig,
    #[serde(rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    pub presence: PresenceConfig,
    pub workspaces: WorkspacesConfig,
    pub volume: VolumeConfig,
    pub duck: DuckConfig,
    pub cards: CardsConfig,
    pub osd: OsdConfig,
    pub drawer: DrawerConfig,
    pub bar: BarConfig,
    pub theme: ThemeConfig,
}

/// `*` matches any run of characters, everything else itself.
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

impl Config {
    /// Reads the config; a broken one gives the defaults and says why.
    pub fn load() -> (Config, Option<String>) {
        let path = crate::paths::config_file();
        match std::fs::read_to_string(&path) {
            Ok(text) => match Config::parse(&text) {
                Ok(c) => (c, None),
                Err(e) => (Config::default(), Some(e)),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), None),
            Err(e) => (
                Config::default(),
                Some(format!("cannot read {}: {e}", path.display())),
            ),
        }
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.message().to_string())?;
        for key in c.route.output.iter().chain(&c.route.input) {
            if !c.device.contains_key(key) {
                return Err(format!(
                    "[route] names `{key}`, which no [device.{key}] defines"
                ));
            }
        }
        for (key, list, sink) in [
            ("output", &c.meeting.output, true),
            ("input", &c.meeting.input, false),
        ] {
            for k in list {
                let ok = c.device.get(k).is_some_and(|d| {
                    !d.silent && !(if sink { &d.sink } else { &d.source }).is_empty()
                });
                if !ok {
                    return Err(format!(
                        "[meeting] {key} names `{k}`, which needs a [device.{k}] with a {} that is not silent",
                        if sink { "sink" } else { "source" }
                    ));
                }
            }
        }
        for (i, r) in c.rules.iter().enumerate() {
            let n = i + 1;
            if r.app.is_empty() && r.role.is_empty() && r.workspace.is_empty() {
                return Err(format!(
                    "rule {n} matches nothing: give it an app, a role or a workspace"
                ));
            }
            let has = c.device.get(&r.to).is_some_and(|d| {
                if r.input {
                    !d.source.is_empty()
                } else {
                    !d.sink.is_empty()
                }
            });
            if !has {
                return Err(format!(
                    "rule {n} sends to `{}`, which needs a [device.{}] with a {}",
                    r.to,
                    r.to,
                    if r.input { "source" } else { "sink" }
                ));
            }
        }
        let to = c.workspaces.to.as_str();
        if !to.is_empty() && to != "mute" && c.device.get(to).is_none_or(|d| d.sink.is_empty()) {
            return Err(format!(
                "[workspaces] to = `{to}` needs a [device.{to}] with a sink, or `mute`"
            ));
        }
        for key in &c.route.output {
            if c.device[key].silent {
                return Err(format!(
                    "[route] output names `{key}`, which is silent: it can never be a fallback"
                ));
            }
        }
        Ok(c)
    }

    /// The configured device whose patterns match this node, if any.
    pub fn device_for(&self, name: &str, output: bool) -> Option<&str> {
        self.device.iter().find_map(|(key, d)| {
            let pats = if output { &d.sink } else { &d.source };
            pats.iter().any(|p| glob(p, name)).then_some(key.as_str())
        })
    }

    pub fn fallback_every(&self) -> u64 {
        self.presence.every.max(10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob(
            "alsa_output.usb-SteelSeries*",
            "alsa_output.usb-SteelSeries_Arctis-00.analog-stereo"
        ));
        assert!(glob("bluez_output.28_9A*", "bluez_output.28_9A_4B.1"));
        assert!(glob(
            "*Line1__sink",
            "alsa_output.usb-Focusrite.HiFi__Line1__sink"
        ));
        assert!(glob("a*b*c", "a-xx-b-yy-c"));
        assert!(!glob("a*b*c", "a-xx-c-yy-b"));
        assert!(glob("agents_mute", "agents_mute"));
        assert!(!glob("agents_mute", "agents_mute2"));
        assert!(!glob("ab*ba", "aba"));
    }

    #[test]
    fn defaults_and_checks() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.workspaces.muted, vec!["10"]);
        assert!(c.workspaces.muted_cgroups.is_empty());
        assert!(c.workspaces.mute_xvfb);
        assert_eq!(c.volume.step, 5);
        let c = Config::parse(
            "[workspaces]\nmuted_cgroups = [\"*app-t3code-agents.slice*\", \"*switchyard-*\"]\nmute_xvfb = false",
        )
        .unwrap();
        assert_eq!(
            c.workspaces.muted_cgroups,
            vec!["*app-t3code-agents.slice*", "*switchyard-*"]
        );
        assert!(!c.workspaces.mute_xvfb);
        assert!(Config::parse("[route]\noutput = [\"x\"]").is_err());
        assert!(
            Config::parse(
                "[device.a]\nsink = [\"agents_mute\"]\nsilent = true\n[route]\noutput = [\"a\"]"
            )
            .unwrap_err()
            .contains("silent")
        );
        assert!(Config::parse("[device.a]\nsnk = []").is_err());
        assert!(Config::parse("[workspaces]\nto = \"nope\"").is_err());
        assert!(
            Config::parse("[[rule]]\nto = \"x\"")
                .unwrap_err()
                .contains("matches nothing")
        );
        assert!(
            Config::parse(
                "[device.d]\nsink = [\"d\"]\n[[rule]]\napp = \"zoom\"\ninput = true\nto = \"d\""
            )
            .unwrap_err()
            .contains("source")
        );
        let c = Config::parse("[device.agents]\nsink = [\"agents_mute\"]\nsilent = true").unwrap();
        assert_eq!(c.workspaces.sink_key(&c), Some("agents"));
        let c = Config::parse(
            "[device.agents]\nsink = [\"agents_mute\"]\nsilent = true\n[workspaces]\nto = \"mute\"",
        )
        .unwrap();
        assert_eq!(c.workspaces.sink_key(&c), None);
        let c = Config::parse(
            "[device.arctis]\nname = \"Arctis\"\nsink = [\"alsa_output.usb-Steel*\"]\npresent = \"headset\"\ncoupler = \"arctis\"\n[route]\noutput = [\"arctis\"]\n[presence]\nevery = 2",
        )
        .unwrap();
        assert_eq!(c.device["arctis"].present, Presence::Headset);
        assert_eq!(
            c.device_for("alsa_output.usb-SteelSeries_X", true),
            Some("arctis")
        );
        assert_eq!(c.device_for("alsa_output.usb-SteelSeries_X", false), None);
        assert_eq!(c.fallback_every(), 10);
    }
}

#[cfg(test)]
mod example {
    #[test]
    fn the_example_config_parses() {
        let c =
            super::Config::parse(include_str!("../../../packaging/examples/config.toml")).unwrap();
        assert_eq!(c.route.output, ["headset", "speakers", "tv"]);
    }
}
