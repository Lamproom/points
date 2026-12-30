//! What the daemon tells the bar, the drawer and the CLI: every output and
//! input, every app stream with its workspace, the defaults, the lamp's
//! level and the last of the route log.

use crate::config::Config;
use crate::graph::{Class, Graph, Node};
use crate::route::{self, Present};
use crate::wsmute::{self, Ledger, Procs, Windows};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Sound goes where you can hear it.
    #[default]
    Quiet,
    /// You muted the output.
    Muted,
    /// Sound goes somewhere you cannot hear (a silent sink, a device that
    /// is off, or nothing), or the config is broken and routes nothing.
    Amber,
    /// No daemon, or no PipeWire.
    Offline,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Quiet => "quiet",
            Level::Muted => "muted",
            Level::Amber => "amber",
            Level::Offline => "offline",
        }
    }
}

/// An output or an input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Endpoint {
    pub id: u32,
    /// `node.name`.
    pub name: String,
    /// The short name from the config, else the device's own.
    pub label: String,
    /// The device's own description.
    pub description: String,
    /// Its `[device.<key>]`, when the config names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// 0.0 to 1.0 (or above, when boosted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    pub muted: bool,
    pub default: bool,
    pub bluetooth: bool,
    pub silent: bool,
    /// Whether the thing on the other end is on: `None` while unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present: Option<bool>,
    /// Its port has nothing on the other end: an HDMI monitor asleep or
    /// unplugged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asleep: bool,
    /// speaker, headphones, headset, monitor, bluetooth, silent or mic.
    pub icon: String,
}

impl Endpoint {
    /// The volume as a whole percent.
    pub fn percent(&self) -> Option<u32> {
        self.volume.map(|v| (v * 100.0).round().max(0.0) as u32)
    }
}

/// An app playing or recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct App {
    pub id: u32,
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The workspace of its window, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    pub muted: bool,
    /// Held because its windows are on a muted workspace: sent to the
    /// silent sink, or muted.
    pub held: bool,
    /// Turned down under a voice stream (`[duck]`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ducked: bool,
    /// Held, and playing for now because you hold to listen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub listening: bool,
    pub capture: bool,
    /// The short name of where it plays (or records from).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// It plays where nobody hears it (see [`Snapshot::nowhere`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
    /// The PipeWire id of where it plays (or records from).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<u32>,
    /// It asked for that device itself (an agent's `PULSE_SINK`), so
    /// playing there is on purpose.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asked: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// The device this app was sent to and keeps going to, by its short
    /// name: `points move` or the drawer's device chip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<String>,
}

/// An app WirePlumber will start muted: its `stream-properties` entry says
/// so.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StartMuted {
    /// The app's name (or role) it is stored under.
    pub app: String,
    /// `application.name`, `application.id` or `media.role`.
    pub key: String,
    /// Its recording stream, not its playing one.
    pub input: bool,
    /// Who muted it, when Points knows: `workspace` (a muted workspace,
    /// before holds sent apps to the silent sink) or `you` (muted through
    /// Points). Empty: some other mixer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub by: String,
    /// `points unmute` is clearing it now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clearing: bool,
}

/// One line of the route log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LogLine {
    /// Unix milliseconds.
    pub at: u64,
    /// out, in, mute or workspace.
    pub kind: String,
    /// What changed: where sound goes now, or what was muted.
    pub what: String,
    /// Why: you picked it, a device came on or left, a workspace rule.
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Snapshot {
    pub outputs: Vec<Endpoint>,
    pub inputs: Vec<Endpoint>,
    pub apps: Vec<App>,
    pub level: Level,
    /// Where headset presence comes from: `coupler`, `fallback`
    /// (headsetcontrol) or `none`.
    pub presence: String,
    pub muted_workspaces: Vec<String>,
    pub log: Vec<LogLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_error: Option<String>,
    /// The PipeWire graph is being read.
    pub live: bool,
    /// Apps playing where nobody hears them, in a few words each ("Bulwark
    /// plays to Agents"): a silent sink, a device that is off, a monitor
    /// asleep, or nothing. Held apps are left out: that is on purpose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nowhere: Vec<String>,
    /// The apps WirePlumber will start muted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub start_muted: Vec<StartMuted>,
    /// A meeting is on air: Logbook records one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub meeting: bool,
    /// What is wrong for the meeting Timetable says starts soon ("Standup
    /// at 14:00: the mic is muted").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<String>,
    /// Native ALSA hardware interfaces and Coupler-bridged Arctis tuning.
    #[serde(default)]
    pub hardware: crate::hardware::HardwareState,
}

impl Snapshot {
    pub fn output(&self) -> Option<&Endpoint> {
        self.outputs.iter().find(|e| e.default)
    }

    pub fn input(&self) -> Option<&Endpoint> {
        self.inputs.iter().find(|e| e.default)
    }

    /// Why the lamp is amber, in a few words.
    pub fn amber_reason(&self) -> Option<String> {
        if self.level != Level::Amber {
            return None;
        }
        if self.meeting && self.input().is_some_and(|i| i.muted) {
            return Some("You're muted, and a meeting is on air".into());
        }
        if let Some(p) = &self.preflight {
            return Some(p.clone());
        }
        if let Some(e) = &self.config_error {
            return Some(format!("Config problem, nothing is routed: {e}"));
        }
        let out = match self.output() {
            None => Some("No output device".to_string()),
            Some(o) if o.silent => Some(format!("{} plays to nowhere", o.label)),
            Some(o) if o.present == Some(false) => Some(format!("{} is off", o.label)),
            Some(o) if o.asleep => Some(format!("{} is asleep or unplugged", o.label)),
            Some(_) => None,
        };
        out.or_else(|| {
            let first = self.nowhere.first()?;
            Some(match self.nowhere.len() {
                1 => first.clone(),
                n => format!("{first}, and {} more", n - 1),
            })
        })
    }
}

/// A glyph name for a device.
pub fn icon_for(cfg: &Config, key: Option<&str>, n: &Node) -> String {
    if let Some(icon) = key
        .and_then(|k| cfg.device.get(k))
        .map(|d| {
            if d.silent {
                "silent".to_string()
            } else {
                d.icon.clone()
            }
        })
        .filter(|i| !i.is_empty())
    {
        return icon;
    }
    if n.is(Class::Source) {
        return "mic".into();
    }
    let form = n.form.to_lowercase();
    if n.bluetooth {
        "bluetooth".into()
    } else if form.contains("headset") {
        "headset".into()
    } else if form.contains("headphone") {
        "headphones".into()
    } else if n.name.contains("hdmi") || n.description.contains("HDMI") {
        "monitor".into()
    } else {
        "speaker".into()
    }
}

/// Apps sent to a device: whether it is the app's recording stream, and its
/// name, to the device's `node.name`. An app that plays and records has two.
pub type Picks = BTreeMap<(bool, String), String>;

/// Everything the daemon knows, for [`build`].
pub struct World<'a> {
    pub cfg: &'a Config,
    pub graph: &'a Graph,
    pub present: &'a Present,
    pub windows: &'a Windows,
    pub ledger: &'a Ledger,
    /// Apps muted through Points at your word (the drawer, `points mute`).
    pub asked: &'a BTreeSet<String>,
    /// Stored mutes being cleared now, by app name.
    pub clearing: &'a BTreeSet<String>,
    /// WirePlumber's stored mutes.
    pub stored: &'a [crate::wpstate::Stored],
    pub listening: &'a BTreeSet<u32>,
    /// Streams ducked now.
    pub ducked: &'a BTreeSet<u32>,
    pub muted: &'a BTreeSet<String>,
    pub procs: &'a dyn Procs,
    /// Pre-resolved stream PID to window workspaces, when already computed
    /// for this pass.
    pub owners: Option<&'a wsmute::Owners>,
    pub picks: &'a Picks,
    pub presence: &'a str,
    pub log: &'a [LogLine],
    pub config_error: Option<String>,
    pub live: bool,
    pub meeting: bool,
    /// The meeting Timetable says starts soon.
    pub upcoming: Option<&'a crate::preflight::Upcoming>,
    /// Native ALSA hardware controls and Arctis state.
    pub hardware: &'a crate::hardware::HardwareState,
}

/// Builds one device's [`Endpoint`] directly from the graph without walking
/// streams or `/proc`.
pub fn endpoint_for(
    cfg: &Config,
    graph: &Graph,
    present: &Present,
    n: &Node,
    class: Class,
) -> Endpoint {
    let output = class == Class::Sink;
    let key = cfg.device_for(&n.name, output).map(String::from);
    let level = graph.level(n);
    let dev = key.as_deref().and_then(|k| cfg.device.get(k));
    Endpoint {
        id: n.id,
        name: n.name.clone(),
        label: route::short(cfg, key.as_deref(), Some(n)),
        description: n.label(),
        volume: level.as_ref().and_then(|l| l.volume()),
        muted: level.is_some_and(|l| l.mute),
        default: graph.current(class).is_some_and(|d| d.id == n.id),
        bluetooth: n.bluetooth,
        silent: dev.is_some_and(|d| d.silent),
        present: key
            .as_deref()
            .and_then(|k| present.get(k).copied().flatten()),
        asleep: graph.available(n) == Some(false),
        icon: icon_for(cfg, key.as_deref(), n),
        key,
    }
}

fn endpoint(w: &World, n: &Node, class: Class) -> Endpoint {
    endpoint_for(w.cfg, w.graph, w.present, n, class)
}

/// Endpoints in a stable order: the route's in its order, then the other
/// configured ones, then the rest, each by label.
fn ordered(w: &World, class: Class) -> Vec<Endpoint> {
    let mut list: Vec<Endpoint> = w.graph.of(class).map(|n| endpoint(w, n, class)).collect();
    let route = if class == Class::Sink {
        &w.cfg.route.output
    } else {
        &w.cfg.route.input
    };
    let rank = |e: &Endpoint| match e.key.as_deref() {
        Some(k) => route.iter().position(|x| x == k).unwrap_or(1000),
        None => 2000,
    };
    list.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then(a.label.cmp(&b.label))
            .then(a.id.cmp(&b.id))
    });
    list
}

pub fn build(w: World) -> Snapshot {
    let outputs = ordered(&w, Class::Sink);
    let inputs = ordered(&w, Class::Source);
    let mut apps: Vec<App> = w
        .graph
        .nodes
        .values()
        .filter(|n| n.is(Class::Playback) || n.is(Class::Capture))
        .map(|n| {
            let capture = n.is(Class::Capture);
            let level = w.graph.level(n);
            let pid = w.graph.stream_pid(n);
            let to = w.graph.target(n);
            let target = to.map(|t| {
                let key = w.cfg.device_for(&t.name, !capture);
                route::short(w.cfg, key, Some(t))
            });
            App {
                id: n.id,
                app: n.app_name().to_string(),
                pid,
                workspace: pid.and_then(|p| match w.owners {
                    Some(map) => map
                        .get(&p)
                        .and_then(Option::as_deref)
                        .and_then(wsmute::workspace_from),
                    None => wsmute::workspace_of(w.windows, p, w.procs),
                }),
                volume: level.as_ref().and_then(|l| l.volume()),
                muted: level.is_some_and(|l| l.mute),
                held: w.ledger.ours.contains(&n.id),
                listening: w.listening.contains(&n.id),
                ducked: w.ducked.contains(&n.id),
                capture,
                target,
                target_id: to.map(|t| t.id),
                lost: false,
                asked: to.is_some_and(|t| {
                    !n.wants.is_empty() && (n.wants == t.name || n.wants == t.serial.to_string())
                }),
                running: n.state == "running",
                role: n.role.clone(),
                pinned: w
                    .picks
                    .get(&(capture, n.app_name().to_string()))
                    .map(|name| {
                        let class = if capture { Class::Source } else { Class::Sink };
                        let node = w.graph.by_name(class, name);
                        let key = w.cfg.device_for(name, !capture);
                        if key.is_some() || node.is_some() {
                            route::short(w.cfg, key, node)
                        } else {
                            name.clone()
                        }
                    }),
            }
        })
        .collect();
    apps.sort_by(|a, b| {
        a.capture
            .cmp(&b.capture)
            .then(a.app.to_lowercase().cmp(&b.app.to_lowercase()))
            .then(a.id.cmp(&b.id))
    });
    let nowhere = nowhere(&mut apps, &outputs);
    let out = outputs.iter().find(|e| e.default);
    let mic_muted = inputs.iter().any(|e| e.default && e.muted);
    let preflight = w.upcoming.and_then(|up| {
        let wrong = crate::preflight::problem(w.cfg, &outputs, &inputs)?;
        let at = crate::journal::clock(up.start.max(0) as u64 * 1000);
        Some(format!("{} at {at}: {wrong}", up.title))
    });
    let level = if !w.live {
        Level::Offline
    } else if (w.meeting && mic_muted) || preflight.is_some() || w.config_error.is_some() {
        Level::Amber
    } else {
        match out {
            None => Level::Amber,
            Some(o) if o.silent || o.present == Some(false) || o.asleep => Level::Amber,
            _ if !nowhere.is_empty() => Level::Amber,
            Some(o) if o.muted => Level::Muted,
            Some(_) => Level::Quiet,
        }
    };
    Snapshot {
        outputs,
        inputs,
        apps,
        level,
        presence: w.presence.to_string(),
        muted_workspaces: w.muted.iter().cloned().collect(),
        log: w.log.to_vec(),
        config_error: w.config_error,
        live: w.live,
        meeting: w.meeting,
        preflight,
        hardware: w.hardware.clone(),
        nowhere,
        start_muted: w
            .stored
            .iter()
            .filter(|st| st.mute)
            .map(|st| StartMuted {
                app: st.value.clone(),
                key: st.key.clone(),
                input: st.input,
                clearing: w.clearing.contains(&st.value),
                by: if w.ledger.apps.contains(&st.value) {
                    "workspace".into()
                } else if w.asked.contains(&st.value) {
                    "you".into()
                } else {
                    String::new()
                },
            })
            .collect(),
    }
}

/// The apps playing where nobody hears them. Only running streams count,
/// and held ones (a muted workspace's) are left out.
fn nowhere(apps: &mut [App], outputs: &[Endpoint]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for a in apps.iter_mut() {
        if a.capture || !a.running || a.held || a.muted {
            continue;
        }
        let dev = a
            .target_id
            .and_then(|id| outputs.iter().find(|e| e.id == id));
        let why = match dev {
            None => format!("{} plays to nothing", a.app),
            Some(e) if e.silent && a.asked => continue,
            Some(e) if e.silent => format!("{} plays to {}", a.app, e.label),
            Some(e) if e.present == Some(false) => {
                format!("{} plays to {}, which is off", a.app, e.label)
            }
            Some(e) if e.asleep => format!("{} plays to {}, which is asleep", a.app, e.label),
            Some(_) => continue,
        };
        a.lost = true;
        if !out.contains(&why) {
            out.push(why);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::Heard;

    #[test]
    fn apps_playing_into_nowhere() {
        let ep = |id: u32, label: &str| Endpoint {
            id,
            label: label.into(),
            ..Default::default()
        };
        let outputs = vec![
            Endpoint {
                default: true,
                ..ep(1, "Desk")
            },
            Endpoint {
                silent: true,
                ..ep(2, "Agents")
            },
            Endpoint {
                asleep: true,
                ..ep(3, "Monitor")
            },
            Endpoint {
                present: Some(false),
                ..ep(4, "Arctis")
            },
        ];
        let app = |id: u32, name: &str, to: Option<u32>| App {
            id,
            app: name.into(),
            target_id: to,
            running: true,
            ..Default::default()
        };
        let mut apps = vec![
            app(10, "mpv", Some(1)),
            app(11, "Game", Some(2)),
            app(12, "Film", Some(3)),
            app(13, "Call", Some(4)),
            app(14, "Lost", None),
            App {
                held: true,
                ..app(15, "Bulwark", Some(2))
            },
            App {
                running: false,
                ..app(16, "Paused", Some(2))
            },
            App {
                asked: true,
                ..app(17, "headless test", Some(2))
            },
        ];
        let n = nowhere(&mut apps, &outputs);
        assert!(!apps[0].lost && apps[1].lost && !apps[5].lost);
        assert_eq!(
            n,
            [
                "Game plays to Agents",
                "Film plays to Monitor, which is asleep",
                "Call plays to Arctis, which is off",
                "Lost plays to nothing"
            ]
        );
        let s = Snapshot {
            outputs,
            level: Level::Amber,
            nowhere: n,
            ..Default::default()
        };
        assert_eq!(
            s.amber_reason().unwrap(),
            "Game plays to Agents, and 3 more"
        );
    }

    struct NoProcs;
    impl Procs for NoProcs {
        fn exe(&self, _: u32) -> Option<String> {
            None
        }
        fn parent(&self, _: u32) -> Option<u32> {
            None
        }
    }

    #[test]
    fn the_desk_as_the_drawer_sees_it() {
        let cfg = Config::parse(
            "[device.desk]\nname = \"Desk\"\nsink = [\"*Scarlett*Line1__sink\"]\n[device.arctis]\nname = \"Arctis\"\nsink = [\"*Arctis*\"]\npresent = \"headset\"\ncoupler = \"arctis\"\n[device.agents]\nname = \"Agents\"\nsink = [\"agents_mute\"]\nsilent = true",
        )
        .unwrap();
        let mut g = Graph::new();
        let first: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../fixtures/pw-dump.json")).unwrap();
        g.apply(&first);
        let heard: Heard = [("arctis".to_string(), false)].into();
        let present = route::presence(&cfg, &g, &heard);
        let s = build(World {
            cfg: &cfg,
            graph: &g,
            present: &present,
            windows: &Windows::new(),
            ledger: &Ledger::default(),
            asked: &BTreeSet::new(),
            clearing: &BTreeSet::new(),
            stored: &[],
            listening: &BTreeSet::new(),
            ducked: &BTreeSet::new(),
            muted: &["10".to_string()].into(),
            procs: &NoProcs,
            owners: None,
            picks: &Picks::new(),
            presence: "coupler",
            log: &[],
            config_error: None,
            live: true,
            meeting: false,
            upcoming: None,
            hardware: &crate::hardware::HardwareState::default(),
        });
        let labels: Vec<&str> = s.outputs.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(&labels[..3], &["Agents", "Arctis", "Desk"]);
        let out = s.output().unwrap();
        assert_eq!((out.label.as_str(), out.percent()), ("Desk", Some(50)));
        assert_eq!(s.level, Level::Quiet);
        let arctis = &s.outputs[1];
        assert_eq!(
            (arctis.present, arctis.muted, arctis.icon.as_str()),
            (Some(false), true, "speaker")
        );
        assert_eq!(s.outputs[0].icon, "silent");
        assert_eq!(s.input().unwrap().label, "Yeti X");
        assert_eq!(s.input().unwrap().percent(), Some(64));
    }
}

/// The endpoint a name means: its PipeWire id, its `[device.<key>]`, its
/// short name, its node name, then the first whose names start with or
/// contain every word of it, any case.
pub fn find<'e>(list: &'e [Endpoint], name: &str) -> Option<&'e Endpoint> {
    let q = name.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    if let Ok(id) = q.parse::<u32>()
        && let Some(e) = list.iter().find(|e| e.id == id)
    {
        return Some(e);
    }
    let exact = |e: &&Endpoint| {
        e.key.as_deref().is_some_and(|k| k.to_lowercase() == q)
            || e.label.to_lowercase() == q
            || e.name.to_lowercase() == q
    };
    let starts = |e: &&Endpoint| {
        e.label.to_lowercase().starts_with(&q) || e.description.to_lowercase().starts_with(&q)
    };
    let words = |e: &&Endpoint| {
        let hay = format!(
            "{} {} {} {}",
            e.key.as_deref().unwrap_or(""),
            e.label,
            e.description,
            e.name
        )
        .to_lowercase();
        q.split_whitespace().all(|w| hay.contains(w))
    };
    list.iter()
        .find(exact)
        .or_else(|| list.iter().find(starts))
        .or_else(|| list.iter().find(words))
}

/// The app a name means: its PipeWire id, its name in any case, then the
/// first whose name contains it.
pub fn find_app<'a>(apps: &'a [App], name: &str) -> Option<&'a App> {
    let q = name.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    if let Ok(id) = q.parse::<u32>()
        && let Some(a) = apps.iter().find(|a| a.id == id)
    {
        return Some(a);
    }
    apps.iter()
        .find(|a| a.app.to_lowercase() == q)
        .or_else(|| apps.iter().find(|a| a.app.to_lowercase().contains(&q)))
}

#[cfg(test)]
mod find_tests {
    use super::*;

    fn ep(id: u32, key: Option<&str>, label: &str, desc: &str, name: &str) -> Endpoint {
        Endpoint {
            id,
            key: key.map(String::from),
            label: label.into(),
            description: desc.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn fuzzy_names() {
        let list = vec![
            ep(
                85,
                Some("arctis"),
                "Arctis",
                "Arctis Nova Pro Wireless",
                "alsa_output.usb-SteelSeries_Arctis",
            ),
            ep(
                83,
                Some("desk"),
                "Desk",
                "Scarlett Solo 4th Gen Headphones",
                "alsa_output.usb-Focusrite",
            ),
            ep(
                56,
                None,
                "GA102 High Definition Audio Controller",
                "GA102 High Definition Audio Controller",
                "alsa_output.pci-0000_09_00.1.hdmi-stereo",
            ),
        ];
        assert_eq!(find(&list, "arctis").unwrap().id, 85);
        assert_eq!(find(&list, "ARC").unwrap().id, 85);
        assert_eq!(find(&list, "scarlett").unwrap().id, 83);
        assert_eq!(find(&list, "hdmi").unwrap().id, 56);
        assert_eq!(find(&list, "83").unwrap().id, 83);
        assert_eq!(find(&list, "solo headphones").unwrap().id, 83);
        assert!(find(&list, "kazoo").is_none());
        assert!(find(&list, " ").is_none());
    }

    #[test]
    fn apps_by_id_or_name() {
        let app = |id: u32, name: &str| App {
            id,
            app: name.into(),
            ..Default::default()
        };
        let apps = vec![app(7, "Firefox"), app(9, "mpv"), app(12, "mpv-helper")];
        assert_eq!(find_app(&apps, "9").unwrap().id, 9);
        assert_eq!(find_app(&apps, "MPV").unwrap().id, 9);
        assert_eq!(find_app(&apps, "fire").unwrap().id, 7);
        assert!(find_app(&apps, "zoom").is_none());
    }
}
