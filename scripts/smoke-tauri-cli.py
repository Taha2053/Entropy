#!/usr/bin/env python3
"""Private-display CLI/standalone-wheel proof; inspect output files, never UI pixels."""
from collections import deque
from pathlib import Path
import argparse
import configparser
import hashlib
import os
import shlex
import signal
import subprocess
import tempfile
import time

import dbus
import gi
from PIL import Image

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from notification_smoke import NotificationProbe
from status_notifier_smoke import StatusNotifierWatcher
from x11_smoke import request_window_close


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--window-manager", type=Path, required=True)
    args = parser.parse_args()
    display = os.environ.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        parser.error("a private nonzero display is required")
    for path in (args.binary, args.xdotool, args.window_manager):
        if not path.is_absolute() or not path.is_file():
            parser.error("native tool paths must be absolute regular files")
    probe = NotificationProbe()
    bus = dbus.SessionBus(private=True)
    bus.set_exit_on_disconnect(False)
    watcher = StatusNotifierWatcher(bus)
    status = dbus.Interface(bus.get_object("org.a11y.Bus", "/org/a11y/bus"), "org.freedesktop.DBus.Properties")
    status.Set("org.a11y.Status", "IsEnabled", dbus.Boolean(True))
    status.Set("org.a11y.Status", "ScreenReaderEnabled", dbus.Boolean(True))
    environment = os.environ.copy()
    environment.update(QT_ACCESSIBILITY="1", QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", NO_AT_BRIDGE="0", XDG_SESSION_TYPE="x11", GDK_SCALE="1", GDK_DPI_SCALE="1", QT_SCALE_FACTOR="1", KWIN_COMPOSE="N", QT_XCB_GL_INTEGRATION="none")
    environment.pop("APPIMAGE", None)
    environment.pop("APPDIR", None)

    def pump():
        while GLib.MainContext.default().pending():
            GLib.MainContext.default().iteration(False)

    def wait_for(predicate, description, seconds=15):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            pump()
            value = predicate()
            if value:
                return value
            time.sleep(0.025)
        raise RuntimeError(f"timed out: {description}")

    def xdo(*arguments):
        result = subprocess.run([str(args.xdotool), *map(str, arguments)], env=environment, capture_output=True, text=True, check=False)
        return result.stdout.strip() if result.returncode == 0 else ""

    def nodes():
        queue = deque([Atspi.get_desktop(0)])
        visited = 0
        while queue and visited < 2048:
            node = queue.popleft()
            visited += 1
            try:
                yield node
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                pass

    def tab_selected(label):
        for node in nodes():
            try:
                if (node.get_name() == label and node.get_role() == Atspi.Role.PAGE_TAB
                        and node.get_state_set().contains(Atspi.StateType.SELECTED)):
                    return True
            except GLib.Error:
                continue  # Closed WebViews may leave defunct accessibility objects.
        return False

    app = manager = None
    with tempfile.TemporaryDirectory(prefix="entropy-cli-smoke-") as temporary, tempfile.TemporaryFile(mode="w+") as log:
        root = Path(temporary)
        home = root / "home"
        home.mkdir()
        environment["HOME"] = str(home)
        source = root / "source.png"
        Image.new("RGB", (64, 48), "red").save(source)
        original = hashlib.sha256(source.read_bytes()).digest()

        def cli(*arguments, cwd=root, expected=0, env=environment):
            result = subprocess.run([str(args.binary), *arguments], cwd=cwd, env=env, capture_output=True, timeout=8, check=False)
            assert result.returncode == expected, (result.returncode, result.stdout, result.stderr)
            return result

        def wheel_shown():
            current = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "explicit wheel").splitlines()
            assert current == [wheel], current
            wait_for(lambda: xdo("getwindowfocus") == wheel, "explicit wheel keyboard focus")

        def wheel_hidden():
            wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "explicit wheel cancellation/commit")

        def wheel_point():
            geometry = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", wheel).splitlines() if "=" in line)
            return (int(geometry["X"]) + int(geometry["WIDTH"]) // 2,
                    int(geometry["Y"]) + 62 + int(geometry["WIDTH"]) // 2,
                    int(geometry["WIDTH"]))

        try:
            manager = subprocess.Popen([str(args.window_manager)], env=environment, stdout=log, stderr=log, start_new_session=True)
            wait_for(lambda: "window id #" in subprocess.run(["/usr/bin/xprop", "-root", "_NET_SUPPORTING_WM_CHECK"], env=environment, capture_output=True, text=True, check=False).stdout, "private WM")
            # The initial command arrives before the hidden renderer is ready.
            app = subprocess.Popen([str(args.binary), "--overlay", "--wheel=conversion", "--", source.name], cwd=root, env=environment, stdout=log, stderr=log, start_new_session=True)
            wheel = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "cold CLI wheel").splitlines()[0]
            wheel_shown()
            assert not xdo("search", "--onlyvisible", "--name", "^Entropy$"), "CLI created a file workspace"
            cli("--daemon")
            assert app.poll() is None
            xdo("key", "Right")
            xdo("key", "Return")
            wheel_hidden()
            jpeg = wait_for(lambda: next(root.glob("source_converted_*.jpg"), None), "keyboard-selected JPEG")
            with Image.open(jpeg) as image:
                image.load()
                assert image.format == "JPEG" and image.size == (64, 48)
            assert hashlib.sha256(source.read_bytes()).digest() == original

            cli("--overlay", "--", source.name)
            wheel_shown()
            xdo("key", "Escape")
            wheel_hidden()
            assert not list(root.glob("source_converted_*.webp"))

            cli("--overlay", "--", source.name)
            wheel_shown()
            cx, cy, width = wheel_point()
            xdo("mousemove", cx + 12, cy - 80)
            xdo("mousedown", "1")
            xdo("mousemove", cx + width, cy)
            xdo("mouseup", "1")
            wheel_hidden()
            assert not list(root.glob("source_converted_*.webp")), "outside release executed"

            # Generated ServiceMenu Exec is exercised as argv, never via a shell.
            cli("--install-service-menus")
            menu = configparser.ConfigParser(interpolation=None)
            menu.read(home / ".local/share/kio/servicemenus/entropy.desktop")
            command = shlex.split(menu["Desktop Action ConversionWheel"]["Exec"])
            expanded = [str(source) if part == "%F" else part for part in command]
            result = subprocess.run(expanded, env=environment, cwd=root, capture_output=True, timeout=8, check=False)
            assert result.returncode == 0, result.stderr
            wheel_shown()
            cx, cy, _ = wheel_point()
            xdo("mousemove", cx + 12, cy - 80)
            xdo("click", "1")
            wheel_hidden()
            webp = wait_for(lambda: next(root.glob("source_converted_*.webp"), None), "ServiceMenu click conversion")
            with Image.open(webp) as image:
                image.load()
                assert image.format == "WEBP" and image.size == (64, 48)

            client = root / "different cwd"
            client.mkdir()
            raw_name = os.fsdecode(b"selected-\xff.png")
            raw = client / raw_name
            lookalike = client / "selected-\ufffd.png"
            wrong_cwd = root / raw_name
            Image.new("RGB", (11, 13), "red").save(raw)
            Image.new("RGB", (17, 19), "blue").save(lookalike)
            Image.new("RGB", (23, 29), "green").save(wrong_cwd)
            originals = {path: hashlib.sha256(path.read_bytes()).digest() for path in (source, raw, lookalike, wrong_cwd)}
            before = set(client.iterdir())
            root_files = {path for path in root.iterdir() if path.is_file()}
            cli("--overlay", "--wheel=actions", "--", raw.name, cwd=client)
            wheel_shown()
            # This fixture requires Konsole, as does the native file-action smoke:
            # Copy, Move, Copy Path, Terminal, Rename, Duplicate.
            assert Path("/usr/bin/konsole").is_file()
            xdo("key", "6")
            wheel_hidden()
            duplicate = wait_for(lambda: next(iter(set(client.iterdir()) - before), None), "byte-exact CLI duplicate")
            assert hashlib.sha256(duplicate.read_bytes()).digest() == originals[raw], "wrong native path duplicated"
            assert {path for path in root.iterdir() if path.is_file()} == root_files, "used the daemon's working directory"
            for path, digest in originals.items():
                assert hashlib.sha256(path.read_bytes()).digest() == digest, path

            cli("--settings")
            main_window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy$"), "CLI settings").splitlines()[0]
            wait_for(lambda: tab_selected("Settings"), "requested settings section")
            cli("--onboarding")
            wait_for(lambda: tab_selected("Welcome"), "requested onboarding section")
            assert xdo("search", "--onlyvisible", "--name", "^Entropy$").splitlines() == [main_window]
            request_window_close(main_window)
            wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy$"), "main close-to-tray")
            rejected = cli("--daemon", source.name, expected=1)
            assert rejected.stderr
            wait_for(lambda: len(watcher.items) == 1, "one daemon tray registration")
            assert app.poll() is None
            assert cli("--version").stdout.strip() == b"entropy 0.2.0"
            print("PASS: cold explicit CLI wheel, arrow/Enter JPEG, Escape/outside cancellation, generated ServiceMenu click/WebP, byte-exact forwarding and caller cwd, settings/onboarding reuse, one daemon and unchanged originals")
        except Exception:
            log.seek(0)
            print(log.read())
            raise
        finally:
            xdo("mouseup", "1")
            xdo("keyup", "Shift_L", "Control_L", "Alt_L")
            for process in (app, manager):
                if process is not None and process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=5)
            watcher.remove_from_connection()
            del watcher.name
            bus.close()
            probe.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
