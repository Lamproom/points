//! Compositor windows, workspaces, and event watching via `bar-anchor` for
//! Hyprland, Sway, Niri, and Roadbed.

use bar_anchor::Compositor;
use std::collections::{BTreeSet, HashMap};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HYPR_EVENTS: [&str; 5] = [
    "openwindow",
    "closewindow",
    "movewindow",
    "movewindowv2",
    "configreloaded",
];

const SWAY_MAGIC: &[u8; 6] = b"i3-ipc";
const SWAY_SUBSCRIBE_PAYLOAD: &[u8] = br#"["window","workspace"]"#;
const SWAY_EVENT_WORKSPACE: u32 = 0x8000_0000;
const SWAY_EVENT_WINDOW: u32 = 0x8000_0003;
const SWAY_MAX_FRAME: u32 = 16 * 1024 * 1024;

/// Niri events that can change which workspace a window is on, whatever
/// they carry. `WindowOpenedOrChanged` also fires for every title change:
/// see [`NiriWindows`].
const NIRI_EVENTS: [&str; 4] = [
    "WindowsChanged",
    "WindowClosed",
    "WorkspacesChanged",
    "ConfigLoaded",
];

/// The pid and workspace of each window, as far as the events said, so a
/// new title is not taken for a move.
#[derive(Default)]
struct NiriWindows(HashMap<u64, (Option<i64>, Option<u64>)>);

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const INITIAL_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(16);

fn windows_from(wins: Vec<bar_anchor::Window>) -> points_core::wsmute::Windows {
    let mut out = points_core::wsmute::Windows::new();
    for w in wins {
        let Some(pid) = w.pid.and_then(|p| u32::try_from(p).ok()) else {
            continue;
        };
        let mut keys = BTreeSet::new();
        // Skip Sway's -1 sentinel when a workspace name is present so distinct
        // unnumbered workspaces and __i3_scratch do not collide, and skip 0 for
        // detached windows without a workspace.
        if w.workspace_id > 0
            || w.workspace_id < -1
            || (w.workspace_id == -1 && w.workspace_name.is_empty())
        {
            keys.insert(w.workspace_id.to_string());
        }
        if !w.workspace_name.is_empty() {
            keys.insert(w.workspace_name);
        }
        if !keys.is_empty() {
            out.entry(pid).or_default().push(keys);
        }
    }
    out
}

fn workspace_key(w: &bar_anchor::Workspace) -> Option<String> {
    if w.opaque_id.is_some() && !w.name.is_empty() {
        // Niri workspaces can reindex dynamically; named workspaces keep their
        // name, and unnamed ones already have name == id.to_string().
        Some(w.name.clone())
    } else if w.id > 0 {
        Some(w.id.to_string())
    } else if !w.name.is_empty() {
        Some(w.name.clone())
    } else {
        None
    }
}

pub fn clients() -> Option<points_core::wsmute::Windows> {
    Some(windows_from(bar_anchor::wm::windows().ok()?))
}

/// The focused workspace's key.
pub fn active_workspace() -> Option<String> {
    let ws = bar_anchor::wm::active_workspace().ok().flatten()?;
    workspace_key(&ws)
}

fn watch_hypr_at(sock: &Path, changed: &mut impl FnMut()) -> io::Result<()> {
    let s = UnixStream::connect(sock)?;
    changed();
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let name = trimmed.split(">>").next().unwrap_or_default();
        if HYPR_EVENTS.contains(&name) {
            changed();
        }
    }
}

fn encode_sway_frame(kind: u32, payload: &[u8]) -> io::Result<Vec<u8>> {
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "sway payload too large"))?;
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(SWAY_MAGIC);
    frame.extend_from_slice(&len.to_ne_bytes());
    frame.extend_from_slice(&kind.to_ne_bytes());
    frame.extend_from_slice(payload);
    Ok(frame)
}

fn read_sway_header(r: &mut impl Read) -> io::Result<Option<(u32, u32)>> {
    let mut head = [0u8; 14];
    loop {
        match r.read(&mut head[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    r.read_exact(&mut head[1..])?;
    if &head[..6] != SWAY_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sway sent a frame without the i3-ipc header",
        ));
    }
    let len = u32::from_ne_bytes([head[6], head[7], head[8], head[9]]);
    let kind = u32::from_ne_bytes([head[10], head[11], head[12], head[13]]);
    if len > SWAY_MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("sway frame length {len} exceeds limit"),
        ));
    }
    Ok(Some((len, kind)))
}

fn discard_exact(r: &mut impl Read, len: u32) -> io::Result<()> {
    let expected = u64::from(len);
    let copied = io::copy(&mut r.take(expected), &mut io::sink())?;
    if copied != expected {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "sway frame ended early",
        ));
    }
    Ok(())
}

fn watch_sway_at(sock: &Path, changed: &mut impl FnMut()) -> io::Result<()> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let frame = encode_sway_frame(bar_anchor::sway::SUBSCRIBE, SWAY_SUBSCRIBE_PAYLOAD)?;
    s.write_all(&frame)?;
    s.flush()?;
    let Some((len, kind)) = read_sway_header(&mut s)? else {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "sway closed before replying to SUBSCRIBE",
        ));
    };
    if kind != bar_anchor::sway::SUBSCRIBE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected sway subscribe reply type {kind}"),
        ));
    }
    let mut body = vec![0u8; len as usize];
    s.read_exact(&mut body)?;
    let reply: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("sway reply: {e}")))?;
    if reply.get("success").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("sway rejected SUBSCRIBE: {}", reply),
        ));
    }
    s.set_read_timeout(None)?;
    s.set_write_timeout(None)?;
    changed();
    while let Some((len, kind)) = read_sway_header(&mut s)? {
        discard_exact(&mut s, len)?;
        if matches!(kind, SWAY_EVENT_WORKSPACE | SWAY_EVENT_WINDOW) {
            changed();
        }
    }
    Ok(())
}

impl NiriWindows {
    /// Takes in one window; whether it is new or moved.
    fn learn(&mut self, w: &serde_json::Value) -> bool {
        let Some(id) = w.get("id").and_then(|v| v.as_u64()) else {
            return true;
        };
        let now = (
            w.get("pid").and_then(|v| v.as_i64()),
            w.get("workspace_id").and_then(|v| v.as_u64()),
        );
        self.0.insert(id, now) != Some(now)
    }

    /// Whether this event is a reason to read the windows again.
    fn triggers(&mut self, line: &str) -> bool {
        let Ok(serde_json::Value::Object(ev)) = serde_json::from_str(line) else {
            return false;
        };
        let Some((name, body)) = ev.iter().next() else {
            return false;
        };
        match name.as_str() {
            "WindowOpenedOrChanged" => return body.get("window").is_none_or(|w| self.learn(w)),
            "WindowsChanged" => {
                self.0.clear();
                for w in body
                    .get("windows")
                    .and_then(|w| w.as_array())
                    .into_iter()
                    .flatten()
                {
                    self.learn(w);
                }
            }
            "WindowClosed" => {
                if let Some(id) = body.get("id").and_then(|v| v.as_u64()) {
                    self.0.remove(&id);
                }
            }
            _ => {}
        }
        NIRI_EVENTS.contains(&name.as_str())
    }
}

fn watch_niri_at(sock: &Path, changed: &mut impl FnMut()) -> io::Result<()> {
    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.write_all(b"\"EventStream\"\n")?;
    s.flush()?;
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "niri closed before replying to EventStream",
        ));
    }
    bar_anchor::niri::parse_action_reply(&line)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    reader.get_ref().set_read_timeout(None)?;
    reader.get_ref().set_write_timeout(None)?;
    changed();
    let mut windows = NiriWindows::default();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if windows.triggers(&line) {
            changed();
        }
    }
}

fn watch_loop(
    mut resolve: impl FnMut() -> Option<(Compositor, PathBuf)>,
    initial_backoff: Duration,
    max_backoff: Duration,
    changed: &mut impl FnMut(),
    mut should_stop: impl FnMut() -> bool,
) {
    let mut backoff = initial_backoff;
    loop {
        let started = Instant::now();
        let res = match resolve() {
            Some((Compositor::Hyprland, sock)) => Some(watch_hypr_at(&sock, changed)),
            Some((Compositor::Sway, sock)) => Some(watch_sway_at(&sock, changed)),
            Some((Compositor::Niri | Compositor::Roadbed, sock)) => {
                Some(watch_niri_at(&sock, changed))
            }
            None => None,
        };
        if should_stop() {
            break;
        }
        if matches!(res, Some(Ok(()))) && started.elapsed() >= initial_backoff {
            backoff = initial_backoff;
        }
        std::thread::sleep(backoff);
        if should_stop() {
            break;
        }
        backoff = backoff.saturating_mul(2).min(max_backoff);
    }
}

/// Calls `changed` on every window or workspace event, and once on each
/// (re)connect. Never returns; waits with backoff and retries while the
/// compositor is away.
pub fn watch(mut changed: impl FnMut()) -> ! {
    watch_loop(
        || match bar_anchor::compositor_kind()? {
            Compositor::Hyprland => {
                bar_anchor::hypr::event_socket().map(|s| (Compositor::Hyprland, s))
            }
            Compositor::Sway => bar_anchor::sway::socket().map(|s| (Compositor::Sway, s)),
            kind @ (Compositor::Niri | Compositor::Roadbed) => {
                bar_anchor::wm::niri_like_socket().map(|s| (kind, s))
            }
        },
        INITIAL_BACKOFF,
        MAX_BACKOFF,
        &mut changed,
        || false,
    );
    unreachable!("watch_loop never stops when should_stop returns false")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("points-wm-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn path(&self, file: &str) -> PathBuf {
            self.0.join(file)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mk_window(pid: Option<i64>, workspace_id: i64, workspace_name: &str) -> bar_anchor::Window {
        bar_anchor::Window {
            id: "1".into(),
            app_id: "app".into(),
            initial_app_id: "app".into(),
            title: "title".into(),
            pid,
            workspace_id,
            workspace_name: workspace_name.into(),
            monitor: None,
            monitor_id: None,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            has_geometry: false,
            mapped: true,
            hidden: false,
            visible: true,
            focused: false,
            floating: false,
            pinned: false,
            fullscreen: false,
            urgent: false,
            focus_history_id: None,
        }
    }

    fn mk_workspace(id: i64, name: &str, opaque_id: Option<u64>) -> bar_anchor::Workspace {
        bar_anchor::Workspace {
            id,
            name: name.into(),
            monitor: String::new(),
            windows: 0,
            active: true,
            focused: true,
            urgent: false,
            has_fullscreen: false,
            last_window_title: String::new(),
            tiled_layout: String::new(),
            opaque_id,
        }
    }

    fn keys(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn hypr_watcher_filters_events() {
        let dir = TempDir::new("hypr");
        let sock = dir.path("event.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            for line in [
                "openwindow>>abc,1,app,title\n",
                "activewindow>>app,title\n",
                "movewindowv2>>abc,10,10\n",
                "closewindow>>abc\n",
                "configreloaded>>\n",
            ] {
                s.write_all(line.as_bytes()).unwrap();
            }
            s.flush().unwrap();
        });
        let mut hits = 0usize;
        watch_hypr_at(&sock, &mut || hits += 1).unwrap();
        server.join().unwrap();
        assert_eq!(hits, 5);
    }

    #[test]
    fn sway_watcher_subscribes_handles_frames_and_rejects_errors() {
        let dir = TempDir::new("sway");
        let sock = dir.path("sway.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (len, kind) = read_sway_header(&mut s).unwrap().unwrap();
            assert_eq!(kind, bar_anchor::sway::SUBSCRIBE);
            let mut payload = vec![0u8; len as usize];
            s.read_exact(&mut payload).unwrap();
            assert_eq!(payload, SWAY_SUBSCRIBE_PAYLOAD);
            s.write_all(
                &encode_sway_frame(bar_anchor::sway::SUBSCRIBE, br#"{"success":true}"#).unwrap(),
            )
            .unwrap();
            s.write_all(&encode_sway_frame(SWAY_EVENT_WINDOW, br#"{"change":"new"}"#).unwrap())
                .unwrap();
            s.write_all(&encode_sway_frame(0x8000_0002, br#"{"change":"default"}"#).unwrap())
                .unwrap();
            s.write_all(
                &encode_sway_frame(SWAY_EVENT_WORKSPACE, br#"{"change":"focus"}"#).unwrap(),
            )
            .unwrap();
            s.flush().unwrap();
        });
        let mut hits = 0usize;
        watch_sway_at(&sock, &mut || hits += 1).unwrap();
        server.join().unwrap();
        assert_eq!(hits, 3);

        // Rejected SUBSCRIBE reply.
        let sock_err = dir.path("sway-reject.sock");
        let listener = UnixListener::bind(&sock_err).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (len, _) = read_sway_header(&mut s).unwrap().unwrap();
            discard_exact(&mut s, len).unwrap();
            s.write_all(
                &encode_sway_frame(bar_anchor::sway::SUBSCRIBE, br#"{"success":false}"#).unwrap(),
            )
            .unwrap();
            s.flush().unwrap();
        });
        let mut err_hits = 0usize;
        assert!(watch_sway_at(&sock_err, &mut || err_hits += 1).is_err());
        server.join().unwrap();
        assert_eq!(err_hits, 0);

        // Invalid magic header.
        let sock_bad = dir.path("sway-bad.sock");
        let listener = UnixListener::bind(&sock_bad).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (len, _) = read_sway_header(&mut s).unwrap().unwrap();
            discard_exact(&mut s, len).unwrap();
            s.write_all(b"notipc\x00\x00\x00\x00\x00\x00\x00\x00")
                .unwrap();
            s.flush().unwrap();
        });
        let mut bad_hits = 0usize;
        assert!(watch_sway_at(&sock_bad, &mut || bad_hits += 1).is_err());
        server.join().unwrap();
        assert_eq!(bad_hits, 0);
    }

    #[test]
    fn sway_watcher_reconnects_after_disconnect() {
        let dir = TempDir::new("sway-reconnect");
        let sock = dir.path("sway.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let (len, kind) = read_sway_header(&mut s).unwrap().unwrap();
                assert_eq!(kind, bar_anchor::sway::SUBSCRIBE);
                discard_exact(&mut s, len).unwrap();
                s.write_all(
                    &encode_sway_frame(bar_anchor::sway::SUBSCRIBE, br#"{"success":true}"#)
                        .unwrap(),
                )
                .unwrap();
                s.write_all(
                    &encode_sway_frame(SWAY_EVENT_WINDOW, br#"{"change":"move"}"#).unwrap(),
                )
                .unwrap();
                s.flush().unwrap();
            }
        });
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = hits.clone();
        let hits_stop = hits.clone();
        let sock_for_loop = sock.clone();
        watch_loop(
            || Some((Compositor::Sway, sock_for_loop.clone())),
            Duration::from_millis(10),
            Duration::from_millis(40),
            &mut || {
                hits_cb.fetch_add(1, Ordering::SeqCst);
            },
            || hits_stop.load(Ordering::SeqCst) >= 4,
        );
        server.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn niri_watcher_subscribes_filters_events_and_rejects_errors() {
        let dir = TempDir::new("niri");
        let sock = dir.path("niri.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = String::new();
            BufReader::new(s.try_clone().unwrap())
                .read_line(&mut req)
                .unwrap();
            assert_eq!(req, "\"EventStream\"\n");
            s.write_all(br#"{"Ok":"Handled"}"#).unwrap();
            s.write_all(b"\n").unwrap();
            for ev in [
                r#"{"WindowsChanged":{"windows":[]}}"#,
                r#"{"WindowFocusChanged":{"id":1}}"#,
                r#"{"WindowOpenedOrChanged":{"window":{"id":1,"pid":9,"workspace_id":2,"title":"a"}}}"#,
                // Only the title: nothing to read again.
                r#"{"WindowOpenedOrChanged":{"window":{"id":1,"pid":9,"workspace_id":2,"title":"b"}}}"#,
                r#"{"WindowOpenedOrChanged":{"window":{"id":1,"pid":9,"workspace_id":3,"title":"b"}}}"#,
                r#"{"WindowClosed":{"id":1}}"#,
                r#"{"WorkspaceActivated":{"id":2,"focused":true}}"#,
                r#"{"WorkspacesChanged":{"workspaces":[]}}"#,
                r#"{"WindowLayoutsChanged":{"changes":[]}}"#,
                r#"{"ConfigLoaded":{"failed":false}}"#,
                r#"{"KeyboardLayoutSwitched":{"idx":0}}"#,
            ] {
                s.write_all(ev.as_bytes()).unwrap();
                s.write_all(b"\n").unwrap();
            }
            s.flush().unwrap();
        });
        let mut hits = 0usize;
        watch_niri_at(&sock, &mut || hits += 1).unwrap();
        server.join().unwrap();
        // Connecting, the four that always count, the new window and its move.
        assert_eq!(hits, 7);

        let sock_err = dir.path("niri-err.sock");
        let listener = UnixListener::bind(&sock_err).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = String::new();
            BufReader::new(s.try_clone().unwrap())
                .read_line(&mut req)
                .unwrap();
            s.write_all(br#"{"Err":"unsupported"}"#).unwrap();
            s.write_all(b"\n").unwrap();
            s.flush().unwrap();
        });
        let mut err_hits = 0usize;
        assert!(watch_niri_at(&sock_err, &mut || err_hits += 1).is_err());
        server.join().unwrap();
        assert_eq!(err_hits, 0);
    }

    #[test]
    fn niri_watcher_reconnects_after_disconnect() {
        let dir = TempDir::new("niri-reconnect");
        let sock = dir.path("niri.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = String::new();
                BufReader::new(s.try_clone().unwrap())
                    .read_line(&mut req)
                    .unwrap();
                assert_eq!(req, "\"EventStream\"\n");
                s.write_all(b"{\"Ok\":\"Handled\"}\n{\"WindowClosed\":{\"id\":1}}\n")
                    .unwrap();
                s.flush().unwrap();
            }
        });
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = hits.clone();
        let hits_stop = hits.clone();
        let sock_for_loop = sock.clone();
        watch_loop(
            || Some((Compositor::Niri, sock_for_loop.clone())),
            Duration::from_millis(10),
            Duration::from_millis(40),
            &mut || {
                hits_cb.fetch_add(1, Ordering::SeqCst);
            },
            || hits_stop.load(Ordering::SeqCst) >= 4,
        );
        server.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn roadbed_watcher_reconnects_after_disconnect() {
        let dir = TempDir::new("roadbed-reconnect");
        let sock = dir.path("roadbed.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = String::new();
                BufReader::new(s.try_clone().unwrap())
                    .read_line(&mut req)
                    .unwrap();
                assert_eq!(req, "\"EventStream\"\n");
                s.write_all(b"{\"Ok\":\"Handled\"}\n{\"WindowClosed\":{\"id\":1}}\n")
                    .unwrap();
                s.flush().unwrap();
            }
        });
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = hits.clone();
        let hits_stop = hits.clone();
        let sock_for_loop = sock.clone();
        watch_loop(
            || Some((Compositor::Roadbed, sock_for_loop.clone())),
            Duration::from_millis(10),
            Duration::from_millis(40),
            &mut || {
                hits_cb.fetch_add(1, Ordering::SeqCst);
            },
            || hits_stop.load(Ordering::SeqCst) >= 4,
        );
        server.join().unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn workspace_keys_across_compositors() {
        let wins = windows_from(vec![
            mk_window(Some(10), 10, "10"),
            mk_window(Some(11), -98, "special:magic"),
            mk_window(Some(12), 10, "10:agents"),
            mk_window(Some(13), -1, "music"),
            mk_window(Some(14), -1, "__i3_scratch"),
            mk_window(Some(15), 0, ""),
            mk_window(None, 5, "5"),
        ]);
        assert_eq!(wins[&10], vec![keys(&["10"])]);
        assert_eq!(wins[&11], vec![keys(&["-98", "special:magic"])]);
        assert_eq!(wins[&12], vec![keys(&["10", "10:agents"])]);
        assert_eq!(wins[&13], vec![keys(&["music"])]);
        assert_eq!(wins[&14], vec![keys(&["__i3_scratch"])]);
        assert!(!wins.contains_key(&15));
        assert_eq!(wins.len(), 5);

        assert_eq!(
            workspace_key(&mk_workspace(10, "10", None)).as_deref(),
            Some("10")
        );
        assert_eq!(
            workspace_key(&mk_workspace(-1, "music", None)).as_deref(),
            Some("music")
        );
        assert_eq!(
            workspace_key(&mk_workspace(-98, "special:magic", None)).as_deref(),
            Some("special:magic")
        );
        assert_eq!(
            workspace_key(&mk_workspace(10, "10", Some(1))).as_deref(),
            Some("10")
        );
        assert_eq!(
            workspace_key(&mk_workspace(2, "agents", Some(2))).as_deref(),
            Some("agents")
        );
        assert_eq!(workspace_key(&mk_workspace(0, "", None)), None);
    }

    #[test]
    #[ignore = "requires an isolated headless sway session with SWAYSOCK set"]
    fn live_sway_watcher_receives_events() {
        let sock = PathBuf::from(std::env::var_os("SWAYSOCK").expect("SWAYSOCK must be set"));
        assert_eq!(bar_anchor::compositor_kind(), Some(Compositor::Sway));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = watch_sway_at(&sock, &mut || {
                let _ = tx.send(());
            });
        });
        rx.recv_timeout(Duration::from_secs(3))
            .expect("expected initial connect event");
        let run_sway = |ws: &str| {
            let status = std::process::Command::new("swaymsg")
                .args(["workspace", ws])
                .status()
                .expect("swaymsg failed to launch");
            assert!(status.success(), "swaymsg workspace {ws} failed");
        };
        run_sway("10");
        rx.recv_timeout(Duration::from_secs(3))
            .expect("expected event after switching to workspace 10");
        assert_eq!(active_workspace().as_deref(), Some("10"));
        run_sway("2");
        rx.recv_timeout(Duration::from_secs(3))
            .expect("expected event after switching to workspace 2");
        assert_eq!(active_workspace().as_deref(), Some("2"));
    }
}
