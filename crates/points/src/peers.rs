//! The other Lamproom daemons Points listens to: their bar lines over
//! their sockets (newline-delimited JSON, `{"cmd":"subscribe","kind":
//! "bar"}`), so it hears a change when they say it and polls nothing. While
//! one is away Points tries again every 10 seconds, or 30 while its socket
//! file is not there at all.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

/// Hands on each bar line `app`'s daemon sends, and `None` each time it
/// goes away. Never returns.
pub fn follow(app: &str, mut each: impl FnMut(Option<serde_json::Value>)) -> ! {
    loop {
        let path = points_core::paths::peer_socket(app);
        if let Ok(mut s) = UnixStream::connect(&path)
            && s.write_all(b"{\"cmd\":\"subscribe\",\"kind\":\"bar\"}\n")
                .is_ok()
        {
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else {
                    break;
                };
                if let Ok(v) = serde_json::from_str(&line) {
                    each(Some(v));
                }
            }
            each(None);
        }
        let wait = if Path::new(&path).exists() { 10 } else { 30 };
        std::thread::sleep(Duration::from_secs(wait));
    }
}

/// One request to `app`'s daemon and its reply, at most 2 seconds.
pub fn ask(app: &str, request: &str) -> Option<serde_json::Value> {
    let mut s = UnixStream::connect(points_core::paths::peer_socket(app)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(request.as_bytes()).ok()?;
    s.write_all(b"\n").ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// A bar line's classes, whether waybar's list or one string.
pub fn classes(line: &serde_json::Value) -> Vec<String> {
    match line.get("class") {
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|c| c.as_str().map(String::from))
            .collect(),
        Some(serde_json::Value::String(s)) => s.split_whitespace().map(String::from).collect(),
        _ => vec![],
    }
}
