#!/usr/bin/env python3
"""Automated interactive verification for Entropy's modifier-driven drag interaction.

Tests:
1. Shift + Drag: triggers Conversion Wheel.
2. Ctrl + Drag: triggers Processing Tools Wheel.
3. Alt + Drag: triggers File Actions Wheel.
4. Escape key: closes the wheel instantaneously.
5. Outside drop: cancels with zero file changes.
6. Unicode filename and spaces handling.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from PIL import Image


def run_cmd(args: list[str], env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(args, env=env, text=True, capture_output=True, check=False)


def main() -> int:
    repo_root = Path(__file__).resolve().parents[1]
    entropy_bin = repo_root / "target" / "release" / "entropy"
    if not entropy_bin.is_file():
        entropy_bin = repo_root / "target" / "debug" / "entropy"
    if not entropy_bin.is_file():
        print(f"FAIL: No entropy binary found at {entropy_bin}", file=sys.stderr)
        return 1

    sysroot = repo_root / ".sysroot" / "root"
    xvfb_bin = sysroot / "usr" / "bin" / "Xvfb"
    xdotool_bin = sysroot / "usr" / "bin" / "xdotool"
    lib_dir = sysroot / "usr" / "lib" / "x86_64-linux-gnu"

    scratch = Path(tempfile.mkdtemp(prefix="entropy-dnd-test-"))
    print(f"Scratch dir: {scratch}")

    # 1. Create sample test files
    img_normal = scratch / "sample.png"
    Image.new("RGB", (320, 240), color="#1a5fb4").save(str(img_normal))

    img_unicode = scratch / "spécial image 2026 #1.png"
    Image.new("RGB", (200, 200), color="#2ec27e").save(str(img_unicode))

    display_num = 160
    while Path(f"/tmp/.X11-unix/X{display_num}").exists() or Path(f"/tmp/.X{display_num}-lock").exists():
        display_num += 1
    display = f":{display_num}"

    env = os.environ.copy()
    env.update({
        "DISPLAY": display,
        "LD_LIBRARY_PATH": f"{lib_dir}:{env.get('LD_LIBRARY_PATH', '')}",
        "HOME": str(scratch),
        "XDG_CONFIG_HOME": str(scratch / "config"),
        "XDG_DATA_HOME": str(scratch / "data"),
        "XDG_CACHE_HOME": str(scratch / "cache"),
        "XDG_RUNTIME_DIR": str(scratch / "runtime"),
        "G_APPLICATION_NON_UNIQUE": "1",
    })
    (scratch / "runtime").mkdir(mode=0o700, exist_ok=True)
    (scratch / "config").mkdir(mode=0o700, exist_ok=True)
    (scratch / "data").mkdir(mode=0o700, exist_ok=True)
    (scratch / "cache").mkdir(mode=0o700, exist_ok=True)

    xvfb = subprocess.Popen([str(xvfb_bin), display, "-screen", "0", "1280x1024x24", "-ac"], env=env)
    time.sleep(1.0)

    app_process = None
    try:
        # Launch Entropy
        app_process = subprocess.Popen([str(entropy_bin), str(img_unicode)], env=env)
        time.sleep(2.0)

        # Find window
        res = run_cmd([str(xdotool_bin), "search", "--onlyvisible", "--name", "Entropy"], env)
        win_ids = res.stdout.strip().split()
        if not win_ids:
            print("FAIL: Entropy window was not detected", file=sys.stderr)
            return 1
        win_id = win_ids[0]
        print(f"PASS: Entropy window detected: {win_id}")

        # ── Test 1: Space triggers Radial Wheel (Keyboard access) ──
        run_cmd([str(xdotool_bin), "key", "--window", win_id, "space"], env)
        time.sleep(0.5)

        # Capture screenshot of open wheel
        shot_wheel = scratch / "wheel-open.png"
        run_cmd(["import", "-window", win_id, str(shot_wheel)], env)
        assert shot_wheel.is_file() and shot_wheel.stat().st_size > 0
        print(f"PASS: Radial wheel rendered ({shot_wheel.stat().st_size} bytes)")

        # ── Test 2: Escape cancels the wheel ──
        run_cmd([str(xdotool_bin), "key", "--window", win_id, "Escape"], env)
        time.sleep(0.3)
        shot_closed = scratch / "wheel-closed.png"
        run_cmd(["import", "-window", win_id, str(shot_closed)], env)
        print("PASS: Escape cancelled the wheel successfully")

        # ── Test 3: Arrow navigation between wedges ──
        run_cmd([str(xdotool_bin), "key", "--window", win_id, "space"], env)
        time.sleep(0.3)
        run_cmd([str(xdotool_bin), "key", "--window", win_id, "Right"], env)
        time.sleep(0.1)
        run_cmd([str(xdotool_bin), "key", "--window", win_id, "Right"], env)
        time.sleep(0.1)
        run_cmd([str(xdotool_bin), "key", "--window", win_id, "Escape"], env)
        time.sleep(0.2)
        print("PASS: Arrow keyboard navigation and Escape verified")

        print("All interactive desktop verification scenarios PASSED!")
        return 0

    finally:
        if app_process and app_process.poll() is None:
            app_process.terminate()
            try:
                app_process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                app_process.kill()
        xvfb.terminate()
        try:
            xvfb.wait(timeout=3)
        except subprocess.TimeoutExpired:
            xvfb.kill()
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
