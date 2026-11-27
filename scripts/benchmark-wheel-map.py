#!/usr/bin/env python3
"""Compare real GTK/Tauri hold-to-native-map observations on a private X11 display.

No captures, paint/FPS claims or internal gesture instrumentation. The reported
post-hold value is a conservative observation bound, not exact threshold timing.
Run under with-private-display.py with a private bundled ENTROPY_INSTALL_ROOT.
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
                    mapped, observed = observer.wait(app.pid, title, xdo, app)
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
