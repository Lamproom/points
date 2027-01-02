# Points design

Points is the audio routing lamp of the Lamproom suite: where sound goes on
a PipeWire desk. Tannoy owns what is playing; Points owns where it goes and
how loud. It never shows a title or a cover, only apps and devices.

## Processes

- `points daemon`: one process, started by `points.service` (or by the
  first `points bar` or command that finds none). It holds the socket at
  `$XDG_RUNTIME_DIR/points/points.sock` and a lock beside it.
- `points-board`: the GTK4 layer-shell drawer and the volume pop-up. The
  daemon starts it on demand when a pop-up or a show has nobody to draw it
  (at most every 5 seconds), and it exits after 10 minutes idle with both
  the drawer and the pop-up hidden.
- `points bar`: the waybar module. It subscribes and prints the daemon's
  lines; while the daemon is away it prints the offline line and starts one
  at most every 10 seconds.

When `points.service` is enabled or running, a client that finds no daemon
(or an older build) asks systemd to start (or restart) it, so the daemon
never ends up in the bar's cgroup. With `POINTS_RUNTIME_DIR` set, a client
never touches the unit.

## What the daemon hears

Each source has its own thread; every change runs `react` under the one
lock.

- **PipeWire**: native `libpipewire` registry and object subscriptions
  (`pw.rs`). Nodes, devices (including `Route` volume/mute/availability),
  clients, links and the `default` metadata global are tracked directly on
  PipeWire's own event loop without spawning `pw-dump` or polling. On
  disconnect, the graph starts over and Points reconnects after 2 seconds.
- **The compositor**: Hyprland's event socket, sway's `window` and
  `workspace` events or niri's event stream (`hypr.rs`). An event that can
  change which workspace a window is on, settled for 50 ms, rereads the
  windows. niri reports a title change with the same event as a move, so
  only one whose process or workspace changed counts.
- **The headset**: Coupler's socket (see below). Only devices with
  `present = "headset"` need it; with none configured the thread does
  nothing.
- **Hardware audio interfaces**: Focusrite Scarlett (Solo, 2i2, 4i4 4th Gen)
  and Logitech Yeti X are discovered from `/sys/class/sound` (or
  `POINTS_SOUND_SYSFS` in tests). A dedicated watcher subscribes to ALSA
  control change events via `SNDRV_CTL_IOCTL_SUBSCRIBE_EVENTS` on
  `/dev/snd/controlC*` and hotplug events on `/dev/snd` via inotify, with
  zero polling. Changes run via `amixer -c <card> cset` off the lock and
  re-read card state to confirm; Arctis sidetone and EQ forward to Coupler's
  socket.

PipeWire, the compositor, and ALSA hardware controls are never polled. The
timers are the fallback probe (while Coupler is away) and connecting again to
a sibling that is away: Logbook and Timetable every 10 seconds, 30 while there
is no socket.

## What happens off the lock

- `wpctl` and `pw-metadata` run on one worker thread, one at a time, each
  with a deadline. A volume, mute, default or target a later call replaces
  is skipped.
- The route log and `state.json` are written on a disk thread. A command
  that changes them answers once they are written.
- Route cards, starting the drawer and clearing a stored mute have threads
  of their own.

A mute, a pick and a switch to the next device are answered (and logged)
once PipeWire took them; one that fails is an error in the reply, a line in
the route log ("could not mute it: ...") and a pop-up. A move Points
decided on is tried once more after 300 ms, then logged as failed.

## Coupler contract

Coupler owns the headset. Points subscribes to its daemon at
`$XDG_RUNTIME_DIR/coupler/coupler.sock` with
`{"cmd":"subscribe","kind":"watch"}`, as `coupler watch --json` does. Every
line is a device: all of them first, then one per change:

```json
{"id": "...", "kind": "headset", "name": "...", "connected": true,
 "battery_percent": 72, "charging": false}
```

Points reads `connected` for every `present = "headset"` device whose
`coupler` value is contained (any case) in the device's id or name. The
socket and not the command, because `coupler watch` waits quietly while its
daemon is dead, and the last state would stand. When nobody answers for 5
seconds, Points logs that it is on the fallback, runs `headsetcontrol -o
json` every `presence.every` seconds (10 at least) and looks for Coupler
each time. With no fallback the headset is not known until Coupler is back,
and the same word as before is then no change. `presence.coupler = ""`
never asks Coupler. The probe's first answer counts; after that a change counts only
when two readings in a row agree, because HID reads flake.

## Presence

`route::presence` says, per configured device, whether it is there:

- `present = "node"` (the default): its sink or source node exists.
- `present = "headset"`: its node exists and Coupler (or the probe) says
  it is on. Unknown until one of them has said.
- `present = "always"`: the same as node; never asks.

## Route rules

`route::decide` runs for the output and the input on every change, with the
presence before and after it. The first rule that applies wins; none
applies when no device in the route is on, or the default is already the
first one on.

1. A device in the route came on (was not known on or had no node on this
   side, is now on with one) and is the first one on: move to it ("Arctis
   on"). A headset's mic and sink can show up apart; each side moves when
   its own is there.
2. The device you were hearing is now known off and was not before: move to
   the first one on ("Arctis off").
3. There is no default at all: move.
4. WirePlumber's `default.configured.audio.sink` (or source) names a node
   that is gone and WirePlumber fell back to another: move ("Desk left").
5. The default is a `silent` device and was not picked with `points pick`
   or the drawer: move ("Agents plays to nowhere").

When the graph is first read, the "before" presence is the graph's with
nothing heard from Coupler, so Coupler's first word is a change: starting
with the headset on moves to it, and starting on the base station with the
headset off moves away.

**Cards.** A move Points makes on its own (these rules, a meeting) is also
a notification sent natively over D-Bus (`org.freedesktop.Notifications` via
`zbus` in `notify.rs`) with `app_name = "Points"`, urgency low (`0`), hint
`category = "device"`, the title "Sound on Arctis" (or "Mic on") and the
reason, and an action `"undo"` labeled "Back to Desk" naming the default it
left. Telegraph keeps it in its drawer after the popup goes; the
`ActionInvoked` signal makes that device the default again ("you put it
back"). One card at a time: the next replaces it (`replaces_id`) and clears
the previous undo target. `[cards] route = false` turns them off; setting
`program` to anything other than empty or `"notify-send"` runs a custom
sender with `notify-send` flags. A dry run sends none.

A move is `wpctl set-default <id>`, which also makes it WirePlumber's
configured default. The daemon does not repeat the same move within 5
seconds. Every move is logged and shows the pop-up with its reason.

A `silent` device can never be in `route.output`: the config is refused.

**The fallback list.** WirePlumber keeps a stack of past defaults in
`~/.local/state/wireplumber/default-nodes` (`default.configured.audio.sink`,
then `.0`, `.1` and on) and, when the configured default leaves, takes the
first one in it that is there. A silent sink picked once sits in that stack
and can be the first. Points reads the file (never writes it) at start and
whenever inotify says WirePlumber saved it; when a silent device is ahead
of any route device that has a node, and nothing plays, it hops
`wpctl set-default` through the route's devices in reverse and back to the
configured one (`route::fallback_hops`), which leaves them ahead of it and
the default where it was, and logs "Agents was ahead of Desk in
WirePlumber's fallback list". It waits while the file does not name the
default PipeWire has, as just after a move, so the hops never end on the
device sound just left. It does not try again for 30 seconds, so a
stack WirePlumber has not saved yet is not hopped twice. A silent default
you picked is left alone. Rule 5 still moves off a silent default after
the fact.

## Stream rules

`[[rule]]` entries send a stream to a device by `app` (its
`application.name`, else its binary; `*` globs, any case), `role`
(`media.role`) and `workspace` (its window's, by id or name); every key
given must match, `input = true` makes it a rule for recording apps, and
`to` names a device key with a sink (or source). The config is refused
when a rule matches nothing or sends to a device without one.

`rules::decide` runs on every change over the streams Points does not
already hold (a muted workspace) or send where you asked (`points move`).
It acts on changes: a stream moves when it arrives and a rule matches,
when a different rule matches than before (its window moved), and back to
the default when none matches any more. A stream you moved since stays.
Each move is logged as `rule` with the rule's number and words.

`points rules test` prints the rules, then for each stream playing now the
rule that matches (or that it is held or sent by you), then for each app in
the route log the rule its name alone matches, "maybe" when the rule also
needs a role or a workspace the log does not keep.

## Meetings

Points subscribes to Logbook's bar lines on its socket
(`$XDG_RUNTIME_DIR/logbook/logbook.sock`, `{"cmd":"subscribe","kind":
"bar"}`), as waybar's module does, and hears a meeting go on air when a
line's class has `meeting` (Logbook records one) and end when it does not
or Logbook goes away. It polls nothing; while Logbook is away it connects
again every 10 seconds, 30 while its socket is not there. `[meeting]
logbook = false` turns it off.

On air, the output and the input move to the first present device of
`[meeting] output` and `input` (logged "a meeting is on air", with the
pop-up), remembering where they were; when it ends they go back, unless
you picked another device or a device came or went meanwhile, the old one
is gone or known off, or it is already there. A list left empty leaves
that side alone. While a meeting is on air and the default input is
muted, the lamp is amber: "You're muted, and a meeting is on air". A mute
is applied inside PipeWire before any capture sees the signal, so Points
cannot hear you talk into it; it warns on the mute itself.

**Pre-flight.** Points subscribes to Timetable's bar lines the same way.
While one's `alt` is `soon` or `now` it asks Timetable for its snapshot
(`{"cmd":"snapshot"}`) and takes the first timed event with a link that
is not your own time, not joined yet, and starts within 15 minutes or
started less than 5 minutes ago (`preflight::next_meeting`). For it, the
`[meeting]` devices must have one that is on and can be heard (without a
list, the default output and input), and the default mic must not be
muted; otherwise the lamp is amber with why: "Standup at 14:00: Arctis is
off, the mic is muted" (the snapshot's `preflight`, also in `points
status`). It clears when the bar leaves `soon` and `now`. `[meeting]
timetable = false` turns it off.

## Workspace holds

`wsmute::reconcile` runs on every change. A playback stream belongs to a
window when its process owns the window, or an ancestor running the same
executable does. A stream whose windows are all on a muted workspace (by id
or name) is held, tried twice at most when PipeWire never shows it held:

- With a silent device (`[workspaces] to`, by default the first `silent`
  device that has a sink, and its node is in the graph) it is sent there
  (`target.object`, as in Moving one app), and sent back to the default, or
  to the device you sent the app to, when a window is elsewhere. WirePlumber
  does not remember such a target, so nothing is owed afterwards.
- Otherwise (`to = "mute"`, or no silent device) it is muted with
  `wpctl set-mute <id> 1` and its app joins the ledger. A stream that is
  muted while its windows are elsewhere is unmuted when Points muted it
  (this run) or its app is in the ledger (WirePlumber replayed a mute
  Points set). When sending, a ledger app's mute is lifted wherever it
  plays.

A stream with no window is left alone unless its process sits in a
`[workspaces] muted_cgroups` glob (empty by default) or was launched under
`xvfb-run` (`[workspaces] mute_xvfb`, true by default). Such a stream is held
the same way as a muted workspace's stream, works with `points listen`, and
does not turn the lamp amber. A mute you set yourself is still left alone.

**Hold to listen.** `points listen on [APP]` plays every held app (or one)
on the real output until `points listen off`: bind them to a key's press
and release. The drawer's "listen" chip on a held app's row does
the same while the pointer holds it. The request logs nothing per stream.

The muted workspaces start from `workspaces.muted`; `points mute-workspace`
changes them. Both they and the ledger's apps are kept in
`~/.local/state/points/state.json`. On first start, Points reads
workspace-mute.py's `~/.local/state/workspace-mute/` instead, if it is
there.

## Apps that start muted

WirePlumber keeps each app's last volume and mute in
`~/.local/state/wireplumber/stream-properties` and gives its next stream the
same. Points reads that file (never writes it) at start and on inotify, and
the snapshot's `start_muted` lists the entries with `mute: true`, under
`application.name`, `application.id` or `media.role`. `by` says who muted
it when Points knows: `workspace` (its ledger: a muted workspace, before
holds sent apps to the silent sink) or `you` (an app muted through Points,
kept in `state.json` as `asked_mutes`). The drawer lists them under the
mixer as "Starts muted", and `points muted` prints them.

`points unmute APP` and the drawer's Unmute clear one. WirePlumber keeps
its state in memory and saves it over the file, so editing the file would
not stick: Points opens a silent native `libpipewire` stream (playback or
capture for an input entry) under the same key and value, waits for
WirePlumber to restore the mute on it, unmutes it with `wpctl`, gives
WirePlumber a moment to save, and stops it, within 6 seconds. The app's
streams playing now are unmuted too, and it leaves the ledger.

## Moving one app

`points move APP DEVICE` and the device chip on an app's row in the
drawer send one stream to another output (or, for an app that records,
input): `pw-metadata <stream> target.object <node.name>`, what pavucontrol
does through pipewire-pulse, and WirePlumber relinks it. `default` deletes
the key and the stream follows the default again.

WirePlumber 0.5 does not keep a target set this way for the app's next
stream, so Points does: the app's device is kept in `state.json`
(`app_outputs`, and `app_inputs` for what it records from), and a new stream of that app is sent there when it
arrives, once, so moving it again by hand sticks. `points ls` and the chip
show it as sent.

## Ducking

`duck::decide` runs on every change. While any running playback stream is
voice (`[duck] voice_roles`, default Communication and Phone, or
`voice_apps`), every music stream (`music_roles`, default Music, or
`music_apps`; voice wins when both match) is set to `percent` (30) of its
volume with `wpctl set-volume`, once, and logged as `duck`. When no voice
plays, each comes back to the volume it had, unless it was turned by hand
meanwhile (it is no longer at the ducked level). `percent = 100` turns
ducking off.

WirePlumber stores an app's volume for its next stream, so a music app
that quits while ducked would start low. The ducked apps and their volumes
are kept in `state.json` (`ducked_apps`); one that starts again with no
voice playing, still at the ducked level, is put back. The drawer marks a
ducked app's row.

## Volumes

Volumes are what wpctl shows: the cube root of the mean linear channel
volume, 1.0 at 100%. A card's sink keeps its real volume and mute in the
device's active route (`Route` param, matched by `card.profile.device`), so
`Graph::level` reads that first. A step lands on the grid (47% up 5 is 50%)
and never passes `volume.max` (a device already above it can come down).
Turning a muted device up unmutes it. A volume set but not yet seen in the
graph is used for the next step for 1.5 seconds, so a held key does not
repeat itself; a mute likewise, so two quick toggles are on and off again.

## Probe

`points probe` finds a device by ear: it plays a short tone (0.6 s, a
quarter of full scale, 20 ms fades, a rising pitch per device) over a
native `libpipewire` stream targeted at `<node.name>` on each output in
turn, skipping silent ones and ones known off or asleep, and asks after
each whether you heard it; `y` names the device. `points probe NAME` plays
it on that one only (never on a silent one). Without a terminal it plays
each and prints them. It runs in the CLI from a snapshot, so the daemon
only lists the outputs.

## Socket protocol

Newline-delimited JSON, one request per line, the same shapes as the other
Lamproom daemons.

Requests (`cmd`): `ping`, `snapshot`, `subscribe` (`kind`: `bar` or
`board`), `toggle` and `show` (`anchor`, `session`, `view`), `hide`,
`open` (`session`, `view`), `presence` (`open`), `volume` (`target`,
`change`, `osd`), `mute` (`target`, `on`, `osd`), `pick` (`input`, `name`),
`cycle` (`input`), `move` (`app`, `to`), `listen` (`app`, `on`), `unmute`
(`app`), `mute_workspace` (`workspace`, `on`), `hardware` (`action`), `quit`.

A `target` is `{"kind": "output"}`, `{"kind": "input"}` or
`{"kind": "node", "id": N}`; a `change` is `{"kind": "step", "by": 5}` or
`{"kind": "set", "percent": 40}`.

Replies: `{"ok": true}` with `said`, `snapshot`, `version` or `stale` as
the request needs, or `{"ok": false, "error": "..."}`.

Board events (`event`): `snapshot`, `show`, `toggle`, `hide`, `open`
(`view`), `osd` (`icon`, `title`, `value`, `muted`, `note`), `quit`.

## The bar line

`text` is the device's glyph, short name and volume ("Desk 50%"), or
"Desk" when `[bar] show_volume = false`, or "Desk muted". `class` and `alt` are
the level: `quiet`, `muted`, `amber` or `offline`.

Amber means something plays where nobody hears it: the default output is
silent, a device known off, a port with nothing on the other end (an HDMI
monitor asleep or unplugged: the card's active route says `available:
no`), or nothing; or any running, unmuted app plays to such a device or to
nothing at all (`Snapshot::nowhere`, "Film plays to Monitor, which is
asleep"). A config that does not parse is amber too: Points runs on the
defaults, so nothing is routed. Apps a muted workspace holds, and streams that asked for the silent
sink themselves (`target.object` in their own properties, as an agent's
`PULSE_SINK=agents_mute` sets), play to nowhere on purpose and do not
count. The tooltip and the drawer's notice say why, and the app's row
is marked.
`tooltip` names the output and input in full, what is playing, the muted
workspaces and the last route change. `percentage` is the volume.
`muted_workspaces` lists the muted workspaces (left out when there are
none), for a bar that marks them.

## Doctor

`points doctor` checks the config, the daemon and its build, PipeWire, where
the headset is heard from (when a device needs it), D-Bus
`org.freedesktop.Notifications` (when native route cards are enabled) and
the programs Points still runs (`wpctl`, `pw-metadata`, and any custom
`[cards] program`). It exits 1 when a check fails; a warning does not.

## Files

- `~/.config/points/config.toml`: see `packaging/examples/config.toml`.
- `~/.config/points/style.css`: the drawer's and pop-up's override.
- `~/.local/state/points/route.log`: one JSON line per change (`at`,
  `kind`, `what`, `why`), cut back to its last 5000 lines.
- `~/.local/state/points/state.json`: the muted workspaces, the ledger
  and the apps sent to a device (`app_outputs`, `app_inputs`).
- `~/.local/state/points/daemon.log`, `board.log`.

Every location moves with `POINTS_CONFIG_DIR`, `POINTS_STATE_DIR` and
`POINTS_RUNTIME_DIR`, and WirePlumber's state with
`POINTS_WIREPLUMBER_DIR`. `POINTS_NO_BOARD=1` never starts the drawer process;
`POINTS_DRY_RUN=1` reads PipeWire and never writes to it.
