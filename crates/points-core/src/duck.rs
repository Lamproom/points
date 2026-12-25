//! Music ducks under voice: while a voice stream plays (a call, a
//! meeting), music streams are turned down to `duck.percent` of where they
//! were, and back up when the voice stops.
//!
//! WirePlumber stores each app's volume for its next stream, so a music
//! app that quits while ducked would start low next time. Points keeps the
//! volume it owes such an app ([`Owed`]) and puts it back when the app
//! plays again with no voice, if it is still at the ducked level.

use crate::config::DuckConfig;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stream {
    pub id: u32,
    pub app: String,
    pub role: String,
    pub running: bool,
    /// As people see it, 1.0 at 100%.
    pub volume: Option<f64>,
}

/// A stream turned down: the volume it had, and the one it was given.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ducked {
    pub was: f64,
    pub set: f64,
}

/// Streams ducked now, by id.
pub type Now = BTreeMap<u32, Ducked>;
/// Apps that left while ducked, by name: kept in state.json.
pub type Owed = BTreeMap<String, Ducked>;

#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    Lower { id: u32, app: String, to: f64 },
    Restore { id: u32, app: String, to: f64 },
}

fn like(patterns: &[String], text: &str) -> bool {
    let t = text.to_lowercase();
    patterns
        .iter()
        .any(|p| crate::config::glob(&p.to_lowercase(), &t))
}

pub fn is_voice(c: &DuckConfig, s: &Stream) -> bool {
    like(&c.voice_roles, &s.role) || like(&c.voice_apps, &s.app)
}

pub fn is_music(c: &DuckConfig, s: &Stream) -> bool {
    !is_voice(c, s) && (like(&c.music_roles, &s.role) || like(&c.music_apps, &s.app))
}

/// Close enough that nobody touched it since.
fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.015
}

/// What to turn down and back up now. Playback streams only.
pub fn decide(c: &DuckConfig, streams: &[Stream], now: &mut Now, owed: &mut Owed) -> Vec<Act> {
    let live: BTreeSet<u32> = streams.iter().map(|s| s.id).collect();
    // A ducked stream that went away stays owed under its app's name,
    // recorded when it ducked.
    now.retain(|id, _| live.contains(id));
    if c.percent >= 100 {
        return vec![];
    }
    let voice = streams.iter().any(|s| s.running && is_voice(c, s));
    let mut acts = vec![];
    for s in streams.iter().filter(|s| is_music(c, s)) {
        let Some(v) = s.volume else {
            continue;
        };
        if voice {
            if now.contains_key(&s.id) {
                continue;
            }
            // An owed app that starts while a call runs is low already.
            let was = match owed.get(&s.app) {
                Some(o) if same(v, o.set) => o.was,
                _ => v,
            };
            let set = was * c.percent as f64 / 100.0;
            let d = Ducked { was, set };
            now.insert(s.id, d);
            owed.insert(s.app.clone(), d);
            if !same(v, set) {
                acts.push(Act::Lower {
                    id: s.id,
                    app: s.app.clone(),
                    to: set,
                });
            }
        } else if let Some(d) = now.remove(&s.id).or_else(|| owed.get(&s.app).copied()) {
            owed.remove(&s.app);
            // Turned since by hand: leave it where they put it.
            if same(v, d.set) {
                acts.push(Act::Restore {
                    id: s.id,
                    app: s.app.clone(),
                    to: d.was,
                });
            }
        }
    }
    acts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DuckConfig {
        DuckConfig {
            music_apps: vec!["spotify".into()],
            ..DuckConfig::default()
        }
    }

    fn s(id: u32, app: &str, role: &str, running: bool, vol: f64) -> Stream {
        Stream {
            id,
            app: app.into(),
            role: role.into(),
            running,
            volume: Some(vol),
        }
    }

    #[test]
    fn music_ducks_under_a_call_and_comes_back() {
        let c = cfg();
        let (mut now, mut owed) = (Now::new(), Owed::new());
        let music = s(1, "Spotify", "", true, 0.8);
        assert!(decide(&c, std::slice::from_ref(&music), &mut now, &mut owed).is_empty());
        let call = s(2, "Discord", "Communication", true, 1.0);
        let acts = decide(&c, &[music.clone(), call.clone()], &mut now, &mut owed);
        assert_eq!(acts.len(), 1);
        let Act::Lower { to, .. } = acts[0] else {
            panic!()
        };
        assert!((to - 0.24).abs() < 1e-9);
        let low = s(1, "Spotify", "", true, 0.24);
        assert!(decide(&c, &[low.clone(), call], &mut now, &mut owed).is_empty());
        let acts = decide(&c, &[low], &mut now, &mut owed);
        assert_eq!(
            acts,
            vec![Act::Restore {
                id: 1,
                app: "Spotify".into(),
                to: 0.8
            }]
        );
        assert!(owed.is_empty());
    }

    #[test]
    fn a_hand_on_the_slider_wins() {
        let c = cfg();
        let (mut now, mut owed) = (Now::new(), Owed::new());
        let call = s(2, "Discord", "Communication", true, 1.0);
        decide(
            &c,
            &[s(1, "Spotify", "Music", true, 0.5), call],
            &mut now,
            &mut owed,
        );
        // Turned up by hand during the call; the call ends: left alone.
        assert!(
            decide(
                &c,
                &[s(1, "Spotify", "Music", true, 0.4)],
                &mut now,
                &mut owed
            )
            .is_empty()
        );
    }

    #[test]
    fn an_app_that_quit_ducked_gets_its_volume_back_next_time() {
        let c = cfg();
        let (mut now, mut owed) = (Now::new(), Owed::new());
        let call = s(2, "Discord", "Communication", true, 1.0);
        decide(
            &c,
            &[s(1, "Spotify", "", true, 0.6), call],
            &mut now,
            &mut owed,
        );
        // Spotify quits during the call, and starts later at the stored 30%.
        decide(
            &c,
            &[s(2, "Discord", "Communication", true, 1.0)],
            &mut now,
            &mut owed,
        );
        assert!(now.is_empty() && owed.contains_key("Spotify"));
        let acts = decide(&c, &[s(5, "Spotify", "", true, 0.18)], &mut now, &mut owed);
        assert!(matches!(&acts[..], [Act::Restore { id: 5, to, .. }] if (to - 0.6).abs() < 1e-9));
    }

    #[test]
    fn idle_voice_does_not_duck_and_100_turns_it_off() {
        let mut c = cfg();
        let (mut now, mut owed) = (Now::new(), Owed::new());
        let idle = s(2, "Discord", "Communication", false, 1.0);
        assert!(
            decide(
                &c,
                &[s(1, "Spotify", "", true, 0.6), idle],
                &mut now,
                &mut owed
            )
            .is_empty()
        );
        c.percent = 100;
        let call = s(2, "Discord", "Communication", true, 1.0);
        assert!(
            decide(
                &c,
                &[s(1, "Spotify", "", true, 0.6), call],
                &mut now,
                &mut owed
            )
            .is_empty()
        );
    }
}
