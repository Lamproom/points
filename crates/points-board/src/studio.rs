//! Tier 5 Open Mode for Points: the full "Mixer & Patchbay" desktop window.
//!
//! Shares the running `points-board` process, daemon subscription, and
//! `bar-anchor` design language tokens across all 8 Lamproom palettes.

use crate::drawer::{CmdSender, describe, set_class};
use bar_anchor::keys::{self, Nav, NavKeys};
use bar_anchor::kit::{self, Emphasis, FlowEdge};
use bar_anchor::widgets::{self, Status};
use gtk::prelude::*;
use gtk::{gdk, glib};
use points_core::bar::glyph;
use points_core::hardware::{ArctisState, HardwareAction, ScarlettState, YetiState};
use points_core::journal;
use points_core::model::{App, Endpoint, Level, LogLine, Snapshot};
use points_core::protocol::{Change, Request, Target};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const EQ_LABELS: [&str; 4] = ["Flat", "Bass", "Focus", "Smiley"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioView {
    Mixer,
    Patchbay,
    Hardware,
    Log,
}

impl StudioView {
    pub const ALL: [StudioView; 4] = [
        StudioView::Mixer,
        StudioView::Patchbay,
        StudioView::Hardware,
        StudioView::Log,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StudioView::Mixer => "Mixer",
            StudioView::Patchbay => "Patchbay",
            StudioView::Hardware => "Hardware",
            StudioView::Log => "Route History",
        }
    }

    pub fn parse(s: &str) -> Option<StudioView> {
        match s {
            "mixer" | "studio" => Some(StudioView::Mixer),
            "patchbay" | "studio-patchbay" => Some(StudioView::Patchbay),
            "hardware" | "hw" | "studio-hardware" => Some(StudioView::Hardware),
            "log" | "history" | "studio-log" => Some(StudioView::Log),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFilter {
    All,
    Route,
    Mute,
    Ws,
    Move,
    Hw,
    Duck,
}

impl LogFilter {
    const ALL: [LogFilter; 7] = [
        LogFilter::All,
        LogFilter::Route,
        LogFilter::Mute,
        LogFilter::Ws,
        LogFilter::Move,
        LogFilter::Hw,
        LogFilter::Duck,
    ];

    fn label(self) -> &'static str {
        match self {
            LogFilter::All => "All",
            LogFilter::Route => "Out/In",
            LogFilter::Mute => "Mute",
            LogFilter::Ws => "Agents/WS",
            LogFilter::Move => "Move/Rule",
            LogFilter::Hw => "Hardware",
            LogFilter::Duck => "Duck",
        }
    }

    fn matches(self, kind: &str) -> bool {
        match self {
            LogFilter::All => true,
            LogFilter::Route => matches!(kind, "out" | "in"),
            LogFilter::Mute => kind == "mute",
            LogFilter::Ws => kind == "ws",
            LogFilter::Move => matches!(kind, "move" | "rule"),
            LogFilter::Hw => kind == "hw",
            LogFilter::Duck => kind == "duck",
        }
    }
}

type VisibilityCb = Rc<dyn Fn(bool)>;

pub struct StudioWindow {
    pub window: gtk::ApplicationWindow,
    cmd: CmdSender,
    snap: RefCell<Option<Snapshot>>,
    view: Cell<StudioView>,
    log_filter: Cell<LogFilter>,
    history: RefCell<Vec<LogLine>>,
    shooting: Cell<bool>,
    open_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    on_visibility: RefCell<Option<VisibilityCb>>,

    status_chip: gtk::Label,
    agents_btn: gtk::Button,
    tab_buttons: RefCell<Vec<(StudioView, gtk::Button)>>,
    body: gtk::Box,
    rendered_sig: RefCell<String>,
    slides: RefCell<HashMap<u32, glib::SourceId>>,
}

impl StudioWindow {
    pub fn new(app: &gtk::Application, cmd: CmdSender, app_css: &str) -> Rc<StudioWindow> {
        let window = gtk::ApplicationWindow::builder()
            .application(app)
            .title("Points - Mixer & Patchbay")
            .default_width(1080)
            .default_height(740)
            .hide_on_close(true)
            .build();
        window.add_css_class("studio-window");
        bar_anchor::look::install(
            &window,
            "points",
            app_css,
            Some(points_core::paths::style_file()),
        );

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("studio-root");

        // Top rail.
        let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        topbar.add_css_class("k-rail");
        topbar.add_css_class("studio-topbar");
        let brand = gtk::Label::new(Some("POINTS"));
        brand.add_css_class("studio-brand");
        let status_chip = kit::badge("waiting", Some(Status::Idle));
        let tab_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tab_bar.add_css_class("studio-tabs");
        tab_bar.set_hexpand(true);
        tab_bar.set_halign(gtk::Align::Center);
        let agents_btn = gtk::Button::with_label("Agents ws 10");
        agents_btn.add_css_class("flat-chip");
        agents_btn.set_focus_on_click(false);
        agents_btn.set_valign(gtk::Align::Center);
        describe(&agents_btn, "Mute or unmute workspace 10 (agents_mute)");
        topbar.append(&brand);
        topbar.append(&status_chip);
        topbar.append(&tab_bar);
        topbar.append(&agents_btn);

        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.add_css_class("studio-body");
        body.set_hexpand(true);
        body.set_vexpand(true);
        let (scroll_overlay, _scroller) = kit::scroll_body(&body);
        scroll_overlay.set_vexpand(true);

        // Bottom rail with wrapping keyboard hints.
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.add_css_class("k-rail");
        footer.add_css_class("studio-footer");
        footer.append(&kit::footer_hints(&[
            ("1-4", "view"),
            ("Tab", "next view"),
            ("m", "mute output"),
            ("o", "next output"),
            ("Esc", "close"),
        ]));

        root.append(&topbar);
        root.append(&scroll_overlay);
        root.append(&footer);
        window.set_child(Some(&root));

        let st = Rc::new(StudioWindow {
            window,
            cmd,
            snap: RefCell::new(None),
            view: Cell::new(StudioView::Mixer),
            log_filter: Cell::new(LogFilter::All),
            history: RefCell::new(Vec::new()),
            shooting: Cell::new(false),
            open_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            on_visibility: RefCell::new(None),
            status_chip,
            agents_btn,
            tab_buttons: RefCell::new(Vec::new()),
            body,
            rendered_sig: RefCell::new(String::new()),
            slides: RefCell::new(HashMap::new()),
        });

        for v in StudioView::ALL {
            let b = gtk::Button::with_label(v.label());
            b.add_css_class("studio-tab");
            b.set_focus_on_click(false);
            let w = Rc::downgrade(&st);
            b.connect_clicked(move |_| {
                if let Some(s) = w.upgrade() {
                    s.set_view(v);
                }
            });
            tab_bar.append(&b);
            st.tab_buttons.borrow_mut().push((v, b));
        }

        let w = Rc::downgrade(&st);
        st.agents_btn.connect_clicked(move |_| {
            if let Some(s) = w.upgrade() {
                s.cmd.send(Request::MuteWorkspace {
                    workspace: Some("10".into()),
                    on: None,
                });
            }
        });

        let w = Rc::downgrade(&st);
        st.window.connect_close_request(move |_| {
            if let Some(s) = w.upgrade() {
                s.set_open_flag(false);
            }
            glib::Propagation::Proceed
        });

        let w = Rc::downgrade(&st);
        keys::attach(&st.window, move |press| match w.upgrade() {
            Some(s) => s.key(press),
            None => glib::Propagation::Proceed,
        });

        st.update_tab_chrome();
        st
    }

    pub fn set_on_visibility(&self, cb: Rc<dyn Fn(bool)>) {
        *self.on_visibility.borrow_mut() = Some(cb);
    }

    pub fn open_atomic(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.open_flag.clone()
    }

    pub fn is_open(&self) -> bool {
        self.open_flag.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_open_flag(&self, open: bool) {
        if self
            .open_flag
            .swap(open, std::sync::atomic::Ordering::Relaxed)
            != open
            && let Some(cb) = self.on_visibility.borrow().as_ref()
        {
            cb(open);
        }
    }

    pub fn show(self: &Rc<Self>, view: Option<StudioView>) {
        if let Some(v) = view {
            self.view.set(v);
            self.update_tab_chrome();
        }
        if self.view.get() == StudioView::Log && !self.shooting.get() {
            self.reload_history();
        }
        self.rendered_sig.borrow_mut().clear();
        self.render();
        self.set_open_flag(true);
        self.window.present();
    }

    pub fn load(self: &Rc<Self>, s: Snapshot) {
        if self.shooting.get() && self.history.borrow().is_empty() {
            *self.history.borrow_mut() = s.log.clone();
        }
        *self.snap.borrow_mut() = Some(s);
        if self.is_open() {
            self.render();
        }
    }

    pub fn shoot(
        self: &Rc<Self>,
        view: StudioView,
        out: std::path::PathBuf,
        app: gtk::Application,
    ) {
        self.shooting.set(true);
        self.view.set(view);
        self.update_tab_chrome();
        if let Some(s) = self.snap.borrow().as_ref() {
            *self.history.borrow_mut() = s.log.clone();
        }
        self.rendered_sig.borrow_mut().clear();
        self.set_open_flag(true);
        self.render();
        self.window.present();
        crate::drawer::capture(self.window.clone().upcast(), out, app);
    }

    fn set_view(self: &Rc<Self>, v: StudioView) {
        self.view.set(v);
        self.update_tab_chrome();
        if v == StudioView::Log && !self.shooting.get() {
            self.reload_history();
        }
        self.rendered_sig.borrow_mut().clear();
        self.render();
    }

    fn reload_history(&self) {
        let lines = journal::read(&points_core::paths::route_log(), 500);
        *self.history.borrow_mut() = lines;
    }

    fn update_tab_chrome(&self) {
        let cur = self.view.get();
        for (v, b) in self.tab_buttons.borrow().iter() {
            set_class(b, "active", *v == cur);
        }
    }

    fn key(self: &Rc<Self>, press: keys::Press) -> glib::Propagation {
        match press.nav(NavKeys {
            tabs: StudioView::ALL.len(),
            ..Default::default()
        }) {
            Some(Nav::Close) => {
                self.window.close();
                return glib::Propagation::Stop;
            }
            Some(Nav::Tab(i)) => {
                self.set_view(StudioView::ALL[i.min(StudioView::ALL.len() - 1)]);
                return glib::Propagation::Stop;
            }
            Some(n @ (Nav::NextTab | Nav::PrevTab)) => {
                let by = if n == Nav::NextTab { 1 } else { -1 };
                if let Some(v) = widgets::step(&StudioView::ALL, Some(self.view.get()), by) {
                    self.set_view(v);
                }
                return glib::Propagation::Stop;
            }
            _ => {}
        }
        match press.key {
            gdk::Key::o => self.cmd.send(Request::Cycle { input: false }),
            gdk::Key::m => self.cmd.send(Request::Mute {
                target: Target::Output,
                on: None,
                osd: false,
            }),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn render(self: &Rc<Self>) {
        let guard = self.snap.borrow();
        let Some(s) = guard.as_ref() else {
            return;
        };
        let (status, label) = match s.level {
            Level::Quiet => {
                let txt = s
                    .output()
                    .map(|o| format!("{} \u{b7} {}%", o.label, o.percent().unwrap_or(0)))
                    .unwrap_or_else(|| "ready".into());
                (Status::Frost, txt)
            }
            Level::Muted => (Status::Idle, "output muted".into()),
            Level::Amber => (
                Status::Caution,
                s.amber_reason().unwrap_or_else(|| "attention".into()),
            ),
            Level::Offline => (Status::Stop, "offline".into()),
        };
        self.status_chip.set_text(&label);
        for cls in [
            "k-go",
            "k-frost",
            "k-caution",
            "k-burn",
            "k-stop",
            "k-violet",
            "k-idle",
        ] {
            self.status_chip.remove_css_class(cls);
        }
        self.status_chip
            .add_css_class(kit::tone_class(Some(status)));

        let ws10_muted = s.muted_workspaces.iter().any(|w| w == "10");
        self.agents_btn.set_label(if ws10_muted {
            "Agents ws 10: muted"
        } else {
            "Agents ws 10: live"
        });
        set_class(&self.agents_btn, "active", ws10_muted);

        let sig = format!(
            "{:?}:{:?}:{}:{}:{}",
            self.view.get(),
            self.log_filter.get(),
            serde_json::to_string(s).unwrap_or_default(),
            self.history.borrow().len(),
            self.history
                .borrow()
                .last()
                .map(|l| l.at)
                .unwrap_or_default()
        );
        if *self.rendered_sig.borrow() == sig {
            return;
        }
        *self.rendered_sig.borrow_mut() = sig;

        widgets::clear(&self.body);
        match self.view.get() {
            StudioView::Mixer => self.render_mixer(s),
            StudioView::Patchbay => self.render_patchbay(s),
            StudioView::Hardware => self.render_hardware(s),
            StudioView::Log => self.render_log(),
        }
    }

    fn render_mixer(self: &Rc<Self>, s: &Snapshot) {
        let grid = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        grid.set_hexpand(true);

        // Left column: Master output/input + Agents workspace-10 + Starts Muted.
        let left = gtk::Box::new(gtk::Orientation::Vertical, 10);
        left.set_width_request(290);
        left.append(&kit::section_kicker("MASTER BUS"));
        if let Some(o) = s.output() {
            left.append(&self.endpoint_card(o, false, &s.outputs));
        }
        if let Some(i) = s.input() {
            left.append(&self.endpoint_card(i, true, &s.inputs));
        }
        left.append(&self.agents_card(s));
        if !s.start_muted.is_empty() {
            left.append(&self.start_muted_card(s));
        }

        // Center column: Per-app streams.
        let center = gtk::Box::new(gtk::Orientation::Vertical, 10);
        center.set_hexpand(true);
        center.append(&kit::section_kicker("ACTIVE STREAMS"));
        if s.apps.is_empty() {
            let empty = kit::card(None, Emphasis::Quiet);
            empty.append(&kit::wrapped(
                "Nothing is playing or recording right now. Active streams appear here with workspace tags and route menus.",
                &["k-meta"],
            ));
            center.append(&empty);
        } else {
            for a in &s.apps {
                center.append(&self.app_card(a, s));
            }
        }

        // Right column: Compact hardware rack.
        let right = gtk::Box::new(gtk::Orientation::Vertical, 10);
        right.set_width_request(310);
        right.append(&kit::section_kicker("HARDWARE INTERFACES"));
        if let Some(sc) = &s.hardware.scarlett {
            right.append(&self.scarlett_card(sc, true));
        }
        if let Some(yt) = &s.hardware.yeti {
            right.append(&self.yeti_card(yt, true));
        }
        if let Some(ar) = &s.hardware.arctis {
            right.append(&self.arctis_card(ar));
        }
        if s.hardware.is_empty() {
            let empty = kit::card(None, Emphasis::Quiet);
            empty.append(&kit::wrapped(
                "No Scarlett, Yeti X, or Coupler-bridged Arctis detected yet.",
                &["k-meta"],
            ));
            right.append(&empty);
        }

        grid.append(&left);
        grid.append(&center);
        grid.append(&right);
        self.body.append(&grid);
    }

    fn endpoint_card(self: &Rc<Self>, e: &Endpoint, input: bool, all: &[Endpoint]) -> gtk::Box {
        let tone = if e.silent || e.present == Some(false) || e.asleep {
            Some(Status::Caution)
        } else if e.muted {
            Some(Status::Idle)
        } else {
            Some(Status::Frost)
        };
        let card = kit::card(tone, Emphasis::Outline);
        let pct_text = e
            .percent()
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "-".into());
        let head = kit::heading(
            &format!("{}  {}", glyph(&e.icon, e.muted), e.label),
            Some(kit::label(&pct_text, &["num", "k-title"]).upcast_ref()),
            tone,
        );
        card.append(&head);
        if e.description != e.label {
            card.append(&kit::ellipsized(
                &e.description,
                &["k-meta"],
                gtk::pango::EllipsizeMode::End,
            ));
        }

        let max = e.percent().unwrap_or(100).max(100) as f64;
        let slider = kit::slider(0.0, max, e.volume.unwrap_or(0.0) * 100.0);
        let w = Rc::downgrade(self);
        let id = e.id;
        slider.connect_change_value(move |_, _, v| {
            if let Some(s) = w.upgrade() {
                s.slide_node(id, v);
            }
            glib::Propagation::Proceed
        });
        card.append(&slider);

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let mute = gtk::Button::with_label(if e.muted { "Unmute" } else { "Mute" });
        mute.add_css_class("flat-chip");
        set_class(&mute, "active", e.muted);
        let cmd = self.cmd.clone();
        let next_muted = !e.muted;
        mute.connect_clicked(move |_| {
            cmd.send(Request::Mute {
                target: Target::Node { id },
                on: Some(next_muted),
                osd: false,
            });
        });
        controls.append(&mute);

        let picker = gtk::MenuButton::new();
        picker.set_label(if input {
            "Switch input"
        } else {
            "Switch output"
        });
        picker.add_css_class("flat-chip");
        let pop = gtk::Popover::new();
        pop.add_css_class("devices-menu");
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
        for dev in all {
            let mut title = dev.label.clone();
            if dev.silent {
                title.push_str(" (silent)");
            } else if dev.present == Some(false) {
                title.push_str(" (off)");
            }
            let item = gtk::Button::with_label(&title);
            item.add_css_class("menu-item");
            set_class(&item, "active", dev.default);
            let (cmd, pop, dev_id) = (self.cmd.clone(), pop.clone(), dev.id);
            item.connect_clicked(move |_| {
                pop.popdown();
                cmd.send(Request::Pick {
                    input,
                    name: dev_id.to_string(),
                });
            });
            menu.append(&item);
        }
        pop.set_child(Some(&menu));
        picker.set_popover(Some(&pop));
        controls.append(&picker);
        card.append(&controls);
        card
    }

    fn agents_card(self: &Rc<Self>, s: &Snapshot) -> gtk::Box {
        let ws10_muted = s.muted_workspaces.iter().any(|w| w == "10");
        let held_count = s.apps.iter().filter(|a| a.held || a.listening).count();
        let tone = if ws10_muted {
            Some(Status::Caution)
        } else {
            Some(Status::Go)
        };
        let card = kit::card(
            tone,
            if held_count > 0 {
                Emphasis::Tint
            } else {
                Emphasis::Quiet
            },
        );
        let right = kit::badge(if ws10_muted { "MUTED" } else { "LIVE" }, tone);
        card.append(&kit::heading(
            "AGENTS SINK (WS 10)",
            Some(right.upcast_ref()),
            tone,
        ));
        let (sw_row, sw_handle) = kit::switch_row(
            "ws10-mute",
            "Hold ws 10",
            Some("agents_mute"),
            ws10_muted,
            true,
            {
                let cmd = self.cmd.clone();
                move |on| {
                    cmd.send(Request::MuteWorkspace {
                        workspace: Some("10".into()),
                        on: Some(on),
                    });
                }
            },
        );
        sw_handle.sync(ws10_muted, true);
        card.append(&sw_row);

        let meta = if s.muted_workspaces.is_empty() {
            "No workspaces currently muted".into()
        } else {
            format!(
                "Muted workspaces: {} \u{b7} {} held stream(s)",
                s.muted_workspaces.join(", "),
                held_count
            )
        };
        card.append(&kit::label(&meta, &["k-meta", "num"]));

        if held_count > 0 {
            let listen_btn = gtk::Button::with_label("Hold to listen to all held apps");
            listen_btn.add_css_class("flat-chip");
            let press = gtk::GestureClick::new();
            press.set_propagation_phase(gtk::PropagationPhase::Capture);
            let cmd = self.cmd.clone();
            let send_listen = move |on: bool| {
                cmd.send(Request::Listen { app: None, on });
            };
            let on_fn = send_listen.clone();
            press.connect_pressed(move |_, _, _, _| on_fn(true));
            let off_fn = send_listen.clone();
            press.connect_released(move |_, _, _, _| off_fn(false));
            press.connect_cancel(move |_, _| send_listen(false));
            listen_btn.add_controller(press);
            card.append(&listen_btn);
        }
        card
    }

    fn start_muted_card(self: &Rc<Self>, s: &Snapshot) -> gtk::Box {
        let card = kit::card(Some(Status::Caution), Emphasis::Outline);
        card.append(&kit::heading("STARTS MUTED", None, Some(Status::Caution)));
        for m in &s.start_muted {
            let btn = gtk::Button::with_label(if m.clearing { "clearing" } else { "unmute" });
            btn.add_css_class("flat-chip");
            btn.set_sensitive(!m.clearing);
            let (cmd, app) = (self.cmd.clone(), m.app.clone());
            btn.connect_clicked(move |_| {
                cmd.send(Request::Unmute { app: app.clone() });
            });
            let detail = if m.by.is_empty() {
                m.key.as_str()
            } else {
                m.by.as_str()
            };
            card.append(&kit::list_row(
                None,
                &m.app,
                detail,
                vec![],
                Some(btn.upcast_ref()),
                None,
                None,
                None,
            ));
        }
        card
    }

    fn app_card(self: &Rc<Self>, a: &App, s: &Snapshot) -> gtk::Box {
        let tone = if a.held || a.lost {
            Some(Status::Caution)
        } else if a.muted {
            Some(Status::Idle)
        } else if a.running {
            Some(Status::Frost)
        } else {
            None
        };
        let emph = if a.held || a.lost {
            Emphasis::Tint
        } else {
            Emphasis::Quiet
        };
        let card = kit::card(tone, emph);
        let pct = a
            .volume
            .map(|v| format!("{:.0}%", v * 100.0))
            .unwrap_or_else(|| "-".into());
        let icon = if a.capture { "\u{f036c}" } else { "\u{f0388}" };
        card.append(&kit::heading(
            &format!("{icon}  {}", a.app),
            Some(kit::label(&pct, &["num", "k-body"]).upcast_ref()),
            tone,
        ));

        let mut badges: Vec<gtk::Widget> = vec![];
        if let Some(ws) = &a.workspace {
            badges.push(kit::badge(&format!("ws {ws}"), None).upcast());
        }
        if !a.role.is_empty() {
            badges.push(kit::badge(&a.role, None).upcast());
        }
        if a.capture {
            badges.push(kit::badge("capture", Some(Status::Violet)).upcast());
        }
        if a.held {
            badges.push(
                kit::badge(
                    if a.listening { "listening" } else { "held" },
                    Some(Status::Caution),
                )
                .upcast(),
            );
        }
        if a.ducked {
            badges.push(kit::badge("ducked", Some(Status::Burn)).upcast());
        }
        if a.lost {
            badges.push(kit::badge("nowhere", Some(Status::Stop)).upcast());
        }
        if !badges.is_empty() {
            card.append(&kit::badge_row(badges));
        }

        let slider = kit::slider(0.0, 100.0, a.volume.unwrap_or(0.0) * 100.0);
        let w = Rc::downgrade(self);
        let id = a.id;
        slider.connect_change_value(move |_, _, v| {
            if let Some(s) = w.upgrade() {
                s.slide_node(id, v);
            }
            glib::Propagation::Proceed
        });
        card.append(&slider);

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let mute = gtk::Button::with_label(if a.muted { "Unmute" } else { "Mute" });
        mute.add_css_class("flat-chip");
        set_class(&mute, "active", a.muted);
        let cmd = self.cmd.clone();
        let next_muted = !a.muted;
        mute.connect_clicked(move |_| {
            cmd.send(Request::Mute {
                target: Target::Node { id },
                on: Some(next_muted),
                osd: false,
            });
        });
        bar.append(&mute);

        let arrow = if a.capture { "\u{2190}" } else { "\u{2192}" };
        let chip = gtk::MenuButton::new();
        chip.set_label(&format!(
            "{arrow} {}",
            a.target.as_deref().unwrap_or("default")
        ));
        chip.add_css_class("flat-chip");
        set_class(&chip, "active", a.pinned.is_some());
        let pop = gtk::Popover::new();
        pop.add_css_class("devices-menu");
        let menu = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let list = if a.capture { &s.inputs } else { &s.outputs };
        let mk = |label: &str, to: Option<String>, active: bool| {
            let b = gtk::Button::with_label(label);
            b.add_css_class("menu-item");
            set_class(&b, "active", active);
            let (cmd, pop) = (self.cmd.clone(), pop.clone());
            b.connect_clicked(move |_| {
                pop.popdown();
                cmd.send(Request::Move {
                    app: id.to_string(),
                    to: to.clone(),
                });
            });
            b
        };
        menu.append(&mk(
            "Follow the default",
            Some("default".into()),
            a.pinned.is_none(),
        ));
        for e in list {
            let active = a.pinned.as_deref() == Some(e.label.as_str());
            menu.append(&mk(&e.label, Some(e.name.clone()), active));
        }
        pop.set_child(Some(&menu));
        chip.set_popover(Some(&pop));
        bar.append(&chip);
        card.append(&bar);
        card
    }

    fn render_patchbay(self: &Rc<Self>, s: &Snapshot) {
        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 28);
        cols.set_hexpand(true);
        cols.set_vexpand(true);

        let (in_col, in_items) = kit::flow_column("INPUTS");
        in_col.set_width_request(250);
        let (app_col, app_items) = kit::flow_column("APPS & STREAMS");
        app_col.set_hexpand(true);
        let (out_col, out_items) = kit::flow_column("OUTPUTS");
        out_col.set_width_request(250);

        let mut in_nodes: HashMap<u32, gtk::Widget> = HashMap::new();
        for e in &s.inputs {
            let tone = if e.muted {
                Some(Status::Idle)
            } else if e.default {
                Some(Status::Frost)
            } else {
                None
            };
            let sub = format!(
                "{}{}",
                e.percent().map(|p| format!("{p}%")).unwrap_or_default(),
                if e.default { " \u{b7} default" } else { "" }
            );
            let node = kit::flow_node(&e.label, &sub, tone, e.present == Some(false));
            let click = gtk::GestureClick::new();
            let (cmd, id) = (self.cmd.clone(), e.id);
            click.connect_released(move |_, _, _, _| {
                cmd.send(Request::Pick {
                    input: true,
                    name: id.to_string(),
                });
            });
            node.add_controller(click);
            in_nodes.insert(e.id, node.clone().upcast());
            in_items.append(&node);
        }

        let mut out_nodes: HashMap<u32, gtk::Widget> = HashMap::new();
        for e in &s.outputs {
            let tone = if e.silent {
                Some(Status::Caution)
            } else if e.present == Some(false) || e.asleep {
                Some(Status::Stop)
            } else if e.default {
                Some(Status::Frost)
            } else {
                None
            };
            let sub = if e.silent {
                "silent sink".into()
            } else if e.present == Some(false) {
                "off".into()
            } else if e.default {
                format!("{}% \u{b7} default", e.percent().unwrap_or(0))
            } else {
                format!("{}%", e.percent().unwrap_or(0))
            };
            let node = kit::flow_node(&e.label, &sub, tone, e.silent || e.present == Some(false));
            let click = gtk::GestureClick::new();
            let (cmd, id) = (self.cmd.clone(), e.id);
            click.connect_released(move |_, _, _, _| {
                cmd.send(Request::Pick {
                    input: false,
                    name: id.to_string(),
                });
            });
            node.add_controller(click);
            out_nodes.insert(e.id, node.clone().upcast());
            out_items.append(&node);
        }

        let mut edges = Vec::new();
        if s.apps.is_empty() {
            let empty = kit::flow_node("No active streams", "Open an app or call", None, true);
            app_items.append(&empty);
        }
        for a in &s.apps {
            let tone = if a.held || a.lost {
                Some(Status::Caution)
            } else if a.running {
                Some(Status::Frost)
            } else {
                Some(Status::Idle)
            };
            let mut meta = Vec::new();
            if let Some(ws) = &a.workspace {
                meta.push(format!("ws {ws}"));
            }
            if a.held {
                meta.push("held".into());
            } else if a.pinned.is_some() {
                meta.push("pinned".into());
            }
            let node = kit::flow_node(&a.app, &meta.join(" \u{b7} "), tone, !a.running);
            let node_w: gtk::Widget = node.clone().upcast();
            if let Some(tid) = a.target_id {
                if a.capture {
                    if let Some(src) = in_nodes.get(&tid) {
                        edges.push(FlowEdge {
                            from: src.clone(),
                            to: node_w.clone(),
                            from_y_frac: 0.5,
                            tone,
                            dashed: !a.running,
                            arrow: true,
                        });
                    }
                } else if let Some(dst) = out_nodes.get(&tid) {
                    edges.push(FlowEdge {
                        from: node_w.clone(),
                        to: dst.clone(),
                        from_y_frac: 0.5,
                        tone,
                        dashed: a.held || !a.running,
                        arrow: true,
                    });
                }
            }
            app_items.append(&node);
        }

        cols.append(&in_col);
        cols.append(&app_col);
        cols.append(&out_col);

        let canvas = kit::flow_canvas(&cols, edges);
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        self.body.append(&kit::legend_bar(&[
            ("Active route", Some(Status::Frost), false),
            ("Held / silent", Some(Status::Caution), true),
            ("Idle / off", Some(Status::Idle), true),
        ]));
        self.body.append(&canvas);
    }

    fn render_hardware(self: &Rc<Self>, s: &Snapshot) {
        let grid = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        grid.set_hexpand(true);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 12);
        left.set_hexpand(true);
        let right = gtk::Box::new(gtk::Orientation::Vertical, 12);
        right.set_hexpand(true);

        if let Some(sc) = &s.hardware.scarlett {
            left.append(&self.scarlett_card(sc, false));
        } else {
            let empty = kit::card(None, Emphasis::Quiet);
            empty.append(&kit::heading("FOCUSRITE SCARLETT", None, None));
            empty.append(&kit::label(
                "No Scarlett USB interface detected.",
                &["k-meta"],
            ));
            left.append(&empty);
        }

        if let Some(yt) = &s.hardware.yeti {
            right.append(&self.yeti_card(yt, false));
        } else {
            let empty = kit::card(None, Emphasis::Quiet);
            empty.append(&kit::heading("LOGITECH YETI X", None, None));
            empty.append(&kit::label("No Yeti X microphone detected.", &["k-meta"]));
            right.append(&empty);
        }

        if let Some(ar) = &s.hardware.arctis {
            right.append(&self.arctis_card(ar));
        }
        left.append(&self.agents_card(s));

        grid.append(&left);
        grid.append(&right);
        self.body.append(&grid);
    }

    fn scarlett_card(&self, sc: &ScarlettState, compact: bool) -> gtk::Box {
        let tone = if sc.phantom_48v {
            Some(Status::Caution)
        } else if sc.sync_locked {
            Some(Status::Frost)
        } else {
            None
        };
        let card = kit::card(
            tone,
            if sc.phantom_48v {
                Emphasis::Tint
            } else {
                Emphasis::Outline
            },
        );
        let badge_txt = match sc.firmware {
            Some(fw) => format!("fw {fw}"),
            None => format!("card {}", sc.card),
        };
        card.append(&kit::heading(
            &sc.name.to_ascii_uppercase(),
            Some(kit::badge(&badge_txt, tone).upcast_ref()),
            tone,
        ));

        let (sw48_row, sw48_handle) = kit::switch_row(
            "scarlett-48v",
            "48V Phantom",
            Some("XLR Line In 2"),
            sc.phantom_48v,
            true,
            {
                let cmd = self.cmd.clone();
                move |on| {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::ScarlettPhantom { on },
                    });
                }
            },
        );
        sw48_handle.sync(sc.phantom_48v, true);
        card.append(&sw48_row);

        if !sc.air_options.is_empty() {
            card.append(&kit::section_kicker("AIR MODE"));
            let items: Vec<(usize, &str)> = sc
                .air_options
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s.as_str()))
                .collect();
            let active = sc
                .air_options
                .iter()
                .position(|o| o == &sc.air)
                .unwrap_or(0);
            let opts = sc.air_options.clone();
            let cmd = self.cmd.clone();
            let seg = kit::segmented(&items, active, move |idx| {
                if let Some(mode) = opts.get(idx) {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::ScarlettAir { mode: mode.clone() },
                    });
                }
            });
            card.append(&seg);
        }

        if let Some(safe) = sc.safe_mode {
            let (sw_safe_row, sw_safe_handle) = kit::switch_row(
                "scarlett-safe",
                "Safe Mode",
                Some("Prevents clipping on loud peaks"),
                safe,
                true,
                {
                    let cmd = self.cmd.clone();
                    move |on| {
                        cmd.send(Request::Hardware {
                            action: HardwareAction::ScarlettSafe { on },
                        });
                    }
                },
            );
            sw_safe_handle.sync(safe, true);
            card.append(&sw_safe_row);
        }

        if let Some(inst) = &sc.inst_level
            && !sc.inst_options.is_empty()
        {
            card.append(&kit::section_kicker("LINE IN 1 LEVEL"));
            let items: Vec<(usize, &str)> = sc
                .inst_options
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s.as_str()))
                .collect();
            let active = sc.inst_options.iter().position(|o| o == inst).unwrap_or(0);
            let opts = sc.inst_options.clone();
            let cmd = self.cmd.clone();
            let seg = kit::segmented(&items, active, move |idx| {
                if let Some(mode) = opts.get(idx) {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::ScarlettInst { mode: mode.clone() },
                    });
                }
            });
            card.append(&seg);
        }

        let (sw_mon_row, sw_mon_handle) = kit::switch_row(
            "scarlett-monitor",
            "Direct Monitor",
            Some("Zero-latency"),
            sc.direct_monitor,
            true,
            {
                let cmd = self.cmd.clone();
                move |on| {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::ScarlettDirectMonitor { on },
                    });
                }
            },
        );
        sw_mon_handle.sync(sc.direct_monitor, true);
        card.append(&sw_mon_row);

        if !compact {
            if let Some(mix) = sc.direct_monitor_mix {
                card.append(&kit::heading(
                    "Monitor Mix",
                    Some(kit::label(&format!("{mix}%"), &["num", "k-meta"]).upcast_ref()),
                    None,
                ));
                let s = kit::slider(0.0, 100.0, mix as f64);
                let cmd = self.cmd.clone();
                s.connect_change_value(move |_, _, v| {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::ScarlettMonitorMix {
                            percent: v.round().clamp(0.0, 100.0) as u8,
                        },
                    });
                    glib::Propagation::Proceed
                });
                card.append(&s);
            }
            if let Some(out) = sc.output_mix {
                card.append(&kit::heading(
                    "Output Mix",
                    Some(kit::label(&format!("{out}%"), &["num", "k-meta"]).upcast_ref()),
                    None,
                ));
                let s = kit::slider(0.0, 100.0, out as f64);
                let cmd = self.cmd.clone();
                s.connect_change_value(move |_, _, v| {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::ScarlettOutputMix {
                            percent: v.round().clamp(0.0, 100.0) as u8,
                        },
                    });
                    glib::Propagation::Proceed
                });
                card.append(&s);
            }
            let mut kvs: Vec<(&str, String, Option<Status>)> = vec![(
                "Sync",
                if sc.sync_locked {
                    "Locked".into()
                } else {
                    "Unlocked".into()
                },
                Some(if sc.sync_locked {
                    Status::Go
                } else {
                    Status::Caution
                }),
            )];
            if let Some(pcm) = &sc.pcm_input {
                kvs.push(("PCM Input", pcm.clone(), None));
            }
            card.append(&kit::kv(&kvs));
        }
        card
    }

    fn yeti_card(&self, yt: &YetiState, compact: bool) -> gtk::Box {
        let tone = if yt.muted {
            Some(Status::Caution)
        } else {
            Some(Status::Frost)
        };
        let card = kit::card(tone, Emphasis::Outline);
        let pct = yt.gain_percent();
        let right = match yt.gain_db {
            Some(db) => format!("{db:.0} dB"),
            None => format!("{pct}%"),
        };
        card.append(&kit::heading(
            &yt.name.to_ascii_uppercase(),
            Some(kit::badge(&right, tone).upcast_ref()),
            tone,
        ));

        let (sw_mute_row, sw_mute_handle) = kit::switch_row(
            "yeti-mute",
            "Hardware Mute",
            Some("ALSA Mic Capture Switch"),
            yt.muted,
            true,
            {
                let cmd = self.cmd.clone();
                move |on| {
                    cmd.send(Request::Hardware {
                        action: HardwareAction::YetiMute { on },
                    });
                }
            },
        );
        sw_mute_handle.sync(yt.muted, true);
        card.append(&sw_mute_row);

        card.append(&kit::heading(
            "Mic Gain",
            Some(kit::label(&format!("{pct}%"), &["num", "k-meta"]).upcast_ref()),
            None,
        ));
        let slider = kit::slider(0.0, 100.0, pct as f64);
        let cmd = self.cmd.clone();
        slider.connect_change_value(move |_, _, v| {
            cmd.send(Request::Hardware {
                action: HardwareAction::YetiGain {
                    value: v.round().clamp(0.0, 100.0) as u32,
                    is_percent: true,
                },
            });
            glib::Propagation::Proceed
        });
        card.append(&slider);

        if !compact && let Some(hp) = yt.headphone_percent {
            let state = match yt.headphone_muted {
                Some(true) => "muted",
                _ => "live",
            };
            card.append(&kit::kv(&[(
                "Monitor Jack",
                format!("{hp}% ({state})"),
                None,
            )]));
        }
        card
    }

    fn arctis_card(&self, ar: &ArctisState) -> gtk::Box {
        let tone = if ar.connected {
            Some(Status::Frost)
        } else {
            Some(Status::Idle)
        };
        let card = kit::card(tone, Emphasis::Quiet);
        let badge = match (ar.connected, ar.battery_percent) {
            (true, Some(p)) if ar.charging == Some(true) => format!("{p}% chg"),
            (true, Some(p)) => format!("{p}%"),
            (true, None) => "on".into(),
            (false, _) => "off".into(),
        };
        card.append(&kit::heading(
            "ARCTIS NOVA PRO",
            Some(kit::badge(&badge, tone).upcast_ref()),
            tone,
        ));
        if ar.can_tune {
            let st_val = ar.sidetone.unwrap_or(0);
            card.append(&kit::heading(
                "Sidetone",
                Some(kit::label(&format!("{st_val}/128"), &["num", "k-meta"]).upcast_ref()),
                None,
            ));
            let s = kit::slider(0.0, 128.0, st_val as f64);
            s.set_sensitive(ar.connected);
            let cmd = self.cmd.clone();
            s.connect_change_value(move |_, _, v| {
                cmd.send(Request::Hardware {
                    action: HardwareAction::ArctisSidetone {
                        level: v.round().clamp(0.0, 128.0) as u8,
                    },
                });
                glib::Propagation::Proceed
            });
            card.append(&s);

            card.append(&kit::section_kicker("EQ PRESET"));
            let items: Vec<(usize, &str)> =
                EQ_LABELS.iter().enumerate().map(|(i, s)| (i, *s)).collect();
            let active = ar.eq.unwrap_or(0).min(3) as usize;
            let cmd = self.cmd.clone();
            let seg = kit::segmented(&items, active, move |idx| {
                cmd.send(Request::Hardware {
                    action: HardwareAction::ArctisEq { slot: idx as u8 },
                });
            });
            seg.set_sensitive(ar.connected);
            card.append(&seg);
        } else {
            card.append(&kit::label(
                "Coupler manages sidetone and EQ when connected with headsetcontrol.",
                &["k-meta"],
            ));
        }
        card
    }

    fn render_log(self: &Rc<Self>) {
        let items: Vec<(LogFilter, &str, Option<u32>)> = LogFilter::ALL
            .iter()
            .map(|f| (*f, f.label(), None))
            .collect();
        let w = Rc::downgrade(self);
        let chips = kit::filter_chips(&items, self.log_filter.get(), move |f| {
            if let Some(s) = w.upgrade() {
                s.log_filter.set(f);
                s.rendered_sig.borrow_mut().clear();
                s.render();
            }
        });
        self.body.append(&chips);

        let well = gtk::Box::new(gtk::Orientation::Vertical, 4);
        well.add_css_class("studio-log-well");
        let filter = self.log_filter.get();
        let lines = self.history.borrow();
        let mut shown = 0usize;
        for l in lines.iter().rev() {
            if !filter.matches(&l.kind) {
                continue;
            }
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("logline");
            row.append(&kit::label(&journal::clock(l.at), &["k-meta", "num"]));
            row.append(&kit::label(&l.kind, &["log-kind", l.kind.as_str()]));
            row.append(&kit::label(&l.what, &["log-what"]));
            let why = kit::ellipsized(&l.why, &["k-meta"], gtk::pango::EllipsizeMode::End);
            why.set_hexpand(true);
            row.append(&why);
            well.append(&row);
            shown += 1;
            if shown >= 250 {
                break;
            }
        }
        if shown == 0 {
            well.append(&widgets::empty(
                "No route history entries match this filter.",
            ));
        }
        self.body.append(&well);
    }

    fn slide_node(self: &Rc<Self>, id: u32, value: f64) {
        if let Some(src) = self.slides.borrow_mut().remove(&id) {
            src.remove();
        }
        let cmd = self.cmd.clone();
        let w = Rc::downgrade(self);
        let src = glib::timeout_add_local_once(std::time::Duration::from_millis(60), move || {
            if let Some(s) = w.upgrade() {
                s.slides.borrow_mut().remove(&id);
            }
            cmd.send(Request::Volume {
                target: Target::Node { id },
                change: Change::Set {
                    percent: value.round().clamp(0.0, 150.0) as u32,
                },
                osd: false,
            });
        });
        self.slides.borrow_mut().insert(id, src);
    }
}
