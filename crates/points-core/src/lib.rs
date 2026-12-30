//! Everything Points knows that is not a process or a window: where files
//! live, the config, the PipeWire graph, presence and the route rules,
//! workspace mutes, the route log, the socket protocol and the bar line.

pub mod bar;
pub mod config;
pub mod coupler;
pub mod duck;
pub mod graph;
pub mod hardware;
pub mod journal;
pub mod model;
pub mod paths;
pub mod preflight;
pub mod protocol;
pub mod route;
pub mod rules;
pub mod transport;
pub mod waybar;
pub mod wpstate;
pub mod wsmute;

pub use bar_anchor::{Anchor, Edge};

/// This build: the version, and the commit it was built from when known.
pub fn version() -> String {
    match env!("POINTS_COMMIT") {
        "" => env!("CARGO_PKG_VERSION").into(),
        commit => format!("{} ({commit})", env!("CARGO_PKG_VERSION")),
    }
}

/// Unix time in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}
