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

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stream {
    pub id: u32,
    pub app: String,
    pub pid: Option<u32>,
    pub muted: bool,
    /// The `node.name` of the device it plays on.
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Mute {
        id: u32,
        app: String,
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
        let Some(spots) = s
            .pid
            .and_then(|pid| owners.get(&pid))
            .and_then(Option::as_deref)
        else {
            continue;
        };
        // A process with windows on several workspaces is held only when
        // every one of them is muted.
        let wants = !spots.is_empty()
            && !listening.contains(&s.id)
            && spots
                .iter()
                .all(|keys| keys.iter().any(|k| muted.contains(k)));
        let (id, app) = (s.id, s.app.clone());
        // A mute of ours (this run, or stored by WirePlumber from an
        // earlier one) is lifted wherever the app plays, unless muting is
        // how it is held here.
        let ours_muted = s.muted && (ledger.ours.contains(&id) || ledger.apps.contains(&s.app));
        match hold {
            Hold::Mute if wants => {
                ledger.ours.insert(id);
                if !s.muted {
                    ledger.apps.insert(app.clone());
                    acts.push(Act::Mute { id, app });
                }
            }
            Hold::Mute => {
                if ours_muted {
                    ledger.ours.remove(&id);
                    ledger.apps.remove(&s.app);
                    acts.push(Act::Unmute { id, app });
                }
            }
            Hold::Send(sink) => {
                if ours_muted {
                    ledger.apps.remove(&s.app);
                    acts.push(Act::Unmute {
                        id,
                        app: app.clone(),
                    });
                }
                if wants {
                    ledger.ours.insert(id);
                    if s.target.as_deref() != Some(sink.as_str()) {
                        acts.push(Act::Send {
                            id,
                            app,
                            to: sink.clone(),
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
                app: "Game".into()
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
                to: "agents_mute".into()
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
                    to: "agents_mute".into()
                }
            ]
        );
        assert!(ledger.apps.is_empty());
    }
}
