#!/usr/bin/env python3
"""Real keyboard/accessibility Edit Metadata checks for every supported container family.

Contract (same private-surface conventions as tauri_dialog_smoke.check_dialogs):
    check_metadata_kinds(xdo, wait_for, environment, source_window, wheel, app_pid, scratch)
runs against an already-running Entropy daemon, a focused local Dolphin window on a private
nonzero X display and an empty private ``scratch`` directory. Every edit goes through the real
Ctrl wheel "Edit Metadata" wedge, the real native editor window (AT-SPI entries/buttons, xdotool
keys) and the real queued job. Independent validators (Pillow, ffprobe/ffmpeg stream hashes,
qpdf, Ghostscript) read fixtures and outputs; no captures or pixel inspection.

Supported families (source: crates/entropy-core/src/capabilities.rs 1368-1392,
crates/entropy-tauri/src/metadata_editor.rs 73-130):
    image JPEG/TIFF (EXIF via little_exif; PNG is covered by tauri_dialog_smoke),
    audio MP3 (ID3) and FLAC (Vorbis comments), video MP4, PDF (Info dictionary).
Not exercised: M4A (pre-existing detection bug, infer reports audio/m4a which mime_to_kind
drops, so no wedge is offered) and images the editor rejects by design (BMP is probed to
confirm the wedge is absent).
"""
import os
from collections import deque
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image, TiffImagePlugin

ENGINES = Path(os.environ.get("ENTROPY_INSTALL_ROOT", "/opt/entropy-tauri")) / "engines"
EXIF_DESCRIPTION, EXIF_SOFTWARE, EXIF_ARTIST, EXIF_COPYRIGHT = 270, 305, 315, 33432
EXIF_IFD, EXIF_DATE_ORIGINAL = 0x8769, 36867
ENTRY_ROLES = ("entry", "text", "spin button")
FIXTURE_SOFTWARE = "Entropy metadata fixture"
EDITED_DATE_EXIF = "2026:11:15 00:00:00"


# ----- Fixture builders and independent readers (no production code involved) -----

def pattern_image(size):
    width, height = size
    data = bytes(
        channel
        for y in range(height) for x in range(width)
        for channel in ((x * 4) % 256, (y * 5) % 256, ((x + y) * 3) % 256)
    )
    return Image.frombytes("RGB", size, data)


def make_jpeg(path, description=None, author=None, copyright=None, date=None, software=FIXTURE_SOFTWARE):
    exif = Image.Exif()
    for tag, value in ((EXIF_DESCRIPTION, description), (EXIF_ARTIST, author),
                       (EXIF_COPYRIGHT, copyright), (EXIF_SOFTWARE, software)):
        if value is not None:
            exif[tag] = value
    if date is not None:
        exif.get_ifd(EXIF_IFD)[EXIF_DATE_ORIGINAL] = date
    pattern_image((64, 48)).save(path, "JPEG", quality=90, exif=exif)


def make_tiff(path, description, author, copyright, software=FIXTURE_SOFTWARE):
    info = TiffImagePlugin.ImageFileDirectory_v2()
    info[EXIF_DESCRIPTION] = description
    info[EXIF_ARTIST] = author
    info[EXIF_COPYRIGHT] = copyright
    info[EXIF_SOFTWARE] = software
    pattern_image((64, 48)).save(path, "TIFF", tiffinfo=info, compression="raw", dpi=(96, 96))


def exif_values(path):
    """Descriptive EXIF as read by Pillow; None means the tag is absent."""
    def text(value):
        return value.strip("\x00") if isinstance(value, str) else value
    with Image.open(path) as image:
        exif = image.getexif()
        date = exif.get_ifd(EXIF_IFD).get(EXIF_DATE_ORIGINAL) or exif.get(EXIF_DATE_ORIGINAL)
        return {
            "Description": text(exif.get(EXIF_DESCRIPTION)),
            "Author": text(exif.get(EXIF_ARTIST)),
            "Copyright": text(exif.get(EXIF_COPYRIGHT)),
            "Date": text(date),
            "Software": text(exif.get(EXIF_SOFTWARE)),
        }


def jpeg_parts(data):
    """(quantization/Huffman/frame segments, entropy-coded scan) with APPn/COM metadata removed."""
    assert data[:2] == b"\xff\xd8", "not a JPEG"
    position, tables = 2, bytearray()
    while position + 4 <= len(data):
        assert data[position] == 0xFF, position
        marker = data[position + 1]
        if marker == 0xDA:
            return bytes(tables), data[position:]
        length = int.from_bytes(data[position + 2:position + 4], "big")
        if not (0xE0 <= marker <= 0xEF or marker == 0xFE):
            tables += data[position:position + 2 + length]
        position += 2 + length
    raise AssertionError("JPEG has no scan")


def jpeg_invariants(source, output):
    assert jpeg_parts(source.read_bytes()) == jpeg_parts(output.read_bytes()), \
        "JPEG tables or entropy-coded scan changed"
    with Image.open(source) as before, Image.open(output) as after:
        assert before.format == after.format == "JPEG"
        assert before.size == after.size
        assert before.convert("RGB").tobytes() == after.convert("RGB").tobytes(), "JPEG pixels changed"


def tiff_invariants(source, output):
    with Image.open(source) as before, Image.open(output) as after:
        before.load()
        after.load()
        assert before.format == after.format == "TIFF"
        assert before.size == after.size and before.mode == after.mode
        assert before.tag_v2.get(259) == after.tag_v2.get(259), "TIFF compression changed"
        assert before.convert("RGB").tobytes() == after.convert("RGB").tobytes(), "TIFF pixels changed"


def make_pdf(path, pages, info):
    """Small uncompressed PDF; page N shows PAGE-N. `info` values are raw PDF string tokens."""
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>"]
    kids = " ".join(f"{3 + 2 * index} 0 R" for index in range(pages))
    objects.append(f"<< /Type /Pages /Kids [{kids}] /Count {pages} >>".encode())
    for index in range(pages):
        content = f"BT /F1 24 Tf 20 100 Td (PAGE-{index + 1}) Tj ET".encode()
        objects.append(
            f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {4 + 2 * index} 0 R "
            f"/Resources << /Font << /F1 {3 + 2 * pages} 0 R >> >> >>".encode()
        )
        objects.append(f"<< /Length {len(content)} >>\nstream\n".encode() + content + b"\nendstream")
    objects.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
    info_number = len(objects) + 1
    objects.append(("<< " + " ".join(f"/{key} {token}" for key, token in info.items()) + " >>").encode("ascii"))
    body = bytearray(b"%PDF-1.4\n")
    offsets = []
    for number, payload in enumerate(objects, 1):
        offsets.append(len(body))
        body += f"{number} 0 obj\n".encode() + payload + b"\nendobj\n"
    xref = len(body)
    body += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        body += f"{offset:010d} 00000 n \n".encode()
    body += (f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R /Info {info_number} 0 R >>\n"
             f"startxref\n{xref}\n%%EOF\n").encode()
    path.write_bytes(bytes(body))


def utf16_token(text):
    return "<FEFF" + text.encode("utf-16-be").hex().upper() + ">"


def decode_pdf_string(token):
    if token.startswith(b"<"):
        raw = bytes.fromhex(re.sub(rb"\s", b"", token[1:-1]).decode("ascii"))
    else:
        escapes = {b"n": 10, b"r": 13, b"t": 9, b"b": 8, b"f": 12}
        body, raw, index = token[1:-1], bytearray(), 0
        while index < len(body):
            char = body[index:index + 1]
            if char != b"\\":
                raw += char
                index += 1
                continue
            index += 1
            char = body[index:index + 1]
            if char in escapes:
                raw.append(escapes[char])
                index += 1
            elif char.isdigit():
                end = index
                while end < len(body) and end < index + 3 and 48 <= body[end] <= 55:
                    end += 1
                raw.append(int(body[index:end], 8) & 255)
                index = end
            else:
                raw += char
                index += 1
        raw = bytes(raw)
    return raw[2:].decode("utf-16-be") if raw.startswith(b"\xfe\xff") else raw.decode("latin-1")


def pdf_info_from_qdf(qdf):
    """Info dictionary strings from `qpdf --qdf` output (qpdf normalizes the writer's encoding)."""
    trailer = re.search(rb"trailer\s*<<(.*?)>>\s*startxref", qdf, re.S)
    assert trailer, "qdf output has no classic trailer"
    reference = re.search(rb"/Info\s+(\d+)\s+0\s+R", trailer.group(1))
    if reference:
        body = re.search(rb"(?m)^%d 0 obj\n(.*?)^endobj" % int(reference.group(1)), qdf, re.S)
        assert body, "Info object missing"
        info = body.group(1)
    else:
        direct = re.search(rb"/Info\s*<<(.*?)>>", trailer.group(1), re.S)
        info = direct.group(1) if direct else b""
    values = {}
    for key in ("Title", "Author", "Subject", "Keywords"):
        match = re.search(rb"/" + key.encode() + rb"\s*(\((?:\\.|[^\\()])*\)|<[0-9A-Fa-f\s]*>)", info)
        values[key] = decode_pdf_string(match.group(1)) if match else None
    return values


def run_summary(result):
    return (result.stdout[-400:] + result.stderr[-400:]).decode("utf-8", "replace")


def check_metadata_kinds(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("metadata kind checks require a private nonzero local display")

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    # ----- Private bundled engines, used only as independent validators -----
    def tool(name, *arguments, env=None):
        result = subprocess.run(
            [str(ENGINES / name), *map(str, arguments)],
            env=env or environment, capture_output=True, timeout=90, check=False,
        )
        assert result.returncode == 0, (name, run_summary(result))
        return result.stdout

    def probe(path):
        return json.loads(tool("ffprobe", "-v", "error", "-show_format", "-show_streams", "-of", "json", path))

    def stream_hashes(path, *selection):
        """Per-stream MD5 over packets (stream copy) or decoded raw data when `selection` decodes."""
        codecs = ("-c:v", "rawvideo", "-c:a", "pcm_s16le") if selection else ("-c", "copy")
        maps = selection or ("-map", "0")
        return tool("ffmpeg", "-nostdin", "-v", "error", "-i", path, *maps, *codecs,
                    "-f", "streamhash", "-hash", "md5", "pipe:1").decode()

    def stream_signature(path):
        info = probe(path)
        streams = [
            (s["codec_type"], s.get("codec_name"), s.get("width"), s.get("height"), s.get("sample_rate"), s.get("channels"))
            for s in info["streams"]
        ]
        return streams, float(info["format"]["duration"])

    def media_reader(label_keys):
        def read(path):
            tags = {key.lower(): value for key, value in probe(path)["format"].get("tags", {}).items()}
            return {label: tags.get(key) for label, key in label_keys.items()}
        return read

    def media_invariants(decoded=None):
        def check(source, output):
            assert stream_hashes(source) == stream_hashes(output), "encoded stream packets changed"
            before, after = stream_signature(source), stream_signature(output)
            assert before[0] == after[0], (before[0], after[0])
            assert abs(before[1] - after[1]) < 0.1, (before[1], after[1])
            if decoded:
                assert stream_hashes(source, *decoded) == stream_hashes(output, *decoded), "decoded media changed"
        return check

    def qdf(path):
        tool("qpdf", "--check", path)
        return tool("qpdf", "--qdf", "--object-streams=disable", path, "-")

    def pdf_reader(path):
        return pdf_info_from_qdf(qdf(path))

    def pdf_text(path):
        result = subprocess.run(
            ["/usr/bin/pdftotext", "-layout", str(path), "-"],
            env=environment, capture_output=True, timeout=10,
        )
        assert result.returncode == 0, run_summary(result)
        return result.stdout.decode("utf-8", "strict")

    def pdf_invariants(source, output):
        before, after = qdf(source), qdf(output)
        for pattern in (rb"/MediaBox\s*\[([^\]]*)\]", rb"\(PAGE-(\d+)\) Tj", rb"BT /F1 24 Tf 20 100 Td"):
            normalize = lambda data: [b" ".join(item.split()) if isinstance(item, bytes) else item for item in re.findall(pattern, data)]
            assert normalize(before) == normalize(after), pattern
        assert int(tool("qpdf", "--show-npages", source)) == int(tool("qpdf", "--show-npages", output)) == 3
        expected = ["1", "2", "3"]
        assert re.findall(r"PAGE-(\d+)", pdf_text(source)) == expected, "fixture text is not extractable"
        assert re.findall(r"PAGE-(\d+)", pdf_text(output)) == expected, "selectable PDF text changed"

    # ----- Real accessibility helpers (same conventions as tauri_dialog_smoke) -----
    def descendants(root, limit=2048):
        queue = deque([root])
        count = 0
        while queue and count < limit:
            node = queue.popleft()
            count += 1
            yield node
            try:
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                continue

    def dialog_root(heading):
        """Topmost accessible ancestor below the application of the editor's <h1> heading."""
        found = None
        for node in descendants(Atspi.get_desktop(0), 4096):
            try:
                if node.get_role_name() == "heading" and node.get_name() == heading:
                    found = node
                    break
            except GLib.Error:
                continue
        if found is None:
            return None
        try:
            for _ in range(40):
                parent = found.get_parent()
                if parent is None or parent.get_role_name() == "application":
                    return found
                found = parent
        except GLib.Error:
            return None
        return None

    class Form:
        def __init__(self, dialog, heading, labels):
            self.dialog = dialog
            self.root = wait_for(lambda: dialog_root(heading), f"editor heading {heading!r}", 10)
            names = wait_for(lambda: self.entries() or None, "editor entries", 8)
            assert sorted(names) == sorted(labels), (sorted(names), sorted(labels))

        def entries(self):
            result = {}
            try:
                for node in descendants(self.root):
                    if node.get_role_name() in ENTRY_ROLES and node.get_name():
                        result[node.get_name()] = node
            except GLib.Error:
                return {}
            return result

        def values(self):
            return {label: Atspi.Text.get_text(node, 0, -1) for label, node in self.entries().items()}

        def fill(self, label, value):
            node = self.entries()[label]
            assert node.get_component_iface().grab_focus(), label
            xdo("key", "ctrl+a")
            if value:
                xdo("type", "--clearmodifiers", "--delay", "20", value)
            else:
                xdo("key", "BackSpace")
            wait_for(lambda: self.values().get(label) == value, f"{label} finished receiving typed input", 5)

        def button(self, name):
            def find():
                for node in descendants(self.root):
                    try:
                        if node.get_name() == name and node.get_role_name() == "push button":
                            return node
                    except GLib.Error:
                        continue
                return None
            return wait_for(find, f"{name} button", 8)

        def save_enabled(self):
            return self.button("Save").get_state_set().contains(Atspi.StateType.ENABLED)

        def press(self, name):
            assert self.button(name).get_action_iface().do_action(0), name

    def visible_dialog():
        windows = xdo("search", "--onlyvisible", "--pid", str(app_pid)).splitlines()
        windows = [identifier for identifier in windows if identifier != wheel]
        return windows[0] if len(windows) == 1 else None

    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "local Dolphin directory", 5)
        time.sleep(1)
        xdo("key", "Escape")

    def await_dialog():
        dialog = wait_for(visible_dialog, "ready native dialog", 10)
        wait_for(lambda: xdo("getwindowfocus") == dialog, "native dialog focus", 5)
        return dialog

    def hold_tools_wheel():
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Control_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "tools wheel", 5).splitlines()
        assert shown == [wheel], "metadata trigger recreated the wheel"

    def open_wedge(label):
        from wheel_accessibility_smoke import action_points
        hold_tools_wheel()
        try:
            try:
                point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
            except RuntimeError:
                print("Requested wedge:", label, "| offered accessible wedges:", sorted(action_points()))
                raise
            xdo("mousemove", *point)
            time.sleep(0.08)
        finally:
            xdo("keyup", "Control_L")
        return await_dialog()

    def open_editor(heading, labels):
        return Form(open_wedge("Edit Metadata"), heading, labels)

    def offered_wedges():
        """Accessible wedge names offered for the current selection; cancelled with Escape."""
        from wheel_accessibility_smoke import action_points
        hold_tools_wheel()
        try:
            wait_for(lambda: action_points() or None, "accessible wedges", 5)
            time.sleep(0.3)
            names = set(action_points())
            xdo("keydown", "Escape")
            time.sleep(0.08)
            xdo("keyup", "Escape")
        finally:
            xdo("keyup", "Control_L")
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "wheel hide", 5)
        time.sleep(0.5)
        assert visible_dialog() is None, "cancelled wheel opened a dialog"
        return names

    def closed(dialog):
        wait_for(lambda: not xdo("search", "--onlyvisible", "--pid", str(app_pid)), "dialog close", 5)
        wait_for(lambda: not xdo("getwindowgeometry", "--shell", dialog), "dialog destruction", 5)

    def workspace(name, populate):
        directory = Path(scratch) / name
        directory.mkdir()
        populate(directory)
        sources = {path: digest(path) for path in directory.iterdir()}
        navigate(directory)
        return directory, sources

    def visible_files(directory):
        return {path for path in directory.iterdir() if not path.name.startswith(".")}

    def produced(directory, sources, count, description):
        wait_for(lambda: len(visible_files(directory) - set(sources)) >= count, description, 30)
        time.sleep(0.5)
        files = visible_files(directory) - set(sources)
        assert len(files) == count, (description, sorted(path.name for path in files))
        return sorted(files)

    def assert_untouched(directory, sources):
        assert visible_files(directory) == set(sources), sorted(path.name for path in directory.iterdir())
        assert sources == {path: digest(path) for path in sources}, "source bytes changed"

    def stays_open(dialog, directory, sources):
        time.sleep(1.0)
        assert visible_dialog() == dialog, "the editor closed unexpectedly"
        assert visible_files(directory) == set(sources), "an unchanged form published output"

    gaps = []

    def run_family(spec):
        name, labels, fixture, read = spec["name"], spec["labels"], spec["fixture"], spec["read"]
        invariants, prefill_supported = spec["invariants"], spec["prefill"]
        directory, sources = workspace(f"mk-{name}-source", lambda d: spec["build"](d / spec["filename"]))
        source = directory / spec["filename"]
        assert read(source) == fixture, (name, "fixture differs from its independent reading", read(source))
        shown = {label: fixture[label] or "" for label in labels}

        def check_prefill(form, expected):
            observed = form.values()
            if prefill_supported:
                assert observed == expected, (name, "prefill", observed, expected)
                return []
            wrong = {label: value for label, value in observed.items() if value not in ("", expected[label])}
            assert not wrong, (name, "prefill shows values the file does not carry", wrong)
            return sorted(label for label, value in observed.items() if value != expected[label])

        # 1) Prefill, kind-specific field set, unchanged semantics (Save disabled, Return ignored).
        form = open_editor(source.name, labels)
        missing = check_prefill(form, shown)
        if missing:
            gaps.append((name, missing))
        assert not form.save_enabled(), f"{name}: Save enabled with no edits"
        observed = form.values()
        retyped = next((label for label in labels if observed[label] and observed[label] == shown[label]), None)
        if retyped:
            form.fill(retyped, shown[retyped] + "  ")  # trimmed value equals the original: unchanged
        for label in missing:
            form.fill(label, "")  # the UI cannot clear a tag it shows as empty
        time.sleep(0.4)
        assert not form.save_enabled(), f"{name}: Save enabled although every field is unchanged"
        xdo("key", "Return")
        form.button("Save").get_action_iface().do_action(0)  # disabled: must have no effect
        stays_open(form.dialog, directory, sources)
        # 2) Escape discards typed edits.
        first_edit = next(iter(spec["edits"]))
        form.fill(first_edit, "Must be discarded")
        wait_for(lambda: form.save_enabled() or None, "Save enabled after typing", 5)
        xdo("key", "Escape")
        closed(form.dialog)
        assert_untouched(directory, sources)
        # 3) Cancel discards typed edits.
        form = open_editor(source.name, labels)
        assert form.values() == observed or not prefill_supported, (name, "prefill unstable", form.values())
        form.fill(first_edit, "Cancel discards this")
        wait_for(lambda: form.save_enabled() or None, "Save enabled after typing", 5)
        form.press("Cancel")
        closed(form.dialog)
        assert_untouched(directory, sources)
        # 4) Save: changed fields written, cleared fields removed, unchanged fields preserved.
        form = open_editor(source.name, labels)
        for label, value in spec["edits"].items():
            form.fill(label, value)
        for label in spec["clears"]:
            form.fill(label, "")
        wait_for(lambda: form.save_enabled() or None, "Save enabled after edits", 5)
        form.press("Save")
        closed(form.dialog)
        (output,) = produced(directory, sources, 1, f"{name} metadata output")
        assert output.suffix == source.suffix and output.stem.startswith(source.stem + "_metadata_edited"), output.name
        expected = dict(fixture)
        for label, value in spec["edits"].items():
            expected[label] = spec.get("written", {}).get(label, value)
        for label in spec["clears"]:
            expected[label] = None
        assert read(output) == expected, (name, read(output), expected)
        assert expected != fixture
        invariants(source, output)
        assert sources == {path: digest(path) for path in sources}, f"{name}: source bytes changed"
        # 5) Reopen the produced file in the real editor; optionally clear one more field.
        reopen_dir, reopen_sources = workspace(
            f"mk-{name}-reopen", lambda d: shutil.copy2(output, d / f"reopened{source.suffix}"))
        reopened = reopen_dir / f"reopened{source.suffix}"
        form = open_editor(reopened.name, labels)
        check_prefill(form, {label: expected[label] or "" for label in labels})
        clear = spec.get("second_clear") if prefill_supported else None
        if clear:
            form.fill(clear, "")
            wait_for(lambda: form.save_enabled() or None, "Save enabled after clearing", 5)
            form.press("Save")
            closed(form.dialog)
            (second,) = produced(reopen_dir, reopen_sources, 1, f"{name} cleared output")
            after_clear = dict(expected)
            after_clear[clear] = None
            assert read(second) == after_clear, (name, read(second), after_clear)
            invariants(source, second)
            assert reopen_sources == {path: digest(path) for path in reopen_sources}
        else:
            form.press("Cancel")
            closed(form.dialog)
            assert_untouched(reopen_dir, reopen_sources)
        print(f"PASS: {spec['title']}: real fields {sorted(labels)}, unchanged/Escape/Cancel left no output, "
              f"Save wrote {sorted(spec['edits'])}"
              + (f" and removed {sorted(spec['clears'])}" if spec["clears"] else "")
              + (f", reopen cleared {clear}" if clear else ", reopen prefill verified")
              + ", independent content validation and unchanged sources")

    jpeg_tags = {
        "Description": "Original description", "Author": "Original author",
        "Copyright": "Original copyright", "Date": "2020:01:02 03:04:05", "Software": FIXTURE_SOFTWARE,
    }
    image_labels = ["Description", "Author", "Copyright", "Date"]
    run_family({
        "name": "jpeg", "title": "JPEG EXIF", "filename": "photo.jpg", "labels": image_labels, "prefill": True,
        "build": lambda path: make_jpeg(path, jpeg_tags["Description"], jpeg_tags["Author"],
                                        jpeg_tags["Copyright"], jpeg_tags["Date"]),
        "fixture": jpeg_tags, "read": exif_values, "invariants": jpeg_invariants,
        "edits": {"Description": "JPEG edited description", "Date": "2026-11-15"},
        "written": {"Date": EDITED_DATE_EXIF}, "clears": [], "second_clear": "Copyright",
    })

    tiff_tags = {
        "Description": "TIFF original description", "Author": "TIFF original author",
        "Copyright": "TIFF original copyright", "Date": None, "Software": FIXTURE_SOFTWARE,
    }
    run_family({
        "name": "tiff", "title": "TIFF EXIF", "filename": "scan.tiff", "labels": image_labels, "prefill": True,
        "build": lambda path: make_tiff(path, tiff_tags["Description"], tiff_tags["Author"], tiff_tags["Copyright"]),
        "fixture": tiff_tags, "read": exif_values, "invariants": tiff_invariants,
        "edits": {"Author": "TIFF edited author", "Date": "2026-11-15"},
        "written": {"Date": EDITED_DATE_EXIF}, "clears": ["Description"], "second_clear": "Copyright",
    })

    # Batch JPEG: empty prefill, filled field goes to every file, unfilled fields keep each file's value.
    def batch_inputs(directory):
        make_jpeg(directory / "one.jpg", "First description", "Batch author one", None, None)
        make_jpeg(directory / "two.jpg", "Second description", None, "Second copyright", None)
    batch_dir, batch_sources = workspace("mk-jpegbatch-source", batch_inputs)
    before = {path.name: exif_values(path) for path in batch_sources}
    assert before["one.jpg"] != before["two.jpg"]
    form = open_editor("2 files", image_labels)
    assert set(form.values().values()) == {""}, form.values()
    form.fill("Author", "")
    time.sleep(0.4)
    assert not form.save_enabled(), "batch empty field must not be a clearing change"
    form.fill("Date", "2026-11-15")
    wait_for(lambda: form.save_enabled() or None, "batch Save enabled", 5)
    form.press("Save")
    closed(form.dialog)
    outputs = produced(batch_dir, batch_sources, 2, "batch metadata outputs")
    for output in outputs:
        base = batch_dir / (output.name.split("_metadata_edited")[0] + ".jpg")
        assert base in batch_sources, output.name
        assert exif_values(output) == {**before[base.name], "Date": EDITED_DATE_EXIF}, (output.name, exif_values(output))
        jpeg_invariants(base, output)
    assert batch_sources == {path: digest(path) for path in batch_sources}
    print("PASS: JPEG batch editor: empty prefill, empty field is not a clear, Date written to both files, per-file EXIF preserved")

    # PDF Info dictionary: UTF-16 author prefill survives, Keywords (not editable) preserved.
    pdf_info = {
        "Title": "Original title", "Author": "Zo\u00eb Original",
        "Subject": "Original subject", "Keywords": "kw-keep",
    }
    run_family({
        "name": "pdf", "title": "PDF Info dictionary", "filename": "doc.pdf",
        "labels": ["Title", "Author", "Subject"], "prefill": True,
        "build": lambda path: make_pdf(path, 3, {
            "Title": "(Original title)", "Author": utf16_token(pdf_info["Author"]),
            "Subject": "(Original subject)", "Keywords": "(kw-keep)"}),
        "fixture": pdf_info, "read": pdf_reader, "invariants": pdf_invariants,
        "edits": {"Title": "Edited title"}, "clears": ["Subject"], "second_clear": "Author",
    })

    # Audio/video: ffmpeg stream copy; the editor currently cannot prefill (see gap report below).
    audio_labels = ["Title", "Artist", "Album", "Date", "Comment", "Copyright"]
    video_labels = ["Title", "Artist", "Date", "Comment", "Copyright"]
    media_keys = {"Title": "title", "Artist": "artist", "Album": "album", "Date": "date",
                  "Comment": "comment", "Copyright": "copyright"}
    media_fixture = {"Title": "Original title", "Artist": "Original artist", "Album": "Original album",
                     "Date": None, "Comment": None, "Copyright": None}
    common = ["-nostdin", "-v", "error"]
    tags = ["-metadata", "title=Original title", "-metadata", "artist=Original artist",
            "-metadata", "album=Original album"]

    def build_mp3(path):
        tool("ffmpeg", *common, "-f", "lavfi", "-i", "sine=frequency=440:duration=3:sample_rate=44100",
             "-c:a", "libmp3lame", "-b:a", "96k", *tags, path)

    def build_flac(path):
        tool("ffmpeg", *common, "-f", "lavfi", "-i", "sine=frequency=660:duration=2:sample_rate=44100",
             "-c:a", "flac", *tags, path)

    def build_mp4(path):
        tool("ffmpeg", *common, "-f", "lavfi", "-i", "testsrc=size=96x64:rate=5:duration=2",
             "-f", "lavfi", "-i", "sine=frequency=440:duration=2:sample_rate=44100",
             "-c:v", "mpeg4", "-g", "1", "-q:v", "5", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k",
             "-shortest", *tags, path)

    run_family({
        "name": "mp3", "title": "MP3 ID3 (ffmpeg stream copy)", "filename": "tone.mp3", "labels": audio_labels,
        "prefill": False, "build": build_mp3, "fixture": media_fixture, "read": media_reader(media_keys),
        "invariants": media_invariants(),
        "edits": {"Title": "Edited title", "Comment": "Edited comment", "Date": "2026-11-15"}, "clears": [],
    })
    run_family({
        "name": "flac", "title": "FLAC Vorbis comments (ffmpeg stream copy)", "filename": "tone.flac",
        "labels": audio_labels, "prefill": False, "build": build_flac, "fixture": media_fixture,
        "read": media_reader(media_keys),
        "invariants": media_invariants(decoded=("-map", "0:a")),
        "edits": {"Album": "Edited album", "Copyright": "Edited copyright"}, "clears": [],
    })
    run_family({
        "name": "mp4", "title": "MP4 video+audio (ffmpeg stream copy; no Album field, Album tag preserved)",
        "filename": "clip.mp4", "labels": video_labels, "prefill": False, "build": build_mp4,
        "fixture": media_fixture, "read": media_reader(media_keys),
        "invariants": media_invariants(decoded=("-map", "0:v")),
        "edits": {"Artist": "Edited artist", "Copyright": "Edited copyright", "Date": "2026-11-15"}, "clears": [],
    })

    # Unsupported by design: a BMP selection must not offer Edit Metadata (capabilities.rs 1369-1376).
    def bmp_input(directory):
        pattern_image((32, 32)).save(directory / "plain.bmp")
    bmp_dir, bmp_sources = workspace("mk-bmp-source", bmp_input)
    offered = offered_wedges()
    assert offered and "Edit Metadata" not in offered, sorted(offered)
    assert_untouched(bmp_dir, bmp_sources)
    print(f"PASS: BMP selection offers {sorted(offered)} and no Edit Metadata wedge")

    for family, labels in gaps:
        print(f"KNOWN PRODUCTION GAP (reported, not asserted): {family} editor shows {labels} empty although the file "
              "carries them; metadata_editor.rs current_values returns defaults for Audio/Video (lines 101-107), "
              "so existing tags cannot be seen, unchanged-compared or cleared from the UI; untouched tags are "
              "still preserved by `-map_metadata 0` (media.rs 1684-1706), which this run verified.")
    print("NOT COVERED: M4A (pre-existing mime_to_kind bug, no wedge offered); PNG is covered by tauri_dialog_smoke")
    print("NOT COVERED: TIFF without resolution tags; the shared pre-existing metadata writer rejects it with 'TIFF requires XResolution (0x011A) tag!'")
