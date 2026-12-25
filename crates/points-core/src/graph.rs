//! The PipeWire graph as `pw-dump --monitor` describes it: the first dump
//! is every object, and each later batch holds the objects that changed
//! (in full), removals as `{"id": N, "info": null}` and metadata changes as
//! only the keys that changed. [`Graph::apply`] folds each batch in.
//!
//! Only what Points needs is kept: audio nodes (devices and app streams),
//! the cards' routes (where a device's real volume and mute live), clients
//! (for a native stream's process), links (where a stream plays) and the
//! `default` metadata.

use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    Sink,
    Source,
    /// An app playing (`Stream/Output/Audio`).
    Playback,
    /// An app recording (`Stream/Input/Audio`).
    Capture,
}

impl Class {
    fn parse(media_class: &str) -> Option<Class> {
        match media_class {
            "Audio/Sink" | "Audio/Duplex" => Some(Class::Sink),
            "Audio/Source" | "Audio/Source/Virtual" => Some(Class::Source),
            "Stream/Output/Audio" => Some(Class::Playback),
            "Stream/Input/Audio" => Some(Class::Capture),
            _ => None,
        }
    }

    pub fn is_device(self) -> bool {
        matches!(self, Class::Sink | Class::Source)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Level {
    /// Linear channel volumes, as PipeWire keeps them.
    pub channels: Vec<f64>,
    pub mute: bool,
}

impl Level {
    /// The volume people see (wpctl's and pavucontrol's): the cube root of
    /// the mean linear volume, 1.0 at 100%.
    pub fn volume(&self) -> Option<f64> {
        if self.channels.is_empty() {
            return None;
        }
        let mean = self.channels.iter().sum::<f64>() / self.channels.len() as f64;
        Some(mean.max(0.0).cbrt())
    }

    fn parse(props: &Value) -> Option<Level> {
        let channels: Vec<f64> = props
            .get("channelVolumes")?
            .as_array()?
            .iter()
            .filter_map(Value::as_f64)
            .collect();
        Some(Level {
            channels,
            mute: props.get("mute").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Node {
    pub id: u32,
    pub class: Option<Class>,
    /// `node.name`: the stable name a device keeps across replugs.
    pub name: String,
    pub description: String,
    pub nick: String,
    pub serial: u64,
    pub device_id: Option<u32>,
    /// `card.profile.device`: which of the card's routes is this node's.
    pub profile_device: Option<u32>,
    pub bluetooth: bool,
    /// `device.icon-name` or `device.form-factor`, for a glyph.
    pub form: String,
    pub app: String,
    pub binary: String,
    pub pid: Option<u32>,
    pub client: Option<u32>,
    pub role: String,
    /// The device a stream asked for itself (`target.object`, or the older
    /// `node.target`): `PULSE_SINK` and `PIPEWIRE_NODE` set it.
    pub wants: String,
    pub state: String,
    /// The node's own volume (`Props`). A card's device keeps its real one
    /// in the route: see [`Graph::level`].
    pub level: Option<Level>,
}

impl Node {
    pub fn is(&self, class: Class) -> bool {
        self.class == Some(class)
    }

    /// The name a person reads: the description, else the nick, else the
    /// node name, without the profile ALSA puts on the end.
    pub fn label(&self) -> String {
        let base = [&self.description, &self.nick, &self.name]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default();
        for tail in [" Analog Stereo", " Digital Stereo (HDMI)", " Mono"] {
            if let Some(b) = base.strip_suffix(tail) {
                return b.to_string();
            }
        }
        base
    }

    /// The stream's app name, else its binary.
    pub fn app_name(&self) -> &str {
        if !self.app.is_empty() {
            &self.app
        } else if !self.binary.is_empty() {
            &self.binary
        } else {
            &self.name
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Route {
    pub device: u32,
    pub output: bool,
    pub level: Level,
    /// Whether the port has something on the other end: `Some(false)` for
    /// an HDMI port whose monitor is asleep or unplugged (no ELD).
    pub available: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Device {
    pub id: u32,
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Client {
    pub id: u32,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub from: u32,
    pub to: u32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Graph {
    pub nodes: BTreeMap<u32, Node>,
    pub devices: BTreeMap<u32, Device>,
    pub clients: BTreeMap<u32, Client>,
    pub links: BTreeMap<u32, Link>,
    /// The `default` metadata: `default.audio.sink` and the rest, each
    /// key's `name`.
    pub defaults: BTreeMap<String, String>,
    defaults_id: Option<u32>,
}

fn str_of(props: &Value, key: &str) -> String {
    match props.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn u32_of(props: &Value, key: &str) -> Option<u32> {
    match props.get(key)? {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn pid_of(props: &Value) -> Option<u32> {
    ["application.process.id", "pipewire.sec.pid"]
        .iter()
        .filter_map(|k| u32_of(props, k))
        .find(|p| *p > 1)
}

impl Graph {
    pub fn new() -> Graph {
        Graph::default()
    }

    /// Folds in one batch of `pw-dump` objects.
    pub fn apply(&mut self, batch: &[Value]) {
        for obj in batch {
            let Some(id) = u32_of(obj, "id") else {
                continue;
            };
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
            // A removal: no info, no metadata, no type.
            if kind.is_empty() && obj.get("info").is_some_and(Value::is_null) {
                self.remove(id);
                continue;
            }
            match kind {
                "PipeWire:Interface:Node" => self.node(id, obj),
                "PipeWire:Interface:Device" => self.device(id, obj),
                "PipeWire:Interface:Client" => self.client(id, obj),
                "PipeWire:Interface:Link" => self.link(id, obj),
                "PipeWire:Interface:Metadata" => self.metadata(id, obj),
                _ => {}
            }
        }
    }

    fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.devices.remove(&id);
        self.clients.remove(&id);
        self.links.remove(&id);
        if self.defaults_id == Some(id) {
            self.defaults_id = None;
            self.defaults.clear();
        }
    }

    fn node(&mut self, id: u32, obj: &Value) {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return;
        };
        let props = info.get("props").unwrap_or(&Value::Null);
        let class = Class::parse(&str_of(props, "media.class"));
        if class.is_none() {
            self.nodes.remove(&id);
            return;
        }
        let level = info
            .get("params")
            .and_then(|p| p.get("Props"))
            .and_then(Value::as_array)
            .and_then(|list| list.iter().find_map(Level::parse));
        let form = ["device.icon-name", "device.form-factor", "device.icon_name"]
            .iter()
            .map(|k| str_of(props, k))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let node = Node {
            id,
            class,
            name: str_of(props, "node.name"),
            description: str_of(props, "node.description"),
            nick: str_of(props, "node.nick"),
            serial: props
                .get("object.serial")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            device_id: u32_of(props, "device.id"),
            profile_device: u32_of(props, "card.profile.device"),
            bluetooth: str_of(props, "device.api") == "bluez5"
                || str_of(props, "node.name").starts_with("bluez_"),
            form,
            app: str_of(props, "application.name"),
            binary: str_of(props, "application.process.binary"),
            pid: pid_of(props),
            client: u32_of(props, "client.id"),
            role: str_of(props, "media.role"),
            wants: ["target.object", "node.target"]
                .iter()
                .map(|k| str_of(props, k))
                .find(|s| !s.is_empty())
                .unwrap_or_default(),
            state: str_of(info, "state"),
            // A batch without params keeps the level it had.
            level: level.or_else(|| self.nodes.get(&id).and_then(|n| n.level.clone())),
        };
        self.nodes.insert(id, node);
    }

    fn device(&mut self, id: u32, obj: &Value) {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return;
        };
        let props = info.get("props").unwrap_or(&Value::Null);
        if str_of(props, "media.class") != "Audio/Device" {
            return;
        }
        let routes: Option<Vec<Route>> = info
            .get("params")
            .and_then(|p| p.get("Route"))
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|r| {
                        Some(Route {
                            device: u32_of(r, "device")?,
                            output: r.get("direction").and_then(Value::as_str) == Some("Output"),
                            level: Level::parse(r.get("props")?)?,
                            available: match r.get("available").and_then(Value::as_str) {
                                Some("yes") => Some(true),
                                Some("no") => Some(false),
                                _ => None,
                            },
                        })
                    })
                    .collect()
            });
        let routes = routes
            .or_else(|| self.devices.get(&id).map(|d| d.routes.clone()))
            .unwrap_or_default();
        self.devices.insert(id, Device { id, routes });
    }

    fn client(&mut self, id: u32, obj: &Value) {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return;
        };
        let props = info.get("props").unwrap_or(&Value::Null);
        self.clients.insert(
            id,
            Client {
                id,
                pid: pid_of(props),
            },
        );
    }

    fn link(&mut self, id: u32, obj: &Value) {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return;
        };
        let (Some(from), Some(to)) = (
            u32_of(info, "output-node-id"),
            u32_of(info, "input-node-id"),
        ) else {
            return;
        };
        self.links.insert(id, Link { from, to });
    }

    fn metadata(&mut self, id: u32, obj: &Value) {
        let name = obj
            .get("props")
            .map(|p| str_of(p, "metadata.name"))
            .unwrap_or_default();
        if name != "default" && self.defaults_id != Some(id) {
            return;
        }
        if self.defaults_id != Some(id) {
            self.defaults.clear();
            self.defaults_id = Some(id);
        }
        let Some(entries) = obj.get("metadata").and_then(Value::as_array) else {
            return;
        };
        for e in entries {
            if u32_of(e, "subject") != Some(0) {
                continue;
            }
            let key = str_of(e, "key");
            match e.get("value") {
                None | Some(Value::Null) => {
                    self.defaults.remove(&key);
                }
                Some(v) => {
                    let name = v
                        .get("name")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .or_else(|| v.as_str().map(String::from))
                        .unwrap_or_default();
                    self.defaults.insert(key, name);
                }
            }
        }
    }

    /// A node's volume and mute as wpctl reports them: a card's device
    /// keeps them in its active route, anything else in its own props.
    pub fn level(&self, n: &Node) -> Option<Level> {
        if let (Some(dev), Some(pd)) = (n.device_id, n.profile_device)
            && let Some(d) = self.devices.get(&dev)
        {
            let output = n.is(Class::Sink);
            if let Some(r) = d
                .routes
                .iter()
                .find(|r| r.device == pd && r.output == output)
            {
                return Some(r.level.clone());
            }
        }
        n.level.clone()
    }

    /// Whether a card's device has something plugged into its active port:
    /// `None` when its route does not say.
    pub fn available(&self, n: &Node) -> Option<bool> {
        let (dev, pd) = (n.device_id?, n.profile_device?);
        let output = n.is(Class::Sink);
        self.devices
            .get(&dev)?
            .routes
            .iter()
            .find(|r| r.device == pd && r.output == output)?
            .available
    }

    pub fn by_name(&self, class: Class, name: &str) -> Option<&Node> {
        self.nodes.values().find(|n| n.is(class) && n.name == name)
    }

    pub fn of(&self, class: Class) -> impl Iterator<Item = &Node> {
        self.nodes.values().filter(move |n| n.is(class))
    }

    /// The default sink or source WirePlumber is using now.
    pub fn current(&self, class: Class) -> Option<&Node> {
        let key = match class {
            Class::Sink => "default.audio.sink",
            Class::Source => "default.audio.source",
            _ => return None,
        };
        self.by_name(class, self.defaults.get(key)?)
    }

    /// The one the user (or Points) last chose, which may be gone.
    pub fn configured(&self, class: Class) -> Option<&str> {
        let key = match class {
            Class::Sink => "default.configured.audio.sink",
            Class::Source => "default.configured.audio.source",
            _ => return None,
        };
        self.defaults.get(key).map(String::as_str)
    }

    /// Where a playback stream plays (or a capture stream records from).
    pub fn target(&self, stream: &Node) -> Option<&Node> {
        let capture = stream.is(Class::Capture);
        self.links.values().find_map(|l| {
            let other = if capture && l.to == stream.id {
                l.from
            } else if !capture && l.from == stream.id {
                l.to
            } else {
                return None;
            };
            self.nodes
                .get(&other)
                .filter(|n| n.class.is_some_and(Class::is_device))
        })
    }

    /// The process behind a stream: its own pid (Pulse clients put it on
    /// the stream), else its client's (native PipeWire clients).
    pub fn stream_pid(&self, stream: &Node) -> Option<u32> {
        stream
            .pid
            .or_else(|| self.clients.get(&stream.client?).and_then(|c| c.pid))
    }

    /// Whether the graph has been read at all.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.defaults.is_empty()
    }
}

/// Reads `pw-dump --monitor`: a run of JSON arrays, each a batch.
pub fn batches<R: std::io::Read>(r: R) -> impl Iterator<Item = serde_json::Result<Vec<Value>>> {
    serde_json::Deserializer::from_reader(r).into_iter::<Vec<Value>>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn desk() -> Graph {
        let mut g = Graph::new();
        let first: Vec<Value> =
            serde_json::from_str(include_str!("../fixtures/pw-dump.json")).unwrap();
        g.apply(&first);
        g
    }

    #[test]
    fn reads_the_desk() {
        let g = desk();
        let sink = g.current(Class::Sink).unwrap();
        assert!(sink.name.contains("Scarlett"));
        assert_eq!(sink.label(), "Scarlett Solo 4th Gen Headphones / Line 1-2");
        let lvl = g.level(sink).unwrap();
        assert!((lvl.volume().unwrap() - 0.5).abs() < 0.01);
        // The Arctis node says unmuted; its card's route says muted, as
        // wpctl does.
        let arctis = g
            .of(Class::Sink)
            .find(|n| n.name.contains("Arctis"))
            .unwrap();
        assert!(!arctis.level.as_ref().unwrap().mute);
        let lvl = g.level(arctis).unwrap();
        assert!(lvl.mute);
        assert!((lvl.volume().unwrap() - 0.40).abs() < 0.01);
        assert_eq!(arctis.label(), "Arctis Nova Pro Wireless");
        let agents = g.by_name(Class::Sink, "agents_mute").unwrap();
        assert_eq!(agents.label(), "Agents (muted)");
        assert_eq!(g.of(Class::Source).count(), 6);
        assert!(
            g.configured(Class::Source)
                .unwrap()
                .starts_with("alsa_input.pci")
        );
        assert!(g.current(Class::Source).unwrap().name.contains("Yeti"));
    }

    #[test]
    fn folds_changes_removals_and_metadata_deltas() {
        let mut g = desk();
        let meta = g.defaults_id.unwrap();
        g.apply(&[json!({
            "id": meta, "type": "PipeWire:Interface:Metadata",
            "props": {"metadata.name": "default"},
            "metadata": [{"subject": 0, "key": "default.audio.sink", "type": "Spa:String:JSON",
                          "value": {"name": "agents_mute"}}]
        })]);
        assert_eq!(g.current(Class::Sink).unwrap().name, "agents_mute");
        // Other keys stay: the batch held only the one that changed.
        assert!(g.configured(Class::Sink).unwrap().contains("Scarlett"));
        g.apply(&[json!({
            "id": meta, "type": "PipeWire:Interface:Metadata",
            "props": {"metadata.name": "default"},
            "metadata": [{"subject": 0, "key": "default.configured.audio.sink", "value": null}]
        })]);
        assert_eq!(g.configured(Class::Sink), None);

        let agents = g.by_name(Class::Sink, "agents_mute").unwrap().id;
        g.apply(&[json!({"id": agents, "info": null})]);
        assert!(g.by_name(Class::Sink, "agents_mute").is_none());
        assert!(g.current(Class::Sink).is_none());
    }

    #[test]
    fn streams_their_process_and_target() {
        let mut g = desk();
        let sink = g.current(Class::Sink).unwrap().id;
        g.apply(&[
            json!({"id": 900, "type": "PipeWire:Interface:Client",
                   "info": {"props": {"pipewire.sec.pid": 4242}}}),
            json!({"id": 901, "type": "PipeWire:Interface:Node", "info": {
                "state": "running",
                "props": {"media.class": "Stream/Output/Audio", "application.name": "mpv",
                          "node.name": "mpv", "client.id": 900},
                "params": {"Props": [{"mute": false, "channelVolumes": [0.125, 0.125]}]}}}),
            json!({"id": 902, "type": "PipeWire:Interface:Link",
                   "info": {"output-node-id": 901, "input-node-id": sink}}),
        ]);
        let s = &g.nodes[&901];
        assert_eq!(g.stream_pid(s), Some(4242));
        assert_eq!(g.target(s).unwrap().id, sink);
        assert!((g.level(s).unwrap().volume().unwrap() - 0.5).abs() < 1e-9);
        // A change without params keeps the volume it had.
        g.apply(&[
            json!({"id": 901, "type": "PipeWire:Interface:Node", "info": {
            "state": "idle",
            "props": {"media.class": "Stream/Output/Audio", "application.name": "mpv"}}}),
        ]);
        assert!(g.nodes[&901].level.is_some());
        assert_eq!(g.nodes[&901].state, "idle");
    }

    #[test]
    fn reads_a_monitor_stream() {
        let text = "[\n {\"id\": 1, \"info\": null}\n]\n[\n]\n[{\"id\": 2, \"info\": null}]";
        let all: Vec<_> = batches(text.as_bytes()).collect();
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|b| b.is_ok()));
    }
}
