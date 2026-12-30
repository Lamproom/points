//! PipeWire: `pw-dump --monitor` is the graph (one child, restarted when it
//! dies), and `wpctl` does the moving, so WirePlumber stays the one that
//! keeps what it is told (default nodes, volumes, mutes).

use points_core::graph::Class;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Runs `pw-dump --monitor` and hands each batch on until it ends. Returns
/// why it ended.
pub fn monitor(mut each: impl FnMut(Vec<points_core::graph::RawObject>)) -> String {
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
    for batch in points_core::graph::raw_batches(std::io::BufReader::with_capacity(1 << 16, out)) {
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

fn wait_sleep(
    child: &mut Child,
    deadline: Instant,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn wait_until(
    child: &mut Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

    let deadline = Instant::now() + timeout;
    // SAFETY: syscall invokes Linux pidfd_open with the child's pid and flags 0.
    let raw = unsafe {
        libc::syscall(
            libc::SYS_pidfd_open,
            child.id() as libc::c_int,
            0 as libc::c_uint,
        )
    };
    if raw < 0 {
        return wait_sleep(child, deadline);
    }
    // SAFETY: pidfd_open returned a new owned file descriptor on success.
    let fd = unsafe { OwnedFd::from_raw_fd(raw as RawFd) };
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Ok(None);
        }
        let ms = rem.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as libc::c_int;
        let mut pfd = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd points to one valid pollfd referencing our owned pidfd.
        let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
        if rc > 0 {
            return child.wait().map(Some);
        }
        if rc == 0 {
            return Ok(None);
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return wait_sleep(child, deadline);
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn wait_until(
    child: &mut Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    wait_sleep(child, Instant::now() + timeout)
}

/// One `wpctl` (or `pw-metadata`) call, at most 3 seconds.
fn tool(program: &str, args: &[String]) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    match wait_until(&mut child, Duration::from_secs(3)) {
        Ok(Some(status)) if status.success() => Ok(()),
        Ok(Some(status)) => {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                use std::io::Read;
                let _ = e.read_to_string(&mut err);
            }
            Err(format!(
                "{program} {} failed ({status}): {}",
                args.join(" "),
                err.trim()
            ))
        }
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("{program} {} did not answer", args.join(" ")))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    /// Makes a node the default output or input (and WirePlumber's
    /// configured one, so it sticks). Tagged with its class so sink and
    /// source switches coalesce separately.
    Default(u32, Class),
    /// An ordered fallback-stack hop (`guard_fallbacks`), never coalesced away.
    DefaultHop(u32),
    /// Volume as people see it, 1.0 at 100%.
    Volume(u32, f64),
    Mute(u32, bool),
    /// Sends a stream to a device by its `node.name` (`target.object` in
    /// the default metadata, what pavucontrol does through pipewire-pulse),
    /// or with `None` lets it follow the default again. WirePlumber does
    /// the moving.
    Target(u32, Option<String>),
}

pub fn run(cmd: &Cmd) -> Result<(), String> {
    let (program, args): (&str, Vec<String>) = match cmd {
        Cmd::Default(id, _) | Cmd::DefaultHop(id) => {
            ("wpctl", vec!["set-default".into(), id.to_string()])
        }
        Cmd::Volume(id, v) => (
            "wpctl",
            vec![
                "set-volume".into(),
                id.to_string(),
                format!("{:.4}", v.max(0.0)),
            ],
        ),
        Cmd::Mute(id, on) => (
            "wpctl",
            vec![
                "set-mute".into(),
                id.to_string(),
                if *on { "1" } else { "0" }.into(),
            ],
        ),
        Cmd::Target(id, Some(name)) => (
            "pw-metadata",
            vec![id.to_string(), "target.object".into(), name.clone()],
        ),
        Cmd::Target(id, None) => (
            "pw-metadata",
            vec!["-d".into(), id.to_string(), "target.object".into()],
        ),
    };
    tool(program, &args)
}
