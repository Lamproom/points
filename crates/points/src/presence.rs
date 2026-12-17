//! Whether the headset is on. Coupler owns the headset: Points runs
//! `coupler watch --json` as a child and reads a line per change, after
//! one `coupler devices --json` for where things stand. When Coupler is not
//! installed or its stream ends, Points asks the base station itself
//! (`headsetcontrol`), no more often than every 10 seconds, says so in its
//! log, and tries Coupler again a minute later.

use points_core::coupler::{self, CouplerDevice};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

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

/// How long the fallback runs before Coupler is tried again.
const RETRY_COUPLER: Duration = Duration::from_secs(60);

/// Never returns. `coupler` and `fallback` are the config's programs,
/// `every` the fallback's period.
pub fn run(coupler_bin: String, fallback: String, every: u64, send: impl Fn(Heard)) -> ! {
    let mut said_missing = false;
    // HID reads flake: the probe's first answer counts, a change only once
    // it is read twice in a row.
    let (mut last, mut sent) = (None::<bool>, None::<bool>);
    loop {
        if let Some(bin) = find(&coupler_bin) {
            said_missing = false;
            if let Some(list) = output(&bin, &["devices", "--json"], 5) {
                send(Heard::Devices(coupler::parse(&list)));
            }
            let child = Command::new(&bin)
                .args(["watch", "--json"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn();
            if let Ok(mut child) = child
                && let Some(out) = child.stdout.take()
            {
                send(Heard::Source("coupler".into()));
                eprintln!("points: hearing the headset from {} watch", bin.display());
                for line in BufReader::new(out).lines() {
                    let Ok(line) = line else { break };
                    let devices = coupler::parse(&line);
                    if !devices.is_empty() {
                        send(Heard::Devices(devices));
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("points: coupler watch ended; on the fallback");
            }
        } else if !said_missing {
            said_missing = true;
            eprintln!("points: {coupler_bin} is not installed; on the fallback");
        }
        let Some(probe) = find(&fallback) else {
            send(Heard::Source("none".into()));
            std::thread::sleep(RETRY_COUPLER);
            continue;
        };
        send(Heard::Source("fallback".into()));
        eprintln!(
            "points: asking {} every {every}s until Coupler is back",
            probe.display()
        );
        let start = std::time::Instant::now();
        while start.elapsed() < RETRY_COUPLER {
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
            std::thread::sleep(Duration::from_secs(every.max(10)));
        }
    }
}
