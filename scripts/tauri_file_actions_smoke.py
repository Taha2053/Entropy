#!/usr/bin/env python3
"""Private-display native file actions, verified through files and process state."""
import hashlib
from pathlib import Path
import time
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
    print("PASS: real Duplicate preserves source; Konsole reports correct cwd; Move Cancel preserves source and Move Run preserves bytes and destination collision")
