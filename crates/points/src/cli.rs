//! Command-line entry points.

use anyhow::{Result, anyhow};
use points_core::config::Config;
use points_core::model::{Endpoint, Snapshot};
use points_core::protocol::{Change, Request, Session, SubKind, Target};
use points_core::{journal, paths};
use std::io::Write;
use std::time::Duration;

pub const HELP: &str = "\
points: where sound goes, with a lamp, a mixer drawer and a volume pop-up

Usage:
  points toggle [--center] [--view V]  open or close the drawer from the clicked
                                    lamp; V is mixer, devices or log (--tab is the
                                    same as --view)
  points show [--center] [--view V] | hide
  points open [--view V]            open the full Mixer & Patchbay window
                                    (V: mixer, patchbay, hardware, log)
  points hw [--json]                hardware interface status and controls:
  points hw scarlett <phantom|air|safe|level|monitor|mix|output> VALUE
  points hw yeti <mute|gain> VALUE  (hardware is the same)
  points vol [up|down|+N|-N|N] [--input] [--quiet]
                                    change the output (or input) volume and
                                    show the pop-up (--quiet: no pop-up)
  points mute [on|off|toggle] [--input] [--quiet]
                                    mute the output (or the mic)
  points pick [NAME] [--input]      make a device the default by any part of its
                                    name; no NAME opens the drawer's devices
  points next [--input]             switch to the next device that is on
  points mute-workspace [WS] [on|off]
                                    mute or unmute the apps on a workspace
                                    (the focused one by default)
  points move APP [DEVICE|default]  send one app to another output (or input),
                                    remembered for its next stream
  points listen [on|off] [APP]      play held apps (a muted workspace's) on the
                                    real output while held: bind on to a key's
                                    press and off to its release
  points rules [test]               the [[rule]]s; test replays them against
                                    what plays now and the apps in the log
  points muted [--json]             the apps WirePlumber will start muted
  points unmute APP                 let an app start unmuted again: clears the
                                    mute WirePlumber stored for it
  points probe [NAME]               a short tone on each output in turn (or the
                                    one named), to find a device by ear
  points ls [--json]                outputs, inputs and the apps playing
  points why [N] [--json]           the route log: what moved, and why
  points status [--json]            the daemon, the lamp and the headset's source
  points doctor [--json]            check the config, the daemon, PipeWire, the
                                    headset's source and the programs Points runs
  points bar                        the waybar module (prints JSON lines)
  points daemon                     run the daemon in the foreground
  points restart                    restart the daemon and the drawer
  points --version

Config: ~/.config/points/config.toml
Route log: ~/.local/state/points/route.log
";

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// The value after `--name` (or in `--name=value`).
fn option<'a>(args: &'a [String], name: &str) -> Result<Option<&'a str>> {
    for (i, a) in args.iter().enumerate() {
        if a == name {
            return args
                .get(i + 1)
                .map(|v| Some(v.as_str()))
                .ok_or_else(|| anyhow!("{name} needs a value"));
        }
        if let Some(v) = a.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// The options a command takes.
fn options(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "toggle" | "show" => &["--center", "--view", "--tab"],
        "open" => &["--view", "--tab"],
        "hw" | "hardware" => &["--json"],
        "vol" | "volume" | "mute" => &["--input", "--quiet"],
        "pick" | "next" => &["--input"],
        "muted" | "ls" | "list" | "why" | "log" | "status" | "doctor" => &["--json"],
        _ => &[],
    }
}

/// Not a word: an option. `-5` is a volume.
fn is_option(a: &str) -> bool {
    a.len() > 1 && a.starts_with('-') && a[1..].trim_end_matches('%').parse::<f64>().is_err()
}

/// An option the command does not take is an error, not silence: a typo in
/// a key bind would otherwise do something else.
fn check_options(cmd: &str, args: &[String]) -> Result<()> {
    let known = options(cmd);
    for a in args.iter().filter(|a| is_option(a)) {
        let name = a.split('=').next().unwrap_or(a);
        if !known.contains(&name) {
            return Err(anyhow!(
                "points {cmd} has no option {a} (try `points --help`)"
            ));
        }
    }
    Ok(())
}

/// The words that are not flags (and not a flag's value).
fn words(args: &[String], valued: &[&str]) -> Vec<String> {
    let mut out = vec![];
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if valued.contains(&a.as_str()) {
            skip = true;
            continue;
        }
        if is_option(a) {
            continue;
        }
        out.push(a.clone());
    }
    out
}

pub fn run(args: &[String]) -> Result<i32> {
    let rest = args.get(1..).unwrap_or(&[]);
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return Ok(0);
    }
    if let Some(cmd) = args.first().filter(|c| !c.starts_with('-')) {
        check_options(cmd, rest)?;
    }
    match args.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => {
            print!("{HELP}");
            Ok(0)
        }
        Some("-V" | "--version" | "version") => {
            println!("points {}", points_core::version());
            Ok(0)
        }
        Some("daemon") => crate::daemon::run(),
        Some("restart") => restart(),
        Some("bar") => bar(),
        Some(cmd @ ("toggle" | "show")) => {
            let view = option(rest, "--view")?
                .or(option(rest, "--tab")?)
                .map(String::from);
            open(cmd == "toggle", flag(rest, "--center"), view)
        }
        Some("hide") => {
            if points_core::transport::daemon_alive() {
                send(&Request::Hide)?;
            }
            Ok(0)
        }
        Some("open") => {
            let view = option(rest, "--view")?
                .or(option(rest, "--tab")?)
                .map(String::from);
            open_studio(view)
        }
        Some("hw" | "hardware") => hw(rest),
        Some("vol" | "volume") => vol(rest),
        Some("mute") => mute(rest),
        Some("pick") => pick(rest),
        Some("next") => said(&Request::Cycle {
            input: flag(rest, "--input"),
        }),
        Some("move") => {
            let w = words(rest, &[]);
            let Some(app) = w.first() else {
                return Err(anyhow!("usage: points move APP [DEVICE|default]"));
            };
            let to = w[1..].join(" ");
            said(&Request::Move {
                app: app.clone(),
                to: (!to.is_empty()).then_some(to),
            })
        }
        Some("listen") => {
            let w = words(rest, &[]);
            let (on, app) = match w.first().map(String::as_str) {
                Some("on") => (true, w.get(1)),
                Some("off") => (false, w.get(1)),
                _ => (true, w.first()),
            };
            said(&Request::Listen {
                app: app.cloned(),
                on,
            })
        }
        Some("mute-workspace") => {
            let w = words(rest, &[]);
            let (workspace, on) = match w.as_slice() {
                [] => (None, None),
                [only] if matches!(only.as_str(), "on" | "off") => (None, Some(only == "on")),
                [ws] => (Some(ws.clone()), None),
                [ws, state, ..] => (
                    Some(ws.clone()),
                    Some(points_core::hardware::parse_toggle(state, None).map_err(|e| anyhow!(e))?),
                ),
            };
            said(&Request::MuteWorkspace { workspace, on })
        }
        Some("rules") => rules(rest),
        Some("probe") => probe(&words(rest, &[]).join(" ")),
        Some("muted") => muted(flag(rest, "--json")),
        Some("unmute") => {
            let app = words(rest, &[]).join(" ");
            if app.is_empty() {
                return Err(anyhow!("usage: points unmute APP (see points muted)"));
            }
            said(&Request::Unmute { app })
        }
        Some("ls" | "list") => ls(flag(rest, "--json")),
        Some("why" | "log") => why(rest),
        Some("status") => status(flag(rest, "--json")),
        Some("doctor") => doctor(flag(rest, "--json")),
        Some(other) => Err(anyhow!("unknown command `{other}` (try `points --help`)")),
    }
}

fn send(req: &Request) -> Result<points_core::protocol::Reply> {
    let r = match points_core::transport::connect() {
        Ok(s) => points_core::protocol::request_on(s, req)?,
        Err(_) => {
            bring_up()?;
            points_core::protocol::request(req)?
        }
    };
    let r = if r.stale && matches!(req, Request::Snapshot | Request::Show { .. }) && replace()? {
        points_core::protocol::request(req)?
    } else {
        r
    };
    match r.error {
        Some(e) => Err(anyhow!(e)),
        None => Ok(r),
    }
}

/// Sends a request and prints what the daemon says it did.
fn said(req: &Request) -> Result<i32> {
    let r = send(req)?;
    if let Some(s) = r.said {
        println!("{s}");
    }
    Ok(0)
}

fn target(args: &[String]) -> Target {
    if flag(args, "--input") {
        Target::Input
    } else {
        Target::Output
    }
}

fn vol(args: &[String]) -> Result<i32> {
    let w = words(args, &[]);
    let Some(arg) = w.first() else {
        let s = snapshot()?;
        let e = if flag(args, "--input") {
            s.input()
        } else {
            s.output()
        };
        match e {
            Some(e) => println!("{}", describe(e)),
            None => println!("no device"),
        }
        return Ok(0);
    };
    let step = match arg.trim().trim_end_matches('%') {
        "up" | "down" => Config::load().0.volume.step,
        _ => 0,
    };
    let change = Change::parse(arg, step)
        .ok_or_else(|| anyhow!("`{arg}` is not up, down, +N, -N or a percent"))?;
    said(&Request::Volume {
        target: target(args),
        change,
        osd: !flag(args, "--quiet"),
    })
}

fn mute(args: &[String]) -> Result<i32> {
    let on = match words(args, &[]).first().map(String::as_str) {
        None | Some("toggle") => None,
        Some("on") => Some(true),
        Some("off") => Some(false),
        Some(other) => return Err(anyhow!("usage: points mute [on|off|toggle], not `{other}`")),
    };
    said(&Request::Mute {
        target: target(args),
        on,
        osd: !flag(args, "--quiet"),
    })
}

fn pick(args: &[String]) -> Result<i32> {
    let name = words(args, &[]).join(" ");
    if name.is_empty() {
        return open(false, false, Some("devices".into()));
    }
    said(&Request::Pick {
        input: flag(args, "--input"),
        name,
    })
}

fn snapshot() -> Result<Snapshot> {
    Ok(*send(&Request::Snapshot)?.snapshot.unwrap_or_default())
}

fn describe(e: &Endpoint) -> String {
    let vol = e
        .percent()
        .map(|p| format!("{p}%"))
        .unwrap_or_else(|| "-".into());
    let mut notes = vec![];
    if e.muted {
        notes.push("muted");
    }
    if e.silent {
        notes.push("silent");
    }
    if e.present == Some(false) {
        notes.push("off");
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join(", "))
    };
    format!("{} {vol}{notes} \u{b7} {}", e.label, e.description)
}

fn ls(json: bool) -> Result<i32> {
    let s = snapshot()?;
    let mut out = std::io::stdout().lock();
    if json {
        let v = serde_json::json!({
            "outputs": s.outputs,
            "inputs": s.inputs,
            "apps": s.apps,
            "level": s.level.as_str(),
            "presence": s.presence,
            "muted_workspaces": s.muted_workspaces,
        });
        writeln!(out, "{}", serde_json::to_string_pretty(&v)?)?;
        return Ok(0);
    }
    for (head, list) in [("Outputs", &s.outputs), ("Inputs", &s.inputs)] {
        writeln!(out, "{head}")?;
        for e in list {
            let mark = if e.default { "\u{25cf}" } else { " " };
            writeln!(out, "  {mark} {:>4}  {}", e.id, describe(e))?;
        }
    }
    let apps: Vec<_> = s.apps.iter().collect();
    if !apps.is_empty() {
        writeln!(out, "Apps")?;
        for a in apps {
            let vol = a
                .volume
                .map(|v| format!("{:.0}%", v * 100.0))
                .unwrap_or_else(|| "-".into());
            let ws = a
                .workspace
                .as_deref()
                .map(|w| format!(" ws {w}"))
                .unwrap_or_default();
            let dir = if a.capture { "from" } else { "to" };
            let target = a
                .target
                .as_deref()
                .map(|t| format!(" {dir} {t}"))
                .unwrap_or_default();
            let target = match &a.pinned {
                Some(p) => format!("{target} (sent to {p})"),
                None => target,
            };
            let muted = if a.listening {
                " (held: listening)"
            } else if a.held {
                if a.workspace.is_some() {
                    " (held: muted workspace)"
                } else {
                    " (held)"
                }
            } else if a.muted {
                " (muted)"
            } else {
                ""
            };
            writeln!(out, "    {:>4}  {} {vol}{muted}{target}{ws}", a.id, a.app)?;
        }
    }
    Ok(0)
}

/// A tone as a WAV: 48 kHz, 16-bit stereo, `secs` long at `hz`, quiet
/// (a quarter of full scale) with 20 ms fades so it does not click.
fn tone(hz: f64, secs: f64) -> Vec<u8> {
    let rate = 48_000u32;
    let n = (secs * rate as f64) as u32;
    let fade = (0.02 * rate as f64) as u32;
    let data_len = n * 4;
    let mut w = Vec::with_capacity(44 + data_len as usize);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..n {
        let env = (i.min(n - i) as f64 / fade as f64).min(1.0);
        let v = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() * 0.25 * env;
        let sample = (v * i16::MAX as f64) as i16;
        w.extend_from_slice(&sample.to_le_bytes());
        w.extend_from_slice(&sample.to_le_bytes());
    }
    w
}

/// Plays a WAV on one output (by `node.name`), at most 5 seconds.
fn play_on(node: &str, wav: &std::path::Path) -> Result<()> {
    let mut child = std::process::Command::new("pw-play")
        .args(["--target", node])
        .args(["-P", "{ application.name=\"Points probe\" }"])
        .arg(wav)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("cannot run pw-play: {e}"))?;
    let end = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(());
            }
            return Err(anyhow!("pw-play failed ({status})"));
        }
        if std::time::Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("pw-play did not finish"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `points probe [NAME]`: a short tone on each output in turn (or the one
/// named), asking which one you heard. Silent devices, and ones known off
/// or asleep, are skipped.
fn probe(name: &str) -> Result<i32> {
    let s = snapshot()?;
    let list: Vec<&Endpoint> = if name.is_empty() {
        s.outputs
            .iter()
            .filter(|e| !e.silent && e.present != Some(false) && !e.asleep)
            .collect()
    } else {
        let e = points_core::model::find(&s.outputs, name)
            .ok_or_else(|| anyhow!("no output matches `{name}`"))?;
        if e.silent {
            return Err(anyhow!("{} is silent: there is nothing to hear", e.label));
        }
        vec![e]
    };
    if list.is_empty() {
        return Err(anyhow!("no output to probe"));
    }
    let dir = paths::runtime_dir();
    let _ = paths::private_dir(&dir);
    let ask = unsafe { libc::isatty(0) == 1 };
    let mut out = std::io::stdout().lock();
    for (i, e) in list.iter().enumerate() {
        // A different pitch per device, rising: A4, C#5, F5...
        let hz = 440.0 * 2f64.powf(4.0 * i as f64 / 12.0);
        let wav = dir.join(format!("probe-{}.wav", std::process::id()));
        std::fs::write(&wav, tone(hz, 0.6))?;
        loop {
            write!(
                out,
                "{}/{} {} ({}): ",
                i + 1,
                list.len(),
                e.label,
                e.description
            )?;
            out.flush()?;
            let played = play_on(&e.name, &wav);
            if let Err(err) = &played {
                writeln!(out, "{err:#}")?;
                break;
            }
            if !ask {
                writeln!(out, "played")?;
                std::thread::sleep(Duration::from_millis(400));
                break;
            }
            write!(out, "heard it? [y]es, [n]o, [r]epeat, [q]uit ")?;
            out.flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            match answer.trim().to_lowercase().as_str() {
                "y" | "yes" => {
                    let _ = std::fs::remove_file(&wav);
                    writeln!(out, "That was {} ({}, id {}).", e.label, e.name, e.id)?;
                    return Ok(0);
                }
                "r" | "repeat" => continue,
                "q" | "quit" => {
                    let _ = std::fs::remove_file(&wav);
                    return Ok(1);
                }
                _ => break,
            }
        }
        let _ = std::fs::remove_file(&wav);
    }
    if ask {
        writeln!(
            out,
            "None of them. `points ls` lists every output; check the cables and the volume."
        )?;
        return Ok(1);
    }
    Ok(0)
}

/// `points muted`: the apps WirePlumber will start muted.
fn muted(json: bool) -> Result<i32> {
    let s = snapshot()?;
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&s.start_muted)?)?;
        return Ok(0);
    }
    if s.start_muted.is_empty() {
        writeln!(out, "WirePlumber starts no app muted.")?;
        return Ok(0);
    }
    for m in &s.start_muted {
        let by = match m.by.as_str() {
            "workspace" => " (Points muted it on a muted workspace)",
            "you" => " (you muted it in Points)",
            _ => "",
        };
        let what = if m.input { " recording" } else { "" };
        let key = if m.key == "application.name" {
            String::new()
        } else {
            format!(" [{}]", m.key)
        };
        writeln!(out, "  {}{what}{key}{by}", m.app)?;
    }
    writeln!(out, "`points unmute APP` lets one start unmuted again.")?;
    Ok(0)
}

/// `points rules`: the `[[rule]]`s; `points rules test` replays them
/// against what plays now and the apps in the route log.
fn rules(args: &[String]) -> Result<i32> {
    use points_core::rules::{self, Seen};
    let (cfg, err) = Config::load();
    if let Some(e) = err {
        return Err(anyhow!("the config is broken: {e}"));
    }
    let mut out = std::io::stdout().lock();
    if cfg.rules.is_empty() {
        writeln!(
            out,
            "No [[rule]] in {}.",
            paths::tilde(&paths::config_file())
        )?;
        return Ok(0);
    }
    for (i, r) in cfg.rules.iter().enumerate() {
        writeln!(out, "{:>3}. {}", i + 1, rules::describe(r))?;
    }
    match words(args, &[]).first().map(String::as_str) {
        None | Some("ls") => return Ok(0),
        Some("test") => {}
        Some(other) => return Err(anyhow!("usage: points rules [test], not `{other}`")),
    }
    let label = |key: &str| {
        cfg.device
            .get(key)
            .map(|d| d.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| key.to_string())
    };
    writeln!(out, "\nPlaying now:")?;
    match points_core::transport::daemon_alive().then(snapshot) {
        Some(Ok(s)) if !s.apps.is_empty() => {
            for a in &s.apps {
                let seen = Seen {
                    id: a.id,
                    app: a.app.clone(),
                    role: a.role.clone(),
                    workspace: a.workspace.iter().cloned().collect(),
                    capture: a.capture,
                };
                let mut about = vec![];
                if let Some(ws) = &a.workspace {
                    about.push(format!("ws {ws}"));
                }
                if !a.role.is_empty() {
                    about.push(format!("role {}", a.role));
                }
                let now = a.target.as_deref().unwrap_or("nothing");
                let verdict = if a.held {
                    if a.workspace.is_some() {
                        "held by a muted workspace".to_string()
                    } else {
                        "held by a cgroup or Xvfb rule".to_string()
                    }
                } else if let Some(p) = &a.pinned {
                    format!("sent to {p} by you")
                } else {
                    match rules::first(&cfg, &seen) {
                        Some(i) => format!("rule {}: to {}", i + 1, label(&cfg.rules[i].to)),
                        None => "no rule".into(),
                    }
                };
                writeln!(
                    out,
                    "  {}{}: {verdict} (on {now})",
                    a.app,
                    if about.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", about.join(", "))
                    }
                )?;
            }
        }
        Some(Ok(_)) => writeln!(out, "  nothing")?,
        _ => writeln!(out, "  the daemon is not running")?,
    }
    // The route log knows apps by name only: a rule that also needs a role
    // or a workspace can only maybe apply.
    let mut apps: Vec<String> = vec![];
    for l in journal::read(&paths::route_log(), journal::KEEP) {
        if matches!(l.kind.as_str(), "move" | "rule" | "ws" | "mute")
            && !l.what.starts_with("workspace ")
            && !apps.contains(&l.what)
        {
            apps.push(l.what);
        }
    }
    writeln!(out, "\nApps in the route log:")?;
    if apps.is_empty() {
        writeln!(out, "  none yet")?;
    }
    for app in &apps {
        let mut verdict = "no rule".to_string();
        for (i, r) in cfg.rules.iter().enumerate() {
            match rules::by_name(r, app) {
                Some(false) => continue,
                Some(true) => verdict = format!("rule {}: to {}", i + 1, label(&r.to)),
                None => {
                    verdict = format!(
                        "maybe rule {} (to {}), by its {}",
                        i + 1,
                        label(&r.to),
                        if r.role.is_empty() {
                            "workspace"
                        } else {
                            "role"
                        }
                    )
                }
            }
            break;
        }
        writeln!(out, "  {app}: {verdict}")?;
    }
    Ok(0)
}

/// `points why`: reads the route log itself, so it works while the daemon
/// is down.
fn why(args: &[String]) -> Result<i32> {
    let n = match words(args, &[]).first() {
        Some(n) => n
            .parse()
            .map_err(|_| anyhow!("`{n}` is not a number of lines"))?,
        None => 20,
    };
    let lines = journal::read(&paths::route_log(), n);
    let mut out = std::io::stdout().lock();
    if flag(args, "--json") {
        writeln!(out, "{}", serde_json::to_string_pretty(&lines)?)?;
        return Ok(0);
    }
    if lines.is_empty() {
        writeln!(out, "Nothing has moved yet.")?;
    }
    for l in &lines {
        writeln!(out, "{}", journal::render(l))?;
    }
    Ok(0)
}

fn status(json: bool) -> Result<i32> {
    if !points_core::transport::daemon_alive() {
        if json {
            println!("null");
        } else {
            println!("The Points daemon is not running.");
        }
        return Ok(1);
    }
    let r = points_core::protocol::request(&Request::Snapshot)?;
    let s = r.snapshot.map(|b| *b).unwrap_or_default();
    if json {
        let v = serde_json::json!({
            "level": s.level.as_str(),
            "why": s.amber_reason(),
            "live": s.live,
            "output": s.output().map(|e| &e.label),
            "input": s.input().map(|e| &e.label),
            "presence": s.presence,
            "muted_workspaces": s.muted_workspaces,
            "config_error": s.config_error,
        });
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(0);
    }
    let line = |k: &str, v: String| println!("{k:<18}{v}");
    line(
        "lamp",
        match s.amber_reason() {
            Some(why) => format!("{} ({why})", s.level.as_str()),
            None => s.level.as_str().into(),
        },
    );
    line(
        "pipewire",
        if s.live { "read" } else { "not read yet" }.into(),
    );
    line(
        "output",
        s.output().map(describe).unwrap_or_else(|| "none".into()),
    );
    line(
        "input",
        s.input().map(describe).unwrap_or_else(|| "none".into()),
    );
    line(
        "headset from",
        match s.presence.as_str() {
            "coupler" => "Coupler".into(),
            "fallback" => "the fallback probe (headsetcontrol), Coupler is away".into(),
            _ if wants_headset(&Config::load().0) => {
                "nothing: Coupler is away and there is no fallback".into()
            }
            _ => "nothing (no headset device configured)".into(),
        },
    );
    line(
        "muted workspaces",
        if s.muted_workspaces.is_empty() {
            "none".into()
        } else {
            s.muted_workspaces.join(", ")
        },
    );
    if let Some(e) = s.config_error {
        line("config", format!("problem, using defaults: {e}"));
    }
    Ok(0)
}

/// A device whose presence is a headset's.
fn wants_headset(cfg: &Config) -> bool {
    use points_core::config::Presence;
    cfg.device.values().any(|d| d.present == Presence::Headset)
}

fn doctor(json: bool) -> Result<i32> {
    let mut checks = Vec::new();
    let (cfg, _) = Config::load();
    let cfg_path = paths::config_file();
    if cfg_path.exists() {
        let (_, err) = Config::load();
        match err {
            None => checks.push(("config", "ok", cfg_path.display().to_string())),
            Some(e) => checks.push(("config", "fail", e)),
        }
    } else {
        checks.push(("config", "info", "no config file, using defaults".into()));
    }
    if points_core::transport::daemon_alive() {
        match points_core::protocol::request(&Request::Snapshot) {
            Ok(r) => {
                let s = r.snapshot.map(|b| *b).unwrap_or_default();
                checks.push((
                    "daemon",
                    "ok",
                    format!("running (lamp={})", s.level.as_str()),
                ));
                checks.push((
                    "pipewire",
                    if s.live { "ok" } else { "warn" },
                    if s.live { "read" } else { "not read yet" }.into(),
                ));
                if let Some(err) = s.config_error {
                    // The daemon reads its config when it starts.
                    checks.push(("daemon config", "fail", format!("{err} (points restart)")));
                }
                if r.stale {
                    checks.push((
                        "build",
                        "warn",
                        "the daemon runs an older build: points restart".into(),
                    ));
                }
                if wants_headset(&cfg) {
                    checks.push(match s.presence.as_str() {
                        "coupler" => ("headset", "ok", "heard from Coupler".into()),
                        "fallback" => (
                            "headset",
                            "warn",
                            format!("Coupler is away: asking {}", cfg.presence.fallback),
                        ),
                        _ => (
                            "headset",
                            "warn",
                            "Coupler is away and there is no fallback: nothing says whether it is on"
                                .into(),
                        ),
                    });
                }
            }
            Err(e) => checks.push(("daemon", "fail", format!("unreachable: {e}"))),
        }
    } else {
        checks.push(("daemon", "fail", "not running".into()));
    }
    let card = cfg.cards.route.then_some(cfg.cards.program.as_str());
    let tools = [
        ("wpctl", "fail", "it changes volumes, mutes and defaults"),
        ("pw-dump", "fail", "it says what plays where"),
        ("pw-metadata", "fail", "it sends an app to a device"),
        ("pw-cat", "warn", "it clears a stored mute"),
        ("pw-play", "warn", "points probe plays with it"),
    ];
    let mut missing = false;
    for (tool, level, what) in tools
        .into_iter()
        .chain(card.map(|c| (c, "warn", "it shows the route cards")))
    {
        if crate::presence::find(tool).is_none() {
            missing = true;
            checks.push(("tools", level, format!("no {tool}: {what}")));
        }
    }
    if !missing {
        checks.push(("tools", "ok", "every program Points runs is here".into()));
    }
    if crate::presence::find("amixer").is_some() {
        let cards = crate::hardware::discover_cards();
        let (sc, yt) = crate::hardware::read_all_alsa(&cards);
        match sc {
            Some(s) => {
                let fw = s.firmware.map(|f| format!(" (fw {f})")).unwrap_or_default();
                checks.push((
                    "scarlett",
                    "ok",
                    format!(
                        "{}{fw}: 48V {}, Air {}, Monitor {}",
                        s.name,
                        if s.phantom_48v { "on" } else { "off" },
                        s.air,
                        if s.direct_monitor { "on" } else { "off" }
                    ),
                ));
            }
            None => checks.push(("scarlett", "info", "no Focusrite Scarlett detected".into())),
        }
        match yt {
            Some(y) => checks.push((
                "yeti",
                "ok",
                format!(
                    "{}: {}, gain {}%",
                    y.name,
                    if y.muted { "muted" } else { "live" },
                    y.gain_percent()
                ),
            )),
            None => checks.push(("yeti", "info", "no Yeti X detected".into())),
        }
    } else {
        checks.push((
            "amixer",
            "warn",
            "no amixer: Scarlett and Yeti X hardware controls need alsa-utils".into(),
        ));
    }
    let ok = !checks.iter().any(|(_, lvl, _)| *lvl == "fail");
    if json {
        let items: Vec<_> = checks
            .iter()
            .map(|(n, l, d)| serde_json::json!({ "name": n, "level": l, "detail": d }))
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "ok": ok, "checks": items }))?
        );
    } else {
        for (n, l, d) in &checks {
            println!("{l:<4} {n}: {d}");
        }
    }
    Ok(if ok { 0 } else { 1 })
}

/// Asks the daemon to quit and waits until it is gone.
fn stop_daemon() -> bool {
    use std::io::{BufRead, BufReader};
    let Ok(mut s) =
        points_core::transport::connect_to(&paths::socket_path(), Some(Duration::from_secs(2)))
    else {
        return true;
    };
    let line = serde_json::to_string(&Request::Quit).unwrap_or_default();
    if writeln!(s, "{line}").is_err() {
        return true;
    }
    let mut lines = BufReader::new(s).lines();
    let ok = match lines.next() {
        Some(Ok(reply)) => {
            serde_json::from_str::<points_core::protocol::Reply>(&reply).is_ok_and(|r| r.ok)
        }
        _ => true,
    };
    ok && lines.all(|l| l.is_ok())
}

/// The daemon runs under systemd when its unit is active. A development
/// build (its own runtime folder) never touches the installed unit.
fn under_systemd() -> bool {
    !dev_build() && systemctl_quiet("is-active")
}

/// systemd owns the daemon when its unit is enabled or running: it starts
/// it then, so the daemon never lands in the caller's cgroup (the bar's)
/// and the unit never finds a stray one.
fn systemd_owns() -> bool {
    !dev_build() && (systemctl_quiet("is-enabled") || systemctl_quiet("is-active"))
}

fn dev_build() -> bool {
    std::env::var_os("POINTS_RUNTIME_DIR").is_some_and(|d| !d.is_empty())
}

fn systemctl_quiet(verb: &str) -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "--quiet", verb, "points.service"])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `systemctl --user ACTION points.service`, then waits until the daemon
/// answers.
fn systemctl_and_wait(action: &str) -> Result<()> {
    let ok = std::process::Command::new("systemctl")
        .args(["--user", action, "points.service"])
        .status()?
        .success();
    if !ok {
        return Err(anyhow!("systemctl --user {action} points.service failed"));
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        if daemon_answers() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(anyhow!(
        "points.service did not answer; see journalctl --user -u points.service"
    ))
}

/// Starts the daemon, by whoever owns it.
fn bring_up() -> Result<()> {
    if systemd_owns() {
        systemctl_and_wait("start")
    } else {
        start_daemon()
    }
}

/// Swaps a daemon whose binary an upgrade replaced for the new one; false
/// when it would not quit.
fn replace() -> Result<bool> {
    if systemd_owns() {
        // One started outside the unit would keep the unit from starting.
        if !under_systemd() {
            stop_daemon();
        }
        systemctl_and_wait("restart")?;
        return Ok(true);
    }
    if !stop_daemon() {
        return Ok(false);
    }
    start_daemon()?;
    Ok(true)
}

fn restart() -> Result<i32> {
    if under_systemd() {
        systemctl_and_wait("restart")?;
        println!("points: restarted points.service");
        return Ok(0);
    }
    if points_core::transport::daemon_alive() && !stop_daemon() {
        return Err(anyhow!("the running daemon did not quit"));
    }
    bring_up()?;
    println!("points: daemon restarted");
    Ok(0)
}

/// Starts the daemon in the background when it is not running. One whose
/// binary an upgrade replaced is swapped for the new one first.
fn ensure_daemon() -> Result<()> {
    if points_core::transport::daemon_alive() {
        let stale = points_core::protocol::request_within(&Request::Ping, Duration::from_secs(1))
            .is_ok_and(|r| r.stale);
        if stale {
            replace()?;
        }
        return Ok(());
    }
    bring_up()
}

fn daemon_answers() -> bool {
    points_core::protocol::request_within(&Request::Ping, Duration::from_millis(500)).is_ok()
}

/// Starts a daemon in its own session and waits until one answers.
fn start_daemon() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = paths::exe().ok_or_else(|| anyhow!("cannot find the points binary"))?;
    let log = paths::daemon_log();
    let spawn = || -> Result<std::process::Child> {
        let out = paths::open_log(&log)?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        Ok(cmd.spawn()?)
    };
    let mut child = spawn()?;
    let mut tries = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        if daemon_answers() {
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            tries += 1;
            if status.code() != Some(points_core::transport::ALREADY_RUNNING) || tries > 3 {
                break;
            }
            child = spawn()?;
        }
    }
    Err(anyhow!("the daemon did not start; see {}", log.display()))
}

fn open(toggle: bool, center: bool, view: Option<String>) -> Result<i32> {
    let (cfg, _) = Config::load();
    // Ask the compositor first: the cursor is still on the lamp.
    let hint = points_core::waybar::load_layout()
        .unwrap_or_default()
        .hint();
    let anchor = bar_anchor::anchor(&cfg.bar.namespace, hint, center);
    let session = Session::current();
    send(&if toggle {
        Request::Toggle {
            anchor,
            session,
            view,
        }
    } else {
        Request::Show {
            anchor,
            session,
            view,
        }
    })?;
    Ok(0)
}

fn open_studio(view: Option<String>) -> Result<i32> {
    let session = Session::current();
    send(&Request::Open { session, view })?;
    Ok(0)
}

fn hw(args: &[String]) -> Result<i32> {
    use points_core::hardware::{self, HardwareAction};
    let w = words(args, &[]);
    if w.is_empty() {
        let s = snapshot()?;
        let mut out = std::io::stdout().lock();
        if flag(args, "--json") {
            writeln!(out, "{}", serde_json::to_string_pretty(&s.hardware)?)?;
            return Ok(0);
        }
        if s.hardware.is_empty() {
            writeln!(out, "No hardware interfaces detected.")?;
            return Ok(0);
        }
        if let Some(sc) = &s.hardware.scarlett {
            let fw = sc
                .firmware
                .map(|f| format!(" (fw {f})"))
                .unwrap_or_default();
            writeln!(out, "{}{fw} [card {}]", sc.name, sc.card)?;
            writeln!(
                out,
                "  48V phantom     {}",
                if sc.phantom_48v { "on" } else { "off" }
            )?;
            writeln!(out, "  air             {}", sc.air)?;
            if let Some(safe) = sc.safe_mode {
                writeln!(out, "  safe            {}", if safe { "on" } else { "off" })?;
            }
            if let Some(lvl) = &sc.inst_level {
                writeln!(out, "  input level     {lvl}")?;
            }
            writeln!(
                out,
                "  direct monitor  {}",
                if sc.direct_monitor { "on" } else { "off" }
            )?;
            if let Some(m) = sc.direct_monitor_mix {
                writeln!(out, "  monitor mix     {m}%")?;
            }
            if let Some(m) = sc.output_mix {
                writeln!(out, "  output mix      {m}%")?;
            }
        }
        if let Some(y) = &s.hardware.yeti {
            writeln!(out, "{} [card {}]", y.name, y.card)?;
            writeln!(
                out,
                "  mic             {}",
                if y.muted { "muted" } else { "live" }
            )?;
            let db = y
                .gain_db
                .map(|d| format!(" ({d:.0} dB)"))
                .unwrap_or_default();
            writeln!(out, "  gain            {}%{db}", y.gain_percent())?;
        }
        if let Some(a) = &s.hardware.arctis {
            let bat = a
                .battery_percent
                .map(|p| format!(" {p}%"))
                .unwrap_or_default();
            writeln!(
                out,
                "Arctis Nova Pro ({}{bat})",
                if a.connected { "on" } else { "off" }
            )?;
            if let Some(st) = a.sidetone {
                writeln!(out, "  sidetone        {st}/128")?;
            }
            if let Some(eq) = a.eq {
                writeln!(out, "  eq              slot {eq}")?;
            }
        }
        return Ok(0);
    }
    let cur = snapshot()?.hardware;
    let action = match w.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["scarlett", "phantom" | "48v", v] => HardwareAction::ScarlettPhantom {
            on: hardware::parse_toggle(v, cur.scarlett.as_ref().map(|s| s.phantom_48v))
                .map_err(|e| anyhow!(e))?,
        },
        ["scarlett", "air", rest @ ..] if !rest.is_empty() => HardwareAction::ScarlettAir {
            mode: rest.join(" "),
        },
        ["scarlett", "safe", v] => HardwareAction::ScarlettSafe {
            on: hardware::parse_toggle(v, cur.scarlett.as_ref().and_then(|s| s.safe_mode))
                .map_err(|e| anyhow!(e))?,
        },
        ["scarlett", "level" | "inst", v] => HardwareAction::ScarlettInst {
            mode: (*v).to_string(),
        },
        ["scarlett", "monitor" | "direct-monitor", v] => HardwareAction::ScarlettDirectMonitor {
            on: hardware::parse_toggle(v, cur.scarlett.as_ref().map(|s| s.direct_monitor))
                .map_err(|e| anyhow!(e))?,
        },
        ["scarlett", "mix" | "monitor-mix", v] => {
            let pct: u8 = v
                .trim_end_matches('%')
                .parse()
                .map_err(|_| anyhow!("monitor mix must be 0 to 100"))?;
            HardwareAction::ScarlettMonitorMix {
                percent: pct.min(100),
            }
        }
        ["scarlett", "output" | "output-mix", v] => {
            let pct: u8 = v
                .trim_end_matches('%')
                .parse()
                .map_err(|_| anyhow!("output mix must be 0 to 100"))?;
            HardwareAction::ScarlettOutputMix {
                percent: pct.min(100),
            }
        }
        ["yeti", "mute", v] => HardwareAction::YetiMute {
            on: hardware::parse_toggle(v, cur.yeti.as_ref().map(|y| y.muted))
                .map_err(|e| anyhow!(e))?,
        },
        ["yeti", "gain", v] => {
            let (value, is_percent) = hardware::parse_yeti_gain(v).map_err(|e| anyhow!(e))?;
            HardwareAction::YetiGain { value, is_percent }
        }
        ["arctis", "sidetone", v] => {
            let level: u8 = v
                .parse()
                .ok()
                .filter(|n: &u8| *n <= 128)
                .ok_or_else(|| anyhow!("sidetone must be 0 to 128"))?;
            HardwareAction::ArctisSidetone { level }
        }
        ["arctis", "eq", v] => {
            let slot = match v.to_ascii_lowercase().as_str() {
                "0" | "flat" => 0,
                "1" | "bass" => 1,
                "2" | "focus" => 2,
                "3" | "smiley" => 3,
                _ => return Err(anyhow!("eq must be flat, bass, focus, smiley, or 0..3")),
            };
            HardwareAction::ArctisEq { slot }
        }
        _ => {
            return Err(anyhow!(
                "usage: points hw [scarlett <phantom|air|safe|level|monitor|mix|output> VALUE | yeti <mute|gain> VALUE | arctis <sidetone|eq> VALUE]"
            ));
        }
    };
    said(&Request::Hardware { action })
}

/// Runs the new `points bar` in this process after an upgrade replaced the
/// binary.
fn reexec_bar() {
    use std::os::unix::process::CommandExt;
    if let Some(exe) = paths::exe() {
        let err = std::process::Command::new(exe).arg("bar").exec();
        eprintln!("points: cannot restart the bar module: {err}");
    }
}

/// The waybar module: a JSON line per change, straight from the daemon.
fn bar() -> Result<i32> {
    let offline = serde_json::to_string(&points_core::bar::offline())?;
    let mut out = std::io::stdout().lock();
    let mut last = String::new();
    let mut started: Option<std::time::Instant> = None;
    loop {
        if paths::exe_replaced() {
            reexec_bar();
        }
        match points_core::protocol::subscribe_raw(SubKind::Bar) {
            Ok(lines) => {
                for line in lines {
                    let Ok(line) = line else { break };
                    if line != last {
                        writeln!(out, "{line}")?;
                        out.flush()?;
                        last = line;
                    }
                }
            }
            Err(_) if started.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) => {
                started = Some(std::time::Instant::now());
                let _ = ensure_daemon();
                continue;
            }
            Err(_) => {}
        }
        if last != offline {
            writeln!(out, "{offline}")?;
            out.flush()?;
            last = offline.clone();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(a: &[&str]) -> Vec<String> {
        a.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn arguments() {
        assert_eq!(words(&s(&["-5", "--input"]), &[]), ["-5"]);
        assert_eq!(words(&s(&["+5", "--quiet"]), &[]), ["+5"]);
        assert_eq!(
            words(&s(&["--view", "log", "arctis", "-x"]), &["--view"]),
            ["arctis"]
        );
        assert_eq!(
            option(&s(&["--view=devices"]), "--view").unwrap(),
            Some("devices")
        );
        assert!(option(&s(&["--view"]), "--view").is_err());
        assert!(check_options("vol", &s(&["-5%", "--quiet"])).is_ok());
        assert!(check_options("toggle", &s(&["--tab=log"])).is_ok());
        assert!(check_options("mute", &s(&["--inptu"])).is_err());
    }

    /// Every command and flag is in the man page and the completions.
    #[test]
    fn documented() {
        let man = include_str!("../../../packaging/man/points.1");
        let bash = include_str!("../../../packaging/completions/points.bash");
        let zsh = include_str!("../../../packaging/completions/_points");
        let fish = include_str!("../../../packaging/completions/points.fish");
        for word in [
            "toggle",
            "show",
            "hide",
            "open",
            "hw",
            "vol",
            "mute",
            "pick",
            "next",
            "mute-workspace",
            "move",
            "default",
            "listen",
            "on",
            "off",
            "rules",
            "test",
            "muted",
            "--json",
            "unmute",
            "probe",
            "ls",
            "why",
            "status",
            "bar",
            "daemon",
            "restart",
            "--input",
            "--quiet",
            "--json",
            "--center",
            "--view",
            "--tab",
            "doctor",
        ] {
            assert!(HELP.contains(word), "help lacks {word}");
            for (name, text) in [("man", man), ("bash", bash), ("zsh", zsh), ("fish", fish)] {
                let w = word.trim_start_matches('-');
                assert!(text.contains(w), "{name} lacks {word}");
            }
        }
    }
}
