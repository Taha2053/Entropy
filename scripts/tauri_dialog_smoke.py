#!/usr/bin/env python3
"""Real keyboard/accessibility dialog checks; no pixel inspection or captures."""
from collections import deque
import hashlib
import math
import os
from pathlib import Path
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image


def check_dialogs(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("dialog checks require a private nonzero local display")

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    def control(label, editable=False):
        queue = deque([Atspi.get_desktop(0)])
        visited = 0
        while queue and visited < 1024:
            node = queue.popleft()
            visited += 1
            try:
                if node.get_name() == label:
                    if editable and node.get_role_name() in ("entry", "text", "spin button"):
                        return node
                    if not editable and node.get_role_name() == "push button":
                        return node
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                continue
        return None

    def entry(label):
        return wait_for(lambda: control(label, True), f"{label} input", 8)

    def text(label):
        return Atspi.Text.get_text(entry(label), 0, -1)

    def fill(label, value):
        assert entry(label).get_component_iface().grab_focus(), label
        xdo("key", "ctrl+a")
        if value:
            xdo("type", "--clearmodifiers", "--delay", "0", value)
        else:
            xdo("key", "BackSpace")

    def activate(label):
        node = wait_for(lambda: control(label), f"{label} button", 8)
        assert node.get_action_iface().do_action(0), label

    def visible_dialog():
        windows = xdo("search", "--onlyvisible", "--pid", str(app_pid)).splitlines()
        windows = [identifier for identifier in windows if identifier != wheel]
        return windows[0] if len(windows) == 1 else None

    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "local Dolphin directory", 5)
        time.sleep(1)
        xdo("key", "Escape")

    def open_tool(index, count=6):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Control_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "PNG tools wheel", 5).splitlines()
        assert shown == [wheel], "dialog trigger recreated the wheel"
        geometry = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", wheel).splitlines() if "=" in line)
        center_x = int(geometry["X"]) + int(geometry["WIDTH"]) // 2
        center_y = int(geometry["Y"]) + 62 + int(geometry["WIDTH"]) // 2
        # Batch PNG tools have six entries; single-image editor actions are
        # withheld until that surface is ported (three implemented entries).
        angle = (index + 0.5) * math.tau / count
        xdo("mousemove", str(center_x + round(80 * math.sin(angle))), str(center_y - round(80 * math.cos(angle))))
        time.sleep(0.08)
        xdo("keyup", "Control_L")
        dialog = wait_for(visible_dialog, "ready native dialog", 10)
        try:
            wait_for(lambda: xdo("getwindowfocus") == dialog, "native dialog focus", 5)
        except RuntimeError:
            import subprocess
            print("Focus target:", dialog, repr(xdo("getwindowname", dialog)))
            for identifier in xdo("search", "--pid", str(app_pid)).splitlines():
                print("Native app window:", identifier, repr(xdo("getwindowname", identifier)))
            subprocess.run(
                ["/usr/bin/xprop", "-id", dialog, "WM_HINTS", "_NET_WM_STATE", "_NET_WM_WINDOW_TYPE", "_NET_WM_USER_TIME", "_NET_WM_USER_TIME_WINDOW"],
                env=environment, check=False,
            )
            subprocess.run(["/usr/bin/xprop", "-root", "_NET_ACTIVE_WINDOW"], env=environment, check=False)
            raise
        return dialog

    def closed(dialog):
        wait_for(lambda: not xdo("search", "--onlyvisible", "--pid", str(app_pid)), "dialog close", 5)
        wait_for(lambda: not xdo("getwindowgeometry", "--shell", dialog), "dialog destruction", 5)

    metadata_dir = Path(scratch) / "metadata-inputs"
    metadata_dir.mkdir()
    source = metadata_dir / "source.png"
    exif = Image.Exif()
    exif[270] = "Original description"
    exif[315] = "Original author"
    Image.new("RGB", (64, 64), "#3157D5").save(source, exif=exif)
    original = digest(source)
    navigate(metadata_dir)
    dialog = open_tool(2, 3)
    assert text("Description") == "Original description"
    assert text("Author") == "Original author"
    fill("Description", "Must be discarded")
    xdo("key", "Escape")
    closed(dialog)
    assert set(metadata_dir.iterdir()) == {source}
    assert digest(source) == original
    dialog = open_tool(2, 3)
    assert text("Description") == "Original description"
    fill("Description", "Local edited description")
    activate("Save")
    closed(dialog)
    edited = wait_for(lambda: next(metadata_dir.glob("source_metadata_edited*.png"), None), "metadata output", 15)
    with Image.open(edited) as image, Image.open(source) as original_image:
        assert image.getexif()[270] == "Local edited description"
        assert image.getexif()[315] == "Original author", "unchanged author was overwritten"
        assert image.convert("RGB").tobytes() == original_image.convert("RGB").tobytes()
    assert digest(source) == original

    clearing_dir = Path(scratch) / "metadata-clear"
    clearing_dir.mkdir()
    clearing_source = clearing_dir / "source.png"
    clearing_source.write_bytes(edited.read_bytes())
    before_clear = digest(clearing_source)
    navigate(clearing_dir)
    dialog = open_tool(2, 3)
    assert text("Author") == "Original author"
    fill("Author", "")
    activate("Save")
    closed(dialog)
    cleared = wait_for(lambda: next(clearing_dir.glob("source_metadata_edited*.png"), None), "cleared metadata output", 15)
    with Image.open(cleared) as image:
        assert 315 not in image.getexif(), "cleared author was retained"
        assert image.getexif()[270] == "Local edited description"
    assert digest(clearing_source) == before_clear
    print("PASS: real metadata prefill, Escape discard, changed/unchanged/cleared EXIF, independent Pillow decode and unchanged sources")

    resize_dir = Path(scratch) / "resize-inputs"
    resize_dir.mkdir()
    sources = {}
    for name in ("one.png", "two.png"):
        path = resize_dir / name
        Image.new("RGB", (64, 64), "#3157D5").save(path)
        sources[path] = digest(path)
    navigate(resize_dir)
    dialog = open_tool(1)
    fill("Width (0 = auto)", "32")
    fill("Height (0 = auto)", "32")
    activate("Cancel")
    closed(dialog)
    assert set(resize_dir.iterdir()) == set(sources)
    dialog = open_tool(1)
    fill("Width (0 = auto)", "32")
    fill("Height (0 = auto)", "32")
    activate("Run")
    closed(dialog)
    outputs = wait_for(lambda: paths if len(paths := set(resize_dir.glob("*.png")) - set(sources)) == 2 else None, "batch resize outputs", 20)
    for path in outputs:
        with Image.open(path) as image:
            image.load()
            assert image.size == (32, 32), (path, image.size)
    assert sources == {path: digest(path) for path in sources}
    print("PASS: real batch Resize Cancel/Run, independently decoded dimensions and unchanged original SHA-256")
