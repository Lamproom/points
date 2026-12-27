//! Hyprland: which window sits on which workspace. The event socket says
//! when a window opens, closes or moves; `j/clients` then says where every
//! window is. Primary socket lookup and queries go through `bar_anchor::hypr`;
//! the `$XDG_RUNTIME_DIR/hypr` fallback stays until `bar-anchor v0.9.0` ships
//! daemon-resilient Hyprland socket discovery, because a systemd service may
//! lack Hyprland's signature or keep an old one after Hyprland restarts.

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

/// Fallback scan of `$XDG_RUNTIME_DIR/hypr` for the newest instance with an
/// event socket, kept until `bar-anchor v0.9.0` adds daemon-resilient lookup.
fn fallback_dir() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    let base = runtime.join("hypr");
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

/// The active Hyprland instance's socket directory.
pub fn dir() -> Option<PathBuf> {
    if let Some(sock) = bar_anchor::hypr::socket()
        && UnixStream::connect(&sock).is_ok()
        && let Some(d) = sock
            .parent()
            .filter(|d| d.join(".socket2.sock").exists())
            .map(std::path::Path::to_path_buf)
    {
        return Some(d);
    }
    fallback_dir()
}

/// One request to Hyprland's command socket.
pub fn query(cmd: &str) -> Option<String> {
    if let Ok(out) = bar_anchor::hypr::query(cmd) {
        return Some(out);
    }
    let sock = fallback_dir()?.join(".socket.sock");
    if bar_anchor::hypr::socket().as_deref() == Some(sock.as_path()) {
        return None;
    }
    let mut s = UnixStream::connect(sock).ok()?;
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
