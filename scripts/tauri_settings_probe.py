"""Real-control coverage of the Tauri Settings view on a private display.

Driven from smoke-tauri.py --check-settings after the basic Save/Cancel/Reset flow. Every
interaction is a real AT-SPI action or an xdotool key into the focused WebKit control; results
are read back from the private settings.toml and, after a close-to-tray/tray-Open cycle, from the
re-mounted controls. Nothing here inspects pixels, injects DOM or app state, or changes settings
semantics. Ranges, defaults and option order come from crates/entropy-core/src/config.rs and
crates/entropy-tauri/ui/src/components/app/SettingsView.tsx.
"""

from __future__ import annotations

from pathlib import Path
import subprocess
import time
import tomllib

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

# Seed written before launch by smoke-tauri.py (see SEED). The legacy GTK-only keys and the
# unknown shortcut entry must survive every unrelated Tauri save.
SEED = """wheel_mode = "toggle"
sticky_keys_mode = true

[shortcuts]
open_files = "<Ctrl>o"
settings = "<Ctrl>comma"
quit = "<Ctrl>q"
wheel_toggle = "space"
history = "<Ctrl>h"
custom_reserved = "<Ctrl>z"
"""

# entropy_core::config::Settings::default(), minus onboarding_completed/triggers_paused/shortcuts.
DEFAULTS = {
    "theme": "system", "accent_color": "#3157D5", "text_color": "#171A23",
    "heading_font": "serif", "body_font": "sans", "wheel_mode": "hold",
    "conversion_modifier": "shift", "tools_modifier": "control", "actions_modifier": "alt",
    "wheel_size": 320, "hold_delay_ms": 350, "sticky_keys_mode": False,
    "conversion_enabled": True, "tools_enabled": True, "actions_enabled": True,
    "autostart_enabled": False, "select_hold_enabled": True, "drag_trigger_enabled": True,
    "drag_distance_threshold_px": 16, "drag_hover_delay_ms": 250, "output_directory": "",
    "collision_policy": "rename", "compression_preset": "balanced", "concurrency": 4,
    "animations_enabled": True, "history_enabled": True, "history_limit": 1000,
    "notifications_enabled": True,
}
DEFAULT_OPACITY = 0.96

SWITCH_ROLE_NAMES = {"check box", "toggle button", "switch"}
MODIFIERS = ["Shift", "Ctrl", "Alt"]
MODIFIER_IDS = {"Shift": "shift", "Ctrl": "control", "Alt": "alt"}
PRESETS = ["Fast", "Balanced", "Maximum"]
COLLISIONS = ["Rename the new file", "Skip it", "Ask me"]
KIND_LABELS = ["Images", "Video", "Audio", "PDF", "Documents", "Presentations",
               "Spreadsheets", "Subtitles", "Archives", "Folders", "Other files"]
TOGGLES = [
    ("Animate the wheel", "animations_enabled"),
    ("Open on modifier hold", "select_hold_enabled"),
    ("Open while dragging", "drag_trigger_enabled"),
    ("Keep job history", "history_enabled"),
    ("Notifications", "notifications_enabled"),
    ("Convert", "conversion_enabled"),
    ("Tools", "tools_enabled"),
    ("Actions", "actions_enabled"),
]
# (label, key, minimum, maximum, independent real-key edit cases).
NUMBERS = [
    ("Hold delay (ms)", "hold_delay_ms", 150, 1000,
     [[("type", "300")], [("type", "5")], [("type", "9999")], [("down", 8)]]),
    ("Drag distance (px)", "drag_distance_threshold_px", 4, 64,
     [[("type", "1")], [("type", "99")], [("type", "7"), ("up", 3)]]),
    ("Drag hover delay (ms)", "drag_hover_delay_ms", 100, 1000,
     [[("type", "275")], [("type", "5")], [("type", "9999")], [("down", 5)]]),
    ("Parallel jobs", "concurrency", 1, 64,
     [[("type", "0")], [("type", "999")], [("back", 1)], [("type", "12")]]),
    ("History limit", "history_limit", 1, 100000,
     [[("type", "0")], [("type", "999999")], [("back", 1)], [("type", "5000"), ("up", 2)]]),
]


def clamp(value: int, low: int, high: int) -> int:
    return min(high, max(low, value))


class SettingsProbe:
    def __init__(self, xdotool: Path, config: Path, wait_for, cycle, scratch: Path):
        self.xdotool = xdotool
        self.config = config
        self.wait_for = wait_for
        self.cycle = cycle
        self.scratch = scratch
        self.legacy_expected = True

    # ---- accessibility plumbing -------------------------------------------------------
    def xdo(self, *args) -> str:
        return subprocess.run([str(self.xdotool), *args], check=True, text=True,
                              capture_output=True).stdout.strip()

    def key(self, name: str, times: int = 1) -> None:
        for _ in range(times):
            self.xdo("key", "--clearmodifiers", name)
            time.sleep(0.03)
        time.sleep(0.12)


    def walk(self):
        """Walk the private Settings surface, including WebKit's accessibility process."""
        stack = [Atspi.get_desktop(0)]
        visited = 0
        while stack and visited < 12000:
            node = stack.pop()
            visited += 1
            yield node
            try:
                count = min(node.get_child_count(), 256)
                kids = [node.get_child_at_index(index) for index in range(count)]
            except GLib.Error:
                continue
            stack.extend(reversed([kid for kid in kids if kid is not None]))

    @staticmethod
    def is_kind(node, kind: str) -> bool:
        role = node.get_role()
        if kind == "switch":
            return node.get_role_name() in SWITCH_ROLE_NAMES
        return {
            "slider": role == Atspi.Role.SLIDER,
            "spin": role in (Atspi.Role.SPIN_BUTTON, Atspi.Role.ENTRY, Atspi.Role.TEXT),
            "entry": role in (Atspi.Role.ENTRY, Atspi.Role.TEXT),
            "combo": role == Atspi.Role.COMBO_BOX,
            "button": role == Atspi.Role.PUSH_BUTTON,
            "tablist": role == Atspi.Role.PAGE_TAB_LIST,
            "tab": role == Atspi.Role.PAGE_TAB,
            "heading": role == Atspi.Role.HEADING,
        }[kind]

    def find(self, label: str, kind: str, exact: bool = False, within=None):
        for node in (within if within is not None else self.walk()):
            try:
                name = node.get_name() or ""
                if not (name == label or (not exact and name.startswith(label + " "))):
                    continue
                if not self.is_kind(node, kind):
                    continue
                if node.get_state_set().contains(Atspi.StateType.DEFUNCT):
                    continue
                return node
            except GLib.Error:
                continue
        return None

    def need(self, label: str, kind: str, exact: bool = False):
        return self.wait_for(lambda: self.find(label, kind, exact), f"{kind} {label}")

    @staticmethod
    def has_state(node, state) -> bool:
        return node.get_state_set().contains(state)

    def checked(self, label: str) -> bool:
        node = self.find(label, "switch")
        return node is not None and self.has_state(node, Atspi.StateType.CHECKED)

    def sensitive(self, label: str, kind: str) -> bool:
        node = self.find(label, kind)
        return node is not None and self.has_state(node, Atspi.StateType.ENABLED)

    def focus(self, node) -> None:
        component = node.get_component_iface()
        component.scroll_to(Atspi.ScrollType.ANYWHERE)
        if not component.grab_focus():
            raise RuntimeError(f"could not focus {node.get_name()}")
        time.sleep(0.1)

    def press(self, label: str, kind: str = "button") -> None:
        node = self.need(label, kind)
        if not node.get_action_iface().do_action(0):
            raise RuntimeError(f"could not activate {label}")

    def flip(self, label: str) -> None:
        node = self.need(label, "switch")
        if not node.get_action_iface().do_action(0):
            raise RuntimeError(f"could not toggle {label}")

    def seg(self, group: str, choice: str) -> None:
        def tab():
            tabs = self.find(group, "tablist", exact=True)
            return self.find(choice, "tab", exact=True, within=self.subtree(tabs)) if tabs else None
        node = self.wait_for(tab, f"{group}: {choice}")
        self.focus(node)
        self.key("space")

    def seg_selected(self, group: str, choice: str) -> bool:
        tabs = self.find(group, "tablist", exact=True)
        node = self.find(choice, "tab", exact=True, within=self.subtree(tabs)) if tabs else None
        return node is not None and self.has_state(node, Atspi.StateType.SELECTED)

    @staticmethod
    def subtree(root):
        stack = [root]
        while stack:
            node = stack.pop()
            yield node
            try:
                kids = [node.get_child_at_index(i) for i in range(min(node.get_child_count(), 64))]
            except GLib.Error:
                continue
            stack.extend(reversed([kid for kid in kids if kid is not None]))

    def selected_option(self, combo):
        for node in self.subtree(combo):
            try:
                if node is not combo and node.get_name() and (
                    self.has_state(node, Atspi.StateType.SELECTED) or self.has_state(node, Atspi.StateType.CHECKED)
                ):
                    return node.get_name()
            except GLib.Error:
                continue
        return None

    def choose_option(self, label: str, option: str, options: list[str]) -> None:
        """Keyboard-select an option of a closed native <select>; verified through the saved file."""
        combo = self.need(label, "combo")
        self.focus(combo)
        self.key("Home")
        self.key("Down", options.index(option))
        shown = self.selected_option(combo)
        if shown is not None and shown != option:
            raise RuntimeError(f"{label}: keyboard selected {shown!r}, wanted {option!r}")

    def alert_visible(self, fragment: str) -> bool:
        for node in self.walk():
            try:
                if fragment in (node.get_name() or ""):
                    return True
                if node.get_text_iface() is not None and fragment in Atspi.Text.get_text(node, 0, -1):
                    return True
            except GLib.Error:
                continue
        return False

    def text_attributes(self, node):
        try:
            result = Atspi.Text.get_text_attributes(node, 0)
            attrs = result[0] if isinstance(result, tuple) else result
            return dict(attrs) if attrs else None
        except (GLib.Error, TypeError):
            return None

    def leaf_with_text(self, fragment: str):
        best = None
        for node in self.walk():
            try:
                if node.get_text_iface() is None:
                    continue
                text = Atspi.Text.get_text(node, 0, -1)
                if fragment in text and (best is None or len(text) < best[0]):
                    best = (len(text), node)
            except GLib.Error:
                continue
        return best[1] if best else None

    # ---- persisted state --------------------------------------------------------------
    def saved(self) -> dict:
        return tomllib.loads(self.config.read_text())

    def button(self, label: str, enabled: bool | None = None):
        node = self.find(label, "button", exact=True)
        if node is None:
            return None
        if enabled is not None and self.has_state(node, Atspi.StateType.ENABLED) != enabled:
            return None
        return node

    def clean(self) -> None:
        self.wait_for(lambda: self.button("Save", False), "Save disabled while the draft equals the saved file")

    def invariants(self) -> None:
        saved = self.saved()
        shortcuts = saved["shortcuts"]
        assert shortcuts.get("custom_reserved") == "<Ctrl>z", f"unknown shortcut entry lost: {shortcuts}"
        assert shortcuts.get("quit") == "<Ctrl>q" and shortcuts.get("history") == "<Ctrl>h", shortcuts
        assert shortcuts.get("open_files") == "<Ctrl>o" and shortcuts.get("wheel_toggle") == "space", shortcuts
        assert "open" not in shortcuts and "wheel" not in shortcuts, f"legacy alias duplicated: {shortcuts}"
        if self.legacy_expected:
            assert saved["wheel_mode"] == "toggle" and saved["sticky_keys_mode"] is True, (
                "GTK-only wheel_mode/sticky_keys_mode were not carried through the Tauri save"
            )

    def commit(self, check, description: str) -> None:
        save = self.wait_for(lambda: self.button("Save", True), f"{description}: Save enabled")
        assert save.get_action_iface().do_action(0), description
        self.wait_for(lambda: check(self.saved()), f"{description}: persisted in settings.toml")
        self.clean()
        self.invariants()

    def rejected(self, fragment: str, key: str, expected, description: str) -> None:
        save = self.wait_for(lambda: self.button("Save", True), f"{description}: Save enabled")
        before = self.config.read_bytes()
        assert save.get_action_iface().do_action(0), description
        self.wait_for(lambda: self.alert_visible(fragment), f"{description}: error shown")
        assert self.config.read_bytes() == before, f"{description}: rejected draft changed the file"
        assert self.saved()[key] == expected
        assert self.button("Save", True) is not None, f"{description}: draft was lost after rejection"

    def cancel(self) -> None:
        self.press("Cancel")
        self.clean()

    # ---- number inputs ----------------------------------------------------------------
    def apply_number_step(self, label: str, node, value: int, low: int, high: int, step) -> int:
        kind, argument = step
        self.focus(node)
        if kind == "type":
            self.key("ctrl+a")
            self.xdo("type", "--clearmodifiers", "--delay", "20", argument)
            return clamp(int(argument), low, high)
        if kind == "back":
            text = str(value)[:-argument]
            self.key("End")
            self.key("BackSpace", argument)
            return clamp(int(text or "0"), low, high)
        self.key("Up" if kind == "up" else "Down", argument)
        return clamp(value + (argument if kind == "up" else -argument), low, high)

    def numbers(self) -> None:
        for label, key, low, high, cases in NUMBERS:
            value = self.saved()[key]
            assert low <= value <= high, (key, value)
            for steps in cases:
                node = self.need(label, "spin")
                expected = value
                for step in steps:
                    expected = self.apply_number_step(label, node, expected, low, high, step)
                self.key("Tab")  # Blur commits the displayed bounded value.
                assert expected != value, f"{label} case is not a change: {steps}"
                self.commit(lambda s, k=key, e=expected: s[k] == e, f"{label} {steps} -> {expected}")
                value = expected
                assert low <= self.saved()[key] <= high
        print("PASS: hold delay, drag distance, drag hover delay, parallel jobs and history limit: typed, Backspace and arrow edits clamp to the core ranges and persist")

    # ---- sliders ----------------------------------------------------------------------
    def sliders(self) -> None:
        def named(prefix, text):
            node = self.find(prefix, "slider")
            return node is not None and (node.get_name() or "") == text

        size = self.need("Size", "slider")
        self.focus(size)
        self.key("End")
        self.wait_for(lambda: named("Size", "Size (440px)"), "wheel size maximum")
        self.key("Home")
        self.wait_for(lambda: named("Size", "Size (240px)"), "wheel size minimum")
        self.key("Right", 3)
        self.wait_for(lambda: named("Size", "Size (270px)"), "wheel size 10px steps")
        opacity = self.need("Opacity", "slider")
        self.focus(opacity)
        self.key("End")
        self.wait_for(lambda: named("Opacity", "Opacity (100%)"), "opacity maximum")
        self.key("Home")
        self.wait_for(lambda: named("Opacity", "Opacity (65%)"), "opacity minimum")
        self.key("Right", 5)
        self.wait_for(lambda: named("Opacity", "Opacity (70%)"), "opacity 1% steps")
        self.commit(lambda s: s["wheel_size"] == 270 and abs(s["wheel_opacity"] - 0.70) < 0.006,
                    "wheel size and opacity")
        print("PASS: wheel size/opacity sliders reach exactly 240-440px and 65-100% by keyboard and persist")

    # ---- switches ---------------------------------------------------------------------
    def toggles(self) -> None:
        before = {key: self.saved()[key] for _, key in TOGGLES}
        for label, key in TOGGLES:
            self.wait_for(lambda l=label, k=key: self.checked(l) == before[k], f"{label} reflects saved file")
        # An edit undone by hand leaves nothing to save.
        self.flip("Animate the wheel")
        self.wait_for(lambda: self.button("Save", True), "dirty after one toggle")
        self.flip("Animate the wheel")
        self.clean()
        # Cancel restores every switch.
        for label, _ in TOGGLES:
            self.flip(label)
        for label, key in TOGGLES:
            self.wait_for(lambda l=label, k=key: self.checked(l) == (not before[k]), f"draft {label}")
        unchanged = self.config.read_bytes()
        self.cancel()
        assert self.config.read_bytes() == unchanged, "Cancel rewrote settings.toml"
        for label, key in TOGGLES:
            self.wait_for(lambda l=label, k=key: self.checked(l) == before[k], f"cancel restores {label}")
        # Save every flip, then prove the re-mounted controls read the file back.
        for label, _ in TOGGLES:
            self.flip(label)
        self.commit(lambda s: all(s[k] == (not before[k]) for _, k in TOGGLES), "all switches flipped")
        self.cycle()
        self.wait_for(lambda: self.find("Animate the wheel", "switch") is not None, "Settings after reopen")
        for label, key in TOGGLES:
            self.wait_for(lambda l=label, k=key: self.checked(l) == (not before[k]), f"reopen shows {label}")
        for label, _ in TOGGLES:
            self.flip(label)
        self.commit(lambda s: all(s[k] == before[k] for _, k in TOGGLES), "all switches restored")
        print("PASS: animations, both wheel triggers, history, notifications and the three category switches: draft, undo-by-hand, Cancel, Save and reopen")

    def pause(self) -> None:
        # Pause is disabled whenever the draft has both wheel triggers off (wheelTriggers in SettingsView).
        if not self.checked("Open on modifier hold"):
            self.flip("Open on modifier hold")
        if not self.checked("Open while dragging"):
            self.flip("Open while dragging")
        self.commit(lambda s: s["select_hold_enabled"] and s["drag_trigger_enabled"], "both wheel triggers on")
        assert self.sensitive("Pause wheel triggers", "switch")
        self.flip("Open on modifier hold")
        self.flip("Open while dragging")
        self.wait_for(lambda: not self.sensitive("Pause wheel triggers", "switch"),
                      "Pause disabled with both triggers off in the draft")
        self.flip("Open while dragging")
        self.wait_for(lambda: self.sensitive("Pause wheel triggers", "switch"), "Pause enabled with one trigger")
        self.cancel()
        # Pause is live: it writes the file immediately, never dirties the draft, and survives Cancel.
        assert self.saved()["triggers_paused"] is False
        self.flip("Pause wheel triggers")
        self.wait_for(lambda: self.saved()["triggers_paused"] is True, "Pause persisted without Save")
        self.wait_for(lambda: self.checked("Pause wheel triggers"), "Pause switch follows the backend")
        self.clean()
        self.flip("Animate the wheel")
        self.cancel()
        assert self.saved()["triggers_paused"] is True, "Cancel undid the live Pause"
        self.flip("Pause wheel triggers")
        self.wait_for(lambda: self.saved()["triggers_paused"] is False, "Resume persisted")
        self.wait_for(lambda: not self.checked("Pause wheel triggers"), "Pause switch cleared")
        print("PASS: Pause wheel triggers is disabled with both triggers off, is live (no Save), and is untouched by Cancel")

    # ---- selects ----------------------------------------------------------------------
    def modifiers(self) -> None:
        rows = [("Convert modifier", "conversion_modifier"), ("Tools modifier", "tools_modifier"),
                ("Actions modifier", "actions_modifier")]
        saved = self.saved()
        assert [saved[k] for _, k in rows] == ["shift", "control", "alt"], "modifier defaults"
        # Duplicate modifiers are rejected by the core on Save; the draft stays editable.
        self.choose_option("Convert modifier", "Ctrl", MODIFIERS)
        self.rejected("settings validation failed", "conversion_modifier", "shift", "duplicate modifier")
        self.cancel()
        self.wait_for(lambda: not self.alert_visible("settings validation failed"), "Cancel clears the error")
        for (label, _), want in zip(rows, ["Ctrl", "Alt", "Shift"]):
            self.choose_option(label, want, MODIFIERS)
        self.commit(lambda s: [s[k] for _, k in rows] == ["control", "alt", "shift"], "rotated modifiers")
        print("PASS: category modifiers: duplicate rejection keeps the file and the draft, Cancel clears it, a valid rotation persists")

    def processing(self) -> None:
        self.choose_option("Compression", "Fast", PRESETS)
        self.commit(lambda s: s["compression_preset"] == "fast", "compression Fast")
        self.choose_option("Compression", "Maximum", PRESETS)
        self.commit(lambda s: s["compression_preset"] == "max", "compression Maximum")
        self.choose_option("If a file already exists", "Skip it", COLLISIONS)
        self.commit(lambda s: s["collision_policy"] == "skip", "collision skip")
        self.choose_option("If a file already exists", "Ask me", COLLISIONS)
        self.commit(lambda s: s["collision_policy"] == "ask", "collision ask")
        self.cycle()
        for label, option in (("Compression", "Maximum"), ("If a file already exists", "Ask me")):
            combo = self.need(label, "combo")
            shown = self.selected_option(combo)
            assert shown in (None, option), f"{label} reopened as {shown!r}"
        print("PASS: compression preset and all three collision policies persist (Ask is Tauri-only; GTK shows Ask as Rename)")

    def output_directory(self) -> None:
        directory = self.scratch / "settings-output"
        directory.mkdir(exist_ok=True)
        entry = self.need("Output folder", "entry")
        self.focus(entry)
        self.key("ctrl+a")
        self.xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        self.commit(lambda s: s["output_directory"] == str(directory), "typed output folder")
        assert list(directory.iterdir()) == [], "saving a folder setting wrote into it"
        entry = self.need("Output folder", "entry")
        self.focus(entry)
        self.key("ctrl+a")
        self.key("BackSpace")
        self.commit(lambda s: s["output_directory"] == "", "cleared output folder")
        print("PASS: output folder typed path and clearing persist verbatim (no core validation exists for it, as in GTK)")

    # ---- appearance -------------------------------------------------------------------
    def family(self, kind: str):
        node = (self.find("General", "heading") if kind == "heading"
                else self.leaf_with_text("Changes preview live and apply when you press Save."))
        attrs = self.text_attributes(node) if node is not None else None
        return None if attrs is None else (attrs.get("family-name"), attrs.get("fg-color"))

    def theme_and_fonts(self) -> None:
        self.seg("Theme", "Light")
        self.commit(lambda s: s["theme"] == "light", "Light theme")
        self.seg("Theme", "Dark")
        # Known pre-existing: the default text colour #171A23 fails the core's contrast check on the
        # dark surface, so Dark cannot be saved without choosing a lighter text colour first.
        self.rejected("settings validation failed", "theme", "light", "Dark theme with default text colour")
        self.cancel()
        self.wait_for(lambda: self.seg_selected("Theme", "Light"), "Cancel restores Light")
        self.seg("Theme", "System")
        self.commit(lambda s: s["theme"] == "system", "System theme")

        self.seg("Heading font", "Mono")
        self.seg("Body font", "Sans")
        self.commit(lambda s: s["heading_font"] == "mono" and s["body_font"] == "sans", "mono heading, sans body")
        first = (self.family("heading"), self.family("body"))
        self.seg("Heading font", "Serif")
        self.seg("Body font", "Mono")
        self.commit(lambda s: s["heading_font"] == "serif" and s["body_font"] == "mono", "serif heading, mono body")
        second = (self.family("heading"), self.family("body"))
        if all(value is not None and value[0] for value in (*first, *second)):
            assert first[0][0] != second[0][0], f"heading family did not change: {first[0]} {second[0]}"
            assert first[1][0] != second[1][0], f"body family did not change: {first[1]} {second[1]}"
            print(f"PASS: AT-SPI text attributes follow saved fonts (heading {first[0][0]!r}->{second[0][0]!r}, body {first[1][0]!r}->{second[1][0]!r}); fg-color {second[1][1]!r}; not a visual check")
        else:
            print("NOTE: WebKit did not expose family-name text attributes; font application is persisted but not attribute-verified")
        print("PASS: theme Light/System persist, Dark with the default text colour is rejected without losing the draft, fonts persist independently")

    # ---- actions ----------------------------------------------------------------------
    def action_switches(self):
        """Toggles between the File type select and the Keyboard shortcuts heading, in document order."""
        found, inside = [], False
        for node in self.walk():
            try:
                name = node.get_name() or ""
                if not inside:
                    inside = node.get_role() == Atspi.Role.COMBO_BOX and name.startswith("File type")
                    continue
                if node.get_role() == Atspi.Role.HEADING and name == "Keyboard shortcuts":
                    break
                if self.is_kind(node, "switch"):
                    found.append(node)
            except GLib.Error:
                continue
        return found

    def visible_actions(self, kind_label: str, category: str):
        self.choose_option("File type", kind_label, KIND_LABELS)
        self.seg("Action category", category)
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            names = [node.get_name() for node in self.action_switches()]
            if names:
                return names
            time.sleep(0.15)
        return []

    def action_state(self, name: str):
        node = next((n for n in self.action_switches() if n.get_name() == name), None)
        return None if node is None else self.has_state(node, Atspi.StateType.CHECKED)

    def action_visibility(self) -> None:
        existing = self.saved()["hidden_wheel_actions"]
        combos = [("Video", "Video", "Convert"), ("PDF", "Pdf", "Tools"),
                  ("Folders", "Directory", "Actions"), ("Other files", "Unknown", "Actions")]
        hidden = []
        for kind_label, kind_id, category in combos:
            names = self.visible_actions(kind_label, category)
            if not names:
                print(f"NOTE: {kind_label}/{category} has no configurable actions")
                continue
            assert all(self.action_state(name) for name in names), f"{kind_label}/{category} not all visible by default"
            target = names[0]
            self.wait_for(lambda t=target: (n := next((x for x in self.action_switches() if x.get_name() == t), None))
                          is not None and n.get_action_iface().do_action(0), f"hide {target}")
            hidden.append((kind_label, kind_id, category, target, names))
        assert len(hidden) >= 2, "too few kinds had configurable actions to prove per-kind visibility"
        self.commit(lambda s: sorted(e["kind"] for e in s["hidden_wheel_actions"])
                    == sorted([e["kind"] for e in existing] + [kind for _, kind, *_ in hidden])
                    and all(entry in s["hidden_wheel_actions"] for entry in existing),
                    "per-kind hidden actions preserve earlier choices")
        self.cycle()
        for kind_label, kind_id, category, target, names in hidden:
            self.visible_actions(kind_label, category)
            self.wait_for(lambda t=target: self.action_state(t) is False, f"{kind_label}: {target} stays hidden after reopen")
            for other in names[1:]:
                assert self.action_state(other) is True, f"{kind_label}: {other} was hidden too"
        for kind_label, kind_id, category, target, names in hidden:
            self.visible_actions(kind_label, category)
            self.wait_for(lambda t=target: (n := next((x for x in self.action_switches() if x.get_name() == t), None))
                          is not None and n.get_action_iface().do_action(0), f"show {target}")
        self.commit(lambda s: s["hidden_wheel_actions"] == existing, "restored actions preserve earlier choices")
        print(f"PASS: per-kind action visibility for {[h[0] for h in hidden]}: hide, Save, reopen, restore; other actions and earlier per-kind choices untouched")

    # ---- Reset All Settings, saved --------------------------------------------------------
    def reset_all(self) -> None:
        before = self.saved()
        self.press("Reset All Settings")
        self.wait_for(lambda: self.button("Save", True), "Reset leaves a draft to save")
        assert self.saved() == before, "Reset persisted without Save"
        self.legacy_expected = False
        preserved = before["shortcuts"]

        def check(saved):
            if any(saved[key] != value for key, value in DEFAULTS.items()):
                return False
            if abs(saved["wheel_opacity"] - DEFAULT_OPACITY) > 1e-9 or saved["hidden_wheel_actions"] != []:
                return False
            if saved["onboarding_completed"] != before["onboarding_completed"]:
                return False
            return saved["shortcuts"].get("custom_reserved") == preserved["custom_reserved"]

        self.commit(check, "Reset All Settings then Save")
        saved = self.saved()
        for key, value in DEFAULTS.items():
            assert saved[key] == value, f"{key}: {saved[key]!r} != default {value!r}"
        assert saved["shortcuts"]["quit"] == "<Ctrl>q" and saved["shortcuts"]["history"] == "<Ctrl>h"
        assert saved["shortcuts"]["settings"] == "<Ctrl>comma" and saved["shortcuts"]["wheel_toggle"] == "space"
        self.cycle()
        self.wait_for(lambda: self.checked("Open on modifier hold") and self.checked("Animate the wheel"),
                      "reopen shows defaults")
        print("PASS: Reset All Settings + Save writes every core default, resets wheel_mode/sticky_keys_mode, keeps quit/history/unknown shortcuts and onboarding state")

    # ---- documented gaps ---------------------------------------------------------------
    def gaps(self, *, native_pickers: bool = False) -> None:
        missing = []
        if self.find("Activation mode", "combo") is None:
            missing.append("Wheel > Activation mode (wheel_mode Hold/Toggle)")
        if self.find("Toggle-friendly controls", "switch") is None:
            missing.append("Wheel > Toggle-friendly controls (sticky_keys_mode)")
        if not self.alert_visible("AT-SPI") and not self.alert_visible("Global triggers"):
            missing.append("Desktop Triggers > Dolphin AT-SPI accessibility status row")
        for item in missing:
            print(f"GAP (GTK control with no Tauri equivalent): {item}")
        if not native_pickers:
            print("GAP (not driven): Accent/Text colour inputs open a native chooser; saved colour and text fg-color are not verified here")
            print("GAP (not driven): native Choose folder positive selection; only Cancel is covered")

    def desktop_status(self) -> None:
        def active():
            for group in self.walk():
                if (group.get_name() or "") != "Dolphin AT-SPI accessibility":
                    continue
                for node in self.subtree(group):
                    if node.get_name() == "Active":
                        return True
                    try:
                        if node.get_text_iface() is not None and Atspi.Text.get_text(node, 0, -1) == "Active":
                            return True
                    except GLib.Error:
                        continue
            return False

        self.wait_for(active, "reachable X11 accessibility bus reported Active")
        print("PASS: main-only bounded desktop status reports the real reachable X11 accessibility bus Active")

    def run(self, *, native_pickers: bool = False) -> None:
        self.clean()
        self.invariants()
        self.numbers()
        self.sliders()
        self.toggles()
        self.pause()
        self.modifiers()
        self.processing()
        self.output_directory()
        self.theme_and_fonts()
        self.action_visibility()
        if native_pickers:
            from tauri_settings_pickers import check_native_pickers
            check_native_pickers(self)
        self.reset_all()
        self.gaps(native_pickers=native_pickers)
