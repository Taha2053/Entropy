#!/usr/bin/env python3
"""Real native Convert-wheel checks for every source family, validated independently.

Run only through smoke-tauri-wheel.py --convert-kinds (10 homogeneous routes) or
--convert-mixed (separate failing mixed PNG+PDF diagnostic) (private nonzero display, private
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
import hashlib
import html.parser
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


def _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed):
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

    def convert(label):
        points = hold_convert_wheel()
        try:
            try:
                point = wait_for(lambda: points().get(label), f"accessible {label} wedge", 5)
            except RuntimeError:
                print("Requested wedge:", label, "| offered accessible wedges:", sorted(points()))
                raise
            xdo("mousemove", *point)
            time.sleep(0.08)
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)

    def scenario(name, files, label, suffix, validators, absent=()):
        directory = Path(scratch) / f"conv-{name}"
        directory.mkdir()
        sources = []
        for filename, build in files:
            path = directory / filename
            build(path)
            sources.append(path)
        hashes = {path: digest(path) for path in sources}
        navigate(directory)
        offered = offered_labels()
        assert label in offered, (name, label, sorted(offered))
        wrong = offered & set(absent)
        assert not wrong, (name, "unsupported targets offered", sorted(wrong), sorted(offered))
        assert visible_files(directory) == set(sources), "cancelled wheel changed the directory"
        convert(label)
        wait_for(lambda: len(visible_files(directory) - set(sources)) >= len(sources), f"{name} outputs", 60)
        time.sleep(0.5)
        created = sorted(visible_files(directory) - set(sources))
        assert len(created) == len(sources), (name, [p.name for p in created])
        for path in created:
            assert path.suffix == f".{suffix}" and "_converted_" in path.name, path.name
            assert path.stat().st_size > 0, path.name
        for source, output, validate in zip(sources, created, validators):
            validate(sources if len(sources) == 1 else [source], output)
        assert hashes == {path: digest(path) for path in sources}, f"{name}: source bytes changed"
        print(f"PASS: native {name} {label} wedge produced independently validated .{suffix}; offered {sorted(offered)}; sources unchanged")

    def pdf_two_pages(path):
        make_pdf(path, 2, {})

    def pdf_one_page(path):
        make_pdf(path, 1, {})

    def text_source(path):
        path.write_text(SOURCE_TEXT, encoding="utf-8")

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
            "NOT complete conversion acceptance: 10 homogeneous routes only; the mixed PNG+PDF -> JPG "
            "selection is a known defect (UnsupportedOperation), run separately with --convert-mixed"
        )
        return
    # Mixed selection: only targets both families offer (image: PNG/JPG/..., PDF: JPG/PNG/...).
    # Known defect (preserved by user decision): this diagnostic is expected to keep failing.
    print("Mixed PNG+PDF -> JPG diagnostic: known defect, not part of --convert-kinds acceptance")
    scenario(
        "mixed-png-pdf-jpg",
        [("a_pic.png", build_png), ("b_paper.pdf", pdf_one_page)],
        "JPG", "jpg", [check_jpeg, check_jpeg],
        absent=("TIFF", "BMP", "WebP", "TXT"),
    )


def check_conversion_kinds(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed=False)


def check_mixed_conversion(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    _run_conversion_scenarios(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, mixed=True)
