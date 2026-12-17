//! Muted workspaces: every app whose windows all sit on a muted workspace
//! (10 by default, where agents launch games) plays muted, and plays again
//! when a window moves to another workspace.
//!
//! A stream belongs to a window when the stream's process owns the window,
//! or an ancestor running the same executable does (Chrome plays audio from
//! a child of the process that owns its windows). A stream with no window
//! yet is left alone until its window maps.
//!
//! WirePlumber remembers each app's mute and restores it on the app's next
//! launch, so a game that quits while muted here would open muted anywhere
//! next time. The [`Ledger`] records the apps Points muted, and Points
//! unmutes them when they show up on a workspace that is not muted. It
//! never touches a mute you set yourself.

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

/// The workspace keys of every window on each workspace a process has,
/// for the drawer: the first window's id.
pub fn workspace_of(windows: &Windows, pid: u32, procs: &dyn Procs) -> Option<String> {
    let spots = owner(pid, windows, procs)?;
    let keys = spots.first()?;
    // The numeric id reads best; a named workspace only has its name.
    keys.iter()
        .find(|k| k.parse::<i64>().is_ok_and(|n| n > 0))
        .or_else(|| keys.iter().next())
        .cloned()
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

/// The streams Points muted, and the apps whose stored mute is its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(skip)]
    pub ours: BTreeSet<u32>,
    pub apps: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub id: u32,
    pub app: String,
    pub pid: Option<u32>,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Mute { id: u32, app: String },
    Unmute { id: u32, app: String },
}

/// What to mute and unmute now. Changes the ledger as it goes.
pub fn reconcile(
    streams: &[Stream],
    windows: &Windows,
    muted: &BTreeSet<String>,
    ledger: &mut Ledger,
    procs: &dyn Procs,
) -> Vec<Act> {
    let live: BTreeSet<u32> = streams.iter().map(|s| s.id).collect();
    ledger.ours.retain(|id| live.contains(id));
    let mut acts = vec![];
    for s in streams {
        let Some(spots) = s.pid.and_then(|pid| owner(pid, windows, procs)) else {
            continue;
        };
        // A process with windows on several workspaces is muted only when
        // every one of them is muted.
        let wants = !spots.is_empty()
            && spots
                .iter()
                .all(|keys| keys.iter().any(|k| muted.contains(k)));
        if wants {
            ledger.ours.insert(s.id);
            if !s.muted {
                ledger.apps.insert(s.app.clone());
                acts.push(Act::Mute {
                    id: s.id,
                    app: s.app.clone(),
                });
            }
        } else if s.muted && (ledger.ours.contains(&s.id) || ledger.apps.contains(&s.app)) {
            ledger.ours.remove(&s.id);
            ledger.apps.remove(&s.app);
            acts.push(Act::Unmute {
                id: s.id,
                app: s.app.clone(),
            });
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
        }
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
        let acts = reconcile(&streams, &windows, &muted, &mut ledger, &p);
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
        assert!(reconcile(&streams, &windows, &muted, &mut ledger, &p).is_empty());
        // The window moves to 3: unmuted, and the stored mute forgotten.
        windows.insert(400, vec![ws(&["3"])]);
        let acts = reconcile(&streams, &windows, &muted, &mut ledger, &p);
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
        assert!(reconcile(&streams, &windows, &muted, &mut ledger, &p).is_empty());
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
                &mut ledger,
                &p
            )
            .is_empty()
        );
    }
}
