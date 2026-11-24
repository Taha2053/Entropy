#!/usr/bin/env python3
"""Exercise Tauri startup, tray-open and tray-quit on an isolated display/bus.

Run through with-private-display.py. This never captures or inspects pixels.
Requires python3-dbus, python3-gi and xdotool. It is not visual acceptance.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import subprocess
import tempfile
import time

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

WATCHER = "org.kde.StatusNotifierWatcher"
ITEM = "org.kde.StatusNotifierItem"
PROPERTIES = "org.freedesktop.DBus.Properties"
MENU = "com.canonical.dbusmenu"


def menu_id(node, wanted: str) -> int:
    identifier, properties, children = node
    if properties.get("label") == wanted:
        return int(identifier)
    for child in children:
        found = menu_id(child, wanted)
        if found >= 0:
            return found
    return -1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    args = parser.parse_args()
    if not os.environ.get("DISPLAY") or os.environ["DISPLAY"] == ":0":
        parser.error("a private nonzero X11 display is required")
    for path in (args.binary, args.xdotool):
        if not path.is_absolute() or not path.is_file():
            parser.error("tool paths must be absolute regular files")

    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    name = dbus.service.BusName(WATCHER, bus)
    items = []

    class Watcher(dbus.service.Object):
        @dbus.service.method(WATCHER, in_signature="s", out_signature="", sender_keyword="sender")
        def RegisterStatusNotifierItem(self, service, sender=None):
            items.append((str(sender) if service.startswith("/") else str(service), str(service) if service.startswith("/") else "/StatusNotifierItem"))

        @dbus.service.method(WATCHER, in_signature="s", out_signature="")
        def RegisterStatusNotifierHost(self, service):
            pass

        @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
        def Get(self, interface, prop):
            return self.GetAll(interface)[prop]

        @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
        def GetAll(self, interface):
            return {"IsStatusNotifierHostRegistered": dbus.Boolean(True), "ProtocolVersion": dbus.Int32(0), "RegisteredStatusNotifierItems": dbus.Array([], signature="s")}

    watcher = Watcher(name, "/StatusNotifierWatcher")
    loop = GLib.MainLoop()
    started = time.monotonic()
    phase = "register"
    failure = []
    menu = None
    with tempfile.TemporaryFile(mode="w+") as log:
        app = subprocess.Popen([str(args.binary)], stdout=log, stderr=log)

        def tick():
            nonlocal phase, menu
            try:
                if time.monotonic() - started > 30:
                    raise RuntimeError(f"timed out during {phase}")
                if phase == "quit":
                    if app.poll() is not None:
                        if app.returncode != 0:
                            raise RuntimeError(f"application exited with {app.returncode}")
                        print("PASS: native tray registered, Open mapped the main window, Quit exited cleanly")
                        loop.quit()
                        return False
                    return True
                if app.poll() is not None:
                    raise RuntimeError(f"application exited early with {app.returncode}")
                if phase == "register" and items:
                    service, path = items[0]
                    item = bus.get_object(service, path)
                    menu_path = dbus.Interface(item, PROPERTIES).Get(ITEM, "Menu")
                    menu = dbus.Interface(bus.get_object(service, menu_path), MENU)
                    _, layout = menu.GetLayout(0, -1, [])
                    open_id = menu_id(layout, "Open Entropy")
                    if open_id < 0:
                        raise RuntimeError("Open Entropy tray action is absent")
                    menu.Event(open_id, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
                    phase = "open"
                elif phase == "open":
                    result = subprocess.run([str(args.xdotool), "search", "--onlyvisible", "--name", "^Entropy$"], capture_output=True, text=True, check=False)
                    if result.returncode == 0 and result.stdout.strip():
                        _, layout = menu.GetLayout(0, -1, [])
                        quit_id = menu_id(layout, "Quit Entropy")
                        if quit_id < 0:
                            raise RuntimeError("Quit Entropy tray action is absent")
                        menu.Event(quit_id, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
                        phase = "quit"
                return True
            except Exception as error:
                failure.append(str(error))
                loop.quit()
                return False

        GLib.timeout_add(100, tick)
        try:
            loop.run()
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    app.kill()
                    app.wait(timeout=5)
            watcher.remove_from_connection()
        if failure:
            log.seek(0)
            raise RuntimeError(f"{failure[0]}\n{log.read()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
