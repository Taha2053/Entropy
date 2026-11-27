#!/usr/bin/env python3
"""Real native Convert-wheel checks for every source family, validated independently.

Run only through smoke-tauri-wheel.py --convert-kinds (10 homogeneous routes), --convert-images
(PNG -> 7 targets and 7 real input formats -> PNG) or
--convert-mixed (different-format selections: native no-wheel eligibility, with a same-format positive control) (private nonzero display, private
bus, ENTROPY_INSTALL_ROOT pointing at the verified private bundle). Each scenario puts
one generated fixture (or a mixed pair) in its own directory, navigates real Dolphin
there, selects everything, holds Shift, moves the pointer to the wedge found through
accessibility (action_points, never fixed slots), and releases. The published output is
then decoded by validators that share no code with the product: ffprobe, Pillow, qpdf,
stdlib csv/tarfile/zipfile/html.parser. Source bytes and directory contents are checked.

Wedge labels come from conversion_wheel_items in entropy-core/src/capabilities.rs:
  Video: MP3 | Audio: FLAC | Image: TIFF, BMP, PDF, JPG, PNG | PDF: TXT, JPG, PNG
  Document(.txt): HTML | Spreadsheet(.csv): TSV | Subtitle(.srt): VTT | Archive(.zip): TAR
A selection of several files offers the intersection of those lists (PNG + PDF: JPG, PNG).
A missing wedge fails with the offered labels; nothing is skipped.
"""
import csv
import gzip
import hashlib
import importlib.util
import html.parser
import io
import json
import re
import subprocess
import tarfile
import time
import zipfile
from pathlib import Path

from PIL import Image

from tauri_metadata_kinds_smoke import make_pdf

SOURCE_TEXT = "Entropy conversion fixture\nSecond line, with comma\nUnicode: café ✓\n"
SOURCE_CSV = [["name", "note", "n"], ["alpha", "has, comma", "1"], ["beta", 'quote "q"', "2"]]
SOURCE_SRT = [("00:00:01,000", "00:00:02,500", "First cue"), ("00:00:03,000", "00:00:04,000", "Second cue")]
ARCHIVE_MEMBERS = {"a.txt": b"alpha\n", "dir/b.bin": bytes(range(256)) * 4}


NO_WHEEL_SECONDS = 1.5
WHEEL_TITLE = "Entropy Wheel"
# Shift = convert formats, Ctrl = file tools, Alt = file actions (every wheel category).
HOLD_MODIFIERS = ("Shift_L", "Control_L", "Alt_L")


def _map_observer():
    """Reuse the X11 MapNotify observer of benchmark-wheel-map.py (polling cannot prove a first flash)."""
    path = Path(__file__).with_name("benchmark-wheel-map.py")
    spec = importlib.util.spec_from_file_location("benchmark_wheel_map", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module, module.MapObserver()


def _wheel_mapped(module, observer, app_pid):
    """True when any queued X MapNotify belongs to the app's wheel client window."""
    while observer.x.XPending(observer.display):
        event = module.Event()
        observer.x.XNextEvent(observer.display, module.C.byref(event))
        if event.type == 19 and observer.client(event.mapped.window, app_pid, WHEEL_TITLE):
            return True
    return False


def _directory_state(directory):
    files = sorted(path for path in directory.iterdir() if not path.name.startswith("."))
    return {path: hashlib.sha256(path.read_bytes()).digest() for path in files}


def _observe_no_wheel(xdo, module, observer, app_pid, seconds, description, step=None):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        assert not _wheel_mapped(module, observer, app_pid), f"{description}: the wheel was mapped"
        assert not xdo("search", "--onlyvisible", "--name", f"^{WHEEL_TITLE}$"), f"{description}: the wheel is visible"
        if step is not None:
            step()
        time.sleep(0.02)
    assert not _wheel_mapped(module, observer, app_pid), f"{description}: the wheel was mapped"


def assert_no_wheel_for_selection(xdo, source_window, app_pid, directory, description, seconds=NO_WHEEL_SECONDS):
    """Select everything in the already-open Dolphin directory and hold each modifier long enough for
    the wheel to map; fail on any MapNotify of the wheel client, any output or any changed byte."""
    module, observer = _map_observer()
    state = _directory_state(directory)
    try:
        for modifier in HOLD_MODIFIERS:
            xdo("windowactivate", "--sync", source_window)
            xdo("key", "Escape")
            xdo("key", "ctrl+a")
            xdo("mousemove", "400", "300")
            time.sleep(0.2)
            observer.discard()
            xdo("keydown", modifier)
            try:
                moved = [False]

                def step():
                    if not moved[0]:
                        moved[0] = True
                        xdo("mousemove", "420", "220")  # where a wedge would be

                _observe_no_wheel(xdo, module, observer, app_pid, seconds, f"{description} {modifier}", step)
            finally:
                xdo("keyup", modifier)
            time.sleep(0.4)
            assert not _wheel_mapped(module, observer, app_pid), f"{description} {modifier}: the wheel mapped on release"
            assert _directory_state(directory) == state, f"{description} {modifier}: outputs appeared or bytes changed"
        assert not xdo("search", "--onlyvisible", "--name", f"^{WHEEL_TITLE}$")
        if observer.errors:
            raise RuntimeError(f"native observer X errors: {observer.errors}")
    finally:
        observer.close()


def assert_cli_no_wheel(xdo, environment, binary, app_pid, directory, paths, description):
    """Explicit `--overlay` launches (every category and the default) over a selection must not map the wheel."""
    module, observer = _map_observer()
    state = _directory_state(directory)
    try:
        for category in ("conversion", "tools", "actions", None):
            command = [str(binary), "--overlay"] + ([f"--wheel={category}"] if category else []) + ["--", *[p.name for p in paths]]
            observer.discard()
            subprocess.run(command, cwd=directory, env=environment, capture_output=True, timeout=8, check=False)
            _observe_no_wheel(xdo, module, observer, app_pid, NO_WHEEL_SECONDS, f"{description} {category}")
            time.sleep(0.4)
            assert _directory_state(directory) == state, f"{description} {category}: outputs appeared or bytes changed"
    finally:
        observer.close()


def _xdnd_pieces(environment):
    from wheel_xdnd_security_smoke import ORIGIN, uri_list
    from xdnd_source_fixture import URI_LIST, XdndSource, private_display_name
    return ORIGIN, uri_list, URI_LIST, XdndSource, private_display_name(environment.get("DISPLAY"))


def assert_xdnd_no_wheel(xdo, wait_for, environment, wheel, app_pid, directory, paths, description):
    """A real XDND source dragging a different-format selection must never produce a wheel or accepted drop."""
    origin, uri_list, uri_mime, source_class, display = _xdnd_pieces(environment)
    module, observer = _map_observer()
    state = _directory_state(directory)
    try:
        observer.discard()
        with source_class(xdo, display) as source:
            try:
                target = source.start(origin, {uri_mime: uri_list(*paths)})
            except RuntimeError as error:
                # Destination never mapped at all: still no wheel, but say so; the positive control proves the fixture works.
                assert "XdndAware destination" in str(error), error
                print(f"NOTE: {description}: Entropy never mapped an XDND destination for this payload")
                target = None
            if target is not None:
                source.enter(target)
                deadline = time.monotonic() + NO_WHEEL_SECONDS + 0.5

                def watch():
                    assert not _wheel_mapped(module, observer, app_pid), f"{description}: the wheel was mapped"
                    assert not xdo("search", "--onlyvisible", "--name", f"^{WHEEL_TITLE}$"), f"{description}: the wheel is visible"
                    return time.monotonic() >= deadline

                source.hover_until(target, source.anchor, watch, f"{description} observation", wait_for, seconds=NO_WHEEL_SECONDS + 5)
                assert not source.accepted_since(0), f"{description}: accepted {source.statuses}"
                source.drop(target)
                source.pump(0.6)
                if source.finished is not None:
                    assert not source.finished.success, f"{description}: drop finished successfully"
            source.release_button()
        time.sleep(0.75)
        assert not _wheel_mapped(module, observer, app_pid), f"{description}: the wheel was mapped"
        assert not xdo("search", "--onlyvisible", "--name", f"^{WHEEL_TITLE}$")
        assert _directory_state(directory) == state, f"{description}: outputs appeared or bytes changed"
    finally:
        observer.close()


def assert_xdnd_same_format_pair_converts(xdo, wait_for, environment, wheel, app_pid, scratch):
    """Positive XDND control: two PNGs show the wheel, accept Copy and drop on JPG to produce two decoded JPEGs."""
    from wheel_accessibility_smoke import action_points
    origin, uri_list, uri_mime, source_class, display = _xdnd_pieces(environment)
    directory = Path(scratch) / "conv-xdnd-png-pair"
    directory.mkdir()
    paths = [directory / "a.png", directory / "b.png"]
    for path, colour in zip(paths, ("#3157D5", "#D53157")):
        Image.new("RGB", (64, 48), colour).save(path)
    state = _directory_state(directory)

    def visible():
        return xdo("search", "--onlyvisible", "--name", f"^{WHEEL_TITLE}$").splitlines()

    with source_class(xdo, display) as source:
        target = source.start(origin, {uri_mime: uri_list(*paths)})
        source.enter(target)
        source.hover_until(
            target, source.anchor,
            lambda: source.accepted_quiescent() and visible() == [wheel],
            "same-format drag wheel and accepting status", wait_for,
        )
        point = wait_for(lambda: action_points().get("JPG"), "accessible JPG wedge", 5)
        xdo("mousemove", *point)
        mark = len(source.statuses)
        source.position(target, *point, "copy")
        sent = time.monotonic()
        wait_for(
            source.polled(lambda: time.monotonic() - sent >= 0.4 and source.accepted_quiescent(mark)),
            "accepting status on the JPG wedge", 8,
        )
        source.drop(target)
        source.release_button()
        wait_for(source.polled(lambda: source.finished is not None), "XdndFinished", 15)
        assert source.finished == (True, "copy"), source.finished
    wait_for(lambda: not visible(), "wheel hide", 5)
    wait_for(lambda: len(set(directory.iterdir()) - set(state)) >= 2, "same-format XDND outputs", 30)
    time.sleep(0.75)
    created = sorted(set(directory.iterdir()) - set(state))
    assert len(created) == 2 and all(p.name.endswith(".jpg") and "_converted_" in p.name for p in created), created
    for output in created:
        with Image.open(output) as image:
            image.load()
            assert image.format == "JPEG" and image.size == (64, 48), (image.format, image.size)
    assert {path: hashlib.sha256(path.read_bytes()).digest() for path in paths} == state, "sources changed"


def _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed, images=False, text_archives=False, binary=None):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("conversion kind checks require a private nonzero local display")
    root = Path(environment.get("ENTROPY_INSTALL_ROOT", ""))
    engines = root / "engines"
    if not root.is_absolute() or not engines.is_dir():
        raise RuntimeError(f"ENTROPY_INSTALL_ROOT must be an absolute private bundle with engines/: {root}")

    def tool(name, *arguments):
        executable = engines / name
        if not executable.is_file():
            raise RuntimeError(f"private engine missing: {executable}")
        result = subprocess.run(
            [str(executable), *map(str, arguments)],
            env=environment, capture_output=True, timeout=60, check=False,
        )
        assert result.returncode == 0, (name, (result.stdout[-400:] + result.stderr[-400:]).decode("utf-8", "replace"))
        return result.stdout

    def probe(path):
        return json.loads(tool("ffprobe", "-v", "error", "-show_format", "-show_streams", "-of", "json", path))

    def audio_info(path):
        info = probe(path)
        streams = info["streams"]
        assert [s["codec_type"] for s in streams] == ["audio"], [s["codec_type"] for s in streams]
        return streams[0], float(info["format"]["duration"])

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    # ----- Fixtures -----
    def build_png(path):
        image = Image.new("RGB", (64, 48))
        image.putdata([((x * 4) % 256, (y * 5) % 256, (x + y) % 256) for y in range(48) for x in range(64)])
        image.save(path)

    def build_mp4(path):
        tool("ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", "testsrc=size=64x48:rate=10:duration=1",
             "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=1",
             "-c:v", "mpeg4", "-c:a", "aac", "-shortest", "-y", path)

    def build_mp3(path):
        tool("ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=1",
             "-c:a", "libmp3lame", "-y", path)

    def build_csv(path):
        with path.open("w", newline="", encoding="utf-8") as handle:
            csv.writer(handle).writerows(SOURCE_CSV)

    def build_srt(path):
        path.write_text("".join(
            f"{index}\n{start} --> {end}\n{text}\n\n" for index, (start, end, text) in enumerate(SOURCE_SRT, 1)
        ), encoding="utf-8")

    def build_zip(path):
        with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
            for name, data in ARCHIVE_MEMBERS.items():
                archive.writestr(name, data)

    # ----- Text/archive fixtures (stdlib only; no engines involved) -----
    DECOY_MEMBERS = {"decoy.txt": b"decoy member, must survive\n"}
    TEXT_LINES = [text for _, _, text in SOURCE_SRT]

    def build_tar_members(path, members, mode):
        with tarfile.open(path, mode) as archive:
            for name, data in members.items():
                info = tarfile.TarInfo(name)
                info.size = len(data)
                info.mtime = 1700000000
                archive.addfile(info, io.BytesIO(data))

    def build_tar(path):
        build_tar_members(path, ARCHIVE_MEMBERS, "w")
        with tarfile.open(path) as archive:
            assert {m.name for m in archive.getmembers()} == set(ARCHIVE_MEMBERS), "TAR fixture is not a genuine tar"

    def build_targz(path):
        build_tar_members(path, ARCHIVE_MEMBERS, "w:gz")
        assert path.read_bytes()[:2] == b"\x1f\x8b", "TAR.GZ fixture has no gzip magic"
        with tarfile.open(path, "r:gz") as archive:
            assert {m.name for m in archive.getmembers()} == set(ARCHIVE_MEMBERS), "TAR.GZ fixture is not a genuine tar"

    def build_decoy_zip(path):
        with zipfile.ZipFile(path, "w", zipfile.ZIP_STORED) as archive:
            for name, data in DECOY_MEMBERS.items():
                archive.writestr(name, data)

    def build_vtt(path):
        path.write_text("WEBVTT\n\n" + "".join(
            f"{start.replace(',', '.')} --> {end.replace(',', '.')}\n{text}\n\n" for start, end, text in SOURCE_SRT
        ), encoding="utf-8")

    # ----- Independent validators: (source paths, outputs) -----
    def check_mp3(sources, output):
        stream, duration = audio_info(output)
        assert stream["codec_name"] == "mp3", stream["codec_name"]
        assert abs(duration - 1.0) < 0.25, duration

    def check_flac(sources, output):
        stream, duration = audio_info(output)
        original, original_duration = audio_info(sources[0])
        assert stream["codec_name"] == "flac", stream["codec_name"]
        assert stream["sample_rate"] == original["sample_rate"], (stream["sample_rate"], original["sample_rate"])
        assert stream["channels"] == original["channels"]
        assert abs(duration - original_duration) < 0.1, (duration, original_duration)

    def check_raster(image_format):
        def check(sources, output):
            with Image.open(sources[0]) as before, Image.open(output) as after:
                after.load()
                assert after.format == image_format, after.format
                assert after.size == before.size, (after.size, before.size)
                assert before.convert("RGB").tobytes() == after.convert("RGB").tobytes(), "pixels changed"
        return check

    def check_image_pdf(sources, output):
        tool("qpdf", "--check", output)
        assert int(tool("qpdf", "--show-npages", output)) == 1
        qdf = tool("qpdf", "--qdf", "--object-streams=disable", output, "-")
        assert b"/Subtype /Image" in qdf, "PDF has no embedded image"
        box = re.search(rb"/MediaBox\s*\[\s*0\s+0\s+([\d.]+)\s+([\d.]+)\s*\]", qdf)
        assert box and float(box.group(1)) > 0 and float(box.group(2)) > 0, "PDF page has no size"

    def check_pdf_text(sources, output):
        text = output.read_text(encoding="utf-8")
        assert re.findall(r"PAGE-(\d+)", text) == ["1", "2"], text

    def check_html(sources, output):
        class Collector(html.parser.HTMLParser):
            def __init__(self):
                super().__init__()
                self.text = []

            def handle_data(self, data):
                self.text.append(data)

        parser = Collector()
        parser.feed(output.read_text(encoding="utf-8"))
        parser.close()
        joined = " ".join(" ".join(parser.text).split())
        for line in SOURCE_TEXT.splitlines():
            assert " ".join(line.split()) in joined, (line, joined)

    def check_tsv(sources, output):
        with output.open(newline="", encoding="utf-8") as handle:
            assert list(csv.reader(handle, delimiter="\t")) == SOURCE_CSV

    def check_vtt(sources, output):
        lines = output.read_text(encoding="utf-8").replace("\r\n", "\n").split("\n")
        assert lines[0].startswith("WEBVTT"), lines[0]
        cues = re.findall(
            r"(\d\d:\d\d:\d\d\.\d{3}) --> (\d\d:\d\d:\d\d\.\d{3})[^\n]*\n([^\n]+)",
            "\n".join(lines),
        )
        expected = [(start.replace(",", "."), end.replace(",", "."), text) for start, end, text in SOURCE_SRT]
        assert cues == expected, cues

    def check_tar(sources, output):
        with tarfile.open(output) as archive:
            members = {m.name.lstrip("./"): archive.extractfile(m).read() for m in archive.getmembers() if m.isfile()}
        assert members == ARCHIVE_MEMBERS, sorted(members)

    def zip_members(output):
        with zipfile.ZipFile(output) as archive:
            assert archive.testzip() is None, "ZIP CRC failure"
            return {i.filename: archive.read(i) for i in archive.infolist() if not i.is_dir()}

    def tar_members(archive):
        return {m.name.lstrip("./"): archive.extractfile(m).read() for m in archive.getmembers() if m.isfile()}

    def check_zip_members(sources, output):
        assert zip_members(output) == ARCHIVE_MEMBERS, "ZIP members/bytes differ from the source archive"

    def check_targz(sources, output):
        assert output.name.endswith("_converted_tar_gz.tar.gz"), output.name
        raw = output.read_bytes()
        assert raw[:2] == b"\x1f\x8b", "GZIP target has no gzip magic"
        with tarfile.open(fileobj=io.BytesIO(gzip.decompress(raw)), mode="r:") as archive:
            assert tar_members(archive) == ARCHIVE_MEMBERS, "TAR.GZ members/bytes differ from the source archive"
        with tarfile.open(output, "r:gz") as archive:
            assert tar_members(archive) == ARCHIVE_MEMBERS

    def parse_cues(text, separator):
        """Independent cue parser: [(start, end, text, id-or-None)]; separator is the millisecond mark."""
        timing = re.compile(rf"(\d\d:\d\d:\d\d{re.escape(separator)}\d{{3}}) --> (\d\d:\d\d:\d\d{re.escape(separator)}\d{{3}})")
        cues = []
        for block in re.split(r"\n\n+", text.replace("\r\n", "\n").strip()):
            lines = block.split("\n")
            if lines[0].startswith("WEBVTT"):
                continue
            cue_id = None
            if "-->" not in lines[0]:
                cue_id, lines = lines[0], lines[1:]
            match = timing.fullmatch(lines[0].strip())
            assert match, ("bad cue timing", lines[0])
            cues.append((match.group(1), match.group(2), "\n".join(lines[1:]), cue_id))
        return cues

    def check_srt(sources, output):
        cues = parse_cues(output.read_text(encoding="utf-8"), ",")
        assert [c[:3] for c in cues] == list(SOURCE_SRT), cues
        assert [c[3] for c in cues] == ["1", "2"], "SRT cue numbering"

    def check_txt(sources, output):
        assert output.read_text(encoding="utf-8") == "".join(f"{line}\n" for line in TEXT_LINES), output.read_text(encoding="utf-8")

    def check_jpeg(sources, output):
        with Image.open(output) as image:
            image.load()
            assert image.format == "JPEG", image.format
            if sources[0].suffix == ".png":
                with Image.open(sources[0]) as before:
                    assert image.size == before.size, (image.size, before.size)
            else:
                # 200 pt PDF page rendered at 300 DPI is about 833 px
                assert min(image.size) >= 800, image.size

    # ----- Real native wheel interaction -----
    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "local Dolphin directory", 5)
        time.sleep(1)
        xdo("key", "Escape")

    def visible_files(directory):
        return {path for path in directory.iterdir() if not path.name.startswith(".")}

    def wheel_hidden():
        return not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$")

    def hold_convert_wheel():
        from wheel_accessibility_smoke import action_points
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Shift_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "convert wheel", 5).splitlines()
        assert shown == [wheel], "convert trigger recreated the wheel"
        wait_for(lambda: action_points() or None, "accessible convert wedges", 5)
        time.sleep(0.3)
        return action_points

    def offered_labels():
        """Labels shown for the current selection, cancelled with Escape; never converts."""
        points = hold_convert_wheel()
        try:
            names = set(points())
            xdo("keydown", "Escape")
            time.sleep(0.08)
            xdo("keyup", "Escape")
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)
        return names

    def convert(label, during_hold=None):
        points = hold_convert_wheel()
        try:
            try:
                point = wait_for(lambda: points().get(label), f"accessible {label} wedge", 5)
            except RuntimeError:
                print("Requested wedge:", label, "| offered accessible wedges:", sorted(points()))
                raise
            xdo("mousemove", *point)
            time.sleep(0.08)
            if during_hold:
                during_hold()
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)

    def scenario(name, files, label, suffix, validators, absent=(), preexisting=()):
        directory = Path(scratch) / f"conv-{name}"
        directory.mkdir()
        sources = []
        for filename, build in files:
            path = directory / filename
            build(path)
            sources.append(path)
        hashes = {path: digest(path) for path in sources}
        protected = {}

        def plant():
            # The selection was captured natively when the wheel opened; these files only occupy destinations.
            for filename, build in preexisting:
                path = directory / filename
                assert not path.exists(), path
                build(path)
                protected[path] = digest(path)

        navigate(directory)
        offered = offered_labels()
        assert label in offered, (name, label, sorted(offered))
        wrong = offered & set(absent)
        assert not wrong, (name, "unsupported targets offered", sorted(wrong), sorted(offered))
        assert visible_files(directory) == set(sources), "cancelled wheel changed the directory"
        convert(label, plant if preexisting else None)
        assert len(protected) == len(preexisting), (name, "preexisting files were not planted before the release")
        baseline = set(sources) | set(protected)
        wait_for(lambda: len(visible_files(directory) - baseline) >= len(sources), f"{name} outputs", 60)
        time.sleep(0.5)
        created = sorted(visible_files(directory) - baseline)
        assert len(created) == len(sources), (name, [p.name for p in created])
        for path in created:
            assert path.name.endswith(f".{suffix}") and "_converted_" in path.name, path.name
            assert path.stat().st_size > 0, path.name
        for source, output, validate in zip(sources, created, validators):
            validate(sources if len(sources) == 1 else [source], output)
        assert hashes == {path: digest(path) for path in sources}, f"{name}: source bytes changed"
        assert protected == {path: digest(path) for path in protected}, f"{name}: preexisting destination changed"
        print(f"PASS: native {name} {label} wedge produced independently validated .{suffix}; offered {sorted(offered)}; sources unchanged")

    def pdf_two_pages(path):
        make_pdf(path, 2, {})

    def pdf_one_page(path):
        make_pdf(path, 1, {})

    def text_source(path):
        path.write_text(SOURCE_TEXT, encoding="utf-8")

    # ----- Image matrix fixtures and decoders (independent of the product) -----
    decoded_directory = Path(scratch) / "decoded"
    decoded_directory.mkdir(exist_ok=True)
    decode_counter = [0]

    def build_small_png(path):
        image = Image.new("RGB", (32, 24))
        image.putdata([((x * 7) % 256, (y * 9) % 256, (x * 3 + y * 4) % 256) for y in range(24) for x in range(32)])
        image.save(path)

    def reference_pixels():
        with Image.open(small_reference) as image:
            return image.convert("RGB")

    def heif_brand(path):
        head = path.read_bytes()[:32]
        assert head[4:8] == b"ftyp", f"{path.name}: no ISO-BMFF ftyp box"
        return head[8:12]

    def decode(path):
        """RGB image decoded by Pillow, or by the private heif-dec for HEIC/AVIF."""
        if path.suffix in (".heic", ".avif"):
            brand = heif_brand(path)
            expected = (b"heic", b"heix", b"mif1", b"hevc") if path.suffix == ".heic" else (b"avif", b"avis", b"mif1")
            assert brand in expected, (path.name, brand)
            decode_counter[0] += 1
            target = decoded_directory / f"decoded-{decode_counter[0]}.png"
            tool("heif-dec", path, target)
            with Image.open(target) as image:
                image.load()
                return image.convert("RGB")
        with Image.open(path) as image:
            image.load()
            return image.convert("RGB")

    def difference(first, second):
        assert first.size == second.size, (first.size, second.size)
        deltas = [abs(a - b) for a, b in zip(first.tobytes(), second.tobytes())]
        return max(deltas), sum(deltas) / len(deltas)

    def build_via_pillow(image_format, **options):
        def build(path):
            reference_pixels().save(path, image_format, **options)
            with Image.open(path) as written:
                assert written.format == image_format, (path.name, written.format)
        return build

    def build_via_heif_enc(*flags):
        def build(path):
            tool("heif-enc", *flags, small_reference, "-o", path)
            heif_brand(path)
        return build

    def build_svg(path):
        path.write_text(
            '<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">'
            '<rect width="32" height="32" fill="#0000ff"/><rect x="8" y="8" width="16" height="16" fill="#ff0000"/></svg>',
            encoding="utf-8",
        )

    def check_from_png(image_format, exact):
        """PNG source -> target: format, decoded size, pixels exact or within lossy bounds."""
        def check(sources, output):
            if image_format in ("HEIC", "AVIF"):
                heif_brand(output)
            else:
                with Image.open(output) as image:
                    assert image.format == image_format, (output.name, image.format)
            after = decode(output)
            with Image.open(sources[0]) as source:
                assert source.format == "PNG"
                before = source.convert("RGB")
            worst, mean = difference(before, after)
            if exact:
                assert worst == 0, f"{image_format} lossless pixels changed (max {worst})"
            else:
                assert mean <= 10 and worst <= 64, f"{image_format} outside lossy bounds (max {worst}, mean {mean:.2f})"
        return check

    def check_to_png(exact):
        """Real raster source -> PNG: decoded independently, PNG pixels equal the source decode."""
        def check(sources, output):
            with Image.open(output) as image:
                assert image.format == "PNG", image.format
            worst, mean = difference(decode(sources[0]), decode(output))
            if exact:
                assert worst == 0, f"PNG pixels differ from the source decode (max {worst})"
            else:
                assert mean <= 2 and worst <= 24, f"PNG differs from the source decode (max {worst}, mean {mean:.2f})"
        return check

    def check_svg_png(sources, output):
        with Image.open(output) as image:
            image.load()
            assert image.format == "PNG", image.format
            assert image.size == (32, 32), image.size
            rgb = image.convert("RGB")
        assert rgb.getpixel((16, 16)) == (255, 0, 0), rgb.getpixel((16, 16))
        assert rgb.getpixel((2, 2)) == (0, 0, 255), rgb.getpixel((2, 2))
        assert rgb.getpixel((29, 29)) == (0, 0, 255), rgb.getpixel((29, 29))

    def check_png_pdf(sources, output):
        check_image_pdf(sources, output)
        qdf = tool("qpdf", "--qdf", "--object-streams=disable", output, "-")
        assert re.search(rb"/Width 32\b", qdf) and re.search(rb"/Height 24\b", qdf), "PDF image is not 32x24"

    if images:
        small_reference = Path(scratch) / "reference-32x24.png"
        build_small_png(small_reference)
        png = ("pic.png", build_small_png)
        for label, suffix, image_format, exact in (
            ("JPG", "jpg", "JPEG", False), ("WebP", "webp", "WEBP", False), ("HEIC", "heic", "HEIC", False),
            ("TIFF", "tiff", "TIFF", True), ("AVIF", "avif", "AVIF", False), ("BMP", "bmp", "BMP", True),
        ):
            scenario(f"png-{suffix}", [png], label, suffix, [check_from_png(image_format, exact)], absent=("TXT", "FLAC"))
        scenario("png-pdf", [png], "PDF", "pdf", [check_png_pdf], absent=("TXT", "FLAC"))
        for source_name, build, validator in (
            ("pic.jpg", build_via_pillow("JPEG", quality=95, subsampling=0), check_to_png(False)),
            ("pic.webp", build_via_pillow("WEBP", lossless=True), check_to_png(True)),
            ("pic.heic", build_via_heif_enc("-q", "90"), check_to_png(False)),
            ("pic.tiff", build_via_pillow("TIFF"), check_to_png(True)),
            ("pic.avif", build_via_heif_enc("-A", "-q", "90"), check_to_png(False)),
            ("pic.bmp", build_via_pillow("BMP"), check_to_png(True)),
        ):
            scenario(f"{source_name.split('.')[1]}-png", [(source_name, build)], "PNG", "png", [validator], absent=("TXT", "FLAC"))
        scenario("svg-png", [("logo.svg", build_svg)], "PNG", "png", [check_svg_png], absent=("TXT", "FLAC", "SVG"))
        print("Image matrix: PNG -> JPG/WebP/HEIC/TIFF/AVIF/BMP/PDF and JPG/WebP/HEIC/TIFF/AVIF/BMP/SVG -> PNG passed; NOT complete conversion acceptance (mixed-format selections are NO-WHEEL by policy, covered by --convert-mixed)")
        return

    if text_archives:
        # No host PATH engines: the app runs against the private bundle, and every validator here is stdlib.
        app_environment = dict(
            item.split(b"=", 1) for item in Path(f"/proc/{app_pid}/environ").read_bytes().split(b"\0") if b"=" in item
        )
        assert app_environment.get(b"ENTROPY_INSTALL_ROOT") == str(root).encode(), "app is not using the private bundle"
        archive_absent = ("PDF", "JPG")
        scenario("tar-zip", [("bundle.tar", build_tar)], "ZIP", "zip", [check_zip_members], absent=archive_absent)
        scenario("tar-gzip", [("bundle.tar", build_tar)], "GZIP", "tar.gz", [check_targz], absent=archive_absent)
        scenario("targz-zip", [("bundle.tar.gz", build_targz)], "ZIP", "zip", [check_zip_members], absent=archive_absent)
        scenario("zip-gzip", [("bundle.zip", build_zip)], "GZIP", "tar.gz", [check_targz], absent=archive_absent)
        scenario("srt-txt", [("subs.srt", build_srt)], "TXT", "txt", [check_txt], absent=("PDF", "JPG"))
        scenario("vtt-srt", [("subs.vtt", build_vtt)], "SRT", "srt", [check_srt], absent=("PDF", "JPG"))
        scenario("vtt-txt", [("subs.vtt", build_vtt)], "TXT", "txt", [check_txt], absent=("PDF", "JPG"))
        # No overwrite: the decoy ZIP owns the name bundle.tar converts to. Different formats never show the
        # wheel, so TAR+ZIP cannot be selected: only the two TARs exist while the wheel opens and its
        # selection is captured, and the decoy is created while the wheel is shown, before the Shift release
        # executes. It therefore preexists at execution and publication, stays byte-identical and both
        # selected TARs publish distinct new archives.
        OTHER_MEMBERS = {"other.txt": b"other member\n"}
        published = []

        def build_other_tar(path):
            build_tar_members(path, OTHER_MEMBERS, "w")

        def check_collision(sources, output):
            members = zip_members(output)
            assert members in (ARCHIVE_MEMBERS, OTHER_MEMBERS), sorted(members)
            assert output.name != "bundle_converted_zip.zip", "published over the preexisting destination"
            published.append(members)

        scenario(
            "tar-zip-collision",
            [("bundle.tar", build_tar), ("other.tar", build_other_tar)],
            "ZIP", "zip", [check_collision, check_collision], absent=archive_absent,
            preexisting=[("bundle_converted_zip.zip", build_decoy_zip)],
        )
        assert len(published) == 2 and ARCHIVE_MEMBERS in published and OTHER_MEMBERS in published, published
        decoy = Path(scratch) / "conv-tar-zip-collision" / "bundle_converted_zip.zip"
        assert zip_members(decoy) == DECOY_MEMBERS, "preexisting ZIP destination changed"
        print("Text/archive matrix: TAR->ZIP/GZIP(.tar.gz), TAR.GZ->ZIP, ZIP->GZIP(.tar.gz), SRT->TXT, VTT->SRT/TXT, same-format TAR pair no-overwrite with unselected preexisting ZIP passed")
        return

    if not mixed:
        scenario("video-mp3", [("clip.mp4", build_mp4)], "MP3", "mp3", [check_mp3], absent=("FLAC", "TIFF", "TXT"))
        scenario("audio-flac", [("tone.mp3", build_mp3)], "FLAC", "flac", [check_flac], absent=("MP4", "TIFF"))
        scenario("image-tiff", [("pic.png", build_png)], "TIFF", "tiff", [check_raster("TIFF")], absent=("TXT", "FLAC"))
        scenario("image-bmp", [("pic.png", build_png)], "BMP", "bmp", [check_raster("BMP")])
        scenario("image-pdf", [("pic.png", build_png)], "PDF", "pdf", [check_image_pdf])
        scenario("pdf-txt", [("paper.pdf", pdf_two_pages)], "TXT", "txt", [check_pdf_text], absent=("TIFF", "BMP", "WebP"))
        scenario("document-html", [("note.txt", text_source)], "HTML", "html", [check_html], absent=("TIFF", "JPG", "TSV"))
        scenario("spreadsheet-tsv", [("table.csv", build_csv)], "TSV", "tsv", [check_tsv], absent=("HTML", "JPG"))
        scenario("subtitle-vtt", [("subs.srt", build_srt)], "VTT", "vtt", [check_vtt], absent=("PDF", "JPG"))
        scenario("archive-tar", [("bundle.zip", build_zip)], "TAR", "tar", [check_tar], absent=("PDF", "JPG"))
        print(
            "NOT complete conversion acceptance: 10 homogeneous routes only; mixed-format eligibility "
            "(no wheel) is covered separately by --convert-mixed"
        )
        return
    # Eligibility policy: a selection of different formats (even the same kind) never shows the wheel.
    # Positive control first (same-format PNG pair, different dimensions): the wheel opens and decodes
    # real outputs, so the later no-wheel checks cannot pass merely because the trigger is broken.
    print("Mixed-format eligibility: same-format PNG pair positive control, then PNG+PDF and PNG+JPEG must never map the wheel")
    scenario(
        "same-png-pair-jpg",
        [("a_pic.png", build_png), ("b_small.png", build_small_png)],
        "JPG", "jpg", [check_jpeg, check_jpeg],
        absent=("TXT", "FLAC"),
    )

    def build_jpg(path):
        Image.new("RGB", (64, 48), "#3157D5").save(path, "JPEG")

    mixed_cases = {
        "png-pdf": [("a_pic.png", build_png), ("b_paper.pdf", pdf_one_page)],
        "png-jpeg": [("a_pic.png", build_png), ("b_pic.jpg", build_jpg)],
    }
    for case, files in mixed_cases.items():
        directory = Path(scratch) / f"conv-mixed-{case}"
        directory.mkdir()
        paths = []
        for filename, build in files:
            build(directory / filename)
            paths.append(directory / filename)
        navigate(directory)
        assert_no_wheel_for_selection(xdo, source_window, app_pid, directory, f"hold {case}")
        print(f"PASS: native hold {case}: Shift, Ctrl and Alt for {NO_WHEEL_SECONDS}s each never mapped the wheel (X MapNotify observer); no outputs, source hashes unchanged")
        if binary is not None:
            assert_cli_no_wheel(xdo, environment, binary, app_pid, directory, paths, f"cli {case}")
            print(f"PASS: explicit CLI {case}: --overlay with conversion/tools/actions/default never mapped the wheel; no outputs, source hashes unchanged")
        assert_xdnd_no_wheel(xdo, wait_for, environment, wheel, app_pid, directory, paths, f"xdnd {case}")
        print(f"PASS: XDND {case}: real source never produced a visible wheel or an accepted drop; no outputs, source hashes unchanged")
    assert_xdnd_same_format_pair_converts(xdo, wait_for, environment, wheel, app_pid, scratch)
    print("PASS: XDND same-format PNG pair positive control showed the wheel and decoded two JPEG outputs")


def check_conversion_kinds(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed=False)


def check_text_archive_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed=False, text_archives=True)


def check_image_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed=False, images=True)


def check_mixed_conversion(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, binary=None):
    _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed=True, binary=binary)
