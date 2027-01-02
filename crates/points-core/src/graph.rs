//! The PipeWire graph as `pw-dump --monitor` describes it: the first dump
//! is every object, and each later batch holds the objects that changed
//! (in full), removals as `{"id": N, "info": null}` and metadata changes as
//! only the keys that changed. [`Graph::apply`] folds each batch in.
//!
//! Only what Points needs is kept: audio nodes (devices and app streams),
//! the cards' routes (where a device's real volume and mute live), clients
//! (for a native stream's process), links (where a stream plays) and the
//! `default` metadata.

use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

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
    pub fn parse(media_class: &str) -> Option<Class> {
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

fn is_tracked_kind(kind: &str) -> bool {
    matches!(
        kind,
        "PipeWire:Interface:Node"
            | "PipeWire:Interface:Device"
            | "PipeWire:Interface:Client"
            | "PipeWire:Interface:Link"
            | "PipeWire:Interface:Metadata"
    )
}

fn de_default_if_null<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn de_string<'de, D>(d: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    struct StringVisitor;
    impl<'de> Visitor<'de> for StringVisitor {
        type Value = String;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a scalar value")
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.to_string())
        }

        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(v)
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(v.to_string())
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(v.to_string())
        }

        fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
            Ok(v.to_string())
        }

        fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
            Ok(v.to_string())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(String::new())
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(String::new())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(String::new())
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(String::new())
        }
    }
    d.deserialize_any(StringVisitor)
}

fn de_opt_u32<'de, D>(d: D) -> Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptU32Visitor;
    impl<'de> Visitor<'de> for OptU32Visitor {
        type Value = Option<u32>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a u32, numeric string, or null")
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(u32::try_from(v).ok())
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(u32::try_from(v).ok())
        }

        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.trim().parse().ok())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(None)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }
    }
    d.deserialize_any(OptU32Visitor)
}

fn de_u64<'de, D>(d: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    struct U64Visitor;
    impl<'de> Visitor<'de> for U64Visitor {
        type Value = u64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a u64")
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(v)
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(u64::try_from(v).unwrap_or_default())
        }

        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(0)
        }

        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(0)
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(v.trim().parse().unwrap_or_default())
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(0)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(0)
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(0)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(0)
        }
    }
    d.deserialize_any(U64Visitor)
}

#[derive(Debug, Default)]
enum RawInfoField {
    #[default]
    Missing,
    Null,
    Object(Box<RawInfo>),
}

impl<'de> Deserialize<'de> for RawInfoField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct InfoFieldVisitor;
        impl<'de> Visitor<'de> for InfoFieldVisitor {
            type Value = RawInfoField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an info object or null")
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawInfoField::Null)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawInfoField::Null)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                RawInfo::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(|info| RawInfoField::Object(Box::new(info)))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(RawInfoField::Missing)
            }
        }
        d.deserialize_any(InfoFieldVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawLevel {
    #[serde(default, rename = "channelVolumes")]
    channel_volumes: Option<Vec<f64>>,
    #[serde(default)]
    mute: Option<bool>,
}

impl RawLevel {
    fn to_level(&self) -> Option<Level> {
        Some(Level {
            channels: self.channel_volumes.clone()?,
            mute: self.mute.unwrap_or(false),
        })
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawRoute {
    #[serde(default, deserialize_with = "de_opt_u32")]
    device: Option<u32>,
    #[serde(default, deserialize_with = "de_string")]
    direction: String,
    #[serde(default)]
    props: Option<RawLevel>,
    #[serde(default, deserialize_with = "de_string")]
    available: String,
}

#[derive(Debug, Default, Deserialize)]
struct RawParams {
    #[serde(default, rename = "Props", deserialize_with = "de_default_if_null")]
    props: Option<Vec<RawLevel>>,
    #[serde(default, rename = "Route", deserialize_with = "de_default_if_null")]
    route: Option<Vec<RawRoute>>,
}

#[derive(Debug, Default, Deserialize)]
struct RawProps {
    #[serde(default, rename = "media.class", deserialize_with = "de_string")]
    media_class: String,
    #[serde(default, rename = "node.name", deserialize_with = "de_string")]
    node_name: String,
    #[serde(default, rename = "node.description", deserialize_with = "de_string")]
    node_description: String,
    #[serde(default, rename = "node.nick", deserialize_with = "de_string")]
    node_nick: String,
    #[serde(default, rename = "object.serial", deserialize_with = "de_u64")]
    object_serial: u64,
    #[serde(default, rename = "device.id", deserialize_with = "de_opt_u32")]
    device_id: Option<u32>,
    #[serde(
        default,
        rename = "card.profile.device",
        deserialize_with = "de_opt_u32"
    )]
    profile_device: Option<u32>,
    #[serde(default, rename = "device.api", deserialize_with = "de_string")]
    device_api: String,
    #[serde(default, rename = "device.icon-name", deserialize_with = "de_string")]
    icon_name: String,
    #[serde(default, rename = "device.form-factor", deserialize_with = "de_string")]
    form_factor: String,
    #[serde(default, rename = "device.icon_name", deserialize_with = "de_string")]
    icon_name_alt: String,
    #[serde(default, rename = "application.name", deserialize_with = "de_string")]
    app: String,
    #[serde(
        default,
        rename = "application.process.binary",
        deserialize_with = "de_string"
    )]
    binary: String,
    #[serde(
        default,
        rename = "application.process.id",
        deserialize_with = "de_opt_u32"
    )]
    app_pid: Option<u32>,
    #[serde(default, rename = "pipewire.sec.pid", deserialize_with = "de_opt_u32")]
    sec_pid: Option<u32>,
    #[serde(default, rename = "client.id", deserialize_with = "de_opt_u32")]
    client_id: Option<u32>,
    #[serde(default, rename = "media.role", deserialize_with = "de_string")]
    role: String,
    #[serde(default, rename = "target.object", deserialize_with = "de_string")]
    target_object: String,
    #[serde(default, rename = "node.target", deserialize_with = "de_string")]
    node_target: String,
}

impl RawProps {
    fn pid(&self) -> Option<u32> {
        [self.app_pid, self.sec_pid]
            .into_iter()
            .flatten()
            .find(|p| *p > 1)
    }

    fn form(&self) -> String {
        [&self.icon_name, &self.form_factor, &self.icon_name_alt]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default()
    }

    fn wants(&self) -> String {
        [&self.target_object, &self.node_target]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default()
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawInfo {
    #[serde(default, deserialize_with = "de_string")]
    state: String,
    #[serde(default, deserialize_with = "de_default_if_null")]
    props: RawProps,
    #[serde(default, deserialize_with = "de_default_if_null")]
    params: RawParams,
    #[serde(default, rename = "output-node-id", deserialize_with = "de_opt_u32")]
    output_node_id: Option<u32>,
    #[serde(default, rename = "input-node-id", deserialize_with = "de_opt_u32")]
    input_node_id: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct RawMetaProps {
    #[serde(default, rename = "metadata.name", deserialize_with = "de_string")]
    name: String,
}

#[derive(Debug, Default)]
enum RawMetaValue {
    #[default]
    Remove,
    Set(String),
}

impl<'de> Deserialize<'de> for RawMetaValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct MetaValueVisitor;
        impl<'de> Visitor<'de> for MetaValueVisitor {
            type Value = RawMetaValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a metadata value")
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Remove)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Remove)
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Set(v.to_string()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Set(v))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = String::new();
                while let Some(k) = map.next_key::<String>()? {
                    if k == "name" {
                        name = map.next_value::<MetaNameWrap>()?.0;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(RawMetaValue::Set(name))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Set(String::new()))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Set(String::new()))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Set(String::new()))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(RawMetaValue::Set(String::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(RawMetaValue::Set(String::new()))
            }
        }
        d.deserialize_any(MetaValueVisitor)
    }
}

struct MetaNameWrap(String);

impl<'de> Deserialize<'de> for MetaNameWrap {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct NameVisitor;
        impl<'de> Visitor<'de> for NameVisitor {
            type Value = MetaNameWrap;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a metadata name string or ignored value")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(v.to_string()))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(v))
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(MetaNameWrap(String::new()))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(MetaNameWrap(String::new()))
            }
        }
        d.deserialize_any(NameVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawMetaEntry {
    #[serde(default, deserialize_with = "de_opt_u32")]
    subject: Option<u32>,
    #[serde(default, deserialize_with = "de_string")]
    key: String,
    #[serde(default)]
    value: RawMetaValue,
}

/// Minimal typed `pw-dump` object that skips untracked interfaces and
/// verbose parameters (`EnumFormat`, `Format`, ports, modules) during JSON
/// parsing.
#[derive(Debug, Default)]
pub struct RawObject {
    id: Option<u32>,
    kind: String,
    info: RawInfoField,
    props: Option<RawMetaProps>,
    metadata: Option<Vec<RawMetaEntry>>,
}

impl<'de> Deserialize<'de> for RawObject {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct RawObjectVisitor;
        impl<'de> Visitor<'de> for RawObjectVisitor {
            type Value = RawObject;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a pw-dump object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut obj = RawObject::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => obj.id = map.next_value::<OptU32Wrap>()?.0,
                        "type" => obj.kind = map.next_value::<StringWrap>()?.0,
                        "info" if !obj.kind.is_empty() && !is_tracked_kind(&obj.kind) => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                        "info" => obj.info = map.next_value::<RawInfoField>()?,
                        "props"
                            if !obj.kind.is_empty()
                                && obj.kind != "PipeWire:Interface:Metadata" =>
                        {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                        "props" => obj.props = map.next_value::<Option<RawMetaProps>>()?,
                        "metadata"
                            if !obj.kind.is_empty()
                                && obj.kind != "PipeWire:Interface:Metadata" =>
                        {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                        "metadata" => {
                            obj.metadata = map.next_value::<Option<Vec<RawMetaEntry>>>()?
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(obj)
            }
        }

        struct OptU32Wrap(Option<u32>);
        impl<'de> Deserialize<'de> for OptU32Wrap {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                de_opt_u32(d).map(OptU32Wrap)
            }
        }

        struct StringWrap(String);
        impl<'de> Deserialize<'de> for StringWrap {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                de_string(d).map(StringWrap)
            }
        }

        d.deserialize_map(RawObjectVisitor)
    }
}

impl Graph {
    pub fn new() -> Graph {
        Graph::default()
    }

    /// Folds in one typed batch from [`raw_batches`]. Returns `true` only when
    /// a tracked node, device, client, link or `default` metadata entry changed.
    pub fn apply_raw(&mut self, batch: &[RawObject]) -> bool {
        let mut changed = false;
        for obj in batch {
            let Some(id) = obj.id else {
                continue;
            };
            if obj.kind.is_empty() && matches!(obj.info, RawInfoField::Null) {
                changed |= self.remove(id);
                continue;
            }
            changed |= match obj.kind.as_str() {
                "PipeWire:Interface:Node" => self.raw_node(id, &obj.info),
                "PipeWire:Interface:Device" => self.raw_device(id, &obj.info),
                "PipeWire:Interface:Client" => self.raw_client(id, &obj.info),
                "PipeWire:Interface:Link" => self.raw_link(id, &obj.info),
                "PipeWire:Interface:Metadata" => {
                    self.raw_metadata(id, obj.props.as_ref(), obj.metadata.as_deref())
                }
                _ => false,
            };
        }
        changed
    }

    /// Folds in one batch of `pw-dump` objects. Returns `true` only when a
    /// tracked node, device, client, link or `default` metadata entry changed.
    pub fn apply(&mut self, batch: &[Value]) -> bool {
        let mut changed = false;
        for obj in batch {
            let Some(id) = u32_of(obj, "id") else {
                continue;
            };
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
            // A removal: no info, no metadata, no type.
            if kind.is_empty() && obj.get("info").is_some_and(Value::is_null) {
                changed |= self.remove(id);
                continue;
            }
            changed |= match kind {
                "PipeWire:Interface:Node" => self.node(id, obj),
                "PipeWire:Interface:Device" => self.device(id, obj),
                "PipeWire:Interface:Client" => self.client(id, obj),
                "PipeWire:Interface:Link" => self.link(id, obj),
                "PipeWire:Interface:Metadata" => self.metadata(id, obj),
                _ => false,
            };
        }
        changed
    }

    /// Inserts or replaces a node, keeping its previous `level` when the new
    /// snapshot has none.
    pub fn upsert_node(&mut self, id: u32, node: Node) -> bool {
        self.store_node(id, node)
    }

    pub fn remove_node(&mut self, id: u32) -> bool {
        self.nodes.remove(&id).is_some()
    }

    /// Updates a node's volume/mute from a `Props` param pod.
    pub fn set_node_level(
        &mut self,
        id: u32,
        channels: Option<Vec<f64>>,
        mute: Option<bool>,
    ) -> bool {
        let Some(node) = self.nodes.get_mut(&id) else {
            return false;
        };
        let next = if let Some(ch) = channels {
            Some(Level {
                channels: ch,
                mute: mute.unwrap_or(false),
            })
        } else if let Some(m) = mute {
            node.level.as_ref().map(|l| Level {
                channels: l.channels.clone(),
                mute: m,
            })
        } else {
            return false;
        };
        if node.level == next {
            return false;
        }
        node.level = next;
        true
    }

    /// Inserts or replaces a device, keeping its previous routes when `routes`
    /// is `None`.
    pub fn upsert_device(&mut self, id: u32, routes: Option<Vec<Route>>) -> bool {
        self.store_device(id, routes)
    }

    /// Inserts or replaces one route on a device, matching `(device, output)`.
    pub fn upsert_device_route(&mut self, id: u32, route: Route) -> bool {
        let dev = self
            .devices
            .entry(id)
            .or_insert_with(|| Device { id, routes: vec![] });
        if let Some(existing) = dev
            .routes
            .iter_mut()
            .find(|r| r.device == route.device && r.output == route.output)
        {
            if *existing == route {
                return false;
            }
            *existing = route;
            return true;
        }
        dev.routes.push(route);
        true
    }

    pub fn remove_device(&mut self, id: u32) -> bool {
        self.devices.remove(&id).is_some()
    }

    pub fn upsert_client(&mut self, id: u32, pid: Option<u32>) -> bool {
        self.store_client(id, pid)
    }

    pub fn upsert_link(&mut self, id: u32, from: u32, to: u32) -> bool {
        self.store_link(id, from, to)
    }

    /// Records the object id of the `default` metadata global.
    pub fn set_defaults_id(&mut self, id: u32) -> bool {
        if self.defaults_id == Some(id) {
            return false;
        }
        let changed = !self.defaults.is_empty();
        self.defaults.clear();
        self.defaults_id = Some(id);
        changed
    }

    /// Updates or removes one subject-0 entry on the `default` metadata global.
    pub fn set_default_entry(&mut self, id: u32, key: &str, value: Option<String>) -> bool {
        if self.defaults_id != Some(id) {
            return false;
        }
        match value {
            None => self.defaults.remove(key).is_some(),
            Some(v) => {
                if self.defaults.get(key) == Some(&v) {
                    return false;
                }
                self.defaults.insert(key.to_string(), v);
                true
            }
        }
    }

    /// Clears all entries on the `default` metadata global.
    pub fn clear_defaults(&mut self, id: u32) -> bool {
        if self.defaults_id != Some(id) {
            return false;
        }
        let changed = !self.defaults.is_empty();
        self.defaults.clear();
        changed
    }

    /// Removes any tracked object by PipeWire global id.
    pub fn remove_object(&mut self, id: u32) -> bool {
        self.remove(id)
    }

    /// Extracts the name string from a PipeWire metadata property value.
    pub fn parse_metadata_value(raw: &str) -> String {
        match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(map)) => map
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            Ok(Value::String(s)) => s,
            Ok(_) => String::new(),
            Err(_) => raw.to_string(),
        }
    }

    fn remove(&mut self, id: u32) -> bool {
        let mut changed = false;
        changed |= self.nodes.remove(&id).is_some();
        changed |= self.devices.remove(&id).is_some();
        changed |= self.clients.remove(&id).is_some();
        changed |= self.links.remove(&id).is_some();
        if self.defaults_id == Some(id) {
            self.defaults_id = None;
            changed |= !self.defaults.is_empty();
            self.defaults.clear();
        }
        changed
    }

    fn store_node(&mut self, id: u32, mut node: Node) -> bool {
        if node.level.is_none() {
            // A batch without params keeps the level it had.
            node.level = self.nodes.get(&id).and_then(|n| n.level.clone());
        }
        if self.nodes.get(&id) == Some(&node) {
            return false;
        }
        self.nodes.insert(id, node);
        true
    }

    fn store_device(&mut self, id: u32, routes: Option<Vec<Route>>) -> bool {
        let routes = routes
            .or_else(|| self.devices.get(&id).map(|d| d.routes.clone()))
            .unwrap_or_default();
        let dev = Device { id, routes };
        if self.devices.get(&id) == Some(&dev) {
            return false;
        }
        self.devices.insert(id, dev);
        true
    }

    fn store_client(&mut self, id: u32, pid: Option<u32>) -> bool {
        let client = Client { id, pid };
        if self.clients.get(&id) == Some(&client) {
            return false;
        }
        self.clients.insert(id, client);
        true
    }

    fn store_link(&mut self, id: u32, from: u32, to: u32) -> bool {
        let link = Link { from, to };
        if self.links.get(&id) == Some(&link) {
            return false;
        }
        self.links.insert(id, link);
        true
    }

    fn raw_node(&mut self, id: u32, info: &RawInfoField) -> bool {
        let RawInfoField::Object(info) = info else {
            return false;
        };
        let props = &info.props;
        let class = Class::parse(&props.media_class);
        if class.is_none() {
            return self.nodes.remove(&id).is_some();
        }
        let level = info
            .params
            .props
            .as_deref()
            .and_then(|list| list.iter().find_map(RawLevel::to_level));
        let node = Node {
            id,
            class,
            name: props.node_name.clone(),
            description: props.node_description.clone(),
            nick: props.node_nick.clone(),
            serial: props.object_serial,
            device_id: props.device_id,
            profile_device: props.profile_device,
            bluetooth: props.device_api == "bluez5" || props.node_name.starts_with("bluez_"),
            form: props.form(),
            app: props.app.clone(),
            binary: props.binary.clone(),
            pid: props.pid(),
            client: props.client_id,
            role: props.role.clone(),
            wants: props.wants(),
            state: info.state.clone(),
            level,
        };
        self.store_node(id, node)
    }

    fn raw_device(&mut self, id: u32, info: &RawInfoField) -> bool {
        let RawInfoField::Object(info) = info else {
            return false;
        };
        if info.props.media_class != "Audio/Device" {
            return false;
        }
        let routes = info.params.route.as_deref().map(|list| {
            list.iter()
                .filter_map(|r| {
                    Some(Route {
                        device: r.device?,
                        output: r.direction == "Output",
                        level: r.props.as_ref()?.to_level()?,
                        available: match r.available.as_str() {
                            "yes" => Some(true),
                            "no" => Some(false),
                            _ => None,
                        },
                    })
                })
                .collect()
        });
        self.store_device(id, routes)
    }

    fn raw_client(&mut self, id: u32, info: &RawInfoField) -> bool {
        let RawInfoField::Object(info) = info else {
            return false;
        };
        self.store_client(id, info.props.pid())
    }

    fn raw_link(&mut self, id: u32, info: &RawInfoField) -> bool {
        let RawInfoField::Object(info) = info else {
            return false;
        };
        let (Some(from), Some(to)) = (info.output_node_id, info.input_node_id) else {
            return false;
        };
        self.store_link(id, from, to)
    }

    fn raw_metadata(
        &mut self,
        id: u32,
        props: Option<&RawMetaProps>,
        entries: Option<&[RawMetaEntry]>,
    ) -> bool {
        let name = props.map(|p| p.name.as_str()).unwrap_or("");
        if name != "default" && self.defaults_id != Some(id) {
            return false;
        }
        let mut changed = false;
        if self.defaults_id != Some(id) {
            changed |= !self.defaults.is_empty();
            self.defaults.clear();
            self.defaults_id = Some(id);
        }
        let Some(entries) = entries else {
            return changed;
        };
        for e in entries {
            if e.subject != Some(0) {
                continue;
            }
            match &e.value {
                RawMetaValue::Remove => {
                    changed |= self.defaults.remove(&e.key).is_some();
                }
                RawMetaValue::Set(val) => {
                    if self.defaults.get(&e.key) != Some(val) {
                        self.defaults.insert(e.key.clone(), val.clone());
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    fn node(&mut self, id: u32, obj: &Value) -> bool {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return false;
        };
        let props = info.get("props").unwrap_or(&Value::Null);
        let class = Class::parse(&str_of(props, "media.class"));
        if class.is_none() {
            return self.nodes.remove(&id).is_some();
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
            level,
        };
        self.store_node(id, node)
    }

    fn device(&mut self, id: u32, obj: &Value) -> bool {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return false;
        };
        let props = info.get("props").unwrap_or(&Value::Null);
        if str_of(props, "media.class") != "Audio/Device" {
            return false;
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
        self.store_device(id, routes)
    }

    fn client(&mut self, id: u32, obj: &Value) -> bool {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return false;
        };
        let props = info.get("props").unwrap_or(&Value::Null);
        self.store_client(id, pid_of(props))
    }

    fn link(&mut self, id: u32, obj: &Value) -> bool {
        let Some(info) = obj.get("info").filter(|i| i.is_object()) else {
            return false;
        };
        let (Some(from), Some(to)) = (
            u32_of(info, "output-node-id"),
            u32_of(info, "input-node-id"),
        ) else {
            return false;
        };
        self.store_link(id, from, to)
    }

    fn metadata(&mut self, id: u32, obj: &Value) -> bool {
        let name = obj
            .get("props")
            .map(|p| str_of(p, "metadata.name"))
            .unwrap_or_default();
        if name != "default" && self.defaults_id != Some(id) {
            return false;
        }
        let mut changed = false;
        if self.defaults_id != Some(id) {
            changed |= !self.defaults.is_empty();
            self.defaults.clear();
            self.defaults_id = Some(id);
        }
        let Some(entries) = obj.get("metadata").and_then(Value::as_array) else {
            return changed;
        };
        for e in entries {
            if u32_of(e, "subject") != Some(0) {
                continue;
            }
            let key = str_of(e, "key");
            match e.get("value") {
                None | Some(Value::Null) => {
                    changed |= self.defaults.remove(&key).is_some();
                }
                Some(v) => {
                    let name = v
                        .get("name")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .or_else(|| v.as_str().map(String::from))
                        .unwrap_or_default();
                    if self.defaults.get(&key) != Some(&name) {
                        self.defaults.insert(key, name);
                        changed = true;
                    }
                }
            }
        }
        changed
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

/// Reads `pw-dump --monitor` into minimal typed [`RawObject`] batches,
/// skipping untracked interfaces and verbose params like `EnumFormat`.
pub fn raw_batches<R: std::io::Read>(
    r: R,
) -> impl Iterator<Item = serde_json::Result<Vec<RawObject>>> {
    serde_json::Deserializer::from_reader(r).into_iter::<Vec<RawObject>>()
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

    #[test]
    fn typed_apply_matches_fixture_and_detects_only_tracked_changes() {
        let fixture = include_str!("../fixtures/pw-dump.json");
        let raw: Vec<RawObject> = serde_json::from_str(fixture).unwrap();
        let mut g_raw = Graph::new();
        assert!(g_raw.apply_raw(&raw));
        assert_eq!(g_raw, desk());

        // Re-applying identical tracked state reports no change.
        assert!(!g_raw.apply_raw(&raw));

        // Ports, modules, video nodes, untracked metadata, and EnumFormat-only
        // updates on an audio node return false.
        let sink = g_raw.current(Class::Sink).unwrap();
        let ignored: Vec<RawObject> = serde_json::from_value(json!([
            {
                "id": 700,
                "type": "PipeWire:Interface:Port",
                "info": {
                    "props": {"node.id": sink.id},
                    "params": {"EnumFormat": [{"mediaType": "audio", "rate": 48000}]}
                }
            },
            {
                "id": 701,
                "type": "PipeWire:Interface:Module",
                "info": {"props": {"module.name": "libpipewire-module-protocol-native"}}
            },
            {
                "id": 702,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {"media.class": "Video/Source", "node.name": "webcam"},
                    "params": {"EnumFormat": [{"mediaType": "video"}]}
                }
            },
            {
                "id": 703,
                "type": "PipeWire:Interface:Metadata",
                "props": {"metadata.name": "settings"},
                "metadata": [{"subject": 0, "key": "log.level", "value": "3"}]
            },
            {
                "id": 700,
                "info": null
            },
            {
                "id": sink.id,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": sink.state,
                    "props": {
                        "media.class": "Audio/Sink",
                        "node.name": sink.name,
                        "node.description": sink.description,
                        "node.nick": sink.nick,
                        "object.serial": sink.serial,
                        "device.id": sink.device_id,
                        "card.profile.device": sink.profile_device,
                        "device.api": "alsa",
                        "device.icon-name": sink.form,
                        "client.id": sink.client,
                    },
                    "params": {
                        "EnumFormat": [{"mediaType": "audio", "format": "F32LE"}],
                        "Format": [{"mediaType": "audio", "rate": 48000}]
                    }
                }
            }
        ]))
        .unwrap();
        assert!(!g_raw.apply_raw(&ignored));

        // A tracked audio metadata delta returns true, then false when repeated.
        let meta = g_raw.defaults_id.unwrap();
        let meta_delta: Vec<RawObject> = serde_json::from_value(json!([{
            "id": meta,
            "type": "PipeWire:Interface:Metadata",
            "props": {"metadata.name": "default"},
            "metadata": [{"subject": 0, "key": "default.audio.sink", "value": {"name": "agents_mute"}}]
        }]))
        .unwrap();
        assert!(g_raw.apply_raw(&meta_delta));
        assert!(!g_raw.apply_raw(&meta_delta));
        assert_eq!(g_raw.current(Class::Sink).unwrap().name, "agents_mute");

        // A tracked audio stream arriving and being removed return true.
        let stream: Vec<RawObject> = serde_json::from_value(json!([{
            "id": 950,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {"media.class": "Stream/Output/Audio", "application.name": "mpv"},
                "params": {"Props": [{"mute": false, "channelVolumes": [0.5, 0.5]}]}
            }
        }]))
        .unwrap();
        assert!(g_raw.apply_raw(&stream));
        assert!(!g_raw.apply_raw(&stream));
        let remove: Vec<RawObject> =
            serde_json::from_value(json!([{"id": 950, "info": null}])).unwrap();
        assert!(g_raw.apply_raw(&remove));
        assert!(!g_raw.apply_raw(&remove));
    }

    #[test]
    fn raw_metadata_consumes_non_string_names_without_failing() {
        let batch: Vec<RawObject> = serde_json::from_value(json!([
            {
                "id": 40,
                "type": "PipeWire:Interface:Metadata",
                "props": {"metadata.name": "default"},
                "metadata": [
                    {"subject": 0, "key": "k.null", "value": {"name": null, "extra": 1}},
                    {"subject": 0, "key": "k.num", "value": {"name": 42, "extra": "ok"}},
                    {"subject": 0, "key": "k.bool", "value": {"name": true, "extra": false}},
                    {"subject": 0, "key": "k.obj", "value": {"name": {"nested": [1, 2]}, "extra": 2}},
                    {"subject": 0, "key": "k.arr", "value": {"name": ["a", "b"], "extra": 3}},
                    {"subject": 0, "key": "default.audio.sink", "value": {"name": "desk_sink"}}
                ]
            }
        ]))
        .unwrap();
        let mut g = Graph::new();
        assert!(g.apply_raw(&batch));
        assert_eq!(g.defaults.get("k.null").map(String::as_str), Some(""));
        assert_eq!(g.defaults.get("k.num").map(String::as_str), Some(""));
        assert_eq!(g.defaults.get("k.bool").map(String::as_str), Some(""));
        assert_eq!(g.defaults.get("k.obj").map(String::as_str), Some(""));
        assert_eq!(g.defaults.get("k.arr").map(String::as_str), Some(""));
        assert_eq!(
            g.defaults.get("default.audio.sink").map(String::as_str),
            Some("desk_sink")
        );
    }
}
