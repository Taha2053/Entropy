#!/usr/bin/env python3
"""Nonvisual X11 smoke: select PNG in Dolphin, hold Shift, release over a wedge.

Run with with-private-display.py and a verified ENTROPY_INSTALL_ROOT.
Checks placement, output decode and source SHA-256; never inspects pixels.
"""
from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time

from PIL import Image
from x11_smoke import request_window_close


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--window-manager", type=Path, required=True)
    args = parser.parse_args()
    if not os.environ.get("DISPLAY") or os.environ["DISPLAY"] == ":0":
        parser.error("a private nonzero display is required")
    environment = os.environ.copy()
    environment.update(QT_ACCESSIBILITY="1", QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", NO_AT_BRIDGE="0", XDG_SESSION_TYPE="x11", GDK_SCALE="1", GDK_DPI_SCALE="1", QT_SCALE_FACTOR="1")
    environment.update(KWIN_COMPOSE="N", QT_XCB_GL_INTEGRATION="none")

    def xdo(*arguments: str) -> str:
        result = subprocess.run([str(args.xdotool), *arguments], env=environment, text=True, capture_output=True, check=False)
        return result.stdout.strip() if result.returncode == 0 else ""

    def wait_for(predicate, description: str, seconds: float = 15):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.025)
        raise RuntimeError(f"timed out waiting for {description}")

    with tempfile.TemporaryDirectory(prefix="entropy-wheel-smoke-") as temporary, tempfile.TemporaryFile(mode="w+") as log:
        fixture = Path(temporary) / "sample.png"
        Image.new("RGB", (64, 64), "#3157D5").save(fixture)
        original = hashlib.sha256(fixture.read_bytes()).digest()
        manager = subprocess.Popen(
            [str(args.window_manager)],
            env=environment, stdout=log, stderr=log, start_new_session=True,
        )
        app = None
        dolphin = None
        try:
            wait_for(
                lambda: "window id #" in subprocess.run(
                    ["/usr/bin/xprop", "-root", "_NET_SUPPORTING_WM_CHECK"],
                    env=environment, text=True, capture_output=True, check=False,
                ).stdout,
                "private window manager",
            )
            app = subprocess.Popen([str(args.binary)], env=environment, stdout=log, stderr=log, start_new_session=True)
            dolphin = subprocess.Popen(["/usr/bin/dolphin", "--new-window", temporary], env=environment, stdout=log, stderr=log, start_new_session=True)
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--class", "dolphin"), "Dolphin").splitlines()[0]
            xdo("windowmove", window, "0", "0")
            xdo("windowsize", window, "900", "700")
            xdo("windowfocus", "--sync", window)
            time.sleep(1)
            xdo("key", "Escape")
            xdo("key", "ctrl+a")
            xdo("mousemove", "400", "300")
            time.sleep(0.25)
            xdo("windowfocus", "--sync", window)
            assert not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "wheel was visible before a trigger"
            started = time.monotonic()
            xdo("keydown", "Shift_L")
            wheel = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "hold wheel", 5).splitlines()[0]
            hold_to_mapped_ms = (time.monotonic() - started) * 1000
            precreated = [wheel]
            geometry = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", wheel).splitlines() if "=" in line)
            assert abs(int(geometry["X"]) + int(geometry["WIDTH"]) / 2 - 400) <= 2, geometry
            assert abs(int(geometry["Y"]) + 62 + 160 - 300) <= 2, geometry
            focused = xdo("getwindowfocus", "getwindowname")
            assert "Dolphin" in focused, f"wheel stole focus: {focused}"
            # Native wedge zero starts at twelve o'clock. This point is inside
            # it for the supported PNG conversion wheel (at most ten wedges).
            xdo("mousemove", "420", "220")
            xdo("keyup", "Shift_L")
            output = wait_for(lambda: next(Path(temporary).glob("sample_converted_*"), None), "converted output", 30)
            wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "wheel hide", 5)
            with Image.open(output) as image:
                image.load()
                assert image.size == (64, 64), image.size
            assert hashlib.sha256(fixture.read_bytes()).digest() == original, "source was changed"
            print(f"PASS: Dolphin hold/release converted {output.suffix}, output decoded, source SHA-256 unchanged; press-to-map {hold_to_mapped_ms:.2f} ms (includes hold delay)")

            expected_files = set(Path(temporary).iterdir())
            for cancellation in (
                "short tap", "center release", "rapid motion to center",
                "multiple modifiers", "Escape", "window close",
            ):
                xdo("windowfocus", "--sync", window)
                # Escape also clears Dolphin's selection; start each case selected.
                xdo("key", "ctrl+a")
                xdo("mousemove", "400", "300")
                xdo("keydown", "Shift_L")
                if cancellation == "short tap":
                    time.sleep(0.04)
                else:
                    reopened = wait_for(
                        lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                        "reused hold wheel", 5,
                    ).splitlines()
                    assert reopened == precreated, "wheel surface was recreated"
                    if cancellation == "rapid motion to center":
                        for x, y in ((420, 220), (480, 300), (400, 380), (320, 300), (50, 50), (400, 300)):
                            xdo("mousemove", str(x), str(y))
                    if cancellation == "multiple modifiers":
                        xdo("mousemove", "420", "220")
                        xdo("keydown", "Control_L")
                        wait_for(
                            lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                            "multiple-modifier cancellation", 5,
                        )
                        xdo("keyup", "Control_L")
                    if cancellation == "Escape":
                        xdo("mousemove", "420", "220")
                        xdo("keydown", "Escape")
                        time.sleep(0.08)
                        xdo("keyup", "Escape")
                    if cancellation == "window close":
                        xdo("mousemove", "420", "220")
                        request_window_close(wheel)
                        wait_for(
                            lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                            "wheel close cancellation", 5,
                        )
                xdo("keyup", "Shift_L")
                wait_for(
                    lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                    f"{cancellation} hide", 5,
                )
                time.sleep(0.5)
                assert set(Path(temporary).iterdir()) == expected_files, f"{cancellation} created output"
                assert hashlib.sha256(fixture.read_bytes()).digest() == original, f"{cancellation} changed source"
                print(f"PASS: {cancellation} cancels without output or source changes; one wheel window reused")
        except Exception:
            log.seek(0)
            print(log.read())
            print("Focused window:", xdo("getwindowfocus", "getwindowname"))
            probe = subprocess.run(
                ["python3", str(Path(__file__).with_name("probe-atspi-dolphin.py")), "--json"],
                env=environment, text=True, capture_output=True, timeout=5, check=False,
            )
            print("Accessibility diagnostic:", probe.stdout, probe.stderr)
            raise
        finally:
            xdo("keyup", "Shift_L")
            for process in (dolphin, app, manager):
                if process is not None and process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=5)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
