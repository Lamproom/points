//! The daemon socket: newline-delimited JSON, one request per line, the
//! same shapes as the other Lamproom daemons (`{"cmd":"toggle","anchor":
//! {...}}`, `{"event":"show",...}`).

use crate::Anchor;
use crate::model::Snapshot;
use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SubKind {
    /// Snapshots, show/hide and pop-ups, for the drawer process.
    Board,
    /// Waybar JSON lines, already formatted.
    Bar,
}

/// What a volume or mute request acts on.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Target {
    /// The default output.
    #[default]
    Output,
    /// The default input.
    Input,
    /// One output, input or app stream, by its PipeWire id.
    Node { id: u32 },
}

/// A volume change.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Change {
    /// Up or down by this many percent.
    Step { by: i32 },
    /// To this percent.
    Set { percent: u32 },
}

impl Change {
    /// Reads `+5`, `-5`, `up`, `down` or `40` (`step` for up and down).
    pub fn parse(s: &str, step: u32) -> Option<Change> {
        let s = s.trim().trim_end_matches('%');
        match s {
            "up" => return Some(Change::Step { by: step as i32 }),
            "down" => return Some(Change::Step { by: -(step as i32) }),
            _ => {}
        }
        if let Some(n) = s.strip_prefix('+') {
            return n.parse().ok().map(|by| Change::Step { by });
        }
        if s.starts_with('-') {
            return s.parse().ok().map(|by| Change::Step { by });
        }
        s.parse().ok().map(|percent| Change::Set { percent })
    }

    /// The new volume (0.0 to `max`) from the current one.
    pub fn apply(self, current: f64, max: f64) -> f64 {
        let v = match self {
            // Steps land on the grid, so 47% up by 5 is 50%, not 52%.
            Change::Step { by } => {
                let pct = (current * 100.0).round() as i32;
                let next = if by > 0 {
                    (pct / by + 1) * by
                } else if by < 0 {
                    let b = -by;
                    ((pct + b - 1) / b - 1) * b
                } else {
                    pct
                };
                next as f64 / 100.0
            }
            Change::Set { percent } => percent as f64 / 100.0,
        };
        v.clamp(0.0, max)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Snapshot,
    Subscribe {
        kind: SubKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    Hide,
    /// Changes a volume. `osd` shows the pop-up (the keys do, the drawer's
    /// sliders do not).
    Volume {
        #[serde(default)]
        target: Target,
        change: Change,
        #[serde(default)]
        osd: bool,
    },
    /// Mutes or unmutes; `null` flips it.
    Mute {
        #[serde(default)]
        target: Target,
        #[serde(default)]
        on: Option<bool>,
        #[serde(default)]
        osd: bool,
    },
    /// Makes a device the default: by short name, node name, description
    /// or PipeWire id, the closest match wins.
    Pick {
        #[serde(default)]
        input: bool,
        name: String,
    },
    /// The next output (or input) that is present.
    Cycle {
        #[serde(default)]
        input: bool,
    },
    /// Sends one app's stream to another output (or, for a recording app,
    /// input): `app` is its PipeWire id or any part of its name, `to` a
    /// device as `pick` reads it. `to` empty or `default` lets it follow the
    /// default again. Points remembers the app's device for its next stream.
    Move {
        app: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    /// Plays held apps (on a muted workspace) on the real output while
    /// `on`: one app by id or name, or every held one. A key bound to
    /// press and release, or the drawer's button, holds it.
    Listen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<String>,
        on: bool,
    },
    /// Clears the mute WirePlumber stored for an app (one of the
    /// snapshot's `start_muted`, by name), so its next stream starts
    /// unmuted, and unmutes its streams playing now.
    Unmute {
        app: String,
    },
    /// Mutes or unmutes a workspace's apps; `null` is the focused one.
    /// `on`: `Some(true)` mutes idempotently, `Some(false)` unmutes, `None` toggles.
    MuteWorkspace {
        #[serde(default)]
        workspace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<bool>,
    },
    /// Opens the Tier 5 full window ("Mixer & Patchbay").
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<Session>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    /// Changes a hardware mixer control (Scarlett, Yeti X, or Arctis via Coupler).
    Hardware {
        action: crate::hardware::HardwareAction,
    },
    /// Stops the daemon, for `points restart`.
    Quit,
    /// Tells the daemon whether the drawer is open, so snapshots are sent
    /// only while someone can see them.
    Presence {
        open: bool,
    },
}

/// The desktop session a click came from, for starting the drawer in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Session {
    pub wayland_display: Option<String>,
    pub hyprland: Option<String>,
    pub sway: Option<String>,
    pub niri: Option<String>,
    #[serde(default)]
    pub roadbed: Option<String>,
    #[serde(default)]
    pub roadbed_shell: Option<String>,
}

impl Session {
    const VARS: [&'static str; 6] = [
        "WAYLAND_DISPLAY",
        "HYPRLAND_INSTANCE_SIGNATURE",
        "SWAYSOCK",
        "NIRI_SOCKET",
        "ROADBED_SOCKET",
        "ROADBED_SHELL_SOCKET",
    ];

    /// This process's session, or `None` outside a Wayland one.
    pub fn current() -> Option<Session> {
        let [w, h, s, n, r, rs] =
            Self::VARS.map(|v| std::env::var(v).ok().filter(|v| !v.is_empty()));
        w.is_some().then_some(Session {
            wayland_display: w,
            hyprland: h,
            sway: s,
            niri: n,
            roadbed: r,
            roadbed_shell: rs,
        })
    }

    /// The variables to set (or, with `None`, unset) to run something in it.
    pub fn vars(&self) -> [(&'static str, Option<&str>); 6] {
        let values = [
            self.wayland_display.as_deref(),
            self.hyprland.as_deref(),
            self.sway.as_deref(),
            self.niri.as_deref(),
            self.roadbed.as_deref(),
            self.roadbed_shell.as_deref(),
        ];
        std::array::from_fn(|i| (Self::VARS[i], values[i]))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Reply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Box<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What a command did, in a few words ("Arctis 45%").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
    /// In a `ping` reply: the daemon's binary was replaced by an upgrade.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

impl Reply {
    pub fn ok() -> Reply {
        Reply {
            ok: true,
            ..Default::default()
        }
    }

    pub fn said(text: impl Into<String>) -> Reply {
        Reply {
            ok: true,
            said: Some(text.into()),
            ..Default::default()
        }
    }

    pub fn err(e: impl ToString) -> Reply {
        Reply {
            ok: false,
            error: Some(e.to_string()),
            ..Default::default()
        }
    }
}

/// The volume pop-up: which device changed, and to what.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Osd {
    /// The endpoint's icon name (see `bar::glyph`).
    pub icon: String,
    pub title: String,
    /// 0.0 to 1.0; none for a pop-up without a bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    pub muted: bool,
    /// A second line, such as why the output moved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Snapshot {
        snapshot: Box<Snapshot>,
    },
    Show {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    Toggle {
        #[serde(default)]
        anchor: Option<Anchor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    Hide,
    /// Opens the Tier 5 Mixer & Patchbay window.
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<String>,
    },
    Osd {
        osd: Osd,
    },
    /// The daemon is going away for good: the drawer exits too.
    Quit,
}

/// Sends one request and reads one reply, waiting at most `timeout`.
pub fn request_within(req: &Request, timeout: Duration) -> Result<Reply> {
    let path = crate::paths::socket_path();
    exchange(crate::transport::connect_to(&path, Some(timeout))?, req)
}

/// Sends one request and reads one reply on an already-connected stream.
pub fn request_on(s: crate::transport::Stream, req: &Request) -> Result<Reply> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    exchange(s, req)
}

/// Sends one request and reads one reply, with the friendly error when the
/// daemon is not running.
pub fn request(req: &Request) -> Result<Reply> {
    request_on(crate::transport::connect()?, req)
}

fn exchange(mut s: crate::transport::Stream, req: &Request) -> Result<Reply> {
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut reader = BufReader::new(s);
    let mut out = String::new();
    reader.read_line(&mut out).map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            anyhow!("the daemon did not answer")
        }
        _ => e.into(),
    })?;
    serde_json::from_str(&out).map_err(|e| anyhow!("bad reply from daemon: {e}"))
}

/// The request that subscribes, as one line with its newline.
pub fn subscribe_line(kind: SubKind) -> String {
    let mut line = serde_json::to_string(&Request::Subscribe {
        kind,
        version: Some(crate::version()),
    })
    .expect("a request always serializes");
    line.push('\n');
    line
}

/// Subscribes and yields raw lines until the daemon goes away.
pub fn subscribe_raw(kind: SubKind) -> Result<impl Iterator<Item = std::io::Result<String>>> {
    let mut s = crate::transport::connect()?;
    s.write_all(subscribe_line(kind).as_bytes())?;
    Ok(BufReader::new(s).lines())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_shapes() {
        let r: Request = serde_json::from_str(r#"{"cmd":"toggle"}"#).unwrap();
        assert_eq!(
            r,
            Request::Toggle {
                anchor: None,
                session: None,
                view: None
            }
        );
        let s = serde_json::to_string(&Request::Volume {
            target: Target::Node { id: 7 },
            change: Change::Step { by: 5 },
            osd: true,
        })
        .unwrap();
        assert_eq!(
            s,
            r#"{"cmd":"volume","target":{"kind":"node","id":7},"change":{"kind":"step","by":5},"osd":true}"#
        );
        let r: Request = serde_json::from_str(r#"{"cmd":"mute"}"#).unwrap();
        assert_eq!(
            r,
            Request::Mute {
                target: Target::Output,
                on: None,
                osd: false
            }
        );
        let r: Request = serde_json::from_str(r#"{"cmd":"move","app":"mpv","to":"desk"}"#).unwrap();
        assert_eq!(
            r,
            Request::Move {
                app: "mpv".into(),
                to: Some("desk".into())
            }
        );
        assert_eq!(
            serde_json::to_string(&Event::Hide).unwrap(),
            r#"{"event":"hide"}"#
        );
        let mw: Request =
            serde_json::from_str(r#"{"cmd":"mute_workspace","workspace":"10"}"#).unwrap();
        assert_eq!(
            mw,
            Request::MuteWorkspace {
                workspace: Some("10".into()),
                on: None
            }
        );
        let mw_on: Request =
            serde_json::from_str(r#"{"cmd":"mute_workspace","workspace":"10","on":true}"#).unwrap();
        assert_eq!(
            mw_on,
            Request::MuteWorkspace {
                workspace: Some("10".into()),
                on: Some(true)
            }
        );
        let open: Request = serde_json::from_str(r#"{"cmd":"open","view":"patchbay"}"#).unwrap();
        assert_eq!(
            open,
            Request::Open {
                session: None,
                view: Some("patchbay".into())
            }
        );
        let hw = serde_json::to_string(&Request::Hardware {
            action: crate::hardware::HardwareAction::ScarlettPhantom { on: true },
        })
        .unwrap();
        assert_eq!(
            hw,
            r#"{"cmd":"hardware","action":{"kind":"scarlett_phantom","on":true}}"#
        );
    }

    #[test]
    fn volume_changes() {
        assert_eq!(Change::parse("+5", 5), Some(Change::Step { by: 5 }));
        assert_eq!(Change::parse("-5%", 5), Some(Change::Step { by: -5 }));
        assert_eq!(Change::parse("up", 2), Some(Change::Step { by: 2 }));
        assert_eq!(Change::parse("40", 5), Some(Change::Set { percent: 40 }));
        assert_eq!(Change::parse("loud", 5), None);
        let up = Change::Step { by: 5 };
        let down = Change::Step { by: -5 };
        assert!((up.apply(0.47, 1.0) - 0.50).abs() < 1e-9);
        assert!((up.apply(0.50, 1.0) - 0.55).abs() < 1e-9);
        assert!((down.apply(0.47, 1.0) - 0.45).abs() < 1e-9);
        assert!((down.apply(0.50, 1.0) - 0.45).abs() < 1e-9);
        assert!((down.apply(0.02, 1.0) - 0.0).abs() < 1e-9);
        assert!((up.apply(0.98, 1.0) - 1.0).abs() < 1e-9);
        assert!((Change::Set { percent: 150 }.apply(0.2, 1.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn session_vars_and_backwards_compat() {
        let s = Session {
            wayland_display: Some("wayland-1".into()),
            roadbed: Some("/run/user/1000/roadbed.sock".into()),
            roadbed_shell: Some("/run/user/1000/roadbed-shell.sock".into()),
            ..Default::default()
        };
        assert_eq!(
            s.vars(),
            [
                ("WAYLAND_DISPLAY", Some("wayland-1")),
                ("HYPRLAND_INSTANCE_SIGNATURE", None),
                ("SWAYSOCK", None),
                ("NIRI_SOCKET", None),
                ("ROADBED_SOCKET", Some("/run/user/1000/roadbed.sock")),
                (
                    "ROADBED_SHELL_SOCKET",
                    Some("/run/user/1000/roadbed-shell.sock")
                ),
            ]
        );
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Session>(&json).unwrap(), s);

        let legacy: Session = serde_json::from_str(
            r#"{"wayland_display":"wayland-1","niri":"/run/user/1000/niri.sock"}"#,
        )
        .unwrap();
        assert_eq!(legacy.wayland_display.as_deref(), Some("wayland-1"));
        assert_eq!(legacy.niri.as_deref(), Some("/run/user/1000/niri.sock"));
        assert_eq!(legacy.roadbed, None);
        assert_eq!(legacy.roadbed_shell, None);
        assert_eq!(legacy.vars()[4], ("ROADBED_SOCKET", None));
        assert_eq!(legacy.vars()[5], ("ROADBED_SHELL_SOCKET", None));
    }
}
