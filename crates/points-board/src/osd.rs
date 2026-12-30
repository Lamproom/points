//! The volume pop-up: one small layer-shell window at the bottom of the
//! screen that names the device that changed, its volume as a bar, and a
//! note (why the output moved, which workspaces are muted). Each pop-up
//! replaces the last and the window hides a moment after the last one. It
//! never takes the keyboard.

use bar_anchor::widgets::{self, label};
use gtk::glib;
use gtk::prelude::*;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use points_core::bar::glyph;
use points_core::config::Config;
use points_core::protocol::Osd as Shown;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

pub struct Osd {
    window: gtk::Window,
    root: gtk::Box,
    icon: gtk::Label,
    title: gtk::Label,
    value: gtk::Label,
    meter: gtk::LevelBar,
    note: gtk::Label,
    timer: RefCell<Option<glib::SourceId>>,
    /// The font setting, which bar-anchor gives the drawer only.
    font: gtk::CssProvider,
    cfg: RefCell<Config>,
}

impl Osd {
    pub fn new(app: &gtk::Application, cfg: &Config, layer: bool) -> Rc<Osd> {
        let window = gtk::Window::new();
        window.set_application(Some(app));
        window.set_title(Some("Points"));
        window.set_decorated(false);
        window.set_resizable(false);
        window.add_css_class("osd-window");
        if layer && gtk4_layer_shell::is_supported() {
            window.init_layer_shell();
            window.set_namespace(Some("points-osd"));
            window.set_layer(Layer::Overlay);
            window.set_keyboard_mode(KeyboardMode::None);
            window.set_exclusive_zone(-1);
        }
        let icon = label("", &["osd-icon"]);
        let title = label("", &["osd-title"]);
        title.set_hexpand(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let value = label("", &["osd-value"]);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        top.append(&icon);
        top.append(&title);
        top.append(&value);
        let meter = widgets::meter(0.0, false);
        meter.add_css_class("osd-meter");
        let note = label("", &["osd-note"]);
        note.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
        root.add_css_class("pop");
        root.set_width_request(300);
        root.append(&top);
        root.append(&meter);
        root.append(&note);
        window.set_child(Some(&root));
        let font = gtk::CssProvider::new();
        gtk::style_context_add_provider_for_display(
            &gtk::prelude::WidgetExt::display(&window),
            &font,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 3,
        );
        let o = Rc::new(Osd {
            window,
            root,
            icon,
            title,
            value,
            meter,
            note,
            timer: RefCell::new(None),
            font,
            cfg: RefCell::new(cfg.clone()),
        });
        o.set_config(cfg);
        o
    }

    pub fn set_config(&self, cfg: &Config) {
        if self.window.is_layer_window() {
            let top = cfg.osd.position == "top";
            self.window.set_anchor(Edge::Bottom, !top);
            self.window.set_anchor(Edge::Top, top);
            self.window
                .set_margin(if top { Edge::Top } else { Edge::Bottom }, cfg.osd.margin);
        }
        let family = cfg
            .theme
            .font
            .as_deref()
            .unwrap_or("")
            .replace(['"', '\\'], "");
        self.font.load_from_string(&if family.trim().is_empty() {
            String::new()
        } else {
            format!(
                "window.osd-window {{ font-family: \"{}\", monospace; }}",
                family.trim()
            )
        });
        *self.cfg.borrow_mut() = cfg.clone();
    }

    pub fn show(self: &Rc<Self>, o: &Shown) {
        self.icon.set_label(glyph(&o.icon, o.muted));
        self.title.set_label(&o.title);
        match o.value {
            Some(v) => {
                self.value.set_label(&if o.muted {
                    "muted".to_string()
                } else {
                    format!("{:.0}%", v * 100.0)
                });
                widgets::set_meter(&self.meter, v.clamp(0.0, 1.0), v > 1.0);
                self.meter.set_visible(true);
            }
            None => {
                self.value.set_label(if o.muted { "muted" } else { "" });
                self.meter.set_visible(false);
            }
        }
        if o.muted {
            self.root.add_css_class("muted");
        } else {
            self.root.remove_css_class("muted");
        }
        self.note.set_label(&o.note);
        self.note.set_visible(!o.note.is_empty());
        self.window.present();
        if let Some(t) = self.timer.borrow_mut().take() {
            t.remove();
        }
        let ms = self.cfg.borrow().osd.timeout_ms.max(300);
        let w = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
            if let Some(o) = w.upgrade() {
                o.timer.borrow_mut().take();
                o.window.set_visible(false);
            }
        });
        *self.timer.borrow_mut() = Some(id);
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_visible() || self.timer.borrow().is_some()
    }

    pub fn shoot(&self, out: std::path::PathBuf, app: gtk::Application) {
        crate::drawer::capture(self.window.clone().upcast(), out, app);
    }
}
