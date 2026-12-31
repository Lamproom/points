//! Muted workspaces: every app whose windows all sit on a muted workspace
//! (10 by default, where agents launch games) is held: sent to a silent
//! device (the Agents sink) when the config has one, else muted. It plays
//! again when a window moves to another workspace, and while you hold to
//! listen (`points listen`, or the drawer's button on its row).
//!
//! A stream belongs to a window when the stream's process owns the window,
//! or an ancestor running the same executable does (Chrome plays audio from
//! a child of the process that owns its windows). A stream with no window
//! yet is left alone until its window maps.
//!
//! Sending a stream to the silent sink leaves nothing behind: WirePlumber
//! does not remember a target set through metadata. Muting does: it gives
//! the app's next stream the same mute, so a game that quit muted here
//! would open muted anywhere next time. The [`Ledger`] records the apps
//! Points muted, and Points unmutes them when they show up anywhere they
//! are not held. It never touches a mute you set yourself.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The workspace keys (id and name) of each window, by the pid that owns
/// it.
pub type Windows = BTreeMap<u32, Vec<BTreeSet<String>>>;

/// Reads Hyprland's `j/clients`.
pub fn parse_clients(json: &str) -> Option<Windows> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut out = Windows::new();
    for c in v.as_array()? {
        let Some(pid) = c
            .get("pid")
            .and_then(|p| p.as_u64())
            .and_then(|p| u32::try_from(p).ok())
        else {
            continue;
        };
        let ws = c.get("workspace").cloned().unwrap_or_default();
        let mut keys = BTreeSet::new();
        if let Some(id) = ws.get("id").and_then(|i| i.as_i64()) {
            keys.insert(id.to_string());
        }
        if let Some(name) = ws.get("name").and_then(|n| n.as_str()) {
            keys.insert(name.to_string());
        }
        out.entry(pid).or_default().push(keys);
    }
    Some(out)
}

/// Pre-resolved window ownership per stream PID for one pass.
pub type Owners = BTreeMap<u32, Option<Vec<BTreeSet<String>>>>;

/// The workspace label for pre-resolved owner windows: the first window's
/// numeric id when positive, else its first key.
pub fn workspace_from(spots: &[BTreeSet<String>]) -> Option<String> {
    let keys = spots.first()?;
    keys.iter()
        .find(|k| k.parse::<i64>().is_ok_and(|n| n > 0))
        .or_else(|| keys.iter().next())
        .cloned()
}

/// The workspace keys of every window on each workspace a process has,
/// for the drawer: the first window's id.
pub fn workspace_of(windows: &Windows, pid: u32, procs: &dyn Procs) -> Option<String> {
    workspace_from(owner(pid, windows, procs)?)
}

/// Resolves owning windows for each unique PID once, caching `/proc` reads
/// across streams that share a process or ancestor.
pub fn owners(pids: impl IntoIterator<Item = u32>, windows: &Windows, procs: &dyn Procs) -> Owners {
    if windows.is_empty() {
        return Owners::new();
    }
    let cache = ProcCache {
        inner: procs,
        exe: std::cell::RefCell::new(BTreeMap::new()),
        parent: std::cell::RefCell::new(BTreeMap::new()),
    };
    let mut out = Owners::new();
    for pid in pids {
        out.entry(pid)
            .or_insert_with(|| owner(pid, windows, &cache).cloned());
    }
    out
}

struct ProcCache<'a> {
    inner: &'a dyn Procs,
    exe: std::cell::RefCell<BTreeMap<u32, Option<String>>>,
    parent: std::cell::RefCell<BTreeMap<u32, Option<u32>>>,
}

impl Procs for ProcCache<'_> {
    fn exe(&self, pid: u32) -> Option<String> {
        if let Some(v) = self.exe.borrow().get(&pid) {
            return v.clone();
        }
        let v = self.inner.exe(pid);
        self.exe.borrow_mut().insert(pid, v.clone());
        v
    }

    fn parent(&self, pid: u32) -> Option<u32> {
        if let Some(v) = self.parent.borrow().get(&pid) {
            return *v;
        }
        let v = self.inner.parent(pid);
        self.parent.borrow_mut().insert(pid, v);
        v
    }
}

/// What the process table says about a pid.
pub trait Procs {
    fn exe(&self, pid: u32) -> Option<String>;
    fn parent(&self, pid: u32) -> Option<u32>;
    fn cgroup(&self, _pid: u32) -> Option<String> {
        None
    }
    fn cmdline(&self, _pid: u32) -> Option<Vec<String>> {
        None
    }
}

/// The real `/proc`.
pub struct Proc;

impl Procs for Proc {
    fn exe(&self, pid: u32) -> Option<String> {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn parent(&self, pid: u32) -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    fn cgroup(&self, pid: u32) -> Option<String> {
        std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
    }

    fn cmdline(&self, pid: u32) -> Option<Vec<String>> {
        let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let args = bytes
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).into_owned())
            .collect();
        Some(args)
    }
}

/// Whether `pid` sits inside a cgroup matching any glob in `patterns`.
pub fn in_muted_cgroup(pid: u32, patterns: &[String], procs: &dyn Procs) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let Some(cgroup) = procs.cgroup(pid) else {
        return false;
    };
    for line in cgroup.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let path = line.splitn(3, ':').nth(2).unwrap_or(line);
        if patterns.iter().any(|p| crate::config::glob(p, path)) {
            return true;
        }
    }
    false
}

/// Whether `pid` or an ancestor was launched through `xvfb-run`.
pub fn under_xvfb(pid: u32, procs: &dyn Procs) -> bool {
    fn base(s: &str) -> &str {
        s.rsplit('/').next().unwrap_or(s)
    }
    let mut cur = pid;
    let mut hops = 0;
    while cur > 1 && hops < 64 {
        if let Some(argv) = procs.cmdline(cur)
            && let Some(first) = argv.first()
        {
            let bin = base(first);
            let is_shell = matches!(bin, "sh" | "bash" | "dash" | "ash");
            if bin == "xvfb-run" || (is_shell && argv.get(1).is_some_and(|a| base(a) == "xvfb-run"))
            {
                return true;
            }
        }
        let Some(parent) = procs.parent(cur) else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent;
        hops += 1;
    }
    false
}

/// The windows that own a stream from `pid`.
pub fn owner<'w>(
    pid: u32,
    windows: &'w Windows,
    procs: &dyn Procs,
) -> Option<&'w Vec<BTreeSet<String>>> {
    let exe = procs.exe(pid);
    let mut pid = pid;
    let mut hops = 0;
    while pid > 1 && hops < 64 {
        if let Some(w) = windows.get(&pid) {
            return Some(w);
        }
        pid = procs.parent(pid)?;
        if exe.is_none() || procs.exe(pid) != exe {
            return None;
        }
        hops += 1;
    }
    None
}

/// The streams Points holds, and the apps whose stored mute is its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(skip)]
    pub ours: BTreeSet<u32>,
    pub apps: BTreeSet<String>,
}

/// How a muted workspace holds its apps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    /// `wpctl set-mute`, which WirePlumber remembers for the app.
    Mute,
    /// Sent to this silent sink (its `node.name`), which nothing remembers.
    Send(String),
}

/// A non-workspace rule that holds a stream even without a compositor window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForcedHold {
    Cgroup,
    Xvfb,
}

/// Why Points holds a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldReason {
    Workspace,
    Cgroup,
    Xvfb,
}

impl From<ForcedHold> for HoldReason {
    fn from(value: ForcedHold) -> Self {
        match value {
            ForcedHold::Cgroup => HoldReason::Cgroup,
            ForcedHold::Xvfb => HoldReason::Xvfb,
        }
    }
}

impl HoldReason {
    pub fn as_reason_str(self) -> &'static str {
        match self {
            HoldReason::Workspace => "on a muted workspace",
            HoldReason::Cgroup => "in a muted cgroup",
            HoldReason::Xvfb => "under Xvfb",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stream {
    pub id: u32,
    pub app: String,
    pub pid: Option<u32>,
    pub muted: bool,
    /// The `node.name` of the device it plays on.
    pub target: Option<String>,
    /// Held by a non-workspace rule (muted cgroup or `xvfb-run`).
    pub forced: Option<ForcedHold>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Mute {
        id: u32,
        app: String,
        why: HoldReason,
    },
    Unmute {
        id: u32,
        app: String,
    },
    /// To the silent sink.
    Send {
        id: u32,
        app: String,
        to: String,
        why: HoldReason,
    },
    /// Back to the default.
    Return {
        id: u32,
        app: String,
    },
}

/// What to hold and let go now. Changes the ledger as it goes. A stream in
/// `listening` plays as if its workspace were not muted.
pub fn reconcile(
    streams: &[Stream],
    windows: &Windows,
    muted: &BTreeSet<String>,
    hold: &Hold,
    listening: &BTreeSet<u32>,
    ledger: &mut Ledger,
    procs: &dyn Procs,
) -> Vec<Act> {
    let map = owners(streams.iter().filter_map(|s| s.pid), windows, procs);
    reconcile_with(streams, &map, muted, hold, listening, ledger)
}

/// Like [`reconcile`], reusing a pre-resolved [`Owners`] map.
pub fn reconcile_with(
    streams: &[Stream],
    owners: &Owners,
    muted: &BTreeSet<String>,
    hold: &Hold,
    listening: &BTreeSet<u32>,
    ledger: &mut Ledger,
) -> Vec<Act> {
    let live: BTreeSet<u32> = streams.iter().map(|s| s.id).collect();
    ledger.ours.retain(|id| live.contains(id));
    let mut acts = vec![];
    for s in streams {
        let spots = s
            .pid
            .and_then(|pid| owners.get(&pid))
            .and_then(Option::as_deref);
        if spots.is_none() && s.forced.is_none() && !ledger.ours.contains(&s.id) {
            continue;
        }
        // A process with windows on several workspaces is held only when
        // every one of them is muted.
        let ws_wants = spots.is_some_and(|spots| {
            !spots.is_empty()
                && spots
                    .iter()
                    .all(|keys| keys.iter().any(|k| muted.contains(k)))
        });
        let reason = if ws_wants {
            Some(HoldReason::Workspace)
        } else {
            s.forced.map(HoldReason::from)
        };
        let why = reason.filter(|_| !listening.contains(&s.id));
        let (id, app) = (s.id, s.app.clone());
        // A mute of ours (this run, or stored by WirePlumber from an
        // earlier one) is lifted wherever the app plays, unless muting is
        // how it is held here.
        let ours_muted = s.muted && (ledger.ours.contains(&id) || ledger.apps.contains(&s.app));
        match (hold, why) {
            (Hold::Mute, Some(why)) => {
                ledger.ours.insert(id);
                if !s.muted {
                    ledger.apps.insert(app.clone());
                    acts.push(Act::Mute { id, app, why });
                }
            }
            (Hold::Mute, None) => {
                if ours_muted {
                    ledger.ours.remove(&id);
                    ledger.apps.remove(&s.app);
                    acts.push(Act::Unmute { id, app });
                }
            }
            (Hold::Send(sink), maybe_why) => {
                if ours_muted {
                    ledger.apps.remove(&s.app);
                    acts.push(Act::Unmute {
                        id,
                        app: app.clone(),
                    });
                }
                if let Some(why) = maybe_why {
                    ledger.ours.insert(id);
                    if s.target.as_deref() != Some(sink.as_str()) {
                        acts.push(Act::Send {
                            id,
                            app,
                            to: sink.clone(),
                            why,
                        });
                    }
                } else if ledger.ours.remove(&id) && s.target.as_deref() == Some(sink.as_str()) {
                    acts.push(Act::Return { id, app });
                }
            }
        }
    }
    acts
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(BTreeMap<u32, (&'static str, u32)>);

    impl Procs for Fake {
        fn exe(&self, pid: u32) -> Option<String> {
            self.0.get(&pid).map(|(e, _)| e.to_string())
        }
        fn parent(&self, pid: u32) -> Option<u32> {
            self.0.get(&pid).map(|(_, p)| *p)
        }
    }

    fn procs() -> Fake {
        // Chrome's audio child (301) under its browser (300); a game (400)
        // started by a shell (399).
        Fake(
            [
                (300, ("/opt/chrome", 1)),
                (301, ("/opt/chrome", 300)),
                (399, ("/bin/bash", 1)),
                (400, ("/game", 399)),
                (500, ("/other", 1)),
            ]
            .into(),
        )
    }

    fn ws(keys: &[&str]) -> BTreeSet<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    fn stream(id: u32, app: &str, pid: u32, muted: bool) -> Stream {
        Stream {
            id,
            app: app.into(),
            pid: Some(pid),
            muted,
            target: Some("desk".into()),
            forced: None,
        }
    }

    fn none() -> BTreeSet<u32> {
        BTreeSet::new()
    }

    #[test]
    fn clients_from_hyprland() {
        let w = parse_clients(
            r#"[{"pid": 400, "workspace": {"id": 10, "name": "10"}},
                {"pid": 300, "workspace": {"id": -98, "name": "special:magic"}}]"#,
        )
        .unwrap();
        assert_eq!(w[&400], vec![ws(&["10"])]);
        assert_eq!(w[&300], vec![ws(&["-98", "special:magic"])]);
        assert_eq!(workspace_of(&w, 400, &procs()).as_deref(), Some("10"));
        assert_eq!(workspace_of(&w, 300, &procs()).as_deref(), Some("-98"));
    }

    #[test]
    fn mutes_on_ten_and_lets_go_elsewhere() {
        let p = procs();
        let muted = ws(&["10"]);
        let mut ledger = Ledger::default();
        let mut windows: Windows = [(400, vec![ws(&["10"])]), (300, vec![ws(&["2"])])].into();
        let streams = vec![
            stream(7, "Game", 400, false),
            stream(8, "Chrome", 301, false),
        ];
        let acts = reconcile(
            &streams,
            &windows,
            &muted,
            &Hold::Mute,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Mute {
                id: 7,
                app: "Game".into(),
                why: HoldReason::Workspace,
            }]
        );
        assert!(ledger.apps.contains("Game"));
        // Now muted: nothing more to do.
        let streams = vec![
            stream(7, "Game", 400, true),
            stream(8, "Chrome", 301, false),
        ];
        assert!(
            reconcile(
                &streams,
                &windows,
                &muted,
                &Hold::Mute,
                &none(),
                &mut ledger,
                &p
            )
            .is_empty()
        );
        // The window moves to 3: unmuted, and the stored mute forgotten.
        windows.insert(400, vec![ws(&["3"])]);
        let acts = reconcile(
            &streams,
            &windows,
            &muted,
            &Hold::Mute,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Unmute {
                id: 7,
                app: "Game".into()
            }]
        );
        assert!(ledger.apps.is_empty());
    }

    #[test]
    fn a_stored_mute_of_ours_is_lifted_next_launch() {
        let p = procs();
        let muted = ws(&["10"]);
        let mut ledger = Ledger {
            ours: BTreeSet::new(),
            apps: ["Game".to_string()].into(),
        };
        let windows: Windows = [(400, vec![ws(&["1"])])].into();
        // WirePlumber restored the mute on a new stream on workspace 1.
        let acts = reconcile(
            &[stream(9, "Game", 400, true)],
            &windows,
            &muted,
            &Hold::Mute,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Unmute {
                id: 9,
                app: "Game".into()
            }]
        );
    }

    #[test]
    fn leaves_your_own_mutes_and_windowless_streams_alone() {
        let p = procs();
        let muted = ws(&["10"]);
        let mut ledger = Ledger::default();
        let windows: Windows = [(300, vec![ws(&["2"])])].into();
        let streams = vec![
            stream(8, "Chrome", 301, true),
            stream(9, "Other", 500, false),
        ];
        assert!(
            reconcile(
                &streams,
                &windows,
                &muted,
                &Hold::Mute,
                &none(),
                &mut ledger,
                &p
            )
            .is_empty()
        );
    }

    #[test]
    fn several_windows_mute_only_when_all_are_muted() {
        let p = procs();
        let muted = ws(&["10"]);
        let mut ledger = Ledger::default();
        let windows: Windows = [(400, vec![ws(&["10"]), ws(&["4"])])].into();
        assert!(
            reconcile(
                &[stream(7, "Game", 400, false)],
                &windows,
                &muted,
                &Hold::Mute,
                &none(),
                &mut ledger,
                &p
            )
            .is_empty()
        );
    }

    #[test]
    fn sends_to_the_silent_sink_and_back() {
        let p = procs();
        let muted = ws(&["10"]);
        let send = Hold::Send("agents_mute".into());
        let mut ledger = Ledger::default();
        let mut windows: Windows = [(400, vec![ws(&["10"])])].into();
        let game = stream(7, "Game", 400, false);
        let acts = reconcile(
            std::slice::from_ref(&game),
            &windows,
            &muted,
            &send,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Send {
                id: 7,
                app: "Game".into(),
                to: "agents_mute".into(),
                why: HoldReason::Workspace,
            }]
        );
        assert!(ledger.apps.is_empty(), "nothing stored, nothing owed");
        let there = Stream {
            target: Some("agents_mute".into()),
            ..game.clone()
        };
        assert!(
            reconcile(
                std::slice::from_ref(&there),
                &windows,
                &muted,
                &send,
                &none(),
                &mut ledger,
                &p
            )
            .is_empty()
        );
        // Held to listen: back to the default, then to Agents on release.
        let hold: BTreeSet<u32> = [7].into();
        let acts = reconcile(
            std::slice::from_ref(&there),
            &windows,
            &muted,
            &send,
            &hold,
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Return {
                id: 7,
                app: "Game".into()
            }]
        );
        assert!(
            reconcile(
                std::slice::from_ref(&game),
                &windows,
                &muted,
                &send,
                &hold,
                &mut ledger,
                &p
            )
            .is_empty()
        );
        let acts = reconcile(
            std::slice::from_ref(&game),
            &windows,
            &muted,
            &send,
            &none(),
            &mut ledger,
            &p,
        );
        assert!(matches!(acts[..], [Act::Send { id: 7, .. }]));
        // The window moves to 3: back to the default.
        windows.insert(400, vec![ws(&["3"])]);
        let acts = reconcile(&[there], &windows, &muted, &send, &none(), &mut ledger, &p);
        assert_eq!(
            acts,
            vec![Act::Return {
                id: 7,
                app: "Game".into()
            }]
        );
    }

    #[test]
    fn an_old_stored_mute_is_lifted_when_sending() {
        let p = procs();
        let muted = ws(&["10"]);
        let send = Hold::Send("agents_mute".into());
        let mut ledger = Ledger {
            ours: BTreeSet::new(),
            apps: ["Game".to_string()].into(),
        };
        let windows: Windows = [(400, vec![ws(&["10"])])].into();
        let acts = reconcile(
            &[stream(9, "Game", 400, true)],
            &windows,
            &muted,
            &send,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![
                Act::Unmute {
                    id: 9,
                    app: "Game".into()
                },
                Act::Send {
                    id: 9,
                    app: "Game".into(),
                    to: "agents_mute".into(),
                    why: HoldReason::Workspace,
                }
            ]
        );
        assert!(ledger.apps.is_empty());
    }

    #[test]
    fn matches_muted_cgroups_and_xvfb_ancestors() {
        struct Rich {
            parents: BTreeMap<u32, u32>,
            cgroups: BTreeMap<u32, &'static str>,
            cmdlines: BTreeMap<u32, Vec<&'static str>>,
        }
        impl Procs for Rich {
            fn exe(&self, _: u32) -> Option<String> {
                None
            }
            fn parent(&self, pid: u32) -> Option<u32> {
                self.parents.get(&pid).copied()
            }
            fn cgroup(&self, pid: u32) -> Option<String> {
                self.cgroups.get(&pid).map(|s| (*s).into())
            }
            fn cmdline(&self, pid: u32) -> Option<Vec<String>> {
                self.cmdlines
                    .get(&pid)
                    .map(|v| v.iter().map(|s| (*s).into()).collect())
            }
        }
        let r = Rich {
            parents: [(20, 10), (10, 1), (30, 1), (40, 30), (50, 1)].into(),
            cgroups: [
                (
                    10,
                    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-t3code.slice/app-t3code-agents.slice/t3code-acp-1.scope\n",
                ),
                (
                    20,
                    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/switchyard-exec_demo.service\n",
                ),
                (
                    30,
                    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-com.t3tools.T3Code.slice/app-com.t3tools.T3Code-1.scope\n",
                ),
                (
                    40,
                    "0::/user.slice/user-1000.slice/user@1000.service/app.slice/kitty.scope\n",
                ),
            ]
            .into(),
            cmdlines: [
                (10, vec!["/bin/sh", "/usr/bin/xvfb-run", "-a", "godot"]),
                (20, vec!["/usr/bin/godot", "--rendering-driver", "opengl3"]),
                (30, vec!["grep", "xvfb-run", "Makefile"]),
                (40, vec!["/usr/bin/godot"]),
                (50, vec!["xvfb-run", "godot"]),
            ]
            .into(),
        };
        let pats = vec![
            "*app-t3code-agents.slice*".to_string(),
            "*switchyard-*".to_string(),
        ];
        assert!(in_muted_cgroup(10, &pats, &r));
        assert!(in_muted_cgroup(20, &pats, &r));
        assert!(!in_muted_cgroup(30, &pats, &r));
        assert!(!in_muted_cgroup(40, &pats, &r));
        assert!(!in_muted_cgroup(10, &[], &r));

        assert!(under_xvfb(20, &r));
        assert!(under_xvfb(50, &r));
        assert!(!under_xvfb(30, &r));
        assert!(!under_xvfb(40, &r));
    }

    #[test]
    fn holds_windowless_forced_streams_and_honors_listen() {
        let p = procs();
        let muted = ws(&["10"]);
        let send = Hold::Send("agents_mute".into());
        let mut ledger = Ledger::default();
        let windows = Windows::new();
        let cgroup_stream = Stream {
            forced: Some(ForcedHold::Cgroup),
            ..stream(11, "Godot", 500, false)
        };
        let xvfb_stream = Stream {
            forced: Some(ForcedHold::Xvfb),
            ..stream(12, "Shot", 500, false)
        };
        let plain_windowless = stream(13, "mpv", 500, false);

        let acts = reconcile(
            &[
                cgroup_stream.clone(),
                xvfb_stream.clone(),
                plain_windowless.clone(),
            ],
            &windows,
            &muted,
            &send,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![
                Act::Send {
                    id: 11,
                    app: "Godot".into(),
                    to: "agents_mute".into(),
                    why: HoldReason::Cgroup,
                },
                Act::Send {
                    id: 12,
                    app: "Shot".into(),
                    to: "agents_mute".into(),
                    why: HoldReason::Xvfb,
                },
            ]
        );
        assert!(ledger.ours.contains(&11));
        assert!(ledger.ours.contains(&12));
        assert!(!ledger.ours.contains(&13));

        // Listen releases the held stream; unlistening re-holds it.
        let held_cgroup = Stream {
            target: Some("agents_mute".into()),
            ..cgroup_stream.clone()
        };
        let listen_set: BTreeSet<u32> = [11].into();
        let acts = reconcile(
            std::slice::from_ref(&held_cgroup),
            &windows,
            &muted,
            &send,
            &listen_set,
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Return {
                id: 11,
                app: "Godot".into(),
            }]
        );
        let acts = reconcile(
            std::slice::from_ref(&cgroup_stream),
            &windows,
            &muted,
            &send,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Send {
                id: 11,
                app: "Godot".into(),
                to: "agents_mute".into(),
                why: HoldReason::Cgroup,
            }]
        );

        // If the rule no longer matches, the held stream returns.
        let cleared = Stream {
            forced: None,
            ..held_cgroup
        };
        let acts = reconcile(
            &[cleared],
            &windows,
            &muted,
            &send,
            &none(),
            &mut ledger,
            &p,
        );
        assert_eq!(
            acts,
            vec![Act::Return {
                id: 11,
                app: "Godot".into(),
            }]
        );
        assert!(!ledger.ours.contains(&11));
    }
}
