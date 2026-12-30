//! Whether the headset is on. Coupler owns the headset: Points subscribes
//! to its daemon's socket and reads where every device stands, then a line
//! per change. When Coupler is not running, Points asks the base station
//! itself (`headsetcontrol`), no more often than every 10 seconds, says so
//! in its log, and looks for Coupler again each time.

use points_core::coupler::{self, CouplerDevice};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub enum Heard {
    /// Where presence comes from now: `coupler`, `fallback` or `none`.
    Source(String),
    Devices(Vec<CouplerDevice>),
    /// The fallback probe's answer for every headset device.
    Probe(bool),
}

/// A program by name: on PATH, else in ~/.local/bin (a user service's PATH
/// may not have it).
pub fn find(program: &str) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let p = PathBuf::from(program);
    if program.contains('/') {
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(std::iter::once(
            points_core::paths::home().join(".local/bin"),
        ))
        .map(|d| d.join(program))
        .find(|c| c.is_file())
}

/// Runs a command for its output, at most `secs` seconds.
fn output(bin: &PathBuf, args: &[&str], secs: u64) -> Option<String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        use std::io::Read;
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok()
}

/// How long Coupler may be gone (an upgrade restarts it, a login starts it
/// after Points) before the fallback takes over.
const GRACE: Duration = Duration::from_secs(5);

/// Subscribes to Coupler's daemon the way `coupler watch --json` does. The
/// socket and not the program: `coupler watch` waits quietly while its
/// daemon is dead, and the headset's last state would stand forever.
fn connect() -> Option<UnixStream> {
    let mut s = UnixStream::connect(points_core::paths::peer_socket("coupler")).ok()?;
    s.write_all(b"{\"cmd\":\"subscribe\",\"kind\":\"watch\"}\n")
        .ok()?;
    Some(s)
}

/// Never returns. `use_coupler` and `fallback` are the config's, `every`
/// the fallback's period. While Coupler is away it is looked for each time
/// the fallback asks.
pub fn run(use_coupler: bool, fallback: String, every: u64, send: impl Fn(Heard)) -> ! {
    let every = Duration::from_secs(every.max(10));
    let mut source = "";
    let mut say = |now: &'static str| {
        if source != now {
            source = now;
            send(Heard::Source(now.into()));
        }
    };
    let mut away = Instant::now();
    // HID reads flake: the probe's first answer counts, a change only once
    // it is read twice in a row.
    let (mut last, mut sent) = (None::<bool>, None::<bool>);
    loop {
        if use_coupler && let Some(s) = connect() {
            say("coupler");
            let began = Instant::now();
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                let devices = coupler::parse(&line);
                if !devices.is_empty() {
                    send(Heard::Devices(devices));
                }
            }
            eprintln!("points: Coupler went away");
            (last, sent) = (None, None);
            // One that hangs up at once is not back.
            if began.elapsed() > Duration::from_secs(1) {
                away = Instant::now();
            }
        }
        if use_coupler && away.elapsed() < GRACE {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        if let Some(probe) = find(&fallback) {
            say("fallback");
            if let Some(on) = output(&probe, &["-o", "json"], 5)
                .as_deref()
                .and_then(coupler::parse_headsetcontrol)
            {
                if sent.is_none() || last == Some(on) {
                    sent = Some(on);
                    send(Heard::Probe(on));
                }
                last = Some(on);
            }
        } else {
            say("none");
        }
        std::thread::sleep(every);
    }
}
