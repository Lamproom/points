//! Startup: the application, the daemon subscription, and a watch that
//! rereads Points' config when it changes. bar-anchor's `boot` and `link`
//! do the parts every drawer shares.

use crate::drawer::{Board, Msg, View};
use bar_anchor::{boot, link};
use gtk::glib;
use gtk::prelude::*;
use points_core::model::Snapshot;
use points_core::protocol::{Event, Osd, SubKind};

pub fn main() -> glib::ExitCode {
    if boot::version_flag("points-board", &points_core::version()) {
        return glib::ExitCode::SUCCESS;
    }
    let app = boot::application("io.github.nathanielinman.Points");
    // `--shot <png> <snapshot.json> [mixer|devices|log|osd]`: draws the
    // drawer (or the pop-up) for a saved snapshot into a PNG and exits, in
    // plain windows, without the daemon.
    let args: Vec<String> = std::env::args().collect();
    let shot = args
        .iter()
        .position(|a| a == "--shot")
        .map(|i| args[i + 1..].to_vec());
    boot::on_activate_once(&app, move |app| {
        if shot.is_none() && !bar_anchor::drawer::layer_shell_available() {
            eprintln!("points-board: this compositor does not support wlr-layer-shell");
        }
        let (tx, rx) = async_channel::unbounded::<Msg>();
        let board = Board::new(app, tx.clone(), shot.is_none());
        if let Some(a) = &shot {
            let out = a
                .first()
                .cloned()
                .unwrap_or_else(|| "points-board.png".into());
            let snap: Option<Snapshot> = a
                .get(1)
                .and_then(|f| std::fs::read_to_string(f).ok())
                .and_then(|t| serde_json::from_str(&t).ok());
            let Some(snap) = snap else {
                eprintln!("points-board: --shot <png> <snapshot.json> [mixer|devices|log|osd]");
                app.quit();
                return;
            };
            let what = a.get(2).map(String::as_str).unwrap_or("mixer");
            board.load(snap.clone());
            if what == "osd" {
                let o = snap.output().cloned().unwrap_or_default();
                board.osd.show(&Osd {
                    icon: o.icon,
                    title: o.label,
                    value: o.volume,
                    muted: o.muted,
                    note: String::new(),
                });
                board.osd.shoot(out.into(), app.clone());
            } else if what.starts_with("studio") {
                let sv = crate::studio::StudioView::parse(what)
                    .unwrap_or(crate::studio::StudioView::Mixer);
                board.studio.shoot(sv, out.into(), app.clone());
            } else {
                board.show(None, View::parse(what));
                board.shoot(out.into(), app.clone());
            }
            let keep = board.clone();
            boot::run_loop(rx, (), move |msg| keep.handle(msg));
            return;
        }
        // One drawer open at a time across the apps: another app's drawer
        // opening closes this one.
        let drawers = boot::join_drawers_when("points", board.drawer().open_flag(), &tx, || {
            Msg::OtherDrawerOpened
        });
        let cmd = board.cmd_sender();
        let studio_flag = board.studio.open_atomic();
        board
            .drawer()
            .set_presence(bar_anchor::drawer::Presence::new(move |open| {
                let keep = open || studio_flag.load(std::sync::atomic::Ordering::Relaxed);
                cmd.send(points_core::protocol::Request::Presence { open: keep });
            }));
        let osd_weak = std::rc::Rc::downgrade(&board.osd);
        let studio_weak = std::rc::Rc::downgrade(&board.studio);
        board
            .drawer()
            .enable_idle_exit(app, std::time::Duration::from_secs(600), move || {
                osd_weak.upgrade().is_none_or(|o| !o.is_visible())
                    && studio_weak.upgrade().is_none_or(|s| !s.is_open())
            });
        let win_view = args.iter().position(|a| a == "--window").map(|i| {
            args.get(i + 1)
                .and_then(|v| crate::studio::StudioView::parse(v))
        });
        if let Some(view) = win_view {
            board.open_studio(view);
        }
        boot::on_terminate({
            let (drawer, app) = (board.drawer().clone(), app.clone());
            move || drawer.quit(&app)
        });
        let watches = {
            let tx = tx.clone();
            boot::watch_files([points_core::paths::config_file()], move || {
                let _ = tx.send_blocking(Msg::ConfigChanged);
            })
        };
        let sock = points_core::paths::socket_path();
        let hello = points_core::protocol::subscribe_line(SubKind::Board);
        link::follow(
            "points-board",
            move || link::connect_unix(&sock, &hello),
            |line| serde_json::from_str::<Event>(line).ok(),
            move |l| tx.send_blocking(Msg::Link(l)).is_ok(),
        );
        boot::run_loop(rx, (drawers, watches), move |msg| board.handle(msg));
    });
    app.run_with_args::<&str>(&[])
}
