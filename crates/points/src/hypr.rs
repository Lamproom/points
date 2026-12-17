//! Hyprland: which window sits on which workspace. The event socket says
//! when a window opens, closes or moves; `j/clients` then says where every
//! window is. A systemd service may not have Hyprland's signature, or keep
//! an old one after Hyprland restarts, so the newest instance on disk is
//! used when the variable's is gone.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

const EVENTS: [&str; 5] = [
    "openwindow",
    "closewindow",
    "movewindow",
    "movewindowv2",
    "configreloaded",
];

/// The newest Hyprland instance's socket directory.
pub fn dir() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    let base = runtime.join("hypr");
    if let Ok(sig) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        let d = base.join(sig);
        if d.join(".socket2.sock").exists() && UnixStream::connect(d.join(".socket.sock")).is_ok() {
            return Some(d);
        }
    }
    let mut dirs: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&base)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join(".socket2.sock").exists())
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    dirs.sort();
    dirs.pop().map(|(_, p)| p)
}

/// One request to Hyprland's command socket.
pub fn query(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(dir()?.join(".socket.sock")).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(1))).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.take(16 << 20).read_to_string(&mut out).ok()?;
    Some(out)
}

pub fn clients() -> Option<points_core::wsmute::Windows> {
    points_core::wsmute::parse_clients(&query("j/clients")?)
}

/// The focused workspace's id.
pub fn active_workspace() -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&query("j/activeworkspace")?).ok()?;
    v.get("id").and_then(|i| i.as_i64()).map(|i| i.to_string())
}

/// Calls `changed` on every window event, and once on each (re)connect.
/// Never returns; waits and retries while Hyprland is away.
pub fn watch(mut changed: impl FnMut()) -> ! {
    loop {
        if let Some(sock) = dir().map(|d| d.join(".socket2.sock"))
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
