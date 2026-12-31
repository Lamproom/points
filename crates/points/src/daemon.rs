//! The daemon: the PipeWire graph, the compositor's windows and Coupler's word
//! on the headset come in on their own threads; each change runs
//! [`react`] under one lock, which applies the route rules
//! (`points_core::route`) and the workspace mutes (`points_core::wsmute`),
//! hands the `wpctl` calls to the worker thread, and sends the bar and the
//! drawer what changed. Files are written on a thread of their own, so a
//! slow disk never holds the lock. PipeWire and the compositor are never
//! polled; the timers are the fallback presence probe and looking for a
//! sibling that is away.

use crate::hypr;
use crate::presence::{self, Heard};
use crate::pw::{self, Cmd};
use anyhow::Result;
use points_core::config::{Config, Presence};
use points_core::graph::{Class, Graph};
use points_core::model::{self, Endpoint, LogLine, Picks, Snapshot, World};
use points_core::protocol::{Change, Event, Osd, Reply, Request, Session, SubKind, Target};
use points_core::route::{self, Heard as HeardMap, Moment, Present};
use points_core::transport::{Listener, Stream};
use points_core::wsmute::{self, Ledger, Windows};
use points_core::{journal, now_ms, paths};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub struct State {
    cfg: Config,
    cfg_error: Option<String>,
    graph: Graph,
    /// pw-dump is running and has sent its first dump.
    live: bool,
    /// When `live` last turned true, to suppress boot-settle OSD flashes.
    live_since: Option<Instant>,
    heard: HeardMap,
    /// Where presence comes from: coupler, fallback or none.
    source: String,
    /// Presence as of the last decision; empty until the graph is read.
    present: Present,
    windows: Windows,
    ledger: Ledger,
    muted: BTreeSet<String>,
    /// The devices' nodes as of the last decision.
    had: route::Nodes,
    /// What Coupler last said before it went away for good, so the same
    /// word when it is back is not taken for a change.
    parked: HeardMap,
    /// Apps sent to a device (`points move`, the drawer's chip). Kept in
    /// state.json.
    picks: Picks,
    /// Streams whose arrival was seen, so a pick moves each one once.
    seen: BTreeSet<u32>,
    /// Logbook records a meeting.
    on_air: bool,
    /// The meeting Timetable says starts soon, for the pre-flight check.
    upcoming: Option<points_core::preflight::Upcoming>,
    /// Native ALSA hardware controls and Coupler-bridged Arctis state.
    hardware: points_core::hardware::HardwareState,
    /// Where output and input were when the meeting moved them, and where
    /// it moved them to (node names), to go back after. A pick or a route
    /// move meanwhile forgets it.
    before_meeting: BTreeMap<Class, (String, String)>,
    /// Music streams turned down under a voice stream now.
    ducked: points_core::duck::Now,
    /// Apps that left while ducked, owed their volume (state.json).
    owed: points_core::duck::Owed,
    /// Apps muted through Points at your word, kept in state.json.
    asked: BTreeSet<String>,
    /// WirePlumber's stored stream settings (`stream-properties`).
    stored: Vec<points_core::wpstate::Stored>,
    /// Stored mutes being cleared now, by app name.
    clearing: BTreeSet<String>,
    /// WirePlumber's fallback stack for outputs, configured default first.
    wp_stack: Vec<String>,
    /// When the fallback stack was last put right, so a stack WirePlumber
    /// has not saved yet is not hopped through again.
    guarded: Option<Instant>,
    /// What the `[[rule]]`s said about each stream last time.
    said: points_core::rules::Said,
    log: VecDeque<LogLine>,
    /// The silent sink is the output because you picked it.
    picked_silent: bool,
    /// The last move per class, so a failed one is not retried at once.
    moved: BTreeMap<Class, (u32, Instant)>,
    /// Volumes set but not yet seen in the graph, so held keys step from
    /// the last one.
    pending: BTreeMap<u32, (f64, Instant)>,
    /// Mutes set but not yet seen in the graph, so two quick toggles are
    /// on and off again.
    pending_mutes: BTreeMap<u32, (bool, Instant)>,
    /// Workspace mutes sent but not yet seen in the graph, so the next
    /// change does not send (and log) them again.
    sent_mutes: BTreeMap<u32, (bool, Instant)>,
    /// Stream targets sent but not yet seen in the graph: the device's
    /// `node.name`, or `None` for the default.
    sent_targets: BTreeMap<u32, (Option<String>, Instant)>,
    /// How often each held stream was sent away (or muted) without
    /// PipeWire ever showing it there.
    held_sent: BTreeMap<u32, u8>,
    /// Held streams playing for now because you hold to listen.
    listening: BTreeSet<u32>,
    /// Streams let go or sent back because of listening, so that is
    /// logged once by the request, not per stream.
    quiet: BTreeSet<u32>,
    bars: Vec<Sub>,
    boards: Vec<Sub>,
    /// Whether the connected drawer reports itself open.
    board_open: bool,
    /// A show the drawer has not received yet because it is still starting.
    pending_show: Option<Event>,
    /// The last pop-up it has not received yet, and when it was due.
    pending_osd: Option<(Event, Instant)>,
    board_started: Option<Instant>,
    session: Option<Session>,
    last_bar: String,
    last_snapshot: String,
    next_sub: u64,
    disk: mpsc::Sender<Disk>,
}

/// What the disk thread writes, in order.
enum Disk {
    Log(LogLine),
    /// state.json, whole.
    State(String),
    /// Answers once everything before it is written.
    Flush(mpsc::Sender<()>),
}

/// A call for the worker.
struct Job {
    cmd: Cmd,
    what: String,
    /// A move Points decided on: tried once more when it fails, since what
    /// caused it will not happen again.
    again: bool,
    /// Told how it went. Dropped unanswered when a later call replaced it.
    done: Option<mpsc::Sender<Result<(), String>>>,
}

pub struct Daemon {
    state: Mutex<State>,
    cmds: mpsc::Sender<Job>,
    hw_tx: mpsc::Sender<crate::hardware::HwCmd>,
    cards: mpsc::Sender<Card>,
    /// Number of queued or in-flight worker commands, for graceful exit.
    worker_pending: Arc<(Mutex<usize>, Condvar)>,
    /// Starts `points-board`; off in tests (`POINTS_NO_BOARD=1`).
    board: bool,
    /// Leaves PipeWire alone: reads, never writes (`POINTS_DRY_RUN=1`).
    dry: bool,
}

pub type Shared = Arc<Daemon>;

impl Daemon {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn send_line(s: &mut Stream, line: &str) -> bool {
    s.write_all(line.as_bytes())
        .and_then(|_| s.write_all(b"\n"))
        .and_then(|_| s.flush())
        .is_ok()
}

/// Lines a subscriber may fall behind by before it counts as stuck.
const SUB_QUEUE: usize = 64;

/// A bar or drawer subscription, written by its own thread, so a reader
/// that stops reading never holds up the lock.
struct Sub {
    id: u64,
    tx: mpsc::SyncSender<String>,
}

impl Sub {
    fn new(id: u64, mut s: Stream) -> Sub {
        let (tx, rx) = mpsc::sync_channel::<String>(SUB_QUEUE);
        std::thread::spawn(move || {
            for line in rx {
                if !send_line(&mut s, &line) {
                    break;
                }
            }
            let _ = s.shutdown(std::net::Shutdown::Both);
        });
        Sub { id, tx }
    }

    fn send(&self, line: &str) -> bool {
        self.tx.try_send(line.to_string()).is_ok()
    }
}

fn broadcast(subs: &mut Vec<Sub>, line: &str) -> usize {
    subs.retain(|s| s.send(line));
    subs.len()
}

fn event_line(e: &Event) -> String {
    serde_json::to_string(e).unwrap_or_default()
}

/// Automatic route OSDs during the first moments after PipeWire connects
/// are boot settle noise rather than changes the user needs popped up.
const BOOT_SETTLE: Duration = Duration::from_secs(3);

fn in_boot_settle(st: &State) -> bool {
    st.live_since.is_some_and(|t| t.elapsed() < BOOT_SETTLE)
}

fn clear_board_if_empty(st: &mut State) {
    if st.boards.is_empty() {
        st.board_open = false;
        st.last_snapshot.clear();
    }
}

fn build_owners(st: &State) -> wsmute::Owners {
    let pids = st
        .graph
        .nodes
        .values()
        .filter(|n| n.is(Class::Playback) || n.is(Class::Capture))
        .filter_map(|n| st.graph.stream_pid(n));
    wsmute::owners(pids, &st.windows, &wsmute::Proc)
}

/// `lines`: how much of the log it carries (its tooltip needs one, the
/// drawer what it shows).
fn snapshot_with(st: &State, owners: Option<&wsmute::Owners>, lines: usize) -> Snapshot {
    let skip = st.log.len().saturating_sub(lines);
    let log: Vec<LogLine> = st.log.iter().skip(skip).cloned().collect();
    let ducked: BTreeSet<u32> = st.ducked.keys().copied().collect();
    model::build(World {
        cfg: &st.cfg,
        graph: &st.graph,
        present: &st.present,
        windows: &st.windows,
        ledger: &st.ledger,
        asked: &st.asked,
        clearing: &st.clearing,
        stored: &st.stored,
        listening: &st.listening,
        ducked: &ducked,
        muted: &st.muted,
        procs: &wsmute::Proc,
        owners,
        picks: &st.picks,
        presence: &st.source,
        log: &log,
        config_error: st.cfg_error.clone(),
        live: st.live,
        meeting: st.on_air,
        upcoming: st.upcoming.as_ref(),
        hardware: &st.hardware,
    })
}

fn snapshot(st: &State) -> Snapshot {
    snapshot_with(st, None, journal::SHOWN)
}

/// Sends the bar its line and the open drawer a snapshot, each when it changed.
fn refresh_with(st: &mut State, owners: Option<&wsmute::Owners>) {
    let want_bar = !st.bars.is_empty();
    let want_board = st.board_open && !st.boards.is_empty();
    if !want_bar && !want_board {
        return;
    }
    let snap = snapshot_with(st, owners, if want_board { journal::SHOWN } else { 1 });
    if want_bar {
        let line =
            serde_json::to_string(&points_core::bar::line(&snap, &st.cfg.bar)).unwrap_or_default();
        if line != st.last_bar {
            broadcast(&mut st.bars, &line);
            st.last_bar = line;
        }
    }
    if want_board {
        let ev = event_line(&Event::Snapshot {
            snapshot: Box::new(snap),
        });
        if ev != st.last_snapshot {
            if broadcast(&mut st.boards, &ev) > 0 {
                st.last_snapshot = ev;
            } else {
                clear_board_if_empty(st);
            }
        }
    }
}

fn refresh(st: &mut State) {
    refresh_with(st, None);
}

fn log(st: &mut State, kind: &str, what: &str, why: &str) {
    let line = LogLine {
        at: now_ms(),
        kind: kind.into(),
        what: what.into(),
        why: why.into(),
    };
    let _ = st.disk.send(Disk::Log(line.clone()));
    st.log.push_back(line);
    while st.log.len() > journal::KEEP {
        st.log.pop_front();
    }
}

fn worker_mark(pending: &(Mutex<usize>, Condvar), add: isize) {
    let (lock, cvar) = pending;
    let mut n = lock.lock().unwrap_or_else(|e| e.into_inner());
    if add >= 0 {
        *n = n.saturating_add(add as usize);
    } else {
        *n = n.saturating_sub(add.unsigned_abs());
        if *n == 0 {
            cvar.notify_all();
        }
    }
}

fn wait_for_worker(pending: &(Mutex<usize>, Condvar), timeout: Duration) -> bool {
    let (lock, cvar) = pending;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, _) = cvar
        .wait_timeout_while(guard, timeout, |n| *n > 0)
        .unwrap_or_else(|e| e.into_inner());
    *guard == 0
}

/// Writes the route log and state.json, off the lock.
fn disk_thread(rx: mpsc::Receiver<Disk>) {
    for job in rx {
        match job {
            Disk::Log(line) => {
                eprintln!("points: {}", journal::render(&line));
                journal::append(&paths::route_log(), &line);
            }
            Disk::State(text) => {
                let path = paths::state_file();
                if let Some(dir) = path.parent() {
                    let _ = paths::private_dir(dir);
                }
                let tmp = path.with_extension("tmp");
                let done = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path));
                if let Err(e) = done {
                    eprintln!("points: cannot save {}: {e}", path.display());
                }
            }
            Disk::Flush(tx) => {
                let _ = tx.send(());
            }
        }
    }
}

/// Waits (at most a second, and never under the lock) until what was
/// logged and saved so far is on disk.
fn flush(d: &Shared) {
    let (tx, rx) = mpsc::channel();
    let _ = d.lock().disk.send(Disk::Flush(tx));
    let _ = rx.recv_timeout(Duration::from_secs(1));
}

fn queue(d: &Shared, job: Job) {
    if d.dry {
        eprintln!("points: dry run, not {}: {:?}", job.what, job.cmd);
        return;
    }
    worker_mark(&d.worker_pending, 1);
    if d.cmds.send(job).is_err() {
        worker_mark(&d.worker_pending, -1);
    }
}

/// Hands a `wpctl` call to the worker, unless this is a dry run.
fn exec(d: &Shared, cmd: Cmd, what: &str) {
    queue(
        d,
        Job {
            cmd,
            what: what.into(),
            again: false,
            done: None,
        },
    );
}

/// [`exec`] for a move Points decided on.
fn exec_move(d: &Shared, cmd: Cmd, what: &str) {
    queue(
        d,
        Job {
            cmd,
            what: what.into(),
            again: true,
            done: None,
        },
    );
}

/// [`exec`], and how it went, for [`outcome`] once the lock is dropped.
fn exec_asked(d: &Shared, cmd: Cmd, what: &str) -> mpsc::Receiver<Result<(), String>> {
    let (tx, rx) = mpsc::channel();
    queue(
        d,
        Job {
            cmd,
            what: what.into(),
            again: false,
            done: Some(tx),
        },
    );
    rx
}

/// How a call went, within the 5 seconds a client waits. One a later call
/// replaced (or a dry run) counts as done.
fn outcome(rx: mpsc::Receiver<Result<(), String>>) -> Result<(), String> {
    match rx.recv_timeout(Duration::from_secs(4)) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Disconnected) => Ok(()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err("PipeWire did not answer in time".into()),
    }
}

/// A call failed: forget what was assumed of it, and say so where the
/// change itself was said.
fn failed(d: &Shared, cmd: &Cmd, why: &str) {
    let mut st = d.lock();
    let (id, kind, note) = match cmd {
        Cmd::Default(id, class) => {
            if st.moved.get(class).is_some_and(|(to, _)| to == id) {
                st.moved.remove(class);
            }
            let kind = if *class == Class::Sink { "out" } else { "in" };
            (*id, kind, "could not switch to it")
        }
        Cmd::Mute(id, on) => {
            st.pending_mutes.remove(id);
            let note = if *on {
                "could not mute it"
            } else {
                "could not unmute it"
            };
            (*id, "mute", note)
        }
        Cmd::Target(id, _) => (*id, "move", "could not move it"),
        Cmd::Volume(id, _) => {
            st.pending.remove(id);
            return;
        }
        Cmd::DefaultHop(_) => return,
    };
    // An app that quit first is no news.
    let Some(n) = st.graph.nodes.get(&id) else {
        return;
    };
    let ep = n
        .class
        .filter(|c| matches!(c, Class::Sink | Class::Source))
        .map(|c| model::endpoint_for(&st.cfg, &st.graph, &st.present, n, c));
    let name = match &ep {
        Some(e) => e.label.clone(),
        None => n.app_name().to_string(),
    };
    log(&mut st, kind, &name, &format!("{note}: {why}"));
    if let Some(e) = ep {
        osd(d, &mut st, osd_for(&e, note));
    }
    refresh(&mut st);
}

/// The pop-up, to the drawer process (started when none is connected).
fn osd(d: &Shared, st: &mut State, osd: Osd) {
    let ev = Event::Osd { osd };
    if broadcast(&mut st.boards, &event_line(&ev)) == 0 {
        st.pending_osd = Some((ev, Instant::now()));
        start_board(d, st);
    }
}

fn osd_for(e: &Endpoint, note: &str) -> Osd {
    Osd {
        icon: e.icon.clone(),
        title: e.label.clone(),
        value: e.volume,
        muted: e.muted,
        note: note.into(),
    }
}

/// Applies the rules to what changed, then tells the bar and the drawer.
fn react(d: &Shared, st: &mut State) {
    if st.live {
        let now = route::presence(&st.cfg, &st.graph, &st.heard);
        let first = st.present.is_empty();
        if first {
            // The start: what the graph says, with nothing heard yet, so
            // Coupler's first word is a change.
            st.present = route::presence(&st.cfg, &st.graph, &HeardMap::new());
            st.had = route::nodes(&st.cfg, &st.graph);
        }
        let mut card_sent = false;
        for class in [Class::Sink, Class::Source] {
            let m = Moment {
                cfg: &st.cfg,
                graph: &st.graph,
                before: &st.present,
                had: &st.had,
                now: &now,
                picked_silent: st.picked_silent,
            };
            let Some(mv) = route::decide(&m, class) else {
                continue;
            };
            let recent = st
                .moved
                .get(&class)
                .is_some_and(|(to, at)| *to == mv.to && at.elapsed() < Duration::from_secs(5));
            if recent {
                continue;
            }
            st.moved.insert(class, (mv.to, Instant::now()));
            st.before_meeting.remove(&class);
            if !card_sent {
                let back = back_to(st, class);
                card(d, st, class, &mv.label, &mv.why, back);
                card_sent = true;
            }
            let output = class == Class::Sink;
            if output {
                st.picked_silent = false;
            }
            log(st, if output { "out" } else { "in" }, &mv.label, &mv.why);
            exec_move(
                d,
                Cmd::Default(mv.to, class),
                &format!("moving to {}", mv.label),
            );
            if output
                && !in_boot_settle(st)
                && let Some(node) = st.graph.nodes.get(&mv.to)
            {
                let e = model::endpoint_for(&st.cfg, &st.graph, &st.present, node, Class::Sink);
                let o = osd_for(&e, &mv.why);
                osd(d, st, o);
            }
        }
        st.present = now;
        st.had = route::nodes(&st.cfg, &st.graph);
        if first && st.on_air {
            meeting_route(d, st, true);
        }
        let owners = build_owners(st);
        guard_fallbacks(d, st);
        mute_workspaces(d, st, &owners);
        follow_picks(d, st);
        apply_rules(d, st, &owners);
        duck(d, st);
        refresh_with(st, Some(&owners));
        return;
    }
    refresh_with(st, None);
}

/// A meeting went on air or ended: the output and input go to the
/// `[meeting]` devices, the first present of each, and back after to where
/// they were, if they are still there and nobody moved them meanwhile.
fn meeting_route(d: &Shared, st: &mut State, on: bool) {
    st.on_air = on;
    let mut card_sent = false;
    for class in [Class::Sink, Class::Source] {
        let output = class == Class::Sink;
        let kind = if output { "out" } else { "in" };
        let cur = st.graph.current(class).map(|n| n.name.clone());
        if on {
            let list = if output {
                &st.cfg.meeting.output
            } else {
                &st.cfg.meeting.input
            };
            let Some((node, key)) = list.iter().find_map(|k| {
                (st.present.get(k) == Some(&Some(true)))
                    .then(|| route::node_of(&st.cfg, &st.graph, k, class))
                    .flatten()
                    .map(|n| (n, k.clone()))
            }) else {
                continue;
            };
            if cur.as_deref() == Some(node.name.as_str()) {
                continue;
            }
            let (id, name) = (node.id, node.name.clone());
            let label = route::short(&st.cfg, Some(&key), Some(node));
            if let Some(c) = cur {
                st.before_meeting.insert(class, (c, name));
            }
            st.moved.insert(class, (id, Instant::now()));
            if !card_sent {
                let back = back_to(st, class);
                card(d, st, class, &label, "a meeting is on air", back);
                card_sent = true;
            }
            log(st, kind, &label, "a meeting is on air");
            exec_move(
                d,
                Cmd::Default(id, class),
                &format!("moving to {label} for the meeting"),
            );
            if output
                && !in_boot_settle(st)
                && let Some(node) = st.graph.nodes.get(&id)
            {
                let e = model::endpoint_for(&st.cfg, &st.graph, &st.present, node, Class::Sink);
                let o = osd_for(&e, "a meeting is on air");
                osd(d, st, o);
            }
        } else {
            // Gone when you (or a device coming or going) moved it since.
            let Some((was, _)) = st.before_meeting.remove(&class) else {
                continue;
            };
            if cur.as_deref() == Some(was.as_str()) {
                continue;
            }
            let Some(node) = st.graph.by_name(class, &was) else {
                continue;
            };
            let key = st.cfg.device_for(&was, output);
            if key.is_some_and(|k| st.present.get(k) == Some(&Some(false))) {
                continue;
            }
            let id = node.id;
            let label = route::short(&st.cfg, key, Some(node));
            st.moved.insert(class, (id, Instant::now()));
            log(st, kind, &label, "the meeting is over");
            exec_move(
                d,
                Cmd::Default(id, class),
                &format!("moving back to {label}"),
            );
        }
    }
}

/// Where an undo would go: the default now, by node name and short name.
fn back_to(st: &State, class: Class) -> Option<(String, String)> {
    let n = st.graph.current(class)?;
    let key = st.cfg.device_for(&n.name, class == Class::Sink);
    Some((n.name.clone(), route::short(&st.cfg, key, Some(n))))
}

/// A route change to tell as a notification.
struct Card {
    program: String,
    output: bool,
    label: String,
    why: String,
    /// Where "Back to" goes: the node's name and its short name.
    back: Option<(String, String)>,
}

/// A route change as a notification card (Telegraph's drawer keeps it),
/// with "Back to Desk" when there was somewhere to go back to.
fn card(
    d: &Shared,
    st: &State,
    class: Class,
    label: &str,
    why: &str,
    back: Option<(String, String)>,
) {
    if !st.cfg.cards.route || d.dry {
        return;
    }
    let _ = d.cards.send(Card {
        program: st.cfg.cards.program.clone(),
        output: class == Class::Sink,
        label: label.into(),
        why: why.into(),
        back,
    });
}

/// Sends the cards, off the lock. One at a time: each replaces the last,
/// whose undo would be stale.
fn card_thread(d: Shared, rx: mpsc::Receiver<Card>) {
    // The card on screen: its notification id, and the pid of the
    // `notify-send` waiting for its action.
    let shown: Arc<Mutex<(Option<u32>, Option<u32>)>> = Arc::default();
    let on = |s: &Mutex<(Option<u32>, Option<u32>)>| *s.lock().unwrap_or_else(|e| e.into_inner());
    for c in rx {
        let (id, pid) = on(&shown);
        if let Some(pid) = pid {
            // SAFETY: a signal to the notify-send this daemon started.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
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
        if let Some(id) = id {
            cmd.arg(format!("--replace-id={id}"));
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
                continue;
            }
        };
        let pid = child.id();
        shown.lock().unwrap_or_else(|e| e.into_inner()).1 = Some(pid);
        let Some(out) = child.stdout.take() else {
            continue;
        };
        let (d, shown) = (d.clone(), shown.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else {
                    break;
                };
                let line = line.trim();
                if let Ok(id) = line.parse::<u32>() {
                    shown.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(id);
                } else if line == "undo"
                    && let Some((name, _)) = &c.back
                {
                    put_back(&d, c.output, name);
                }
            }
            let _ = child.wait();
            let mut s = shown.lock().unwrap_or_else(|e| e.into_inner());
            if s.1 == Some(pid) {
                s.1 = None;
            }
        });
    }
}

/// A card's "Back to": makes `name` the default again.
fn put_back(d: &Shared, output: bool, name: &str) {
    let mut st = d.lock();
    let snap = snapshot(&st);
    let list = if output { &snap.outputs } else { &snap.inputs };
    match list.iter().find(|e| e.name == name).cloned() {
        Some(e) => {
            set_default(d, &mut st, &e, !output, "you put it back");
        }
        None => log(
            &mut st,
            if output { "out" } else { "in" },
            name,
            "cannot put it back: it is gone",
        ),
    }
}

/// Logbook's bar lines: a meeting on air is one with the class `meeting`.
fn logbook_thread(d: Shared) {
    if !d.lock().cfg.meeting.logbook {
        return;
    }
    crate::peers::follow("logbook", |line| {
        let on = line.is_some_and(|l| crate::peers::classes(&l).iter().any(|c| c == "meeting"));
        let mut st = d.lock();
        if on != st.on_air {
            if st.live {
                meeting_route(&d, &mut st, on);
            } else {
                // Wait for the first PipeWire dump so st.present is populated.
                st.on_air = on;
            }
            react(&d, &mut st);
        }
    })
}

/// Timetable's bar lines: while it says a meeting is `soon` or `now`, ask
/// its snapshot which, for the pre-flight check.
fn timetable_thread(d: Shared) {
    if !d.lock().cfg.meeting.timetable {
        return;
    }
    crate::peers::follow("timetable", |line| {
        let alt = line
            .as_ref()
            .and_then(|l| l.get("alt"))
            .and_then(|a| a.as_str())
            .unwrap_or("");
        let up = if matches!(alt, "soon" | "now") {
            crate::peers::ask("timetable", r#"{"cmd":"snapshot"}"#)
                .and_then(|r| r.get("snapshot").cloned())
                .and_then(|s| points_core::preflight::next_meeting(&s, 15 * 60))
        } else {
            None
        };
        let mut st = d.lock();
        if st.upcoming != up {
            st.upcoming = up;
            react(&d, &mut st);
        }
    })
}

/// Music down while a voice stream plays, and back up after.
fn duck(d: &Shared, st: &mut State) {
    use points_core::duck;
    let streams: Vec<duck::Stream> = st
        .graph
        .of(Class::Playback)
        .map(|n| duck::Stream {
            id: n.id,
            app: n.app_name().to_string(),
            role: n.role.clone(),
            running: n.state == "running",
            volume: match st.pending.get(&n.id) {
                Some((v, at)) if at.elapsed() < Duration::from_millis(1500) => Some(*v),
                _ => st.graph.level(n).and_then(|l| l.volume()),
            },
        })
        .collect();
    let owed_before = st.owed.clone();
    let cfg = st.cfg.duck.clone();
    let acts = duck::decide(&cfg, &streams, &mut st.ducked, &mut st.owed);
    for a in acts {
        let (id, app, to, why) = match a {
            duck::Act::Lower { id, app, to } => (id, app, to, "ducked under a voice stream"),
            duck::Act::Restore { id, app, to } => (id, app, to, "back up: the voice stopped"),
        };
        log(st, "duck", &app, &format!("{why}, {:.0}%", to * 100.0));
        st.pending.insert(id, (to, Instant::now()));
        exec(d, Cmd::Volume(id, to), &format!("ducking {app}"));
    }
    if st.owed != owed_before {
        save_state(st);
    }
}

/// The `[[rule]]`s, on the streams Points does not already hold or send
/// somewhere you asked.
fn apply_rules(d: &Shared, st: &mut State, owners: &wsmute::Owners) {
    if st.cfg.rules.is_empty() {
        return;
    }
    use points_core::rules;
    let streams: Vec<rules::Seen> = st
        .graph
        .nodes
        .values()
        .filter(|n| n.is(Class::Playback) || n.is(Class::Capture))
        .filter(|n| {
            !st.ledger.ours.contains(&n.id)
                && !st.listening.contains(&n.id)
                && !st
                    .picks
                    .contains_key(&(n.is(Class::Capture), n.app_name().to_string()))
        })
        .map(|n| rules::Seen {
            id: n.id,
            app: n.app_name().to_string(),
            role: n.role.clone(),
            workspace: st
                .graph
                .stream_pid(n)
                .and_then(|pid| owners.get(&pid))
                .and_then(Option::as_deref)
                .and_then(|spots| spots.first().cloned())
                .unwrap_or_default(),
            capture: n.is(Class::Capture),
        })
        .collect();
    let sends = rules::decide(&st.cfg, &streams, &mut st.said);
    for s in sends {
        let rule = rules::describe(&st.cfg.rules[s.rule]);
        let n = s.rule + 1;
        let Some(key) = s.to else {
            log(
                st,
                "rule",
                &s.app,
                &format!("rule {n} ({rule}) no longer applies"),
            );
            exec(d, Cmd::Target(s.id, None), &format!("moving {}", s.app));
            continue;
        };
        let class = if st.cfg.rules[s.rule].input {
            Class::Source
        } else {
            Class::Sink
        };
        let Some(dev) = route::node_of(&st.cfg, &st.graph, &key, class) else {
            continue;
        };
        let (name, label) = (
            dev.name.clone(),
            route::short(&st.cfg, Some(&key), Some(dev)),
        );
        log(
            st,
            "rule",
            &s.app,
            &format!("to {label} by rule {n} ({rule})"),
        );
        exec(
            d,
            Cmd::Target(s.id, Some(name)),
            &format!("moving {}", s.app),
        );
    }
}

/// A new stream of an app you sent somewhere goes there too. Acts on the
/// stream's arrival only, so moving it again by hand sticks.
fn follow_picks(d: &Shared, st: &mut State) {
    let live: BTreeSet<u32> = st
        .graph
        .nodes
        .values()
        .filter(|n| n.is(Class::Playback) || n.is(Class::Capture))
        .map(|n| n.id)
        .collect();
    st.seen.retain(|id| live.contains(id));
    let mut moves = vec![];
    for id in &live {
        if !st.seen.insert(*id) || st.ledger.ours.contains(id) {
            continue;
        }
        let n = &st.graph.nodes[id];
        let capture = n.is(Class::Capture);
        let Some(name) = st.picks.get(&(capture, n.app_name().to_string())) else {
            continue;
        };
        let class = if capture { Class::Source } else { Class::Sink };
        let Some(dev) = st.graph.by_name(class, name) else {
            continue;
        };
        if st.graph.target(n).is_some_and(|t| t.id == dev.id) {
            continue;
        }
        let key = st.cfg.device_for(name, class == Class::Sink);
        moves.push((
            *id,
            n.app_name().to_string(),
            name.clone(),
            route::short(&st.cfg, key, Some(dev)),
        ));
    }
    for (id, app, name, label) in moves {
        log(
            st,
            "move",
            &app,
            &format!("plays on {label}, as you sent it"),
        );
        exec(d, Cmd::Target(id, Some(name)), &format!("moving {app}"));
    }
}

/// Keeps silent devices at the back of WirePlumber's fallback stack: when
/// one is ahead of a route device, hops `set-default` through the route's
/// devices and back to the configured one, which leaves them ahead and the
/// default where it was. Only while nothing plays, since every hop moves
/// what follows the default.
fn guard_fallbacks(d: &Shared, st: &mut State) {
    if st
        .guarded
        .is_some_and(|t| t.elapsed() < Duration::from_secs(30))
    {
        return;
    }
    // The hops end on the default WirePlumber's file names. Just after a
    // move that is still the old one, and would undo it.
    let conf = st.wp_stack.first();
    let elsewhere = st.moved.get(&Class::Sink).is_some_and(|(to, at)| {
        at.elapsed() < Duration::from_secs(10) && st.graph.nodes.get(to).map(|n| &n.name) != conf
    });
    let unsaved = st
        .graph
        .configured(Class::Sink)
        .is_some_and(|live| Some(live) != conf.map(String::as_str));
    if elsewhere || unsaved {
        return;
    }
    let hops: Vec<(u32, String)> = route::fallback_hops(&st.cfg, &st.graph, &st.wp_stack)
        .iter()
        .map(|n| {
            let key = st.cfg.device_for(&n.name, true);
            (n.id, route::short(&st.cfg, key, Some(n)))
        })
        .collect();
    if hops.is_empty() {
        return;
    }
    if st.graph.of(Class::Playback).any(|n| n.state == "running") {
        return;
    }
    let silent: Vec<String> = st
        .wp_stack
        .iter()
        .filter(|n| {
            st.cfg
                .device_for(n, true)
                .and_then(|k| st.cfg.device.get(k))
                .is_some_and(|dv| dv.silent)
        })
        .map(|n| {
            let key = st.cfg.device_for(n, true);
            route::short(&st.cfg, key, st.graph.by_name(Class::Sink, n))
        })
        .collect();
    st.guarded = Some(Instant::now());
    let ahead: Vec<&str> = hops[..hops.len() - 1]
        .iter()
        .map(|(_, l)| l.as_str())
        .collect();
    let why = format!(
        "{} was ahead of {} in WirePlumber's fallback list: put it behind",
        silent.join(" and "),
        ahead.join(", ")
    );
    log(st, "out", "fallback list", &why);
    for (id, label) in hops {
        exec(
            d,
            Cmd::DefaultHop(id),
            &format!("reordering the fallbacks at {label}"),
        );
    }
}

/// Clears the mute WirePlumber stored for an app: WirePlumber keeps its
/// state in memory, so editing the file would not stick. Plays a silent
/// stream under the app's name (or records one, for an input), unmutes it
/// once WirePlumber has muted it, waits for that to be saved, and stops.
/// Also unmutes the app's streams playing now.
fn unmute_stored(d: &Shared, app: &str) -> Reply {
    let mut st = d.lock();
    let q = app.trim().to_lowercase();
    let found = st
        .stored
        .iter()
        .filter(|s| s.mute)
        .find(|s| s.value.to_lowercase() == q)
        .or_else(|| {
            st.stored
                .iter()
                .filter(|s| s.mute)
                .find(|s| s.value.to_lowercase().contains(&q))
        })
        .cloned();
    let Some(entry) = found else {
        let names: Vec<&str> = st
            .stored
            .iter()
            .filter(|s| s.mute)
            .map(|s| s.value.as_str())
            .collect();
        return Reply::err(if names.is_empty() {
            "WirePlumber starts no app muted".to_string()
        } else {
            format!(
                "no app that starts muted matches `{app}` (there is {})",
                names.join(", ")
            )
        });
    };
    let live: Vec<u32> = st
        .graph
        .nodes
        .values()
        .filter(|n| n.is(Class::Playback) || n.is(Class::Capture))
        .filter(|n| n.app_name() == entry.value && st.graph.level(n).is_some_and(|l| l.mute))
        .map(|n| n.id)
        .collect();
    for id in live {
        exec(
            d,
            Cmd::Mute(id, false),
            &format!("unmuting {}", entry.value),
        );
    }
    st.ledger.apps.remove(&entry.value);
    st.asked.remove(&entry.value);
    save_state(&st);
    if d.dry {
        return Reply::said(format!(
            "dry run: would clear {}'s stored mute",
            entry.value
        ));
    }
    if !st.clearing.insert(entry.value.clone()) {
        return Reply::said(format!("already clearing {}", entry.value));
    }
    drop(st);
    let dd = d.clone();
    let name = entry.value.clone();
    std::thread::spawn(move || {
        let ok = clear_stored(&dd, &entry);
        let mut st = dd.lock();
        st.clearing.remove(&entry.value);
        let why = match ok {
            Ok(()) => "you cleared its stored mute".to_string(),
            Err(e) => format!("could not clear its stored mute: {e}"),
        };
        log(&mut st, "mute", &entry.value, &why);
        refresh(&mut st);
    });
    refresh(&mut d.lock());
    Reply::said(format!("clearing {name}'s stored mute"))
}

/// The silent stream that clears one stored mute. See [`unmute_stored`].
fn clear_stored(d: &Shared, entry: &points_core::wpstate::Stored) -> Result<(), String> {
    // One name per job: two at once would each find the other's stream.
    static JOB: AtomicU32 = AtomicU32::new(0);
    let job = JOB.fetch_add(1, Ordering::Relaxed);
    let tag = format!("points-clear-{}-{job}", std::process::id());
    let quote = |v: &str| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""));
    let props = format!(
        "{{ {}={} node.name={} media.name=\"Points clearing a stored mute\" }}",
        entry.key,
        quote(&entry.value),
        quote(&tag)
    );
    let mut cmd = std::process::Command::new("pw-cat");
    cmd.arg(if entry.input {
        "--record"
    } else {
        "--playback"
    })
    .args([
        "--raw",
        "--format",
        "s16",
        "--rate",
        "48000",
        "--channels",
        "2",
    ])
    .args(["-P", &props, "-"])
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    if entry.input {
        cmd.stdin(std::process::Stdio::null());
    } else {
        let zero = std::fs::File::open("/dev/zero").map_err(|e| e.to_string())?;
        cmd.stdin(zero);
    }
    let mut child = cmd.spawn().map_err(|e| format!("cannot run pw-cat: {e}"))?;
    let end = Instant::now() + Duration::from_secs(6);
    let mut sent = false;
    let mut first: Option<Instant> = None;
    let result = loop {
        if Instant::now() > end {
            break Err("WirePlumber did not answer in time".to_string());
        }
        if let Ok(Some(status)) = child.try_wait() {
            break Err(format!("pw-cat ended ({status})"));
        }
        let state = {
            let st = d.lock();
            st.graph
                .nodes
                .values()
                .find(|n| n.name == tag)
                .map(|n| (n.id, st.graph.level(n).is_some_and(|l| l.mute)))
        };
        if state.is_some() && first.is_none() {
            first = Some(Instant::now());
        }
        match state {
            Some((id, true)) if !sent => {
                exec(d, Cmd::Mute(id, false), "clearing a stored mute");
                sent = true;
            }
            // Unmuted and seen: WirePlumber saves its state a moment
            // after a change.
            Some((_, false)) if sent => {
                std::thread::sleep(Duration::from_millis(2500));
                break Ok(());
            }
            // Still unmuted well after it came up: WirePlumber had
            // nothing to restore.
            Some((_, false))
                if first.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) =>
            {
                break Ok(());
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Reads WirePlumber's state files now and whenever they change, and
/// reacts when what Points uses of them changed.
fn wireplumber_thread(d: Shared) {
    let dir = paths::wireplumber_dir();
    let read = |d: &Shared| {
        let nodes = std::fs::read_to_string(dir.join("default-nodes")).unwrap_or_default();
        let stack = points_core::wpstate::fallback_stack(&nodes, "audio.sink");
        let props = std::fs::read_to_string(dir.join("stream-properties")).unwrap_or_default();
        let stored = points_core::wpstate::stream_properties(&props);
        let mut st = d.lock();
        if st.wp_stack != stack || st.stored != stored {
            st.wp_stack = stack;
            st.stored = stored;
            react(d, &mut st);
        }
    };
    // On a first login the folder may not be there yet.
    let mut said = false;
    loop {
        read(&d);
        let why = crate::watch::dir(&dir, |name| {
            if name == "default-nodes" || name == "stream-properties" {
                read(&d);
            }
        });
        if !said {
            said = true;
            eprintln!("points: not watching WirePlumber's state, trying every 30s: {why}");
        }
        std::thread::sleep(Duration::from_secs(30));
    }
}

/// How muted workspaces hold their apps now: sent to the silent sink when
/// the config has one and it is in the graph, else muted.
fn hold(st: &State) -> wsmute::Hold {
    st.cfg
        .workspaces
        .sink_key(&st.cfg)
        .and_then(|k| route::node_of(&st.cfg, &st.graph, k, Class::Sink))
        .map(|n| wsmute::Hold::Send(n.name.clone()))
        .unwrap_or(wsmute::Hold::Mute)
}

/// Whether to hold a stream (again), and whether it is the first try. One
/// that PipeWire never shows held is tried twice, not on every change.
fn hold_again(st: &mut State, id: u32) -> Option<bool> {
    let tries = st.held_sent.entry(id).or_insert(0);
    if *tries >= 2 {
        return None;
    }
    *tries += 1;
    Some(*tries == 1)
}

fn mute_workspaces(d: &Shared, st: &mut State, owners: &wsmute::Owners) {
    let fresh = |at: &Instant| at.elapsed() < Duration::from_millis(1500);
    st.sent_mutes.retain(|_, (_, at)| fresh(at));
    st.sent_targets.retain(|_, (_, at)| fresh(at));
    let hold = hold(st);
    // Held where it should be: the next time it is not is news again.
    let there: Vec<u32> = st
        .graph
        .of(Class::Playback)
        .filter(|n| match &hold {
            wsmute::Hold::Send(sink) => st.graph.target(n).is_some_and(|t| t.name == *sink),
            wsmute::Hold::Mute => st.graph.level(n).is_some_and(|l| l.mute),
        })
        .map(|n| n.id)
        .collect();
    for id in there {
        st.held_sent.remove(&id);
    }
    let streams: Vec<wsmute::Stream> = st
        .graph
        .of(Class::Playback)
        .map(|n| {
            let muted = st.graph.level(n).is_some_and(|l| l.mute);
            let target = st.graph.target(n).map(|t| t.name.clone());
            let pid = st.graph.stream_pid(n);
            let forced = pid.and_then(|p| {
                if wsmute::in_muted_cgroup(p, &st.cfg.workspaces.muted_cgroups, &wsmute::Proc) {
                    Some(wsmute::ForcedHold::Cgroup)
                } else if st.cfg.workspaces.mute_xvfb && wsmute::under_xvfb(p, &wsmute::Proc) {
                    Some(wsmute::ForcedHold::Xvfb)
                } else {
                    None
                }
            });
            wsmute::Stream {
                id: n.id,
                app: n.app_name().to_string(),
                pid,
                // What was just sent, until PipeWire says it happened.
                muted: match st.sent_mutes.get(&n.id) {
                    Some((want, _)) if *want != muted => *want,
                    _ => muted,
                },
                target: match st.sent_targets.get(&n.id) {
                    Some((Some(to), _)) => Some(to.clone()),
                    // Sent back: wherever it is, it is not held there.
                    Some((None, _)) => None,
                    None => target,
                },
                forced,
            }
        })
        .collect();
    let live: BTreeSet<u32> = streams.iter().map(|s| s.id).collect();
    st.listening.retain(|id| live.contains(id));
    st.quiet.retain(|id| live.contains(id));
    let apps_before = st.ledger.apps.clone();
    let acts = wsmute::reconcile_with(
        &streams,
        owners,
        &st.muted,
        &hold,
        &st.listening,
        &mut st.ledger,
    );
    let ours = &st.ledger.ours;
    st.held_sent.retain(|id, _| ours.contains(id));
    let sink_label = match &hold {
        wsmute::Hold::Send(name) => {
            let key = st.cfg.device_for(name, true);
            route::short(&st.cfg, key, st.graph.by_name(Class::Sink, name))
        }
        wsmute::Hold::Mute => String::new(),
    };
    for a in acts {
        match a {
            wsmute::Act::Mute { id, app, why } => {
                let Some(first) = hold_again(st, id) else {
                    continue;
                };
                st.sent_mutes.insert(id, (true, Instant::now()));
                if first {
                    log(st, "mute", &app, why.as_reason_str());
                }
                exec(d, Cmd::Mute(id, true), &format!("muting {app}"));
            }
            wsmute::Act::Unmute { id, app } => {
                st.sent_mutes.insert(id, (false, Instant::now()));
                log(st, "mute", &app, "unmuted: Points muted it before");
                exec(d, Cmd::Mute(id, false), &format!("unmuting {app}"));
            }
            wsmute::Act::Send { id, app, to, why } => {
                let Some(first) = hold_again(st, id) else {
                    continue;
                };
                st.sent_targets
                    .insert(id, (Some(to.clone()), Instant::now()));
                if !st.quiet.remove(&id) && first {
                    log(
                        st,
                        "ws",
                        &app,
                        &format!("sent to {sink_label}: {}", why.as_reason_str()),
                    );
                }
                exec(d, Cmd::Target(id, Some(to)), &format!("holding {app}"));
            }
            wsmute::Act::Return { id, app } => {
                st.sent_targets.insert(id, (None, Instant::now()));
                if st.listening.contains(&id) {
                    st.quiet.insert(id);
                } else {
                    let has_window = st
                        .graph
                        .nodes
                        .get(&id)
                        .and_then(|n| st.graph.stream_pid(n))
                        .and_then(|pid| owners.get(&pid))
                        .and_then(Option::as_deref)
                        .is_some();
                    log(
                        st,
                        "ws",
                        &app,
                        if has_window {
                            "back to the default: off the muted workspace"
                        } else {
                            "back to the default: no longer held"
                        },
                    );
                }
                // Back where you sent the app, else to the default.
                let to = st.picks.get(&(false, app.clone())).cloned();
                exec(d, Cmd::Target(id, to), &format!("letting {app} go"));
            }
        }
    }
    if st.ledger.apps != apps_before {
        save_state(st);
    }
}

/// Plays held apps on the real output while you hold to listen.
fn listen(d: &Shared, app: Option<&str>, on: bool) -> Reply {
    let mut st = d.lock();
    let snap = snapshot(&st);
    let ids: Vec<(u32, String)> = match app {
        Some(q) => match model::find_app(&snap.apps, q) {
            Some(a) => vec![(a.id, a.app.clone())],
            None => return Reply::err(format!("no app matches `{q}`")),
        },
        None => snap
            .apps
            .iter()
            .filter(|a| a.held || a.listening)
            .map(|a| (a.id, a.app.clone()))
            .collect(),
    };
    if on && ids.is_empty() {
        return Reply::said("nothing is held");
    }
    let names: Vec<String> = ids.iter().map(|(_, n)| n.clone()).collect();
    for (id, _) in &ids {
        if on {
            st.listening.insert(*id);
        } else {
            st.listening.remove(id);
        }
    }
    react(d, &mut st);
    Reply::said(format!(
        "{} {}",
        names.join(", "),
        if on { "plays for now" } else { "held again" }
    ))
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Saved {
    #[serde(default)]
    muted_workspaces: Option<Vec<String>>,
    #[serde(default)]
    muted_apps: BTreeSet<String>,
    /// Apps sent to a device: app name to `node.name`. Until 0.5 this held
    /// recording apps' inputs too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    app_outputs: BTreeMap<String, String>,
    /// Recording apps sent to an input.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    app_inputs: BTreeMap<String, String>,
    /// Apps muted through Points at your word.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    asked_mutes: BTreeSet<String>,
    /// Music apps ducked, with the volume they are owed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ducked_apps: points_core::duck::Owed,
}

impl Saved {
    /// The picks, with an input an older Points kept among the outputs put
    /// where it belongs.
    fn picks(&self, cfg: &Config) -> Picks {
        let is_input = |node: &str| {
            node.starts_with("alsa_input.")
                || node.starts_with("bluez_input.")
                || (cfg.device_for(node, false).is_some() && cfg.device_for(node, true).is_none())
        };
        let mut picks = Picks::new();
        for (app, node) in &self.app_outputs {
            picks.insert((is_input(node), app.clone()), node.clone());
        }
        for (app, node) in &self.app_inputs {
            picks.insert((true, app.clone()), node.clone());
        }
        picks
    }
}

fn save_state(st: &State) {
    let side = |input: bool| {
        st.picks
            .iter()
            .filter(|((i, _), _)| *i == input)
            .map(|((_, app), node)| (app.clone(), node.clone()))
            .collect()
    };
    let saved = Saved {
        muted_workspaces: Some(st.muted.iter().cloned().collect()),
        muted_apps: st.ledger.apps.clone(),
        app_outputs: side(false),
        app_inputs: side(true),
        asked_mutes: st.asked.clone(),
        ducked_apps: st.owed.clone(),
    };
    if let Ok(text) = serde_json::to_string_pretty(&saved) {
        let _ = st.disk.send(Disk::State(text));
    }
}

/// The saved state, else what workspace-mute.py left behind, else the
/// config's.
fn load_state(cfg: &Config) -> Saved {
    if let Some(mut s) = std::fs::read_to_string(paths::state_file())
        .ok()
        .and_then(|t| serde_json::from_str::<Saved>(&t).ok())
    {
        if s.muted_workspaces.is_none() {
            s.muted_workspaces = Some(cfg.workspaces.muted.clone());
        }
        return s;
    }
    let old = paths::legacy_workspace_mute_dir();
    let ws: BTreeSet<String> = match std::fs::read_to_string(old.join("workspaces")) {
        Ok(t) => t
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
        Err(_) => cfg.workspaces.muted.iter().cloned().collect(),
    };
    let apps: BTreeSet<String> = std::fs::read_to_string(old.join("muted-apps.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    Saved {
        muted_workspaces: Some(ws.into_iter().collect()),
        muted_apps: apps,
        ..Saved::default()
    }
}

/// Starts `points-board`, preferring the one installed next to `points`,
/// at most every 5 seconds.
fn start_board(d: &Shared, st: &mut State) {
    if !d.board
        || st
            .board_started
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    {
        return;
    }
    st.board_started = Some(Instant::now());
    let local = paths::exe()
        .as_ref()
        .and_then(|e| e.parent())
        .map(|dir| dir.join("points-board"))
        .filter(|p| p.exists());
    let bin = local
        .map(|p| p.into_os_string())
        .unwrap_or_else(|| "points-board".into());
    let mut cmd = std::process::Command::new(&bin);
    cmd.stdin(std::process::Stdio::null());
    for (var, value) in st.session.as_ref().map(Session::vars).into_iter().flatten() {
        match value {
            Some(v) => cmd.env(var, v),
            None => cmd.env_remove(var),
        };
    }
    if let Some(dir) = std::env::var_os("POINTS_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        cmd.env(
            "BAR_ANCHOR_RUNTIME_DIR",
            std::path::PathBuf::from(dir).join("bar-anchor"),
        );
    }
    std::thread::spawn(move || {
        if let Ok(f) = paths::open_log(&paths::board_log())
            && let Ok(f2) = f.try_clone()
        {
            cmd.stdout(f).stderr(f2);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(e) => eprintln!("points: cannot start {}: {e}", bin.to_string_lossy()),
        }
    });
}

/// Delivers a show or toggle to the drawer, starting it when none is
/// connected.
fn to_board(d: &Shared, st: &mut State, ev: Event, session: Option<Session>) {
    if session.is_some() {
        st.session = session;
    }
    if !st.boards.is_empty() {
        if !st.board_open && matches!(ev, Event::Show { .. } | Event::Toggle { .. }) {
            let snap_ev = event_line(&Event::Snapshot {
                snapshot: Box::new(snapshot(st)),
            });
            if broadcast(&mut st.boards, &snap_ev) > 0 {
                st.last_snapshot = snap_ev;
            }
        }
        if broadcast(&mut st.boards, &event_line(&ev)) > 0 {
            return;
        }
        clear_board_if_empty(st);
    }
    let show = match ev {
        Event::Toggle { anchor, view } | Event::Show { anchor, view } => {
            Event::Show { anchor, view }
        }
        other => other,
    };
    if matches!(show, Event::Hide) {
        return;
    }
    st.pending_show = Some(show);
    st.board_started = None;
    start_board(d, st);
}

fn subscribe(d: &Shared, kind: SubKind, w: Stream) -> Option<u64> {
    let mut st = d.lock();
    st.next_sub += 1;
    let id = st.next_sub;
    let sub = Sub::new(id, w);
    match kind {
        SubKind::Board => {
            let snap_ev = event_line(&Event::Snapshot {
                snapshot: Box::new(snapshot(&st)),
            });
            let mut ok = sub.send(&snap_ev);
            if let Some(p) = st.pending_show.take() {
                ok &= sub.send(&event_line(&p));
            }
            // A pop-up from a while ago would be out of date.
            if let Some((p, at)) = st.pending_osd.take()
                && at.elapsed() < Duration::from_secs(3)
            {
                ok &= sub.send(&event_line(&p));
            }
            ok.then(|| {
                st.last_snapshot = snap_ev;
                st.boards.push(sub);
            })?;
        }
        SubKind::Bar => {
            let line = serde_json::to_string(&points_core::bar::line(&snapshot(&st), &st.cfg.bar))
                .unwrap_or_default();
            if !sub.send(&line) {
                return None;
            }
            // `last_bar` is what every bar shows. While none listened it
            // went stale, and a later change back to it would go unsaid.
            if line != st.last_bar {
                broadcast(&mut st.bars, &line);
                st.last_bar = line;
            }
            st.bars.push(sub);
        }
    }
    Some(id)
}

fn unsubscribe(d: &Shared, id: u64) {
    let mut st = d.lock();
    st.bars.retain(|s| s.id != id);
    st.boards.retain(|s| s.id != id);
    clear_board_if_empty(&mut st);
}

fn retire(d: &Shared) -> ! {
    let started = Instant::now();
    {
        let mut st = d.lock();
        broadcast(&mut st.boards, &event_line(&Event::Quit));
    }
    let _ = wait_for_worker(&d.worker_pending, Duration::from_secs(3));
    flush(d);
    if let Some(left) = Duration::from_millis(200).checked_sub(started.elapsed()) {
        std::thread::sleep(left);
    }
    std::process::exit(0);
}

/// What a volume or mute request acts on: its id, its name, its volume
/// and whether it is muted (pending ones first), and the endpoint when it is
/// a device rather than an app.
#[derive(Debug)]
struct Resolved {
    id: u32,
    name: String,
    volume: Option<f64>,
    muted: bool,
    endpoint: Option<Endpoint>,
}

/// The endpoint or stream a target means, with its current volume (a
/// pending one first) and mute, resolved directly from the graph without
/// building a full snapshot or walking `/proc`.
fn resolve(st: &State, target: Target) -> Result<Resolved, String> {
    let (ep, id, name, vol, muted) = match target {
        Target::Output => {
            let n = st.graph.current(Class::Sink).ok_or("no output device")?;
            let e = model::endpoint_for(&st.cfg, &st.graph, &st.present, n, Class::Sink);
            let (id, name, vol, muted) = (e.id, e.label.clone(), e.volume, e.muted);
            (Some(e), id, name, vol, muted)
        }
        Target::Input => {
            let n = st.graph.current(Class::Source).ok_or("no input device")?;
            let e = model::endpoint_for(&st.cfg, &st.graph, &st.present, n, Class::Source);
            let (id, name, vol, muted) = (e.id, e.label.clone(), e.volume, e.muted);
            (Some(e), id, name, vol, muted)
        }
        Target::Node { id } => {
            let n = st
                .graph
                .nodes
                .get(&id)
                .ok_or_else(|| format!("nothing has the id {id}"))?;
            match n.class {
                Some(class @ (Class::Sink | Class::Source)) => {
                    let e = model::endpoint_for(&st.cfg, &st.graph, &st.present, n, class);
                    let (id, name, vol, muted) = (e.id, e.label.clone(), e.volume, e.muted);
                    (Some(e), id, name, vol, muted)
                }
                Some(Class::Playback | Class::Capture) => {
                    let lvl = st.graph.level(n);
                    (
                        None,
                        n.id,
                        n.app_name().to_string(),
                        lvl.as_ref().and_then(|l| l.volume()),
                        lvl.is_some_and(|l| l.mute),
                    )
                }
                None => return Err(format!("nothing has the id {id}")),
            }
        }
    };
    let vol = match st.pending.get(&id) {
        Some((v, at)) if at.elapsed() < Duration::from_millis(1500) => Some(*v),
        _ => vol,
    };
    let muted = match st.pending_mutes.get(&id) {
        Some((m, at)) if at.elapsed() < Duration::from_millis(1500) => *m,
        _ => muted,
    };
    Ok(Resolved {
        id,
        name,
        volume: vol,
        muted,
        endpoint: ep,
    })
}

fn volume(d: &Shared, target: Target, change: Change, show: bool) -> Reply {
    let mut st = d.lock();
    let Resolved {
        id,
        name,
        volume: vol,
        muted,
        endpoint: ep,
    } = match resolve(&st, target) {
        Ok(r) => r,
        Err(e) => return Reply::err(e),
    };
    // Never past the config's most by a key or slider, but a device
    // someone boosted elsewhere can still come down from there.
    let cur = vol.unwrap_or(0.0);
    let ceiling = (st.cfg.volume.max.max(1) as f64 / 100.0).max(cur);
    let next = change.apply(cur, ceiling);
    st.pending.insert(id, (next, Instant::now()));
    exec(d, Cmd::Volume(id, next), &format!("setting {name}"));
    // A key that turns it up while muted means "I want to hear it".
    let unmute = muted && matches!(change, Change::Step { by } if by > 0);
    if unmute {
        st.pending_mutes.insert(id, (false, Instant::now()));
        exec(d, Cmd::Mute(id, false), &format!("unmuting {name}"));
    }
    if show && let Some(e) = ep {
        let o = Osd {
            value: Some(next),
            muted: muted && !unmute,
            ..osd_for(&e, "")
        };
        osd(d, &mut st, o);
    }
    Reply::said(format!("{name} {:.0}%", next * 100.0))
}

fn mute(d: &Shared, target: Target, on: Option<bool>, show: bool) -> Reply {
    let mut st = d.lock();
    let Resolved {
        id,
        name,
        volume: vol,
        muted,
        endpoint: ep,
    } = match resolve(&st, target) {
        Ok(r) => r,
        Err(e) => return Reply::err(e),
    };
    let on = on.unwrap_or(!muted);
    st.pending_mutes.insert(id, (on, Instant::now()));
    let done = exec_asked(d, Cmd::Mute(id, on), &format!("muting {name}"));
    drop(st);
    // Never say a mic is muted before it is.
    if let Err(e) = outcome(done) {
        let what = if on { "mute" } else { "unmute" };
        return Reply::err(format!("could not {what} {name}: {e}"));
    }
    let mut st = d.lock();
    // An app's mute WirePlumber keeps for its next stream: in the ledger,
    // so the drawer can say it was you.
    if ep.is_none() {
        let changed = if on {
            st.asked.insert(name.clone())
        } else {
            st.asked.remove(&name)
        };
        if changed {
            save_state(&st);
        }
    }
    if ep.is_some() {
        log(
            &mut st,
            "mute",
            &name,
            if on { "you muted it" } else { "you unmuted it" },
        );
        refresh(&mut st);
    }
    if show && let Some(e) = ep {
        let o = Osd {
            value: vol,
            muted: on,
            ..osd_for(&e, "")
        };
        osd(d, &mut st, o);
    }
    Reply::said(format!("{name} {}", if on { "muted" } else { "unmuted" }))
}

fn pick(d: &Shared, input: bool, name: &str) -> Reply {
    let mut st = d.lock();
    let snap = snapshot(&st);
    let list = if input { &snap.inputs } else { &snap.outputs };
    let Some(e) = model::find(list, name) else {
        let names: Vec<&str> = list.iter().map(|e| e.label.as_str()).collect();
        return Reply::err(format!(
            "no {} matches `{name}` (there is {})",
            if input { "input" } else { "output" },
            names.join(", ")
        ));
    };
    let e = e.clone();
    let done = set_default(d, &mut st, &e, input, "you picked it");
    drop(st);
    switched(e.label, done)
}

/// The reply to a pick, once PipeWire took it.
fn switched(label: String, done: mpsc::Receiver<Result<(), String>>) -> Reply {
    match outcome(done) {
        Ok(()) => Reply::said(label),
        Err(e) => Reply::err(format!("could not switch to {label}: {e}")),
    }
}

fn set_default(
    d: &Shared,
    st: &mut State,
    e: &Endpoint,
    input: bool,
    why: &str,
) -> mpsc::Receiver<Result<(), String>> {
    let class = if input { Class::Source } else { Class::Sink };
    st.before_meeting.remove(&class);
    st.moved.insert(class, (e.id, Instant::now()));
    if !input {
        st.picked_silent = e.silent;
    }
    log(st, if input { "in" } else { "out" }, &e.label, why);
    let done = exec_asked(
        d,
        Cmd::Default(e.id, class),
        &format!("picking {}", e.label),
    );
    if !input {
        let mut note = String::new();
        if e.present == Some(false) {
            note = format!("{} is off", e.label);
        } else if e.silent {
            note = "plays to nowhere".into();
        }
        osd(d, st, osd_for(e, &note));
    }
    done
}

/// The next present output (or input) after the default, skipping silent
/// ones.
fn cycle(d: &Shared, input: bool) -> Reply {
    let mut st = d.lock();
    let snap = snapshot(&st);
    let list = if input { &snap.inputs } else { &snap.outputs };
    let usable: Vec<&Endpoint> = list
        .iter()
        .filter(|e| !e.silent && e.present != Some(false))
        .collect();
    if usable.is_empty() {
        return Reply::err("nothing to switch to");
    }
    let at = usable.iter().position(|e| e.default);
    let next = usable[at.map(|i| (i + 1) % usable.len()).unwrap_or(0)].clone();
    let done = set_default(d, &mut st, &next, input, "you switched to it");
    drop(st);
    switched(next.label, done)
}

/// Sends one app's stream to a device, or back to the default, and
/// remembers it for the app's next stream.
fn move_stream(d: &Shared, app: &str, to: Option<&str>) -> Reply {
    let mut st = d.lock();
    let snap = snapshot(&st);
    let Some(a) = model::find_app(&snap.apps, app) else {
        let names: Vec<&str> = snap.apps.iter().map(|a| a.app.as_str()).collect();
        return Reply::err(if names.is_empty() {
            format!("no app matches `{app}`: nothing is playing or recording")
        } else {
            format!("no app matches `{app}` (there is {})", names.join(", "))
        });
    };
    let a = a.clone();
    let to = to
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("default"));
    let Some(to) = to else {
        st.picks.remove(&(a.capture, a.app.clone()));
        save_state(&st);
        log(&mut st, "move", &a.app, "you let it follow the default");
        exec(d, Cmd::Target(a.id, None), &format!("moving {}", a.app));
        refresh(&mut st);
        return Reply::said(format!("{} follows the default", a.app));
    };
    let list = if a.capture {
        &snap.inputs
    } else {
        &snap.outputs
    };
    let Some(e) = model::find(list, to) else {
        let names: Vec<&str> = list.iter().map(|e| e.label.as_str()).collect();
        return Reply::err(format!(
            "no {} matches `{to}` (there is {})",
            if a.capture { "input" } else { "output" },
            names.join(", ")
        ));
    };
    st.picks.insert((a.capture, a.app.clone()), e.name.clone());
    save_state(&st);
    log(
        &mut st,
        "move",
        &a.app,
        &format!("you sent it to {}", e.label),
    );
    exec(
        d,
        Cmd::Target(a.id, Some(e.name.clone())),
        &format!("moving {}", a.app),
    );
    refresh(&mut st);
    Reply::said(format!("{} \u{2192} {}", a.app, e.label))
}

fn mute_workspace(d: &Shared, ws: Option<String>, force_on: Option<bool>) -> Reply {
    let Some(ws) = ws.or_else(hypr::active_workspace) else {
        return Reply::err("no workspace given, and the compositor did not say which is focused");
    };
    let mut st = d.lock();
    let on = force_on.unwrap_or(!st.muted.contains(&ws));
    let changed = if on {
        st.muted.insert(ws.clone())
    } else {
        st.muted.remove(&ws)
    };
    if !changed {
        return Reply::said(format!(
            "Workspace {ws} {}",
            if on { "is muted" } else { "plays sound again" }
        ));
    }
    save_state(&st);
    let what = format!("workspace {ws}");
    log(
        &mut st,
        "ws",
        &what,
        if on { "you muted it" } else { "you unmuted it" },
    );
    let note = format!(
        "Muted: {}",
        if st.muted.is_empty() {
            "none".to_string()
        } else {
            st.muted.iter().cloned().collect::<Vec<_>>().join(", ")
        }
    );
    let o = Osd {
        icon: "speaker".into(),
        title: format!("Workspace {ws}"),
        value: None,
        muted: on,
        note,
    };
    osd(d, &mut st, o);
    react(d, &mut st);
    Reply::said(format!(
        "Workspace {ws} {}",
        if on { "is muted" } else { "plays sound again" }
    ))
}

fn handle(d: Shared, stream: Stream) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut writer = stream;
    let mut lines = BufReader::new(read_half).lines();
    while let Some(Ok(line)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::err(format!("bad request: {e}")))
                        .unwrap_or_default(),
                );
                continue;
            }
        };
        let saves = matches!(
            req,
            Request::Mute { .. }
                | Request::Pick { .. }
                | Request::Cycle { .. }
                | Request::Move { .. }
                | Request::Unmute { .. }
                | Request::MuteWorkspace { .. }
                | Request::Hardware { .. }
        );
        let mut reply = match req {
            Request::Ping => Reply {
                version: Some(points_core::version()),
                stale: paths::exe_replaced(),
                ..Reply::ok()
            },
            Request::Quit => {
                let _ = send_line(
                    &mut writer,
                    &serde_json::to_string(&Reply::ok()).unwrap_or_default(),
                );
                retire(&d);
            }
            Request::Presence { open } => {
                let mut st = d.lock();
                st.board_open = open && !st.boards.is_empty();
                if st.board_open {
                    let ev = event_line(&Event::Snapshot {
                        snapshot: Box::new(snapshot(&st)),
                    });
                    if ev != st.last_snapshot {
                        if broadcast(&mut st.boards, &ev) > 0 {
                            st.last_snapshot = ev;
                        } else {
                            clear_board_if_empty(&mut st);
                        }
                    }
                } else {
                    st.last_snapshot.clear();
                }
                Reply::ok()
            }
            Request::Snapshot => Reply {
                snapshot: Some(Box::new(snapshot(&d.lock()))),
                ..Reply::ok()
            },
            Request::Subscribe { kind, .. } => {
                let _ = writer.set_write_timeout(Some(Duration::from_secs(2)));
                let Some(id) = subscribe(&d, kind, writer) else {
                    return;
                };
                while let Some(Ok(_)) = lines.next() {}
                unsubscribe(&d, id);
                return;
            }
            Request::Toggle {
                anchor,
                session,
                view,
            } => {
                let mut st = d.lock();
                to_board(&d, &mut st, Event::Toggle { anchor, view }, session);
                Reply::ok()
            }
            Request::Show {
                anchor,
                session,
                view,
            } => {
                let mut st = d.lock();
                to_board(&d, &mut st, Event::Show { anchor, view }, session);
                Reply::ok()
            }
            Request::Hide => {
                let mut st = d.lock();
                st.pending_show = None;
                broadcast(&mut st.boards, &event_line(&Event::Hide));
                Reply::ok()
            }
            Request::Volume {
                target,
                change,
                osd,
            } => volume(&d, target, change, osd),
            Request::Mute { target, on, osd } => mute(&d, target, on, osd),
            Request::Pick { input, name } => pick(&d, input, &name),
            Request::Cycle { input } => cycle(&d, input),
            Request::Move { app, to } => move_stream(&d, &app, to.as_deref()),
            Request::Listen { app, on } => listen(&d, app.as_deref(), on),
            Request::Unmute { app } => unmute_stored(&d, &app),
            Request::MuteWorkspace { workspace, on } => mute_workspace(&d, workspace, on),
            Request::Open { session, view } => {
                let _ = d.hw_tx.send(crate::hardware::HwCmd::RefreshArctis);
                let mut st = d.lock();
                to_board(&d, &mut st, Event::Open { view }, session);
                Reply::ok()
            }
            Request::Hardware { action } => {
                let (tx, rx) = mpsc::channel();
                let _ = d.hw_tx.send(crate::hardware::HwCmd::Apply(action, tx));
                match rx.recv_timeout(Duration::from_secs(8)) {
                    Ok(Ok(said)) => Reply::said(said),
                    Ok(Err(e)) => Reply::err(e),
                    Err(_) => Reply::err("hardware control did not answer in time"),
                }
            }
        };
        if saves {
            flush(&d);
        }
        reply.stale |= paths::exe_replaced();
        if !send_line(
            &mut writer,
            &serde_json::to_string(&reply).unwrap_or_default(),
        ) {
            return;
        }
    }
}

/// True when `newer` supersedes `older` in the worker queue.
/// `DefaultHop` entries are ordered fallback-stack steps and are never dropped.
fn supersedes(older: &Cmd, newer: &Cmd) -> bool {
    match (older, newer) {
        (Cmd::Volume(a, _), Cmd::Volume(b, _)) => a == b,
        (Cmd::Mute(a, _), Cmd::Mute(b, _)) => a == b,
        (Cmd::Target(a, _), Cmd::Target(b, _)) => a == b,
        (Cmd::Default(_, a), Cmd::Default(_, b)) => a == b,
        _ => false,
    }
}

/// Drains immediately available pending commands after `first`, keeping only
/// the latest command for each independent target/property, and returns the
/// total number of dequeued entries.
fn drain_coalesced(first: Job, rx: &mpsc::Receiver<Job>) -> (Vec<Job>, usize) {
    let mut batch = vec![first];
    let mut drained = 1;
    while let Ok(next) = rx.try_recv() {
        drained += 1;
        batch.retain(|older| !supersedes(&older.cmd, &next.cmd));
        batch.push(next);
    }
    (batch, drained)
}

/// Runs `wpctl` calls one at a time, off the lock.
fn worker(d: Shared, rx: mpsc::Receiver<Job>) {
    while let Ok(first) = rx.recv() {
        let (batch, drained) = drain_coalesced(first, &rx);
        for job in batch {
            let mut went = pw::run(&job.cmd);
            if job.again && went.is_err() {
                std::thread::sleep(Duration::from_millis(300));
                went = pw::run(&job.cmd);
            }
            if let Err(e) = &went {
                eprintln!("points: {}: {e}", job.what);
                failed(&d, &job.cmd, e);
            }
            if let Some(done) = job.done {
                let _ = done.send(went);
            }
        }
        worker_mark(&d.worker_pending, -(drained as isize));
    }
}

/// PipeWire went away. What it says next is a new graph, where an old id
/// can be something else.
fn forget_graph(st: &mut State) {
    st.live = false;
    st.live_since = None;
    st.graph = Graph::new();
    st.present.clear();
    st.had.clear();
    st.ledger.ours.clear();
    st.seen.clear();
    st.said.clear();
    // Their volumes stay owed by app name.
    st.ducked.clear();
    st.moved.clear();
    st.pending.clear();
    st.pending_mutes.clear();
    st.sent_mutes.clear();
    st.sent_targets.clear();
    st.held_sent.clear();
    st.listening.clear();
    st.quiet.clear();
}

fn graph_thread(d: Shared) {
    loop {
        let why = pw::monitor(|batch| {
            let mut st = d.lock();
            let first = !st.live;
            let changed = st.graph.apply_raw(&batch);
            st.live = true;
            if first {
                st.live_since = Some(Instant::now());
            }
            if first || changed {
                react(&d, &mut st);
            }
        });
        eprintln!("points: {why}; reading PipeWire again in 2s");
        {
            let mut st = d.lock();
            forget_graph(&mut st);
            refresh(&mut st);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn windows_thread(d: Shared) {
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        hypr::watch(move || {
            let _ = tx.send(());
        })
    });
    while rx.recv().is_ok() {
        // A burst of events (a workspace of windows moving) is one look.
        std::thread::sleep(Duration::from_millis(50));
        while rx.try_recv().is_ok() {}
        let Some(windows) = hypr::clients() else {
            continue;
        };
        let mut st = d.lock();
        if st.windows != windows {
            st.windows = windows;
            react(&d, &mut st);
        }
    }
}

/// A device heard of again as it was before nobody said: no change, so no
/// move.
fn unpark(st: &mut State) {
    let heard: Vec<(String, bool)> = st.heard.iter().map(|(k, on)| (k.clone(), *on)).collect();
    for (k, on) in heard {
        if st.parked.remove(&k) == Some(on)
            && let Some(p) = st.present.get_mut(&k)
            && p.is_none()
        {
            *p = Some(on);
        }
    }
}

/// Updates ALSA hardware state and notifies open boards/bars when it changes.
fn hw_watch_thread(d: Shared) {
    crate::hardware::watch(|scarlett, yeti| {
        let mut st = d.lock();
        if st.hardware.scarlett != scarlett || st.hardware.yeti != yeti {
            st.hardware.scarlett = scarlett;
            st.hardware.yeti = yeti;
            refresh(&mut st);
        }
    });
}

/// Runs hardware mixer changes and Coupler Arctis snapshot refreshes off the lock.
fn hw_worker(d: Shared, rx: mpsc::Receiver<crate::hardware::HwCmd>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            crate::hardware::HwCmd::RefreshArctis => {
                let arctis = crate::hardware::fetch_arctis();
                let mut st = d.lock();
                if st.hardware.arctis != arctis {
                    st.hardware.arctis = arctis;
                    refresh(&mut st);
                }
            }
            crate::hardware::HwCmd::Apply(action, reply) => {
                let cur = d.lock().hardware.clone();
                let res = crate::hardware::apply(&action, d.dry, &cur);
                match res {
                    Ok((said, next)) => {
                        let mut st = d.lock();
                        st.hardware = next;
                        log(&mut st, "hw", &said, "hardware control");
                        refresh(&mut st);
                        let _ = reply.send(Ok(said));
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
        }
    }
}

fn presence_thread(d: Shared) {
    let (coupler, fallback, every, wanted) = {
        let st = d.lock();
        let wanted = st
            .cfg
            .device
            .values()
            .any(|dv| dv.present == Presence::Headset);
        (
            !st.cfg.presence.coupler.is_empty(),
            st.cfg.presence.fallback.clone(),
            st.cfg.fallback_every(),
            wanted,
        )
    };
    if !wanted {
        d.lock().source = "none".into();
        return;
    }
    let dd = d.clone();
    presence::run(coupler, fallback, every, move |heard| {
        let mut st = dd.lock();
        let changed = match heard {
            Heard::Source(s) => {
                let changed = st.source != s;
                if changed && s == "fallback" {
                    log(
                        &mut st,
                        "probe",
                        "fallback",
                        "Coupler is away: asking headsetcontrol",
                    );
                } else if changed && s == "coupler" {
                    log(
                        &mut st,
                        "probe",
                        "coupler",
                        "hearing the headset from Coupler",
                    );
                } else if changed {
                    log(
                        &mut st,
                        "probe",
                        "nothing",
                        "Coupler is away, with no fallback: whether the headset is on is not known",
                    );
                }
                if changed && s == "none" {
                    let old = std::mem::take(&mut st.heard);
                    st.parked.extend(old);
                }
                st.source = s;
                changed
            }
            Heard::Devices(list) => {
                let cfg = st.cfg.clone();
                let changed = points_core::coupler::hear(&cfg, &mut st.heard, &list);
                unpark(&mut st);
                let _ = dd.hw_tx.send(crate::hardware::HwCmd::RefreshArctis);
                changed
            }
            Heard::Probe(on) => {
                let keys: Vec<String> = st
                    .cfg
                    .device
                    .iter()
                    .filter(|(_, dv)| dv.present == Presence::Headset)
                    .map(|(k, _)| k.clone())
                    .collect();
                let mut changed = false;
                for k in keys {
                    changed |= st.heard.insert(k, on) != Some(on);
                }
                unpark(&mut st);
                changed
            }
        };
        if changed {
            react(&dd, &mut st);
        }
    });
}

/// `points daemon`.
pub fn run() -> Result<i32> {
    let (cfg, cfg_error) = Config::load();
    if let Some(e) = &cfg_error {
        eprintln!("points: {e}; using the defaults");
    }
    let Some(lock) = Listener::lock()? else {
        eprintln!(
            "points: {}",
            points_core::transport::AlreadyRunning(paths::socket_path())
        );
        return Ok(points_core::transport::ALREADY_RUNNING);
    };
    let saved = load_state(&cfg);
    let picks = saved.picks(&cfg);
    let muted: BTreeSet<String> = saved
        .muted_workspaces
        .unwrap_or_default()
        .into_iter()
        .collect();
    let (tx, rx) = mpsc::channel();
    let (hw_tx, hw_rx) = mpsc::channel();
    let (cards, cards_rx) = mpsc::channel();
    let (disk, disk_rx) = mpsc::channel();
    let worker_pending = Arc::new((Mutex::new(0usize), Condvar::new()));
    let flag = |v: &str| std::env::var_os(v).is_some_and(|x| !x.is_empty() && x != "0");
    let d: Shared = Arc::new(Daemon {
        state: Mutex::new(State {
            cfg,
            cfg_error,
            graph: Graph::new(),
            live: false,
            live_since: None,
            heard: HeardMap::new(),
            source: "none".into(),
            present: Present::new(),
            had: route::Nodes::new(),
            parked: HeardMap::new(),
            windows: Windows::new(),
            ledger: Ledger {
                ours: BTreeSet::new(),
                apps: saved.muted_apps,
            },
            muted,
            picks,
            seen: BTreeSet::new(),
            said: points_core::rules::Said::new(),
            asked: saved.asked_mutes,
            on_air: false,
            upcoming: None,
            hardware: points_core::hardware::HardwareState::default(),
            before_meeting: BTreeMap::new(),
            ducked: points_core::duck::Now::new(),
            owed: saved.ducked_apps,
            stored: vec![],
            clearing: BTreeSet::new(),
            wp_stack: vec![],
            guarded: None,
            log: journal::read(&paths::route_log(), journal::KEEP).into(),
            picked_silent: false,
            moved: BTreeMap::new(),
            pending: BTreeMap::new(),
            pending_mutes: BTreeMap::new(),
            sent_mutes: BTreeMap::new(),
            sent_targets: BTreeMap::new(),
            held_sent: BTreeMap::new(),
            listening: BTreeSet::new(),
            quiet: BTreeSet::new(),
            bars: vec![],
            boards: vec![],
            board_open: false,
            pending_show: None,
            pending_osd: None,
            board_started: None,
            session: Session::current(),
            last_bar: String::new(),
            last_snapshot: String::new(),
            next_sub: 0,
            disk,
        }),
        cmds: tx,
        hw_tx,
        cards,
        worker_pending,
        board: !flag("POINTS_NO_BOARD"),
        dry: flag("POINTS_DRY_RUN"),
    });
    std::thread::spawn(move || disk_thread(disk_rx));
    {
        let d = d.clone();
        std::thread::spawn(move || worker(d, rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || card_thread(d, cards_rx));
    }
    let listener = Listener::bind_locked(lock)?;
    {
        let st = d.lock();
        eprintln!(
            "points: {} (muted workspaces: {})",
            points_core::version(),
            st.muted.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
    {
        let d = d.clone();
        std::thread::spawn(move || hw_worker(d, hw_rx));
    }
    {
        let d = d.clone();
        std::thread::spawn(move || hw_watch_thread(d));
    }
    for f in [
        graph_thread,
        windows_thread,
        presence_thread,
        wireplumber_thread,
        logbook_thread,
        timetable_thread,
    ] {
        let d = d.clone();
        std::thread::spawn(move || f(d));
    }
    loop {
        match listener.accept() {
            Ok(stream) => {
                let d = d.clone();
                std::thread::spawn(move || handle(d, stream));
            }
            Err(e) => {
                eprintln!("points: accept: {e}");
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> State {
        let cfg = Config::parse(
            "[device.desk]\nname = \"Desk\"\nsink = [\"*Scarlett*Line1__sink\"]\n\
             [device.arctis]\nname = \"Arctis\"\nsink = [\"*Arctis*\"]\n\
             [device.yeti]\nname = \"Yeti X\"\nsource = [\"*Yeti*\"]\n",
        )
        .unwrap();
        let mut graph = Graph::new();
        let raw: Vec<points_core::graph::RawObject> =
            serde_json::from_str(include_str!("../../points-core/fixtures/pw-dump.json")).unwrap();
        graph.apply_raw(&raw);
        let stream: Vec<points_core::graph::RawObject> =
            serde_json::from_value(serde_json::json!([{
                "id": 901,
                "type": "PipeWire:Interface:Node",
                "info": {
                    "state": "running",
                    "props": {"media.class": "Stream/Output/Audio", "application.name": "mpv"},
                    "params": {"Props": [{"mute": false, "channelVolumes": [0.125, 0.125]}]}
                }
            }]))
            .unwrap();
        graph.apply_raw(&stream);
        let present = route::presence(&cfg, &graph, &HeardMap::new());
        let had = route::nodes(&cfg, &graph);
        State {
            cfg,
            cfg_error: None,
            graph,
            live: true,
            live_since: None,
            heard: HeardMap::new(),
            source: "none".into(),
            present,
            had,
            parked: HeardMap::new(),
            windows: Windows::new(),
            ledger: Ledger::default(),
            muted: BTreeSet::new(),
            picks: Picks::new(),
            seen: BTreeSet::new(),
            on_air: false,
            upcoming: None,
            hardware: points_core::hardware::HardwareState::default(),
            before_meeting: BTreeMap::new(),
            ducked: points_core::duck::Now::new(),
            owed: points_core::duck::Owed::new(),
            asked: BTreeSet::new(),
            stored: vec![],
            clearing: BTreeSet::new(),
            wp_stack: vec![],
            guarded: None,
            said: points_core::rules::Said::new(),
            log: VecDeque::new(),
            picked_silent: false,
            moved: BTreeMap::new(),
            pending: BTreeMap::new(),
            pending_mutes: BTreeMap::new(),
            sent_mutes: BTreeMap::new(),
            sent_targets: BTreeMap::new(),
            held_sent: BTreeMap::new(),
            listening: BTreeSet::new(),
            quiet: BTreeSet::new(),
            bars: vec![],
            boards: vec![],
            board_open: false,
            pending_show: None,
            pending_osd: None,
            board_started: None,
            session: None,
            last_bar: String::new(),
            last_snapshot: String::new(),
            next_sub: 0,
            disk: mpsc::channel().0,
        }
    }

    fn resolve_via_snapshot(st: &State, target: Target) -> Result<Resolved, String> {
        let snap = snapshot(st);
        let ep = match target {
            Target::Output => Some(snap.output().cloned().ok_or("no output device")?),
            Target::Input => Some(snap.input().cloned().ok_or("no input device")?),
            Target::Node { id } => snap
                .outputs
                .iter()
                .chain(&snap.inputs)
                .find(|e| e.id == id)
                .cloned(),
        };
        let (id, name, vol, muted) = match (&ep, target) {
            (Some(e), _) => (e.id, e.label.clone(), e.volume, e.muted),
            (None, Target::Node { id }) => {
                let a = snap
                    .apps
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or_else(|| format!("nothing has the id {id}"))?;
                (a.id, a.app.clone(), a.volume, a.muted)
            }
            (None, _) => return Err("nothing to change".into()),
        };
        let vol = match st.pending.get(&id) {
            Some((v, at)) if at.elapsed() < Duration::from_millis(1500) => Some(*v),
            _ => vol,
        };
        Ok(Resolved {
            id,
            name,
            volume: vol,
            muted,
            endpoint: ep,
        })
    }

    #[test]
    fn worker_coalesces_redundant_commands_and_preserves_hops() {
        let job = |cmd| Job {
            cmd,
            what: String::new(),
            again: false,
            done: None,
        };
        let (tx, rx) = mpsc::channel();
        tx.send(job(Cmd::Volume(83, 0.50))).unwrap();
        tx.send(job(Cmd::Volume(83, 0.55))).unwrap();
        tx.send(job(Cmd::Volume(73, 0.40))).unwrap();
        tx.send(job(Cmd::Mute(83, true))).unwrap();
        tx.send(job(Cmd::Mute(83, false))).unwrap();
        tx.send(job(Cmd::Volume(83, 0.60))).unwrap();
        tx.send(job(Cmd::Target(901, Some("agents_mute".into()))))
            .unwrap();
        tx.send(job(Cmd::Target(901, None))).unwrap();
        tx.send(job(Cmd::Default(85, Class::Sink))).unwrap();
        tx.send(job(Cmd::Default(73, Class::Source))).unwrap();
        tx.send(job(Cmd::Default(83, Class::Sink))).unwrap();
        tx.send(job(Cmd::DefaultHop(85))).unwrap();
        tx.send(job(Cmd::DefaultHop(83))).unwrap();
        let first = rx.recv().unwrap();
        let (batch, drained) = drain_coalesced(first, &rx);
        assert_eq!(drained, 13);
        let cmds: Vec<Cmd> = batch.into_iter().map(|j| j.cmd).collect();
        assert_eq!(
            cmds,
            vec![
                Cmd::Volume(73, 0.40),
                Cmd::Mute(83, false),
                Cmd::Volume(83, 0.60),
                Cmd::Target(901, None),
                Cmd::Default(73, Class::Source),
                Cmd::Default(83, Class::Sink),
                Cmd::DefaultHop(85),
                Cmd::DefaultHop(83),
            ]
        );
    }

    #[test]
    fn worker_drain_waits_for_pending_count() {
        let pending = Arc::new((Mutex::new(0usize), Condvar::new()));
        worker_mark(&pending, 2);
        assert!(!wait_for_worker(&pending, Duration::from_millis(20)));
        let p = pending.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            worker_mark(&p, -2);
        });
        assert!(wait_for_worker(&pending, Duration::from_secs(1)));
        t.join().unwrap();
    }

    #[test]
    fn lightweight_resolve_matches_snapshot_resolve() {
        let mut st = test_state();
        let sink_id = st.graph.current(Class::Sink).unwrap().id;
        let source_id = st.graph.current(Class::Source).unwrap().id;
        st.pending.insert(sink_id, (0.72, Instant::now()));
        for target in [
            Target::Output,
            Target::Input,
            Target::Node { id: sink_id },
            Target::Node { id: source_id },
            Target::Node { id: 901 },
            Target::Node { id: 99999 },
        ] {
            let fast = resolve(&st, target);
            let full = resolve_via_snapshot(&st, target);
            match (fast, full) {
                (Ok(a), Ok(b)) => {
                    assert_eq!(a.id, b.id);
                    assert_eq!(a.name, b.name);
                    assert_eq!(a.volume, b.volume);
                    assert_eq!(a.muted, b.muted);
                    assert_eq!(a.endpoint, b.endpoint);
                }
                (Err(a), Err(b)) => assert_eq!(a, b),
                (a, b) => panic!("resolve mismatch for {target:?}: {a:?} vs {b:?}"),
            }
        }
    }

    #[test]
    fn an_old_state_file_keeps_both_sides_of_an_app() {
        let cfg = Config::parse("").unwrap();
        let old: Saved = serde_json::from_str(
            r#"{"app_outputs": {"Discord": "alsa_input.usb-Yeti", "mpv": "alsa_output.usb-Arctis"}}"#,
        )
        .unwrap();
        let picks = old.picks(&cfg);
        assert_eq!(picks[&(true, "Discord".into())], "alsa_input.usb-Yeti");
        assert_eq!(picks[&(false, "mpv".into())], "alsa_output.usb-Arctis");
        assert!(!picks.contains_key(&(false, "Discord".into())));
    }

    #[test]
    fn a_held_stream_that_never_arrives_is_tried_twice() {
        let mut st = test_state();
        assert_eq!(hold_again(&mut st, 7), Some(true));
        assert_eq!(hold_again(&mut st, 7), Some(false));
        assert_eq!(hold_again(&mut st, 7), None);
    }

    #[test]
    fn the_same_word_after_silence_is_no_change() {
        let mut st = test_state();
        st.parked.insert("arctis".into(), true);
        st.present.insert("arctis".into(), None);
        st.heard.insert("arctis".into(), true);
        unpark(&mut st);
        assert_eq!(st.present["arctis"], Some(true));
        assert!(st.parked.is_empty());
    }
}
