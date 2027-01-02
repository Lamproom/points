<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/points-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/points-light.svg">
    <img alt="Points" src="https://raw.githubusercontent.com/Lamproom/brand/main/lockups/points-dark.svg" height="64">
  </picture>
</p>

<p align="center">
  <img src="docs/assets/hero.svg" width="100%" alt="A dark desktop under a floating Gantry bar of frosted pills, with nothing in the media player. Points' inline volume fader in the audio pill reads Desk 42 with a speaker glyph. The headset comes on: the lamp turns to a headset glyph and Nova 42, and a pop-up above the bar says Nova, 42 percent, Nova on. A click on the lamp opens the Points drawer out of it, on the Mixer tab: the Nova headset and the Yeti X mic with their sliders, then the apps: Discord and Slack on workspace 2 playing to Nova, Bulwark on workspace 10 striped and held on Agents, and Discord recording from the Yeti X. A click on Devices lists every output, Nova lit and in use, the desk speakers, the monitor and the silent Agents sink, then the mic. A click outside closes the drawer; the headset goes off, the pop-up says Nova off and the lamp goes back to Desk 42.">
</p>

<!-- docs -->
<p align="center"><a href="https://lamproom.github.io/points/"><b>Docs</b></a>: setup, every command and every config key, on one page.</p>
<!-- /docs -->

<p align="center">
  <b>Every sound on your desk goes where you meant it to.</b><br>
  An audio lamp for waybar and Gantry: it names the device you're hearing,<br>
  follows the headset on and off, and mixes every app from one drawer.
</p>

<p align="center">
  <a href="https://github.com/Lamproom/points/releases/latest"><img src="https://img.shields.io/github/v/release/Lamproom/points?color=88c0d0&amp;label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/Arch%20%2B%20Hyprland%20first-Linux%20%C2%B7%20PipeWire-a3be8c" alt="Arch and Hyprland first; Linux with PipeWire">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-b48ead" alt="MIT license"></a>
</p>

A set of points sends each train down the track the signalman chose, and
the lamp beside it shows which way they lie. Points does that for sound:
[Tannoy](https://github.com/Lamproom/tannoy) says what is playing, Points
says where it goes.

## Why

My desk was deciding where sound went in four places, and none of them knew
about the others. A shell script asked the headset's base station over HID
every two seconds whether the headset was on (about 43,000 times a day, for
one yes-or-no answer), a Python service walked `/proc` to mute the games my
agents launch on workspace 10, another script parsed `wpctl status` with sed
to switch outputs, and swayosd ran inside an `until` loop because it kept
segfaulting. The waybar module said "56%" and never which device. Points
replaces all four.

- **A lamp that names the route.** "Desk 50%" or "Arctis 40%", so you know
  where the next sound comes out before it does. Dim while muted, amber when
  sound goes somewhere you can't hear it: the Agents null sink, or the
  headset's base station with the headset off.
- **The headset, without polling it.** [Coupler](https://github.com/Lamproom/coupler)
  owns the headset and Points listens to its daemon. When
  the headset comes on, sound moves to it; when it goes off, sound comes back
  to the desk, but only if you were on the headset. Without Coupler, Points
  asks `headsetcontrol` itself, no more than every 10 seconds, and says so.
- **Rules that act on changes, not on state.** A pick you make stays until a
  device comes or goes. When WirePlumber falls back on its own because your
  device left, Points moves you to the first one in your route that is on,
  never to a silent sink.
- **Its own volume pop-up.** The volume keys go to Points, and the pop-up
  names the device that changed, so +5 on the headset never lands on the
  speakers by surprise. Switching outputs shows the same pop-up, with why,
  and a move Points makes on its own leaves a card in
  [Telegraph](https://github.com/Lamproom/telegraph)'s drawer with a "Back
  to" button that undoes it.
- **Workspace holds that don't stick.** Apps whose windows are all on a
  muted workspace (10 by default) are sent to the silent Agents sink, and
  come back when a window moves elsewhere. Hold a key (`points listen on` on
  press, `off` on release) or the drawer's hold-to-listen chip to hear them
  for a moment. Without a silent device they are muted instead; WirePlumber
  remembers mutes, so Points lifts the ones it set when the app opens
  anywhere else, and never touches a mute you set yourself.
- **Meetings.** While [Logbook](https://github.com/Lamproom/logbook)
  records a meeting, sound and the mic go to your meeting devices and come
  back after, and the lamp turns amber if the mic is muted meanwhile. Before
  a [Timetable](https://github.com/Lamproom/timetable) meeting with a link
  it checks your meeting devices are on and the mic is not muted.
- **Music ducks under a call.** While a voice stream plays (the
  Communication role, or the apps you name), music turns down to 30% of
  its volume and comes back after, unless you turned it meanwhile.
- **A route log that says why.** Every change of output, input or mute is
  written down with its reason; `points why` prints the last ones.

## What's in the drawer and window

A click on the lamp opens the drawer out of it, with the same look and keys
as every other drawer in the suite. **Mixer** has the output and the mic
with their sliders, then every app playing or recording with its workspace
and where it plays. **Devices** lists every output and input, the one in use
lit; a click makes another the default. **Log** is the route log, newest
first.

Click **Open** in the drawer header (or press <kbd>O</kbd>, or run
`points open`) for the full **Mixer & Patchbay** window: **Mixer** combines
master buses, per-app streams, workspace-10 `agents_mute`, and hardware
controls side by side; **Patchbay** draws live input-to-app-to-output routes;
**Hardware** exposes Focusrite Scarlett (48V phantom power, Air, Line/Inst,
Direct Monitor, monitor/output mix, and Safe mode where the driver provides
it), Logitech Yeti X (hardware mute and gain), and Arctis Nova Pro tuning
bridged from Coupler; **Route History** filters `points why` by event kind.

<kbd>j</kbd>/<kbd>k</kbd> move, <kbd>h</kbd>/<kbd>l</kbd> turn the selected
row down or up, <kbd>m</kbd> mutes it, <kbd>o</kbd> switches to the next
output, <kbd>Enter</kbd> on Devices uses the selected device, <kbd>Tab</kbd>
or <kbd>1</kbd>-<kbd>3</kbd> switch tabs and <kbd>Esc</kbd> closes.

## Commands

```
points toggle [--center] [--view V]  open or close the drawer (V: mixer, devices, log)
points show [--center] [--view V] | hide
points open [--view V]            open Mixer & Patchbay (V: mixer, patchbay, hardware, log)
points vol [up|down|+N|-N|N] [--input] [--quiet]   change a volume, with the pop-up
points mute [on|off|toggle] [--input] [--quiet]    mute the output or the mic
points pick [NAME] [--input]      make a device the default by any part of its name
points next [--input]             switch to the next device that is on
points mute-workspace [WS] [on|off]  mute, unmute, or toggle a workspace's apps (the focused one)
points hw [scarlett|yeti|arctis] ... [--json]  inspect or set Scarlett, Yeti X, or Arctis controls
points move APP [DEVICE|default]  send one app to another output (or input), remembered for its next stream
points listen [on|off] [APP]      play held apps (a muted workspace's) on the real output while held: bind on to a key's press and off to its release
points rules [test]               the [[rule]]s; test replays them against what plays now and the apps in the log
points muted [--json]             the apps WirePlumber will start muted
points unmute APP                 let an app start unmuted again: clears the mute WirePlumber stored for it
points probe [NAME]               a short tone on each output in turn (or the one named), to find a device by ear
points ls [--json]                outputs, inputs and the apps playing
points why [N] [--json]           the route log
points status [--json]            the daemon, the lamp and the headset's source
points doctor [--json]            check the config, the daemon, PipeWire, the headset's source and the programs Points runs
points bar                        the waybar module (prints JSON lines)
points daemon                     run the daemon in the foreground
points restart                    restart the daemon and the drawer
```

`points pick arctis` matches the short name, the description or the node
name, any case; `points pick` with no name opens the drawer on Devices.
`points ls --json` is what an agent reads to see where sound goes.

## Install

**On Arch**, add [Lamproom/pkgbuilds](https://github.com/Lamproom/pkgbuilds#install) to your paru config once, then:

```sh
paru -Sy --pkgbuilds && paru -S lamproom-points-bin
systemctl --user enable --now points.service
```

Points runs on Linux with PipeWire and WirePlumber; the drawer
and the pop-up need a Wayland compositor with layer shell (Hyprland, sway,
niri), and the workspace mutes need one of those three. Elsewhere, grab
a tarball from the [releases](https://github.com/Lamproom/points/releases)
(each one carries the man page, shell completions, the systemd unit and
example configs) or build from source:

```sh
# Arch: the drawer's and native PipeWire client libraries
sudo pacman -S --needed gtk4 gtk4-layer-shell pipewire

git clone https://github.com/Lamproom/points
cd points
cargo build --release
install -Dm755 target/release/points target/release/points-board -t ~/.local/bin/

mkdir -p ~/.config/systemd/user
sed 's|^ExecStart=.*|ExecStart=%h/.local/bin/points daemon|' \
  packaging/systemd/points.service > ~/.config/systemd/user/points.service
systemctl --user daemon-reload
systemctl --user enable --now points.service
```

Then add the lamp to waybar (`packaging/examples/waybar-modules.jsonc`) and
point the volume keys at it (`packaging/examples/hyprland-binds.lua`). If
something else draws a volume pop-up (swayosd), stop it, or you'll get two.

## Config

`~/.config/points/config.toml`; every key has a default, and
[packaging/examples/config.toml](packaging/examples/config.toml) has them
all. With no file, Points shows every device under its own name, never
moves the output on its own, and mutes workspace 10 (plus streams launched
under `xvfb-run`, and any cgroup globs in `[workspaces] muted_cgroups`). Name your devices and
give it a route to have it follow the headset:

```toml
[device.arctis]
name = "Arctis"
sink = ["alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless*"]
present = "headset"   # the base station's sink stays while the headset is off
coupler = "arctis"    # so Coupler says whether it is on

[device.desk]
name = "Desk"
sink = ["alsa_output.usb-Focusrite_*"]

[device.agents]
name = "Agents"
sink = ["agents_mute"]
silent = true         # never a fallback; amber while it is the output

[route]
output = ["arctis", "desk"]   # the first one that is on wins

[[rule]]
app = "spotify*"              # app name, media role or workspace
to = "desk"                   # sent there when it starts; `points rules test`
```

## License

MIT
