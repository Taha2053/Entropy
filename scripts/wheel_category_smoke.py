#!/usr/bin/env python3
"""Private-display category-selector and rapid-selection checks for the native wheel.

Every scenario is judged by the operation that really ran (output files, their
decoded content and source SHA-256), never by animation state or labels alone.
The selector is read through accessibility (`aria-selected` tabs), the wedges
through their accessible extents, and categories change only through the real
native paths:

* hold: Shift/Ctrl/Alt swapped inside one X request batch, so the poll never
  samples two modifiers (two held modifiers intentionally cancel the session);
* drag: real modifier taps while a genuine XDND source keeps the drag alive.

A native hold is also pressed on the selector itself: any pointer button cancels
the hold session by design, so that press must produce nothing.
"""
from __future__ import annotations

from collections import deque
import ctypes
import hashlib
from pathlib import Path
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image

from tauri_shelf_smoke import nodes
from wheel_accessibility_smoke import action_points
from xdnd_source_fixture import URI_LIST, XdndSource, load_xlib, private_display_name

MODIFIER_LABELS = {"Shift_L": "Convert", "Control_L": "Tools", "Alt_L": "Actions"}
ALL_MODIFIERS = tuple(MODIFIER_LABELS)


def category_tabs():
    """Showing selector tabs as {label: ((x, y), selected)} from accessibility only."""
    tabs = {}
    for node in nodes():
        try:
            if node.get_role() != Atspi.Role.PAGE_TAB:
                continue
            states = node.get_state_set()
            if not states.contains(Atspi.StateType.SHOWING):
                continue
            name = node.get_name() or ""
            label = next((value for value in MODIFIER_LABELS.values() if name.startswith(value)), None)
            component = node.get_component_iface()
            if label is None or component is None:
                continue
            bounds = component.get_extents(Atspi.CoordType.SCREEN)
            if bounds.width <= 0 or bounds.height <= 0:
                continue
            selected = states.contains(Atspi.StateType.SELECTED) or states.contains(Atspi.StateType.CHECKED)
            tabs[label] = ((bounds.x + bounds.width // 2, bounds.y + bounds.height // 2), selected)
        except GLib.Error:
            continue
    return tabs


def selected_category():
    selected = [label for label, (_point, on) in category_tabs().items() if on]
    return selected[0] if len(selected) == 1 else None


class ModifierSwap:
    """Change which single modifier is down with no observable two-modifier or zero-modifier state."""

    def __init__(self, display):
        self.x = load_xlib()
        self.xtst = ctypes.CDLL("libXtst.so.6")
        self.xtst.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
        self.xtst.XTestFakeKeyEvent.restype = ctypes.c_int
        self.dpy = self.x.XOpenDisplay(display.encode("ascii"))
        if not self.dpy:
            raise RuntimeError("cannot connect to the private display")
        self.keycodes = {
            name: self.x.XKeysymToKeycode(self.dpy, self.x.XStringToKeysym(name.encode("ascii")))
            for name in ALL_MODIFIERS
        }
        if not all(self.keycodes.values()):
            raise RuntimeError(f"missing modifier keycodes: {self.keycodes}")

    def swap(self, old, new):
        # The server is grabbed across the key pair, so the daemon's keymap/pointer
        # polls are served either before both events or after both. Truly simultaneous
        # modifiers (xdotool keydown of a second key) still cancel by design.
        self.x.XGrabServer(self.dpy)
        try:
            self.xtst.XTestFakeKeyEvent(self.dpy, self.keycodes[new], 1, 0)
            self.xtst.XTestFakeKeyEvent(self.dpy, self.keycodes[old], 0, 0)
            self.x.XSync(self.dpy, 0)
        finally:
            self.x.XUngrabServer(self.dpy)
            self.x.XFlush(self.dpy)

    def close(self):
        if self.dpy:
            self.x.XCloseDisplay(self.dpy)
            self.dpy = None


def check_category_selection(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = private_display_name(environment.get("DISPLAY"))
    root = Path(scratch) / "category-selection"
    root.mkdir()

    def visible():
        return xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$").splitlines()

    def surfaces():
        return xdo("search", "--name", "^Entropy Wheel$").splitlines()

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    def fixture(name):
        directory = root / name
        directory.mkdir()
        item = directory / "item.png"
        Image.new("RGB", (64, 64), "#3157D5").save(item)
        return directory, item, digest(item)

    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), f"{directory.name} in the file manager", 5)
        time.sleep(1)

    def prepare_selection():
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")

    def release_everything():
        for key in ALL_MODIFIERS:
            xdo("keyup", key)
        xdo("mouseup", "1")

    def listing(directory):
        return {path.name for path in directory.iterdir()}

    def outputs(directory, before, count=1):
        wait_for(lambda: len(listing(directory) - before) >= count, "operation output", 30)
        time.sleep(0.75)  # A wrong or duplicate job must have time to land as well.
        created = sorted(directory / name for name in listing(directory) - before)
        assert len(created) == count, f"unexpected outputs: {[path.name for path in created]}"
        return created

    def verify(kind, directory, item, original, created):
        output = created[0]
        assert digest(item) == original, f"{kind} changed the source"
        if kind == "convert":
            assert output.name.startswith("item_converted_") and output.suffix == ".jpg", output.name
            with Image.open(output) as image:
                image.load()
                assert image.format == "JPEG" and image.size == (64, 64), (image.format, image.size)
        elif kind == "tools":
            assert output.name.startswith("item_compressed"), output.name
            with Image.open(output) as image:
                image.load()
                assert image.size == (64, 64), image.size
        else:
            assert output.is_file() and digest(output) == original, f"{output.name} is not a byte-identical duplicate"
        assert wheel_ok(), "wheel surface was recreated or left visible"

    def wheel_ok():
        return surfaces() == [wheel] and not visible()

    swapper = ModifierSwap(display)

    def run_hold(name, kind, first, swaps, label, pause, sweep):
        directory, item, original = fixture(name)
        navigate(directory)
        before = listing(directory)
        prepare_selection()
        xdo("keydown", first)
        try:
            wait_for(lambda: visible() == [wheel], f"{name} hold wheel", 5)
            assert surfaces() == [wheel], "hold recreated the wheel surface"
            wait_for(lambda: selected_category() == MODIFIER_LABELS[first], f"{name} selector on {MODIFIER_LABELS[first]}", 5)
            current = first
            for key in swaps:
                swapper.swap(current, key)
                current = key
                time.sleep(pause)
                assert visible() == [wheel], f"{name}: an atomic modifier swap cancelled the native hold"
            final = MODIFIER_LABELS[current]
            wait_for(lambda: selected_category() == final, f"{name} selector on {final}", 6)
            point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
            if sweep:
                # Rapid sweep over every other wedge; only the last one may act.
                for other, where in action_points().items():
                    if other != label:
                        xdo("mousemove", *where)
            xdo("mousemove", *point)
            time.sleep(0.08)
            xdo("keyup", current)
        finally:
            release_everything()
        wait_for(lambda: not visible(), f"{name} wheel hide", 5)
        verify(kind, directory, item, original, outputs(directory, before))
        print(f"PASS: hold {name}: {MODIFIER_LABELS[first]} -> {' -> '.join(MODIFIER_LABELS[key] for key in swaps) or 'direct'}; {label} ran as {kind}; source SHA-256 unchanged; one wheel surface reused")

    def run_selector_press():
        directory, item, original = fixture("hold-selector-press")
        navigate(directory)
        before = listing(directory)
        prepare_selection()
        xdo("keydown", "Shift_L")
        try:
            wait_for(lambda: visible() == [wheel], "selector-press hold wheel", 5)
            wait_for(lambda: selected_category() == "Convert", "selector on Convert", 5)
            tools = wait_for(lambda: category_tabs().get("Tools"), "accessible Tools selector tab", 5)
            assert tools[1] is False, "Tools tab was already selected"
            xdo("mousemove", *tools[0])
            time.sleep(0.1)
            xdo("mousedown", "1")
            wait_for(lambda: not visible(), "native hold cancellation on a pointer press", 5)
            time.sleep(0.2)
            xdo("mouseup", "1")
        finally:
            release_everything()
        time.sleep(0.75)
        assert listing(directory) == before, "a selector press created output"
        assert digest(item) == original, "a selector press changed the source"
        assert wheel_ok(), "wheel surface was recreated or left visible"
        print("PASS: a real pointer press on the category selector cancels the native hold with no output, no source change and the same wheel surface")

    def run_drag(name, kind, taps, label):
        directory, item, original = fixture(name)
        before = listing(directory)
        payload = (item.as_uri() + "\r\n").encode()
        with XdndSource(xdo, display) as source:
            target = source.start((950, 480), {URI_LIST: payload})
            source.enter(target)
            source.hover_until(
                target, source.anchor,
                lambda: source.accepted_quiescent() and visible() == [wheel],
                f"{name} drag wheel", wait_for,
            )
            assert surfaces() == [wheel], "drag recreated the wheel surface"
            assert source.requests == [URI_LIST], source.requests
            wait_for(lambda: selected_category() == "Convert", f"{name} initial selector", 5)
            for key in taps:
                xdo("keydown", key)
                time.sleep(0.07)
                xdo("keyup", key)
                time.sleep(0.04)
            final = MODIFIER_LABELS[taps[-1]]
            wait_for(lambda: selected_category() == final, f"{name} selector on {final}", 6)
            point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
            # Rapid selection: sweep real XdndPositions over every other wedge, then settle
            # on the chosen one. Only the position of the final Position/Drop may act.
            for other, where in action_points().items():
                if other != label:
                    xdo("mousemove", *where)
                    source.position(target, *where)
            xdo("mousemove", *point)
            mark = len(source.statuses)
            source.position(target, *point)
            sent = time.monotonic()
            wait_for(
                source.polled(lambda: time.monotonic() - sent >= 0.4 and source.accepted_quiescent(mark)),
                f"{name} accepting status on {label}", 8,
            )
            source.drop(target)
            source.release_button()
            wait_for(source.polled(lambda: source.finished is not None), f"{name} XdndFinished", 15)
            assert source.finished == (True, "copy"), source.finished
            assert source.copy_only_negotiation() == [], source.copy_only_negotiation()
        wait_for(lambda: not visible(), f"{name} wheel hide", 5)
        verify(kind, directory, item, original, outputs(directory, before))
        print(f"PASS: XDND drag {name}: modifier taps {' '.join(MODIFIER_LABELS[key] for key in taps)} ended on {final}; {label} ran as {kind} over Copy-only negotiation; source SHA-256 unchanged")

    try:
        run_hold("hold-rapid-wedge-sweep", "convert", "Shift_L", [], "JPG", 0, True)
        run_hold("hold-swap-tools", "tools", "Shift_L", ["Control_L"], "Compress", 0.12, True)
        run_hold(
            "hold-rapid-category-chain", "actions", "Shift_L",
            ["Control_L", "Alt_L", "Shift_L", "Control_L", "Alt_L"], "Duplicate", 0.035, True,
        )
        run_selector_press()
        run_drag("drag-rapid-taps-tools", "tools", ["Alt_L", "Shift_L", "Control_L"], "Compress")
        run_drag("drag-rapid-taps-actions", "actions", ["Control_L", "Shift_L", "Alt_L"], "Duplicate")
    finally:
        release_everything()
        swapper.close()
    print("PASS: category selection and rapid wedge selection executed exactly the chosen operation in native hold and XDND sessions")
