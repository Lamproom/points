//! Route-change notification cards via native D-Bus
//! (`org.freedesktop.Notifications`, Telegraph on this desk). A custom
//! `[cards] program` (anything other than empty or `"notify-send"`) still
//! runs that command with `notify-send` flags.

use bar_anchor::notify::{self, Notification, Urgency};
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex, mpsc};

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

#[derive(Default)]
struct ShownCard {
    last_sender: String,
    last_id: u32,
    undo: Option<(bool, String)>,
    child_pid: Option<u32>,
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
    let mut listening = false;

    for c in rx {
        let old_pid = shown.lock().unwrap_or_else(|e| e.into_inner()).child_pid;
        if let Some(pid) = old_pid {
            // SAFETY: a signal to the custom card sender this daemon started.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        if use_native(&c.program) {
            if !listening {
                let lock = Arc::clone(&notify_lock);
                let shown_c = Arc::clone(&shown);
                let undo_c = Arc::clone(&on_undo);
                if notify::watch_actions(None, move |sender, id, key| {
                    if key != "undo" {
                        return;
                    }
                    let undo = {
                        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        let mut s = shown_c.lock().unwrap_or_else(|e| e.into_inner());
                        let sender_matches = s.last_sender.is_empty() || s.last_sender == sender;
                        if sender_matches && s.last_id == id {
                            s.undo.take()
                        } else {
                            None
                        }
                    };
                    if let Some((output, name)) = undo {
                        undo_c(output, name);
                    }
                })
                .is_ok()
                {
                    listening = true;
                }
            }
            if let Err(e) = send_native(&notify_lock, &shown, &c) {
                eprintln!("points: cannot send a card: {e}");
            }
        } else {
            send_custom(&c, &shown, &on_undo);
        }
    }
}

fn send_native(
    notify_lock: &Arc<Mutex<()>>,
    shown: &Arc<Mutex<ShownCard>>,
    c: &Card,
) -> Result<(), String> {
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
    let back_label = c
        .back
        .as_ref()
        .map(|(_, back_label)| format!("Back to {back_label}"));

    // Hold notify_lock across Notify + updating shown so an instant
    // ActionInvoked signal never observes a stale last_id.
    let _guard = notify_lock.lock().unwrap_or_else(|e| e.into_inner());
    let replaces_id = shown.lock().unwrap_or_else(|e| e.into_inner()).last_id;
    let mut notif = Notification::new("Points", &title, &c.why)
        .replaces(replaces_id)
        .icon(icon)
        .urgency(Urgency::Low)
        .category("device");
    if let Some(lbl) = back_label.as_deref() {
        notif = notif.action("undo", lbl);
    }
    let sent = notify::send(&notif)?;
    let mut s = shown.lock().unwrap_or_else(|e| e.into_inner());
    if sent.id != 0 {
        s.last_id = sent.id;
        s.last_sender = sent.sender;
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
    if notify::is_available() {
        (true, "D-Bus org.freedesktop.Notifications".into())
    } else {
        (
            false,
            "no org.freedesktop.Notifications owner answered; route cards will not show".into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_detection_and_markup_escaping() {
        assert!(use_native(""));
        assert!(use_native("notify-send"));
        assert!(!use_native("/usr/local/bin/custom-notify"));
        assert_eq!(
            notify::escape_markup("A & B <C> D"),
            "A &amp; B &lt;C&gt; D"
        );
    }
}
