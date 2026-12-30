//! Which device is present, and when Points moves the default output or
//! input. Points acts on changes, not on state: a device coming on or
//! going off, WirePlumber falling back on its own, or the start. Between
//! those a pick you made stays, even a pick of a device that is off.
//!
//! The rules, first that applies wins (see [`decide`]):
//!
//! 1. A device in the route came on and is now the first one present:
//!    move to it.
//! 2. The device you were hearing went off or left, or turned out to be off
//!    when Points first heard about it: move to the first one present.
//! 3. There is no default at all: move to the first one present.
//! 4. WirePlumber fell back because the chosen device left (its
//!    `configured` default names a node that is gone): move to the first
//!    one present, never to a silent sink.
//! 5. The default is a silent sink nobody picked: move away from it.
//!
//! When the daemon starts (or PipeWire comes back) the presence it starts
//! from is the graph's with nothing heard from Coupler yet, so the first
//! word about the headset counts as a change.

use crate::config::{Config, Presence};
use crate::graph::{Class, Graph, Node};
use std::collections::BTreeMap;

/// What Coupler (or the fallback probe) says about each `present =
/// "headset"` device, by device key. Missing means not heard yet.
pub type Heard = BTreeMap<String, bool>;

/// Whether each configured device is there: `None` while unknown.
pub type Present = BTreeMap<String, Option<bool>>;

/// The node a configured device has now for `class`, by pattern order.
pub fn node_of<'g>(cfg: &Config, g: &'g Graph, key: &str, class: Class) -> Option<&'g Node> {
    let d = cfg.device.get(key)?;
    let pats = match class {
        Class::Sink => &d.sink,
        Class::Source => &d.source,
        _ => return None,
    };
    pats.iter()
        .find_map(|p| g.of(class).find(|n| crate::config::glob(p, &n.name)))
}

pub fn presence(cfg: &Config, g: &Graph, heard: &Heard) -> Present {
    cfg.device
        .iter()
        .map(|(key, d)| {
            let node = node_of(cfg, g, key, Class::Sink).is_some()
                || node_of(cfg, g, key, Class::Source).is_some();
            let p = match d.present {
                Presence::Node | Presence::Always => Some(node),
                Presence::Headset if !node => Some(false),
                Presence::Headset => heard.get(key).copied(),
            };
            (key.clone(), p)
        })
        .collect()
}

/// Which devices have a node to play to (`true`) or record from (`false`).
/// Presence is per device, so a headset whose mic shows up first is there
/// before anything can play on it: rule 1 asks this too.
pub type Nodes = std::collections::BTreeSet<(String, bool)>;

pub fn nodes(cfg: &Config, g: &Graph) -> Nodes {
    cfg.device
        .keys()
        .flat_map(|key| [(key, true), (key, false)])
        .filter(|(key, output)| {
            let class = if *output { Class::Sink } else { Class::Source };
            node_of(cfg, g, key, class).is_some()
        })
        .map(|(key, output)| (key.clone(), output))
        .collect()
}

fn route(cfg: &Config, class: Class) -> &[String] {
    match class {
        Class::Sink => &cfg.route.output,
        Class::Source => &cfg.route.input,
        _ => &[],
    }
}

/// The first device in the route that is present, and its node.
pub fn desired<'g>(
    cfg: &Config,
    g: &'g Graph,
    present: &Present,
    class: Class,
) -> Option<(&'g Node, String)> {
    route(cfg, class).iter().find_map(|key| {
        (present.get(key) == Some(&Some(true)))
            .then(|| node_of(cfg, g, key, class))
            .flatten()
            .map(|n| (n, key.clone()))
    })
}

/// The short name for a device key, else the node's label.
pub fn short(cfg: &Config, key: Option<&str>, node: Option<&Node>) -> String {
    key.and_then(|k| cfg.device.get(k))
        .map(|d| d.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| node.map(Node::label))
        .unwrap_or_else(|| "nothing".into())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    pub class: Class,
    pub to: u32,
    pub to_name: String,
    /// The short name of where it goes.
    pub label: String,
    pub why: String,
}

/// What Points knows when it decides.
pub struct Moment<'a> {
    pub cfg: &'a Config,
    pub graph: &'a Graph,
    pub before: &'a Present,
    /// The nodes that were there before.
    pub had: &'a Nodes,
    pub now: &'a Present,
    /// The silent sink is the default because you picked it.
    pub picked_silent: bool,
}

fn silent(cfg: &Config, key: Option<&str>) -> bool {
    key.and_then(|k| cfg.device.get(k))
        .is_some_and(|d| d.silent)
}

/// Whether Points should move the default for `class` now, and why.
pub fn decide(m: &Moment, class: Class) -> Option<Move> {
    let (cfg, g) = (m.cfg, m.graph);
    let output = class == Class::Sink;
    let (want, want_key) = desired(cfg, g, m.now, class)?;
    let cur = g.current(class);
    if cur.is_some_and(|c| c.id == want.id) {
        return None;
    }
    let cur_key = cur.and_then(|c| cfg.device_for(&c.name, output));
    let name = |k: &str| short(cfg, Some(k), None);
    let go = |why: String| {
        Some(Move {
            class,
            to: want.id,
            to_name: want.name.clone(),
            label: short(cfg, Some(&want_key), Some(want)),
            why,
        })
    };
    let was = |k: &str| m.before.get(k).copied().flatten();
    let is = |k: &str| m.now.get(k).copied().flatten();

    // 1. It came on (or the half of it we need did), and it comes first.
    let had = m.had.contains(&(want_key.clone(), output));
    if (was(&want_key) != Some(true) || !had) && is(&want_key) == Some(true) {
        return go(format!("{} on", name(&want_key)));
    }
    // 2. What you were hearing went away (or was off all along).
    if let Some(k) = cur_key
        && is(k) == Some(false)
        && was(k) != Some(false)
    {
        return go(format!("{} off", name(k)));
    }
    // 3. Nothing at all.
    let Some(cur) = cur else {
        return go("nothing was the default".into());
    };
    // 4. WirePlumber fell back from a device that left.
    if let Some(conf) = g.configured(class)
        && conf != cur.name
        && g.by_name(class, conf).is_none()
    {
        let gone = cfg
            .device_for(conf, output)
            .map(name)
            .unwrap_or_else(|| conf.to_string());
        return go(format!("{gone} left"));
    }
    // 5. Playing into nowhere.
    if silent(cfg, cur_key) && !m.picked_silent {
        return go(format!(
            "{} plays to nowhere",
            short(cfg, cur_key, Some(cur))
        ));
    }
    None
}

/// The `set-default` hops that put every route device WirePlumber can see
/// ahead of any silent one in its fallback stack (`stack`: the configured
/// default first, as [`crate::wpstate::fallback_stack`] reads it), ending
/// on the configured default so it stays the default. Empty when nothing
/// needs it: no silent device in the stack, the route's devices already
/// ahead of it, a silent default you picked, or a configured default that
/// is gone (rule 4's to handle).
pub fn fallback_hops<'g>(cfg: &Config, g: &'g Graph, stack: &[String]) -> Vec<&'g Node> {
    let is_silent = |name: &str| silent(cfg, cfg.device_for(name, true));
    let Some(conf) = stack.first() else {
        return vec![];
    };
    if is_silent(conf) {
        return vec![];
    }
    let Some(conf_node) = g.by_name(Class::Sink, conf) else {
        return vec![];
    };
    let Some(first_silent) = stack.iter().position(|n| is_silent(n)) else {
        return vec![];
    };
    let route: Vec<&Node> = cfg
        .route
        .output
        .iter()
        .filter_map(|k| node_of(cfg, g, k, Class::Sink))
        .filter(|n| n.name != *conf)
        .collect();
    let behind = route.iter().any(|n| {
        stack
            .iter()
            .position(|s| *s == n.name)
            .is_none_or(|i| i > first_silent)
    });
    if !behind {
        return vec![];
    }
    let mut hops: Vec<&Node> = route.into_iter().rev().collect();
    hops.push(conf_node);
    hops
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const CFG: &str = r#"
[device.arctis]
name = "Arctis"
sink = ["alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless*"]
present = "headset"
coupler = "arctis"
[device.desk]
name = "Desk"
sink = ["alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen_*HiFi__Line1__sink"]
[device.monitor]
name = "Monitor"
sink = ["alsa_output.pci-*hdmi*"]
[device.agents]
name = "Agents"
sink = ["agents_mute"]
silent = true
[device.yeti]
name = "Yeti X"
source = ["alsa_input.usb-Blue_Microphones_Yeti_X*"]
[route]
output = ["arctis", "desk", "monitor"]
input = ["yeti"]
"#;

    fn cfg() -> Config {
        Config::parse(CFG).unwrap()
    }

    fn desk() -> Graph {
        let mut g = Graph::new();
        let first: Vec<Value> =
            serde_json::from_str(include_str!("../fixtures/pw-dump.json")).unwrap();
        g.apply(&first);
        g
    }

    fn id_of(g: &Graph, part: &str) -> u32 {
        g.of(Class::Sink)
            .find(|n| n.name.contains(part))
            .unwrap()
            .id
    }

    fn set_default(g: &mut Graph, key: &str, name: &str) {
        let meta = 40;
        g.apply(&[json!({"id": meta, "type": "PipeWire:Interface:Metadata",
            "props": {"metadata.name": "default"},
            "metadata": [{"subject": 0, "key": key, "value": {"name": name}}]})]);
    }

    fn heard(on: bool) -> Heard {
        [("arctis".to_string(), on)].into()
    }

    #[test]
    fn presence_of_a_base_station() {
        let (c, g) = (cfg(), desk());
        let p = presence(&c, &g, &Heard::new());
        assert_eq!(p["arctis"], None, "the base is there, the headset unknown");
        assert_eq!(p["desk"], Some(true));
        assert_eq!(p["monitor"], Some(false), "no HDMI sink in the fixture");
        assert_eq!(presence(&c, &g, &heard(true))["arctis"], Some(true));
        assert_eq!(presence(&c, &g, &heard(false))["arctis"], Some(false));
    }

    #[test]
    fn headset_on_then_off() {
        let (c, mut g) = (cfg(), desk());
        let off = presence(&c, &g, &heard(false));
        let on = presence(&c, &g, &heard(true));
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &off,
            now: &on,
            picked_silent: false,
        };
        let mv = decide(&m, Class::Sink).unwrap();
        assert_eq!(mv.label, "Arctis");
        assert_eq!(mv.why, "Arctis on");
        assert_eq!(mv.to, id_of(&g, "Arctis"));
        // Nothing changes while it stays on, once it is the default.
        set_default(&mut g, "default.audio.sink", &mv.to_name);
        set_default(&mut g, "default.configured.audio.sink", &mv.to_name);
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &on,
            now: &on,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Sink), None);
        // Off: back to the desk.
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &on,
            now: &off,
            picked_silent: false,
        };
        let mv = decide(&m, Class::Sink).unwrap();
        assert_eq!((mv.label.as_str(), mv.why.as_str()), ("Desk", "Arctis off"));
    }

    #[test]
    fn a_pick_stays_until_something_changes() {
        let (c, mut g) = (cfg(), desk());
        let off = presence(&c, &g, &heard(false));
        // You picked the Arctis with the headset off.
        let arctis = g
            .of(Class::Sink)
            .find(|n| n.name.contains("Arctis"))
            .unwrap()
            .name
            .clone();
        set_default(&mut g, "default.audio.sink", &arctis);
        set_default(&mut g, "default.configured.audio.sink", &arctis);
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &off,
            now: &off,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Sink), None);
        // But starting on it, with the headset not heard yet, moves away
        // once Coupler says it is off.
        let start = presence(&c, &g, &Heard::new());
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &start,
            now: &off,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Sink).unwrap().why, "Arctis off");
    }

    #[test]
    fn never_falls_back_to_agents() {
        let (c, mut g) = (cfg(), desk());
        let before = presence(&c, &g, &heard(false));
        // The Scarlett drops off USB: WirePlumber picks the Agents sink.
        let desk_id = id_of(&g, "Scarlett");
        g.apply(&[json!({"id": desk_id, "info": null})]);
        set_default(&mut g, "default.audio.sink", "agents_mute");
        let now = presence(&c, &g, &heard(false));
        assert_eq!(now["desk"], Some(false));
        // Nothing else is present: no move, rather than a wrong one.
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &before,
            now: &now,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Sink), None);
        // With the headset on, it goes there, saying why.
        let now = presence(&c, &g, &heard(true));
        let before_on = presence(&c, &desk(), &heard(true));
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &before_on,
            now: &now,
            picked_silent: false,
        };
        let mv = decide(&m, Class::Sink).unwrap();
        assert_eq!(
            (mv.label.as_str(), mv.why.as_str()),
            ("Arctis", "Desk left")
        );
    }

    #[test]
    fn silent_default_moves_unless_picked() {
        let (c, mut g) = (cfg(), desk());
        set_default(&mut g, "default.audio.sink", "agents_mute");
        set_default(&mut g, "default.configured.audio.sink", "agents_mute");
        let p = presence(&c, &g, &heard(false));
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &p,
            now: &p,
            picked_silent: false,
        };
        let mv = decide(&m, Class::Sink).unwrap();
        assert_eq!(
            (mv.label.as_str(), mv.why.as_str()),
            ("Desk", "Agents plays to nowhere")
        );
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &p,
            now: &p,
            picked_silent: true,
        };
        assert_eq!(decide(&m, Class::Sink), None);
    }

    #[test]
    fn the_mic_left_by_a_dangling_configured_default() {
        // The fixture's configured source is a card that is gone; WirePlumber
        // fell back to the Yeti, which is the route's first: nothing to do.
        let (c, g) = (cfg(), desk());
        let p = presence(&c, &g, &Heard::new());
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &p,
            now: &p,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Source), None);
        assert_eq!(decide(&m, Class::Sink), None);
    }

    #[test]
    fn no_route_no_moves() {
        let c = Config::default();
        let mut g = desk();
        set_default(&mut g, "default.audio.sink", "agents_mute");
        let p = presence(&c, &g, &Heard::new());
        let m = Moment {
            cfg: &c,
            graph: &g,
            had: &nodes(&c, &g),
            before: &p,
            now: &p,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Sink), None);
    }

    #[test]
    fn silent_sinks_go_to_the_back_of_the_fallback_stack() {
        let (c, g) = (cfg(), desk());
        let name = |part: &str| {
            g.of(Class::Sink)
                .find(|n| n.name.contains(part))
                .unwrap()
                .name
                .clone()
        };
        let (desk_n, arctis_n) = (name("Scarlett"), name("Arctis"));
        // agents_mute is second: when the desk leaves, WirePlumber would
        // pick it over the Arctis.
        let stack = vec![desk_n.clone(), "agents_mute".into(), arctis_n.clone()];
        let hops: Vec<&str> = fallback_hops(&c, &g, &stack)
            .iter()
            .map(|n| n.name.as_str())
            .collect();
        assert_eq!(hops, [arctis_n.as_str(), desk_n.as_str()]);
        // After the hops: desk, Arctis, then the rest. Nothing to do.
        let after = vec![desk_n.clone(), arctis_n.clone(), "agents_mute".into()];
        assert!(fallback_hops(&c, &g, &after).is_empty());
        // A silent default you picked, or none in the stack: leave it.
        assert!(fallback_hops(&c, &g, &["agents_mute".into(), desk_n.clone()]).is_empty());
        assert!(fallback_hops(&c, &g, &[desk_n.clone(), arctis_n]).is_empty());
        // A configured default that is gone is rule 4's.
        assert!(fallback_hops(&c, &g, &["gone".into(), "agents_mute".into()]).is_empty());
    }

    #[test]
    fn a_headset_whose_mic_shows_up_first_still_takes_the_sound() {
        let c = Config::parse(
            "[device.hs]\nsink = [\"hs-out\"]\nsource = [\"hs-in\"]\n\
             [device.desk]\nsink = [\"desk\"]\n[route]\noutput = [\"hs\", \"desk\"]",
        )
        .unwrap();
        let node = |id: u32, class: &str, name: &str| {
            json!({"id": id, "type": "PipeWire:Interface:Node",
                "info": {"props": {"media.class": class, "node.name": name}}})
        };
        let mut g = Graph::new();
        g.apply(&[node(1, "Audio/Sink", "desk")]);
        set_default(&mut g, "default.audio.sink", "desk");
        g.apply(&[node(2, "Audio/Source", "hs-in")]);
        let (before, had) = (presence(&c, &g, &Heard::new()), nodes(&c, &g));
        assert_eq!(before["hs"], Some(true));
        g.apply(&[node(3, "Audio/Sink", "hs-out")]);
        let now = presence(&c, &g, &Heard::new());
        let m = Moment {
            cfg: &c,
            graph: &g,
            before: &before,
            had: &had,
            now: &now,
            picked_silent: false,
        };
        assert_eq!(decide(&m, Class::Sink).map(|m| m.to), Some(3));
    }
}
