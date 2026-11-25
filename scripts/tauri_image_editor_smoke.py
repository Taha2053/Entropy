#!/usr/bin/env python3
"""Nonvisual native editor interaction, verified with independently decoded outputs."""
from collections import deque
import hashlib
import math
from pathlib import Path
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image


def check_image_editor(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("editor checks require a private nonzero display")

    def control(label, roles):
        queue = deque([Atspi.get_desktop(0)])
        visited = 0
        while queue and visited < 2048:
            node = queue.popleft()
            visited += 1
            try:
                if node.get_name() == label and node.get_role_name() in roles:
                    return node
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                continue
        return None

    def entry(label):
        return wait_for(lambda: control(label, ("entry", "text", "spin button")), f"{label} input", 5)

    def text(label):
        return Atspi.Text.get_text(entry(label), 0, -1)

    def fill(label, value):
        assert entry(label).get_component_iface().grab_focus(), label
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "--delay", "0", str(value))

    def button(label):
        return wait_for(lambda: control(label, ("push button",)), f"{label} button", 5)

    def activate(label):
        assert button(label).get_action_iface().do_action(0), label

    def visible_editor():
        windows = xdo("search", "--onlyvisible", "--pid", str(app_pid)).splitlines()
        windows = [identifier for identifier in windows if identifier != wheel]
        return windows[0] if len(windows) == 1 else None

    def open_editor(directory, index):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "editor input directory", 5)
        time.sleep(1)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Control_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "image tools wheel", 5)
        assert shown.splitlines() == [wheel]
        geometry = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", wheel).splitlines() if "=" in line)
        cx = int(geometry["X"]) + int(geometry["WIDTH"]) // 2
        cy = int(geometry["Y"]) + 62 + int(geometry["WIDTH"]) // 2
        angle = (index + 0.5) * math.tau / 6
        xdo("mousemove", str(cx + round(80 * math.sin(angle))), str(cy - round(80 * math.cos(angle))))
        time.sleep(0.08)
        xdo("keyup", "Control_L")
        editor = wait_for(visible_editor, "ready native image editor", 15)
        wait_for(lambda: xdo("getwindowfocus") == editor, "native image editor focus", 5)
        return editor

    def closed():
        wait_for(lambda: not visible_editor(), "image editor destruction", 8)

    def output(directory, source):
        created = wait_for(lambda: next((p for p in directory.iterdir() if p != source), None), "edited image output", 20)
        with Image.open(created) as decoded:
            decoded.load()
            return decoded.convert("RGB")

    root = Path(scratch)
    resize_dir = root / "image-resize"
    resize_dir.mkdir()
    resize_source = resize_dir / "source.jpg"
    exif = Image.Exif()
    exif[274] = 6
    Image.new("RGB", (48, 96), "#3157d5").save(resize_source, exif=exif)
    original = hashlib.sha256(resize_source.read_bytes()).digest()
    open_editor(resize_dir, 1)
    assert (text("Width"), text("Height")) == ("96", "48"), "EXIF orientation not reflected in dimensions"
    xdo("key", "Escape")
    closed()
    assert list(resize_dir.iterdir()) == [resize_source]
    open_editor(resize_dir, 1)
    fill("Width", 48)
    wait_for(lambda: text("Height") == "24", "locked resize ratio", 5)
    activate("Apply")
    closed()
    assert output(resize_dir, resize_source).size == (48, 24)
    assert hashlib.sha256(resize_source.read_bytes()).digest() == original

    pixels = Image.new("RGB", (96, 64))
    pixels.putdata([(x * 2, y * 3, (x + y) % 256) for y in range(64) for x in range(96)])
    crop_dir = root / "image-crop"
    crop_dir.mkdir()
    crop_source = crop_dir / "source.png"
    pixels.save(crop_source)
    original = hashlib.sha256(crop_source.read_bytes()).digest()
    open_editor(crop_dir, 2)
    canvas = wait_for(lambda: control("Image preview", ("image",)), "preview canvas", 5)
    bounds = canvas.get_component_iface().get_extents(Atspi.CoordType.SCREEN)
    print("Crop input geometry:", bounds.x, bounds.y, bounds.width, bounds.height, flush=True)
    scale = min((bounds.width - 32) / 96, (bounds.height - 32) / 64)
    ox = bounds.x + (bounds.width - 96 * scale) / 2
    oy = bounds.y + (bounds.height - 64 * scale) / 2
    # GTK preserves the outside-image anchor before clamping the resulting box.
    start = (round(ox - 12), round(oy - 12))
    end = (round(ox + 64 * scale), round(oy + 32 * scale))
    expected_drag = (str(round((end[0] - start[0]) / scale)), str(round((end[1] - start[1]) / scale)))
    xdo("mousemove", str(start[0]), str(start[1]))
    time.sleep(0.08)
    xdo("mousedown", "1")
    time.sleep(0.08)
    xdo("mousemove", str(end[0]), str(end[1]))
    time.sleep(0.08)
    xdo("mouseup", "1")
    print("Pointer crop fields:", text("X"), text("Y"), text("Width"), text("Height"), flush=True)
    wait_for(lambda: (text("Width"), text("Height")) == expected_drag, "pointer crop mirrored in numeric controls", 5)
    fill("Width", 64)
    fill("Height", 32)
    fill("X", 16)
    fill("Y", 8)
    activate("Apply")
    closed()
    cropped = output(crop_dir, crop_source)
    assert cropped.size == (64, 32)
    assert cropped.tobytes() == pixels.crop((16, 8, 80, 40)).tobytes()
    assert hashlib.sha256(crop_source.read_bytes()).digest() == original

    rotate_dir = root / "image-rotate"
    rotate_dir.mkdir()
    rotate_source = rotate_dir / "source.png"
    pixels.save(rotate_source)
    original = hashlib.sha256(rotate_source.read_bytes()).digest()
    open_editor(rotate_dir, 3)
    activate("Rotate left")  # Default clockwise turn returns to zero.
    wait_for(lambda: not button("Apply").get_state_set().contains(Atspi.StateType.ENABLED), "no-op rotation disabled", 5)
    activate("Rotate right")
    activate("Rotate right")
    activate("Apply")
    closed()
    rotated = output(rotate_dir, rotate_source)
    assert rotated.size == pixels.size
    assert rotated.tobytes() == pixels.transpose(Image.Transpose.ROTATE_180).tobytes()
    assert hashlib.sha256(rotate_source.read_bytes()).digest() == original
    print("PASS: native image editor EXIF-oriented Resize Cancel/Run and aspect lock; pointer/numeric Crop and Rotate controls; Pillow output pixels/dimensions and original SHA-256")
