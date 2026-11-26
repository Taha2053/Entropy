"""Private-display shelf controls and genuine file-manager Copy drags."""
from collections import deque
import hashlib
from pathlib import Path
import subprocess
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from wheel_accessibility_smoke import action_points
from x11_smoke import request_window_close


def nodes():
    queue = deque([Atspi.get_desktop(0)])
    visited = 0
    while queue and visited < 2048:
        node = queue.popleft()
        visited += 1
        try:
            yield node
            for index in range(min(node.get_child_count(), 128)):
                child = node.get_child_at_index(index)
                if child is not None:
                    queue.append(child)
        except GLib.Error:
            continue


def named(name, role=None):
    for node in nodes():
        try:
            if (node.get_name() == name and (role is None or node.get_role() == role)
                    and node.get_state_set().contains(Atspi.StateType.SHOWING)):
                return node
        except GLib.Error:
            continue
    return None


def point(node):
    bounds = node.get_component_iface().get_extents(Atspi.CoordType.SCREEN)
    assert bounds.width > 0 and bounds.height > 0
    return bounds.x + bounds.width // 2, bounds.y + bounds.height // 2


def check_shelf(xdo, wait_for, environment, source_window, wheel, scratch):
    assert environment.get("DISPLAY", "").startswith(":") and environment["DISPLAY"] != ":0"
    root = Path(scratch) / "shelf-input"
    root.mkdir()
    first = root / "alpha.txt"
    first.write_bytes(b"Copy-only shelf fixture\x00\xff")
    second = root / "beta.txt"
    second.write_bytes(b"Second independent shelf item")
    originals = {path: hashlib.sha256(path.read_bytes()).digest() for path in (first, second)}

    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "shelf file manager directory", 5)
        time.sleep(1)

    def show():
        navigate(root)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Alt_L")
        wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$") == wheel, "shelf action wheel", 5)
        target = wait_for(lambda: action_points().get("Float Shelf"), "accessible Float Shelf wedge", 5)
        xdo("mousemove", *target)
        xdo("keyup", "Alt_L")
        return wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Shelf$"), "native shelf", 8).splitlines()[0]

    def click(name):
        target = wait_for(lambda: named(name), name, 5)
        xdo("mousemove", *point(target))
        time.sleep(0.1)
        xdo("click", "1")

    shelf = show()
    wait_for(lambda: named("Shelf (2)"), "two collected shelf items", 5)
    assert xdo("getwindowfocus") == source_window, "shelf stole file manager focus"
    properties = subprocess.run(["/usr/bin/xprop", "-id", shelf, "_NET_WM_STATE", "_NET_WM_DESKTOP"], env=environment, capture_output=True, text=True, check=True).stdout
    assert "_NET_WM_STATE_ABOVE" in properties
    assert "4294967295" in properties, "shelf is not on every X11 desktop"

    def geometry():
        return {key: int(value) for key, value in (line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", shelf).splitlines() if "=" in line)}

    time.sleep(1.1)  # Bounded native frame/work-area correction.
    click("Pin shelf to screen edge")
    wait_for(lambda: geometry()["X"] < 20, "left work-area pin", 5)
    click("Pin shelf to screen edge")
    wait_for(lambda: geometry()["X"] > 500, "right work-area pin", 5)
    click("Pin shelf to screen edge")
    xdo("windowmove", shelf, "250", "120")

    destination = Path(scratch) / "shelf-copy-destination"
    destination.mkdir()
    navigate(destination)
    xdo("windowsize", source_window, "1000", "650")
    xdo("windowmove", source_window, "20", "20")
    drag_all = wait_for(lambda: named("Drag all shelf items", Atspi.Role.PUSH_BUTTON), "native drag source", 5)
    def drag_out(start):
        sx, sy = start
        xdo("mousemove", sx, sy)
        xdo("keydown", "Control_L")  # Request Copy explicitly in Dolphin's drop policy.
        xdo("mousedown", "1")
        for step in range(1, 21):
            xdo("mousemove", round(sx + (900 - sx) * step / 20), round(sy + (500 - sy) * step / 20))
            time.sleep(0.05)
        time.sleep(0.3)
        xdo("mouseup", "1")
        xdo("keyup", "Control_L")

    drag_out(point(drag_all))
    try:
        wait_for(lambda: all((destination / path.name).is_file() for path in originals), "real Copy-only shelf drag", 8)
    except RuntimeError:
        for node in nodes():
            try:
                name = node.get_name()
                if name and node.get_state_set().contains(Atspi.StateType.SHOWING):
                    print("Shelf drag diagnostic:", node.get_role_name(), repr(name))
            except GLib.Error:
                continue
        print("Shelf drag destination:", list(destination.iterdir()), "geometry:", geometry())
        raise
    for source, digest in originals.items():
        assert hashlib.sha256(source.read_bytes()).digest() == digest, "shelf drag moved or changed a source"
        assert hashlib.sha256((destination / source.name).read_bytes()).digest() == digest

    single_destination = Path(scratch) / "shelf-row-destination"
    single_destination.mkdir()
    navigate(single_destination)
    row = wait_for(lambda: named("Remove alpha.txt from shelf"), "individual shelf row", 5)
    while row.get_role() != Atspi.Role.LIST_ITEM:
        row = row.get_parent()
        assert row is not None, "remove button has no shelf row"
    bounds = row.get_component_iface().get_extents(Atspi.CoordType.SCREEN)
    drag_out((bounds.x + 20, bounds.y + bounds.height // 2))
    copied = single_destination / first.name
    wait_for(copied.is_file, "individual Copy-only shelf drag", 8)
    assert set(single_destination.iterdir()) == {copied}, "row drag exported other shelf entries"
    assert hashlib.sha256(copied.read_bytes()).digest() == originals[first]
    for source, digest in originals.items():
        assert hashlib.sha256(source.read_bytes()).digest() == digest

    click("Remove alpha.txt from shelf")
    wait_for(lambda: named("Shelf (1)"), "remove shelf row", 5)
    click("Clear shelf")
    wait_for(lambda: named("Shelf (empty)"), "clear shelf", 5)
    request_window_close(shelf)
    wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Shelf$"), "close shelf", 5)
    assert show() == shelf, "shelf window was recreated"
    wait_for(lambda: named("Shelf (2)"), "reopened shelf contents", 5)
    for source, digest in originals.items():
        assert hashlib.sha256(source.read_bytes()).digest() == digest
    incoming = Path(scratch) / "shelf-incoming"
    incoming.mkdir()
    extra = incoming / "gamma.txt"
    extra.write_bytes(b"Incoming native drop must preserve its source")
    extra_digest = hashlib.sha256(extra.read_bytes()).digest()
    navigate(incoming)
    xdo("windowmove", shelf, "950", "130")
    xdo("key", "ctrl+a")
    incoming_item = wait_for(lambda: named("gamma.txt"), "file-manager drag source", 5)
    sx, sy = point(incoming_item)
    xdo("mousemove", sx, sy)
    xdo("mousedown", "1")
    target = geometry()
    tx, ty = target["X"] + target["WIDTH"] // 2, target["Y"] + target["HEIGHT"] // 2
    for step in range(1, 21):
        xdo("mousemove", round(sx + (tx - sx) * step / 20), round(sy + (ty - sy) * step / 20))
        time.sleep(0.05)
    xdo("mouseup", "1")
    wait_for(lambda: named("Shelf (3)"), "native file drop into shelf", 8)
    assert hashlib.sha256(extra.read_bytes()).digest() == extra_digest
    print("PASS: native shelf retains file-manager focus, above/all-desktop flags, pin cycle, Copy-only row/Drag All, incoming drop, physical remove/clear and close/reopen reuse; independent hashes preserved")
