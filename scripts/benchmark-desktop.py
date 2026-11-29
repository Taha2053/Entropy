#!/usr/bin/env python3
"""Measure native startup and sampled process-tree idle RSS/PSS/CPU on an isolated X11 session."""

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
import sys


def process_group_snapshot(
    group: int, known: set[tuple[int, int]] | None = None,
) -> dict[tuple[int, int], tuple[int, int]]:
    """Include the group, descendants that call setsid, and previously seen identities."""
    rows = {}
    page_kib = os.sysconf("SC_PAGE_SIZE") // 1024
    for entry in Path("/proc").iterdir():
        if not entry.name.isdecimal():
            continue
        try:
            fields = (entry / "stat").read_text(encoding="utf-8").rsplit(")", 1)[1].split()
            if fields[0] == "Z":
                continue
            pid = int(entry.name)
            rows[pid] = (
                int(fields[1]), int(fields[2]), int(fields[19]),
                int(fields[11]) + int(fields[12]), int(fields[21]) * page_kib,
            )
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
    retained = known if known is not None else set()
    selected = {
        pid for pid, (_, pgrp, started, _, _) in rows.items()
        if pid == group or pgrp == group or (pid, started) in retained
    }
    while True:
        descendants = {pid for pid, (parent, _, _, _, _) in rows.items() if parent in selected}
        if descendants <= selected:
            break
        selected.update(descendants)
    snapshot = {
        (pid, rows[pid][2]): (rows[pid][3], rows[pid][4]) for pid in selected
    }
    retained.update(snapshot)
    return snapshot


def process_tree_pss_kib(snapshot: dict[tuple[int, int], tuple[int, int]]) -> int | None:
    """Return complete proportional memory, never a partial sum or reused PID's memory."""
    if not snapshot:
        return None
    total = 0
    for pid, started in snapshot:
        try:
            with Path(f"/proc/{pid}/smaps_rollup").open("rb") as rollup:
                payload = rollup.read(65537)
            if len(payload) > 65536:
                return None
            rows = [line.split() for line in payload.splitlines() if line.startswith(b"Pss:")]
            if len(rows) != 1:
                return None
            fields = rows[0]
            if len(fields) != 3 or fields[2] != b"kB" or not fields[1].isdigit():
                return None
            with Path(f"/proc/{pid}/stat").open("rb") as status:
                identity = status.read(4097)
            if len(identity) > 4096:
                return None
            status_fields = identity.rsplit(b")", 1)[1].split()
            if status_fields[0] in (b"Z", b"X") or int(status_fields[19]) != started:
                return None
            total += int(fields[1])
        except (OSError, ValueError, IndexError):
            return None
    return total


def command(args: list[str], environment: dict[str, str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(args, env=environment, text=True, capture_output=True, check=False)


def wait_for_window(
    xdotool: Path, environment: dict[str, str], process: subprocess.Popen[bytes], known,
) -> str:
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        process_group_snapshot(process.pid, known)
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


def wait_for_tray(process: subprocess.Popen[bytes], bus, watcher, known) -> tuple[str, str]:
    import dbus
    from gi.repository import GLib

    context = GLib.MainContext.default()
    daemon = dbus.Interface(
        bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus"),
        "org.freedesktop.DBus",
    )

    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        process_group_snapshot(process.pid, known)
        if process.poll() is not None:
            raise RuntimeError(f"Entropy exited before tray startup: {process.returncode}")
        while context.pending():
            context.iteration(False)
        for name, path in watcher.items:
            try:
                if daemon.GetConnectionUnixProcessID(name) != process.pid:
                    continue
                properties = dbus.Interface(
                    bus.get_object(name, path),
                    "org.freedesktop.DBus.Properties",
                )
                return str(name), str(properties.Get("org.kde.StatusNotifierItem", "Menu"))
            except dbus.DBusException:
                continue
        time.sleep(0.02)
    raise RuntimeError("Entropy did not export its native tray within 15 seconds")


def open_settings_from_tray(bus, service: str, path: str) -> None:
    import dbus

    menu = dbus.Interface(bus.get_object(service, path), "com.canonical.dbusmenu")
    _, layout = menu.GetLayout(0, -1, [])
    pending = [layout]
    while pending:
        item, properties, children = pending.pop()
        if str(properties.get("label", "")) == "Open Entropy":
            menu.Event(item, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
            return
        pending.extend(children)
    raise RuntimeError("The native tray has no Open Entropy action")


def terminate(
    process: subprocess.Popen[bytes], known: set[tuple[int, int]] | None = None,
) -> None:
    running = process.poll() is None
    members = process_group_snapshot(process.pid if running else -1, known)
    if running:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=3)
    # WebKit sandbox children can leave the original group. Signal only identities
    # observed in our own tree, never a reused PID or another desktop's processes.
    for identity in members:
        pid, _ = identity
        current = process_group_snapshot(process.pid, {identity})
        if identity in current:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--engine-root", type=Path, required=True)
    parser.add_argument("--xvfb", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--frontend", choices=("gtk", "tauri"), default="gtk")
    parser.add_argument("--surface", choices=("settings", "daemon"), default="settings")
    parser.add_argument(
        "--xvfb-library-path",
        help="Optional private library path for the benchmark processes.",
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

    if os.environ.get("_ENTROPY_BENCHMARK_PRIVATE") != "1":
        environment = os.environ.copy()
        environment["_ENTROPY_BENCHMARK_PRIVATE"] = "1"
        if args.xvfb_library_path:
            environment["LD_LIBRARY_PATH"] = args.xvfb_library_path
        wrapper = Path(__file__).with_name("with-private-display.py").resolve()
        with tempfile.TemporaryDirectory(prefix="entropy-benchmark-report-") as temporary:
            report_path = Path(temporary) / "report.json"
            environment["_ENTROPY_BENCHMARK_REPORT"] = str(report_path)
            subprocess.run(
                [
                    sys.executable, str(wrapper), "--xvfb", str(args.xvfb), "--",
                    sys.executable, str(Path(__file__).resolve()), *sys.argv[1:],
                ],
                env=environment, stdout=sys.stderr, check=True,
            )
            print(json.dumps(json.loads(report_path.read_text()), indent=2, sort_keys=True))
        return 0
    display = os.environ.get("DISPLAY", "")
    if not display.startswith(":") or int(display[1:].split(".")[0]) == 0:
        raise RuntimeError("The benchmark requires a private, nonzero X11 display")
    if not os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
        raise RuntimeError("The benchmark requires its isolated session bus")
    import dbus
    from dbus.mainloop.glib import DBusGMainLoop
    from gi.repository import GLib
    from status_notifier_smoke import StatusNotifierWatcher

    DBusGMainLoop(set_as_default=True)

    with tempfile.TemporaryDirectory(prefix="entropy-benchmark-") as temporary:
        scratch = Path(temporary)
        base_environment = os.environ.copy()
        base_environment["ENTROPY_INSTALL_ROOT"] = str(args.engine_root)
        for name, variable in (
            ("config", "XDG_CONFIG_HOME"), ("data", "XDG_DATA_HOME"),
            ("cache", "XDG_CACHE_HOME"), ("runtime", "XDG_RUNTIME_DIR"),
        ):
            (scratch / name).mkdir(mode=0o700)
            base_environment[variable] = str(scratch / name)
        bus = dbus.SessionBus()
        watcher = StatusNotifierWatcher(bus)
        context = GLib.MainContext.default()
        try:
            startup_ms: list[float] = []
            idle_rss_kib: list[int] = []
            idle_pss_kib: list[int] = []
            idle_cpu_percent: list[float] = []
            idle_process_count: list[int] = []
            idle_process_names: list[str] = []
            clock_ticks = os.sysconf("SC_CLK_TCK")
            for iteration in range(args.iterations):
                environment = base_environment.copy()
                environment["G_APPLICATION_NON_UNIQUE"] = "1"
                known: set[tuple[int, int]] = set()
                arguments = [str(args.binary)]
                if args.frontend == "tauri" or args.surface == "daemon":
                    arguments.append("--daemon")
                elif args.frontend == "gtk":
                    arguments.append("--settings")
                started = time.monotonic_ns()
                app = subprocess.Popen(
                    arguments,
                    env=environment,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    start_new_session=True,
                )
                try:
                    if args.frontend == "tauri" or args.surface == "daemon":
                        service, path = wait_for_tray(app, bus, watcher, known)
                        if args.surface == "settings":
                            open_settings_from_tray(bus, service, path)
                    if args.surface == "settings":
                        wait_for_window(args.xdotool, environment, app, known)
                    startup_ms.append((time.monotonic_ns() - started) / 1_000_000)
                    if iteration == args.iterations - 1:
                        warmup_deadline = time.monotonic() + args.idle_warmup_seconds
                        while time.monotonic() < warmup_deadline:
                            if app.poll() is not None:
                                raise RuntimeError("Entropy exited during warmup")
                            while context.pending():
                                context.iteration(False)
                            process_group_snapshot(app.pid, known)
                            time.sleep(min(0.1, max(0.0, warmup_deadline - time.monotonic())))
                        rss_samples = []
                        previous = process_group_snapshot(app.pid, known)
                        cpu_ticks = 0
                        idle_started = time.monotonic()
                        sample_deadline = idle_started + args.idle_seconds
                        while time.monotonic() < sample_deadline:
                            if app.poll() is not None:
                                raise RuntimeError("Entropy exited during idle sampling")
                            while context.pending():
                                context.iteration(False)
                            current = process_group_snapshot(app.pid, known)
                            rss_samples.append(sum(rss for _, rss in current.values()))
                            pss = process_tree_pss_kib(current)
                            if pss is not None:
                                idle_pss_kib.append(pss)
                            idle_process_count.append(len(current))
                            cpu_ticks += sum(
                                ticks - previous.get(identity, (0, 0))[0]
                                for identity, (ticks, _) in current.items()
                            )
                            previous = current
                            time.sleep(0.1)
                        elapsed = time.monotonic() - idle_started
                        current = process_group_snapshot(app.pid, known)
                        cpu_ticks += sum(
                            ticks - previous.get(identity, (0, 0))[0]
                            for identity, (ticks, _) in current.items()
                        )
                        idle_rss_kib.extend(rss_samples)
                        idle_cpu_percent.append(
                            cpu_ticks / clock_ticks / elapsed * 100.0
                        )
                        for pid, _ in current:
                            try:
                                with Path(f"/proc/{pid}/cmdline").open("rb") as command_line:
                                    executable = command_line.read(4096).split(b"\0", 1)[0]
                                idle_process_names.append(Path(os.fsdecode(executable)).name)
                            except (FileNotFoundError, ProcessLookupError, PermissionError):
                                idle_process_names.append("(exited before name read)")
                finally:
                    terminate(app, known)
                    time.sleep(0.1)
        finally:
            bus.close()

    report = {
        "environment": {
            "kernel": os.uname().release,
            "arch": os.uname().machine,
            "logical_cpus": os.cpu_count(),
            "iterations": args.iterations,
            "idle_seconds": args.idle_seconds,
            "idle_warmup_seconds": args.idle_warmup_seconds,
            "frontend": args.frontend,
            "surface": args.surface,
            "startup_milestone": "native settings window mapped" if args.surface == "settings" else "native tray exported",
            "tauri_settings_opened_via_tray": args.frontend == "tauri" and args.surface == "settings",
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
            "pss_kib_median": statistics.median(idle_pss_kib)
            if idle_pss_kib and len(idle_pss_kib) == len(idle_rss_kib) else None,
            "pss_kib_peak": max(idle_pss_kib)
            if idle_pss_kib and len(idle_pss_kib) == len(idle_rss_kib) else None,
            "pss_samples_complete": len(idle_pss_kib),
            "pss_samples_total": len(idle_rss_kib),
            "pss_scope": "proportional shared pages; totals are null if any sampled identity is unreadable, malformed, exited or reused",
            "cpu_percent": idle_cpu_percent[0],
            "scope": "sampled application group, descendants and retained PID/start identities; shared RSS counted per process",
            "process_count_peak": max(idle_process_count),
            "process_names": sorted(idle_process_names),
        },
        "binary_bytes": args.binary.stat().st_size,
    }
    serialized = json.dumps(report, indent=2, sort_keys=True)
    report_path = os.environ.get("_ENTROPY_BENCHMARK_REPORT")
    if report_path:
        with Path(report_path).open("x", encoding="utf-8") as output:
            output.write(serialized + "\n")
    else:
        print(serialized)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
