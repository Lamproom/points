//! The route log: every change of output, input or mute with its reason,
//! one JSON line each in `~/.local/state/points/route.log`. `points why`
//! reads it.

use crate::model::LogLine;
use std::io::{BufRead, Write};
use std::path::Path;

/// How many lines the daemon keeps in memory.
pub const KEEP: usize = 200;

/// How many of them a snapshot carries, which is what the drawer shows.
pub const SHOWN: usize = 80;

/// The log is cut back to this many lines when it grows past twice that.
const FILE_KEEP: usize = 5000;

pub fn append(path: &Path, line: &LogLine) {
    let Ok(text) = serde_json::to_string(line) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = crate::paths::private_dir(dir);
    }
    let trim = std::fs::metadata(path).is_ok_and(|m| m.len() > (FILE_KEEP as u64) * 2 * 160);
    if trim {
        let mut lines = read(path, FILE_KEEP);
        lines.push(line.clone());
        let body: String = lines
            .iter()
            .filter_map(|l| serde_json::to_string(l).ok())
            .map(|l| l + "\n")
            .collect();
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{text}");
    }
}

/// The last `n` lines, oldest first.
pub fn read(path: &Path, n: usize) -> Vec<LogLine> {
    let Ok(f) = std::fs::File::open(path) else {
        return vec![];
    };
    let mut out: std::collections::VecDeque<LogLine> = std::collections::VecDeque::new();
    for line in std::io::BufReader::new(f).lines().map_while(Result::ok) {
        if let Ok(l) = serde_json::from_str::<LogLine>(&line) {
            out.push_back(l);
            if out.len() > n {
                out.pop_front();
            }
        }
    }
    out.into()
}

/// `12:31` in local time.
pub fn clock(at_ms: u64) -> String {
    let secs = (at_ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes into the tm we own.
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return "--:--".into();
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

/// A line as `points why` and the drawer print it.
pub fn render(l: &LogLine) -> String {
    format!("{} {:<5} {:<10} {}", clock(l.at), l.kind, l.what, l.why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("points-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("route.log");
        for i in 0..5 {
            append(
                &p,
                &LogLine {
                    at: i,
                    kind: "out".into(),
                    what: format!("d{i}"),
                    why: "test".into(),
                },
            );
        }
        let back = read(&p, 3);
        assert_eq!(
            back.iter().map(|l| l.what.as_str()).collect::<Vec<_>>(),
            ["d2", "d3", "d4"]
        );
        assert!(render(&back[0]).contains("out   d2"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
