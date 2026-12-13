#!/usr/bin/env python3
"""Real keyboard/accessibility dialog checks; no pixel inspection or captures."""
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import time
import zipfile

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image


def check_dialogs(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("dialog checks require a private nonzero local display")

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    def find(matches, limit=2048):
        # Search only Entropy's accessible tree: Dolphin has controls with the same names
        # (its toolbar "Split" button toggles split view).
        desktop = Atspi.get_desktop(0)
        queue = deque(
            app for index in range(desktop.get_child_count())
            if (app := desktop.get_child_at_index(index)) is not None and app.get_process_id() == app_pid
        )
        visited = 0
        while queue and visited < limit:
            node = queue.popleft()
            visited += 1
            try:
                if matches(node):
                    return node
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                continue
        return None

    def control(label, editable=False, roles=None):
        def matches(node):
            if node.get_name() != label:
                return False
            role = node.get_role_name()
            if roles is not None:
                return role in roles
            return role in ("entry", "text", "spin button") if editable else role == "push button"
        return find(matches, 1024)

    def preview(name, description):
        """A loaded preview still or thumbnail: its accessible name carries no loading/failed suffix."""
        return wait_for(lambda: find(lambda node: node.get_role_name() == "image" and node.get_name() == name),
                        description, 20)

    def entry(label):
        return wait_for(lambda: control(label, True), f"{label} input", 8)

    def text(label):
        return Atspi.Text.get_text(entry(label), 0, -1)

    def fill(label, value):
        assert entry(label).get_component_iface().grab_focus(), label
        xdo("key", "ctrl+a")
        if value:
            xdo("type", "--clearmodifiers", "--delay", "0", value)
        else:
            xdo("key", "BackSpace")

    def activate(label):
        node = wait_for(lambda: control(label), f"{label} button", 8)
        assert node.get_action_iface().do_action(0), label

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
        try:
            wait_for(lambda: xdo("getwindowfocus") == dialog, "native dialog focus", 5)
        except RuntimeError:
            print("Focus target:", dialog, repr(xdo("getwindowname", dialog)))
            for identifier in xdo("search", "--pid", str(app_pid)).splitlines():
                print("Native app window:", identifier, repr(xdo("getwindowname", identifier)))
            subprocess.run(
                ["/usr/bin/xprop", "-id", dialog, "WM_HINTS", "_NET_WM_STATE", "_NET_WM_WINDOW_TYPE", "_NET_WM_USER_TIME", "_NET_WM_USER_TIME_WINDOW"],
                env=environment, check=False,
            )
            subprocess.run(["/usr/bin/xprop", "-root", "_NET_ACTIVE_WINDOW"], env=environment, check=False)
            raise
        return dialog

    def open_wedge(label):
        """Open a Ctrl-wheel tool by its accessible wedge name for the focused selection."""
        from wheel_accessibility_smoke import action_points
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Control_L")
        try:
            shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "tools wheel", 5).splitlines()
            assert shown == [wheel], "dialog trigger recreated the wheel"
            try:
                point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
            except RuntimeError:
                print("Requested wedge:", label, "| offered accessible wedges:", sorted(action_points()))
                print("Source window:", repr(xdo("getwindowname", source_window)), "| visible wheel:", xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"))
                raise
            xdo("mousemove", *point)
            time.sleep(0.08)
        finally:
            xdo("keyup", "Control_L")
        return await_dialog()

    def closed(dialog):
        wait_for(lambda: not xdo("search", "--onlyvisible", "--pid", str(app_pid)), "dialog close", 5)
        wait_for(lambda: not xdo("getwindowgeometry", "--shell", dialog), "dialog destruction", 5)

    metadata_dir = Path(scratch) / "metadata-inputs"
    metadata_dir.mkdir()
    source = metadata_dir / "source.png"
    exif = Image.Exif()
    exif[270] = "Original description"
    exif[315] = "Original author"
    Image.new("RGB", (64, 64), "#3157D5").save(source, exif=exif)
    original = digest(source)
    navigate(metadata_dir)
    dialog = open_wedge("Edit Metadata")
    assert text("Description") == "Original description"
    assert text("Author") == "Original author"
    fill("Description", "Must be discarded")
    xdo("key", "Escape")
    closed(dialog)
    assert set(metadata_dir.iterdir()) == {source}
    assert digest(source) == original
    dialog = open_wedge("Edit Metadata")
    assert text("Description") == "Original description"
    fill("Description", "Local edited description")
    activate("Save")
    closed(dialog)
    edited = wait_for(lambda: next(metadata_dir.glob("source_metadata_edited*.png"), None), "metadata output", 15)
    with Image.open(edited) as image, Image.open(source) as original_image:
        assert image.getexif()[270] == "Local edited description"
        assert image.getexif()[315] == "Original author", "unchanged author was overwritten"
        assert image.convert("RGB").tobytes() == original_image.convert("RGB").tobytes()
    assert digest(source) == original

    clearing_dir = Path(scratch) / "metadata-clear"
    clearing_dir.mkdir()
    clearing_source = clearing_dir / "source.png"
    clearing_source.write_bytes(edited.read_bytes())
    before_clear = digest(clearing_source)
    navigate(clearing_dir)
    dialog = open_wedge("Edit Metadata")
    assert text("Author") == "Original author"
    fill("Author", "")
    activate("Save")
    closed(dialog)
    cleared = wait_for(lambda: next(clearing_dir.glob("source_metadata_edited*.png"), None), "cleared metadata output", 15)
    with Image.open(cleared) as image:
        assert 315 not in image.getexif(), "cleared author was retained"
        assert image.getexif()[270] == "Local edited description"
    assert digest(clearing_source) == before_clear
    print("PASS: real metadata prefill, Escape discard, changed/unchanged/cleared EXIF, independent Pillow decode and unchanged sources")

    resize_dir = Path(scratch) / "resize-inputs"
    resize_dir.mkdir()
    sources = {}
    for name in ("one.png", "two.png"):
        path = resize_dir / name
        Image.new("RGB", (64, 64), "#3157D5").save(path)
        sources[path] = digest(path)
    navigate(resize_dir)
    dialog = open_wedge("Resize")
    fill("Width (0 = auto)", "32")
    fill("Height (0 = auto)", "32")
    activate("Cancel")
    closed(dialog)
    assert set(resize_dir.iterdir()) == set(sources)
    dialog = open_wedge("Resize")
    fill("Width (0 = auto)", "32")
    fill("Height (0 = auto)", "32")
    # Every selected image gets a decoded thumbnail carrying its true size.
    preview("Image 1, 64×64", "first batch thumbnail")
    preview("Image 2, 64×64", "second batch thumbnail")
    activate("Resize")
    closed(dialog)
    outputs = wait_for(lambda: paths if len(paths := set(resize_dir.glob("*.png")) - set(sources)) == 2 else None, "batch resize outputs", 20)
    for path in outputs:
        with Image.open(path) as image:
            image.load()
            assert image.size == (32, 32), (path, image.size)
    assert sources == {path: digest(path) for path in sources}
    print("PASS: real batch Resize Cancel/Run, independently decoded dimensions and unchanged original SHA-256")

    # ----- Remaining generic operation dialogs reachable from the Ctrl wheel -----
    # Direct operations (Compress, Strip Metadata, Extract Audio, Mute, Merge,
    # Create/Extract Archive, Convert wedges) intentionally have no dialog;
    # Convert/Compress/Media-preset/Extract-Pages/Find-Duplicates forms have no
    # wheel entry point and are not exercised here.
    engines = Path(environment["ENTROPY_INSTALL_ROOT"]) / "engines"
    video_encode_timeout = 90

    def tool(name, *arguments):
        result = subprocess.run(
            [str(engines / name), *map(str, arguments)],
            env=environment, capture_output=True, timeout=video_encode_timeout, check=False,
        )
        assert result.returncode == 0, (name, result.stderr[-400:])
        return result.stdout

    def probe(path):
        return json.loads(tool("ffprobe", "-v", "error", "-show_format", "-show_streams", "-of", "json", path))

    def pattern_png(path, size):
        width, height = size
        data = bytes(
            channel
            for y in range(height) for x in range(width)
            for channel in ((x * 4) % 256, (y * 5) % 256, ((x + y) * 3) % 256)
        )
        Image.frombytes("RGB", size, data).save(path)

    def make_pdf(path, pages):
        """Small uncompressed PDF whose page N shows the text PAGE-N."""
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
        body = bytearray(b"%PDF-1.4\n")
        offsets = []
        for number, payload in enumerate(objects, 1):
            offsets.append(len(body))
            body += f"{number} 0 obj\n".encode() + payload + b"\nendobj\n"
        xref = len(body)
        body += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
        for offset in offsets:
            body += f"{offset:010d} 00000 n \n".encode()
        body += f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
        path.write_bytes(bytes(body))

    def pdf_structure(path):
        """Independent qpdf validation: returns (page count, /Rotate values, page markers)."""
        tool("qpdf", "--check", path)
        pages = int(tool("qpdf", "--show-npages", path).strip())
        qdf = tool("qpdf", "--qdf", "--object-streams=disable", path, "-")
        rotations = [int(value) for value in re.findall(rb"/Rotate (\d+)", qdf)]
        markers = [int(value) for value in re.findall(rb"\(PAGE-(\d+)\)", qdf)]
        return pages, rotations, markers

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
        """Wait for exactly `count` new published files and let late extras surface."""
        wait_for(lambda: len(visible_files(directory) - set(sources)) >= count, description, 30)
        time.sleep(0.5)
        files = visible_files(directory) - set(sources)
        assert len(files) == count, (description, sorted(path.name for path in files))
        return sorted(files)

    def assert_untouched(directory, sources):
        assert visible_files(directory) == set(sources), sorted(path.name for path in directory.iterdir())
        assert sources == {path: digest(path) for path in sources}, "source bytes changed"

    def stays_open(dialog, directory, sources):
        """A rejected submission keeps the same dialog open and publishes nothing."""
        time.sleep(1.0)
        assert visible_dialog() == dialog, "rejected input closed the dialog"
        assert visible_files(directory) == set(sources), "rejected input published output"

    def choose(label, presses):
        node = wait_for(lambda: control(label, roles=("combo box",)), f"{label} selector", 8)
        assert node.get_component_iface().grab_focus(), label
        # The listbox opens on the current choice, moves with Down and commits with Return.
        for _ in range(presses + 1):
            xdo("key", "Down")
            time.sleep(0.05)
        xdo("key", "Return")
        time.sleep(0.05)

    def switch(label):
        node = wait_for(lambda: control(label, roles=("check box", "toggle button", "switch")), f"{label} switch", 8)
        assert node.get_component_iface().grab_focus(), label
        xdo("key", "space")

    # Batch Crop: Cancel discards edits, zero width is rejected in place, Run crops both files exactly.
    def crop_inputs(directory):
        pattern_png(directory / "one.png", (64, 48))
        pattern_png(directory / "two.png", (64, 48))
    crop_dir, crop_sources = workspace("crop-inputs", crop_inputs)
    dialog = open_wedge("Crop")
    fill("X", "8")
    fill("Width", "16")
    activate("Cancel")
    closed(dialog)
    assert_untouched(crop_dir, crop_sources)
    dialog = open_wedge("Crop")
    fill("X", "16")
    fill("Y", "8")
    fill("Width", "0")
    fill("Height", "24")
    activate("Crop")
    stays_open(dialog, crop_dir, crop_sources)
    fill("Width", "32")
    activate("Crop")
    closed(dialog)
    for output in produced(crop_dir, crop_sources, 2, "batch crop outputs"):
        with Image.open(output) as image, Image.open(crop_dir / output.name.replace("_cropped", "")) as original_image:
            image.load()
            assert image.size == (32, 24), (output, image.size)
            assert image.convert("RGB").tobytes() == original_image.convert("RGB").crop((16, 8, 48, 32)).tobytes(), output
    assert crop_sources == {path: digest(path) for path in crop_sources}
    print("PASS: real batch Crop Cancel, rejected zero width, exact decoded crop pixels and unchanged originals")

    # Batch Resize with Preserve aspect ratio: width-only target keeps the 2:1 ratio.
    def aspect_inputs(directory):
        pattern_png(directory / "wide-one.png", (64, 32))
        pattern_png(directory / "wide-two.png", (64, 32))
    aspect_dir, aspect_sources = workspace("resize-aspect-inputs", aspect_inputs)
    dialog = open_wedge("Resize")
    switch("Preserve aspect ratio")
    fill("Width (0 = auto)", "32")
    activate("Resize")
    closed(dialog)
    for output in produced(aspect_dir, aspect_sources, 2, "aspect resize outputs"):
        with Image.open(output) as image:
            image.load()
            assert image.size == (32, 16), (output, image.size)
    assert aspect_sources == {path: digest(path) for path in aspect_sources}
    print("PASS: real batch Resize Preserve aspect ratio produced 32x16 from 64x32 sources")

    # Batch Rotate: choose 90 degrees counter-clockwise and compare pixels with Pillow.
    def rotate_inputs(directory):
        pattern_png(directory / "one.png", (64, 48))
        pattern_png(directory / "two.png", (64, 48))
    rotate_dir, rotate_sources = workspace("rotate-inputs", rotate_inputs)
    dialog = open_wedge("Rotate")
    choose("Angle", 2)
    activate("Rotate")
    closed(dialog)
    for output in produced(rotate_dir, rotate_sources, 2, "batch rotate outputs"):
        with Image.open(output) as image, Image.open(rotate_dir / output.name.replace("_rotated", "")) as original_image:
            image.load()
            assert image.size == (48, 64), (output, image.size)
            assert image.convert("RGB").tobytes() == original_image.convert("RGB").rotate(90, expand=True).tobytes(), output
    assert rotate_sources == {path: digest(path) for path in rotate_sources}
    print("PASS: real batch Rotate 90 degrees counter-clockwise matched independent Pillow pixels")

    # PDF Rotate Pages (single PDF has no image editor) and Split.
    def pdf_inputs(directory):
        make_pdf(directory / "doc.pdf", 3)
    pdf_dir, pdf_sources = workspace("pdf-rotate-inputs", pdf_inputs)
    assert pdf_structure(pdf_dir / "doc.pdf") == (3, [], [1, 2, 3])
    dialog = open_wedge("Rotate Pages")
    choose("Angle", 1)
    activate("Cancel")
    closed(dialog)
    assert_untouched(pdf_dir, pdf_sources)
    dialog = open_wedge("Rotate Pages")
    choose("Angle", 1)
    activate("Rotate")
    closed(dialog)
    (rotated,) = produced(pdf_dir, pdf_sources, 1, "PDF rotate output")
    assert pdf_structure(rotated) == (3, [180, 180, 180], [1, 2, 3]), pdf_structure(rotated)
    assert pdf_sources == {path: digest(path) for path in pdf_sources}
    print("PASS: real PDF Rotate Pages Cancel/Run produced qpdf-valid 3-page PDF with every page rotated 180")

    split_dir, split_sources = workspace("pdf-split-inputs", pdf_inputs)
    dialog = open_wedge("Split")
    fill("Pages", "2")
    activate("Cancel")
    closed(dialog)
    assert_untouched(split_dir, split_sources)
    dialog = open_wedge("Split")
    fill("Pages", "")
    activate("Split")
    stays_open(dialog, split_dir, split_sources)
    fill("Pages", "1-2, 3")
    activate("Split")
    closed(dialog)
    parts = produced(split_dir, split_sources, 2, "PDF split outputs")
    structures = sorted(pdf_structure(part) for part in parts)
    assert structures == [(1, [], [3]), (2, [], [1, 2])], structures
    assert split_sources == {path: digest(path) for path in split_sources}
    print("PASS: real PDF Split Cancel, rejected empty ranges, and 1-2/3 qpdf-valid parts with original page markers")

    # Audio Trim and Bitrate, video Extract Frames from bounded FFmpeg-generated fixtures.
    media_dir = Path(scratch) / "media-fixtures"
    media_dir.mkdir()
    # M4A is deliberately avoided: infer reports M4A content as audio/m4a, which
    # entropy-core's mime_to_kind does not map, so the native wheel offers nothing for it.
    audio_fixture = media_dir / "tone.mp3"
    tool("ffmpeg", "-v", "error", "-f", "lavfi", "-i", "anoisesrc=duration=4:color=pink:sample_rate=44100:amplitude=0.3",
         "-c:a", "libmp3lame", "-b:a", "128k", audio_fixture)
    video_fixture = media_dir / "clip.mp4"
    tool("ffmpeg", "-v", "error", "-f", "lavfi", "-i", "testsrc=size=96x64:rate=5:duration=5",
         "-c:v", "mpeg4", "-g", "1", "-q:v", "5", "-pix_fmt", "yuv420p", video_fixture)
    audio_info = probe(audio_fixture)
    assert abs(float(audio_info["format"]["duration"]) - 4.0) < 0.3, audio_info["format"]
    original_bitrate = int(audio_info["format"]["bit_rate"])

    def audio_inputs(directory):
        shutil.copy2(audio_fixture, directory / "tone.mp3")
    trim_dir, trim_sources = workspace("audio-trim-inputs", audio_inputs)
    dialog = open_wedge("Trim")
    fill("Start", "1")
    fill("End", "3")
    activate("Cancel")
    closed(dialog)
    assert_untouched(trim_dir, trim_sources)
    dialog = open_wedge("Trim")
    fill("Start", "3")
    fill("End", "2")
    activate("Trim")
    stays_open(dialog, trim_dir, trim_sources)
    fill("Start", "1")
    fill("End", "3")
    activate("Trim")
    closed(dialog)
    (trimmed,) = produced(trim_dir, trim_sources, 1, "audio trim output")
    trimmed_info = probe(trimmed)
    assert [stream["codec_type"] for stream in trimmed_info["streams"]] == ["audio"], trimmed_info["streams"]
    assert 1.6 <= float(trimmed_info["format"]["duration"]) <= 2.4, trimmed_info["format"]
    assert trim_sources == {path: digest(path) for path in trim_sources}
    print("PASS: real audio Trim Cancel, rejected start>=end, and ffprobe-measured 1s-3s clip with unchanged source")

    bitrate_dir, bitrate_sources = workspace("audio-bitrate-inputs", audio_inputs)
    dialog = open_wedge("Bitrate")
    fill("Bitrate", "32")
    activate("Cancel")
    closed(dialog)
    assert_untouched(bitrate_dir, bitrate_sources)
    dialog = open_wedge("Bitrate")
    fill("Bitrate", "0")
    activate("Change Bitrate")
    stays_open(dialog, bitrate_dir, bitrate_sources)
    fill("Bitrate", "64")
    activate("Change Bitrate")
    closed(dialog)
    (reencoded,) = produced(bitrate_dir, bitrate_sources, 1, "audio bitrate output")
    reencoded_info = probe(reencoded)
    assert [stream["codec_type"] for stream in reencoded_info["streams"]] == ["audio"], reencoded_info["streams"]
    assert abs(float(reencoded_info["format"]["duration"]) - 4.0) < 0.4, reencoded_info["format"]
    assert 0 < int(reencoded_info["format"]["bit_rate"]) < original_bitrate * 0.8, (reencoded_info["format"], original_bitrate)
    assert bitrate_sources == {path: digest(path) for path in bitrate_sources}
    print("PASS: real audio Bitrate Cancel, rejected zero bitrate, and ffprobe-measured lower-bitrate output")

    def video_inputs(directory):
        shutil.copy2(video_fixture, directory / "clip.mp4")
    frames_dir, frames_sources = workspace("video-frames-inputs", video_inputs)
    dialog = open_wedge("Extract Frames")
    fill("Maximum (0 = all)", "4")
    activate("Cancel")
    closed(dialog)
    assert_untouched(frames_dir, frames_sources)
    dialog = open_wedge("Extract Frames")
    fill("Interval", "1000")
    fill("Maximum (0 = all)", "2")
    # The preview decodes exactly the stills the job will extract.
    preview("Frame at 0:00", "first extracted-frame preview")
    preview("Frame at 0:01", "second extracted-frame preview")
    wait_for(lambda: find(lambda node: (node.get_name() or "").startswith("Frame at 0:02")) is None,
             "preview settles on the two frames the maximum allows", 5)
    choose("Format", 1)
    activate("Extract Frames")
    closed(dialog)
    frames = produced(frames_dir, frames_sources, 2, "video frame outputs")
    for frame in frames:
        with Image.open(frame) as image:
            image.load()
            assert image.format == "JPEG" and image.size == (96, 64), (frame, image.format, image.size)
    assert frames_sources == {path: digest(path) for path in frames_sources}
    print("PASS: real video Extract Frames Cancel/Run produced exactly two decoded 96x64 JPEG stills")

    # Video Trim uses the video re-mux path rather than the audio-only one.
    vtrim_dir, vtrim_sources = workspace("video-trim-inputs", video_inputs)
    dialog = open_wedge("Trim")
    # The timeline selects the whole 5 s clip; its end handle is a keyboard slider bound to the End field.
    end_handle = wait_for(lambda: find(lambda node: node.get_role_name() == "slider" and node.get_name() == "Trim end"), "trim end handle", 10)
    wait_for(lambda: text("End") == "5", "timeline seeded with the clip duration", 10)
    assert end_handle.get_component_iface().grab_focus(), "Trim end"
    xdo("key", "Left")
    wait_for(lambda: text("End") == "4", "end handle moved the End field", 5)
    preview("Frame at 0:04", "frame preview at the end handle")
    fill("Start", "1")
    fill("End", "3")
    activate("Trim")
    closed(dialog)
    (vtrimmed,) = produced(vtrim_dir, vtrim_sources, 1, "video trim output")
    vtrim_info = probe(vtrimmed)
    video_streams = [stream for stream in vtrim_info["streams"] if stream["codec_type"] == "video"]
    assert len(video_streams) == 1 and (video_streams[0]["width"], video_streams[0]["height"]) == (96, 64), vtrim_info["streams"]
    assert 1.6 <= float(vtrim_info["format"]["duration"]) <= 2.4, vtrim_info["format"]
    assert vtrim_sources == {path: digest(path) for path in vtrim_sources}
    print("PASS: real video Trim 1s-3s produced a 96x64 ffprobe-measured clip with unchanged source")

    # Existing-output selection. Batch Resize (width 32, no aspect) publishes
    # <stem>_resized.png beside each source; the colliding destination is created
    # after the dialog opened (the selection is already fixed) and before Run.
    # Home selects the first option so the choice never depends on the settings default.
    def collision_case(name, policy_presses, existing):
        def inputs(directory):
            pattern_png(directory / "one.png", (64, 32))
            pattern_png(directory / "two.png", (64, 32))
        directory, sources = workspace(name, inputs)
        dialog = open_wedge("Resize")
        sentinels = {}
        for stem in existing:
            path = directory / f"{stem}_resized.png"
            path.write_bytes(f"pre-existing {stem} destination\x00\xff\n".encode("latin-1"))
            sentinels[path] = path.read_bytes()
        fill("Width (0 = auto)", "32")
        node = wait_for(lambda: control("Existing output", roles=("combo box",)), "Existing output selector", 8)
        assert node.get_component_iface().grab_focus(), "Existing output"
        xdo("key", "Home")
        for _ in range(policy_presses):
            xdo("key", "Down")
            time.sleep(0.05)
        xdo("key", "Return")  # Home opens the listbox on the first option; Return commits.
        time.sleep(0.05)
        activate("Resize")
        closed(dialog)
        return directory, sources, sentinels

    def assert_sentinels(sentinels):
        for path, content in sentinels.items():
            assert path.read_bytes() == content, f"existing destination was overwritten: {path.name}"

    # Skip existing: one_resized.png is protected, two_resized.png is still produced.
    directory, sources, sentinels = collision_case("collision-skip-inputs", 1, ["one"])
    wait_for(lambda: (directory / "two_resized.png").exists(), "skip-case unaffected output", 20)
    time.sleep(1.0)
    assert visible_files(directory) == set(sources) | set(sentinels) | {directory / "two_resized.png"}, sorted(p.name for p in directory.iterdir())
    assert_sentinels(sentinels)
    with Image.open(directory / "two_resized.png") as image:
        image.load()
        assert image.size == (32, 32), image.size
    assert sources == {path: digest(path) for path in sources}

    # Fail on collision: every destination already exists, so nothing is replaced or added.
    directory, sources, sentinels = collision_case("collision-fail-inputs", 2, ["one", "two"])
    time.sleep(3.0)
    assert visible_files(directory) == set(sources) | set(sentinels), sorted(p.name for p in directory.iterdir())
    assert_sentinels(sentinels)
    assert sources == {path: digest(path) for path in sources}

    # Auto-rename: the existing file is kept and the new result gets a different, non-clobbering name.
    directory, sources, sentinels = collision_case("collision-rename-inputs", 0, ["one"])
    created = produced(directory, set(sources) | set(sentinels), 2, "auto-rename outputs")
    assert_sentinels(sentinels)
    assert (directory / "two_resized.png") in created, [p.name for p in created]
    (renamed,) = [path for path in created if path.name != "two_resized.png"]
    assert renamed.name.startswith("one_resized") and renamed.suffix == ".png", renamed.name
    for output in created:
        with Image.open(output) as image:
            image.load()
            assert image.size == (32, 32), (output, image.size)
    assert sources == {path: digest(path) for path in sources}
    print("PASS: real Existing output Skip/Fail/Auto-rename protected pre-existing destination bytes and produced only the expected files")

    # Archive Inspect (confirm-only form): Cancel creates nothing, Run writes a JSON report.
    def archive_inputs(directory):
        with zipfile.ZipFile(directory / "sample.zip", "w") as archive:
            archive.writestr("alpha.txt", "alpha\n")
            archive.writestr("nested/beta.bin", bytes(range(32)))
    inspect_dir, inspect_sources = workspace("archive-inspect-inputs", archive_inputs)
    dialog = open_wedge("Inspect")
    activate("Cancel")
    closed(dialog)
    assert_untouched(inspect_dir, inspect_sources)
    dialog = open_wedge("Inspect")
    activate("Inspect")
    closed(dialog)
    (report_path,) = produced(inspect_dir, inspect_sources, 1, "archive inspection report")
    report = json.loads(report_path.read_text())
    assert isinstance(report, list) and len(report) == 1, report
    inspection = report[0]["inspection"]
    names = {entry["name"].rstrip("/") for entry in inspection["entries"] if not entry["is_dir"]}
    with zipfile.ZipFile(inspect_dir / "sample.zip") as archive:
        assert names == {member.rstrip("/") for member in archive.namelist() if not member.endswith("/")}, names
    assert inspection["format"] == "Zip" and Path(report[0]["input"]) == inspect_dir / "sample.zip", report
    assert inspect_sources == {path: digest(path) for path in inspect_sources}
    print("PASS: real archive Inspect Cancel/Run wrote a JSON report matching the ZIP members without modifying it")
