//! PipeWire: native `libpipewire` watches the graph, plays probe tones and
//! runs the silent stream that clears a stored mute. `wpctl` and
//! `pw-metadata` still do the moving, so WirePlumber stays the one that
//! keeps what it is told (default nodes, volumes, mutes).

use pipewire as pw;
use points_core::graph::{Class, Graph, Node, Route};
use pw::spa::param::{ParamInfoFlags, ParamType};
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Value};
use pw::spa::utils::Direction;
use pw::spa::utils::result::AsyncSeq;
use pw::stream::{StreamFlags, StreamState};
use pw::types::ObjectType;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

static PW_INIT: Once = Once::new();

fn init_pw() {
    PW_INIT.call_once(pw::init);
}

/// Follows the PipeWire graph and calls `on_graph` with each changed snapshot
/// until the connection ends. Returns why it ended.
///
/// When `POINTS_GRAPH_SOCKET` is set (tests only), reads `pw-dump`-shaped JSON
/// batches from that Unix socket instead of connecting to PipeWire.
pub fn monitor(mut on_graph: impl FnMut(Graph) + 'static) -> String {
    if let Some(sock) = std::env::var_os("POINTS_GRAPH_SOCKET").filter(|s| !s.is_empty()) {
        return monitor_socket(std::path::Path::new(&sock), &mut on_graph);
    }
    init_pw();
    match monitor_native(on_graph) {
        Ok(why) => why,
        Err(e) => format!("cannot connect to PipeWire: {e}"),
    }
}

fn monitor_socket(path: &std::path::Path, on_graph: &mut impl FnMut(Graph)) -> String {
    let stream = match UnixStream::connect(path) {
        Ok(s) => s,
        Err(e) => return format!("cannot connect to graph socket {}: {e}", path.display()),
    };
    let mut graph = Graph::new();
    let mut first = true;
    for batch in points_core::graph::raw_batches(BufReader::with_capacity(1 << 16, stream)) {
        match batch {
            Ok(b) => {
                let changed = graph.apply_raw(&b);
                if first || changed {
                    first = false;
                    on_graph(graph.clone());
                }
            }
            Err(e) => return format!("graph socket: {e}"),
        }
    }
    "graph socket ended".into()
}

fn node_state_str(info: &pw::node::NodeInfoRef) -> String {
    match info.as_raw().state {
        pw::sys::pw_node_state_PW_NODE_STATE_ERROR => "error",
        pw::sys::pw_node_state_PW_NODE_STATE_CREATING => "creating",
        pw::sys::pw_node_state_PW_NODE_STATE_SUSPENDED => "suspended",
        pw::sys::pw_node_state_PW_NODE_STATE_IDLE => "idle",
        pw::sys::pw_node_state_PW_NODE_STATE_RUNNING => "running",
        _ => "",
    }
    .to_string()
}

fn dict_str(props: &pw::spa::utils::dict::DictRef, key: &str) -> String {
    props.get(key).unwrap_or_default().to_string()
}

fn dict_u32(props: &pw::spa::utils::dict::DictRef, key: &str) -> Option<u32> {
    props.get(key)?.trim().parse().ok()
}

fn dict_u64(props: &pw::spa::utils::dict::DictRef, key: &str) -> u64 {
    props
        .get(key)
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or_default()
}

fn dict_pid(props: &pw::spa::utils::dict::DictRef) -> Option<u32> {
    ["application.process.id", "pipewire.sec.pid"]
        .into_iter()
        .filter_map(|k| dict_u32(props, k))
        .find(|p| *p > 1)
}

fn node_from_props(id: u32, props: &pw::spa::utils::dict::DictRef, state: String) -> Option<Node> {
    let class = Class::parse(&dict_str(props, "media.class"))?;
    let name = dict_str(props, "node.name");
    let form = ["device.icon-name", "device.form-factor", "device.icon_name"]
        .into_iter()
        .map(|k| dict_str(props, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let wants = ["target.object", "node.target"]
        .into_iter()
        .map(|k| dict_str(props, k))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let bluetooth = dict_str(props, "device.api") == "bluez5" || name.starts_with("bluez_");
    Some(Node {
        id,
        class: Some(class),
        name,
        description: dict_str(props, "node.description"),
        nick: dict_str(props, "node.nick"),
        serial: dict_u64(props, "object.serial"),
        device_id: dict_u32(props, "device.id"),
        profile_device: dict_u32(props, "card.profile.device"),
        bluetooth,
        form,
        app: dict_str(props, "application.name"),
        binary: dict_str(props, "application.process.binary"),
        pid: dict_pid(props),
        client: dict_u32(props, "client.id"),
        role: dict_str(props, "media.role"),
        wants,
        state,
        level: None,
    })
}

fn apply_node_info(
    graph: &mut Graph,
    id: u32,
    change_mask: u64,
    state: String,
    props: Option<&pw::spa::utils::dict::DictRef>,
) -> bool {
    let props_changed = (change_mask & pw::sys::PW_NODE_CHANGE_MASK_PROPS as u64) != 0;
    let state_changed = (change_mask & pw::sys::PW_NODE_CHANGE_MASK_STATE as u64) != 0;
    if props_changed {
        let Some(p) = props else {
            return false;
        };
        let next_state = if state_changed {
            state
        } else {
            graph
                .nodes
                .get(&id)
                .map(|n| n.state.clone())
                .unwrap_or(state)
        };
        match node_from_props(id, p, next_state) {
            Some(node) => graph.upsert_node(id, node),
            None => graph.remove_node(id),
        }
    } else if state_changed {
        if let Some(n) = graph.nodes.get_mut(&id) {
            if n.state == state {
                false
            } else {
                n.state = state;
                true
            }
        } else {
            false
        }
    } else {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceInfoUpdate {
    Ignore,
    Removed { changed: bool },
    Active { params_changed: bool },
}

fn apply_device_info(
    graph: &mut Graph,
    pending_routes: &mut HashMap<u32, Vec<Route>>,
    id: u32,
    change_mask: u64,
    props: Option<&pw::spa::utils::dict::DictRef>,
) -> DeviceInfoUpdate {
    let props_changed = (change_mask & pw::sys::PW_DEVICE_CHANGE_MASK_PROPS as u64) != 0;
    let params_changed = (change_mask & pw::sys::PW_DEVICE_CHANGE_MASK_PARAMS as u64) != 0;
    if props_changed {
        if let Some(p) = props
            && p.get("media.class") != Some("Audio/Device")
        {
            pending_routes.remove(&id);
            let changed = graph.remove_device(id);
            return DeviceInfoUpdate::Removed { changed };
        }
        graph.upsert_device(id, None);
        DeviceInfoUpdate::Active { params_changed }
    } else if !graph.devices.contains_key(&id) {
        DeviceInfoUpdate::Ignore
    } else {
        DeviceInfoUpdate::Active { params_changed }
    }
}

fn apply_client_info(
    graph: &mut Graph,
    id: u32,
    change_mask: u64,
    props: Option<&pw::spa::utils::dict::DictRef>,
) -> bool {
    if (change_mask & pw::sys::PW_CLIENT_CHANGE_MASK_PROPS as u64) == 0 {
        return false;
    }
    let Some(p) = props else {
        return false;
    };
    graph.upsert_client(id, dict_pid(p))
}

fn parse_level_from_object(obj: &Object) -> (Option<Vec<f64>>, Option<bool>) {
    let mut channels = None;
    let mut mute = None;
    for prop in &obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PROP_channelVolumes => {
                channels = match &prop.value {
                    Value::ValueArray(pw::spa::pod::ValueArray::Float(vs)) => {
                        Some(vs.iter().map(|&v| v as f64).collect())
                    }
                    Value::ValueArray(pw::spa::pod::ValueArray::Double(vs)) => Some(vs.clone()),
                    _ => channels,
                };
            }
            pw::spa::sys::SPA_PROP_mute => {
                if let Value::Bool(m) = prop.value {
                    mute = Some(m);
                }
            }
            _ => {}
        }
    }
    (channels, mute)
}

fn parse_props_pod(bytes: &[u8]) -> Option<(Option<Vec<f64>>, Option<bool>)> {
    let (_, value) = PodDeserializer::deserialize_any_from(bytes).ok()?;
    let Value::Object(obj) = value else {
        return None;
    };
    let (channels, mute) = parse_level_from_object(&obj);
    if channels.is_none() && mute.is_none() {
        return None;
    }
    Some((channels, mute))
}

fn parse_route_pod(bytes: &[u8]) -> Option<Route> {
    let (_, value) = PodDeserializer::deserialize_any_from(bytes).ok()?;
    let Value::Object(obj) = value else {
        return None;
    };
    let mut device: Option<u32> = None;
    let mut output = false;
    let mut available: Option<bool> = None;
    let mut level: Option<points_core::graph::Level> = None;
    for prop in &obj.properties {
        match prop.key {
            pw::spa::sys::SPA_PARAM_ROUTE_device => {
                if let Value::Int(d) = prop.value {
                    device = u32::try_from(d).ok();
                }
            }
            pw::spa::sys::SPA_PARAM_ROUTE_direction => {
                if let Value::Id(id) = prop.value {
                    output = id.0 == pw::spa::sys::SPA_DIRECTION_OUTPUT;
                }
            }
            pw::spa::sys::SPA_PARAM_ROUTE_available => {
                if let Value::Id(id) = prop.value {
                    available = match id.0 {
                        pw::spa::sys::SPA_PARAM_AVAILABILITY_yes => Some(true),
                        pw::spa::sys::SPA_PARAM_AVAILABILITY_no => Some(false),
                        _ => None,
                    };
                }
            }
            pw::spa::sys::SPA_PARAM_ROUTE_props => {
                if let Value::Object(props_obj) = &prop.value {
                    let (channels, mute) = parse_level_from_object(props_obj);
                    if let Some(ch) = channels {
                        level = Some(points_core::graph::Level {
                            channels: ch,
                            mute: mute.unwrap_or(false),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    Some(Route {
        device: device?,
        output,
        level: level?,
        available,
    })
}

fn upsert_route_vec(routes: &mut Vec<Route>, route: Route) {
    if let Some(existing) = routes
        .iter_mut()
        .find(|r| r.device == route.device && r.output == route.output)
    {
        *existing = route;
    } else {
        routes.push(route);
    }
}

#[derive(Default)]
struct Live {
    graph: Graph,
    last_sent: Option<Graph>,
    synced: bool,
    sync_seq: Option<AsyncSeq>,
    needs_resync: bool,
    pending_routes: HashMap<u32, Vec<Route>>,
    // Listener drops before proxy so its hook is removed before the proxy frees.
    nodes: HashMap<u32, (pw::node::NodeListener, pw::node::Node)>,
    devices: HashMap<u32, (pw::device::DeviceListener, pw::device::Device)>,
    clients: HashMap<u32, (pw::client::ClientListener, pw::client::Client)>,
    links: HashMap<u32, (pw::link::LinkListener, pw::link::Link)>,
    metadata: HashMap<u32, (pw::metadata::MetadataListener, pw::metadata::Metadata)>,
}

impl Live {
    fn clear_proxies(&mut self) {
        self.nodes.clear();
        self.devices.clear();
        self.clients.clear();
        self.links.clear();
        self.metadata.clear();
    }
}

fn schedule_sync(core: &pw::core::CoreRc, live: &Rc<RefCell<Live>>) {
    let mut l = live.borrow_mut();
    if l.sync_seq.is_some() {
        l.needs_resync = true;
        return;
    }
    match core.sync(0) {
        Ok(seq) => l.sync_seq = Some(seq),
        Err(_) => l.synced = true,
    }
}

fn take_publish(live: &Rc<RefCell<Live>>) -> Option<Graph> {
    let mut l = live.borrow_mut();
    if !l.synced || l.sync_seq.is_some() {
        return None;
    }
    if l.last_sent.as_ref() == Some(&l.graph) {
        return None;
    }
    let snapshot = l.graph.clone();
    l.last_sent = Some(snapshot.clone());
    Some(snapshot)
}

fn monitor_native(on_graph: impl FnMut(Graph) + 'static) -> Result<String, pw::Error> {
    let main_loop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main_loop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;
    let ended = Rc::new(RefCell::new(String::from("PipeWire went away")));
    let live = Rc::new(RefCell::new(Live::default()));

    let on_graph_cell = Rc::new(RefCell::new(on_graph));
    let publish: Rc<dyn Fn()> = {
        let live = Rc::downgrade(&live);
        let on_graph = Rc::clone(&on_graph_cell);
        Rc::new(move || {
            let Some(live) = live.upgrade() else {
                return;
            };
            let next = take_publish(&live);
            if let Some(g) = next {
                (on_graph.borrow_mut())(g);
            }
        })
    };

    let _core_listener = core
        .add_listener_local()
        .done({
            let core_weak = core.downgrade();
            let live = Rc::clone(&live);
            let publish = Rc::clone(&publish);
            move |id, seq| {
                if id != pw::core::PW_ID_CORE {
                    return;
                }
                let next_sync = {
                    let mut l = live.borrow_mut();
                    if l.sync_seq != Some(seq) {
                        return;
                    }
                    l.sync_seq = None;
                    if l.needs_resync {
                        l.needs_resync = false;
                        true
                    } else {
                        let pending = std::mem::take(&mut l.pending_routes);
                        for (dev_id, routes) in pending {
                            if l.devices.contains_key(&dev_id) {
                                l.graph.upsert_device(dev_id, Some(routes));
                            }
                        }
                        l.synced = true;
                        false
                    }
                };
                if next_sync {
                    if let Some(c) = core_weak.upgrade() {
                        schedule_sync(&c, &live);
                    } else {
                        live.borrow_mut().synced = true;
                        publish();
                    }
                } else {
                    publish();
                }
            }
        })
        .error({
            let main_loop = main_loop.downgrade();
            let ended = Rc::clone(&ended);
            move |id, _seq, _res, message| {
                if id == pw::core::PW_ID_CORE {
                    *ended.borrow_mut() = format!("PipeWire: {message}");
                    if let Some(l) = main_loop.upgrade() {
                        l.quit();
                    }
                }
            }
        })
        .register();

    let _registry_listener = registry
        .add_listener_local()
        .global({
            let reg_weak = registry.downgrade();
            let core_weak = core.downgrade();
            let live = Rc::clone(&live);
            let publish = Rc::clone(&publish);
            move |obj| {
                let Some(reg) = reg_weak.upgrade() else {
                    return;
                };
                let Some(props) = obj.props.as_ref() else {
                    return;
                };
                match obj.type_ {
                    ObjectType::Node => {
                        if let Some(mc) = props.get("media.class")
                            && Class::parse(mc).is_none()
                        {
                            return;
                        }
                        let Ok(proxy) = reg.bind::<pw::node::Node, _>(obj) else {
                            return;
                        };
                        let id = obj.id;
                        if let Some(node) = node_from_props(id, props, String::new()) {
                            live.borrow_mut().graph.upsert_node(id, node);
                        }
                        let live_info = Rc::downgrade(&live);
                        let pub_info = Rc::clone(&publish);
                        let live_param = Rc::downgrade(&live);
                        let pub_param = Rc::clone(&publish);
                        let listener = proxy
                            .add_listener_local()
                            .info(move |info| {
                                let Some(live) = live_info.upgrade() else {
                                    return;
                                };
                                let changed = apply_node_info(
                                    &mut live.borrow_mut().graph,
                                    id,
                                    info.as_raw().change_mask,
                                    node_state_str(info),
                                    info.props(),
                                );
                                if changed {
                                    pub_info();
                                }
                            })
                            .param(move |_seq, param_id, _idx, _next, param| {
                                if param_id != ParamType::Props {
                                    return;
                                }
                                let Some(pod) = param else {
                                    return;
                                };
                                let Some((channels, mute)) = parse_props_pod(pod.as_bytes()) else {
                                    return;
                                };
                                let Some(live) = live_param.upgrade() else {
                                    return;
                                };
                                let changed =
                                    live.borrow_mut().graph.set_node_level(id, channels, mute);
                                if changed {
                                    pub_param();
                                }
                            })
                            .register();
                        proxy.subscribe_params(&[ParamType::Props]);
                        proxy.enum_params(0, Some(ParamType::Props), 0, u32::MAX);
                        live.borrow_mut().nodes.insert(id, (listener, proxy));
                        if let Some(c) = core_weak.upgrade() {
                            schedule_sync(&c, &live);
                        }
                    }
                    ObjectType::Device => {
                        if let Some(mc) = props.get("media.class")
                            && mc != "Audio/Device"
                        {
                            return;
                        }
                        let Ok(proxy) = reg.bind::<pw::device::Device, _>(obj) else {
                            return;
                        };
                        let id = obj.id;
                        let live_info = Rc::downgrade(&live);
                        let pub_info = Rc::clone(&publish);
                        let core_info = core_weak.upgrade().map(|c| c.downgrade());
                        let live_param = Rc::downgrade(&live);
                        let pub_param = Rc::clone(&publish);
                        let listener = proxy
                            .add_listener_local()
                            .info(move |info| {
                                let Some(live) = live_info.upgrade() else {
                                    return;
                                };
                                let update = {
                                    let mut l = live.borrow_mut();
                                    let Live {
                                        graph,
                                        pending_routes,
                                        ..
                                    } = &mut *l;
                                    apply_device_info(
                                        graph,
                                        pending_routes,
                                        id,
                                        info.as_raw().change_mask,
                                        info.props(),
                                    )
                                };
                                match update {
                                    DeviceInfoUpdate::Removed { changed } => {
                                        if changed {
                                            pub_info();
                                        }
                                    }
                                    DeviceInfoUpdate::Ignore => {}
                                    DeviceInfoUpdate::Active { params_changed } => {
                                        if params_changed {
                                            let has_readable_route =
                                                info.params().iter().any(|p| {
                                                    p.id() == ParamType::Route
                                                        && p.flags().contains(ParamInfoFlags::READ)
                                                });
                                            let has_dev = live.borrow().devices.contains_key(&id);
                                            if has_dev {
                                                live.borrow_mut()
                                                    .pending_routes
                                                    .insert(id, Vec::new());
                                                if has_readable_route {
                                                    let l = live.borrow();
                                                    if let Some((_, dev)) = l.devices.get(&id) {
                                                        dev.enum_params(
                                                            0,
                                                            Some(ParamType::Route),
                                                            0,
                                                            u32::MAX,
                                                        );
                                                    }
                                                }
                                                if let Some(c) =
                                                    core_info.as_ref().and_then(|w| w.upgrade())
                                                {
                                                    schedule_sync(&c, &live);
                                                }
                                            }
                                        }
                                    }
                                }
                            })
                            .param(move |_seq, param_id, _idx, _next, param| {
                                if param_id != ParamType::Route {
                                    return;
                                }
                                let Some(pod) = param else {
                                    return;
                                };
                                let Some(route) = parse_route_pod(pod.as_bytes()) else {
                                    return;
                                };
                                let Some(live) = live_param.upgrade() else {
                                    return;
                                };
                                let changed = {
                                    let mut l = live.borrow_mut();
                                    if let Some(pending) = l.pending_routes.get_mut(&id) {
                                        upsert_route_vec(pending, route);
                                        false
                                    } else if l.graph.devices.contains_key(&id) {
                                        l.graph.upsert_device_route(id, route)
                                    } else {
                                        false
                                    }
                                };
                                if changed {
                                    pub_param();
                                }
                            })
                            .register();
                        proxy.subscribe_params(&[ParamType::Route]);
                        live.borrow_mut().devices.insert(id, (listener, proxy));
                        if let Some(c) = core_weak.upgrade() {
                            schedule_sync(&c, &live);
                        }
                    }
                    ObjectType::Client => {
                        let id = obj.id;
                        let changed = live.borrow_mut().graph.upsert_client(id, dict_pid(props));
                        if changed {
                            publish();
                        }
                        let Ok(proxy) = reg.bind::<pw::client::Client, _>(obj) else {
                            return;
                        };
                        let live_info = Rc::downgrade(&live);
                        let pub_info = Rc::clone(&publish);
                        let listener = proxy
                            .add_listener_local()
                            .info(move |info| {
                                let Some(live) = live_info.upgrade() else {
                                    return;
                                };
                                let changed = apply_client_info(
                                    &mut live.borrow_mut().graph,
                                    id,
                                    info.as_raw().change_mask,
                                    info.props(),
                                );
                                if changed {
                                    pub_info();
                                }
                            })
                            .register();
                        live.borrow_mut().clients.insert(id, (listener, proxy));
                        if let Some(c) = core_weak.upgrade() {
                            schedule_sync(&c, &live);
                        }
                    }
                    ObjectType::Link => {
                        let id = obj.id;
                        if let (Some(from), Some(to)) = (
                            dict_u32(props, "link.output.node"),
                            dict_u32(props, "link.input.node"),
                        ) {
                            let changed = live.borrow_mut().graph.upsert_link(id, from, to);
                            if changed {
                                publish();
                            }
                            return;
                        }
                        let Ok(proxy) = reg.bind::<pw::link::Link, _>(obj) else {
                            return;
                        };
                        let live_info = Rc::downgrade(&live);
                        let pub_info = Rc::clone(&publish);
                        let listener = proxy
                            .add_listener_local()
                            .info(move |info| {
                                let Some(live) = live_info.upgrade() else {
                                    return;
                                };
                                let changed = live.borrow_mut().graph.upsert_link(
                                    id,
                                    info.output_node_id(),
                                    info.input_node_id(),
                                );
                                if changed {
                                    pub_info();
                                }
                            })
                            .register();
                        live.borrow_mut().links.insert(id, (listener, proxy));
                        if let Some(c) = core_weak.upgrade() {
                            schedule_sync(&c, &live);
                        }
                    }
                    ObjectType::Metadata => {
                        if props.get("metadata.name") != Some("default") {
                            return;
                        }
                        let id = obj.id;
                        let Ok(proxy) = reg.bind::<pw::metadata::Metadata, _>(obj) else {
                            return;
                        };
                        let changed = live.borrow_mut().graph.set_defaults_id(id);
                        if changed {
                            publish();
                        }
                        let live_prop = Rc::downgrade(&live);
                        let pub_prop = Rc::clone(&publish);
                        let listener = proxy
                            .add_listener_local()
                            .property(move |subject, key, _type_, value| {
                                if subject != 0 {
                                    return 0;
                                }
                                let Some(live) = live_prop.upgrade() else {
                                    return 0;
                                };
                                let changed = {
                                    let mut l = live.borrow_mut();
                                    match key {
                                        None => l.graph.clear_defaults(id),
                                        Some(k) => {
                                            let val = value.map(Graph::parse_metadata_value);
                                            l.graph.set_default_entry(id, k, val)
                                        }
                                    }
                                };
                                if changed {
                                    pub_prop();
                                }
                                0
                            })
                            .register();
                        live.borrow_mut().metadata.insert(id, (listener, proxy));
                        if let Some(c) = core_weak.upgrade() {
                            schedule_sync(&c, &live);
                        }
                    }
                    _ => {}
                }
            }
        })
        .global_remove({
            let live = Rc::clone(&live);
            let publish = Rc::clone(&publish);
            move |id| {
                let (changed, dropped) = {
                    let mut l = live.borrow_mut();
                    l.pending_routes.remove(&id);
                    let n = l.nodes.remove(&id);
                    let dv = l.devices.remove(&id);
                    let cl = l.clients.remove(&id);
                    let lk = l.links.remove(&id);
                    let md = l.metadata.remove(&id);
                    let changed = l.graph.remove_object(id);
                    (changed, (n, dv, cl, lk, md))
                };
                drop(dropped);
                if changed {
                    publish();
                }
            }
        })
        .register();

    schedule_sync(&core, &live);
    main_loop.run();

    // Drop bound listeners and proxies while `core` and `main_loop` are still alive.
    live.borrow_mut().clear_proxies();
    let why = ended.borrow().clone();
    Ok(why)
}

fn s16le_stereo_enum_format() -> Vec<u8> {
    let mut audio_info = pw::spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(pw::spa::param::audio::AudioFormat::S16LE);
    audio_info.set_rate(48_000);
    audio_info.set_channels(2);
    let mut position = [0; pw::spa::param::audio::MAX_CHANNELS];
    position[0] = pw::spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = pw::spa::sys::SPA_AUDIO_CHANNEL_FR;
    audio_info.set_position(position);

    PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(Object {
            type_: pw::spa::sys::SPA_TYPE_OBJECT_Format,
            id: pw::spa::sys::SPA_PARAM_EnumFormat,
            properties: audio_info.into(),
        }),
    )
    .expect("serialize AudioInfoRaw format pod")
    .0
    .into_inner()
}

/// A silent PipeWire playback or capture stream used to trigger WirePlumber
/// to restore and then clear a stored mute (replacing `pw-cat`).
pub struct SilentStream {
    wake: Option<pw::channel::Sender<()>>,
    err: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl SilentStream {
    pub fn start(
        prop_key: &str,
        prop_value: &str,
        node_name: &str,
        input: bool,
    ) -> Result<SilentStream, String> {
        for (label, val) in [
            ("property key", prop_key),
            ("property value", prop_value),
            ("node name", node_name),
        ] {
            if val.contains('\0') {
                return Err(format!("{label} contains a NUL byte"));
            }
        }
        let prop_key = prop_key.to_string();
        let prop_value = prop_value.to_string();
        let node_name = node_name.to_string();
        let err: Arc<Mutex<Option<String>>> = Arc::default();
        let err_thread = Arc::clone(&err);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<pw::channel::Sender<()>, String>>(1);

        let thread = std::thread::Builder::new()
            .name("points-clear-mute".into())
            .spawn(move || {
                init_pw();
                let res = (|| -> Result<(), String> {
                    let main_loop =
                        pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
                    let context =
                        pw::context::ContextRc::new(&main_loop, None).map_err(|e| e.to_string())?;
                    let core = context.connect_rc(None).map_err(|e| e.to_string())?;

                    let (wake_tx, wake_rx) = pw::channel::channel::<()>();
                    let _woken = wake_rx.attach(main_loop.loop_(), {
                        let ml = main_loop.downgrade();
                        move |()| {
                            if let Some(l) = ml.upgrade() {
                                l.quit();
                            }
                        }
                    });

                    let _core_listener = core
                        .add_listener_local()
                        .error({
                            let ml = main_loop.downgrade();
                            let err = Arc::clone(&err_thread);
                            move |id, _seq, _res, message| {
                                if id == pw::core::PW_ID_CORE {
                                    *err.lock().unwrap_or_else(|e| e.into_inner()) =
                                        Some(format!("PipeWire: {message}"));
                                    if let Some(l) = ml.upgrade() {
                                        l.quit();
                                    }
                                }
                            }
                        })
                        .register();

                    let mut props = pw::properties::PropertiesBox::new();
                    props.insert(*pw::keys::MEDIA_TYPE, "Audio");
                    props.insert(
                        *pw::keys::MEDIA_CATEGORY,
                        if input { "Capture" } else { "Playback" },
                    );
                    props.insert(*pw::keys::NODE_NAME, node_name.as_str());
                    props.insert(*pw::keys::MEDIA_NAME, "Points clearing a stored mute");
                    props.insert(prop_key.as_str(), prop_value.as_str());

                    let stream =
                        pw::stream::StreamBox::new(&core, "Points clearing a stored mute", props)
                            .map_err(|e| e.to_string())?;

                    let _listener = stream
                        .add_local_listener_with_user_data(())
                        .state_changed({
                            let ml = main_loop.downgrade();
                            let err = Arc::clone(&err_thread);
                            move |_stream, (), _old, new| {
                                if let StreamState::Error(msg) = new {
                                    *err.lock().unwrap_or_else(|e| e.into_inner()) =
                                        Some(format!("PipeWire stream: {msg}"));
                                    if let Some(l) = ml.upgrade() {
                                        l.quit();
                                    }
                                }
                            }
                        })
                        .process(move |stream, ()| {
                            let Some(mut buffer) = stream.dequeue_buffer() else {
                                return;
                            };
                            if input {
                                return;
                            }
                            let datas = buffer.datas_mut();
                            let Some(data) = datas.first_mut() else {
                                return;
                            };
                            let stride = 4usize;
                            let written = if let Some(slice) = data.data() {
                                let n_frames = (slice.len() / stride).min(2048);
                                let n_bytes = n_frames * stride;
                                slice[..n_bytes].fill(0);
                                n_bytes
                            } else {
                                0
                            };
                            let chunk = data.chunk_mut();
                            *chunk.offset_mut() = 0;
                            *chunk.stride_mut() = stride as i32;
                            *chunk.size_mut() = written as u32;
                        })
                        .register()
                        .map_err(|e| e.to_string())?;

                    let format_bytes = s16le_stereo_enum_format();
                    let pod = Pod::from_bytes(&format_bytes)
                        .ok_or_else(|| "invalid format pod".to_string())?;
                    let mut params = [pod];
                    stream
                        .connect(
                            if input {
                                Direction::Input
                            } else {
                                Direction::Output
                            },
                            None,
                            StreamFlags::AUTOCONNECT
                                | StreamFlags::MAP_BUFFERS
                                | StreamFlags::RT_PROCESS,
                            &mut params,
                        )
                        .map_err(|e| e.to_string())?;

                    let _ = ready_tx.send(Ok(wake_tx));
                    main_loop.run();

                    drop(_listener);
                    drop(stream);
                    drop(_core_listener);
                    drop(_woken);
                    Ok(())
                })();
                if let Err(e) = res {
                    *err_thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("cannot start PipeWire stream thread: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(wake)) => Ok(SilentStream {
                wake: Some(wake),
                err,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("PipeWire stream thread stopped before starting".into())
            }
        }
    }

    pub fn failed(&self) -> Option<String> {
        if let Some(msg) = self.err.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Some(msg);
        }
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            return Some("PipeWire stream ended".into());
        }
        None
    }
}

impl Drop for SilentStream {
    fn drop(&mut self) {
        if let Some(wake) = self.wake.take() {
            let _ = wake.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Raw 48 kHz 16-bit signed LE stereo PCM sine tone: amplitude 0.25 of full
/// scale with 20 ms linear fades so it does not click.
pub fn pcm_tone(hz: f64, secs: f64) -> Vec<u8> {
    let rate = 48_000u32;
    let n = (secs * rate as f64) as u32;
    let fade = (0.02 * rate as f64) as u32;
    let mut pcm = Vec::with_capacity(n as usize * 4);
    for i in 0..n {
        let env = (i.min(n - i) as f64 / fade as f64).min(1.0);
        let v = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() * 0.25 * env;
        let sample = (v * i16::MAX as f64) as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    pcm
}

/// Plays a short probe tone on one output (by `node.name`) via native
/// `libpipewire`, at most 5 seconds (replacing `pw-play`).
///
/// When `POINTS_PROBE_LOG` is set (tests only), appends `<node> <hz>` to that
/// file instead of connecting to PipeWire.
pub fn play_tone(node: &str, hz: f64, secs: f64) -> Result<(), String> {
    if let Some(log) = std::env::var_os("POINTS_PROBE_LOG").filter(|s| !s.is_empty()) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|e| format!("cannot write probe log: {e}"))?;
        writeln!(f, "{node} {hz:.1}").map_err(|e| format!("cannot write probe log: {e}"))?;
        return Ok(());
    }
    if node.contains('\0') {
        return Err("node name contains a NUL byte".into());
    }

    init_pw();
    let main_loop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&main_loop, None).map_err(|e| e.to_string())?;
    let core = context.connect_rc(None).map_err(|e| e.to_string())?;
    let err: Rc<RefCell<Option<String>>> = Rc::default();
    let done = Rc::new(Cell::new(false));

    let timer = main_loop.loop_().add_timer({
        let ml = main_loop.downgrade();
        let err = Rc::clone(&err);
        move |_| {
            *err.borrow_mut() = Some("PipeWire probe stream did not finish".into());
            if let Some(l) = ml.upgrade() {
                l.quit();
            }
        }
    });
    let _ = timer.update_timer(Some(Duration::from_secs(5)), None);

    let _core_listener = core
        .add_listener_local()
        .error({
            let ml = main_loop.downgrade();
            let err = Rc::clone(&err);
            move |id, _seq, _res, message| {
                if id == pw::core::PW_ID_CORE {
                    *err.borrow_mut() = Some(format!("PipeWire: {message}"));
                    if let Some(l) = ml.upgrade() {
                        l.quit();
                    }
                }
            }
        })
        .register();

    let mut props = pw::properties::PropertiesBox::new();
    props.insert(*pw::keys::MEDIA_TYPE, "Audio");
    props.insert(*pw::keys::MEDIA_CATEGORY, "Playback");
    props.insert(*pw::keys::APP_NAME, "Points probe");
    props.insert(*pw::keys::NODE_NAME, "points-probe");
    props.insert(*pw::keys::MEDIA_NAME, "Points probe");
    props.insert("target.object", node);

    let stream =
        pw::stream::StreamBox::new(&core, "Points probe", props).map_err(|e| e.to_string())?;

    struct ToneState {
        pcm: Vec<u8>,
        offset: usize,
        draining: bool,
    }
    let state = ToneState {
        pcm: pcm_tone(hz, secs),
        offset: 0,
        draining: false,
    };

    let _listener = stream
        .add_local_listener_with_user_data(state)
        .state_changed({
            let ml = main_loop.downgrade();
            let err = Rc::clone(&err);
            move |_stream, _st, _old, new| {
                if let StreamState::Error(msg) = new {
                    *err.borrow_mut() = Some(format!("PipeWire probe stream: {msg}"));
                    if let Some(l) = ml.upgrade() {
                        l.quit();
                    }
                }
            }
        })
        .drained({
            let ml = main_loop.downgrade();
            let done = Rc::clone(&done);
            move |_stream, _st| {
                done.set(true);
                if let Some(l) = ml.upgrade() {
                    l.quit();
                }
            }
        })
        .process(move |stream, st| {
            if st.draining {
                return;
            }
            if st.offset >= st.pcm.len() {
                st.draining = true;
                let _ = stream.flush(true);
                return;
            }
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let stride = 4usize;
            let written = {
                let datas = buffer.datas_mut();
                let Some(data) = datas.first_mut() else {
                    return;
                };
                let n_bytes = if let Some(slice) = data.data() {
                    let cap = (slice.len() / stride * stride).min(1024 * stride);
                    let rem = st.pcm.len() - st.offset;
                    let n = cap.min(rem);
                    slice[..n].copy_from_slice(&st.pcm[st.offset..st.offset + n]);
                    st.offset += n;
                    n
                } else {
                    0
                };
                let chunk = data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as i32;
                *chunk.size_mut() = n_bytes as u32;
                n_bytes
            };
            drop(buffer);
            if written == 0 || st.offset >= st.pcm.len() {
                st.draining = true;
                let _ = stream.flush(true);
            }
        })
        .register()
        .map_err(|e| e.to_string())?;

    let format_bytes = s16le_stereo_enum_format();
    let pod = Pod::from_bytes(&format_bytes).ok_or_else(|| "invalid format pod".to_string())?;
    let mut params = [pod];
    stream
        .connect(
            Direction::Output,
            None,
            StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
            &mut params,
        )
        .map_err(|e| e.to_string())?;

    main_loop.run();

    drop(_listener);
    drop(stream);
    drop(timer);
    drop(_core_listener);

    if done.get() {
        Ok(())
    } else {
        Err(err
            .borrow_mut()
            .take()
            .unwrap_or_else(|| "PipeWire probe stream ended early".into()))
    }
}

fn wait_sleep(
    child: &mut Child,
    deadline: Instant,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn wait_until(
    child: &mut Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    let deadline = Instant::now() + timeout;
    // SAFETY: syscall invokes Linux pidfd_open with the child's pid and flags 0.
    let raw = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            child.id() as libc::c_int,
            0 as libc::c_uint,
        )
    };
    if raw < 0 {
        return wait_sleep(child, deadline);
    }
    // SAFETY: pidfd_open returned a new owned file descriptor on success.
    let fd = unsafe { OwnedFd::from_raw_fd(raw as RawFd) };
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(None);
        }
        let ms = rem.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd points to one valid pollfd referencing our owned pidfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc > 0 {
            return child.wait().map(Some);
        }
        if rc == 0 {
            return Ok(None);
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return wait_sleep(child, deadline);
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn wait_until(
    child: &mut Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    wait_sleep(child, Instant::now() + timeout)
}

/// One `wpctl` (or `pw-metadata`) call, at most 3 seconds.
fn tool(program: &str, args: &[String]) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    match wait_until(&mut child, Duration::from_secs(3)) {
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(status)) => {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                use std::io::Read;
                let _ = e.read_to_string(&mut err);
            }
            Err(format!(
                "{program} {} failed ({status}): {}",
                args.join(" "),
                err.trim()
            ))
        }
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("{program} {} did not answer", args.join(" ")))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Makes a node the default output or input (and WirePlumber's
    /// configured one, so it sticks). Tagged with its class so sink and
    /// source switches coalesce separately.
    Default(u32, Class),
    /// An ordered fallback-stack hop (`guard_fallbacks`), never coalesced away.
    DefaultHop(u32),
    /// Volume as people see it, 1.0 at 100%.
    Volume(u32, f64),
    Mute(u32, bool),
    /// Sends a stream to a device by its `node.name` (`target.object` in
    /// the default metadata, what pavucontrol does through pipewire-pulse),
    /// or with `None` lets it follow the default again. WirePlumber does
    /// the moving.
    Target(u32, Option<String>),
}

pub fn run(cmd: &Cmd) -> Result<(), String> {
    let (program, args): (&str, Vec<String>) = match cmd {
        Cmd::Default(id, _) | Cmd::DefaultHop(id) => {
            ("wpctl", vec!["set-default".into(), id.to_string()])
        }
        Cmd::Volume(id, v) => (
            "wpctl",
            vec![
                "set-volume".into(),
                id.to_string(),
                format!("{:.4}", v.max(0.0)),
            ],
        ),
        Cmd::Mute(id, on) => (
            "wpctl",
            vec![
                "set-mute".into(),
                id.to_string(),
                if *on { "1" } else { "0" }.into(),
            ],
        ),
        Cmd::Target(id, Some(name)) => (
            "pw-metadata",
            vec![id.to_string(), "target.object".into(), name.clone()],
        ),
        Cmd::Target(id, None) => (
            "pw-metadata",
            vec!["-d".into(), id.to_string(), "target.object".into()],
        ),
    };
    tool(program, &args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw::spa::pod::{Property, PropertyFlags, ValueArray};
    use pw::spa::utils::Id;

    fn serialize_obj(obj: Object) -> Vec<u8> {
        PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
            .unwrap()
            .0
            .into_inner()
    }

    #[test]
    fn parses_props_pod_volumes_and_mute() {
        let bytes = serialize_obj(Object {
            type_: pw::spa::sys::SPA_TYPE_OBJECT_Props,
            id: pw::spa::sys::SPA_PARAM_Props,
            properties: vec![
                Property {
                    key: pw::spa::sys::SPA_PROP_mute,
                    flags: PropertyFlags::empty(),
                    value: Value::Bool(true),
                },
                Property {
                    key: pw::spa::sys::SPA_PROP_channelVolumes,
                    flags: PropertyFlags::empty(),
                    value: Value::ValueArray(ValueArray::Float(vec![0.125, 0.125])),
                },
            ],
        });
        let (channels, mute) = parse_props_pod(&bytes).unwrap();
        assert_eq!(channels, Some(vec![0.125, 0.125]));
        assert_eq!(mute, Some(true));

        let mute_only = serialize_obj(Object {
            type_: pw::spa::sys::SPA_TYPE_OBJECT_Props,
            id: pw::spa::sys::SPA_PARAM_Props,
            properties: vec![Property {
                key: pw::spa::sys::SPA_PROP_mute,
                flags: PropertyFlags::empty(),
                value: Value::Bool(false),
            }],
        });
        let (channels, mute) = parse_props_pod(&mute_only).unwrap();
        assert_eq!(channels, None);
        assert_eq!(mute, Some(false));
    }

    #[test]
    fn parses_route_pod_directions_availability_and_level() {
        let make = |dir: u32, avail: u32, with_volumes: bool| {
            let mut props = vec![Property {
                key: pw::spa::sys::SPA_PROP_mute,
                flags: PropertyFlags::empty(),
                value: Value::Bool(true),
            }];
            if with_volumes {
                props.push(Property {
                    key: pw::spa::sys::SPA_PROP_channelVolumes,
                    flags: PropertyFlags::empty(),
                    value: Value::ValueArray(ValueArray::Float(vec![0.25, 0.25])),
                });
            }
            serialize_obj(Object {
                type_: pw::spa::sys::SPA_TYPE_OBJECT_ParamRoute,
                id: pw::spa::sys::SPA_PARAM_Route,
                properties: vec![
                    Property {
                        key: pw::spa::sys::SPA_PARAM_ROUTE_device,
                        flags: PropertyFlags::empty(),
                        value: Value::Int(5),
                    },
                    Property {
                        key: pw::spa::sys::SPA_PARAM_ROUTE_direction,
                        flags: PropertyFlags::empty(),
                        value: Value::Id(Id(dir)),
                    },
                    Property {
                        key: pw::spa::sys::SPA_PARAM_ROUTE_available,
                        flags: PropertyFlags::empty(),
                        value: Value::Id(Id(avail)),
                    },
                    Property {
                        key: pw::spa::sys::SPA_PARAM_ROUTE_props,
                        flags: PropertyFlags::empty(),
                        value: Value::Object(Object {
                            type_: pw::spa::sys::SPA_TYPE_OBJECT_Props,
                            id: pw::spa::sys::SPA_PARAM_Props,
                            properties: props,
                        }),
                    },
                ],
            })
        };

        let out_yes = parse_route_pod(&make(
            pw::spa::sys::SPA_DIRECTION_OUTPUT,
            pw::spa::sys::SPA_PARAM_AVAILABILITY_yes,
            true,
        ))
        .unwrap();
        assert_eq!(out_yes.device, 5);
        assert!(out_yes.output);
        assert_eq!(out_yes.available, Some(true));
        assert!(out_yes.level.mute);
        assert_eq!(out_yes.level.channels, vec![0.25, 0.25]);

        let in_no = parse_route_pod(&make(
            pw::spa::sys::SPA_DIRECTION_INPUT,
            pw::spa::sys::SPA_PARAM_AVAILABILITY_no,
            true,
        ))
        .unwrap();
        assert!(!in_no.output);
        assert_eq!(in_no.available, Some(false));

        let unknown = parse_route_pod(&make(
            pw::spa::sys::SPA_DIRECTION_OUTPUT,
            pw::spa::sys::SPA_PARAM_AVAILABILITY_unknown,
            true,
        ))
        .unwrap();
        assert_eq!(unknown.available, None);

        assert!(
            parse_route_pod(&make(
                pw::spa::sys::SPA_DIRECTION_OUTPUT,
                pw::spa::sys::SPA_PARAM_AVAILABILITY_yes,
                false,
            ))
            .is_none()
        );
    }

    #[test]
    fn pcm_tone_has_expected_length_fades_and_amplitude() {
        let pcm = pcm_tone(440.0, 0.6);
        assert_eq!(pcm.len(), (48_000.0 * 0.6) as usize * 4);
        let first = i16::from_le_bytes([pcm[0], pcm[1]]);
        let last = i16::from_le_bytes([pcm[pcm.len() - 4], pcm[pcm.len() - 3]]);
        assert_eq!(first, 0);
        assert!(last.abs() < 32, "expected fade-out end near 0, got {last}");
        let peak = pcm
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs())
            .max()
            .unwrap();
        let expected = (0.25 * i16::MAX as f64) as u16;
        assert!(peak.abs_diff(expected) < 64, "peak {peak} vs {expected}");
    }

    #[test]
    fn apply_node_info_gates_props_on_change_mask() {
        init_pw();
        let mut graph = Graph::new();
        let empty = pw::properties::PropertiesBox::new();

        let mut sink_props = pw::properties::PropertiesBox::new();
        sink_props.insert("media.class", "Audio/Sink");
        sink_props.insert(
            "node.name",
            "alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen.HiFi__Line1__sink",
        );
        sink_props.insert("node.description", "Scarlett Solo 4th Gen");

        assert!(apply_node_info(
            &mut graph,
            83,
            pw::sys::PW_NODE_CHANGE_MASK_ALL as u64,
            "idle".into(),
            Some(sink_props.dict()),
        ));
        assert!(graph.set_node_level(83, Some(vec![0.125, 0.125]), Some(false)));

        // State-only update carrying a non-null empty dict must keep the node.
        assert!(apply_node_info(
            &mut graph,
            83,
            pw::sys::PW_NODE_CHANGE_MASK_STATE as u64,
            "running".into(),
            Some(empty.dict()),
        ));
        let node = graph.nodes.get(&83).expect("node should remain in graph");
        assert_eq!(node.class, Some(Class::Sink));
        assert_eq!(
            node.name,
            "alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen.HiFi__Line1__sink"
        );
        assert_eq!(node.description, "Scarlett Solo 4th Gen");
        assert_eq!(node.state, "running");
        assert_eq!(
            node.level.as_ref().map(|l| l.channels.clone()),
            Some(vec![0.125, 0.125])
        );

        // Params-only update carrying an empty dict is a no-op.
        assert!(!apply_node_info(
            &mut graph,
            83,
            pw::sys::PW_NODE_CHANGE_MASK_PARAMS as u64,
            "suspended".into(),
            Some(empty.dict()),
        ));
        assert_eq!(graph.nodes.get(&83).unwrap().state, "running");

        // Props-only update without STATE preserves the existing state.
        sink_props.insert("node.description", "Desk");
        assert!(apply_node_info(
            &mut graph,
            83,
            pw::sys::PW_NODE_CHANGE_MASK_PROPS as u64,
            "creating".into(),
            Some(sink_props.dict()),
        ));
        let node = graph.nodes.get(&83).unwrap();
        assert_eq!(node.description, "Desk");
        assert_eq!(node.state, "running");

        // Real PROPS update with non-tracked class (or empty dict) removes the node.
        assert!(apply_node_info(
            &mut graph,
            83,
            pw::sys::PW_NODE_CHANGE_MASK_PROPS as u64,
            "suspended".into(),
            Some(empty.dict()),
        ));
        assert!(!graph.nodes.contains_key(&83));
    }

    #[test]
    fn apply_device_info_gates_props_on_change_mask() {
        init_pw();
        let mut graph = Graph::new();
        let mut pending_routes = HashMap::new();
        let empty = pw::properties::PropertiesBox::new();

        let mut dev_props = pw::properties::PropertiesBox::new();
        dev_props.insert("media.class", "Audio/Device");

        assert_eq!(
            apply_device_info(
                &mut graph,
                &mut pending_routes,
                57,
                pw::sys::PW_DEVICE_CHANGE_MASK_ALL as u64,
                Some(dev_props.dict()),
            ),
            DeviceInfoUpdate::Active {
                params_changed: true
            }
        );
        let route = Route {
            device: 2,
            output: true,
            level: points_core::graph::Level {
                channels: vec![0.125, 0.125],
                mute: false,
            },
            available: None,
        };
        assert!(graph.upsert_device_route(57, route.clone()));

        // Params-only update carrying an empty dict must keep the device and routes.
        assert_eq!(
            apply_device_info(
                &mut graph,
                &mut pending_routes,
                57,
                pw::sys::PW_DEVICE_CHANGE_MASK_PARAMS as u64,
                Some(empty.dict()),
            ),
            DeviceInfoUpdate::Active {
                params_changed: true
            }
        );
        assert_eq!(graph.devices.get(&57).unwrap().routes, vec![route]);

        // Real PROPS update changing media.class removes the device and pending routes.
        let mut video_props = pw::properties::PropertiesBox::new();
        video_props.insert("media.class", "Video/Device");
        pending_routes.insert(57, Vec::new());
        assert_eq!(
            apply_device_info(
                &mut graph,
                &mut pending_routes,
                57,
                pw::sys::PW_DEVICE_CHANGE_MASK_PROPS as u64,
                Some(video_props.dict()),
            ),
            DeviceInfoUpdate::Removed { changed: true }
        );
        assert!(!graph.devices.contains_key(&57));
        assert!(!pending_routes.contains_key(&57));

        // Subsequent params-only update must not re-add the removed device.
        assert_eq!(
            apply_device_info(
                &mut graph,
                &mut pending_routes,
                57,
                pw::sys::PW_DEVICE_CHANGE_MASK_PARAMS as u64,
                Some(empty.dict()),
            ),
            DeviceInfoUpdate::Ignore
        );
        assert!(!graph.devices.contains_key(&57));
    }

    #[test]
    fn apply_client_info_gates_props_on_change_mask() {
        init_pw();
        let mut graph = Graph::new();
        let empty = pw::properties::PropertiesBox::new();

        let mut client_props = pw::properties::PropertiesBox::new();
        client_props.insert("pipewire.sec.pid", "4242");

        assert!(apply_client_info(
            &mut graph,
            65,
            pw::sys::PW_CLIENT_CHANGE_MASK_PROPS as u64,
            Some(client_props.dict()),
        ));
        assert_eq!(graph.clients.get(&65).and_then(|c| c.pid), Some(4242));

        assert!(!apply_client_info(&mut graph, 65, 0, Some(empty.dict()),));
        assert_eq!(graph.clients.get(&65).and_then(|c| c.pid), Some(4242));
    }
}
