//! Native hardware interface controls for Focusrite Scarlett (Solo / 2i2 /
//! 4i4 4th Gen) and Logitech Yeti X via ALSA (`amixer` + zero-polling
//! `SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS` + `/dev/snd` inotify), plus bridged
//! Arctis Nova Pro Wireless tuning requests over Coupler's socket.

use points_core::hardware::{
    self, ArctisState, HardwareAction, HardwareState, ScarlettState, YetiState,
};
use points_core::paths;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const AMIXER_TIMEOUT: Duration = Duration::from_secs(3);

/// Linux `_IOWR('U', 0x16, int)` verified against `/usr/include/sound/asound.h`.
#[cfg(target_os = "linux")]
const SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS: libc::c_ulong = 0xc004_5516;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardKind {
    Scarlett,
    Yeti,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundCard {
    pub card: u32,
    pub kind: CardKind,
    pub name: String,
}

pub enum HwCmd {
    Apply(HardwareAction, mpsc::Sender<Result<String, String>>),
    /// Refreshes Arctis state from Coupler's daemon snapshot.
    RefreshArctis,
}

fn sysfs_sound_dir() -> PathBuf {
    std::env::var_os("POINTS_SOUND_SYSFS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/sys/class/sound"))
}

fn hardware_disabled() -> bool {
    std::env::var_os("POINTS_NO_HARDWARE").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Discovers Scarlett and Yeti X USB audio cards from sysfs (or `POINTS_SOUND_SYSFS`
/// in tests). Falls back to `/proc/asound/cards` descriptions if `usbid` is absent.
pub fn discover_cards() -> Vec<SoundCard> {
    if hardware_disabled() {
        return Vec::new();
    }
    let dir = sysfs_sound_dir();
    let proc_cards = if std::env::var_os("POINTS_SOUND_SYSFS").is_none() {
        std::fs::read_to_string("/proc/asound/cards").unwrap_or_default()
    } else {
        String::new()
    };
    discover_in(&dir, &proc_cards)
}

fn discover_in(dir: &Path, proc_cards: &str) -> Vec<SoundCard> {
    let mut cards = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return cards;
    };
    let mut card_nums = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let s = fname.to_string_lossy();
        if let Some(rest) = s.strip_prefix("card")
            && let Ok(num) = rest.parse::<u32>()
        {
            card_nums.push((num, entry.path()));
        }
    }
    card_nums.sort_by_key(|(n, _)| *n);
    for (num, path) in card_nums {
        let usbid = std::fs::read_to_string(path.join("device/usbid"))
            .or_else(|_| std::fs::read_to_string(path.join("usbid")))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let proc_name = proc_card_name(proc_cards, num);
        let id = std::fs::read_to_string(path.join("id"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let label = proc_name.clone().unwrap_or_else(|| {
            if !id.is_empty() {
                id.clone()
            } else {
                format!("card{num}")
            }
        });
        let kind = if usbid.starts_with("1235:") || label.to_ascii_lowercase().contains("scarlett")
        {
            Some(CardKind::Scarlett)
        } else if usbid == "046d:0aaf" || label.to_ascii_lowercase().contains("yeti x") {
            Some(CardKind::Yeti)
        } else {
            None
        };
        if let Some(kind) = kind {
            let name = match (kind, proc_name) {
                (_, Some(n)) if !n.is_empty() => n,
                (CardKind::Scarlett, _) => "Focusrite Scarlett".into(),
                (CardKind::Yeti, _) => "Yeti X".into(),
            };
            cards.push(SoundCard {
                card: num,
                kind,
                name,
            });
        }
    }
    cards
}

fn proc_card_name(proc_cards: &str, card: u32) -> Option<String> {
    let prefix = format!("{card} [");
    for line in proc_cards.lines() {
        let t = line.trim_start();
        if t.starts_with(&prefix) {
            if let Some(dash) = t.find(" - ") {
                return Some(t[dash + 3..].trim().to_string());
            }
            if let Some(after) = t.split_once("]: ") {
                return Some(after.1.trim().to_string());
            }
        }
    }
    None
}

fn run_amixer(args: &[String]) -> Result<String, String> {
    let mut child = Command::new("amixer")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run amixer: {e}"))?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = out_pipe.take() {
            let _ = r.read_to_string(&mut s);
        }
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = err_pipe.take() {
            let _ = r.read_to_string(&mut s);
        }
        s
    });
    match crate::pw::wait_until(&mut child, AMIXER_TIMEOUT) {
        Ok(Some(status)) if status.success() => Ok(out_reader.join().unwrap_or_default()),
        Ok(Some(status)) => {
            let err = err_reader.join().unwrap_or_default();
            let _ = out_reader.join();
            Err(format!(
                "amixer {} failed ({status}): {}",
                args.join(" "),
                err.trim()
            ))
        }
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            Err(format!("amixer {} timed out", args.join(" ")))
        }
    }
}

fn read_card_contents(card: u32) -> Result<String, String> {
    run_amixer(&["-c".into(), card.to_string(), "contents".into()])
}

fn cset(card: u32, control: &str, value: &str) -> Result<(), String> {
    run_amixer(&[
        "-c".into(),
        card.to_string(),
        "cset".into(),
        format!("name={control}"),
        value.to_string(),
    ])
    .map(|_| ())
}

pub fn read_scarlett(card: &SoundCard) -> Option<ScarlettState> {
    let text = read_card_contents(card.card).ok()?;
    Some(hardware::parse_scarlett(card.card, &card.name, &text))
}

pub fn read_yeti(card: &SoundCard) -> Option<YetiState> {
    let text = read_card_contents(card.card).ok()?;
    Some(hardware::parse_yeti(card.card, &card.name, &text))
}

pub fn read_all_alsa(cards: &[SoundCard]) -> (Option<ScarlettState>, Option<YetiState>) {
    let mut scarlett = None;
    let mut yeti = None;
    for c in cards {
        match c.kind {
            CardKind::Scarlett if scarlett.is_none() => scarlett = read_scarlett(c),
            CardKind::Yeti if yeti.is_none() => yeti = read_yeti(c),
            _ => {}
        }
    }
    (scarlett, yeti)
}

/// Fetches the Arctis Nova Pro state from Coupler's daemon snapshot.
pub fn fetch_arctis() -> Option<ArctisState> {
    let snap = crate::peers::ask("coupler", "{\"cmd\":\"snapshot\"}")?;
    let devices = snap.get("snapshot")?.get("devices")?.as_array()?;
    let d = devices.iter().find(|d| {
        d.get("kind").and_then(|v| v.as_str()) == Some("headset")
            || d.get("id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id.starts_with("hid:1038:"))
    })?;
    let tuning = d.get("tuning");
    Some(ArctisState {
        connected: d
            .get("connected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        battery_percent: d
            .get("battery_percent")
            .and_then(|v| v.as_u64())
            .map(|v| v as u8),
        charging: d.get("charging").and_then(|v| v.as_bool()),
        sidetone: tuning
            .and_then(|t| t.get("sidetone"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u8),
        eq: tuning
            .and_then(|t| t.get("eq"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u8),
        can_tune: tuning.is_some(),
    })
}

fn coupler_headset_cmd(action: serde_json::Value) -> Result<String, String> {
    let req = serde_json::json!({ "cmd": "headset", "action": action });
    let mut s = std::os::unix::net::UnixStream::connect(paths::peer_socket("coupler"))
        .map_err(|_| "Coupler daemon is not running".to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
    use std::io::{BufRead, BufReader, Write};
    let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    line.push('\n');
    s.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(s)
        .read_line(&mut reply)
        .map_err(|e| format!("Coupler did not answer: {e}"))?;
    let v: serde_json::Value =
        serde_json::from_str(&reply).map_err(|e| format!("bad reply from Coupler: {e}"))?;
    if v.get("ok").and_then(|b| b.as_bool()) == Some(true) {
        Ok(v.get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("updated")
            .to_string())
    } else {
        Err(v
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("Coupler refused the headset command")
            .to_string())
    }
}

/// Applies one hardware action, returning `(description, refreshed_state)`.
pub fn apply(
    action: &HardwareAction,
    dry_run: bool,
    cur: &HardwareState,
) -> Result<(String, HardwareState), String> {
    if dry_run {
        return Ok((format!("dry run: {action:?}"), cur.clone()));
    }
    let cards = discover_cards();
    let mut next = cur.clone();
    let scarlett_card = |next: &mut HardwareState| -> Result<(u32, ScarlettState), String> {
        let card = cards
            .iter()
            .find(|c| c.kind == CardKind::Scarlett)
            .ok_or_else(|| "no Focusrite Scarlett interface found".to_string())?;
        let sc = read_scarlett(card).unwrap_or_else(|| {
            next.scarlett.clone().unwrap_or(ScarlettState {
                card: card.card,
                name: card.name.clone(),
                ..Default::default()
            })
        });
        Ok((card.card, sc))
    };
    let yeti_card = |next: &mut HardwareState| -> Result<(u32, YetiState), String> {
        let card = cards
            .iter()
            .find(|c| c.kind == CardKind::Yeti)
            .ok_or_else(|| "no Yeti X microphone found".to_string())?;
        let y = read_yeti(card).unwrap_or_else(|| {
            next.yeti.clone().unwrap_or(YetiState {
                card: card.card,
                name: card.name.clone(),
                ..Default::default()
            })
        });
        Ok((card.card, y))
    };
    let said = match action {
        HardwareAction::ScarlettPhantom { on } => {
            let (card, sc) = scarlett_card(&mut next)?;
            let ctl = sc
                .phantom_control
                .as_deref()
                .unwrap_or("Line In 2 Phantom Power Capture Switch");
            cset(card, ctl, if *on { "on" } else { "off" })?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett 48V {}", if *on { "on" } else { "off" })
        }
        HardwareAction::ScarlettAir { mode } => {
            let (card, sc) = scarlett_card(&mut next)?;
            let ctl = sc
                .air_control
                .as_deref()
                .ok_or_else(|| "Scarlett has no Air control".to_string())?;
            let item = hardware::normalize_air_mode(mode, &sc.air_options)?;
            cset(card, ctl, item)?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett Air {item}")
        }
        HardwareAction::ScarlettSafe { on } => {
            let (card, sc) = scarlett_card(&mut next)?;
            let ctl = sc.safe_control.as_deref().ok_or_else(|| {
                format!("{} does not expose a Safe mode control in ALSA", sc.name)
            })?;
            cset(card, ctl, if *on { "on" } else { "off" })?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett Safe {}", if *on { "on" } else { "off" })
        }
        HardwareAction::ScarlettInst { mode } => {
            let (card, sc) = scarlett_card(&mut next)?;
            let ctl = sc
                .inst_control
                .as_deref()
                .ok_or_else(|| "Scarlett has no Line/Inst control".to_string())?;
            let item = hardware::normalize_inst_mode(mode, &sc.inst_options)?;
            cset(card, ctl, item)?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett input {item}")
        }
        HardwareAction::ScarlettDirectMonitor { on } => {
            let (card, _) = scarlett_card(&mut next)?;
            cset(
                card,
                "Direct Monitor Playback Switch",
                if *on { "on" } else { "off" },
            )?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett Direct Monitor {}", if *on { "on" } else { "off" })
        }
        HardwareAction::ScarlettMonitorMix { percent } => {
            let (card, sc) = scarlett_card(&mut next)?;
            let raw = sc.raw_for_mix_percent(*percent).to_string();
            for ctl in [
                "Monitor Mix A Input 03 Playback Volume",
                "Monitor Mix A Input 04 Playback Volume",
                "Monitor Mix B Input 03 Playback Volume",
                "Monitor Mix B Input 04 Playback Volume",
            ] {
                let _ = cset(card, ctl, &raw);
            }
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett monitor mix {}%", (*percent).min(100))
        }
        HardwareAction::ScarlettOutputMix { percent } => {
            let (card, sc) = scarlett_card(&mut next)?;
            let raw = sc.raw_for_mix_percent(*percent).to_string();
            cset(card, "Mix A Input 01 Playback Volume", &raw)?;
            let _ = cset(card, "Mix B Input 02 Playback Volume", &raw);
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.scarlett = read_scarlett(c);
            format!("Scarlett output mix {}%", (*percent).min(100))
        }
        HardwareAction::YetiMute { on } => {
            let (card, _) = yeti_card(&mut next)?;
            // ALSA Mic Capture Switch is inverted: off means muted.
            cset(card, "Mic Capture Switch", if *on { "off" } else { "on" })?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.yeti = read_yeti(c);
            format!("Yeti X {}", if *on { "muted" } else { "unmuted" })
        }
        HardwareAction::YetiGain { value, is_percent } => {
            let (card, y) = yeti_card(&mut next)?;
            let raw = if *is_percent {
                y.raw_for_percent((*value).min(100) as u8)
            } else {
                (*value).clamp(y.gain_min, y.gain_max)
            };
            cset(card, "Mic Capture Volume", &raw.to_string())?;
            let c = cards.iter().find(|c| c.card == card).unwrap();
            next.yeti = read_yeti(c);
            let pct = next.yeti.as_ref().map(|y| y.gain_percent()).unwrap_or(0);
            format!("Yeti X gain {pct}%")
        }
        HardwareAction::ArctisSidetone { level } => {
            let msg = coupler_headset_cmd(serde_json::json!({ "sidetone": (*level).min(128) }))?;
            next.arctis = fetch_arctis().or(next.arctis);
            format!("Arctis {msg}")
        }
        HardwareAction::ArctisEq { slot } => {
            let msg = coupler_headset_cmd(serde_json::json!({ "eq": (*slot).min(3) }))?;
            next.arctis = fetch_arctis().or(next.arctis);
            format!("Arctis {msg}")
        }
    };
    Ok((said, next))
}

/// Opens `/dev/snd/controlC<card>` subscribed to ALSA control events.
#[cfg(target_os = "linux")]
fn open_ctl_fd(card: u32) -> Option<OwnedFd> {
    let path = std::ffi::CString::new(format!("/dev/snd/controlC{card}")).ok()?;
    // SAFETY: valid C path; returned descriptor is checked and wrapped in OwnedFd.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut subscribe: libc::c_int = 1;
    // SAFETY: ioctl subscribes to ALSA control change notifications on this control fd.
    let rc = unsafe {
        libc::ioctl(
            fd.as_raw_fd(),
            SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS,
            &mut subscribe,
        )
    };
    if rc < 0 {
        return None;
    }
    Some(fd)
}

#[cfg(target_os = "linux")]
fn open_snd_inotify() -> Option<OwnedFd> {
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let path = std::ffi::CString::new("/dev/snd").ok()?;
    let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB;
    let wd = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), path.as_ptr(), mask) };
    if wd < 0 {
        return None;
    }
    Some(fd)
}

#[cfg(target_os = "linux")]
fn drain_fd(fd: &OwnedFd) {
    let mut buf = [0u8; 512];
    loop {
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

/// Zero-polling ALSA event listener thread: watches controlC* events and
/// `/dev/snd` hotplug, calling `on_update` whenever hardware state changes.
#[cfg(target_os = "linux")]
pub fn watch(mut on_update: impl FnMut(Option<ScarlettState>, Option<YetiState>)) {
    if hardware_disabled() {
        return;
    }
    let ino = open_snd_inotify();
    loop {
        let cards = discover_cards();
        let (sc, yt) = read_all_alsa(&cards);
        on_update(sc, yt);
        // If using a fake sysfs directory (tests), do not open real /dev/snd nodes.
        let mut ctl_fds: Vec<OwnedFd> = if std::env::var_os("POINTS_SOUND_SYSFS").is_some() {
            Vec::new()
        } else {
            cards.iter().filter_map(|c| open_ctl_fd(c.card)).collect()
        };
        if ctl_fds.is_empty() && ino.is_none() {
            // No events available at all; idle quietly until shutdown.
            std::thread::sleep(Duration::from_secs(60));
            continue;
        }
        loop {
            let mut pfds = Vec::with_capacity(ctl_fds.len() + 1);
            if let Some(i) = &ino {
                pfds.push(libc::pollfd {
                    fd: i.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            for fd in &ctl_fds {
                pfds.push(libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, -1) };
            if rc < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            let mut hotplug = false;
            let mut idx = 0usize;
            if let Some(i) = &ino {
                if pfds[idx].revents != 0 {
                    drain_fd(i);
                    hotplug = true;
                }
                idx += 1;
            }
            let mut ctl_changed = false;
            let mut dead = false;
            for fd in &ctl_fds {
                let ev = pfds[idx].revents;
                if ev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    dead = true;
                } else if ev & libc::POLLIN != 0 {
                    drain_fd(fd);
                    ctl_changed = true;
                }
                idx += 1;
            }
            if hotplug || dead {
                ctl_fds.clear();
                std::thread::sleep(Duration::from_millis(250));
                break;
            }
            if ctl_changed {
                // Coalesce multi-control bursts from ALSA / physical knobs.
                std::thread::sleep(Duration::from_millis(60));
                for fd in &ctl_fds {
                    drain_fd(fd);
                }
                let (sc, yt) = read_all_alsa(&cards);
                on_update(sc, yt);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn watch(mut on_update: impl FnMut(Option<ScarlettState>, Option<YetiState>)) {
    let cards = discover_cards();
    let (sc, yt) = read_all_alsa(&cards);
    on_update(sc, yt);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_scarlett_and_yeti_from_sysfs_fixture() {
        let root = std::env::temp_dir().join(format!("points-hw-disc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let c4 = root.join("card4/device");
        let c5 = root.join("card5/device");
        let c0 = root.join("card0/device");
        std::fs::create_dir_all(&c4).unwrap();
        std::fs::create_dir_all(&c5).unwrap();
        std::fs::create_dir_all(&c0).unwrap();
        std::fs::write(c4.join("usbid"), "046d:0aaf\n").unwrap();
        std::fs::write(root.join("card4/id"), "X\n").unwrap();
        std::fs::write(c5.join("usbid"), "1235:8218\n").unwrap();
        std::fs::write(root.join("card5/id"), "Gen\n").unwrap();
        std::fs::write(c0.join("usbid"), "10de:2204\n").unwrap();
        let proc = " 4 [X              ]: USB-Audio - Yeti X\n                      Blue Microphones Yeti X at usb-1\n 5 [Gen            ]: USB-Audio - Scarlett Solo 4th Gen\n                      Focusrite Scarlett Solo 4th Gen at usb-2\n";
        let cards = discover_in(&root, proc);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].kind, CardKind::Yeti);
        assert_eq!(cards[0].card, 4);
        assert_eq!(cards[1].kind, CardKind::Scarlett);
        assert_eq!(cards[1].card, 5);
        assert!(cards[1].name.contains("Scarlett Solo 4th Gen"));
    }
}
