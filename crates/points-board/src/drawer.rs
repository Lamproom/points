//! The drawer: where sound goes, from the bar's lamp.
//!
//! Three views. Mixer: the output and the mic with their sliders, then every
//! app playing or recording with its workspace beside it, where it plays,
//! and its own slider. Devices: every output and input, the default lit,
//! one click to make another the default. Log: the route log, newest first.
//! The keys are bar-anchor's convention plus j and k to move, h and l for
//! the volume, m to mute, o for the next output and Enter to pick.

use crate::osd::Osd;
use bar_anchor::Anchor;
use bar_anchor::drawer::{Close, Drawer, Opening, Options, ToggleAction};
use bar_anchor::keys::{self, Nav, NavKeys};
use bar_anchor::link::Link;
use bar_anchor::widgets::{self, Footer, Header, Notice, Status, Tabs, Tone, label};
use gtk::prelude::*;
use gtk::{gdk, glib};
use points_core::bar::glyph;
use points_core::config::Config;
use points_core::journal;
use points_core::model::{App, Endpoint, Level, Snapshot};
use points_core::protocol::{Change, Event, Request, Target};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub enum Msg {
    /// Another app's drawer opened: close this one.
    OtherDrawerOpened,
    /// The daemon's subscription: up again, an event, or gone.
    Link(Link<Event>),
    ConfigChanged,
    /// A command failed; say why.
    Error(String),
}

/// Points' own widgets, over bar-anchor's look.
const APP_CSS: &str = include_str!("style.css");

/// How long a slider the user moved ignores the daemon, so it does not jump
/// back before PipeWire catches up.
const SLIDE_HOLD: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Mixer,
    Devices,
    Log,
}

impl View {
    const ALL: [View; 3] = [View::Mixer, View::Devices, View::Log];

    fn label(self) -> &'static str {
        match self {
            View::Mixer => "Mixer",
            View::Devices => "Devices",
            View::Log => "Log",
        }
    }

    pub fn parse(s: &str) -> Option<View> {
        match s {
            "mixer" => Some(View::Mixer),
            "devices" => Some(View::Devices),
            "log" => Some(View::Log),
            _ => None,
        }
    }
}

/// Draws a widget into a PNG once it has a size, then quits.
pub fn capture(widget: gtk::Widget, out: std::path::PathBuf, app: gtk::Application) {
    let tries = Rc::new(Cell::new(0));
    glib::timeout_add_local(Duration::from_millis(300), move || {
        let (w, h) = (widget.width(), widget.height());
        let paintable = gtk::WidgetPaintable::new(Some(&widget));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, w as f64, h as f64);
        tries.set(tries.get() + 1);
        match (
            snapshot.to_node(),
            widget.native().and_then(|n| n.renderer()),
        ) {
            (Some(node), Some(renderer)) if w > 0 && h > 0 => {
                let tex = renderer.render_texture(&node, None);
                match tex.save_to_png(&out) {
                    Ok(()) => println!("{} {w}x{h}", out.display()),
                    Err(e) => eprintln!("points-board: {e}"),
                }
            }
            _ if tries.get() < 30 => return glib::ControlFlow::Continue,
            _ => eprintln!("points-board: nothing to draw ({w}x{h})"),
        }
        app.quit();
        glib::ControlFlow::Break
    });
}

/// The tooltip, and the name a screen reader reads instead of the glyph.
fn describe(w: &impl IsA<gtk::Widget>, tip: &str) {
    w.set_tooltip_text(Some(tip));
    w.upcast_ref::<gtk::Widget>()
        .update_property(&[gtk::accessible::Property::Label(tip)]);
}

fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        w.add_css_class(class);
    } else {
        w.remove_css_class(class);
    }
}

/// Sends a command, and reports its error back to the drawer.
fn send_with(tx: &async_channel::Sender<Msg>, req: Request) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let error = match points_core::protocol::request(&req) {
            Ok(r) => r.error,
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(e) = error {
            let _ = tx.send_blocking(Msg::Error(e));
        }
    });
}

fn percent(v: Option<f64>) -> String {
    v.map(|v| format!("{:.0}%", v * 100.0))
        .unwrap_or_else(|| "-".into())
}

/// One mixer row: an output, an input or an app, with its slider.
struct Row {
    id: u32,
    root: gtk::Box,
    name: gtk::Label,
    icon: gtk::Label,
    aside: gtk::Label,
    value: gtk::Label,
    mute: gtk::Button,
    /// Where an app plays, and a menu of the other devices to send it to.
    device: Option<gtk::MenuButton>,
    /// On a held app: plays it on the real output while pressed.
    listen: Option<gtk::Button>,
    scale: gtk::Scale,
    /// When the user last moved this slider.
    slid: Rc<Cell<Option<Instant>>>,
    /// Set while the slider is set from a snapshot, so it is not a drag.
    updating: Rc<Cell<bool>>,
    muted: Cell<bool>,
    volume: Cell<Option<f64>>,
}

pub struct Board {
    drawer: Rc<Drawer>,
    pub osd: Rc<Osd>,
    tx: async_channel::Sender<Msg>,
    snap: RefCell<Option<Snapshot>>,
    cfg: RefCell<Config>,
    online: Cell<bool>,

    header: Header,
    notice: Notice,
    tabs: Tabs<View>,
    view: Cell<View>,
    pages: gtk::Stack,
    mixer: gtk::Box,
    /// Under the mixer: the apps WirePlumber will start muted.
    stored: gtk::Box,
    stored_sig: RefCell<String>,
    devices: gtk::Box,
    log: gtk::Box,
    panel: gtk::Box,
    footer: Footer,

    rows: RefCell<Vec<Rc<Row>>>,
    /// What the mixer rows were built from, so a snapshot that only moves
    /// volumes updates them in place (and a drag survives it).
    rows_sig: RefCell<String>,
    devices_sig: RefCell<String>,
    log_sig: RefCell<String>,
    device_ids: RefCell<Vec<(u32, bool)>>,
    selected: Cell<usize>,
    /// Debounced slider changes, by node id.
    slides: RefCell<HashMap<u32, glib::SourceId>>,
}

impl Board {
    /// `layer` false draws into plain windows, for screenshots.
    pub fn new(app: &gtk::Application, tx: async_channel::Sender<Msg>, layer: bool) -> Rc<Board> {
        let (cfg, _) = Config::load();
        let header = Header::new("POINTS");
        header.set_tone(Status::Idle, "");
        let notice = Notice::new();
        notice
            .widget()
            .set_accessible_role(gtk::AccessibleRole::Alert);

        let items: Vec<(View, &str)> = View::ALL.iter().map(|v| (*v, v.label())).collect();
        let tabs = Tabs::new(&items, false);
        tabs.select(View::Mixer);

        let page = || {
            let b = gtk::Box::new(gtk::Orientation::Vertical, 8);
            b.add_css_class("page");
            b
        };
        let (mixer, devices, log) = (page(), page(), page());
        let stored = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let mixer_page = gtk::Box::new(gtk::Orientation::Vertical, 8);
        mixer_page.append(&mixer);
        mixer_page.append(&stored);
        let pages = gtk::Stack::new();
        pages.set_vhomogeneous(false);
        pages.set_interpolate_size(true);
        pages.set_transition_type(gtk::StackTransitionType::Crossfade);
        pages.set_transition_duration(120);
        for (v, b) in [
            (View::Mixer, &mixer_page),
            (View::Devices, &devices),
            (View::Log, &log),
        ] {
            let scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .child(b)
                .build();
            pages.add_named(&scroll, Some(v.label()));
        }

        let footer = Footer::new();
        let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
        panel.add_css_class("panel");
        panel.append(&header.root);
        panel.append(notice.widget());
        panel.append(tabs.widget());
        panel.append(&pages);
        panel.append(footer.widget());

        let drawer = Drawer::new(
            app,
            &panel,
            Options {
                width: cfg.drawer.width,
                max_height: cfg.drawer.max_height,
                gap: cfg.drawer.gap,
                layer: layer && bar_anchor::drawer::layer_shell_available(),
                join_drawers: layer,
                ..Options::new("points", "Points")
            },
        );
        bar_anchor::look::install(
            drawer.window(),
            "points",
            APP_CSS,
            Some(points_core::paths::style_file()),
        );
        bar_anchor::look::set_font(cfg.theme.font.as_deref());
        let osd = Osd::new(app, &cfg, layer);
        let b = Rc::new(Board {
            drawer,
            osd,
            tx,
            snap: RefCell::new(None),
            cfg: RefCell::new(cfg),
            online: Cell::new(false),
            header,
            notice,
            tabs,
            view: Cell::new(View::Mixer),
            pages,
            mixer,
            stored,
            stored_sig: RefCell::new(String::new()),
            devices,
            log,
            panel,
            footer,
            rows: RefCell::new(vec![]),
            rows_sig: RefCell::new(String::new()),
            devices_sig: RefCell::new(String::new()),
            log_sig: RefCell::new(String::new()),
            device_ids: RefCell::new(vec![]),
            selected: Cell::new(0),
            slides: RefCell::new(HashMap::new()),
        });
        b.connect();
        b
    }

    fn connect(self: &Rc<Self>) {
        let w = Rc::downgrade(self);
        self.tabs.connect_selected(move |v| {
            if let Some(b) = w.upgrade() {
                b.set_view(v);
            }
        });
        let w = Rc::downgrade(self);
        keys::attach(self.drawer.window(), move |press| match w.upgrade() {
            Some(b) => b.key(press),
            None => glib::Propagation::Proceed,
        });
        let w = Rc::downgrade(self);
        self.drawer.on_close(move |_| {
            if let Some(b) = w.upgrade() {
                b.selected.set(0);
            }
        });
    }

    pub fn drawer(&self) -> &Rc<Drawer> {
        &self.drawer
    }

    pub fn handle(self: &Rc<Self>, msg: Msg) {
        match msg {
            Msg::OtherDrawerOpened => {
                self.drawer.close(Close::OtherDrawer);
            }
            Msg::Link(Link::Up) => {
                self.drawer.reconnected();
                self.notice.set_offline(None);
            }
            Msg::Link(Link::Down) => {
                self.online.set(false);
                self.notice
                    .set_offline(Some("The Points daemon is not running"));
            }
            Msg::Link(Link::Event(e)) => self.event(e),
            Msg::ConfigChanged => {
                let cfg = match Config::load() {
                    (cfg, None) => cfg,
                    _ => self.cfg.borrow().clone(),
                };
                bar_anchor::look::set_font(cfg.theme.font.as_deref());
                self.drawer
                    .set_geometry(cfg.drawer.width, cfg.drawer.max_height, cfg.drawer.gap);
                self.osd.set_config(&cfg);
                *self.cfg.borrow_mut() = cfg;
            }
            Msg::Error(e) => self.notice.flash(&e, Tone::Error, widgets::FLASH_ERROR),
        }
    }

    fn event(self: &Rc<Self>, e: Event) {
        match e {
            Event::Snapshot { snapshot } => self.load(*snapshot),
            Event::Show { anchor, view } => {
                self.show(anchor, view.as_deref().and_then(View::parse))
            }
            Event::Toggle { anchor, view } => {
                let v = view.as_deref().and_then(View::parse);
                let same = v.is_none_or(|v| v == self.view.get());
                match self.drawer.toggle(same) {
                    ToggleAction::Hide => {
                        self.drawer.close(Close::Asked);
                    }
                    ToggleAction::Open | ToggleAction::Switch => self.show(anchor, v),
                    ToggleAction::Ignore => {}
                }
            }
            Event::Hide => {
                self.drawer.close(Close::Asked);
            }
            Event::Osd { osd } => self.osd.show(&osd),
            Event::Quit => self.drawer.exit(0),
        }
    }

    pub fn load(self: &Rc<Self>, s: Snapshot) {
        self.online.set(true);
        *self.snap.borrow_mut() = Some(s);
        if self.drawer.is_open() {
            self.render();
        }
    }

    pub fn show(self: &Rc<Self>, anchor: Option<Anchor>, view: Option<View>) {
        if let Some(v) = view {
            self.set_view(v);
        }
        let w = Rc::downgrade(self);
        let opening = self.drawer.open(anchor, move |_| {
            if let Some(b) = w.upgrade() {
                b.render();
            }
        });
        if opening == Opening::Fresh && view.is_none() {
            self.set_view(View::Mixer);
        }
    }

    fn set_view(self: &Rc<Self>, v: View) {
        self.view.set(v);
        self.tabs.select(v);
        self.pages.set_visible_child_name(v.label());
        self.selected.set(0);
        self.footer.set_hints(match v {
            View::Mixer => &[
                ("j k", "move"),
                ("h l", "volume"),
                ("m", "mute"),
                ("d", "send to"),
                ("o", "output"),
                ("Esc", "close"),
            ],
            View::Devices => &[
                ("j k", "move"),
                ("\u{21b5}", "use it"),
                ("o", "next output"),
                ("Esc", "close"),
            ],
            View::Log => &[("o", "next output"), ("Esc", "close")],
        });
        self.render();
    }

    pub fn shoot(self: &Rc<Self>, out: std::path::PathBuf, app: gtk::Application) {
        self.drawer.spring().settle();
        capture(self.panel.clone().upcast(), out, app);
    }

    fn send(&self, req: Request) {
        send_with(&self.tx, req);
    }

    fn key(self: &Rc<Self>, press: keys::Press) -> glib::Propagation {
        match press.nav(NavKeys {
            tabs: View::ALL.len(),
            ..Default::default()
        }) {
            Some(Nav::Close) => {
                self.drawer.close(Close::Escape);
                return glib::Propagation::Stop;
            }
            Some(Nav::Tab(i)) => {
                self.set_view(View::ALL[i.min(View::ALL.len() - 1)]);
                return glib::Propagation::Stop;
            }
            Some(n @ (Nav::NextTab | Nav::PrevTab)) => {
                let by = if n == Nav::NextTab { 1 } else { -1 };
                if let Some(v) = widgets::step(&View::ALL, Some(self.view.get()), by) {
                    self.set_view(v);
                }
                return glib::Propagation::Stop;
            }
            _ => {}
        }
        let step = self.cfg.borrow().volume.step as i32;
        match press.key {
            gdk::Key::j | gdk::Key::Down => self.move_by(1),
            gdk::Key::k | gdk::Key::Up => self.move_by(-1),
            gdk::Key::o => self.send(Request::Cycle { input: false }),
            gdk::Key::h | gdk::Key::Left if self.view.get() == View::Mixer => self.nudge(-step),
            gdk::Key::l | gdk::Key::Right if self.view.get() == View::Mixer => self.nudge(step),
            gdk::Key::m if self.view.get() == View::Mixer => self.toggle_mute(),
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::d
                if self.view.get() == View::Mixer =>
            {
                if let Some(chip) = self.selected_row().and_then(|r| r.device.clone()) {
                    chip.popup();
                }
            }
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space
                if self.view.get() == View::Devices =>
            {
                self.pick_selected()
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn move_by(&self, by: i32) {
        let n = match self.view.get() {
            View::Mixer => self.rows.borrow().len(),
            View::Devices => self.device_ids.borrow().len(),
            View::Log => 0,
        };
        if n == 0 {
            return;
        }
        let i = (self.selected.get() as i32 + by).rem_euclid(n as i32) as usize;
        self.selected.set(i);
        self.mark_selected();
    }

    fn mark_selected(&self) {
        let sel = self.selected.get();
        for (i, r) in self.rows.borrow().iter().enumerate() {
            set_class(
                &r.root,
                "selected",
                self.view.get() == View::Mixer && i == sel,
            );
        }
        let mut i = 0;
        let mut child = self.devices.first_child();
        while let Some(c) = child {
            if c.has_css_class("device") {
                set_class(&c, "selected", self.view.get() == View::Devices && i == sel);
                i += 1;
            }
            child = c.next_sibling();
        }
    }

    fn selected_row(&self) -> Option<Rc<Row>> {
        self.rows.borrow().get(self.selected.get()).cloned()
    }

    fn nudge(&self, by: i32) {
        if let Some(r) = self.selected_row() {
            self.send(Request::Volume {
                target: Target::Node { id: r.id },
                change: Change::Step { by },
                osd: false,
            });
        }
    }

    fn toggle_mute(&self) {
        if let Some(r) = self.selected_row() {
            self.send(Request::Mute {
                target: Target::Node { id: r.id },
                on: Some(!r.muted.get()),
                osd: false,
            });
        }
    }

    fn pick_selected(&self) {
        if let Some((id, input)) = self.device_ids.borrow().get(self.selected.get()).copied() {
            self.send(Request::Pick {
                input,
                name: id.to_string(),
            });
        }
    }

    fn render(self: &Rc<Self>) {
        let snap = self.snap.borrow();
        let Some(s) = snap.as_ref() else {
            self.header.set_sub("waiting for the daemon");
            self.header.set_tone(Status::Idle, "");
            return;
        };
        let (status, chip) = match s.level {
            Level::Quiet => (Status::Go, ""),
            Level::Muted => (Status::Idle, "muted"),
            Level::Amber => (
                Status::Caution,
                if s.meeting && s.input().is_some_and(|i| i.muted) {
                    "muted"
                } else if s.preflight.is_some() {
                    "meeting"
                } else {
                    "nowhere"
                },
            ),
            Level::Offline => (Status::Idle, "offline"),
        };
        self.header.set_tone(status, chip);
        self.header.set_sub(&match s.output() {
            Some(o) if o.muted => format!("{} \u{b7} muted", o.label),
            Some(o) => format!("{} \u{b7} {}", o.label, percent(o.volume)),
            None => "no output".into(),
        });
        let standing = s
            .config_error
            .as_ref()
            .map(|e| (format!("Config problem, using defaults: {e}"), Tone::Error))
            .or_else(|| s.amber_reason().map(|r| (r, Tone::Info)));
        self.notice
            .set_standing(standing.as_ref().map(|(t, tone)| (t.as_str(), *tone)));
        match self.view.get() {
            View::Mixer => self.render_mixer(s),
            View::Devices => self.render_devices(s),
            View::Log => self.render_log(s),
        }
        drop(snap);
        self.mark_selected();
    }

    fn render_mixer(self: &Rc<Self>, s: &Snapshot) {
        // Rows to show: the output, the input, then the apps.
        let mut want: Vec<(u32, String, String, &'static str)> = vec![];
        if let Some(o) = s.output() {
            want.push((o.id, "OUTPUT".into(), o.label.clone(), "device"));
        }
        if let Some(i) = s.input() {
            want.push((i.id, "INPUT".into(), i.label.clone(), "device"));
        }
        for a in &s.apps {
            want.push((
                a.id,
                String::new(),
                a.app.clone(),
                if a.capture { "capture" } else { "app" },
            ));
        }
        let sig = format!("{want:?}");
        if *self.rows_sig.borrow() != sig {
            *self.rows_sig.borrow_mut() = sig;
            widgets::clear(&self.mixer);
            self.rows.borrow_mut().clear();
            let mut apps_head = false;
            for (id, head, name, kind) in &want {
                if !head.is_empty() {
                    self.mixer.append(&label(head, &["section"]));
                } else if !apps_head {
                    apps_head = true;
                    self.mixer.append(&label("APPS", &["section"]));
                }
                let row = self.row(*id, name, *kind != "device");
                self.mixer.append(&row.root);
                self.rows.borrow_mut().push(row);
            }
            if s.apps.is_empty() {
                self.mixer.append(&label("APPS", &["section"]));
                self.mixer
                    .append(&widgets::empty("Nothing is playing. Every app that plays or records shows up here with its workspace."));
            }
        }
        self.render_stored(s);
        let rows = self.rows.borrow();
        for r in rows.iter() {
            if let Some(e) = s.outputs.iter().chain(&s.inputs).find(|e| e.id == r.id) {
                self.update_device_row(r, e);
            } else if let Some(a) = s.apps.iter().find(|a| a.id == r.id) {
                self.update_app_row(r, a);
            }
        }
    }

    /// The apps WirePlumber will start muted, each with an Unmute that
    /// clears its stored mute.
    fn render_stored(&self, s: &Snapshot) {
        let sig = serde_json::to_string(&s.start_muted).unwrap_or_default();
        if *self.stored_sig.borrow() == sig {
            return;
        }
        *self.stored_sig.borrow_mut() = sig;
        widgets::clear(&self.stored);
        if s.start_muted.is_empty() {
            return;
        }
        self.stored.append(&label("STARTS MUTED", &["section"]));
        for m in &s.start_muted {
            let name = label(&m.app, &["row-name"]);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            name.set_hexpand(true);
            let by = match m.by.as_str() {
                "workspace" => "a muted workspace",
                "you" => "you, in Points",
                _ => "",
            };
            let mut aside = vec![];
            if m.input {
                aside.push("recording".to_string());
            }
            if !by.is_empty() {
                aside.push(format!("by {by}"));
            }
            let aside_l = label(&aside.join(" \u{b7} "), &["dim", "row-aside"]);
            let btn = gtk::Button::with_label("unmute");
            btn.add_css_class("flat-chip");
            btn.set_focus_on_click(false);
            btn.set_valign(gtk::Align::Center);
            describe(
                &btn,
                &format!(
                    "Let {} start unmuted: clears WirePlumber's stored mute",
                    m.app
                ),
            );
            let (tx, app) = (self.tx.clone(), m.app.clone());
            btn.connect_clicked(move |b| {
                b.set_sensitive(false);
                b.set_label("clearing");
                send_with(&tx, Request::Unmute { app: app.clone() });
            });
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("card");
            row.add_css_class("stored");
            row.append(&label("\u{f075f}", &["row-icon"]));
            row.append(&name);
            row.append(&aside_l);
            row.append(&btn);
            self.stored.append(&row);
        }
    }

    fn row(self: &Rc<Self>, id: u32, name: &str, app: bool) -> Rc<Row> {
        let icon = label("", &["row-icon"]);
        let name_l = label(name, &["row-name"]);
        name_l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name_l.set_hexpand(true);
        let aside = label("", &["dim", "row-aside"]);
        aside.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let value = label("", &["row-value"]);
        let mute = gtk::Button::with_label("mute");
        mute.add_css_class("flat-chip");
        mute.set_focus_on_click(false);
        mute.set_valign(gtk::Align::Center);
        let device = app.then(|| self.device_chip(id));
        let listen = app.then(|| self.listen_chip(id));
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        top.append(&icon);
        top.append(&name_l);
        top.append(&aside);
        if let Some(chip) = &listen {
            top.append(chip);
        }
        if let Some(chip) = &device {
            top.append(chip);
        }
        top.append(&value);
        top.append(&mute);
        let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
        scale.set_draw_value(false);
        scale.add_css_class("level");
        scale.set_hexpand(true);
        scale.update_property(&[gtk::accessible::Property::Label(&format!("{name} volume"))]);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 2);
        root.add_css_class("card");
        root.add_css_class("mix");
        if app {
            root.add_css_class("app");
        }
        root.append(&top);
        root.append(&scale);
        let row = Rc::new(Row {
            id,
            root,
            name: name_l,
            icon,
            aside,
            value,
            mute,
            device,
            listen,
            scale,
            slid: Rc::new(Cell::new(None)),
            updating: Rc::new(Cell::new(false)),
            muted: Cell::new(false),
            volume: Cell::new(None),
        });
        {
            let tx = self.tx.clone();
            let r = Rc::downgrade(&row);
            row.mute.connect_clicked(move |_| {
                if let Some(r) = r.upgrade() {
                    send_with(
                        &tx,
                        Request::Mute {
                            target: Target::Node { id: r.id },
                            on: Some(!r.muted.get()),
                            osd: false,
                        },
                    );
                }
            });
        }
        {
            let w = Rc::downgrade(self);
            let (slid, updating, value) =
                (row.slid.clone(), row.updating.clone(), row.value.clone());
            row.scale.connect_change_value(move |_, _, v| {
                if updating.get() {
                    return glib::Propagation::Proceed;
                }
                slid.set(Some(Instant::now()));
                value.set_label(&format!("{:.0}%", v.clamp(0.0, 150.0)));
                if let Some(b) = w.upgrade() {
                    b.slide(id, v);
                }
                glib::Propagation::Proceed
            });
        }
        row
    }

    /// The chip on an app row: where it plays, and on a click every other
    /// device to send it to, built from the snapshot when it opens.
    fn device_chip(self: &Rc<Self>, id: u32) -> gtk::MenuButton {
        let chip = gtk::MenuButton::new();
        chip.add_css_class("flat-chip");
        chip.add_css_class("device-chip");
        chip.set_focus_on_click(false);
        chip.set_valign(gtk::Align::Center);
        let popover = gtk::Popover::new();
        popover.add_css_class("devices-menu");
        chip.set_popover(Some(&popover));
        let w = Rc::downgrade(self);
        chip.set_create_popup_func(move |chip| {
            let (Some(b), Some(pop)) = (w.upgrade(), chip.popover()) else {
                return;
            };
            let snap = b.snap.borrow();
            let Some(s) = snap.as_ref() else {
                return;
            };
            let Some(a) = s.apps.iter().find(|a| a.id == id) else {
                return;
            };
            let list = if a.capture { &s.inputs } else { &s.outputs };
            let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let item = |text: &str, to: Option<String>, on: bool| {
                let btn = gtk::Button::with_label(text);
                btn.add_css_class("menu-item");
                set_class(&btn, "active", on);
                let (tx, pop) = (b.tx.clone(), pop.clone());
                btn.connect_clicked(move |_| {
                    pop.popdown();
                    send_with(
                        &tx,
                        Request::Move {
                            app: id.to_string(),
                            to: to.clone(),
                        },
                    );
                });
                btn
            };
            menu.append(&item(
                "Follow the default",
                Some("default".into()),
                a.pinned.is_none(),
            ));
            for e in list {
                let mut text = e.label.clone();
                if e.silent {
                    text.push_str(" \u{b7} silent");
                } else if e.present == Some(false) {
                    text.push_str(" \u{b7} off");
                }
                let on = a.pinned.as_deref() == Some(e.label.as_str());
                menu.append(&item(&text, Some(e.name.clone()), on));
            }
            pop.set_child(Some(&menu));
        });
        chip
    }

    /// The hold-to-listen chip on a held app's row: the app plays on the
    /// real output while the pointer holds it down.
    fn listen_chip(self: &Rc<Self>, id: u32) -> gtk::Button {
        let chip = gtk::Button::with_label("listen");
        chip.add_css_class("flat-chip");
        chip.add_css_class("listen");
        chip.set_focus_on_click(false);
        chip.set_valign(gtk::Align::Center);
        chip.set_visible(false);
        describe(&chip, "Hold to hear this app on the real output");
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let tx = self.tx.clone();
        let set = move |on: bool| {
            send_with(
                &tx,
                Request::Listen {
                    app: Some(id.to_string()),
                    on,
                },
            )
        };
        let on = set.clone();
        press.connect_pressed(move |_, _, _, _| on(true));
        let off = set.clone();
        press.connect_released(move |_, _, _, _| off(false));
        press.connect_cancel(move |_, _| set(false));
        chip.add_controller(press);
        chip
    }

    /// Sends a slider's value once it settles for a moment.
    fn slide(self: &Rc<Self>, id: u32, v: f64) {
        if let Some(t) = self.slides.borrow_mut().remove(&id) {
            t.remove();
        }
        let tx = self.tx.clone();
        let w = Rc::downgrade(self);
        let t = glib::timeout_add_local_once(Duration::from_millis(60), move || {
            if let Some(b) = w.upgrade() {
                b.slides.borrow_mut().remove(&id);
            }
            send_with(
                &tx,
                Request::Volume {
                    target: Target::Node { id },
                    change: Change::Set {
                        percent: v.round().clamp(0.0, 150.0) as u32,
                    },
                    osd: false,
                },
            );
        });
        self.slides.borrow_mut().insert(id, t);
    }

    fn set_level(&self, r: &Row, volume: Option<f64>, muted: bool) {
        r.muted.set(muted);
        r.volume.set(volume);
        r.mute.set_label(if muted { "unmute" } else { "mute" });
        set_class(&r.mute, "active", muted);
        set_class(&r.root, "muted", muted);
        if r.slid.get().is_some_and(|t| t.elapsed() < SLIDE_HOLD) {
            return;
        }
        let pct = volume.map(|v| v * 100.0).unwrap_or(0.0);
        r.updating.set(true);
        r.scale.set_range(0.0, pct.max(100.0));
        r.scale.set_value(pct);
        r.updating.set(false);
        r.scale.set_sensitive(volume.is_some());
        r.value.set_label(&percent(volume));
    }

    fn update_device_row(&self, r: &Row, e: &Endpoint) {
        r.icon.set_label(glyph(&e.icon, e.muted));
        r.name.set_label(&e.label);
        let mut aside = e.description.clone();
        if e.present == Some(false) {
            aside = format!("{} is off", e.label);
        }
        r.aside
            .set_label(if aside == e.label { "" } else { &aside });
        set_class(&r.root, "off", e.present == Some(false) || e.silent);
        self.set_level(r, e.volume, e.muted);
    }

    fn update_app_row(&self, r: &Row, a: &App) {
        r.icon
            .set_label(if a.capture { "\u{f036c}" } else { "\u{f0388}" });
        let mut aside = vec![];
        if let Some(ws) = &a.workspace {
            aside.push(format!("ws {ws}"));
        }
        if a.ducked {
            aside.push("ducked".to_string());
        }
        let target = a.target.as_deref().unwrap_or("nothing");
        match &r.device {
            Some(chip) => {
                let arrow = if a.capture { "\u{2190}" } else { "\u{2192}" };
                chip.set_label(&format!("{arrow} {target}"));
                set_class(chip, "active", a.pinned.is_some());
                describe(
                    chip,
                    &match &a.pinned {
                        Some(p) => format!("{} goes to {p}: click to send it elsewhere", a.app),
                        None => {
                            format!("{} follows the default: click to send it elsewhere", a.app)
                        }
                    },
                );
            }
            None => aside.push(format!(
                "{} {target}",
                if a.capture { "from" } else { "\u{2192}" }
            )),
        }
        r.aside.set_label(&aside.join(" \u{b7} "));
        set_class(&r.root, "held", a.held);
        set_class(&r.root, "off", a.lost);
        set_class(&r.root, "idle-stream", !a.running);
        if let Some(chip) = &r.listen {
            chip.set_visible(a.held || a.listening);
            chip.set_label(if a.listening { "listening" } else { "listen" });
            set_class(chip, "active", a.listening);
        }
        describe(
            &r.root,
            &if a.held {
                format!(
                    "{} is held: its windows are on a muted workspace ({})",
                    a.app,
                    a.target.as_deref().unwrap_or("muted")
                )
            } else {
                a.app.clone()
            },
        );
        self.set_level(r, a.volume, a.muted);
    }

    fn render_devices(self: &Rc<Self>, s: &Snapshot) {
        let sig = serde_json::to_string(&(&s.outputs, &s.inputs)).unwrap_or_default();
        if *self.devices_sig.borrow() == sig {
            return;
        }
        *self.devices_sig.borrow_mut() = sig;
        widgets::clear(&self.devices);
        let mut ids = vec![];
        for (head, list, input) in [("OUTPUTS", &s.outputs, false), ("INPUTS", &s.inputs, true)] {
            self.devices.append(&label(head, &["section"]));
            for e in list.iter() {
                ids.push((e.id, input));
                self.devices.append(&self.device_button(e, input));
            }
        }
        *self.device_ids.borrow_mut() = ids;
    }

    fn device_button(&self, e: &Endpoint, input: bool) -> gtk::Button {
        let icon = label(glyph(&e.icon, false), &["row-icon"]);
        let name = label(&e.label, &["row-name"]);
        let desc = label(&e.description, &["dim", "row-aside"]);
        desc.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let words = gtk::Box::new(gtk::Orientation::Vertical, 1);
        words.set_hexpand(true);
        words.append(&name);
        if e.description != e.label {
            words.append(&desc);
        }
        let mut state = vec![];
        if e.default {
            state.push("in use".to_string());
        }
        if e.silent {
            state.push("silent".into());
        } else if e.present == Some(false) {
            state.push("off".into());
        }
        if e.muted {
            state.push("muted".into());
        }
        state.push(percent(e.volume));
        let st = label(&state.join(" \u{b7} "), &["dim", "row-value"]);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.append(&icon);
        row.append(&words);
        row.append(&st);
        let b = gtk::Button::new();
        b.set_child(Some(&row));
        b.add_css_class("device");
        b.set_focus_on_click(false);
        set_class(&b, "active", e.default);
        set_class(&b, "off", e.present == Some(false) || e.silent);
        describe(
            &b,
            &format!(
                "Use {} as the {}",
                e.label,
                if input { "input" } else { "output" }
            ),
        );
        let tx = self.tx.clone();
        let id = e.id;
        b.connect_clicked(move |_| {
            send_with(
                &tx,
                Request::Pick {
                    input,
                    name: id.to_string(),
                },
            )
        });
        b
    }

    fn render_log(&self, s: &Snapshot) {
        let sig = format!("{}", s.log.len())
            + &s.log.last().map(|l| l.at.to_string()).unwrap_or_default();
        if *self.log_sig.borrow() == sig {
            return;
        }
        *self.log_sig.borrow_mut() = sig;
        widgets::clear(&self.log);
        if s.log.is_empty() {
            self.log.append(&widgets::empty(
                "Nothing has moved yet. Every change of output, input or mute shows up here with why.",
            ));
            return;
        }
        for l in s.log.iter().rev().take(80) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("logline");
            row.append(&label(&journal::clock(l.at), &["dim", "log-time"]));
            row.append(&label(&l.kind, &["log-kind", l.kind.as_str()]));
            let what = label(&l.what, &["log-what"]);
            row.append(&what);
            let why = label(&l.why, &["dim"]);
            why.set_hexpand(true);
            why.set_xalign(0.0);
            why.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&why);
            self.log.append(&row);
        }
    }
}
