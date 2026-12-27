//! Compositor windows and workspaces via `bar-anchor`. Hyprland's event
//! socket wakes the watcher on window changes; `bar_anchor::wm` queries
//! windows and the focused workspace.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const EVENTS: [&str; 5] = [
    "openwindow",
    "closewindow",
    "movewindow",
    "movewindowv2",
    "configreloaded",
];

pub fn clients() -> Option<points_core::wsmute::Windows> {
    let wins = bar_anchor::wm::windows().ok()?;
    let mut out = points_core::wsmute::Windows::new();
    for w in wins {
        let Some(pid) = w.pid.and_then(|p| u32::try_from(p).ok()) else {
            continue;
        };
        let mut keys = BTreeSet::new();
        keys.insert(w.workspace_id.to_string());
        if !w.workspace_name.is_empty() {
            keys.insert(w.workspace_name);
        }
        out.entry(pid).or_default().push(keys);
    }
    Some(out)
}

/// The focused workspace's id.
pub fn active_workspace() -> Option<String> {
    bar_anchor::wm::active_workspace()
        .ok()
        .flatten()
        .map(|w| w.id.to_string())
}

/// Calls `changed` on every window event, and once on each (re)connect.
/// Never returns; waits and retries while Hyprland is away.
pub fn watch(mut changed: impl FnMut()) -> ! {
    loop {
        if let Some(sock) = bar_anchor::hypr::event_socket()
            && let Ok(s) = UnixStream::connect(&sock)
        {
            changed();
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                let name = line.split(">>").next().unwrap_or_default();
                if EVENTS.contains(&name) {
                    changed();
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
