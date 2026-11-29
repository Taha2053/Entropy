#!/usr/bin/env python3
"""Exercise Tauri startup, tray-open and tray-quit on an isolated display/bus.

Run through with-private-display.py. This never captures or inspects pixels.
Requires python3-dbus, python3-gi and xdotool. It is not visual acceptance.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import shlex
import subprocess
import tempfile
import time

import dbus
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib
from x11_smoke import request_window_close
from status_notifier_smoke import StatusNotifierWatcher
from tauri_settings_probe import SEED, SettingsProbe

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


def check_settings(xdotool: Path, main_window: str, reopen, startup_home: Path, executable: Path, *, all_settings: bool = True, native_pickers: bool = False, native_folder: bool = False) -> None:
    """Exercise real webview controls through accessibility, never pixels."""
    import gi
    import tomllib

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    config = Path(os.environ["XDG_CONFIG_HOME"]) / "entropy" / "settings.toml"
    startup_entry = startup_home / ".config/autostart/io.entropy.Entropy.desktop"
    def startup_bytes():
        return startup_entry.read_bytes() if startup_entry.exists() else None
    initial_startup = startup_bytes()

    def wait_for(predicate, description):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            while GLib.MainContext.default().pending():
                GLib.MainContext.default().iteration(False)
            try:
                value = predicate()
                if value:
                    return value
            except GLib.Error:
                pass
            time.sleep(0.05)
        raise RuntimeError(f"settings smoke timed out: {description}")

    def find_control(label, switch=False, root=None, group=False):
        queue = [root if root is not None else Atspi.get_desktop(0)]
        visited = 0
        while queue and visited < 512:
            node = queue.pop(0)
            visited += 1
            try:
                name = node.get_name() or ""
                role = node.get_role_name()
                if (name == label or name.startswith(label + " ")) and (
                    not switch or role in ("check box", "toggle button", "switch")
                ):
                    if group:
                        if node.get_role() == Atspi.Role.PAGE_TAB_LIST:
                            return node
                    else:
                        action = node.get_action_iface()
                        if action is not None and action.get_n_actions() > 0:
                            return node
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                continue
        return None

    def activate(label, switch=False):
        node = wait_for(lambda: find_control(label, switch), label)
        if not node.get_action_iface().do_action(0):
            raise RuntimeError(f"could not activate {label}")

    def checked(label):
        node = find_control(label, True)
        return node is not None and node.get_state_set().contains(Atspi.StateType.CHECKED)

    def font_choice(group_name, choice):
        group = find_control(group_name, group=True)
        return find_control(choice, root=group) if group is not None else None

    def choose_font(group_name, choice):
        node = wait_for(lambda: font_choice(group_name, choice), f"{group_name}: {choice}")
        if not node.get_component_iface().grab_focus():
            raise RuntimeError(f"could not focus {group_name}: {choice}")
        subprocess.run([str(xdotool), "key", "space"], check=True)

    def font_selected(group_name, choice):
        node = font_choice(group_name, choice)
        return node is not None and node.get_state_set().contains(Atspi.StateType.SELECTED)

    activate("Settings")
    wait_for(lambda: checked("Open on modifier hold"), "default hold setting")
    activate("Open on modifier hold", True)
    wait_for(lambda: not checked("Open on modifier hold"), "draft hold setting")
    activate("Save")
    wait_for(
        lambda: config.is_file() and tomllib.loads(config.read_text()).get("select_hold_enabled") is False,
        "saved Rust configuration",
    )
    assert startup_bytes() == initial_startup, "unrelated settings save rewrote login startup"

    activate("Open on modifier hold", True)
    wait_for(lambda: checked("Open on modifier hold"), "unsaved hold change")
    activate("Cancel")
    wait_for(lambda: not checked("Open on modifier hold"), "cancel restores saved setting")
    assert tomllib.loads(config.read_text())["select_hold_enabled"] is False

    choose_font("Heading font", "Sans")
    choose_font("Body font", "Mono")
    activate("Save")
    wait_for(
        lambda: (
            (saved := tomllib.loads(config.read_text()))["heading_font"] == "sans"
            and saved["body_font"] == "mono"
        ),
        "saved independent font choices",
    )
    choose_font("Body font", "Sans")
    activate("Cancel")
    wait_for(lambda: font_selected("Body font", "Mono"), "font Cancel restores saved choice")

    wait_for(lambda: checked("WebP"), "Rust action visibility catalog")
    activate("WebP", True)
    activate("Save")
    wait_for(
        lambda: any(
            entry["kind"] == "Image" and entry["action"].get("Convert") == "WebP"
            for entry in tomllib.loads(config.read_text())["hidden_wheel_actions"]
        ),
        "saved per-kind action visibility",
    )
    activate("WebP", True)
    activate("Cancel")
    wait_for(lambda: not checked("WebP"), "cancel restores action visibility")

    activate("Reset All Settings")
    wait_for(lambda: checked("Open on modifier hold"), "Rust defaults preview")
    wait_for(
        lambda: font_selected("Heading font", "Serif") and font_selected("Body font", "Sans"),
        "Rust default font preview",
    )
    assert tomllib.loads(config.read_text())["select_hold_enabled"] is False, "reset persisted without Save"
    activate("Cancel")
    wait_for(lambda: not checked("Open on modifier hold"), "cancel discards reset")
    wait_for(lambda: font_selected("Body font", "Mono"), "Reset Cancel restores saved font")

    before = config.read_bytes()
    activate("Choose folder")
    chooser = wait_for(
        lambda: subprocess.run(
            [str(xdotool), "search", "--onlyvisible", "--name", "^Choose output folder$"],
            text=True, capture_output=True, check=False,
        ).stdout.strip(),
        "native output folder picker",
    ).splitlines()[0]
    subprocess.run([str(xdotool), "windowfocus", "--sync", chooser], check=True)
    subprocess.run([str(xdotool), "key", "Escape"], check=True)
    wait_for(
        lambda: subprocess.run(
            [str(xdotool), "search", "--onlyvisible", "--name", "^Choose output folder$"],
            text=True, capture_output=True, check=False,
        ).returncode != 0,
        "folder picker cancellation",
    )
    assert config.read_bytes() == before, "cancelled picker changed settings"
    activate("Open on modifier hold", True)
    choose_font("Body font", "Sans")
    wait_for(lambda: checked("Open on modifier hold"), "unsaved change before close")

    def close_and_reopen():
        request_window_close(main_window)
        wait_for(
            lambda: subprocess.run(
                [str(xdotool), "search", "--onlyvisible", "--name", "^Entropy$"],
                text=True, capture_output=True, check=False,
            ).returncode != 0,
            "main window close-to-tray",
        )
        reopen()
        wait_for(
            lambda: subprocess.run(
                [str(xdotool), "search", "--onlyvisible", "--name", "^Entropy$"],
                text=True, capture_output=True, check=False,
            ).stdout.strip().splitlines() == [main_window],
            "same main window reopening",
        )

    close_and_reopen()

    wait_for(lambda: not checked("Open on modifier hold"), "close discards unsaved draft")
    wait_for(lambda: font_selected("Body font", "Mono"), "close discards unsaved font")
    assert config.read_bytes() == before, "closing persisted an unsaved draft"
    saved_login = checked("Launch at login")
    before_login = startup_bytes()
    activate("Launch at login", True)
    wait_for(lambda: checked("Launch at login") != saved_login, "draft login startup")
    assert startup_bytes() == before_login, "draft login startup changed the OS entry"
    activate("Cancel")
    wait_for(lambda: checked("Launch at login") == saved_login, "cancel restores login startup")
    assert startup_bytes() == before_login

    def set_login(enabled):
        if checked("Launch at login") != enabled:
            activate("Launch at login", True)
            activate("Save")
        wait_for(
            lambda: tomllib.loads(config.read_text())["autostart_enabled"] is enabled,
            "persisted login startup preference",
        )

    set_login(False)
    set_login(True)
    wait_for(lambda: startup_entry.is_file(), "native login startup entry")
    entry = startup_entry.read_text()
    command = next(line.removeprefix("Exec=") for line in entry.splitlines() if line.startswith("Exec="))
    assert shlex.split(command) == [str(executable), "--daemon"], entry
    assert "Hidden=true" not in entry, entry
    set_login(False)
    if Path("/etc/xdg/autostart/io.entropy.Entropy.desktop").is_file():
        wait_for(lambda: "Hidden=true" in startup_entry.read_text(), "per-user system startup opt-out")
    else:
        wait_for(lambda: not startup_entry.exists(), "removal of per-user startup")
    print("PASS: login startup draft/Cancel, native enable/disable and unrelated-save preservation in an isolated HOME")
    probe = SettingsProbe(xdotool, config, wait_for, close_and_reopen, startup_home)
    probe.desktop_status()
    if all_settings:
        probe.run(native_pickers=native_pickers)
    elif native_pickers:
        from tauri_settings_pickers import check_native_pickers
        check_native_pickers(probe)
    if native_folder:
        from tauri_settings_pickers import check_native_folder_picker
        check_native_folder_picker(probe)
    print("PASS: settings and font Save/Cancel/Reset, per-kind visibility, close discard and native folder cancellation")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--check-settings", action="store_true")
    native = parser.add_mutually_exclusive_group()
    native.add_argument("--check-native-pickers", action="store_true", help="Exercise native colour acceptance/cancellation and positive output-folder selection; combine with --check-settings for the full matrix")
    native.add_argument("--check-native-folder", action="store_true", help="Exercise only the native output-folder scenario after basic settings checks")
    parser.add_argument("--window-manager", type=Path, help="Private X11 window manager; required for native portal picker focus")
    args = parser.parse_args()
    native_checks = args.check_native_pickers or args.check_native_folder
    if not os.environ.get("DISPLAY") or os.environ["DISPLAY"] == ":0":
        parser.error("a private nonzero X11 display is required")
    for path in (args.binary, args.xdotool):
        if not path.is_absolute() or not path.is_file():
            parser.error("tool paths must be absolute regular files")
    if native_checks and args.window_manager is None:
        parser.error("native picker checks require --window-manager")
    if args.window_manager is not None and (not args.window_manager.is_absolute() or not args.window_manager.is_file()):
        parser.error("--window-manager must be an absolute regular file")

    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    if args.check_settings or native_checks:
        status = dbus.Interface(bus.get_object("org.a11y.Bus", "/org/a11y/bus"), PROPERTIES)
        status.Set("org.a11y.Status", "IsEnabled", dbus.Boolean(True))
        status.Set("org.a11y.Status", "ScreenReaderEnabled", dbus.Boolean(True))
    watcher = StatusNotifierWatcher(bus)
    items = watcher.items
    loop = GLib.MainLoop()
    started = time.monotonic()
    phase = "register"
    failure = []
    menu = None
    with tempfile.TemporaryDirectory(prefix="entropy-settings-home-") as home, tempfile.TemporaryFile(mode="w+") as log:
        environment = os.environ.copy()
        environment["HOME"] = home
        environment["XDG_SESSION_TYPE"] = "x11"
        environment.update(QT_ACCESSIBILITY="1", QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", NO_AT_BRIDGE="0", KWIN_COMPOSE="N", QT_XCB_GL_INTEGRATION="none")
        environment.pop("APPIMAGE", None)
        environment.pop("APPDIR", None)
        if args.check_settings or native_checks:
            config_directory = Path(os.environ["XDG_CONFIG_HOME"]) / "entropy"
            config_directory.mkdir(parents=True, exist_ok=True)
            (config_directory / "settings.toml").write_text(SEED)
        manager = subprocess.Popen(
            [str(args.window_manager)], env=environment, stdout=log, stderr=log,
            start_new_session=True,
        ) if args.window_manager is not None else None
        # Tray/windowless startup is explicit: a bare launch opens Welcome or Settings.
        app = subprocess.Popen([str(args.binary), "--daemon"], env=environment, stdout=log, stderr=log)

        def tick():
            nonlocal phase, menu, started
            try:
                if time.monotonic() - started > 30:
                    raise RuntimeError(f"timed out during {phase}")
                if phase == "register" and manager is not None:
                    if manager.poll() is not None:
                        raise RuntimeError("private window manager exited")
                    ready = subprocess.run(
                        ["/usr/bin/xprop", "-root", "_NET_SUPPORTING_WM_CHECK"],
                        env=environment, capture_output=True, text=True, timeout=5,
                    )
                    if "window id #" not in ready.stdout:
                        return True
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
                    for _ in range(3):
                        menu.Event(open_id, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
                    phase = "open"
                elif phase == "open":
                    result = subprocess.run([str(args.xdotool), "search", "--onlyvisible", "--name", "^Entropy$"], capture_output=True, text=True, check=False)
                    if result.returncode == 0 and result.stdout.strip():
                        assert len(result.stdout.strip().splitlines()) == 1, "rapid Open created multiple main windows"
                        if args.check_settings or native_checks:
                            check_settings(
                                args.xdotool,
                                result.stdout.strip().splitlines()[0],
                                lambda: menu.Event(
                                    menu_id(menu.GetLayout(0, -1, [])[1], "Open Entropy"),
                                    "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0),
                                ),
                                Path(home), args.binary,
                                all_settings=args.check_settings, native_pickers=args.check_native_pickers, native_folder=args.check_native_folder,
                            )
                            started = time.monotonic()
                        _, layout = menu.GetLayout(0, -1, [])
                        quit_id = menu_id(layout, "Quit Entropy")
                        if quit_id < 0:
                            raise RuntimeError("Quit Entropy tray action is absent")
                        menu.Event(quit_id, "clicked", dbus.Int32(0, variant_level=1), dbus.UInt32(0))
                        phase = "quit"
                return True
            except Exception as error:
                failure.append(error)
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
            if manager is not None and manager.poll() is None:
                manager.terminate()
                try:
                    manager.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    manager.kill()
                    manager.wait(timeout=5)
            watcher.remove_from_connection()
        if failure:
            log.seek(0)
            raise RuntimeError(f"{failure[0]}\n{log.read()}") from failure[0]
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
