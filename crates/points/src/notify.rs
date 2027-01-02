//! Route-change notification cards via native D-Bus
//! (`org.freedesktop.Notifications`, Telegraph on this desk). A custom
//! `[cards] program` (anything other than empty or `"notify-send"`) still
//! runs that command with `notify-send` flags.

use futures_core::Stream;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use zbus::{Connection, MatchRule, MessageStream, Variant};

const NOTIF_BUS: &str = "org.freedesktop.Notifications";
const NOTIF_PATH: &str = "/org/freedesktop/Notifications";
const NOTIF_IFACE: &str = "org.freedesktop.Notifications";
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";

/// A route change to tell as a notification.
pub struct Card {
    pub program: String,
    pub output: bool,
    pub label: String,
    pub why: String,
    /// Where "Back to" goes: the node's name and its short name.
    pub back: Option<(String, String)>,
}

/// True when Points should send cards natively over D-Bus.
pub fn use_native(program: &str) -> bool {
    program.is_empty() || program == "notify-send"
}

/// Escapes body text for `org.freedesktop.Notifications` markup support.
pub fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[derive(Default)]
struct ShownCard {
    last_id: u32,
    undo: Option<(bool, String)>,
    child_pid: Option<u32>,
}

fn spawn_action_listener(
    conn: Connection,
    alive: Arc<AtomicBool>,
    notify_lock: Arc<Mutex<()>>,
    shown: Arc<Mutex<ShownCard>>,
    on_undo: Arc<dyn Fn(bool, String) + Send + Sync + 'static>,
) -> Result<(), zbus::Error> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(NOTIF_IFACE)
        .member("ActionInvoked")
        .path(NOTIF_PATH)
        .build()?;
    let mut stream = zbus::block_on(MessageStream::for_match_rule(
        rule,
        &conn,
        NonZeroUsize::new(64),
    ))?;
    alive.store(true, Ordering::Release);
    std::thread::Builder::new()
        .name("points-card-actions".into())
        .spawn(move || {
            loop {
                let next = zbus::block_on(std::future::poll_fn(|cx| {
                    Pin::new(&mut stream).poll_next(cx)
                }));
                match next {
                    Some(Ok(msg)) => {
                        if let Ok((id, key)) = msg.body().deserialize::<(u32, String)>()
                            && key == "undo"
                        {
                            let undo = {
                                let _guard = notify_lock.lock().unwrap_or_else(|e| e.into_inner());
                                let mut s = shown.lock().unwrap_or_else(|e| e.into_inner());
                                if s.last_id == id { s.undo.take() } else { None }
                            };
                            if let Some((output, name)) = undo {
                                on_undo(output, name);
                            }
                        }
                    }
                    Some(Err(_)) => continue,
                    None => break,
                }
            }
            alive.store(false, Ordering::Release);
        })
        .ok();
    Ok(())
}

/// Sends route cards off the lock. One card at a time: each replaces the last,
/// whose undo action would be stale.
pub fn run_card_thread(
    rx: mpsc::Receiver<Card>,
    on_undo: impl Fn(bool, String) + Send + Sync + 'static,
) {
    let on_undo: Arc<dyn Fn(bool, String) + Send + Sync + 'static> = Arc::new(on_undo);
    let shown: Arc<Mutex<ShownCard>> = Arc::default();
    let notify_lock: Arc<Mutex<()>> = Arc::default();
    let mut dbus: Option<(Connection, Arc<AtomicBool>)> = None;

    for c in rx {
        let old_pid = shown.lock().unwrap_or_else(|e| e.into_inner()).child_pid;
        if let Some(pid) = old_pid {
            // SAFETY: a signal to the custom card sender this daemon started.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        if use_native(&c.program) {
            if let Err(e) = send_native(&mut dbus, &notify_lock, &shown, &on_undo, &c) {
                eprintln!("points: cannot send a card: {e}");
                dbus = None;
            }
        } else {
            send_custom(&c, &shown, &on_undo);
        }
    }
}

fn send_native(
    dbus: &mut Option<(Connection, Arc<AtomicBool>)>,
    notify_lock: &Arc<Mutex<()>>,
    shown: &Arc<Mutex<ShownCard>>,
    on_undo: &Arc<dyn Fn(bool, String) + Send + Sync + 'static>,
    c: &Card,
) -> Result<(), String> {
    let need_conn = dbus
        .as_ref()
        .is_none_or(|(_, alive)| !alive.load(Ordering::Acquire));
    if need_conn {
        let conn = zbus::block_on(
            zbus::connection::Builder::session()
                .method_timeout(Duration::from_secs(5))
                .build(),
        )
        .map_err(|e| e.to_string())?;
        let alive = Arc::new(AtomicBool::new(false));
        spawn_action_listener(
            conn.clone(),
            Arc::clone(&alive),
            Arc::clone(notify_lock),
            Arc::clone(shown),
            Arc::clone(on_undo),
        )
        .map_err(|e| e.to_string())?;
        *dbus = Some((conn, alive));
    }
    let Some((conn, _)) = dbus.as_ref() else {
        return Err("no D-Bus connection".into());
    };
    let icon = if c.output {
        "audio-speakers"
    } else {
        "audio-input-microphone"
    };
    let title = format!(
        "{} {}",
        if c.output { "Sound on" } else { "Mic on" },
        c.label
    );
    let body = escape_markup(&c.why);
    let back_label = c
        .back
        .as_ref()
        .map(|(_, back_label)| format!("Back to {back_label}"));
    let actions: Vec<&str> = match &back_label {
        Some(lbl) => vec!["undo", lbl.as_str()],
        None => Vec::new(),
    };
    let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
    hints.insert("urgency", Variant::U8(0));
    hints.insert("category", Variant::from("device"));

    // Hold notify_lock across Notify + updating shown so an instant
    // ActionInvoked signal never observes a stale last_id.
    let _guard = notify_lock.lock().unwrap_or_else(|e| e.into_inner());
    let replaces_id = shown.lock().unwrap_or_else(|e| e.into_inner()).last_id;
    let reply = zbus::block_on(conn.call_method(
        Some(NOTIF_BUS),
        NOTIF_PATH,
        Some(NOTIF_IFACE),
        "Notify",
        &(
            "Points",
            replaces_id,
            icon,
            title.as_str(),
            body.as_str(),
            actions,
            hints,
            -1i32,
        ),
    ))
    .map_err(|e| e.to_string())?;
    let id = reply.body().deserialize::<u32>().unwrap_or(0);
    let mut s = shown.lock().unwrap_or_else(|e| e.into_inner());
    if id != 0 {
        s.last_id = id;
    }
    s.undo = c.back.as_ref().map(|(name, _)| (c.output, name.clone()));
    s.child_pid = None;
    Ok(())
}

fn send_custom(
    c: &Card,
    shown: &Arc<Mutex<ShownCard>>,
    on_undo: &Arc<dyn Fn(bool, String) + Send + Sync + 'static>,
) {
    let last_id = shown.lock().unwrap_or_else(|e| e.into_inner()).last_id;
    let mut cmd = std::process::Command::new(&c.program);
    cmd.args(["--app-name=Points", "--urgency=low", "--print-id"])
        .arg(format!(
            "--icon={}",
            if c.output {
                "audio-speakers"
            } else {
                "audio-input-microphone"
            }
        ))
        .arg("--hint=string:category:device");
    if last_id != 0 {
        cmd.arg(format!("--replace-id={last_id}"));
    }
    if let Some((_, back_label)) = &c.back {
        cmd.arg(format!("--action=undo=Back to {back_label}"));
    }
    let title = format!(
        "{} {}",
        if c.output { "Sound on" } else { "Mic on" },
        c.label
    );
    cmd.arg(title).arg(&c.why);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("points: cannot send a card: {e}");
            return;
        }
    };
    let pid = child.id();
    shown.lock().unwrap_or_else(|e| e.into_inner()).child_pid = Some(pid);
    let Some(out) = child.stdout.take() else {
        return;
    };
    let shown = Arc::clone(shown);
    let on_undo = Arc::clone(on_undo);
    let output = c.output;
    let back_name = c.back.as_ref().map(|(name, _)| name.clone());
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else {
                break;
            };
            let line = line.trim();
            if let Ok(id) = line.parse::<u32>() {
                shown.lock().unwrap_or_else(|e| e.into_inner()).last_id = id;
            } else if line == "undo"
                && let Some(name) = &back_name
            {
                on_undo(output, name.clone());
            }
        }
        let _ = child.wait();
        let mut s = shown.lock().unwrap_or_else(|e| e.into_inner());
        if s.child_pid == Some(pid) {
            s.child_pid = None;
        }
    });
}

/// Checks whether `org.freedesktop.Notifications` is owned or activatable on
/// the session bus (used by `points doctor`).
pub fn check_dbus_notifications() -> (bool, String) {
    let conn = match zbus::block_on(
        zbus::connection::Builder::session()
            .method_timeout(Duration::from_secs(2))
            .build(),
    ) {
        Ok(c) => c,
        Err(_) => {
            return (
                false,
                "no org.freedesktop.Notifications owner answered; route cards will not show".into(),
            );
        }
    };
    let owned = zbus::block_on(conn.call_method(
        Some(DBUS_NAME),
        DBUS_PATH,
        Some(DBUS_NAME),
        "GetNameOwner",
        &(NOTIF_BUS,),
    ));
    if owned.is_ok() {
        return (true, "D-Bus org.freedesktop.Notifications".into());
    }
    let activatable = zbus::block_on(conn.call_method(
        Some(DBUS_NAME),
        DBUS_PATH,
        Some(DBUS_NAME),
        "ListActivatableNames",
        &(),
    ))
    .ok()
    .and_then(|reply| reply.body().deserialize::<Vec<String>>().ok())
    .is_some_and(|names| names.iter().any(|n| n == NOTIF_BUS));
    if activatable {
        return (
            true,
            "D-Bus org.freedesktop.Notifications (activatable)".into(),
        );
    }
    (
        false,
        "no org.freedesktop.Notifications owner answered; route cards will not show".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_detection_and_markup_escaping() {
        assert!(use_native(""));
        assert!(use_native("notify-send"));
        assert!(!use_native("/usr/local/bin/custom-notify"));
        assert_eq!(escape_markup("A & B <C> D"), "A &amp; B &lt;C&gt; D");
    }
}
