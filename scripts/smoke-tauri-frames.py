#!/usr/bin/env python3
"""Measure real visible WebKit rAF idle/wake counters; never capture the UI."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

import dbus
from PIL import Image
from wheel_accessibility_smoke import action_points

spec = importlib.util.spec_from_file_location("entropy_benchmark", Path(__file__).with_name("benchmark-desktop.py"))
benchmark = importlib.util.module_from_spec(spec)
spec.loader.exec_module(benchmark)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="build with custom-protocol,frame-diagnostics")
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--window-manager", type=Path, required=True)
    args = parser.parse_args()
    display = os.environ.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0 or not os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
        parser.error("requires a private nonzero display and session bus")
    environment = os.environ.copy()
    environment.update(QT_ACCESSIBILITY="1", QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", NO_AT_BRIDGE="0", XDG_SESSION_TYPE="x11", GDK_SCALE="1", GDK_DPI_SCALE="1", QT_SCALE_FACTOR="1", KWIN_COMPOSE="N", QT_XCB_GL_INTEGRATION="none")
    bus = dbus.SessionBus()
    status = dbus.Interface(bus.get_object("org.a11y.Bus", "/org/a11y/bus"), "org.freedesktop.DBus.Properties")
    status.Set("org.a11y.Status", "IsEnabled", dbus.Boolean(True))
    status.Set("org.a11y.Status", "ScreenReaderEnabled", dbus.Boolean(True))
    bus.close()
    app = None
    known = set()

    def xdo(*arguments):
        result = subprocess.run([str(args.xdotool), *map(str, arguments)], env=environment, text=True, capture_output=True, check=False)
        return result.stdout.strip() if result.returncode == 0 else ""

    def wait_for(predicate, description, seconds=15):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if app is not None:
                if app.poll() is not None:
                    raise RuntimeError("diagnostic app exited")
                benchmark.process_group_snapshot(app.pid, known)
            value = predicate()
            if value:
                return value
            time.sleep(0.05)
        raise RuntimeError(f"timed out waiting for {description}")

    with tempfile.TemporaryDirectory(prefix="entropy-frame-smoke-") as temporary, tempfile.TemporaryFile(mode="w+") as log:
        root = Path(temporary)
        inputs = root / "inputs"
        inputs.mkdir()
        source = inputs / "sample.png"
        Image.new("RGB", (64, 64), "#3157D5").save(source)
        original = hashlib.sha256(source.read_bytes()).digest()
        trace = root / "frames.jsonl"
        environment["ENTROPY_FRAME_TRACE"] = str(trace)
        manager = subprocess.Popen([str(args.window_manager)], env=environment, stdout=log, stderr=log, start_new_session=True)
        dolphin = None

        def rows():
            if not trace.exists():
                return []
            with trace.open("rb") as stream:
                data = stream.read(8193)
            assert len(data) <= 8192, "frame trace exceeded its bound"
            return [json.loads(line) for line in data.split(b"\n")[:-1]]

        def stable(after_requested=-1):
            samples = rows()
            if len(samples) < 3:
                return None
            tail = samples[-3:]
            if any(not row["visible"] or row["pending"] for row in tail):
                return None
            keys = ("requested", "fired", "cancelled")
            if any(any(row[key] != tail[0][key] for key in keys) for row in tail[1:]):
                return None
            if tail[-1]["requested"] <= after_requested or tail[-1]["since_visible_ms"] - tail[0]["since_visible_ms"] < 900:
                return None
            return tail

        try:
            wait_for(lambda: "window id #" in subprocess.run(["/usr/bin/xprop", "-root", "_NET_SUPPORTING_WM_CHECK"], env=environment, text=True, capture_output=True).stdout, "private window manager")
            app = subprocess.Popen([str(args.binary), "--daemon"], env=environment, stdout=log, stderr=log, start_new_session=True)
            dolphin = subprocess.Popen(["/usr/bin/dolphin", "--new-window", str(inputs)], env=environment, stdout=log, stderr=log, start_new_session=True)
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--class", "dolphin"), "Dolphin").splitlines()[0]
            xdo("windowmove", window, 0, 0)
            xdo("windowsize", window, 900, 700)
            xdo("windowfocus", "--sync", window)
            time.sleep(1)
            xdo("key", "Escape")
            xdo("key", "ctrl+a")
            xdo("mousemove", 400, 300)
            time.sleep(0.25)
            xdo("keydown", "Shift_L")
            wheel = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "visible wheel").splitlines()[0]
            def points_ready():
                points = action_points()
                return points if {"JPG", "WebP"} <= points.keys() else None

            points = wait_for(points_ready, "JPG and WebP wedges")
            first = wait_for(stable, "three visible idle-frame samples (requires frame-diagnostics feature)")
            # Two distinct targets guarantee a real selection change even if
            # the initial highlighted action already happens to be JPG.
            xdo("mousemove", *points["WebP"])
            time.sleep(0.15)
            xdo("mousemove", *points["JPG"])
            second = wait_for(lambda: stable(first[-1]["requested"]), "pointer wake followed by settled visible samples")
            assert second[-1]["fired"] > first[-1]["fired"], "input did not resume real callbacks"
            assert xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$").splitlines() == [wheel]
            xdo("keyup", "Shift_L")
            output = wait_for(lambda: next(inputs.glob("sample_converted*.jpg"), None), "JPG output")
            with Image.open(output) as image:
                image.load()
                assert image.format == "JPEG" and image.size == (64, 64)
            assert hashlib.sha256(source.read_bytes()).digest() == original
            print(json.dumps({"idle_before_input": first, "idle_after_input": second}, indent=2))
            print("PASS: real visible WebKit scheduled no frames at rest, pointer input resumed callbacks then settled; JPEG decoded, original unchanged")
        except Exception:
            log.seek(0)
            print(log.read(65536))
            print("Frame samples at failure:", json.dumps(rows(), indent=2))
            raise
        finally:
            xdo("keyup", "Shift_L")
            if app is not None:
                benchmark.terminate(app, known)
            for process in (dolphin, manager):
                if process is not None and process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=3)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
