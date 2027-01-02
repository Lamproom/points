//! The real daemon and CLI against stand-ins: a Unix socket (`POINTS_GRAPH_SOCKET`)
//! serves PipeWire graph batches of a real desk, `wpctl` and `pw-metadata` write
//! what they were asked to a file, Coupler is a socket that follows its daemon's
//! contract (a line per device, then one when the headset turns on), and the route
//! card test runs a private `dbus-daemon`. Nothing here reaches the desktop's
//! PipeWire, session bus, Hyprland or Coupler.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::{OwnedVariant, interface};

const BIN: &str = env!("CARGO_BIN_EXE_points");

struct Desk {
    dir: PathBuf,
    daemon: Child,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct PrivateBus {
    child: Child,
    address: String,
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_bus(dir: &Path) -> PrivateBus {
    let conf = dir.join("bus.conf");
    std::fs::write(
        &conf,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            dir.display()
        ),
    )
    .unwrap();
    let mut child = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", conf.display()))
        .args(["--nofork", "--nopidfile", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("dbus-daemon is needed for route card test");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    PrivateBus {
        child,
        address: line.trim().to_string(),
    }
}

/// Serves `fixture`, waits 300 ms, sends `batch` if non-empty, then holds the
/// connection open until the client disconnects.
fn serve_graph_socket(sock: &Path, fixture: &Path, batch: &str) {
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).unwrap();
    let initial = std::fs::read(fixture).unwrap();
    let extra = batch.as_bytes().to_vec();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut s) = incoming else { break };
            if s.write_all(&initial).is_err() || s.flush().is_err() {
                continue;
            }
            if !extra.is_empty() {
                std::thread::sleep(Duration::from_millis(300));
                if s.write_all(&extra).is_err() || s.flush().is_err() {
                    continue;
                }
            }
            let mut buf = [0u8; 16];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
        }
    });
}

fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Coupler's daemon on its socket: to its first subscriber it says, after
/// so many milliseconds each, whether the headset is on. `stays` later it
/// dies.
fn coupler(dir: &Path, says: &[(u64, bool)], stays: Duration) {
    let sock = dir.join("peers/coupler.sock");
    let _ = std::fs::remove_file(&sock);
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let says = says.to_vec();
    std::thread::spawn(move || {
        use std::io::{BufRead, Write};
        let Ok((mut s, _)) = listener.accept() else {
            return;
        };
        let mut first = String::new();
        std::io::BufReader::new(s.try_clone().unwrap())
            .read_line(&mut first)
            .unwrap();
        assert_eq!(first.trim(), r#"{"cmd":"subscribe","kind":"watch"}"#);
        for (after, on) in says {
            std::thread::sleep(Duration::from_millis(after));
            let line = format!(
                r#"{{"id":"arctis-nova-pro","kind":"headset","name":"Arctis Nova Pro Wireless","connected":{on},"battery_percent":72,"charging":false}}"#
            );
            if writeln!(s, "{line}").is_err() {
                return;
            }
        }
        std::thread::sleep(stays);
        drop(listener);
        let _ = std::fs::remove_file(&sock);
    });
}

const CONFIG: &str = r#"
[device.arctis]
name = "Arctis"
sink = ["alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless*"]
present = "headset"
coupler = "arctis"
[device.desk]
name = "Desk"
sink = ["alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen_*HiFi__Line1__sink"]
[device.agents]
name = "Agents"
sink = ["agents_mute"]
silent = true
[device.yeti]
name = "Yeti X"
source = ["alsa_input.usb-Blue_Microphones_Yeti_X*"]
[route]
output = ["arctis", "desk"]
input = ["yeti"]
[presence]
fallback = ""
"#;

/// An app playing on the desk (node 83): mpv as stream 900, from a client
/// of pid 4242, linked by 902.
const MPV: &str = r#"[
 {"id": 900, "type": "PipeWire:Interface:Client", "info": {"props": {"pipewire.sec.pid": 4242}}},
 {"id": 901, "type": "PipeWire:Interface:Node", "info": {"state": "running",
   "props": {"media.class": "Stream/Output/Audio", "application.name": "mpv", "node.name": "mpv", "client.id": 900},
   "params": {"Props": [{"mute": false, "channelVolumes": [0.125, 0.125]}]}}},
 {"id": 902, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 901, "input-node-id": 83}}
]"#;

impl Desk {
    fn new(name: &str) -> Desk {
        Desk::with(name, "")
    }

    /// A desk whose graph socket sends `batch` after the first dump.
    fn with(name: &str, batch: &str) -> Desk {
        Desk::build(name, batch, &[], CONFIG, &|_| {})
    }

    /// A desk with WirePlumber state files (`name`, `text`), its own
    /// config, and `before` run on its folder before the daemon starts.
    fn build(
        name: &str,
        batch: &str,
        wireplumber: &[(&str, &str)],
        config: &str,
        before: &dyn Fn(&Path),
    ) -> Desk {
        let dir = std::env::temp_dir().join(format!("points-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        for d in ["bin", "config", "state", "run", "xdg", "wp", "peers"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for (file, text) in wireplumber {
            std::fs::write(dir.join("wp").join(file), text).unwrap();
        }
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../points-core/fixtures/pw-dump.json");
        script(
            &bin.join("wpctl"),
            &format!("echo \"$*\" >> '{}'", dir.join("wpctl.log").display()),
        );
        script(
            &bin.join("pw-metadata"),
            &format!(
                "echo \"pw-metadata $*\" >> '{}'",
                dir.join("wpctl.log").display()
            ),
        );
        coupler(&dir, &[(0, false), (1000, true)], Duration::from_secs(30));
        std::fs::write(dir.join("config/config.toml"), config).unwrap();
        before(&dir);
        if !dir.join("graph.sock").exists() {
            serve_graph_socket(&dir.join("graph.sock"), &fixture, batch);
        }
        let mut c = cmd(&dir);
        if let Ok(addr) = std::fs::read_to_string(dir.join("dbus.addr")) {
            c.env("DBUS_SESSION_BUS_ADDRESS", addr.trim());
        }
        let daemon = c.arg("daemon").spawn().unwrap();
        let d = Desk { dir, daemon };
        // Up, and the graph read.
        d.wait_for(|| {
            cmd(&d.dir)
                .args(["status", "--json"])
                .output()
                .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"live\": true"))
        });
        d
    }

    fn wpctl(&self) -> String {
        std::fs::read_to_string(self.dir.join("wpctl.log")).unwrap_or_default()
    }

    fn run(&self, args: &[&str]) -> String {
        let out = cmd(&self.dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "points {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn wait_for(&self, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out; wpctl saw:\n{}", self.wpctl());
    }
}

fn cmd(dir: &Path) -> Command {
    let mut c = Command::new(BIN);
    let path = format!(
        "{}:{}",
        dir.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    c.env("PATH", path)
        .env("HOME", dir)
        .env("POINTS_CONFIG_DIR", dir.join("config"))
        .env("POINTS_STATE_DIR", dir.join("state"))
        .env("POINTS_RUNTIME_DIR", dir.join("run"))
        .env("XDG_RUNTIME_DIR", dir.join("xdg"))
        .env("POINTS_NO_BOARD", "1")
        .env("POINTS_WIREPLUMBER_DIR", dir.join("wp"))
        .env("POINTS_PEERS_DIR", dir.join("peers"))
        .env("POINTS_GRAPH_SOCKET", dir.join("graph.sock"))
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("PIPEWIRE_REMOTE")
        .env_remove("PIPEWIRE_RUNTIME_DIR")
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .env_remove("SWAYSOCK")
        .env_remove("NIRI_SOCKET")
        .env_remove("ROADBED_SOCKET")
        .env_remove("ROADBED_SHELL_SOCKET")
        .env_remove("WAYLAND_DISPLAY");
    c
}

#[test]
fn the_headset_coming_on_moves_the_output() {
    let d = Desk::new("headset");
    // The base station's sink is node 85 in the fixture.
    d.wait_for(|| d.wpctl().contains("set-default 85"));
    let why = d.run(&["why"]);
    assert!(why.contains("Arctis on"), "{why}");
    let status = d.run(&["status"]);
    assert!(status.contains("Coupler"), "{status}");
}

#[derive(Debug, Clone)]
struct RecordedCard {
    app_name: String,
    icon: String,
    summary: String,
    actions: Vec<String>,
    urgency: Option<u8>,
    category: Option<String>,
}

struct MockNotifications {
    cards: Arc<Mutex<Vec<RecordedCard>>>,
    conn: Arc<Mutex<Option<zbus::Connection>>>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl MockNotifications {
    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        app_name: String,
        _replaces_id: u32,
        app_icon: String,
        summary: String,
        _body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedVariant>,
        _expire_timeout: i32,
    ) -> u32 {
        let urgency = hints
            .get("urgency")
            .and_then(|v| v.downcast_ref::<u8>().ok());
        let category = hints
            .get("category")
            .and_then(|v| v.downcast_ref::<&str>().ok().map(String::from));
        self.cards.lock().unwrap().push(RecordedCard {
            app_name,
            icon: app_icon,
            summary,
            actions,
            urgency,
            category,
        });
        let conn = self.conn.lock().unwrap().clone();
        if let Some(conn) = conn {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                let none: Option<&str> = None;
                let _ = zbus::block_on(conn.emit_signal(
                    none,
                    "/org/freedesktop/Notifications",
                    "org.freedesktop.Notifications",
                    "ActionInvoked",
                    &(7u32, "undo"),
                ));
            });
        }
        7
    }
}

#[test]
fn a_route_change_is_a_card_that_undoes_it() {
    let cards: Arc<Mutex<Vec<RecordedCard>>> = Arc::default();
    let mock_conn: Arc<Mutex<Option<zbus::Connection>>> = Arc::default();
    let bus_holder: Arc<Mutex<Option<PrivateBus>>> = Arc::default();
    let cards_cb = Arc::clone(&cards);
    let mock_conn_cb = Arc::clone(&mock_conn);
    let bus_holder_cb = Arc::clone(&bus_holder);
    let d = Desk::build("card", "", &[], CONFIG, &move |dir| {
        let bus = start_bus(dir);
        let addr = bus.address.clone();
        let mock = MockNotifications {
            cards: Arc::clone(&cards_cb),
            conn: Arc::clone(&mock_conn_cb),
        };
        let conn = zbus::block_on(
            zbus::connection::Builder::address(addr.as_str())
                .name("org.freedesktop.Notifications")
                .serve_at("/org/freedesktop/Notifications", mock)
                .build(),
        )
        .unwrap();
        *mock_conn_cb.lock().unwrap() = Some(conn);
        *bus_holder_cb.lock().unwrap() = Some(bus);
        std::fs::write(dir.join("dbus.addr"), addr).unwrap();
    });
    d.wait_for(|| d.wpctl().contains("set-default 85"));
    d.wait_for(|| d.run(&["why"]).contains("you put it back"));
    d.wait_for(|| d.wpctl().ends_with("set-default 83\n"));
    let seen = cards.lock().unwrap();
    assert!(!seen.is_empty(), "expected at least one Notify call");
    let first = &seen[0];
    assert_eq!(first.app_name, "Points");
    assert_eq!(first.icon, "audio-speakers");
    assert_eq!(first.summary, "Sound on Arctis");
    assert_eq!(first.actions, vec!["undo", "Back to Desk"]);
    assert_eq!(first.urgency, Some(0));
    assert_eq!(first.category.as_deref(), Some("device"));
    drop(seen);
    drop(mock_conn);
    drop(bus_holder);
}

#[test]
fn keys_and_picks_go_through_wpctl() {
    let d = Desk::new("keys");
    // The desk is the default (node 83, at 50%): up 5 lands on 55%.
    let said = d.run(&["vol", "+5"]);
    assert!(said.contains("Desk 55%"), "{said}");
    d.wait_for(|| d.wpctl().contains("set-volume 83 0.5500"));
    // Held keys step from the last value, not the one PipeWire has yet.
    d.run(&["vol", "+5", "--quiet"]);
    d.wait_for(|| d.wpctl().contains("set-volume 83 0.6000"));
    d.run(&["mute"]);
    d.wait_for(|| d.wpctl().contains("set-mute 83 1"));
    d.run(&["vol", "-5", "--input"]);
    d.wait_for(|| d.wpctl().contains("set-volume 73 0.6000"));
    let said = d.run(&["pick", "agents"]);
    assert!(said.contains("Agents"), "{said}");
    d.wait_for(|| d.wpctl().contains("set-default 31"));
    let ls = d.run(&["ls", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&ls).unwrap();
    assert!(
        v["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["label"] == "Desk")
    );
    let err = cmd(&d.dir).args(["pick", "kazoo"]).output().unwrap();
    assert!(!err.status.success());
    assert!(String::from_utf8_lossy(&err.stderr).contains("no output matches"));
}

#[test]
fn workspace_mutes_are_kept() {
    let d = Desk::new("workspaces");
    let said = d.run(&["mute-workspace", "7"]);
    assert!(said.contains("Workspace 7 is muted"), "{said}");
    let state = std::fs::read_to_string(d.dir.join("state/state.json")).unwrap();
    assert!(
        state.contains("\"7\"") && state.contains("\"10\""),
        "{state}"
    );
    let said = d.run(&["mute-workspace", "7"]);
    assert!(said.contains("plays sound again"), "{said}");
    let bar = Command::new("timeout")
        .args(["2", BIN, "bar"])
        .envs(cmd(&d.dir).get_envs().filter_map(|(k, v)| Some((k, v?))))
        .output()
        .unwrap();
    let first = String::from_utf8_lossy(&bar.stdout);
    let line: serde_json::Value = serde_json::from_str(first.lines().next().unwrap()).unwrap();
    assert!(
        line["text"].as_str().unwrap().contains("Desk 50%"),
        "{first}"
    );
}

#[test]
fn one_app_moves_and_is_remembered() {
    let d = Desk::with("move", MPV);
    d.wait_for(|| d.run(&["ls", "--json"]).contains("\"mpv\""));
    let said = d.run(&["move", "mpv", "arctis"]);
    assert!(said.contains("mpv"), "{said}");
    d.wait_for(|| {
        d.wpctl()
            .contains("pw-metadata 901 target.object alsa_output.usb-SteelSeries_Arctis")
    });
    let state = std::fs::read_to_string(d.dir.join("state/state.json")).unwrap();
    assert!(
        state.contains("app_outputs") && state.contains("SteelSeries"),
        "{state}"
    );
    assert!(d.run(&["why"]).contains("you sent it to Arctis"));
    d.run(&["move", "mpv", "default"]);
    d.wait_for(|| d.wpctl().contains("pw-metadata -d 901 target.object"));
    let state = std::fs::read_to_string(d.dir.join("state/state.json")).unwrap();
    assert!(!state.contains("SteelSeries"), "{state}");
    let err = cmd(&d.dir).args(["move", "zoom", "desk"]).output().unwrap();
    assert!(String::from_utf8_lossy(&err.stderr).contains("no app matches"));
}

#[test]
fn a_silent_sink_goes_behind_the_route_in_the_fallback_list() {
    let nodes = "[default-nodes]
default.configured.audio.sink=alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen_S1DJRNH66414D9-00.HiFi__Line1__sink
default.configured.audio.sink.0=agents_mute
";
    let d = Desk::build("fallback", "", &[("default-nodes", nodes)], CONFIG, &|_| {});
    d.wait_for(|| d.run(&["why"]).contains("fallback list"));
    let why = d.run(&["why"]);
    assert!(why.contains("Agents was ahead of Arctis"), "{why}");
    // Through the Arctis (85) and back to the desk (83).
    d.wait_for(|| d.wpctl().contains("set-default 85\nset-default 83"));
}

#[test]
fn a_meeting_on_air_moves_to_the_meeting_devices_and_back() {
    let config = r#"
[device.desk]
name = "Desk"
sink = ["alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen_*HiFi__Line1__sink"]
[device.yeti-out]
name = "Yeti jack"
sink = ["alsa_output.usb-Blue_Microphones_Yeti_X*"]
[route]
output = ["desk"]
[meeting]
output = ["yeti-out"]
timetable = false
"#;
    // Logbook: says a meeting records, then ends it by going away.
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let rx = std::sync::Mutex::new(Some(rx));
    let d = Desk::build("meeting", "", &[], config, &|dir| {
        // PipeWire follows the move to the Yeti's jack, as it would.
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../points-core/fixtures/pw-dump.json");
        let yeti = "alsa_output.usb-Blue_Microphones_Yeti_X_2045SG003DV8_888-000313110306-00.analog-stereo";
        let moved = format!(
            r#"[{{"id": 40, "type": "PipeWire:Interface:Metadata", "props": {{"metadata.name": "default"}},
  "metadata": [{{"subject": 0, "key": "default.audio.sink", "value": {{"name": "{yeti}"}}}},
               {{"subject": 0, "key": "default.configured.audio.sink", "value": {{"name": "{yeti}"}}}}]}}]"#
        );
        let sock_path = dir.join("graph.sock");
        let log_path = dir.join("wpctl.log");
        let initial = std::fs::read(&fixture).unwrap();
        let listener = UnixListener::bind(&sock_path).unwrap();
        std::thread::spawn(move || {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            if s.write_all(&initial).is_err() || s.flush().is_err() {
                return;
            }
            let end = Instant::now() + Duration::from_secs(10);
            while Instant::now() < end {
                if std::fs::read_to_string(&log_path)
                    .unwrap_or_default()
                    .contains("set-default 72")
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = s.write_all(moved.as_bytes());
            let _ = s.flush();
            let mut buf = [0u8; 16];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
        });
        let sock = dir.join("peers/logbook.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let rx = rx.lock().unwrap().take().unwrap();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let (mut s, _) = listener.accept().unwrap();
            let mut first = String::new();
            std::io::BufReader::new(s.try_clone().unwrap())
                .read_line(&mut first)
                .unwrap();
            assert!(first.contains("subscribe"), "{first}");
            s.write_all(b"{\"text\":\"00:01\",\"class\":[\"recording\",\"meeting\"]}\n")
                .unwrap();
            let _ = rx.recv();
            drop(s);
            let _ = std::fs::remove_file(&sock);
        });
    });
    // The Yeti's headphone jack is node 72, the desk 83. Wait until the
    // daemon sees PipeWire follow the move before ending the meeting.
    d.wait_for(|| d.wpctl().contains("set-default 72"));
    d.wait_for(|| {
        d.run(&["status", "--json"])
            .contains("\"output\": \"Yeti jack\"")
    });
    assert!(d.run(&["why"]).contains("a meeting is on air"));
    tx.send(()).unwrap();
    d.wait_for(|| d.run(&["why"]).contains("the meeting is over"));
    d.wait_for(|| d.wpctl().ends_with("set-default 83\n"));
}

#[test]
fn a_meeting_soon_with_its_device_off_turns_the_lamp_amber() {
    let config = r#"
[device.desk]
name = "Desk"
sink = ["alsa_output.usb-Focusrite_Scarlett_Solo_4th_Gen_*HiFi__Line1__sink"]
[device.tv]
name = "TV"
sink = ["alsa_output.nothing-here*"]
[route]
output = ["desk"]
[meeting]
output = ["tv"]
logbook = false
"#;
    let d = Desk::build("preflight", "", &[], config, &|dir| {
        // Timetable: says soon, and its snapshot has a meeting with a link.
        let listener =
            std::os::unix::net::UnixListener::bind(dir.join("peers/timetable.sock")).unwrap();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let mut held = vec![];
            for s in listener.incoming() {
                let mut s = s.unwrap();
                let mut first = String::new();
                std::io::BufReader::new(s.try_clone().unwrap())
                    .read_line(&mut first)
                    .unwrap();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                if first.contains("subscribe") {
                    s.write_all(
                        b"{\"text\":\"Standup in 7m\",\"alt\":\"soon\",\"class\":[\"soon\"]}\n",
                    )
                    .unwrap();
                    held.push(s);
                } else {
                    let reply = format!(
                        r#"{{"ok":true,"snapshot":{{"now":{now}.0,"events":[{{"uid":"s","title":"Standup","start":{},"end":{},"link":"https://zoom.us/j/1"}}]}}}}"#,
                        now + 420,
                        now + 1320
                    );
                    s.write_all(reply.as_bytes()).unwrap();
                    s.write_all(b"\n").unwrap();
                }
            }
        });
    });
    d.wait_for(|| d.run(&["status", "--json"]).contains("\"amber\""));
    let status = d.run(&["status", "--json"]);
    assert!(
        status.contains("Standup at") && status.contains("TV is off"),
        "{status}"
    );
}

#[test]
fn stream_rules_route_on_arrival_and_rules_test_replays() {
    let config = format!("{CONFIG}\n[[rule]]\napp = \"mpv\"\nto = \"arctis\"\n");
    let d = Desk::build("rules", MPV, &[], &config, &|_| {});
    d.wait_for(|| {
        d.wpctl()
            .contains("pw-metadata 901 target.object alsa_output.usb-SteelSeries_Arctis")
    });
    let replay = d.run(&["rules", "test"]);
    assert!(
        replay.contains("Playing now:") && replay.contains("rule 1: to Arctis"),
        "{replay}"
    );
}

#[test]
fn muted_lists_wireplumber_stored_mutes() {
    let props = "[stream-properties]\nOutput/Audio:application.name:Detour\\s33={\"mute\":true}\n";
    let d = Desk::build(
        "muted",
        "",
        &[("stream-properties", props)],
        CONFIG,
        &|_| {},
    );
    d.wait_for(|| d.run(&["muted"]).contains("Detour 33"));
    let json = d.run(&["muted", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .any(|m| m["app"] == "Detour 33"),
        "{json}"
    );
}

#[test]
fn probe_plays_non_silent_outputs_and_refuses_silent() {
    let d = Desk::build("probe", "", &[], CONFIG, &|_| {});
    let probe_log = d.dir.join("probe.log");
    let out = cmd(&d.dir)
        .env("POINTS_PROBE_LOG", &probe_log)
        .args(["probe"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "points probe: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let log = std::fs::read_to_string(&probe_log).unwrap_or_default();
    assert!(
        log.contains("alsa_output.usb-Focusrite_Scarlett_Solo"),
        "stdout:\n{stdout}\nlog:\n{log}"
    );
    assert!(!log.contains("agents_mute"), "{log}");
    assert!(!log.contains("SteelSeries"), "{log}");
    let err = cmd(&d.dir)
        .env("POINTS_PROBE_LOG", &probe_log)
        .args(["probe", "agents"])
        .output()
        .unwrap();
    assert!(!err.status.success());
    assert!(
        String::from_utf8_lossy(&err.stderr).contains("is silent"),
        "{}",
        String::from_utf8_lossy(&err.stderr)
    );
}

#[test]
fn music_ducks_under_a_voice_stream() {
    let batch = r#"[
 {"id": 910, "type": "PipeWire:Interface:Node", "info": {"state": "running",
   "props": {"media.class": "Stream/Output/Audio", "application.name": "Spotify", "node.name": "spotify", "media.role": "Music"},
   "params": {"Props": [{"mute": false, "channelVolumes": [0.512, 0.512]}]}}},
 {"id": 911, "type": "PipeWire:Interface:Node", "info": {"state": "running",
   "props": {"media.class": "Stream/Output/Audio", "application.name": "Discord", "node.name": "discord", "media.role": "Communication"},
   "params": {"Props": [{"mute": false, "channelVolumes": [1.0, 1.0]}]}}},
 {"id": 912, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 910, "input-node-id": 83}},
 {"id": 913, "type": "PipeWire:Interface:Link", "info": {"output-node-id": 911, "input-node-id": 83}}
]"#;
    let d = Desk::with("duck", batch);
    d.wait_for(|| d.wpctl().contains("set-volume 910 0.2400"));
    let state = std::fs::read_to_string(d.dir.join("state/state.json")).unwrap();
    assert!(
        state.contains("ducked_apps") && state.contains("Spotify"),
        "{state}"
    );
}

/// `wpctl` that writes what it was asked, and fails on `what`.
fn failing_wpctl(dir: &Path, what: &str) {
    script(
        &dir.join("bin/wpctl"),
        &format!(
            "echo \"$*\" >> '{}'\ncase \"$1\" in {what}) echo 'no such node' >&2; exit 1 ;; esac",
            dir.join("wpctl.log").display()
        ),
    );
}

#[test]
fn a_mute_or_pick_that_failed_is_not_said_to_be_done() {
    let d = Desk::build("fails", "", &[], CONFIG, &|dir| {
        failing_wpctl(dir, "set-mute|set-default")
    });
    let mic = cmd(&d.dir)
        .args(["mute", "on", "--input"])
        .output()
        .unwrap();
    assert!(!mic.status.success());
    let err = String::from_utf8_lossy(&mic.stderr);
    assert!(err.contains("could not mute"), "{err}");
    assert!(!d.run(&["why"]).contains("you muted it"));
    let pick = cmd(&d.dir).args(["pick", "agents"]).output().unwrap();
    assert!(!pick.status.success());
    assert!(d.run(&["why"]).contains("could not switch"));
}

#[test]
fn a_dead_coupler_is_not_believed() {
    let config = CONFIG.replace("fallback = \"\"", "fallback = \"headsetcontrol\"");
    let d = Desk::build("dead-coupler", "", &[], &config, &|dir| {
        script(
            &dir.join("bin/headsetcontrol"),
            r#"echo '{"devices":[{"status":"success","battery":{"status":"BATTERY_UNAVAILABLE","level":-1}}]}'"#,
        );
        coupler(dir, &[(0, false), (300, true)], Duration::from_millis(1500));
    });
    d.wait_for(|| d.run(&["status", "--json"]).contains("\"coupler\""));
    d.wait_for(|| d.run(&["status", "--json"]).contains("\"fallback\""));
}

#[test]
fn a_bar_that_comes_back_hears_the_next_change() {
    use std::io::{BufRead, BufReader, Write};
    // No headset: only the volume changes here.
    let config = CONFIG.replace("present = \"headset\"\n", "");
    let d = Desk::build("bars", "", &[], &config, &|_| {});
    let bar = || {
        let mut s = std::os::unix::net::UnixStream::connect(d.dir.join("run/points.sock")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(b"{\"cmd\":\"subscribe\",\"kind\":\"bar\"}\n")
            .unwrap();
        let mut r = BufReader::new(s);
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        (r, l)
    };
    let (first, line) = bar();
    assert!(line.contains("Desk"), "{line}");
    drop(first);
    // With no bar listening a workspace is muted, and one comes back.
    d.run(&["mute-workspace", "7"]);
    let (mut again, line) = bar();
    assert!(line.contains("\"7\""), "{line}");
    d.run(&["mute-workspace", "7"]);
    let mut next = String::new();
    again.read_line(&mut next).unwrap();
    assert!(!next.is_empty() && !next.contains("\"7\""), "{next}");
}

#[test]
fn a_config_error_is_amber() {
    let d = Desk::build("broken", "", &[], "[device\n", &|_| {});
    d.wait_for(|| {
        let s = d.run(&["status", "--json"]);
        s.contains("\"amber\"") && s.contains("nothing is routed")
    });
}

fn encode_sway_frame(kind: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(b"i3-ipc");
    frame.extend_from_slice(&len.to_ne_bytes());
    frame.extend_from_slice(&kind.to_ne_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn read_sway_frame(r: &mut impl std::io::Read) -> Option<(u32, Vec<u8>)> {
    let mut head = [0u8; 14];
    let n = r.read(&mut head[..1]).ok()?;
    if n == 0 {
        return None;
    }
    r.read_exact(&mut head[1..]).ok()?;
    assert_eq!(&head[..6], b"i3-ipc");
    let len = u32::from_ne_bytes([head[6], head[7], head[8], head[9]]);
    let kind = u32::from_ne_bytes([head[10], head[11], head[12], head[13]]);
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).ok()?;
    Some((kind, body))
}

#[test]
fn sway_workspace_mute_reacts_to_events() {
    use std::io::Write;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};

    let pid = std::process::id();
    let batch = format!(
        r#"[
 {{"id": 900, "type": "PipeWire:Interface:Client", "info": {{"props": {{"pipewire.sec.pid": {pid}}}}}}},
 {{"id": 901, "type": "PipeWire:Interface:Node", "info": {{"state": "running",
   "props": {{"media.class": "Stream/Output/Audio", "application.name": "mpv", "node.name": "mpv", "client.id": 900}},
   "params": {{"Props": [{{"mute": false, "channelVolumes": [0.125, 0.125]}}]}}}}}},
 {{"id": 902, "type": "PipeWire:Interface:Link", "info": {{"output-node-id": 901, "input-node-id": 83}}}}
]"#
    );

    let ws_num = Arc::new(AtomicI64::new(2));
    let sub_stream: Arc<Mutex<Option<std::os::unix::net::UnixStream>>> = Arc::new(Mutex::new(None));
    let dir = std::env::temp_dir().join(format!("points-e2e-sway-ws-{pid}"));
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("bin");
    for d in ["bin", "config", "state", "run", "xdg", "wp", "peers"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../points-core/fixtures/pw-dump.json");
    serve_graph_socket(&dir.join("graph.sock"), &fixture, &batch);
    script(
        &bin.join("wpctl"),
        &format!("echo \"$*\" >> '{}'", dir.join("wpctl.log").display()),
    );
    script(
        &bin.join("pw-metadata"),
        &format!(
            "echo \"pw-metadata $*\" >> '{}'",
            dir.join("wpctl.log").display()
        ),
    );
    coupler(&dir, &[(0, false)], Duration::from_secs(30));
    std::fs::write(dir.join("config/config.toml"), CONFIG).unwrap();

    let sock = dir.join("sway.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let ws_srv = ws_num.clone();
    let sub_srv = sub_stream.clone();
    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut s) = incoming else { break };
            let ws_conn = ws_srv.clone();
            let sub_conn = sub_srv.clone();
            std::thread::spawn(move || {
                while let Some((kind, payload)) = read_sway_frame(&mut s) {
                    match kind {
                        // GET_WORKSPACES
                        1 => {
                            let reply = r#"[{"num":10,"name":"10","output":"eDP-1","focused":true,"visible":true,"urgent":false,"rect":{"x":0,"y":0,"width":1920,"height":1080}}]"#;
                            if s.write_all(&encode_sway_frame(1, reply.as_bytes()))
                                .is_err()
                            {
                                break;
                            }
                        }
                        // SUBSCRIBE
                        2 => {
                            assert_eq!(payload, br#"["window","workspace"]"#);
                            if s.write_all(&encode_sway_frame(2, br#"{"success":true}"#))
                                .is_err()
                            {
                                break;
                            }
                            let _ = s.flush();
                            *sub_conn.lock().unwrap() = Some(s);
                            return;
                        }
                        // GET_TREE
                        4 => {
                            let ws = ws_conn.load(Ordering::SeqCst);
                            let reply = format!(
                                r#"{{"id":1,"type":"root","nodes":[{{"id":2,"type":"output","name":"eDP-1","nodes":[{{"id":3,"type":"workspace","num":{ws},"name":"{ws}","visible":true,"nodes":[{{"id":42,"type":"con","name":"mpv","app_id":"mpv","pid":{pid},"focused":true,"rect":{{"x":0,"y":0,"width":800,"height":600}},"nodes":[],"floating_nodes":[]}}],"floating_nodes":[]}}],"floating_nodes":[]}}],"floating_nodes":[]}}"#
                            );
                            if s.write_all(&encode_sway_frame(4, reply.as_bytes()))
                                .is_err()
                            {
                                break;
                            }
                        }
                        _ => break,
                    }
                    let _ = s.flush();
                }
            });
        }
    });

    let mut sway_cmd = cmd(&dir);
    sway_cmd.env("SWAYSOCK", &sock);
    let daemon = sway_cmd.arg("daemon").spawn().unwrap();
    let d = Desk { dir, daemon };
    let sway_run = |args: &[&str]| {
        let mut c = cmd(&d.dir);
        c.env("SWAYSOCK", &sock);
        let out = c.args(args).output().unwrap();
        assert!(
            out.status.success(),
            "points {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    d.wait_for(|| {
        let mut c = cmd(&d.dir);
        c.env("SWAYSOCK", &sock);
        c.args(["status", "--json"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("\"live\": true"))
    });
    d.wait_for(|| {
        let ls = sway_run(&["ls", "--json"]);
        ls.contains("\"mpv\"") && ls.contains("\"workspace\": \"2\"")
    });
    d.wait_for(|| sub_stream.lock().unwrap().is_some());

    // Move window to muted workspace 10 and push a Sway window event.
    ws_num.store(10, Ordering::SeqCst);
    {
        let mut guard = sub_stream.lock().unwrap();
        let s = guard.as_mut().unwrap();
        s.write_all(&encode_sway_frame(0x8000_0003, br#"{"change":"move"}"#))
            .unwrap();
        s.flush().unwrap();
    }
    d.wait_for(|| {
        d.wpctl()
            .contains("pw-metadata 901 target.object agents_mute")
    });

    // Move window back to workspace 2 and push another Sway window event.
    ws_num.store(2, Ordering::SeqCst);
    {
        let mut guard = sub_stream.lock().unwrap();
        let s = guard.as_mut().unwrap();
        s.write_all(&encode_sway_frame(0x8000_0003, br#"{"change":"move"}"#))
            .unwrap();
        s.flush().unwrap();
    }
    d.wait_for(|| d.wpctl().contains("pw-metadata -d 901 target.object"));

    // `mute-workspace` with no argument resolves the focused Sway workspace (10).
    let said = sway_run(&["mute-workspace"]);
    assert!(said.contains("Workspace 10 plays sound again"), "{said}");
}

#[test]
fn windowless_stream_in_muted_cgroup_is_held_and_listenable() {
    let pid = std::process::id();
    let cgroup_pat = std::fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|text| {
            text.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(|l| l.splitn(3, ':').nth(2).unwrap_or(l).to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "*".into());
    let cfg = format!("{CONFIG}\n[workspaces]\nmuted_cgroups = [\"{cgroup_pat}\"]\n");
    let batch = format!(
        r#"[
 {{"id": 900, "type": "PipeWire:Interface:Client", "info": {{"props": {{"pipewire.sec.pid": {pid}}}}}}},
 {{"id": 901, "type": "PipeWire:Interface:Node", "info": {{"state": "running",
   "props": {{"media.class": "Stream/Output/Audio", "application.name": "mpv", "node.name": "mpv", "client.id": 900}},
   "params": {{"Props": [{{"mute": false, "channelVolumes": [0.125, 0.125]}}]}}}}}},
 {{"id": 902, "type": "PipeWire:Interface:Link", "info": {{"output-node-id": 901, "input-node-id": 83}}}}
]"#
    );
    let d = Desk::build("cgroup", &batch, &[], &cfg, &|_| {});
    d.wait_for(|| {
        d.wpctl()
            .contains("pw-metadata 901 target.object agents_mute")
    });
    let ls = d.run(&["ls", "--json"]);
    assert!(
        ls.contains("\"mpv\"") && ls.contains("\"held\": true"),
        "{ls}"
    );
    let status = d.run(&["status", "--json"]);
    assert!(
        status.contains("\"level\": \"quiet\"") && !status.contains("\"level\": \"amber\""),
        "{status}"
    );
    let _ = d.run(&["listen", "on"]);
    d.wait_for(|| d.wpctl().contains("pw-metadata -d 901 target.object"));
    let _ = d.run(&["listen", "off"]);
    d.wait_for(|| {
        d.wpctl()
            .matches("pw-metadata 901 target.object agents_mute")
            .count()
            >= 2
    });
}

#[test]
fn hardware_controls_and_idempotent_workspace_mute() {
    let d = Desk::build("hardware", "", &[], CONFIG, &|dir| {
        let c5 = dir.join("sysfs/card5/device");
        let c4 = dir.join("sysfs/card4/device");
        std::fs::create_dir_all(&c5).unwrap();
        std::fs::create_dir_all(&c4).unwrap();
        std::fs::write(c5.join("usbid"), "1235:8218\n").unwrap();
        std::fs::write(dir.join("sysfs/card5/id"), "ScarlettSolo\n").unwrap();
        std::fs::write(c4.join("usbid"), "046d:0aaf\n").unwrap();
        std::fs::write(dir.join("sysfs/card4/id"), "YetiX\n").unwrap();
        let sc_state = dir.join("sc.txt");
        let yt_state = dir.join("yt.txt");
        std::fs::write(
            &sc_state,
            "numid=4,iface=CARD,name='Firmware Version'\n  ; type=INTEGER,access=r-------,values=1,min=0,max=0,step=0\n  : values=2417\nnumid=7,iface=MIXER,name='Line In 2 Air Capture Enum'\n  ; type=ENUMERATED,access=rw------,values=1,items=3\n  ; Item #0 'Off'\n  ; Item #1 'Presence'\n  ; Item #2 'Presence + Drive'\n  : values=0\nnumid=8,iface=MIXER,name='Line In 2 Phantom Power Capture Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=off\nnumid=48,iface=MIXER,name='Direct Monitor Playback Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=off\n",
        )
        .unwrap();
        std::fs::write(
            &yt_state,
            "numid=5,iface=MIXER,name='Mic Capture Switch'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=on\nnumid=6,iface=MIXER,name='Mic Capture Volume'\n  ; type=INTEGER,access=rw---R--,values=1,min=0,max=21,step=0\n  : values=9\n  | dBminmax-min=0.00dB,max=21.00dB\n",
        )
        .unwrap();
        script(
            &dir.join("bin/amixer"),
            &format!(
                r#"if [ "$2" = "5" ] && [ "$3" = "contents" ]; then
  cat '{sc}'
elif [ "$2" = "4" ] && [ "$3" = "contents" ]; then
  cat '{yt}'
elif [ "$3" = "cset" ]; then
  echo "$*" >> '{log}'
  case "$4" in
    *"Phantom Power"*)
      sed -i "/Phantom Power/,/: values=/s/: values=.*/: values=$5/" '{sc}'
      ;;
    *"Air Capture Enum"*)
      idx=0; [ "$5" = "Presence" ] && idx=1; [ "$5" = "Presence + Drive" ] && idx=2
      sed -i "/Air Capture Enum/,/: values=/s/: values=.*/: values=$idx/" '{sc}'
      ;;
    *"Direct Monitor"*)
      sed -i "/Direct Monitor/,/: values=/s/: values=.*/: values=$5/" '{sc}'
      ;;
    *"Mic Capture Switch"*)
      sed -i "/Mic Capture Switch/,/: values=/s/: values=.*/: values=$5/" '{yt}'
      ;;
    *"Mic Capture Volume"*)
      sed -i "/Mic Capture Volume/,/: values=/s/: values=.*/: values=$5/" '{yt}'
      ;;
  esac
fi"#,
                sc = sc_state.display(),
                yt = yt_state.display(),
                log = dir.join("amixer.log").display()
            ),
        );
    });
    // Restart daemon with POINTS_SOUND_SYSFS pointing at our fake sysfs tree.
    let mut d = d;
    let _ = d.daemon.kill();
    let _ = d.daemon.wait();
    let mut c = cmd(&d.dir);
    c.env("POINTS_SOUND_SYSFS", d.dir.join("sysfs"));
    d.daemon = c.arg("daemon").spawn().unwrap();
    let hw_run = |args: &[&str]| {
        let mut c = cmd(&d.dir);
        c.env("POINTS_SOUND_SYSFS", d.dir.join("sysfs"));
        let out = c.args(args).output().unwrap();
        assert!(
            out.status.success(),
            "points {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    d.wait_for(|| hw_run(&["hw", "--json"]).contains("2417"));
    let out = hw_run(&["hw", "scarlett", "phantom", "on"]);
    assert!(out.contains("48V on"), "{out}");
    let out = hw_run(&["hw", "scarlett", "air", "presence"]);
    assert!(out.contains("Air Presence"), "{out}");
    let out = hw_run(&["hw", "scarlett", "monitor", "on"]);
    assert!(out.contains("Direct Monitor on"), "{out}");
    let out = hw_run(&["hw", "yeti", "mute", "on"]);
    assert!(out.contains("Yeti X muted"), "{out}");
    let out = hw_run(&["hw", "yeti", "gain", "14db"]);
    assert!(out.contains("Yeti X gain"), "{out}");
    let json = hw_run(&["hw", "--json"]);
    assert!(json.contains("\"phantom_48v\": true"), "{json}");
    assert!(json.contains("\"air\": \"Presence\""), "{json}");
    assert!(json.contains("\"direct_monitor\": true"), "{json}");
    assert!(json.contains("\"muted\": true"), "{json}");
    assert!(json.contains("\"gain\": 14"), "{json}");

    // Idempotent mute-workspace 10 on -> stays muted; off -> unmuted.
    let m1 = hw_run(&["mute-workspace", "10", "on"]);
    let m2 = hw_run(&["mute-workspace", "10", "on"]);
    assert!(
        m1.contains("is muted") && m2.contains("is muted"),
        "{m1} / {m2}"
    );
    let m3 = hw_run(&["mute-workspace", "10", "off"]);
    assert!(m3.contains("plays sound again"), "{m3}");
}
