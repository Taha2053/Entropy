"""Exercise saved local shortcuts through real native keys, dialogs and outputs."""
from collections import deque
import hashlib
from pathlib import Path
import time
import tomllib

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image

from tauri_shelf_smoke import named, nodes, point


class ShortcutProbe:
    def __init__(self, root, environment):
        self.root = Path(root) / "shortcut-input"
        self.root.mkdir()
        self.source = self.root / "selected.png"
        Image.new("RGB", (23, 17), "red").save(self.source)
        self.digest = hashlib.sha256(self.source.read_bytes()).digest()
        self.config = Path(environment["XDG_CONFIG_HOME"]) / "entropy" / "settings.toml"

    @staticmethod
    def entry(label):
        for node in nodes():
            try:
                if (node.get_name() == label
                        and node.get_role() in (Atspi.Role.ENTRY, Atspi.Role.TEXT)
                        and not node.get_state_set().contains(Atspi.StateType.DEFUNCT)):
                    return node
            except GLib.Error:
                continue
        return None

    @staticmethod
    def error_visible(fragment):
        for node in nodes():
            try:
                if fragment in node.get_name():
                    return True
                text = node.get_text_iface()
                if text is not None and fragment in Atspi.Text.get_text(node, 0, -1):
                    return True
            except GLib.Error:
                continue
        return False

    def check(self, cli, xdo, wait_for, wheel):
        def main_visible():
            result = xdo("search", "--onlyvisible", "--name", "^Entropy$")
            return result.splitlines()[0] if result else None

        def activate_main():
            main = wait_for(main_visible, "shortcut main window")
            xdo("windowactivate", "--sync", main)
            wait_for(lambda: xdo("getwindowfocus") == main, "shortcut main focus")
            return main

        def page_focus():
            heading = wait_for(lambda: named("Entropy", Atspi.Role.HEADING), "main heading")
            xdo("mousemove", *point(heading))
            xdo("click", "1")

        def selected(label):
            tab = named(label, Atspi.Role.PAGE_TAB)
            return tab is not None and tab.get_state_set().contains(Atspi.StateType.SELECTED)

        def picker():
            result = xdo("search", "--onlyvisible", "--name", "^Select files$")
            return result.splitlines()[0] if result else None

        def opened_picker(key):
            activate_main()
            page_focus()
            xdo("key", key)
            identifier = wait_for(picker, "shortcut native file picker")
            wait_for(lambda: xdo("getwindowfocus") == identifier, "shortcut picker focus")
            return identifier

        def cancelled_picker(identifier):
            xdo("key", "Escape")
            wait_for(lambda: not picker(), "shortcut picker cancellation")
            wait_for(lambda: not xdo("getwindowgeometry", "--shell", identifier), "shortcut picker destruction")

        def fill(label, value):
            field = wait_for(lambda: self.entry(label), f"{label} shortcut editor")
            field.get_component_iface().scroll_to(Atspi.ScrollType.ANYWHERE)
            assert field.get_component_iface().grab_focus(), label
            xdo("key", "ctrl+a")
            xdo("type", "--clearmodifiers", "--delay", "0", value)

        def save_enabled(enabled):
            button = named("Save", Atspi.Role.PUSH_BUTTON)
            if button is not None and button.get_state_set().contains(Atspi.StateType.SENSITIVE) == enabled:
                return button
            return None

        cli("--onboarding")
        activate_main()
        wait_for(lambda: selected("Welcome"), "shortcut welcome page")
        # These are functional checks, not threshold-to-visible measurements.
        time.sleep(0.2)
        page_focus()
        xdo("key", "ctrl+comma")
        wait_for(lambda: selected("Settings"), "configured Settings shortcut")
        cancelled_picker(opened_picker("ctrl+o"))
        # Same shortcut after a native modal closes must not be mistaken for
        # autorepeat by WebKit, even if the prior key-up went to that modal.
        opened_picker("ctrl+o")
        # Reuse the proven PDF-chooser recipe: wait for the populated native
        # Name combo, not the portal's empty proxy or its URL navigation bar.
        def native_filename():
            for field in nodes():
                try:
                    if field.get_role() != Atspi.Role.COMBO_BOX:
                        continue
                    labelled = field.get_name() == "Name:" or any(
                        relation.get_target(index).get_name() == "Name:"
                        for relation in field.get_relation_set()
                        if relation.get_relation_type() == Atspi.RelationType.LABELLED_BY
                        for index in range(relation.get_n_targets())
                    )
                    if not labelled:
                        continue
                    pending = deque([field])
                    visited = 0
                    while pending and visited < 64:
                        child = pending.popleft()
                        visited += 1
                        if child.get_role() in (Atspi.Role.TEXT, Atspi.Role.ENTRY):
                            return child
                        pending.extend(child.get_child_at_index(index)
                                       for index in range(min(child.get_child_count(), 16))
                                       if child.get_child_at_index(index) is not None)
                except GLib.Error:
                    continue
            return None
        filename = wait_for(native_filename, "populated native filename field")
        assert filename.get_component_iface().grab_focus()
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "--delay", "0", str(self.source))
        wait_for(lambda: Atspi.Text.get_text(filename, 0, -1) == str(self.source), "native filename input")
        confirm = wait_for(lambda: named("Open", Atspi.Role.PUSH_BUTTON), "native file picker Open")
        assert confirm.get_action_iface().do_action(0)
        try:
            wait_for(lambda: not picker(), "native file selection")
        except RuntimeError:
            for node in nodes():
                try:
                    if node.get_role() in (Atspi.Role.ENTRY, Atspi.Role.TEXT, Atspi.Role.PUSH_BUTTON, Atspi.Role.ALERT):
                        value = Atspi.Text.get_text(node, 0, -1) if node.get_role() in (Atspi.Role.ENTRY, Atspi.Role.TEXT) else ""
                        print("Picker diagnostic:", node.get_role_name(), repr(node.get_name()), repr(value),
                              "enabled", node.get_state_set().contains(Atspi.StateType.SENSITIVE))
                except (GLib.Error, TypeError):
                    continue
            raise
        wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$") == wheel, "picked native wheel")
        wait_for(lambda: xdo("getwindowfocus") == wheel, "picked wheel focus")
        xdo("key", "1")
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "picked conversion commit")
        wait_for(lambda: len(list(self.root.glob("*.webp"))) == 1, "picked WebP output")

        activate_main()
        page_focus()
        xdo("key", "ctrl+r")
        outputs = wait_for(lambda: list(self.root.glob("*.webp")) if len(list(self.root.glob("*.webp"))) == 2 else None,
                           "native remembered-action repeat")
        for output in outputs:
            with Image.open(output) as decoded:
                decoded.load()
                assert decoded.format == "WEBP" and decoded.size == (23, 17)
        assert hashlib.sha256(self.source.read_bytes()).digest() == self.digest

        # A focused control keeps its ordinary Space activation rather than
        # opening the wheel. The page-level Space shortcut still works.
        settings_tab = wait_for(lambda: named("Settings", Atspi.Role.PAGE_TAB), "Settings tab")
        assert settings_tab.get_component_iface().grab_focus()
        xdo("key", "space")
        time.sleep(0.15)
        assert not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$")
        page_focus()
        xdo("key", "space")
        wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$") == wheel, "remembered selection wheel")
        wait_for(lambda: xdo("getwindowfocus") == wheel, "remembered wheel focus")
        xdo("key", "Escape")
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "remembered wheel cancel")

        self.source.unlink()
        activate_main()
        page_focus()
        xdo("key", "ctrl+r")
        wait_for(lambda: self.error_visible("no longer readable"), "stale repeat rejection")
        assert set(self.root.glob("*.webp")) == set(outputs)

        fill("Open files", "<Ctrl>r")
        wait_for(lambda: self.error_visible('bound to both "Open files" and "Repeat last action"'),
                 "shortcut conflict explanation")
        wait_for(lambda: save_enabled(False), "conflicting shortcut blocked Save")
        fill("Open files", "<Ctrl>")
        wait_for(lambda: self.error_visible("is not a valid accelerator"), "invalid shortcut explanation")
        wait_for(lambda: save_enabled(False), "invalid shortcut blocked Save")
        fill("Open files", "<Ctrl><Shift>p")
        save = wait_for(lambda: save_enabled(True), "valid shortcut Save")
        assert save.get_action_iface().do_action(0)
        wait_for(lambda: tomllib.loads(self.config.read_text())["shortcuts"].get("open_files") == "<Ctrl><Shift>p",
                 "saved legacy shortcut alias")
        stored = tomllib.loads(self.config.read_text())["shortcuts"]
        assert "open" not in stored and stored["custom_reserved"] == "<Ctrl>z"
        time.sleep(0.2)
        cancelled_picker(opened_picker("ctrl+shift+p"))

        activate_main()
        fill("Open files", "<Ctrl><Shift>j")
        xdo("key", "Escape")
        assert main_visible(), "Escape in a text field closed the window instead of leaving the field"
        xdo("key", "Escape")
        wait_for(lambda: not main_visible(), "configured Cancel discards and hides")
        assert tomllib.loads(self.config.read_text())["shortcuts"]["open_files"] == "<Ctrl><Shift>p"
        cli("--settings")
        activate_main()
        field = wait_for(lambda: self.entry("Open files"), "discarded shortcut draft")
        assert Atspi.Text.get_text(field, 0, -1) == "<Ctrl><Shift>p"
        page_focus()
        xdo("key", "Escape")
        wait_for(lambda: not main_visible(), "fresh Cancel after reopen")
        print("PASS: native local Settings/Open files/Open wheel/Repeat/Cancel shortcuts, modal and hide/reopen key reuse, text/control guards, stale-input rejection, shortcut validation, saved legacy aliases and unknown entries, independent output decode and source hash")
