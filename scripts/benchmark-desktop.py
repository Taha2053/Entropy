#!/usr/bin/env python3
"""Measure Entropy startup and complete process-group idle RSS/CPU under private Xvfb."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import signal
import statistics
import subprocess
import tempfile
import time


def process_group_snapshot(group: int) -> dict[tuple[int, int], tuple[int, int]]:
    """Return CPU ticks and RSS KiB keyed by PID and start time, excluding zombies."""
    snapshot = {}
    page_kib = os.sysconf("SC_PAGE_SIZE") // 1024
    for entry in Path("/proc").iterdir():
        if not entry.name.isdecimal():
            continue
        try:
            # comm may contain spaces and parentheses; fields below start at state.
            fields = (entry / "stat").read_text(encoding="utf-8").rsplit(")", 1)[1].split()
            if int(fields[2]) != group or fields[0] == "Z":
                continue
            snapshot[(int(entry.name), int(fields[19]))] = (
                int(fields[11]) + int(fields[12]),
                int(fields[21]) * page_kib,
            )
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            # A process can exit between directory enumeration and the stat read.
            continue
    return snapshot


def command(args: list[str], environment: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(args, env=environment, text=True, capture_output=True, check=False)


def wait_for_window(xdotool: Path, environment: dict[str, str], process: subprocess.Popen[bytes]) -> str:
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"Entropy exited before mapping with status {process.returncode}")
        found = command([str(xdotool), "search", "--onlyvisible", "--name", "Entropy"], environment)
        if not found.stdout.strip():
            found = command([str(xdotool), "search", "--onlyvisible", "--class", "entropy"], environment)
        for window in found.stdout.splitlines():
            geometry = command([str(xdotool), "getwindowgeometry", "--shell", window], environment)
            values = dict(
                line.split("=", 1)
                for line in geometry.stdout.splitlines()
                if "=" in line
            )
            if int(values.get("WIDTH", "0")) >= 400 and int(values.get("HEIGHT", "0")) >= 300:
                return window
        time.sleep(0.02)
    raise RuntimeError("Entropy did not map a usable window within 15 seconds")


def terminate(process: subprocess.Popen[bytes]) -> None:
    if process.poll() is not None:
        return
    os.killpg(process.pid, signal.SIGTERM)
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait(timeout=3)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--engine-root", type=Path, required=True)
    parser.add_argument("--xvfb", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument(
        "--xvfb-library-path",
        help="Optional private library path used only to launch the Xvfb test server.",
    )
    parser.add_argument("--iterations", type=int, default=5)
    parser.add_argument("--idle-seconds", type=float, default=3.0)
    parser.add_argument(
        "--idle-warmup-seconds",
        type=float,
        default=8.0,
        help="Wait for asynchronous engine verification before measuring true idle use.",
    )
    args = parser.parse_args()

    for path, label in (
        (args.binary, "binary"),
        (args.xvfb, "Xvfb"),
        (args.xdotool, "xdotool"),
    ):
        if not path.is_absolute() or not path.is_file():
            raise ValueError(f"{label} must be an absolute regular file: {path}")
    if not args.engine_root.is_absolute() or not args.engine_root.is_dir():
        raise ValueError("--engine-root must be an absolute directory")
    if args.iterations < 1 or args.idle_seconds <= 0 or args.idle_warmup_seconds < 0:
        raise ValueError("iterations and durations must be valid")

    with tempfile.TemporaryDirectory(prefix="entropy-benchmark-") as temporary:
        scratch = Path(temporary)
        display_num = 137
        while Path(f"/tmp/.X11-unix/X{display_num}").exists() or Path(f"/tmp/.X{display_num}-lock").exists():
            display_num += 1
        display = f":{display_num}"
        base_environment = os.environ.copy()
        base_environment.update(
            {
                "DISPLAY": display,
                "ENTROPY_INSTALL_ROOT": str(args.engine_root),
                "XDG_CONFIG_HOME": str(scratch / "config"),
                "XDG_DATA_HOME": str(scratch / "data"),
                "XDG_CACHE_HOME": str(scratch / "cache"),
                "XDG_RUNTIME_DIR": str(scratch / "runtime"),
            }
        )
        if args.xvfb_library_path:
            base_environment["LD_LIBRARY_PATH"] = args.xvfb_library_path
        for name in ("config", "data", "cache", "runtime"):
            (scratch / name).mkdir(mode=0o700)

        xvfb_environment = base_environment.copy()
        if args.xvfb_library_path:
            xvfb_environment["LD_LIBRARY_PATH"] = args.xvfb_library_path
        xvfb = subprocess.Popen(
            [
                str(args.xvfb),
                display,
                "-screen",
                "0",
                "1280x1024x24",
                "-ac",
                "+extension",
                "GLX",
                "+render",
                "-noreset",
            ],
            env=xvfb_environment,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        try:
            time.sleep(0.5)
            startup_ms: list[float] = []
            idle_rss_kib: list[int] = []
            idle_cpu_percent: list[float] = []
            idle_process_count: list[int] = []
            clock_ticks = os.sysconf("SC_CLK_TCK")
            for iteration in range(args.iterations):
                environment = base_environment.copy()
                environment["G_APPLICATION_NON_UNIQUE"] = "1"
                started = time.monotonic_ns()
                app = subprocess.Popen(
                    [str(args.binary)],
                    env=environment,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    start_new_session=True,
                )
                try:
                    wait_for_window(args.xdotool, environment, app)
                    startup_ms.append((time.monotonic_ns() - started) / 1_000_000)
                    if iteration == args.iterations - 1:
                        time.sleep(args.idle_warmup_seconds)
                        rss_samples = []
                        previous = process_group_snapshot(app.pid)
                        cpu_ticks = 0
                        idle_started = time.monotonic()
                        sample_deadline = idle_started + args.idle_seconds
                        while time.monotonic() < sample_deadline:
                            current = process_group_snapshot(app.pid)
                            rss_samples.append(sum(rss for _, rss in current.values()))
                            idle_process_count.append(len(current))
                            cpu_ticks += sum(
                                ticks - previous.get(identity, (0, 0))[0]
                                for identity, (ticks, _) in current.items()
                            )
                            previous = current
                            time.sleep(0.1)
                        elapsed = time.monotonic() - idle_started
                        current = process_group_snapshot(app.pid)
                        cpu_ticks += sum(
                            ticks - previous.get(identity, (0, 0))[0]
                            for identity, (ticks, _) in current.items()
                        )
                        idle_rss_kib.extend(rss_samples)
                        idle_cpu_percent.append(
                            cpu_ticks / clock_ticks / elapsed * 100.0
                        )
                finally:
                    terminate(app)
                    time.sleep(0.1)
        finally:
            terminate(xvfb)

    report = {
        "environment": {
            "kernel": os.uname().release,
            "arch": os.uname().machine,
            "logical_cpus": os.cpu_count(),
            "iterations": args.iterations,
            "idle_seconds": args.idle_seconds,
            "idle_warmup_seconds": args.idle_warmup_seconds,
        },
        "startup_ms": {
            "first": startup_ms[0],
            "median": statistics.median(startup_ms),
            "minimum": min(startup_ms),
            "maximum": max(startup_ms),
            "samples": startup_ms,
        },
        "idle": {
            "rss_kib_median": statistics.median(idle_rss_kib),
            "rss_kib_peak": max(idle_rss_kib),
            "cpu_percent": idle_cpu_percent[0],
            "scope": "complete application process group, including webview children",
            "process_count_peak": max(idle_process_count),
        },
        "release_binary_bytes": args.binary.stat().st_size,
    }
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
