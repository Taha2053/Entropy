#!/usr/bin/env python3
"""Nonvisual X11 smoke: select PNG in Dolphin, hold Shift, release over a wedge.

Run with with-private-display.py and a verified ENTROPY_INSTALL_ROOT.
Checks placement, output decode and source SHA-256; never inspects pixels.
"""
from __future__ import annotations

import argparse
import hashlib
from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import shutil
import subprocess
import tempfile
import time

from PIL import Image
import dbus
from x11_smoke import request_window_close
from wheel_accessibility_smoke import action_points


WHEEL_ANCHOR = (400, 300)
WHEEL_BOX = (400, 480)  # Logical pixels at the default 300 px diameter and scale 1.
WHEEL_CENTER = (200, 225)
WEDGE_RADIUS = 105  # Midway between the 60 px inner and 150 px outer radii.
TOP_WEDGE = (WHEEL_ANCHOR[0], WHEEL_ANCHOR[1] - WEDGE_RADIUS)

ATSPI_PROBE_WALL_SECONDS = 5  # hard subprocess bound; the probe itself budgets 0.5 s and libAtspi calls 0.5 s each


def run_atspi_probe(environment, dolphin_pid, check):
    """Run probe-atspi-dolphin.py once, targeted at the known Dolphin PID; no retry. A hang raises a
    RuntimeError naming the PID and the partial output instead of an anonymous TimeoutExpired."""
    command = ["python3", str(Path(__file__).with_name("probe-atspi-dolphin.py")), "--json"]
    if dolphin_pid is not None:
        command += ["--pid", str(dolphin_pid)]
    try:
        return subprocess.run(command, env=environment, text=True, capture_output=True, timeout=ATSPI_PROBE_WALL_SECONDS, check=check)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(
            f"AT-SPI probe exceeded {ATSPI_PROBE_WALL_SECONDS}s for Dolphin pid {dolphin_pid}; "
            f"stdout={(error.stdout or '')[:300]!r} stderr={(error.stderr or '')[:300]!r}"
        ) from error


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--xdotool", type=Path, required=True)
    parser.add_argument("--window-manager", type=Path, required=True)
    parser.add_argument("--drag-drop", action="store_true", help="Also exercise real Dolphin XDND copy/drop")
    parser.add_argument("--clipboard", action="store_true", help="Also exercise native Copy, Dolphin paste and Copy Path")
    parser.add_argument("--dialogs", action="store_true", help="Also exercise metadata editing and typed batch Resize")
    parser.add_argument("--metadata-kinds", action="store_true", help="Exercise metadata editing and independent content preservation across JPEG, TIFF, PDF, MP3, FLAC and MP4")
    parser.add_argument("--file-actions", action="store_true", help="Exercise native Duplicate, Terminal, Move and Rename; alone, run only that focused scenario")
    parser.add_argument("--image-editor", action="store_true", help="Exercise only native single-image Crop, Resize and Rotate after initial conversion")
    parser.add_argument("--convert-kinds", action="store_true", help="Exercise only the 10 homogeneous native Convert routes (video, audio, image, PDF, document, spreadsheet, subtitle, archive) after initial conversion; NOT complete conversion acceptance (mixed-format eligibility is --convert-mixed)")
    parser.add_argument("--convert-text-archives", action="store_true", help="Exercise only native TAR/TAR.GZ/ZIP archive targets (ZIP, GZIP=.tar.gz) and subtitle SRT/VTT/TXT routes with no-overwrite; NOT complete conversion acceptance")
    parser.add_argument("--convert-mixed", action="store_true", help="Native eligibility: PNG+PDF and PNG+JPEG selections must never map the wheel (hold Shift/Ctrl/Alt, explicit CLI and XDND), with same-format PNG pair positive controls")
    parser.add_argument("--convert-media", action="store_true", help="Exercise only the native audio/video matrix (WAV to 7 audio targets, MP4 to 7 video/audio targets, same-format WAV pair control, and WAV+MP4 as a no-wheel mixed selection) after initial conversion; NOT complete conversion acceptance")
    parser.add_argument("--convert-images", action="store_true", help="Exercise only the native image matrix (PNG to JPG/WebP/HEIC/TIFF/AVIF/BMP/PDF; JPG/WebP/HEIC/TIFF/AVIF/BMP/SVG to PNG) after initial conversion; NOT complete conversion acceptance")
    parser.add_argument("--convert-office", action="store_true", help="Exercise only the modern native office matrix (PPTX, two-slide PPTX, XLSX, ODS, two-sheet XLSX, DOCX, PDF; 23 routes); NOT complete conversion acceptance: legacy PPT/XLS are excluded and covered by --convert-office-legacy")
    parser.add_argument("--convert-office-legacy", action="store_true", help="Separate diagnostic: native legacy PPT/XLS conversion routes; known defects, expected to fail")
    parser.add_argument("--convert-office-routes", help="With --convert-office or --convert-office-legacy, comma-separated route names (e.g. slides-pdf,docx-txt) for a focused rerun; unknown names are an error")
    parser.add_argument("--pdf-organizer", action="store_true", help="Exercise only native PDF organizer actions after initial conversion")
    parser.add_argument("--shelf", action="store_true", help="Exercise only native Float Shelf controls and Copy-only drag after initial conversion")
    parser.add_argument("--category-selection", action="store_true", help="Also exercise the real category selector, rapid category swaps and rapid wedge selection in native hold and XDND sessions")
    parser.add_argument("--xdnd-security", action="store_true", help="Also negotiate real XDND sources: Copy-only controls, rejected symlink/special-file/non-file payloads, swap-after-preview and Move/Link-only offers")
    notifications = parser.add_mutually_exclusive_group()
    notifications.add_argument("--notifications", action="store_true", help="Verify native job notification delivery on the private bus")
    notifications.add_argument("--notifications-disabled", action="store_true", help="Verify disabled job notifications stay silent")
    args = parser.parse_args()
    if args.convert_office and args.convert_office_legacy:
        parser.error("--convert-office and --convert-office-legacy are separate runs; pick one")
    if args.convert_office_routes and not (args.convert_office or args.convert_office_legacy):
        parser.error("--convert-office-routes requires --convert-office or --convert-office-legacy")
    display = os.environ.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        parser.error("a private nonzero local display is required")
    if not os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
        parser.error("a private session bus is required")
    environment = os.environ.copy()
    environment.update(QT_ACCESSIBILITY="1", QT_LINUX_ACCESSIBILITY_ALWAYS_ON="1", NO_AT_BRIDGE="0", XDG_SESSION_TYPE="x11", GDK_SCALE="1", GDK_DPI_SCALE="1", QT_SCALE_FACTOR="1")
    environment.update(KWIN_COMPOSE="N", QT_XCB_GL_INTEGRATION="none")
    notification_probe = None
    if args.notifications or args.notifications_disabled:
        from notification_smoke import NotificationProbe
        notification_probe = NotificationProbe()
    bus = dbus.SessionBus()
    bus.set_exit_on_disconnect(False)
    status = dbus.Interface(
        bus.get_object("org.a11y.Bus", "/org/a11y/bus"), "org.freedesktop.DBus.Properties",
    )
    status.Set("org.a11y.Status", "IsEnabled", dbus.Boolean(True))
    status.Set("org.a11y.Status", "ScreenReaderEnabled", dbus.Boolean(True))
    bus.close()

    def xdo(*arguments: str | int) -> str:
        result = subprocess.run([str(args.xdotool), *map(str, arguments)], env=environment, text=True, capture_output=True, check=False)
        return result.stdout.strip() if result.returncode == 0 else ""

    def wait_for(predicate, description: str, seconds: float = 15):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if notification_probe is not None:
                notification_probe.pump()
            value = predicate()
            if value:
                return value
            time.sleep(0.025)
        raise RuntimeError(f"timed out waiting for {description}")

    with tempfile.TemporaryDirectory(prefix="entropy-wheel-smoke-") as temporary, tempfile.TemporaryFile(mode="w+") as log, ExitStack() as resources:
        fixture = Path(temporary) / "sample.png"
        Image.new("RGB", (64, 64), "#3157D5").save(fixture)
        original = hashlib.sha256(fixture.read_bytes()).digest()
        if notification_probe is not None:
            config_home = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix="entropy-notification-config-")))
            environment["XDG_CONFIG_HOME"] = str(config_home)
            config = config_home / "entropy" / "settings.toml"
            config.parent.mkdir()
            enabled = "false" if args.notifications_disabled else "true"
            config.write_text(f"notifications_enabled = {enabled}\n")
        manager = subprocess.Popen(
            [str(args.window_manager)],
            env=environment, stdout=log, stderr=log, start_new_session=True,
        )
        app = None
        dolphin = None
        paste_dolphin = None
        try:
            wait_for(
                lambda: "window id #" in subprocess.run(
                    ["/usr/bin/xprop", "-root", "_NET_SUPPORTING_WM_CHECK"],
                    env=environment, text=True, capture_output=True, check=False,
                ).stdout,
                "private window manager",
            )
            app = subprocess.Popen([str(args.binary), "--daemon"], env=environment, stdout=log, stderr=log, start_new_session=True)
            dolphin = subprocess.Popen(["/usr/bin/dolphin", "--new-window", temporary], env=environment, stdout=log, stderr=log, start_new_session=True)
            window = wait_for(lambda: xdo("search", "--onlyvisible", "--class", "dolphin"), "Dolphin").splitlines()[0]
            xdo("windowmove", window, "0", "0")
            xdo("windowsize", window, "900", "700")
            xdo("windowfocus", "--sync", window)
            time.sleep(1)
            xdo("key", "Escape")
            xdo("key", "ctrl+a")
            xdo("mousemove", *WHEEL_ANCHOR)
            time.sleep(0.25)
            xdo("windowfocus", "--sync", window)
            assert not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "wheel was visible before a trigger"
            started = time.monotonic()
            xdo("keydown", "Shift_L")
            wheel = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "hold wheel", 5).splitlines()[0]
            hold_to_mapped_ms = (time.monotonic() - started) * 1000
            precreated = [wheel]
            geometry = dict(line.split("=", 1) for line in xdo("getwindowgeometry", "--shell", wheel).splitlines() if "=" in line)
            assert (int(geometry["WIDTH"]), int(geometry["HEIGHT"])) == WHEEL_BOX, geometry
            assert abs(int(geometry["X"]) + WHEEL_CENTER[0] - WHEEL_ANCHOR[0]) <= 2, geometry
            assert abs(int(geometry["Y"]) + WHEEL_CENTER[1] - WHEEL_ANCHOR[1]) <= 2, geometry
            focused = xdo("getwindowfocus", "getwindowname")
            assert "Dolphin" in focused, f"wheel stole focus: {focused}"
            # Native slice zero is centred on twelve o'clock. This point is inside
            # it, outside the hub, for the PNG conversion wheel (at most ten wedges).
            xdo("mousemove", *TOP_WEDGE)
            xdo("keyup", "Shift_L")
            output = wait_for(lambda: next(Path(temporary).glob("sample_converted_*"), None), "converted output", 30)
            wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "wheel hide", 5)
            with Image.open(output) as image:
                image.load()
                assert image.size == (64, 64), image.size
            assert hashlib.sha256(fixture.read_bytes()).digest() == original, "source was changed"
            print(f"PASS: Dolphin hold/release converted {output.suffix}, output decoded, source SHA-256 unchanged; press-to-map {hold_to_mapped_ms:.2f} ms (includes hold delay)")
            if notification_probe is not None:
                if args.notifications_disabled:
                    deadline = time.monotonic() + 1
                    while time.monotonic() < deadline:
                        notification_probe.pump()
                        assert not notification_probe.messages, notification_probe.messages
                        time.sleep(0.025)
                    print("PASS: real conversion completed without an OS notification when disabled")
                else:
                    messages = wait_for(
                        lambda: [message for message in notification_probe.messages if str(output) in message["body"]],
                        "native notification for the validated output", 8,
                    )
                    assert len(messages) == 1, messages
                    print("PASS: native OS notification delivered the real validated output path")
                return 0
            if args.shelf:
                from tauri_shelf_smoke import check_shelf
                check_shelf(xdo, wait_for, environment, window, wheel, temporary)
                return 0
            if args.pdf_organizer:
                from tauri_pdf_organizer_smoke import check_pdf_organizer
                check_pdf_organizer(xdo, wait_for, environment, window, wheel, app.pid, temporary)
                return 0
            if args.image_editor:
                from tauri_image_editor_smoke import check_image_editor
                check_image_editor(xdo, wait_for, environment, window, wheel, app.pid, temporary)
                return 0
            if args.convert_office or args.convert_office_legacy:
                from tauri_office_conversion_smoke import check_office_conversions
                routes = [r for r in args.convert_office_routes.split(",") if r] if args.convert_office_routes else None
                check_office_conversions(xdo, wait_for, environment, window, wheel, app.pid, temporary,
                                         legacy=args.convert_office_legacy, routes=routes)
                return 0
            if args.convert_media:
                from tauri_media_conversion_smoke import check_media_conversions
                check_media_conversions(xdo, wait_for, environment, window, wheel, app.pid, temporary, binary=args.binary)
                return 0
            if args.convert_images:
                from tauri_conversion_smoke import check_image_conversions
                check_image_conversions(xdo, wait_for, environment, window, wheel, app.pid, temporary)
                return 0
            if args.convert_text_archives:
                from tauri_conversion_smoke import check_text_archive_conversions
                check_text_archive_conversions(xdo, wait_for, environment, window, wheel, app.pid, temporary)
                return 0
            if args.convert_kinds or args.convert_mixed:
                from tauri_conversion_smoke import check_conversion_kinds, check_mixed_conversion
                if args.convert_kinds:
                    check_conversion_kinds(xdo, wait_for, environment, window, wheel, app.pid, temporary)
                if args.convert_mixed:
                    check_mixed_conversion(xdo, wait_for, environment, window, wheel, app.pid, temporary, binary=args.binary)
                return 0
            if args.file_actions and not (args.drag_drop or args.clipboard or args.dialogs or args.metadata_kinds or args.category_selection or args.xdnd_security):
                from tauri_file_actions_smoke import check_file_actions
                check_file_actions(xdo, wait_for, environment, window, wheel, temporary)
                return 0

            # Policy: a selection of different formats never shows the wheel. Move the generated initial output
            # (and, below, later outputs and the paste destination) out of the selected directory so every
            # select-all in the cancellation, drag, and clipboard flows stays one format (sample.png only).
            aside = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix="entropy-wheel-aside-")))
            for generated in sorted(Path(temporary).glob("sample_converted_*")):
                shutil.move(str(generated), str(aside / generated.name))
            time.sleep(0.5)
            expected_files = set(Path(temporary).iterdir())
            assert expected_files == {fixture}, expected_files
            for cancellation in (
                "short tap", "center release", "rapid motion to center",
                "multiple modifiers", "Escape", "window close",
            ):
                xdo("windowfocus", "--sync", window)
                # Escape also clears Dolphin's selection; start each case selected.
                xdo("key", "ctrl+a")
                xdo("mousemove", *WHEEL_ANCHOR)
                xdo("keydown", "Shift_L")
                if cancellation == "short tap":
                    time.sleep(0.04)
                else:
                    reopened = wait_for(
                        lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                        "reused hold wheel", 5,
                    ).splitlines()
                    assert reopened == precreated, "wheel surface was recreated"
                    if cancellation == "rapid motion to center":
                        ax, ay = WHEEL_ANCHOR
                        points = (
                            TOP_WEDGE,
                            (ax + WEDGE_RADIUS, ay),
                            (ax, ay + WEDGE_RADIUS),
                            (ax - WEDGE_RADIUS, ay),
                            (50, 50),
                            WHEEL_ANCHOR,
                        )
                        for x, y in points:
                            xdo("mousemove", str(x), str(y))
                    if cancellation == "multiple modifiers":
                        xdo("mousemove", *TOP_WEDGE)
                        xdo("keydown", "Control_L")
                        wait_for(
                            lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                            "multiple-modifier cancellation", 5,
                        )
                        xdo("keyup", "Control_L")
                    if cancellation == "Escape":
                        xdo("mousemove", *TOP_WEDGE)
                        xdo("keydown", "Escape")
                        time.sleep(0.08)
                        xdo("keyup", "Escape")
                    if cancellation == "window close":
                        xdo("mousemove", *TOP_WEDGE)
                        request_window_close(wheel)
                        wait_for(
                            lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                            "wheel close cancellation", 5,
                        )
                xdo("keyup", "Shift_L")
                wait_for(
                    lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                    f"{cancellation} hide", 5,
                )
                time.sleep(0.5)
                assert set(Path(temporary).iterdir()) == expected_files, f"{cancellation} created output"
                assert hashlib.sha256(fixture.read_bytes()).digest() == original, f"{cancellation} changed source"
                print(f"PASS: {cancellation} cancels without output or source changes; one wheel window reused")

            if args.drag_drop:
                xdo("windowfocus", "--sync", window)
                xdo("key", "ctrl+a")
                probe = run_atspi_probe(environment, dolphin.pid, check=True)
                selection = json.loads(probe.stdout)
                assert set(selection["paths"]) == {str(path) for path in expected_files}, selection
                extents = selection["anchor_extents"]
                assert extents and extents["width"] > 0 and extents["height"] > 0, selection
                source_x = extents["x"] + extents["width"] // 2
                source_y = extents["y"] + extents["height"] // 2
                before = {path: hashlib.sha256(path.read_bytes()).digest() for path in expected_files}
                xdo("mousemove", str(source_x), str(source_y))
                xdo("mousedown", "1")
                xdo("mousemove", str(source_x + 48), str(source_y + 48))
                # The native threshold starts at XDND ownership, not mouse-down.
                time.sleep(0.35)
                xdo("mousemove", str(source_x + 96), str(source_y + 80))
                # Qt discovers the newly mapped XDND destination on the next motion.
                time.sleep(0.08)
                xdo("mousemove", str(source_x + 120), str(source_y + 104))
                drag_wheel = wait_for(
                    lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                    "XDND wheel", 5,
                ).splitlines()
                assert drag_wheel == precreated, "drag recreated the wheel"
                point = wait_for(lambda: action_points().get("JPG"), "accessible JPEG drop wedge", 5)
                xdo("mousemove", *point)
                time.sleep(0.08)
                xdo("mouseup", "1")
                created = wait_for(
                    lambda: (
                        paths if len(paths := set(Path(temporary).glob("*.jpg")) - expected_files) == len(before)
                        and all(path.is_file() for path in paths) else None
                    ),
                    "XDND converted outputs", 15,
                )
                for path in created:
                    with Image.open(path) as decoded:
                        decoded.load()
                        assert decoded.format == "JPEG" and decoded.size == (64, 64), f"invalid drop output: {path}"
                for path, digest in before.items():
                    assert hashlib.sha256(path.read_bytes()).digest() == digest, f"drop moved or changed {path}"
                print("PASS: real Dolphin XDND produced decoded outputs, preserved every source and reused the wheel")
                # Generated JPEGs would make the next select-all a mixed-format selection (no wheel by policy).
                for path in created:
                    shutil.move(str(path), str(aside / path.name))
                time.sleep(0.5)

            if args.clipboard:
                import urllib.parse
                import math

                def choose_action(label):
                    # Activate/raise through the WM, not just XSetInputFocus:
                    # native selection follows the focused file-manager frame.
                    xdo("windowactivate", "--sync", window)
                    xdo("key", "Escape")
                    xdo("key", "ctrl+a")
                    xdo("mousemove", *WHEEL_ANCHOR)
                    xdo("keydown", "Alt_L")
                    shown = wait_for(
                        lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"),
                        "file actions wheel", 5,
                    ).splitlines()
                    assert shown == precreated, "clipboard action recreated the wheel"
                    from wheel_accessibility_smoke import action_points
                    point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
                    xdo("mousemove", *point)
                    time.sleep(0.08)
                    xdo("keyup", "Alt_L")
                    wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "clipboard wheel hide", 5)

                def clipboard(target):
                    result = subprocess.run(
                        ["/usr/bin/xclip", "-selection", "clipboard", "-out", "-target", target],
                        env=environment, capture_output=True, timeout=3, check=False,
                    )
                    return result.stdout if result.returncode == 0 else None

                sources = {path: hashlib.sha256(path.read_bytes()).digest() for path in Path(temporary).iterdir()}
                choose_action("Copy")
                uri_data = wait_for(lambda: clipboard("text/uri-list"), "native file clipboard", 5)
                uris = uri_data.splitlines()
                assert {urllib.parse.unquote_to_bytes(urllib.parse.urlsplit(uri).path) for uri in uris} == {os.fsencode(path) for path in sources}
                assert clipboard("x-special/gnome-copied-files") == b"copy\n" + b"\n".join(uris)
                assert clipboard("application/x-kde-cutselection") == b"0"
                destination = aside / "paste-target"
                destination.mkdir()
                paste_dolphin = subprocess.Popen(
                    ["/usr/bin/dolphin", "--new-window", str(destination)],
                    env=environment, stdout=log, stderr=log, start_new_session=True,
                )
                def focused_destination():
                    candidate = xdo("getwindowfocus")
                    return candidate if candidate and xdo("getwindowname", candidate).startswith("paste-target") else ""

                pasted_window = wait_for(focused_destination, "focused Dolphin paste destination", 5)
                xdo("windowfocus", "--sync", pasted_window)
                # Mapping precedes Dolphin's view/action initialization.
                # Match the initial file-manager fixture's settling interval.
                time.sleep(1)
                xdo("key", "Escape")
                xdo("key", "ctrl+v")
                wait_for(
                    lambda: all((destination / path.name).is_file() and hashlib.sha256((destination / path.name).read_bytes()).digest() == digest for path, digest in sources.items()),
                    "independent Dolphin Copy paste", 10,
                )
                for path, digest in sources.items():
                    assert hashlib.sha256(path.read_bytes()).digest() == digest, f"clipboard paste moved or changed {path}"
                expected_paths = {os.fsencode(path) for path in Path(temporary).iterdir()}
                choose_action("Copy Path")
                copied_paths = wait_for(lambda: clipboard("text/plain"), "native path clipboard", 5)
                assert set(copied_paths.splitlines()) == expected_paths, copied_paths
                print("PASS: Alt-release Copy pasted byte-identical files in Dolphin without moving sources; Copy Path matched selection; wheel reused")

            if args.category_selection:
                from wheel_category_smoke import check_category_selection
                check_category_selection(xdo, wait_for, environment, window, wheel, app.pid, temporary)
            if args.xdnd_security:
                from wheel_xdnd_security_smoke import check_xdnd_security
                check_xdnd_security(xdo, wait_for, environment, window, wheel, app.pid, temporary)
            if args.dialogs:
                from tauri_dialog_smoke import check_dialogs
                check_dialogs(xdo, wait_for, environment, window, wheel, app.pid, temporary)
            if args.metadata_kinds:
                from tauri_metadata_kinds_smoke import check_metadata_kinds
                check_metadata_kinds(xdo, wait_for, environment, window, wheel, app.pid, temporary)
            if args.file_actions:
                from tauri_file_actions_smoke import check_file_actions
                check_file_actions(xdo, wait_for, environment, window, wheel, temporary)
        except Exception:
            log.seek(0)
            print(log.read())
            print("Focused window:", xdo("getwindowfocus", "getwindowname"))
            # Best-effort bounded diagnostic: a failing or hung probe is reported, never replaces the original error.
            try:
                probe = run_atspi_probe(environment, dolphin.pid if dolphin is not None else None, check=False)
                print("Accessibility diagnostic:", probe.stdout[:4000], probe.stderr[:1000])
            except Exception as diagnostic_error:
                print(f"Accessibility diagnostic unavailable: {type(diagnostic_error).__name__}: {str(diagnostic_error)[:400]}")
            raise
        finally:
            xdo("keyup", "Shift_L")
            xdo("keyup", "Control_L")
            xdo("keyup", "Alt_L")
            xdo("mouseup", "1")
            for process in (paste_dolphin, dolphin, app, manager):
                if process is not None and process.poll() is None:
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait(timeout=5)
            if notification_probe is not None:
                notification_probe.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
