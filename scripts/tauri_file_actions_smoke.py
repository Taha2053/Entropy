#!/usr/bin/env python3
"""Private-display native file actions, verified through files and process state."""
import hashlib
from pathlib import Path
import time
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
from tauri_shelf_smoke import named
from wheel_accessibility_smoke import action_points


def check_file_actions(xdo, wait_for, environment, source_window, wheel, scratch):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("file action checks require a private nonzero display")
    if not Path("/usr/bin/konsole").is_file():
        raise RuntimeError("this KDE scenario requires Konsole")
    root = Path(scratch) / "file-actions"
    root.mkdir()
    source = root / "original.txt"
    source.write_bytes(b"Native file action fixture\x00\xff\n")
    digest = hashlib.sha256(source.read_bytes()).digest()

    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "file action source", 5)
        time.sleep(1)

    def choose(label):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Alt_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "file actions wheel", 5)
        assert shown.splitlines() == [wheel], "file action recreated wheel"
        point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
        xdo("mousemove", *point)
        time.sleep(0.08)
        xdo("keyup", "Alt_L")
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "file action wheel hidden", 5)

    navigate(root)
    choose("Duplicate")
    duplicate = wait_for(lambda: next((p for p in root.iterdir() if p != source and p.is_file()), None), "duplicate output", 5)
    assert hashlib.sha256(duplicate.read_bytes()).digest() == digest
    assert hashlib.sha256(source.read_bytes()).digest() == digest
    duplicate.unlink()

    choose("Terminal")
    def terminal_cwd():
        windows = xdo("search", "--onlyvisible", "--class", "konsole").splitlines()
        for window in windows:
            pid = xdo("getwindowpid", window)
            if not pid.isdecimal():
                continue
            process = Path("/proc") / pid
            try:
                if (process / "exe").resolve() != Path("/usr/bin/konsole"):
                    continue
                children = (process / "task" / pid / "children").read_text().split()
                if any((Path("/proc") / child / "cwd").resolve() == root for child in children):
                    return True
            except (FileNotFoundError, PermissionError, ProcessLookupError):
                continue
        return False
    wait_for(terminal_cwd, "native Konsole child working directory", 8)

    choose("Move")  # Cancellation must leave source untouched.
    picker = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Choose move destination$"), "native move folder picker", 8).splitlines()[0]
    wait_for(lambda: xdo("getwindowfocus") == picker, "move picker focus", 5)
    xdo("key", "Escape")
    wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Choose move destination$"), "move cancellation", 5)
    wait_for(lambda: not xdo("getwindowgeometry", "--shell", picker), "cancelled move picker destruction", 5)
    assert list(root.iterdir()) == [source]
    assert hashlib.sha256(source.read_bytes()).digest() == digest

    destination = Path(scratch) / "move-destination"
    destination.mkdir()
    collision = destination / source.name
    collision.write_bytes(b"Existing destination must survive")
    choose("Move")
    picker = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Choose move destination$"), "reopened move picker", 8).splitlines()[0]
    wait_for(lambda: xdo("getwindowfocus") == picker, "reopened picker focus", 5)
    xdo("key", "ctrl+l")
    xdo("type", "--clearmodifiers", "--delay", "0", str(destination))
    xdo("key", "Return")
    time.sleep(0.5)
    xdo("key", "alt+m")
    wait_for(lambda: not source.exists(), "native Move publication", 8)
    moved = [p for p in destination.iterdir() if p != collision]
    assert len(moved) == 1
    assert hashlib.sha256(moved[0].read_bytes()).digest() == digest
    assert collision.read_bytes() == b"Existing destination must survive"
    assert not list(root.iterdir())

    def closed(dialog, reason):
        wait_for(lambda: not xdo("getwindowgeometry", "--shell", dialog), f"{reason} Rename destruction", 5)

    def rename_windows():
        return xdo("search", "--onlyvisible", "--name", "^Rename$").splitlines()

    def open_rename(replacing=None):
        if replacing is not None:
            assert rename_windows() == [replacing], "draft closed before replacement was requested"
        choose("Rename")
        if replacing is not None:
            closed(replacing, "replaced")
        [dialog] = wait_for(rename_windows, "native Rename dialog", 8)
        wait_for(lambda: xdo("getwindowfocus") == dialog, "Rename focus", 5)
        return dialog

    def entry(label):
        def editable():
            for role in (Atspi.Role.ENTRY, Atspi.Role.TEXT, Atspi.Role.SPIN_BUTTON):
                found = named(label, role)
                if found is not None:
                    return found
            return None
        return wait_for(editable, f"Rename {label} field", 5)

    def fill(label, value):
        field = entry(label)
        assert field.get_component_iface().grab_focus(), label
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "--delay", "0", value)
        wait_for(lambda: Atspi.Text.get_text(field, 0, -1) == value, f"Rename {label} edit", 5)

    def activate(label):
        button = wait_for(lambda: named(label, Atspi.Role.PUSH_BUTTON), f"Rename {label}", 5)
        assert button.get_action_iface().do_action(0), label

    # Leave a real draft open, then request Rename for a different selection.
    old_root = Path(scratch) / "rename-replaced"
    old_root.mkdir()
    old_source = old_root / "untouched.txt"
    old_bytes = b"Discarding a draft must not rename this file"
    old_source.write_bytes(old_bytes)
    navigate(old_root)
    pending = open_rename()
    initial_pattern = Atspi.Text.get_text(entry("Filename pattern"), 0, -1)
    fill("Filename pattern", "must_not_run_{n}")

    rename_root = Path(scratch) / "rename-input"
    rename_root.mkdir()
    rename_source = rename_root / "original.txt"
    rename_source.write_bytes(b"Rename must preserve native bytes\x00\xff\n")
    rename_digest = hashlib.sha256(rename_source.read_bytes()).digest()
    navigate(rename_root)
    submitted = open_rename(replacing=pending)
    assert Atspi.Text.get_text(entry("Filename pattern"), 0, -1) == initial_pattern, "draft survived replacement"
    # Introduce the collision after native selection is frozen, so the existing
    # destination is not itself part of the operation's input selection.
    rename_collision = rename_root / "kept_4.txt"
    rename_collision.write_bytes(b"Existing rename destination must survive")
    fill("Filename pattern", "kept_{n}")
    fill("Start number", "4")
    activate("Rename")
    wait_for(lambda: not rename_source.exists(), "Rename publication", 8)
    closed(submitted, "submitted")
    renamed = [path for path in rename_root.iterdir() if path != rename_collision]
    assert len(renamed) == 1 and renamed[0].name.startswith("kept_4") and renamed[0].suffix == ".txt"
    assert hashlib.sha256(renamed[0].read_bytes()).digest() == rename_digest
    assert rename_collision.read_bytes() == b"Existing rename destination must survive"
    assert list(old_root.iterdir()) == [old_source] and old_source.read_bytes() == old_bytes

    navigate(old_root)
    cancelled = open_rename()
    fill("Filename pattern", "cancelled_{n}")
    activate("Cancel")
    closed(cancelled, "cancelled")
    assert list(old_root.iterdir()) == [old_source] and old_source.read_bytes() == old_bytes
    print("PASS: real Duplicate, Terminal working directory, Move Cancel/Run and Rename Replace/Run/Cancel preserve bytes and existing destination collisions")
