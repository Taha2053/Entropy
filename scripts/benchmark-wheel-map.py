#!/usr/bin/env python3
"""Compare real GTK/Tauri hold-to-native-map observations on a private X11 display.

No captures, paint/FPS claims or internal gesture instrumentation. The reported
post-hold value is a conservative observation bound, not exact threshold timing.
Run under with-private-display.py with a private bundled ENTROPY_INSTALL_ROOT.

When a daemon never maps its wheel, a bounded read-only diagnostic is printed to
stderr (daemon liveness/threads, whitelisted environment, effective settings,
X active window versus Dolphin, filtered daemon log lines and the raw AT-SPI
role/null-child shape a Rust zbus resolver sees). It never sends input or alters
application state, and no missing measurement is replaced by another one.

Static source finding (bd29bbc7 versus 254a0b31): the X11 poll, state machine and
daemon loop are identical; the only trigger-pipeline difference is the AT-SPI
resolver, which the shared crate changed to skip /org/a11y/atspi/null children and
accept Qt's "splitter" role name. A baseline that cannot resolve Dolphin's
selection never reaches ShowOverlay, so no titled wheel window can exist.
"""
from __future__ import annotations

import argparse
import ctypes as C
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import select
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib
from status_notifier_smoke import StatusNotifierWatcher

import dbus
from PIL import Image


class MapEvent(C.Structure):
    _fields_ = [("type", C.c_int), ("serial", C.c_ulong), ("send_event", C.c_int),
                ("display", C.c_void_p), ("event", C.c_ulong), ("window", C.c_ulong),
                ("override_redirect", C.c_int)]


class Event(C.Union):
    _fields_ = [("type", C.c_int), ("mapped", MapEvent), ("pad", C.c_long * 24)]


class MapObserver:
    """Observe root/frame maps, then resolve bounded client descendants by PID/title."""

    def __init__(self):
        self.x = C.CDLL("libX11.so.6")
        signatures = {
            "XOpenDisplay": (C.c_void_p, [C.c_char_p]),
            "XDefaultRootWindow": (C.c_ulong, [C.c_void_p]),
            "XConnectionNumber": (C.c_int, [C.c_void_p]),
            "XSelectInput": (C.c_int, [C.c_void_p, C.c_ulong, C.c_long]),
            "XPending": (C.c_int, [C.c_void_p]),
            "XNextEvent": (C.c_int, [C.c_void_p, C.POINTER(Event)]),
            "XInternAtom": (C.c_ulong, [C.c_void_p, C.c_char_p, C.c_int]),
            "XGetWindowProperty": (C.c_int, [C.c_void_p, C.c_ulong, C.c_ulong,
                C.c_long, C.c_long, C.c_int, C.c_ulong, C.POINTER(C.c_ulong),
                C.POINTER(C.c_int), C.POINTER(C.c_ulong), C.POINTER(C.c_ulong),
                C.POINTER(C.POINTER(C.c_ubyte))]),
            "XQueryTree": (C.c_int, [C.c_void_p, C.c_ulong, C.POINTER(C.c_ulong),
                C.POINTER(C.c_ulong), C.POINTER(C.POINTER(C.c_ulong)), C.POINTER(C.c_uint)]),
            "XFree": (C.c_int, [C.c_void_p]),
            "XSync": (C.c_int, [C.c_void_p, C.c_int]),
            "XCloseDisplay": (C.c_int, [C.c_void_p]),
        }
        for name, (result, arguments) in signatures.items():
            function = getattr(self.x, name)
            function.restype, function.argtypes = result, arguments
        # Windows may disappear between a map event and a property read. Xlib's
        # default BadWindow handler exits the process; retain all other errors.
        self.errors = []
        self.handler_type = C.CFUNCTYPE(C.c_int, C.c_void_p, C.c_void_p)
        def error_handler(_display, error):
            # XErrorEvent: type, display, resourceid, serial, error_code ...
            class Error(C.Structure):
                _fields_ = [("type", C.c_int), ("display", C.c_void_p),
                            ("resourceid", C.c_ulong), ("serial", C.c_ulong),
                            ("code", C.c_ubyte)]
            code = C.cast(error, C.POINTER(Error)).contents.code
            if code != 3:
                self.errors.append(int(code))
            return 0
        self.handler = self.handler_type(error_handler)
        self.x.XSetErrorHandler.argtypes = [C.c_void_p]
        self.x.XSetErrorHandler.restype = C.c_void_p
        self.previous_handler = self.x.XSetErrorHandler(C.cast(self.handler, C.c_void_p))
        self.display = self.x.XOpenDisplay(None)
        if not self.display:
            raise RuntimeError("cannot connect native map observer")
        self.fd = self.x.XConnectionNumber(self.display)
        self.pid_atom = self.x.XInternAtom(self.display, b"_NET_WM_PID", 0)
        self.name_atom = self.x.XInternAtom(self.display, b"_NET_WM_NAME", 0)
        self.leader_atom = self.x.XInternAtom(self.display, b"WM_CLIENT_LEADER", 0)
        root = self.x.XDefaultRootWindow(self.display)
        self.x.XSelectInput(self.display, root, 1 << 19)  # SubstructureNotifyMask
        self.x.XSync(self.display, 0)

    def close(self):
        self.x.XCloseDisplay(self.display)
        self.x.XSetErrorHandler(self.previous_handler)

    def property(self, window, atom, format):
        actual, count, remaining = C.c_ulong(), C.c_ulong(), C.c_ulong()
        bits, data = C.c_int(), C.POINTER(C.c_ubyte)()
        status = self.x.XGetWindowProperty(self.display, window, atom, 0, 128, 0, 0,
            C.byref(actual), C.byref(bits), C.byref(count), C.byref(remaining), C.byref(data))
        try:
            if status or bits.value != format or remaining.value or count.value > 512 or not data:
                return None
            if format == 32:
                return C.cast(data, C.POINTER(C.c_ulong))[0] if count.value == 1 else None
            return C.string_at(data, count.value)
        finally:
            if data:
                self.x.XFree(data)

    def client(self, root, pid, title):
        pending, visited = [(root, 0)], 0
        while pending and visited < 128:
            window, depth = pending.pop()
            visited += 1
            owner = self.property(window, self.pid_atom, 32)
            if owner is None:
                leader = self.property(window, self.leader_atom, 32)
                owner = self.property(leader, self.pid_atom, 32) if leader else None
            if owner == pid and self.property(window, self.name_atom, 8) == title.encode():
                return window
            if depth == 4:
                continue
            root_return, parent = C.c_ulong(), C.c_ulong()
            children, count = C.POINTER(C.c_ulong)(), C.c_uint()
            ok = self.x.XQueryTree(self.display, window, C.byref(root_return), C.byref(parent), C.byref(children), C.byref(count))
            try:
                if ok and count.value <= 128:
                    pending.extend((children[index], depth + 1) for index in range(count.value))
            finally:
                if children:
                    self.x.XFree(children)
        return None

    def discard(self):
        self.x.XSync(self.display, 0)
        event = Event()
        while self.x.XPending(self.display):
            self.x.XNextEvent(self.display, C.byref(event))

    def wait(self, pid, title, xdo, process):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError("Entropy exited before wheel mapping")
            while self.x.XPending(self.display):
                event = Event()
                self.x.XNextEvent(self.display, C.byref(event))
                if event.type == 19:  # MapNotify; managed clients are inside WM frames.
                    client = self.client(event.mapped.window, pid, title)
                    if client and str(client) in xdo("search", "--onlyvisible", "--name", f"^{re.escape(title)}$").splitlines():
                        # Includes bounded descendant/property and viewability checks.
                        observed = time.monotonic_ns()
                        if self.errors:
                            raise RuntimeError(f"native observer X errors: {self.errors}")
                        return client, observed
            select.select([self.fd], [], [], min(.05, max(0, deadline - time.monotonic())))
        windows = list(dict.fromkeys(xdo("search", "--pid", pid).splitlines() + xdo("search", "--name", f"^{re.escape(title)}$").splitlines()))[:16]
        details = [(window, xdo("getwindowname", window), xdo("getwindowgeometry", "--shell", window))
                   for window in windows]
        raise RuntimeError(f"no viewable {title!r} map event within five seconds; native windows={details}; X errors={self.errors}")


DIAGNOSTIC_ENVIRONMENT = ("XDG_SESSION_TYPE", "GDK_BACKEND", "GDK_SCALE", "GDK_DPI_SCALE", "DISPLAY", "QT_ACCESSIBILITY", "XDG_CONFIG_HOME")
DIAGNOSTIC_PRESENCE = ("WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS")
DIAGNOSTIC_LOG_PATTERN = re.compile(r"^\[(daemon|drag|extract_buttons)\]|sp_count=|selection resolution|resolver|accessib|StatusNotifier|panic|thread '|Gtk-|GLib-|Adwaita-", re.IGNORECASE)
ATSPI_NULL_PATH = "/org/a11y/atspi/null"


def diagnostic_environment(pid):
    """Whitelisted values and presence-only flags from the daemon's own environment."""
    try:
        items = (Path(f"/proc/{pid}/environ").read_bytes()[:1 << 20]).split(b"\0")
    except OSError as error:
        return {"unavailable": str(error)}
    values = {}
    for item in items:
        key, _, value = item.decode("utf-8", "replace").partition("=")
        if key in DIAGNOSTIC_ENVIRONMENT:
            values[key] = value[:120]
        elif key in DIAGNOSTIC_PRESENCE:
            values[key] = "set" if value else "empty"
    return {key: values.get(key) for key in (*DIAGNOSTIC_ENVIRONMENT, *DIAGNOSTIC_PRESENCE)}


def diagnostic_threads(pid):
    """Thread names with cumulative CPU ticks; the trigger thread is `entropy-desktop`."""
    threads = []
    try:
        for task in sorted(Path(f"/proc/{pid}/task").iterdir(), key=lambda item: int(item.name))[:128]:
            comm = (task / "comm").read_text().strip()
            fields = (task / "stat").read_text().rpartition(")")[2].split()
            threads.append({"comm": comm, "cpu_ticks": int(fields[11]) + int(fields[12])})
    except (OSError, ValueError, IndexError) as error:
        threads.append({"unavailable": str(error)})
    return threads


def diagnostic_log(log, offset):
    """Only daemon-tagged/runtime-error lines written since this daemon launched."""
    try:
        with open(log.fileno(), "rb", closefd=False) as reader:
            reader.seek(offset)
            text = reader.read(1 << 20).decode("utf-8", "replace")
    except OSError as error:
        return [f"unavailable: {error}"]
    lines = [line[:300] for line in text.splitlines() if DIAGNOSTIC_LOG_PATTERN.search(line)]
    return lines[-40:]


def diagnostic_atspi(session_bus, dolphin_pid, node_limit=512, seconds=4.0):
    """Raw AT-SPI shape (zbus-style GetRoleName/GetChildren) below the Dolphin application."""
    started = time.monotonic()
    summary = {"nodes": 0, "roles": {}, "null_children": 0, "empty_bus_children": 0, "calls": 0, "max_call_ms": 0.0,
               "dolphin_applications": [], "frames": [], "errors": []}

    def fail(error):
        if len(summary["errors"]) < 5:
            summary["errors"].append(f"{type(error).__name__}: {error}"[:160])

    try:
        address = str(dbus.Interface(session_bus.get_object("org.a11y.Bus", "/org/a11y/bus"), "org.a11y.Bus").GetAddress())
        connection = dbus.bus.BusConnection(address)
    except Exception as error:
        fail(error)
        return summary

    def accessible(bus_name, path, method, *arguments):
        begun = time.monotonic()
        try:
            proxy = connection.get_object(bus_name or "org.a11y.atspi.Registry", str(path), introspect=False)
            return getattr(dbus.Interface(proxy, "org.a11y.atspi.Accessible"), method)(*arguments, timeout=.5)
        finally:
            summary["calls"] += 1
            summary["max_call_ms"] = max(summary["max_call_ms"], round((time.monotonic() - begun) * 1000, 2))

    def name(bus_name, path):
        proxy = connection.get_object(bus_name or "org.a11y.atspi.Registry", str(path), introspect=False)
        return str(dbus.Interface(proxy, "org.freedesktop.DBus.Properties").Get("org.a11y.atspi.Accessible", "Name", timeout=.5))

    try:
        application = None
        daemon = dbus.Interface(connection.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus", introspect=False), "org.freedesktop.DBus")
        for bus_name, path in accessible("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root", "GetChildren")[:256]:
            try:
                label = name(bus_name, path)
                if "dolphin" not in label.lower():
                    continue
                pid = int(daemon.GetConnectionUnixProcessID(str(bus_name), timeout=.5))
                summary["dolphin_applications"].append({"name": label[:80], "pid": pid, "matches_probe_dolphin": pid == dolphin_pid})
                if pid == dolphin_pid:
                    application = (str(bus_name), str(path))
            except Exception as error:
                fail(error)
        if application is None:
            return summary
        pending = [(*application, 0)]
        while pending and summary["nodes"] < node_limit and time.monotonic() - started < seconds:
            bus_name, path, depth = pending.pop(0)
            summary["nodes"] += 1
            try:
                role = str(accessible(bus_name, path, "GetRoleName"))
                summary["roles"][role] = summary["roles"].get(role, 0) + 1
                if role.lower() == "frame":
                    states = [int(word) for word in accessible(bus_name, path, "GetState")]
                    summary["frames"].append({"active": bool(states and states[0] & (1 << 1)), "focused": bool(states and states[0] & (1 << 12))})
                if depth == 8:
                    continue
                for child_bus, child_path in accessible(bus_name, path, "GetChildren")[:256]:
                    if str(child_path) == ATSPI_NULL_PATH:
                        summary["null_children"] += 1
                    else:
                        summary["empty_bus_children"] += not child_bus
                        pending.append((str(child_bus) or bus_name, str(child_path), depth + 1))
            except Exception as error:
                fail(error)
    except Exception as error:
        fail(error)
    finally:
        summary["roles"] = dict(sorted(summary["roles"].items(), key=lambda item: -item[1])[:25])
        summary["elapsed_ms"] = round((time.monotonic() - started) * 1000, 1)
        summary["has_split_pane_role"] = any(role.lower() == "split pane" for role in summary["roles"])
        summary["has_splitter_role"] = any(role.lower() == "splitter" for role in summary["roles"])
        connection.close()
    return summary


def baseline_diagnostic(frontend, title, app, dolphin, log, log_offset, settings_path, session_bus, xdo):
    active = xdo("getactivewindow")
    return {
        "frontend": frontend, "expected_title": title, "daemon_alive": app.poll() is None, "daemon_pid": app.pid,
        "environment": diagnostic_environment(app.pid), "threads": diagnostic_threads(app.pid),
        "settings_path": str(settings_path), "settings_text": settings_path.read_text()[:400] if settings_path.is_file() else None,
        "active_window": {"id": active, "class": xdo("getwindowclassname", active) if active else "", "pid": xdo("getwindowpid", active) if active else "",
                          "name": xdo("getwindowname", active)[:80] if active else ""},
        "dolphin_pid": dolphin.pid, "dolphin_windows": xdo("search", "--onlyvisible", "--class", "dolphin").splitlines()[:8],
        "mouse": xdo("getmouselocation", "--shell").replace("\n", " "),
        "titled_windows": xdo("search", "--name", f"^{re.escape(title)}$").splitlines()[:8],
        "daemon_log": diagnostic_log(log, log_offset),
        "atspi": diagnostic_atspi(session_bus, dolphin.pid),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gtk-binary", type=Path, required=True)
    parser.add_argument("--tauri-binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--window-manager", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=3)
    parser.add_argument("--frontend", choices=("both", "gtk", "tauri"), default="both", help="Isolate one daemon when diagnosing an unavailable baseline; only both provides a comparison")
    args = parser.parse_args()
    display = os.environ.get("DISPLAY", "")
    if not display.startswith(":") or not display[1:].split(".")[0].isdecimal() or int(display[1:].split(".")[0]) == 0:
        parser.error("private nonzero local display required")
    if not os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
        parser.error("private session bus required")
    if not 2 <= args.samples <= 20:
        parser.error("samples must be between two and twenty")
    for path in (args.gtk_binary, args.tauri_binary, args.xdotool, args.window_manager):
        if not path.is_absolute() or not path.is_file():
            parser.error(f"absolute regular executable required: {path}")
    environment = os.environ.copy()
    environment.update(QT_ACCESSIBILITY="1", QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", NO_AT_BRIDGE="0", XDG_SESSION_TYPE="x11", GDK_SCALE="1", GDK_DPI_SCALE="1", QT_SCALE_FACTOR="1", KWIN_COMPOSE="N", QT_XCB_GL_INTEGRATION="none", PIPEWIRE_REMOTE="entropy-validation-no-audio", PULSE_SERVER="unix:/nonexistent-entropy-validation", ALSA_CONFIG_PATH="/dev/null")
    environment.pop("ENTROPY_FRAME_TRACE", None)
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    status = dbus.Interface(bus.get_object("org.a11y.Bus", "/org/a11y/bus"), "org.freedesktop.DBus.Properties")
    for name in ("IsEnabled", "ScreenReaderEnabled"):
        status.Set("org.a11y.Status", name, dbus.Boolean(True))
    watcher = StatusNotifierWatcher(bus)
    context = GLib.MainContext.default()
    helpers = runpy.run_path(str(Path(__file__).with_name("benchmark-desktop.py")))
    terminate, snapshot = helpers["terminate"], helpers["process_group_snapshot"]

    def xdo(*arguments):
        result = subprocess.run([str(args.xdotool), *map(str, arguments)], env=environment, text=True, capture_output=True, timeout=5)
        return result.stdout.strip() if result.returncode == 0 else ""

    def wait_for(predicate, description, seconds=10):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(.025)
        raise RuntimeError(f"timed out waiting for {description}")

    report = {"scope": "native X11 viewability observation, not paint, first frame or exact internal FSM threshold", "configured_hold_ms": 350, "samples": {}}
    with tempfile.TemporaryDirectory(prefix="entropy-wheel-map-") as temporary, tempfile.TemporaryFile(mode="w+") as log:
        scratch = Path(temporary)
        inputs = scratch / "inputs"
        inputs.mkdir()
        fixture = inputs / "sample.png"
        Image.new("RGB", (64, 64), "white").save(fixture)
        original = hashlib.sha256(fixture.read_bytes()).hexdigest()
        manager = subprocess.Popen([str(args.window_manager)], env=environment, stdout=log, stderr=log, start_new_session=True)
        dolphin = app = None
        known = set()
        observer = None
        try:
            wait_for(lambda: "window id #" in subprocess.run(["/usr/bin/xprop", "-root", "_NET_SUPPORTING_WM_CHECK"], env=environment, text=True, capture_output=True, timeout=5).stdout, "private window manager")
            dolphin = subprocess.Popen(["/usr/bin/dolphin", "--new-window", str(inputs)], env=environment, stdout=log, stderr=log, start_new_session=True)
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--class", "dolphin"), "Dolphin").splitlines()[0]
            xdo("windowmove", window, 0, 0)
            xdo("windowsize", window, 900, 700)
            time.sleep(1)
            observer = MapObserver()
            for frontend, binary, title in (("gtk", args.gtk_binary, "Entropy Radial Overlay (desktop)"), ("tauri", args.tauri_binary, "Entropy Wheel")):
                if args.frontend not in ("both", frontend):
                    continue
                config_home = scratch / frontend
                (config_home / "entropy").mkdir(parents=True)
                (config_home / "entropy" / "settings.toml").write_text("hold_delay_ms = 350\nnotifications_enabled = false\n")
                environment["XDG_CONFIG_HOME"] = str(config_home)
                known = set()
                log_offset = os.fstat(log.fileno()).st_size
                app = subprocess.Popen([str(binary), "--daemon"], env=environment, stdout=log, stderr=log, start_new_session=True)
                helpers["wait_for_tray"](app, bus, watcher, known)
                warmup = time.monotonic() + 8
                while time.monotonic() < warmup:
                    assert app.poll() is None, f"{frontend} exited during warmup"
                    while context.pending():
                        context.iteration(False)
                    time.sleep(.05)
                snapshot(app.pid, known)
                assert not xdo("search", "--onlyvisible", "--name", f"^{re.escape(title)}$"), "wheel visible before trigger"
                samples, wheel_id = [], None
                for index in range(args.samples):
                    xdo("windowactivate", "--sync", window)
                    xdo("windowfocus", "--sync", window)
                    xdo("key", "Escape")
                    xdo("key", "ctrl+a")
                    xdo("mousemove", 400, 300)
                    time.sleep(.15)
                    selection = subprocess.run(
                        [sys.executable, str(Path(__file__).with_name("probe-atspi-dolphin.py")), "--json", "--pid", str(dolphin.pid)],
                        env=environment, text=True, capture_output=True, timeout=5,
                    )
                    selected = json.loads(selection.stdout)
                    assert selection.returncode == 0 and selected["success"] and selected["paths"] == [str(fixture)], selected
                    snapshot(app.pid, known)
                    observer.discard()
                    started = time.monotonic_ns()
                    xdo("keydown", "Shift_L")
                    injected = time.monotonic_ns()
                    try:
                        mapped, observed = observer.wait(app.pid, title, xdo, app)
                    except RuntimeError:
                        try:
                            diagnostic = baseline_diagnostic(frontend, title, app, dolphin, log, log_offset, config_home / "entropy" / "settings.toml", bus, xdo)
                        except Exception as error:
                            diagnostic = {"diagnostic_unavailable": f"{type(error).__name__}: {error}"}
                        print("wheel-map diagnostic: " + json.dumps(diagnostic, indent=2, sort_keys=True), file=sys.stderr)
                        raise
                    if wheel_id is not None:
                        assert mapped == wheel_id, f"{frontend} recreated wheel"
                    wheel_id = mapped
                    press_to_map = (observed - started) / 1e6
                    samples.append({"show": "first" if index == 0 else "warm", "press_command_to_map_observed_ms": press_to_map, "key_injection_command_ms": (injected - started) / 1e6, "post_configured_hold_observation_upper_bound_ms": press_to_map - 350})
                    xdo("keydown", "Escape")
                    time.sleep(.08)
                    xdo("keyup", "Escape")
                    xdo("keyup", "Shift_L")
                    wait_for(lambda: not xdo("search", "--onlyvisible", "--name", f"^{re.escape(title)}$"), "wheel cancellation")
                    time.sleep(.1)
                    assert list(inputs.iterdir()) == [fixture], "cancel created output"
                    assert hashlib.sha256(fixture.read_bytes()).hexdigest() == original, "source changed"
                with binary.open("rb") as executable:
                    binary_hash = hashlib.file_digest(executable, "sha256").hexdigest()
                report["samples"][frontend] = {"binary": str(binary), "binary_sha256": binary_hash, "observations": samples, "warm_press_to_map_observed_ms_median": statistics.median(sample["press_command_to_map_observed_ms"] for sample in samples[1:]), "wheel_xid_reused": True, "source_sha256_unchanged": True}
                terminate(app, known)
                app = None
            print(json.dumps(report, indent=2, sort_keys=True))
        except BaseException:
            log.seek(0)
            print(log.read()[-12000:], file=sys.stderr)
            raise
        finally:
            for key in ("Shift_L", "Escape"):
                xdo("keyup", key)
            if app is not None:
                terminate(app, known)
            if observer is not None:
                observer.close()
            bus.close()
            for process in (dolphin, manager):
                if process is not None and process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    process.wait(timeout=5)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
