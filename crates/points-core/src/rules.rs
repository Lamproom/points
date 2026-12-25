//! Rules that send a stream to a device by its app, its media role or the
//! workspace of its window (`[[rule]]` in the config). The first rule that
//! matches a stream wins.
//!
//! Like the route rules they act on changes, not on state: a stream moves
//! when it arrives, or when what the rules say about it changes (its window
//! moved to another workspace, the config changed). A stream you moved by
//! hand afterwards stays where you put it.

use crate::config::{Config, Rule};
use std::collections::{BTreeMap, BTreeSet};

/// What the rules see of a stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Seen {
    pub id: u32,
    pub app: String,
    pub role: String,
    /// The workspace keys (id and name) of its window, empty without one.
    pub workspace: BTreeSet<String>,
    pub capture: bool,
}

/// `*` globs, any case.
fn like(pattern: &str, text: &str) -> bool {
    crate::config::glob(&pattern.to_lowercase(), &text.to_lowercase())
}

pub fn matches(r: &Rule, s: &Seen) -> bool {
    r.input == s.capture
        && (r.app.is_empty() || like(&r.app, &s.app))
        && (r.role.is_empty() || like(&r.role, &s.role))
        && (r.workspace.is_empty() || s.workspace.contains(&r.workspace))
}

/// What a rule says about an app known only by its name (as the route log
/// knows it): `Some(true)` it applies, `Some(false)` it does not, `None` it
/// depends on the stream's role or workspace.
pub fn by_name(r: &Rule, app: &str) -> Option<bool> {
    if !r.app.is_empty() && !like(&r.app, app) {
        return Some(false);
    }
    if r.role.is_empty() && r.workspace.is_empty() {
        return Some(!r.app.is_empty());
    }
    None
}

/// The first rule that matches, by its index.
pub fn first(cfg: &Config, s: &Seen) -> Option<usize> {
    cfg.rules.iter().position(|r| matches(r, s))
}

/// What the rules said about each stream last time.
pub type Said = BTreeMap<u32, Option<usize>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Send {
    pub id: u32,
    pub app: String,
    /// The device key, or `None` to follow the default again.
    pub to: Option<String>,
    /// The rule (its index) that says so, or the one that stopped saying
    /// so.
    pub rule: usize,
}

/// The streams to move now. A stream moves when it arrives and a rule
/// matches it, when another rule matches it than before, and back to the
/// default when no rule matches it any more.
pub fn decide(cfg: &Config, streams: &[Seen], said: &mut Said) -> Vec<Send> {
    let live: BTreeSet<u32> = streams.iter().map(|s| s.id).collect();
    said.retain(|id, _| live.contains(id));
    let mut out = vec![];
    for s in streams {
        let now = first(cfg, s);
        let before = said.insert(s.id, now);
        if before == Some(now) {
            continue;
        }
        match (before.flatten(), now) {
            (_, Some(i)) => out.push(Send {
                id: s.id,
                app: s.app.clone(),
                to: Some(cfg.rules[i].to.clone()),
                rule: i,
            }),
            (Some(was), None) => out.push(Send {
                id: s.id,
                app: s.app.clone(),
                to: None,
                rule: was,
            }),
            (None, None) => {}
        }
    }
    out
}

/// A rule in a few words: `app mpv, ws 3 to desk`.
pub fn describe(r: &Rule) -> String {
    let mut parts = vec![];
    if !r.app.is_empty() {
        parts.push(format!("app {}", r.app));
    }
    if !r.role.is_empty() {
        parts.push(format!("role {}", r.role));
    }
    if !r.workspace.is_empty() {
        parts.push(format!("ws {}", r.workspace));
    }
    if r.input {
        parts.push("recording".into());
    }
    format!("{} to {}", parts.join(", "), r.to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::parse(
            r#"
[device.desk]
sink = ["desk"]
[device.arctis]
sink = ["arctis"]
source = ["arctis-mic"]
[[rule]]
workspace = "3"
to = "arctis"
[[rule]]
app = "spot*"
to = "desk"
[[rule]]
role = "communication"
to = "arctis"
[[rule]]
app = "zoom"
input = true
to = "arctis"
"#,
        )
        .unwrap()
    }

    fn seen(id: u32, app: &str, role: &str, ws: &[&str], capture: bool) -> Seen {
        Seen {
            id,
            app: app.into(),
            role: role.into(),
            workspace: ws.iter().map(|w| w.to_string()).collect(),
            capture,
        }
    }

    #[test]
    fn first_match_wins() {
        let c = cfg();
        assert_eq!(
            first(&c, &seen(1, "Spotify", "Music", &["3"], false)),
            Some(0)
        );
        assert_eq!(
            first(&c, &seen(1, "Spotify", "Music", &["2"], false)),
            Some(1)
        );
        assert_eq!(
            first(&c, &seen(1, "Slack", "Communication", &[], false)),
            Some(2)
        );
        assert_eq!(first(&c, &seen(1, "zoom", "", &[], true)), Some(3));
        assert_eq!(first(&c, &seen(1, "zoom", "", &[], false)), None);
        assert_eq!(describe(&c.rules[1]), "app spot* to desk");
        assert_eq!(by_name(&c.rules[1], "spotify"), Some(true));
        assert_eq!(by_name(&c.rules[1], "mpv"), Some(false));
        assert_eq!(by_name(&c.rules[0], "mpv"), None);
    }

    #[test]
    fn acts_on_arrival_and_on_change_only() {
        let c = cfg();
        let mut said = Said::new();
        let s = seen(7, "Spotify", "", &["2"], false);
        let moves = decide(&c, std::slice::from_ref(&s), &mut said);
        assert_eq!(
            moves,
            vec![Send {
                id: 7,
                app: "Spotify".into(),
                to: Some("desk".into()),
                rule: 1
            }]
        );
        // Nothing changed: no move, even if you moved it by hand meanwhile.
        assert!(decide(&c, &[s], &mut said).is_empty());
        // Its window moves to 3: the workspace rule wins.
        let s = seen(7, "Spotify", "", &["3"], false);
        assert_eq!(decide(&c, &[s], &mut said)[0].to.as_deref(), Some("arctis"));
        // A stream no rule matches never moves.
        assert!(decide(&c, &[seen(8, "mpv", "", &["1"], false)], &mut said).is_empty());
        assert!(!said.contains_key(&7), "gone streams are forgotten");
    }

    #[test]
    fn back_to_the_default_when_no_rule_matches() {
        let c = cfg();
        let mut said = Said::new();
        decide(&c, &[seen(9, "mpv", "", &["3"], false)], &mut said);
        let moves = decide(&c, &[seen(9, "mpv", "", &["4"], false)], &mut said);
        assert_eq!(moves[0].to, None);
        assert_eq!(moves[0].rule, 0);
    }
}
