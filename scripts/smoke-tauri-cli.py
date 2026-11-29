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
import tomllib
import zipfile

import dbus
import gi
from PIL import Image

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from notification_smoke import NotificationProbe
from status_notifier_smoke import StatusNotifierWatcher
from x11_smoke import request_window_close
from wheel_accessibility_smoke import action_points


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--share-picker", action="store_true", help="Open and cancel the real KDE Bluetooth recipient picker; never send")
    parser.add_argument("--idle-events", action="store_true", help="Measure the idle native event-forwarding thread")
    parser.add_argument("--history-output", action="store_true", help="Verify bounded session history and native output opening through a private MIME handler")
    parser.add_argument("--shortcuts", action="store_true", help="Exercise native local shortcuts, saved legacy aliases and safe repeated actions")
    parser.add_argument("--launcher", action="store_true", help="Verify first-run onboarding, persisted default Settings launch and explicit windowless daemon startup")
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
        config_home = home / ".config"
        environment["XDG_CONFIG_HOME"] = str(config_home)
        if args.share_picker:
            environment["XDG_CURRENT_DESKTOP"] = "KDE"
        config = config_home / "entropy" / "settings.toml"
        config.parent.mkdir(parents=True)
        config.write_text("notifications_enabled = false\n")
        history_probe = None
        if args.history_output:
            from tauri_history_smoke import HistoryProbe
            config.write_text("notifications_enabled = false\nhistory_enabled = false\nhistory_limit = 2\n")
            history_probe = HistoryProbe(root, environment)
        shortcut_probe = None
        if args.shortcuts:
            from tauri_shortcuts_smoke import ShortcutProbe
            with config.open("a") as settings_file:
                settings_file.write(
                    '\n[shortcuts]\nwheel_toggle = "space"\nopen_files = "<Ctrl>o"\n'
                    'repeat = "<Ctrl>r"\nsettings = "<Ctrl>comma"\ncancel = "Escape"\n'
                    'custom_reserved = "<Ctrl>z"\n'
                )
            shortcut_probe = ShortcutProbe(root, environment)
        source = root / "source.png"
        Image.new("RGB", (64, 48), "red").save(source)
        original = hashlib.sha256(source.read_bytes()).digest()

        def cli(*arguments, cwd=root, expected=0, env=environment):
            result = subprocess.run([str(args.binary), *arguments], cwd=cwd, env=env, capture_output=True, timeout=8, check=False)
            assert result.returncode == expected, (result.returncode, result.stdout, result.stderr)
            return result

        def active_tray():
            items = [entry for entry in watcher.items if bus.name_has_owner(entry[0])]
            return items[0] if len(items) == 1 else None

        def quit_application():
            service, item_path = wait_for(active_tray, "active daemon tray registration")
            item = bus.get_object(service, item_path)
            menu_path = dbus.Interface(item, "org.freedesktop.DBus.Properties").Get("org.kde.StatusNotifierItem", "Menu")
            menu = dbus.Interface(bus.get_object(service, menu_path), "com.canonical.dbusmenu")
            _, layout = menu.GetLayout(0, -1, [])
            quit_id = next(int(child[0]) for child in layout[2] if child[1].get("label") == "Quit Entropy")
            menu.Event(quit_id, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
            wait_for(lambda: app.poll() is not None, "native daemon Quit")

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
            point = wait_for(lambda: action_points().get("Duplicate"), "accessible Duplicate wedge")
            xdo("mousemove", *point)
            xdo("click", "1")
            wheel_hidden()
            duplicate = wait_for(lambda: next(iter(set(client.iterdir()) - before), None), "byte-exact CLI duplicate")
            assert hashlib.sha256(duplicate.read_bytes()).digest() == originals[raw], "wrong native path duplicated"
            assert {path for path in root.iterdir() if path.is_file()} == root_files, "used the daemon's working directory"
            for path, digest in originals.items():
                assert hashlib.sha256(path.read_bytes()).digest() == digest, path

            # A vanished input must be visible to the windowless daemon user
            # even with optional job-result notifications disabled.
            assert not probe.messages, "disabled job notifications were delivered"
            vanished = root / "vanishing.png"
            Image.new("RGB", (9, 7), "red").save(vanished)
            cli("--overlay", "--", vanished.name)
            wheel_shown()
            vanished.unlink()
            xdo("key", "1")
            wheel_hidden()
            wait_for(lambda: probe.messages, "native action failure notification")
            assert probe.messages[-1]["summary"] == "Entropy action failed"
            assert probe.messages[-1]["body"]
            assert not list(root.glob("vanishing_converted_*")), "missing input produced output"

            if args.share_picker:
                folder = root / "share folder"
                folder.mkdir()
                payload = folder / "preserved.txt"
                payload.write_bytes(b"Private share fixture\x00\xff")
                digest = hashlib.sha256(payload.read_bytes()).digest()
                cli("--overlay", "--wheel=actions", "--", str(folder))
                wheel_shown()
                point = wait_for(lambda: action_points().get("Share"), "accessible Share wedge")
                xdo("mousemove", *point)
                xdo("click", "1")
                wheel_hidden()

                def picker_process():
                    for children in (Path("/proc") / str(app.pid) / "task").glob("*/children"):
                        try:
                            for pid in children.read_text().split():
                                argv = (Path("/proc") / pid / "cmdline").read_bytes().split(b"\0")
                                if argv and argv[0] == b"/usr/bin/bluedevil-sendfile":
                                    return pid, argv
                        except (FileNotFoundError, ProcessLookupError):
                            continue
                    return None

                pid, argv = wait_for(picker_process, "native Bluetooth sender")
                picker = wait_for(lambda: xdo("search", "--onlyvisible", "--pid", pid), "native Bluetooth picker window").splitlines()[0]
                archive = next(Path(os.fsdecode(arg)) for arg in argv if arg.endswith(b".zip"))
                assert archive.is_file() and archive.parent.stat().st_mode & 0o777 == 0o700
                with zipfile.ZipFile(archive) as prepared:
                    names = [entry for entry in prepared.namelist() if entry.endswith("preserved.txt")]
                    assert len(names) == 1
                    assert hashlib.sha256(prepared.read(names[0])).digest() == digest
                request_window_close(picker)
                wait_for(lambda: not picker_process(), "cancelled Bluetooth picker exit")
                assert hashlib.sha256(payload.read_bytes()).digest() == digest
                print("PASS: real native Bluetooth recipient UI launched with a private validated ZIP; cancelled without sending")

            if history_probe is not None:
                history_probe.check(cli, xdo, wait_for, wheel)
            if shortcut_probe is not None:
                shortcut_probe.check(cli, xdo, wait_for, wheel)

            cli("--settings")
            main_window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy$"), "CLI settings").splitlines()[0]
            wait_for(lambda: tab_selected("Settings"), "requested settings section")
            cli("--onboarding")
            wait_for(lambda: tab_selected("Welcome"), "requested onboarding section")
            assert xdo("search", "--onlyvisible", "--name", "^Entropy$").splitlines() == [main_window]
            request_window_close(main_window)
            wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy$"), "main close-to-tray")

            if args.idle_events:
                def idle_forwarder():
                    for task in (Path("/proc") / str(app.pid) / "task").iterdir():
                        try:
                            if task.joinpath("comm").read_text().strip() == "entropy-tauri-e":
                                if "futex" in task.joinpath("wchan").read_text():
                                    return task
                        except (FileNotFoundError, ProcessLookupError):
                            continue
                    return None

                task = wait_for(idle_forwarder, "blocking idle event forwarder")

                def switches():
                    fields = dict(line.split(":", 1) for line in task.joinpath("status").read_text().splitlines() if ":" in line)
                    return int(fields["voluntary_ctxt_switches"])

                before_switches = switches()
                started = time.monotonic()
                while time.monotonic() - started < 3:
                    probe.pump()
                    time.sleep(0.05)
                assert switches() == before_switches, "idle event forwarding still wakes periodically"
                print("PASS: native event forwarder stayed blocked with zero voluntary wakeups over three idle seconds")
            rejected = cli("--daemon", source.name, expected=1)
            assert rejected.stderr
            wait_for(lambda: len(watcher.items) == 1, "one daemon tray registration")
            assert app.poll() is None
            assert cli("--version").stdout.strip() == b"entropy 0.2.0"
            if args.launcher:
                from tauri_shelf_smoke import named

                def default_main(section):
                    shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy$"), "default launcher main window").splitlines()
                    assert len(shown) == 1
                    wait_for(lambda: tab_selected(section), f"default {section} section")
                    return shown[0]

                def close_main(identifier):
                    request_window_close(identifier)
                    wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy$"), "launcher close-to-tray")

                quit_application()
                app = subprocess.Popen([str(args.binary)], cwd=root, env=environment, stdout=log, stderr=log, start_new_session=True)
                first_main = default_main("Welcome")
                complete = wait_for(lambda: named("Got it", Atspi.Role.PUSH_BUTTON), "onboarding completion")
                assert complete.get_action_iface().do_action(0)
                wait_for(lambda: tomllib.loads(config.read_text()).get("onboarding_completed") is True, "persisted onboarding completion")
                close_main(first_main)
                cli("--daemon")
                assert not xdo("search", "--onlyvisible", "--name", "^Entropy$"), "explicit daemon opened a main window"
                cli()
                assert default_main("Settings") == first_main, "launcher recreated the live main window"
                close_main(first_main)
                quit_application()

                app = subprocess.Popen([str(args.binary)], cwd=root, env=environment, stdout=log, stderr=log, start_new_session=True)
                close_main(default_main("Settings"))
                quit_application()
                app = subprocess.Popen([str(args.binary), "--daemon"], cwd=root, env=environment, stdout=log, stderr=log, start_new_session=True)
                wait_for(active_tray, "cold windowless daemon")
                cli("--daemon")
                # xdotool name searches ignore case: GTK's unmapped "entropy"
                # group leader is not the configured "Entropy" main WebView.
                main_candidates = xdo("search", "--all", "--pid", app.pid, "--name", "^Entropy$").splitlines()
                assert not any(xdo("getwindowname", identifier) == "Entropy" for identifier in main_candidates), "cold daemon created the main WebView"
                hidden_wheels = wait_for(lambda: xdo("search", "--all", "--pid", app.pid, "--name", "^Entropy Wheel$"), "pre-created daemon wheel").splitlines()
                assert len(hidden_wheels) == 1
                wheel = hidden_wheels[0]
                assert not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$")
                print("PASS: first default launch opens Welcome, dismissal persists, live/cold subsequent launches open Settings, and explicit warm/cold daemon launches stay windowless with one hidden wheel")
            if args.share_picker:
                cli("--overlay", "--wheel=actions", "--", str(folder))
                wheel_shown()
                target = wait_for(lambda: action_points().get("Share"), "reopened Share wedge")
                xdo("mousemove", *target)
                xdo("click", "1")
                wheel_hidden()
                picker_pid, _ = wait_for(picker_process, "second native Bluetooth sender")
                wait_for(lambda: xdo("search", "--onlyvisible", "--pid", picker_pid), "second native recipient UI")
                quit_application()
                wait_for(lambda: not xdo("search", "--onlyvisible", "--pid", picker_pid), "recipient picker killed on shutdown")
                print("PASS: native tray Quit terminates the active recipient picker without sending")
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
