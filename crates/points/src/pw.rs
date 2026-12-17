//! PipeWire: `pw-dump --monitor` is the graph (one child, restarted when it
//! dies), and `wpctl` does the moving, so WirePlumber stays the one that
//! keeps what it is told (default nodes, volumes, mutes).

use std::process::{Command, Stdio};
use std::time::Duration;

/// Runs `pw-dump --monitor` and hands each batch on until it ends. Returns
/// why it ended.
pub fn monitor(mut each: impl FnMut(Vec<serde_json::Value>)) -> String {
    let child = Command::new("pw-dump")
        .args(["--monitor", "--no-colors"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => return format!("cannot run pw-dump: {e}"),
    };
    let Some(out) = child.stdout.take() else {
        return "pw-dump has no output".into();
    };
    let mut why = "pw-dump ended".to_string();
    for batch in points_core::graph::batches(std::io::BufReader::with_capacity(1 << 16, out)) {
        match batch {
            Ok(b) => each(b),
            Err(e) => {
                why = format!("pw-dump: {e}");
                break;
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    why
}

/// One `wpctl` call, at most 3 seconds.
fn wpctl(args: &[String]) -> Result<(), String> {
    let mut child = Command::new("wpctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run wpctl: {e}"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    use std::io::Read;
                    let _ = e.read_to_string(&mut err);
                }
                return Err(format!(
                    "wpctl {} failed ({status}): {}",
                    args.join(" "),
                    err.trim()
                ));
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wpctl {} did not answer", args.join(" ")));
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Makes a node the default output or input (and WirePlumber's
    /// configured one, so it sticks).
    Default(u32),
    /// Volume as people see it, 1.0 at 100%.
    Volume(u32, f64),
    Mute(u32, bool),
}

pub fn run(cmd: &Cmd) -> Result<(), String> {
    let args: Vec<String> = match cmd {
        Cmd::Default(id) => vec!["set-default".into(), id.to_string()],
        Cmd::Volume(id, v) => vec![
            "set-volume".into(),
            id.to_string(),
            format!("{:.4}", v.max(0.0)),
        ],
        Cmd::Mute(id, on) => vec![
            "set-mute".into(),
            id.to_string(),
            if *on { "1" } else { "0" }.into(),
        ],
    };
    wpctl(&args)
}
