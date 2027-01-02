# Points

`docs/design.md` is the spec; the README is the tour. Read the spec section
for whatever you change.

## Crates

- `bar-anchor` is the shared [bar-anchor](https://github.com/Lamproom/bar-anchor)
  crate, pinned by tag in the root `Cargo.toml`. Change it there and move
  the tag; its `Anchor` JSON must stay identical across the apps.
- `points-core`: the PipeWire graph (`graph.rs`, folds `pw-dump`), presence
  and the route rules (`route.rs`), workspace mutes (`wsmute.rs`), Coupler's
  lines (`coupler.rs`), the snapshot (`model.rs`), the route log
  (`journal.rs`), the bar line, config, paths and the socket protocol. No
  processes, no UI. A new rule about when sound moves belongs in
  `route.rs` with a test.
- `points`: the daemon (`daemon.rs`: threads and the socket around the
  rules), `pw.rs` (native `libpipewire` graph monitor, silent stream and
  probe tone, plus `wpctl`/`pw-metadata`), `notify.rs` (native D-Bus
  `org.freedesktop.Notifications` route cards via `zbus`), `hypr.rs`
  (Hyprland's, sway's and niri's events), `presence.rs` (Coupler's socket
  and the fallback probe), `peers.rs` (Logbook and Timetable), the CLI and
  the waybar module (one binary, `points`).
- `points-board`: the GTK4 layer-shell drawer (`drawer.rs`) and the volume
  pop-up (`osd.rs`). The drawer window, its placement next to the bar and
  the click outside are `bar_anchor::drawer`'s.

## Build and test

Run cargo under `lowprio` on this desktop, one build at a time:
`lowprio cargo build --workspace --locked`,
`lowprio cargo test --workspace --locked` and
`lowprio cargo clippy --workspace --all-targets -- -D warnings`.
`crates/points/tests/daemon.rs` runs the real daemon and CLI against a
test graph socket (`POINTS_GRAPH_SOCKET`), shell stand-ins for `wpctl` and
`pw-metadata`, a private `dbus-daemon` for route cards, a `POINTS_PROBE_LOG`
hook for `probe`, and a fake Coupler socket, so the tests never touch the
desktop's audio or session bus. The pre-push hook runs all of them plus
`cargo deny check` (`deny.toml`); there is no CI. A release is a
`build: X.Y.Z` commit (the workspace version and the lock) with notes in
`docs/releases/X.Y.Z.md`, written for users, then `lamproom-release`
(bar-anchor's `tools/release.sh`).
`.githooks/pre-push` is a verbatim copy of bar-anchor's `tools/pre-push`:
change it there and copy it back. Turn it on once per clone with
`git config core.hooksPath .githooks`.

To look at the drawer or the pop-up without a daemon:
`points-board --shot out.png snapshot.json [mixer|devices|log|osd]` draws
them into plain windows and saves a PNG (a snapshot is the `snapshot` field
of `{"cmd":"snapshot"}`'s reply). The windows have the app id
`io.github.nathanielinman.Points`: on Nate's desktop put them on workspace
10 with a Hyprland window rule first, and turn the rule off afterward.

## Isolation

The machine you work on runs an installed Points, and the person at it is
listening. Never run a second daemon against the desktop's PipeWire without
`POINTS_DRY_RUN=1` (it reads, never writes), and point it at private
directories with `POINTS_CONFIG_DIR`, `POINTS_STATE_DIR` and
`POINTS_RUNTIME_DIR`. `POINTS_NO_BOARD=1` keeps the daemon from starting
`points-board` (and drawing pop-ups on the real screen).

## Rules

- WirePlumber does the moving. Points calls `wpctl`, and `pw-metadata`
  only for a stream's `target.object` (how one app is sent to another
  device), and never writes WirePlumber's state files.
- Act on changes, not on state. A pick the user made stays until a device
  comes or goes; a new route rule must say which change it reacts to.
- A `silent` device is never a fallback.
- Never touch a mute the user set. A mute Points sets is in the ledger, and
  only those are lifted.
- Nothing polls PipeWire or the compositor. The fallback presence probe
  runs only while Coupler is away, and never more often than every 10
  seconds.
- Nothing may stall the lock: `wpctl` runs on the worker thread and files
  are written on the disk thread, never under the lock, and every child
  process has a deadline.
- Never say a mute or a switch is done before `wpctl` succeeded.
- No track titles or covers anywhere; that is Tannoy's.

## When behavior changes

Update in the same commit:

- `docs/design.md` for a new config key, protocol message, rule or file.
- The README for anything a new user meets (CLI, keys, install, config).
- `packaging/man/points.1` and the three files in `packaging/completions`
  for a new command or flag (a test fails until each one mentions it).
- `packaging/examples/config.toml` for a new config key (a test parses it).
- `docs/assets/hero.py` (then run it) when the drawer or the pop-up looks
  different: it builds them widget for widget, and dot-files' tour draws
  this drawer from it.

Commits are conventional, scoped by area: `core`, `graph`, `route`,
`wsmute`, `daemon`, `cli`, `board`, `packaging`, `docs`, `ci`.

## Platforms

Linux only (`platforms` in `docs/assets/suite.toml`). PipeWire and
WirePlumber are Linux's; there is no port planned.

## The installed copy

This desk runs the released package, `lamproom-points-bin` from
[Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds), in `/usr/bin`.
`lamproom-release` publishes, updates the package and installs it here.

Never copy a build into `~/.local/bin`: a shell would find that one and the
bar the other. Test a build from `target/`, isolated as above.
