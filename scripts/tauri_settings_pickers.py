"""Native colour-chooser and folder-chooser coverage for the Tauri Settings view.

Called by SettingsProbe.run (scripts/tauri_settings_probe.py) before reset_all:

    check_native_pickers(probe)

`probe` is the live SettingsProbe. Everything here is a real AT-SPI action or an xdotool key into
the focused native window; results are read back from the private settings.toml and from the
re-mounted controls after the probe's close-to-tray/tray-Open cycle. No pixels, DOM or app state
are touched, and no widget coordinates or indices are guessed: every control is found by role and
accessible label. When a native dialog has a structure this script does not recognise, the dialog's
roles and labels are printed (bounded) and the check fails, so the labels can be refined from
runtime evidence instead of being skipped.

Colour choices are the real design tokens in crates/entropy-tauri/ui/src/styles/tokens.css (read
at run time, not copied), validated here with the core's own contrast rule (config.rs
Settings::validate: text >= 4.5:1 and accent >= 3:1 against the Light/Dark theme surface; System
is not checked):

    Light text   --glass-ink            Light accent  --blue (royal blue)
    Dark text    [data-theme=dark] --ink  Dark accent   --wheel-wedge-bottom
                 (the only accent token that clears 3:1 on both surfaces; the default #3157D5 and
                 royal blue #2447F5 are below 3:1 on the Dark surface, which is pre-existing and
                 not changed here)

check_native_folder_picker(probe) runs only the Output folder scenario of the same code. Folder
input is guarded: the chooser is identified by its unique X window (id, pid, WM_CLASS and window
type from xprop, AT-SPI role/children/pid), X input focus and the active window are asserted to be
it before every key and before EVERY typed fixture phase (plain Space on the main page opens the
app's own "Select files" picker; Space on the chooser's directory tree selects the current
directory and closes it).

The portal (xdg-desktop-portal-kde) can publish two same-name top-level "Choose output folder"
accessibles: an empty proxy (no children) and the actual dialog. The actual one is the same-name
node whose subtree is populated (OK and Cancel push buttons), preferring the node whose AT-SPI pid
is the X window's pid; the proxy is excluded and the wait is bounded. Its enabled, showing,
editable text node is focused through AT-SPI, set to the Unicode/space fixture and must read back
byte-exact; the Output folder field and settings file must be unchanged. The unique enabled
(default) "OK" push button is then pressed with the same press_in used for the colour dialogs. No
key sequence is assumed. If AT-SPI refuses set_text_contents the fixture is typed guarded instead
(chooser must hold X focus before every phase; plain Space on the main page opens the app's own
"Select files" picker). The chooser must then close and the page must show the directory.
Unexpected "Select files"/"Cannot open file"/other dialog windows fail the check with bounded X
and AT-SPI diagnostics.

This is not visual acceptance. fg-color is read from WebKit's AT-SPI text attributes on a heading
that inherits --ink; when WebKit does not expose it that is reported, never treated as a pass.
"""

from __future__ import annotations

from collections import deque
from pathlib import Path
import re
import shutil
import subprocess
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

TOKENS_CSS = Path(__file__).resolve().parent.parent / "crates/entropy-tauri/ui/src/styles/tokens.css"
# entropy_core::config::{LIGHT_SURFACE_HEX, DARK_SURFACE_HEX} and the two contrast minimums.
LIGHT_SURFACE = "#F7F8FC"
DARK_SURFACE = "#17191F"
MIN_TEXT = 4.5
MIN_ACCENT = 3.0

SKIP_WINDOWS = {"Entropy", "Entropy Wheel"}
ACCEPT_NAMES = {"Select", "OK", "Choose"}
CANCEL_NAMES = {"Cancel"}
FOLDER_TITLE = "Choose output folder"
THEME_LABELS = {"light": "Light", "dark": "Dark", "system": "System"}
NON_CONTROL_ROLES = {"label", "static", "paragraph", "section", "heading", "text", "footer", "document web"}
UNEXPECTED_DIALOG_NAMES = ("Select files", "Cannot open file")
DIALOG_ROLES = {"dialog", "file chooser", "alert"}


def luminance(value: str) -> float:
    def linear(channel: int) -> float:
        s = channel / 255
        return s / 12.92 if s <= 0.04045 else ((s + 0.055) / 1.055) ** 2.4
    r, g, b = (int(value[i:i + 2], 16) for i in (1, 3, 5))
    return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)


def contrast(a: str, b: str) -> float:
    high, low = sorted((luminance(a), luminance(b)), reverse=True)
    return (high + 0.05) / (low + 0.05)


def rgb(value: str) -> tuple[int, int, int]:
    return tuple(int(value[i:i + 2], 16) for i in (1, 3, 5))  # type: ignore[return-value]


def token_colours() -> dict[str, str]:
    css = TOKENS_CSS.read_text()

    def one(pattern: str, last: bool = False) -> str:
        found = re.findall(pattern, css, re.I)
        assert found, f"design token not found in tokens.css: {pattern}"
        return (found[-1] if last else found[0]).upper()

    colours = {
        "light_text": one(r"--glass-ink:\s*(#[0-9a-f]{6})"),
        "light_accent": one(r"--blue:[^;]*;\s*/\*\s*(#[0-9a-f]{6})"),
        "dark_text": one(r"--ink:\s*(#[0-9a-f]{6})", last=True),
        "dark_accent": one(r"--wheel-wedge-bottom:\s*(#[0-9a-f]{6})"),
    }
    # The chosen tokens must stay valid/invalid exactly where the scenarios assume.
    assert contrast(colours["light_text"], LIGHT_SURFACE) >= MIN_TEXT, colours
    assert contrast(colours["light_accent"], LIGHT_SURFACE) >= MIN_ACCENT, colours
    assert contrast(colours["dark_text"], DARK_SURFACE) >= MIN_TEXT, colours
    assert contrast(colours["dark_accent"], DARK_SURFACE) >= MIN_ACCENT, colours
    assert contrast(colours["dark_accent"], LIGHT_SURFACE) >= MIN_ACCENT, colours
    assert contrast(colours["light_text"], DARK_SURFACE) < MIN_TEXT, colours
    assert contrast(colours["dark_text"], LIGHT_SURFACE) < MIN_TEXT, colours
    return colours


def bounded(root, limit: int = 1500):
    """Breadth-first AT-SPI walk with hard node and fan-out caps."""
    queue, seen = deque([root]), 0
    while queue and seen < limit:
        node = queue.popleft()
        seen += 1
        yield node
        try:
            for index in range(min(node.get_child_count(), 128)):
                kid = node.get_child_at_index(index)
                if kid is not None:
                    queue.append(kid)
        except GLib.Error:
            continue


def role_of(node) -> str:
    try:
        return node.get_role_name() or ""
    except GLib.Error:
        return ""


def name_of(node) -> str:
    try:
        return node.get_name() or ""
    except GLib.Error:
        return ""


def has_state(node, state) -> bool:
    try:
        return node.get_state_set().contains(state)
    except GLib.Error:
        return False


def text_of(node) -> str | None:
    try:
        if node.get_text_iface() is None:
            return None
        return Atspi.Text.get_text(node, 0, -1)
    except GLib.Error:
        return None


class NativePickers:
    def __init__(self, probe):
        self.p = probe
        self.ink_exposed: bool | None = None
        self.notes: list[str] = []
        self.initial_dir: str = ""
        self.config_before: bytes = b""
        self.chooser_pid: str | None = None
        self.chooser_identity = "not captured yet"

    # ---- plumbing ---------------------------------------------------------------------------
    @staticmethod
    def poll(predicate, timeout: float = 5.0, interval: float = 0.1):
        deadline = time.monotonic() + timeout
        while True:
            while GLib.MainContext.default().pending():
                GLib.MainContext.default().iteration(False)
            try:
                value = predicate()
            except GLib.Error:
                value = None
            if value:
                return value
            if time.monotonic() >= deadline:
                return None
            time.sleep(interval)

    def toplevels(self):
        desktop = Atspi.get_desktop(0)
        try:
            count = min(desktop.get_child_count(), 64)
        except GLib.Error:
            return
        for index in range(count):
            try:
                app = desktop.get_child_at_index(index)
                if app is None:
                    continue
                for child in range(min(app.get_child_count(), 64)):
                    window = app.get_child_at_index(child)
                    if window is not None:
                        yield window
            except GLib.Error:
                continue

    @staticmethod
    def describe(node) -> str:
        flags = "".join(
            code for code, state in (("e", Atspi.StateType.ENABLED), ("s", Atspi.StateType.SHOWING),
                                     ("c", Atspi.StateType.CHECKED), ("S", Atspi.StateType.SELECTED),
                                     ("f", Atspi.StateType.FOCUSED), ("a", Atspi.StateType.ACTIVE))
            if has_state(node, state)
        )
        return f"{role_of(node)}|{name_of(node)!r}|{flags}"

    def dump(self, root, title: str, limit: int = 120) -> None:
        print(f"DIAGNOSTIC {title}: accessible labels/roles (role|name|states), at most {limit}:")
        for count, node in enumerate(bounded(root, 1500)):
            if count >= limit:
                print("  ...truncated")
                break
            print("  " + self.describe(node))

    def windows_summary(self) -> None:
        print("DIAGNOSTIC top-level accessible windows (role|name|states):")
        for window in self.toplevels():
            buttons = sorted({name_of(n) for n in bounded(window, 400) if role_of(n) == "push button"})
            print(f"  {self.describe(window)}| push buttons {buttons[:12]}")
            if name_of(window) == "Cannot open file":
                self.dump(window, "native file chooser error", 40)
        print(f"DIAGNOSTIC X windows: {self.focus_report()}")

    def fail(self, message: str, root=None):
        if root is not None:
            self.dump(root, message)
        self.windows_summary()
        raise RuntimeError(f"native picker check failed: {message}")

    def x_ids(self, *criteria: str) -> list[str]:
        try:
            return self.p.xdo("search", "--onlyvisible", *criteria).split()
        except subprocess.CalledProcessError:
            return []

    def x_name(self, window_id: str) -> str:
        try:
            return self.p.xdo("getwindowname", window_id)
        except subprocess.CalledProcessError:
            return ""

    def x_focus(self, window_id: str) -> None:
        self.p.xdo("windowactivate", "--sync", window_id)
        self.p.xdo("windowfocus", "--sync", window_id)

    def refocus_main(self) -> None:
        ids = self.x_ids("--name", "^Entropy$")
        if len(ids) == 1:
            self.x_focus(ids[0])

    # ---- colour inputs ----------------------------------------------------------------------
    def color_control(self, label: str):
        for node in self.p.walk():
            name = name_of(node)
            if not (name == label or name.startswith(label + " ")):
                continue
            if has_state(node, Atspi.StateType.DEFUNCT):
                continue
            if node.get_role() == Atspi.Role.COLOR_CHOOSER:
                return node
            if role_of(node) not in NON_CONTROL_ROLES and has_state(node, Atspi.StateType.FOCUSABLE):
                return node
        return None

    def need_control(self, label: str):
        node = self.poll(lambda: self.color_control(label), 8)
        if node is None:
            print(f"DIAGNOSTIC nodes named like {label!r}:")
            for candidate in self.p.walk():
                if label.lower() in name_of(candidate).lower():
                    print("  " + self.describe(candidate))
            self.fail(f"no focusable control labelled {label!r}")
        return node

    def current_hint(self, control) -> str | None:
        """Current colour if WebKit exposes it (name/description/attributes); not guaranteed."""
        pieces = [name_of(control)]
        try:
            pieces.append(control.get_description() or "")
            pieces.extend(f"{k}={v}" for k, v in (control.get_attributes() or {}).items())
        except GLib.Error:
            pass
        text = " ".join(pieces)
        match = re.search(r"#[0-9a-fA-F]{6}", text)
        if match:
            return match.group(0).upper()
        match = re.search(r"rgb\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)", text)
        return "#%02X%02X%02X" % tuple(int(g) for g in match.groups()) if match else None

    # ---- the native GTK colour chooser dialog -----------------------------------------------
    def find_color_dialog(self):
        for window in self.toplevels():
            try:
                name = name_of(window)
                if name in SKIP_WINDOWS:
                    continue
                nodes = list(bounded(window, 1500))
                buttons = {name_of(n) for n in nodes if role_of(n) == "push button"}
                if "Save" in buttons:
                    continue
                marker = any(n.get_role() == Atspi.Role.COLOR_CHOOSER for n in nodes) or "colo" in name.lower()
                if marker and buttons & CANCEL_NAMES and buttons & ACCEPT_NAMES:
                    return window
            except GLib.Error:
                continue
        return None

    def focus_dialog(self, dialog) -> None:
        try:
            pid = dialog.get_process_id()
        except GLib.Error:
            return
        wanted = name_of(dialog)
        candidates = [i for i in self.x_ids("--pid", str(pid)) if self.x_name(i) not in SKIP_WINDOWS]
        if wanted:
            named = [i for i in candidates if self.x_name(i) == wanted]
            candidates = named or candidates
        if len(candidates) == 1:
            self.x_focus(candidates[0])
        else:
            self.notes.append(f"colour dialog X window ambiguous ({len(candidates)} candidates); focus left as is")

    def press_in(self, root, names: set[str]) -> str | None:
        buttons = [
            node for node in bounded(root, 1500)
            if role_of(node) == "push button" and name_of(node) in names
            and has_state(node, Atspi.StateType.ENABLED)
        ]
        default_state = getattr(Atspi.StateType, "IS_DEFAULT", None)
        defaults = [node for node in buttons if has_state(node, default_state)] if default_state is not None else []
        candidates = defaults if len(defaults) == 1 else buttons
        if len(candidates) != 1:
            return None
        node = candidates[0]
        action = node.get_action_iface()
        return name_of(node) if action is not None and action.get_n_actions() > 0 and action.do_action(0) else None

    def open_picker(self, label: str):
        control = self.need_control(label)
        self.p.focus(control)
        dialog = None
        for how in ("Return", "action", "space"):
            if how == "Return":
                self.p.key("Return")
            elif how == "action":
                action = control.get_action_iface()
                if action is None or action.get_n_actions() == 0:
                    continue
                action.do_action(0)
            else:
                self.p.key("space")
            dialog = self.poll(self.find_color_dialog, 4)
            if dialog is not None:
                self.notes.append(f"{label} chooser opened via {how}")
                break
        if dialog is None:
            self.fail(f"{label}: no recognisable native colour chooser (Cancel + Select buttons, colour chooser role) appeared")
        self.focus_dialog(dialog)
        nodes = list(bounded(dialog, 1500))
        buttons = sorted(name_of(n) for n in nodes if role_of(n) == "push button" and name_of(n))
        sliders = sorted(name_of(n) or "(unnamed)" for n in nodes if role_of(n) == "slider")
        swatches = sum(1 for n in nodes if role_of(n) == "radio button")
        print(f"      {label} chooser: window {name_of(dialog)!r}, buttons {buttons[:16]}, "
              f"{swatches} selectable swatches, sliders {sliders}")
        return dialog

    def editor_entry(self, dialog):
        for node in bounded(dialog, 1500):
            if role_of(node) in ("text", "entry") and has_state(node, Atspi.StateType.SHOWING):
                text = text_of(node)
                if text is not None and re.fullmatch(r"#[0-9a-fA-F]{6}", text.strip()):
                    return node
        return None

    def custom_button(self, dialog):
        """The palette's '+' swatch; its label is expected to mention 'custom' (confirm at runtime)."""
        for node in bounded(dialog, 1500):
            name = name_of(node)
            if role_of(node) == "push button" and "custom" in name.lower() and ":" not in name:
                action = node.get_action_iface()
                if action is not None and action.get_n_actions() > 0:
                    return node
        return None

    def enter_hex(self, dialog, value: str, typed: str | None = None) -> None:
        entry = self.editor_entry(dialog)
        if entry is None:
            plus = self.custom_button(dialog)
            if plus is None:
                self.fail("colour chooser exposes neither a hex entry nor a custom-colour button", dialog)
            self.p.focus(plus)
            self.p.key("Return")  # The palette's accessibility click selects; Return activates its editor.
            entry = self.poll(lambda: self.editor_entry(dialog), 4)
            if entry is None:
                self.fail("colour chooser editor did not show a hex entry after the custom-colour button", dialog)
        self.focus_dialog(dialog)
        self.p.focus(entry)
        self.p.key("ctrl+a")
        self.p.xdo("type", "--clearmodifiers", "--delay", "30", typed or value)
        self.p.key("Tab")  # Focus-out applies the typed hex in GtkColorEditor; Return could accept the dialog.
        shown = self.poll(lambda: (t := text_of(entry)) is not None and t.strip().upper() == value.upper(), 3)
        if not shown:
            self.fail(f"colour chooser hex entry shows {text_of(entry)!r}, wanted {value}", dialog)

    def close_picker(self, dialog, names: set[str], description: str) -> None:
        pressed = self.press_in(dialog, names)
        if pressed is None:
            self.fail(f"{description}: no enabled {sorted(names)} button in the colour chooser", dialog)
        if not self.poll(lambda: self.find_color_dialog() is None, 5):
            self.fail(f"{description}: colour chooser stayed open after {pressed!r}", dialog)
        self.refocus_main()

    def pick(self, label: str, value: str, lower: bool = False) -> None:
        dialog = self.open_picker(label)
        self.enter_hex(dialog, value, value.lower() if lower else value)
        self.close_picker(dialog, ACCEPT_NAMES, f"{label} accept")

    def cancel_pick(self, label: str, value: str) -> None:
        dialog = self.open_picker(label)
        self.enter_hex(dialog, value)
        self.close_picker(dialog, CANCEL_NAMES, f"{label} cancel")

    # ---- assertions on persisted/draft state ------------------------------------------------
    def assert_file(self, before: bytes, description: str) -> None:
        assert self.p.config.read_bytes() == before, f"{description}: settings.toml changed"

    def assert_draft_only(self, before: bytes, description: str) -> None:
        self.assert_file(before, description)
        self.p.wait_for(lambda: self.p.button("Save", True), f"{description}: Save enabled (draft dirty)")

    def assert_discarded(self, before: bytes, description: str) -> None:
        self.p.clean()
        self.assert_file(before, description)

    def ink(self):
        """RGB of the 'General' heading (inherits --ink) from AT-SPI, or None when not exposed."""
        found = self.p.family("heading")
        if found is None or not found[1]:
            return None
        numbers = re.findall(r"\d+(?:\.\d+)?", str(found[1]))
        return tuple(round(float(n)) for n in numbers[:3]) if len(numbers) >= 3 else None

    def expect_ink(self, value: str, description: str) -> None:
        want = rgb(value)
        got = self.poll(lambda: self.ink() == want or None, 4)
        current = self.ink()
        if current is None:
            if self.ink_exposed is not False:
                self.notes.append("WebKit does not expose fg-color for the General heading; --ink application is "
                                  "persisted/draft-checked only, not attribute-verified (not visual proof)")
            self.ink_exposed = False
            return
        self.ink_exposed = True
        assert got, f"{description}: exposed heading fg-color {current}, expected {want} ({value})"

    # ---- scenarios --------------------------------------------------------------------------
    def colours(self) -> None:
        p = self.p
        tokens = token_colours()
        initial = p.saved()
        initial_bytes = p.config.read_bytes()
        initial_theme = THEME_LABELS[initial["theme"]]
        print(f"      tokens: light text {tokens['light_text']}, light accent {tokens['light_accent']}, "
              f"dark text {tokens['dark_text']}, dark accent {tokens['dark_accent']}; "
              f"saved start theme={initial['theme']} text={initial['text_color']} accent={initial['accent_color']}")
        for label in ("Accent color", "Text color"):
            control = self.need_control(label)
            print(f"      control {label!r}: {self.describe(control)}")
        self.expect_ink(initial["text_color"], "saved text colour at start")

        # 1. Chooser Cancel leaves draft and file untouched for both inputs.
        for label, value in (("Text color", tokens["light_text"]), ("Accent color", tokens["light_accent"])):
            self.cancel_pick(label, value)
            self.assert_discarded(initial_bytes, f"{label} chooser Cancel")
            self.expect_ink(initial["text_color"], f"{label} chooser Cancel keeps text colour")
        print("PASS: native Accent/Text colour chooser Cancel (after typing a new hex) leaves the draft clean and settings.toml byte-identical")

        # 2. Light theme: accepting changes the draft only; Settings Cancel discards it.
        p.seg("Theme", "Light")
        self.pick("Text color", tokens["light_text"])
        self.pick("Accent color", tokens["light_accent"], lower=True)
        self.assert_draft_only(initial_bytes, "Light theme + chooser Accept")
        self.expect_ink(tokens["light_text"], "draft text colour previews live")
        p.cancel()
        self.assert_discarded(initial_bytes, "Settings Cancel after chooser Accept")
        p.wait_for(lambda: p.seg_selected("Theme", initial_theme), "Cancel restores the saved theme")
        self.expect_ink(initial["text_color"], "Settings Cancel restores text colour")
        print("PASS: chooser Accept changes the draft only (file untouched, Save enabled); Settings Cancel discards theme and both colours")

        # 3. Light theme saved, uppercase on disk, kept across close/reopen.
        p.seg("Theme", "Light")
        self.pick("Text color", tokens["light_text"])
        self.pick("Accent color", tokens["light_accent"], lower=True)
        p.commit(lambda s: s["theme"] == "light" and s["text_color"] == tokens["light_text"]
                 and s["accent_color"] == tokens["light_accent"], "Light theme with custom colours")
        saved = p.saved()
        assert re.fullmatch(r"#[0-9A-F]{6}", saved["text_color"]) and re.fullmatch(r"#[0-9A-F]{6}", saved["accent_color"]), saved
        self.expect_ink(tokens["light_text"], "saved Light text colour")
        self.reopen_keeps(tokens["light_text"], tokens["light_accent"], "Light")
        print(f"PASS: Light theme saves text {tokens['light_text']} and accent {tokens['light_accent']} (typed lowercase, persisted uppercase) and keeps them after close/reopen")

        # 4. Dark theme: core contrast validation still rejects the light-theme colours; a valid
        #    light text colour (dark --ink) plus a >=3:1 accent saves.
        p.seg("Theme", "Dark")
        p.rejected("settings validation failed", "theme", "light", "Dark theme with the Light-theme colours")
        self.pick("Text color", tokens["dark_text"])
        self.pick("Accent color", tokens["dark_accent"])
        p.commit(lambda s: s["theme"] == "dark" and s["text_color"] == tokens["dark_text"]
                 and s["accent_color"] == tokens["dark_accent"], "Dark theme with light text colour")
        self.expect_ink(tokens["dark_text"], "saved Dark text colour")
        self.reopen_keeps(tokens["dark_text"], tokens["dark_accent"], "Dark")
        print(f"PASS: Dark theme rejects the Light-theme colours, then saves light text {tokens['dark_text']} with accent {tokens['dark_accent']} and keeps them after close/reopen")

        # 5. The same light text is still invalid on the Light surface (validation unchanged).
        p.seg("Theme", "Light")
        p.rejected("settings validation failed", "theme", "dark", "Light theme with the Dark-theme text colour")
        p.cancel()
        p.wait_for(lambda: p.seg_selected("Theme", "Dark"), "Cancel restores Dark")
        self.expect_ink(tokens["dark_text"], "Cancel after rejection keeps Dark text colour")

        # 6. Restore the starting theme and colours through the choosers, then Save.
        p.seg("Theme", initial_theme)
        self.pick("Text color", initial["text_color"])
        self.pick("Accent color", initial["accent_color"])
        p.commit(lambda s: s["theme"] == initial["theme"] and s["text_color"] == initial["text_color"]
                 and s["accent_color"] == initial["accent_color"], "restored starting theme and colours")
        restored = p.saved()
        for key in initial:
            if key not in ("theme", "text_color", "accent_color"):
                assert restored.get(key) == initial[key], f"{key} changed while restoring: {restored.get(key)!r}"
        self.expect_ink(initial["text_color"], "restored text colour")
        print(f"PASS: {initial_theme} theme and colours {initial['text_color']}/{initial['accent_color']} restored through the native choosers; no other setting changed")

    def reopen_keeps(self, text: str, accent: str, theme: str) -> None:
        p = self.p
        before = p.config.read_bytes()
        p.cycle()
        p.wait_for(lambda: p.find("Animate the wheel", "switch") is not None, "Settings after reopen")
        self.assert_file(before, "close/reopen")
        p.clean()
        p.wait_for(lambda: p.seg_selected("Theme", theme), f"reopen shows {theme} theme")
        self.expect_ink(text, f"reopen keeps {theme} text colour")
        for label, want in (("Text color", text), ("Accent color", accent)):
            hint = self.current_hint(self.need_control(label))
            if hint is None:
                self.notes.append(f"colour input {label!r} exposes no current value through AT-SPI; reopen verified from settings.toml only")
            else:
                assert hint == want, f"{label} reopened as {hint}, expected {want}"

    # ---- X focus / identity guards: keys must reach the folder chooser, never the main page ---
    # The main page binds plain Space to "Open wheel", which (with no remembered selection) opens
    # the app's own "Select files" picker, so a Space typed while the main window has X focus is
    # not harmless. Every Space of the typed path is therefore preceded by a focus assertion.
    def x_try(self, *args: str) -> str | None:
        try:
            return self.p.xdo(*args)
        except subprocess.CalledProcessError:
            return None

    def x_describe(self, window_id: str | None) -> str:
        if not window_id:
            return "none"
        pid = self.x_try("getwindowpid", window_id)
        return (f"{window_id} name={self.x_try('getwindowname', window_id)!r} pid={pid}"
                f"(comm={self.proc_comm(pid)}) xprop[{self.x_props(window_id)}]")

    @staticmethod
    def proc_comm(pid: str | None) -> str:
        try:
            return Path(f"/proc/{int(pid)}/comm").read_text().strip()
        except (OSError, ValueError, TypeError):
            return "unknown"

    @staticmethod
    def x_props(window_id: str) -> str:
        """Bounded one-line xprop identity (xdotool has no class query)."""
        tool = shutil.which("xprop") or "/usr/bin/xprop"
        try:
            result = subprocess.run(
                [tool, "-id", window_id, "WM_CLASS", "_NET_WM_PID", "WM_TRANSIENT_FOR",
                 "_NET_WM_WINDOW_TYPE", "_NET_WM_STATE", "WM_STATE"],
                capture_output=True, text=True, timeout=3)
        except (OSError, subprocess.SubprocessError) as error:
            return f"xprop unavailable: {error}"
        lines = [" ".join(line.split()) for line in result.stdout.splitlines() if line.strip()]
        return "; ".join(lines) if lines else f"no properties (window gone or xprop rc={result.returncode})"

    def focus_report(self) -> str:
        return (f"X focus: {self.x_describe(self.x_try('getwindowfocus'))}; "
                f"X active: {self.x_describe(self.x_try('getactivewindow'))}; "
                f"visible {FOLDER_TITLE!r} windows: {[self.x_describe(i) for i in self.chooser_ids()]}; "
                f"visible 'Entropy' windows: {[self.x_describe(i) for i in self.x_ids('--name', '^Entropy$')]}")

    def record_chooser(self, chooser: str, window, phase: str) -> None:
        """Capture and print the chooser's X and AT-SPI identity (bounded) for later failure reports."""
        self.chooser_pid = self.x_try("getwindowpid", chooser)
        if window is None:
            exposed = "not exposed"
        else:
            try:
                children = window.get_child_count()
            except GLib.Error:
                children = "unreadable"
            try:
                atspi_pid = window.get_process_id()
            except GLib.Error:
                atspi_pid = "unreadable"
            try:
                parent = window.get_parent()
                application = name_of(parent) if parent is not None else "none"
            except GLib.Error:
                application = "unreadable"
            exposed = f"{self.describe(window)} children={children} pid={atspi_pid} application={application!r}"
        self.chooser_identity = (f"{phase}: X {self.x_describe(chooser)}; AT-SPI {exposed}; "
                                 f"X focus={self.x_try('getwindowfocus')} active={self.x_try('getactivewindow')}")
        print(f"DIAGNOSTIC folder chooser identity {self.chooser_identity}")

    def chooser_closed(self, chooser: str, phase: str) -> None:
        try:
            output = self.output_text()
        except Exception as error:  # diagnostics only: report, never mask the closure
            output = f"unreadable ({error})"
        try:
            saved = self.p.saved().get("output_directory")
            unchanged = self.p.config.read_bytes() == self.config_before
        except Exception as error:
            saved, unchanged = f"unreadable ({error})", "unknown"
        process = Path(f"/proc/{self.chooser_pid}").exists() if self.chooser_pid else "unknown"
        if isinstance(output, str) and not output.startswith("unreadable") and output != self.initial_dir:
            result = f"the chooser returned a selection to the page ({output!r})"
        else:
            result = ("no selection reached the page: the chooser was cancelled, errored, or its window/process "
                      "was destroyed (outcome not observable)")
        self.fail(f"folder chooser {chooser} vanished {phase}. Result: {result}; Output folder field {output!r} "
                  f"(before {self.initial_dir!r}); saved output_directory {saved!r}; settings file unchanged={unchanged}; "
                  f"chooser pid {self.chooser_pid} alive={process}; last recorded identity [{self.chooser_identity}]; "
                  f"stray dialogs {self.stray_dialogs(False)}")

    def require_chooser(self, chooser: str, phase: str, window=None) -> None:
        """The chooser window must still exist, then hold X focus, before anything is typed or pressed."""
        if chooser not in self.chooser_ids():
            self.chooser_closed(chooser, phase)
        self.require_focus(chooser, phase, window)

    @staticmethod
    def typing_phases(text: str) -> list[tuple[str, str]]:
        """Split a fixture path into ASCII runs (<=16 chars), single non-ASCII characters and Spaces."""
        phases: list[tuple[str, str]] = []
        for index, word in enumerate(text.split(" ")):
            if index:
                phases.append(("Space", " "))
            run = ""
            for char in word:
                if ord(char) < 128:
                    run += char
                    if len(run) == 16:
                        phases.append(("ASCII", run))
                        run = ""
                else:
                    if run:
                        phases.append(("ASCII", run))
                        run = ""
                    phases.append((f"non-ASCII U+{ord(char):04X}", char))
            if run:
                phases.append(("ASCII", run))
        return phases

    def focused_on(self, window_id: str) -> bool:
        if self.x_try("getwindowfocus") != window_id:
            return False
        active = self.x_try("getactivewindow")
        return active is None or active == window_id

    def require_focus(self, window_id: str, what: str, root=None, timeout: float = 1.5) -> None:
        if not self.poll(lambda: self.focused_on(window_id), timeout):
            self.fail(f"{what}: X input focus is not window {window_id}; {self.focus_report()}", root)

    def focus_window(self, window_id: str, what: str) -> None:
        try:
            self.x_focus(window_id)
        except subprocess.CalledProcessError as error:
            self.fail(f"{what}: {' '.join(error.cmd[1:])} failed: {(error.stderr or '').strip()!r}")
        self.require_focus(window_id, what, timeout=3)

    def focus_main(self, what: str) -> str:
        ids = self.poll(lambda: (found if len(found := self.x_ids("--name", "^Entropy$")) == 1 else None), 5)
        if ids is None:
            self.fail(f"{what}: expected exactly one visible 'Entropy' window; {self.focus_report()}")
        self.focus_window(ids[0], what)
        return ids[0]

    def stray_dialogs(self, allow_chooser: bool) -> list[str]:
        found = [f"X window {self.x_describe(i)}" for name in UNEXPECTED_DIALOG_NAMES
                 for i in self.x_ids("--name", f"^{name}$")]
        for window in self.toplevels():
            name = name_of(window)
            if name in SKIP_WINDOWS or (allow_chooser and name == FOLDER_TITLE):
                continue
            if role_of(window) in DIALOG_ROLES or name in UNEXPECTED_DIALOG_NAMES:
                found.append(f"AT-SPI {self.describe(window)}")
        return found

    def assert_no_stray(self, phase: str, allow_chooser: bool = False) -> None:
        found = self.stray_dialogs(allow_chooser)
        if found:
            self.fail(f"{phase}: unexpected native dialog(s) {found}")

    def chooser_editable(self, window):
        """The one enabled, showing, editable text node of the actual chooser (focused one if several)."""
        found = [
            node for node in bounded(window, 1500)
            if role_of(node) in ("text", "entry") and node.get_editable_text_iface() is not None
            and all(has_state(node, s) for s in (Atspi.StateType.EDITABLE, Atspi.StateType.ENABLED,
                                                 Atspi.StateType.SHOWING))
        ]
        focused = [node for node in found if has_state(node, Atspi.StateType.FOCUSED)]
        found = focused if len(focused) == 1 else found
        return found[0] if len(found) == 1 else None

    def type_guarded(self, chooser: str, text: str, window) -> None:
        """Type the fixture path phase by phase; the chooser must exist and hold focus before each phase."""
        phases = self.typing_phases(text)
        typed = ""
        for number, (kind, chunk) in enumerate(phases, 1):
            phase = f"before fixture phase {number}/{len(phases)} ({kind} {chunk!r}) after typing {typed!r}"
            self.require_chooser(chooser, phase, window)
            print(f"DIAGNOSTIC folder chooser typing phase {number}/{len(phases)}: {kind} {chunk!r}")
            self.p.xdo("type", "--clearmodifiers", "--delay", "25", "--", chunk)
            typed += chunk
            time.sleep(0.25 if kind.startswith("non-ASCII") else 0.08)

    # ---- output folder chooser ---------------------------------------------------------------
    def output_text(self) -> str | None:
        entry = self.p.find("Output folder", "entry")
        return (text_of(entry) or "") if entry is not None else None

    def chooser_ids(self) -> list[str]:
        return self.x_ids("--name", f"^{FOLDER_TITLE}$")

    def actual_chooser(self, chooser: str):
        """The populated same-name AT-SPI dialog (never the empty portal proxy), by pid when exposed."""
        pid = self.x_try("getwindowpid", chooser)

        def populated():
            found = []
            for window in self.toplevels():
                if name_of(window) != FOLDER_TITLE or has_state(window, Atspi.StateType.DEFUNCT):
                    continue
                buttons = {name_of(n) for n in bounded(window, 1500) if role_of(n) == "push button"}
                if {"OK", "Cancel"} <= buttons:
                    found.append(window)
            same_pid = [w for w in found if str(w.get_process_id()) == pid]
            found = same_pid or found
            return found[0] if len(found) == 1 else None

        window = self.poll(populated, 8)
        for candidate in self.toplevels():
            if name_of(candidate) == FOLDER_TITLE:
                print(f"DIAGNOSTIC same-name accessible {self.describe(candidate)} "
                      f"children={candidate.get_child_count()} pid={candidate.get_process_id()} (X pid {pid})")
        if window is None:
            self.fail(f"no unique populated {FOLDER_TITLE!r} accessible with OK and Cancel (X pid {pid}); "
                      f"{self.focus_report()}")
        return window

    def open_chooser(self, what: str) -> str:
        self.assert_no_stray(f"{what}: before opening the chooser")
        self.p.press("Choose folder")
        ids = self.p.wait_for(self.chooser_ids, "native output folder picker")
        if len(ids) != 1:
            self.fail(f"{what}: {len(ids)} visible X windows are named {FOLDER_TITLE!r}: {[self.x_describe(i) for i in ids]}")
        self.focus_window(ids[0], f"{what}: focusing the folder chooser")
        return ids[0]

    def folder(self) -> None:
        p = self.p
        initial_dir = p.saved()["output_directory"]
        before = p.config.read_bytes()
        shown = self.output_text()
        assert shown == initial_dir, f"Output folder field {shown!r} differs from saved {initial_dir!r}"

        # Cancel (also covered by smoke-tauri.py for the file; here the draft field is checked too).
        self.open_chooser("Cancel")
        p.key("Escape")
        p.wait_for(lambda: not self.chooser_ids(), "folder chooser cancelled")
        self.assert_no_stray("after folder chooser Cancel")
        self.focus_main("after folder chooser Cancel")
        self.assert_discarded(before, "folder chooser Cancel")
        assert self.output_text() == initial_dir, "folder chooser Cancel changed the field"

        # Positive selection of an existing private folder with spaces and non-ASCII characters.
        directory = p.scratch / "\u00fcn\u00ef pick \u6771\u4eac folder"
        directory.mkdir(exist_ok=True)
        wanted = str(directory)
        chooser = self.open_chooser("positive selection")
        window = self.actual_chooser(chooser)
        self.initial_dir, self.config_before = initial_dir, before
        self.record_chooser(chooser, window, "after opening")
        self.require_chooser(chooser, "before focusing the chooser line edit", window)
        self.assert_no_stray("after opening the chooser", allow_chooser=True)
        entry = self.chooser_editable(window)
        if entry is None:
            self.fail("the chooser does not expose exactly one enabled, showing, editable text node", window)
        component = entry.get_component_iface()
        if component is None or not component.grab_focus() or not self.poll(
                lambda: has_state(entry, Atspi.StateType.FOCUSED), 2):
            self.fail("the chooser line edit could not be focused through AT-SPI; nothing was typed", window)
        print(f"DIAGNOSTIC folder chooser line edit holds {text_of(entry)!r} before the fixture")
        if not Atspi.EditableText.set_text_contents(entry, wanted):
            self.require_chooser(chooser, "before typing the fixture", window)
            p.key("ctrl+a")
            self.type_guarded(chooser, wanted, window)
        time.sleep(0.3)
        self.require_chooser(chooser, "after entering the whole path", window)
        self.assert_no_stray("after entering the path", allow_chooser=True)
        assert self.output_text() == initial_dir, "typing in the chooser changed the Output folder field"
        assert p.config.read_bytes() == before, "typing in the chooser changed the settings file"
        typed = self.poll(lambda: value if (value := text_of(entry)) == wanted else None, 3)
        if typed != wanted:
            self.fail(f"chooser line edit reads back {text_of(entry)!r}, wanted exactly {wanted!r}", window)

        accept = self.press_in(window, {"OK"})
        if accept is None:
            self.fail("no unique enabled OK push button in the chooser; nothing was pressed", window)
        if not self.poll(lambda: chooser not in self.chooser_ids(), 6):
            self.fail(f"folder chooser stayed open after pressing {accept!r}; path was not accepted", window)
        self.assert_no_stray("after the folder chooser closed")
        self.focus_main("after the folder chooser closed")
        chosen = self.poll(lambda: value if (value := self.output_text()) and Path(value) == directory else None, 5)
        if chosen is None:
            self.fail(f"folder picker selected {self.output_text()!r}, expected directory {wanted!r}; "
                      f"stray dialogs: {self.stray_dialogs(False)}", window)
        self.assert_no_stray("after the chosen folder appeared")
        self.assert_draft_only(before, "folder chooser Select")
        p.commit(lambda s: s["output_directory"] == chosen, "chosen output folder")
        assert p.saved()["output_directory"] == chosen
        assert list(directory.iterdir()) == [], "saving a folder setting wrote into it"
        p.cycle()
        p.wait_for(lambda: p.find("Output folder", "entry") is not None, "Settings after reopen")
        p.wait_for(lambda: self.output_text() == chosen, "reopen shows the exact native chosen folder")
        assert p.saved()["output_directory"] == chosen
        self.assert_no_stray("after reopen")

        # Restore the starting value (typed into the text entry of the main window, which must hold X focus).
        self.focus_main("restoring the output folder")
        entry = p.need("Output folder", "entry")
        p.focus(entry)
        p.key("ctrl+a")
        if initial_dir:
            p.xdo("type", "--clearmodifiers", "--delay", "0", "--", initial_dir)
        else:
            p.key("BackSpace")
        p.commit(lambda s: s["output_directory"] == initial_dir, "restored output folder")
        self.assert_no_stray("after restoring the output folder")
        print(f"PASS: native folder chooser Cancel (Escape) then AT-SPI line edit exact readback and OK press, path "
              f"{chosen!r}: chooser held X focus, no stray dialog, correct empty directory, draft-only update, "
              f"Save persists the exact native path, reopen shows it, starting value restored")

    def run_folder(self) -> None:
        self.p.clean()
        self.folder()
        for note in dict.fromkeys(self.notes):
            print(f"NOTE: {note}")

    def run(self) -> None:
        self.p.clean()
        self.colours()
        self.folder()
        for note in dict.fromkeys(self.notes):
            print(f"NOTE: {note}")
        if self.ink_exposed:
            print("PASS: AT-SPI fg-color of the General heading (--ink) matched every checked draft/saved/reopened text colour; attribute check, not visual proof")
        else:
            print("NOTE: fg-color was not exposed through AT-SPI for the General heading; actual rendered text-colour application is NOT verified")


def check_native_pickers(probe) -> None:
    """Drive the real Accent/Text colour choosers and the Output folder chooser on a SettingsProbe."""
    NativePickers(probe).run()


def check_native_folder_picker(probe) -> None:
    """Only the Output folder chooser scenario of check_native_pickers (same code), for debugging it alone.

    Call it on a live SettingsProbe on the Settings page with a clean draft, exactly where
    check_native_pickers is called; it does not run any colour interaction.
    """
    NativePickers(probe).run_folder()
