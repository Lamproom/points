#!/usr/bin/env python3
"""Writes docs/assets/hero.svg: the README's animated hero.

A 13 second loop on the suite's desk, the same Tuesday afternoon every
Lamproom hero shows, under the real waybar. The Points lamp says the sound
goes to the desk speakers at 42%. The headset comes on: the lamp turns to
Nova and the pop-up says why. A click on the lamp opens the mixer out of
it: the headset and the mic with their sliders, then every app playing with
its workspace and where it plays, the agent's game on workspace 10 striped
and held muted, and the call's mic. A click on Devices shows every output and input with the
one in use lit and the Agents sink silent. A click outside closes the
drawer, the headset goes off and the sound goes back to the speakers.

The bar, the drawer's look and the desk come from dot-files' herokit
(docs/bar/herokit, beside this checkout; DOT_FILES=<dir> points elsewhere):
the bar is drawn from the real waybar config, the drawer's sizes and colors
from bar-anchor's look.css and palette.rs and from this repo's
crates/points-board/src/style.css. The drawer and the pop-up below are
built widget for widget the way crates/points-board/src/drawer.rs and
osd.rs build them, so the hero and the board change together. dot-files'
desktop tour runs the part above the panel mark to show this drawer in its
own hero.

Pure CSS animation inside the SVG, so GitHub plays it in an <img>. With
reduced motion it is a still of the open mixer.

    python3 docs/assets/hero.py
"""

import os
import sys
from dataclasses import dataclass
from pathlib import Path

sys.dont_write_bytecode = True  # leave no __pycache__ in dot-files
if "herokit" not in sys.modules:  # dot-files' build.py has it loaded already
    sys.path[:0] = [p for p in [os.environ.get("HEROKIT") or os.path.expanduser("~/Sites/herokit"), os.path.join(os.environ.get("DOT_FILES", os.path.expanduser("~/Sites/dot-files")), "docs/bar")] if os.path.isdir(p)]
import herokit as kit  # noqa: E402
from herokit.ui import Widget, decorate  # noqa: E402

APP = Path(__file__).resolve().parents[2]

# ---------------------------------------------------------------- the drawer
# crates/points-board, widget for widget. The look is bar-anchor's with
# Points' own stylesheet on top, as the board loads it.

LOOK = kit.Look(app_css=APP / "crates/points-board/src/style.css")
DRAWER_W = 440  # drawer.width, as config.rs ships it
OSD_W = 300  # osd.rs: the pop-up's width request
# points-core's bar.rs glyphs, and drawer.rs's for apps.
SPEAKER, HEADSET, MONITOR, SILENT = "\U000f04c3", "\U000f02ce", "\U000f0841", "\U000f0581"
MIC, PLAYING = "\U000f036c", "\U000f0388"


class Scale(Widget):
    """A gtk::Scale with `.level`: the trough, the filled highlight and the
    round slider, as style.css draws them."""
    node = "scale"

    def __init__(self, value: float, top: float = 100.0, **kw):
        super().__init__("level", hexpand=True, **kw)
        self.value, self.top = value, top

    def content_h(self, ctx, path, w):
        return ctx.look.style(*path, "slider").min_height

    def draw_content(self, ctx, path, x, y, w, h):
        trough = ctx.look.style(*path, "trough")
        th = trough.min_height
        ty = y + (h - th) / 2
        decorate(ctx, trough, x, ty, w, th)
        fw = w * max(0.0, min(1.0, self.value / self.top))
        if fw > 0:
            decorate(ctx, ctx.look.style(*path, "trough", "highlight"), x, ty, fw, th)
        knob = ctx.look.style(*path, "trough", "slider")
        size = knob.min_width
        cx = x + fw
        c = knob.background
        if c:
            ctx.out.append(f'<circle cx="{cx:.1f}" cy="{y + h / 2:.1f}" r="{size / 2:g}" {c.paint()}/>')


class Card(kit.Box):
    """A mixer row's `.card`; a held one gets style.css's stripes, which the
    kit's CSS does not draw."""

    def __init__(self, children, cls, held=False, **kw):
        super().__init__("v", children, 2, cls, **kw)
        self.held = held

    def draw(self, ctx, path, x, y, w, h):
        super().draw(ctx, path, x, y, w, h)
        if not self.held:
            return
        line = ctx.look.token("border").with_alpha(0.35)
        n = len(ctx.out)
        ctx.out.append(f'<clipPath id="held-{n}"><rect x="{x:.1f}" y="{y:.1f}" width="{w:.1f}" height="{h:.1f}" '
                       f'rx="11"/></clipPath><g clip-path="url(#held-{n})">')
        k = -h
        while k < w:
            ctx.out.append(f'<path d="M{x + k:.1f},{y + h:.1f} l{h:.1f},{-h:.1f}" {line.paint("stroke")} '
                           f'stroke-width="4.2"/>')
            k += 12 * 1.414
        ctx.out.append("</g>")


@dataclass(frozen=True)
class Device:
    label: str
    description: str
    icon: str
    volume: int  # percent
    muted: bool = False
    default: bool = False
    off: bool = False
    silent: bool = False


@dataclass(frozen=True)
class Stream:
    app: str
    volume: int
    workspace: str = ""
    target: str = ""
    muted: bool = False
    held: bool = False
    capture: bool = False


@dataclass(frozen=True)
class Desk:
    """What the drawer shows: the outputs and inputs (the default first in
    the mixer), the apps, and which view is open."""
    outputs: tuple
    inputs: tuple
    apps: tuple
    view: str = "Mixer"


DESK_SPEAKERS = Device("Desk", "Scarlett Solo Line 1-2", SPEAKER, 42)
YETI = Device("Yeti X", "Yeti X", MIC, 64, default=True)
MONITOR_OUT = Device("Monitor", "LC49G95T (HDMI)", MONITOR, 40)
AGENTS = Device("Agents", "Agents (muted)", SILENT, 100, silent=True)
APPS = (
    Stream("Discord", 70, "2", "Nova"),
    Stream("Slack", 60, "2", "Nova"),
    Stream("Bulwark", 100, "10", "Agents", muted=False, held=True),
    Stream("Discord", 100, "2", "Yeti X", capture=True),
)
ON = Desk((Device("Nova", "Arctis Nova Pro Wireless", HEADSET, 42, default=True), DESK_SPEAKERS, MONITOR_OUT,
           AGENTS), (YETI,), APPS)
DEVICES = Desk(ON.outputs, ON.inputs, APPS, "Devices")


def mix_row(name: str, icon: str, aside: str, volume: int, muted: bool, app: bool, held=False,
            spot: str | None = None, selected=False, device: str | None = None) -> Card:
    """Board::row: the icon, the name, what it is, the hold-to-listen chip
    on a held app, the device chip on an app (where it plays), the volume and the mute chip over the slider."""
    top = kit.HBox([
        kit.Label(icon, "row-icon"),
        kit.Label(name, "row-name", ellipsize=True, hexpand=True),
        kit.Label(aside, "dim row-aside", ellipsize=True),
    ] + ([kit.Button(kit.Label("listen"), ["flat-chip", "listen"], valign="center")] if held else []) + \
        ([kit.Button(kit.Label(device), ["flat-chip", "device-chip"], valign="center")] if device else []) + [
        kit.Label(f"{volume}%", "row-value"),
        kit.Button(kit.Label("unmute" if muted else "mute"), ["flat-chip"] + (["active"] if muted else []),
                   valign="center"),
    ], 8)
    cls = ["tile", "card", "mix"] + (["app"] if app else []) + (["muted"] if muted else []) + (["held"] if held else []) + \
        (["selected"] if selected else [])
    return Card([top, Scale(volume)], cls, held, spot=spot)


def mixer(d: Desk) -> list:
    """The output, the input, then the apps; the first row selected, as
    Board::set_view leaves it."""
    out, inp = next(o for o in d.outputs if o.default), next(i for i in d.inputs if i.default)
    rows = [kit.section("OUTPUT"),
            mix_row(out.label, out.icon, out.description, out.volume, out.muted, False, spot="output",
                    selected=True),
            kit.section("INPUT"),
            mix_row(inp.label, inp.icon, "" if inp.description == inp.label else inp.description, inp.volume,
                    inp.muted, False),
            kit.section("APPS")]
    for k, a in enumerate(d.apps):
        aside = f"ws {a.workspace}" if a.workspace else ""
        device = f"{chr(0x2190) if a.capture else chr(0x2192)} {a.target or 'nothing'}"
        rows.append(mix_row(a.app, MIC if a.capture else PLAYING, aside, a.volume, a.muted, True, a.held,
                            spot=f"app:{k}", device=device))
    return rows


def device_button(e: Device, spot: str, selected=False) -> kit.Button:
    """Board::device_button: the glyph, the name over its description, then
    what state it is in."""
    words = [kit.Label(e.label, "row-name")]
    if e.description != e.label:
        words.append(kit.Label(e.description, "dim row-aside", ellipsize=True))
    state = (["in use"] if e.default else []) + (["silent"] if e.silent else ["off"] if e.off else []) + \
        (["muted"] if e.muted else []) + [f"{e.volume}%"]
    row = kit.HBox([kit.Label(e.icon, "row-icon"), kit.VBox(words, 1, hexpand=True),
                    kit.Label(" \u00b7 ".join(state), "dim row-value")], 10)
    cls = ["tile", "device"] + (["active"] if e.default else []) + (["off"] if e.off or e.silent else []) + \
        (["selected"] if selected else [])
    return kit.Button(row, cls, spot=spot)


def devices(d: Desk) -> list:
    rows = [kit.section("OUTPUTS")]
    # The first row is selected when a view opens (Board::set_view).
    rows += [device_button(e, f"output:{k}", k == 0) for k, e in enumerate(d.outputs)]
    rows.append(kit.section("INPUTS"))
    rows += [device_button(e, f"input:{k}") for k, e in enumerate(d.inputs)]
    return rows


HINTS = {
    "Mixer": [("j k", "move"), ("h l", "volume"), ("m", "mute"), ("d", "send to"), ("Esc", "")],
    "Devices": [("j k", "move"), ("\u21b5", "use it"), ("o", "next output"), ("Esc", "close")],
}


def panel(d: Desk) -> kit.Drawn:
    out = next(o for o in d.outputs if o.default)
    header = kit.header("POINTS", sub=f"{out.label} \u00b7 {out.volume}%", status="frost")
    page = kit.VBox(mixer(d) if d.view == "Mixer" else devices(d), 8, "page")
    body = [header, kit.tabs(["Mixer", "Devices", "Log"], d.view), page, kit.footer(HINTS[d.view])]
    return kit.Panel(LOOK, "points", DRAWER_W, body, spacing=10).draw()


def pop(icon: str, title: str, volume: int, note: str) -> kit.Drawn:
    """osd.rs: the device's glyph, its name and volume over the meter, and
    why it changed."""
    top = kit.HBox([kit.Label(icon, "osd-icon"), kit.Label(title, "osd-title", hexpand=True),
                    kit.Label(f"{volume}%", "osd-value")], 10)
    return kit.Panel(LOOK, "points", OSD_W + 16, [top, kit.Meter(volume, 100, status="osd-meter"),
                                                  kit.Label(note, "osd-note")], spacing=8, cls=("pop",)).draw()


# Each look by name, for `preview.py --panel points mixer` in dot-files.
PANELS = {"mixer": lambda: panel(ON), "devices": lambda: panel(DEVICES)}


def draw_drawer(d: Desk):
    """One state of the drawer, for dot-files' tour: (svg, height, spots),
    spots as (x, y, w, h) in the drawer's own coordinates: tab:<name>,
    output (the output's row), app:<i> and output:<i> / input:<i> (the
    devices)."""
    p = panel(d)
    return p.svg, p.h, p.spots


def center(spot):
    x, y, w, h = spot
    return x + w / 2, y + h / 2


# ---- end of the panel ----
# dot-files' bar hero (docs/bar/apps.py) runs everything above this line
# to draw the panel in its own tour, so keep the panel's code above it and
# the story below it.

from svgkit import Svg, visible_points  # noqa: E402

T = 13.0  # loop seconds
ON_AT = 1.0  # Coupler says the headset is on; Points moves the output
CLICK_LAMP, OPEN = 3.0, 3.08
CLICK_DEVICES = 5.6
CLICK_OUT = 8.4
OFF_AT = 9.6  # the headset goes off; back to the speakers
POP = 1.4  # osd.timeout_ms
STILL = 4.4  # reduced motion: the mixer open on the headset

ALT = (
    "A dark desktop under a floating Gantry bar of frosted pills, with nothing in the media player. Points' inline volume fader in the audio pill reads Desk 42 with a speaker glyph. The headset comes on: the lamp turns to a headset glyph "
    "and Nova 42, and a pop-up above the bar says Nova, 42 percent, Nova on. A click on the lamp opens the Points "
    "drawer out of it, on the Mixer tab: the Nova headset and the Yeti X mic with their sliders, then the apps: "
    "Discord and Slack on workspace 2 playing to Nova, Bulwark on workspace 10 striped and held on Agents, and Discord "
    "recording from the Yeti X. A click on Devices lists every output, Nova lit and in use, the desk speakers, the "
    "monitor and the silent Agents sink, then the mic. A click outside closes the drawer; the headset goes off, "
    "the pop-up says Nova off and the lamp goes back to Desk 42."
)

hero = kit.Hero(T, STILL, ALT, changes={
    # Nothing is playing, so Tannoy's pill is away and the camera can take
    # the pop-up and the drawer in one view.
    "custom/tannoy": [(0.0, "stopped")],
    "custom/points": [(ON_AT, "headset"), (OFF_AT, "speakers")],
})
W, H = 1920, 1080
svg: Svg = hero.svg



# The camera: the right of the desk, the pop-up in the middle of the
# screen and the drawer above the lamp.
hero.view(kit.View(W - 1200, H - 1200 * kit.CANVAS_H / kit.CANVAS_W, 1200))

# The pop-up: bottom center, osd.margin above the screen's edge.
on_pop = pop(HEADSET, "Nova", 42, "Nova on")
off_pop = pop(SPEAKER, "Desk", 42, "Nova off")


def show(d: kit.Drawn, start: float):
    x, y = (W - d.w) / 2, H - 96 - d.h
    vis = svg.keyframes("opacity", visible_points([(start, start + POP)], fade=0.15, loop=T))
    on = 1 if start <= STILL < start + POP else 0
    svg.add(f'<g class="a" style="animation-name:{vis}" opacity="{on}">'
            f'<g transform="translate({x:.1f},{y:.1f})">{d.svg}</g></g>')


show(on_pop, ON_AT + 0.05)
show(off_pop, OFF_AT + 0.05)

# The drawer: the mixer, then the devices.
mixed, listed = panel(ON), panel(DEVICES)
drawer = hero.panel("custom/points", [(0.0, mixed), (CLICK_DEVICES + 0.1, listed)], OPEN, CLICK_OUT + 0.05)
hero.click(CLICK_LAMP, "custom/points")
hero.click(CLICK_DEVICES, drawer.point("tab:devices", CLICK_DEVICES))
hero.press(drawer, "tab:devices", CLICK_DEVICES)
hero.click(CLICK_OUT, (W - 1000, H - 400))
hero.rest = hero.to_canvas((W - 900, H - 300), 0)

out = hero.render()
Path(__file__).with_name("hero.svg").write_text(out, encoding="utf-8")
print(f"wrote hero.svg ({len(out) // 1024} KB); drawer {DRAWER_W}x{mixed.h:.0f} at ({drawer.x:.0f}, "
      f"{drawer.bottom - mixed.h:.0f})")
