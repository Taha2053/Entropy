#!/usr/bin/env python3
"""Real native Convert-wheel checks for the complete audio/video target matrix.

Run only through smoke-tauri-wheel.py --convert-media (private nonzero display, private bus,
ENTROPY_INSTALL_ROOT pointing at the verified private bundle). Tiny (<= 0.5 s) sources are
generated with the private ffmpeg (absolute path, cleared environment, never host PATH):
  WAV -> MP3, M4A (AAC), FLAC, OGG (Vorbis), Opus, AIFF, WMA     (WAV identity not needed)
  MP4 -> MOV, MKV, WebM, AVI, WMV, GIF, MP3                      (MP4 identity not needed)
  WAV + MP4 selection -> no wheel in any category (mixed formats are ineligible; same-format WAV pair is the control)
Every wedge is found through accessibility (action_points) and driven by a real Shift hold in
Dolphin. Outputs are validated by the private ffprobe (independent of the product): container,
actual codecs, video/audio stream presence or absence, positive duration. Source SHA-256 of
every input is unchanged and no existing file is overwritten.

Scope: genuine M4A *input* recognition is a known pre-existing Unknown and is NOT exercised
or claimed here (M4A is covered only as an output target).
"""
import hashlib
import json
import subprocess
import time
from pathlib import Path

DURATION = "0.5"
# label -> (suffix, container tokens, container marker bytes, video codec, audio codec)
AUDIO_TARGETS = {
    "MP3": ("mp3", {"mp3"}, None, None, "mp3"),
    "M4A": ("m4a", {"mov", "mp4", "m4a"}, None, None, "aac"),
    "FLAC": ("flac", {"flac"}, None, None, "flac"),
    "OGG": ("ogg", {"ogg"}, None, None, "vorbis"),
    "Opus": ("opus", {"ogg", "opus"}, None, None, "opus"),
    "AIFF": ("aiff", {"aiff"}, None, None, "pcm_s16be"),
    "WMA": ("wma", {"asf"}, None, None, "wmav2"),
}
VIDEO_TARGETS = {
    "MOV": ("mov", {"mov", "mp4"}, None, "h264", "aac"),
    "MKV": ("mkv", {"matroska"}, b"matroska", "h264", "aac"),
    "WebM": ("webm", {"matroska", "webm"}, b"webm", "vp9", "opus"),
    "AVI": ("avi", {"avi"}, None, "mpeg4", "mp3"),
    "WMV": ("wmv", {"asf"}, None, "wmv2", "wmav2"),
    "GIF": ("gif", {"gif"}, None, "gif", None),
    "MP3": ("mp3", {"mp3"}, None, None, "mp3"),
}


def check_media_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, binary=None):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("media conversion checks require a private nonzero local display")
    root = Path(environment.get("ENTROPY_INSTALL_ROOT", ""))
    engines = root / "engines"
    if not root.is_absolute() or not engines.is_dir():
        raise RuntimeError(f"ENTROPY_INSTALL_ROOT must be an absolute private bundle with engines/: {root}")
    from wheel_accessibility_smoke import action_points

    def tool(name, *arguments):
        executable = engines / name
        if not executable.is_absolute() or not executable.is_file():
            raise RuntimeError(f"private engine missing: {executable}")
        result = subprocess.run(
            [str(executable), *map(str, arguments)],
            env={}, capture_output=True, timeout=60, check=False,
        )
        assert result.returncode == 0, (name, (result.stdout[-400:] + result.stderr[-400:]).decode("utf-8", "replace"))
        return result.stdout

    for name in ("ffmpeg", "ffprobe"):
        assert b"version" in tool(name, "-version"), f"private {name} did not identify itself"

    def probe(path):
        return json.loads(tool("ffprobe", "-v", "error", "-show_format", "-show_streams", "-of", "json", path))

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    def build_wav(path):
        tool("ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", f"sine=frequency=440:sample_rate=44100:duration={DURATION}",
             "-c:a", "pcm_s16le", "-y", path)

    def build_mp4(path):
        tool("ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i", f"testsrc=size=64x48:rate=10:duration={DURATION}",
             "-f", "lavfi", "-i", f"sine=frequency=440:sample_rate=44100:duration={DURATION}",
             "-c:v", "mpeg4", "-c:a", "aac", "-shortest", "-y", path)

    def validator(label, spec):
        suffix, containers, marker, video, audio = spec

        def validate(output):
            info = probe(output)
            tokens = set(info["format"]["format_name"].lower().split(","))
            assert tokens & containers, (label, info["format"]["format_name"], sorted(containers))
            if marker is not None:
                assert marker in output.read_bytes()[:64], (label, "container marker missing", marker)
            streams = info["streams"]
            videos = [s for s in streams if s["codec_type"] == "video"]
            audios = [s for s in streams if s["codec_type"] == "audio"]
            assert len(videos) + len(audios) == len(streams), (label, [s["codec_type"] for s in streams])
            if video is None:
                assert not videos, (label, "unexpected video stream", [s["codec_name"] for s in videos])
            else:
                assert len(videos) == 1 and videos[0]["codec_name"] == video, (label, [s["codec_name"] for s in videos], video)
            if audio is None:
                assert not audios, (label, "unexpected audio stream", [s["codec_name"] for s in audios])
            else:
                assert len(audios) == 1 and audios[0]["codec_name"] == audio, (label, [s["codec_name"] for s in audios], audio)
            duration = info["format"].get("duration")
            if duration in (None, "N/A"):
                duration = (videos or audios)[0].get("duration")
            assert duration not in (None, "N/A") and float(duration) > 0, (label, "no positive duration", duration)
        return validate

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
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Shift_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "convert wheel", 5).splitlines()
        assert shown == [wheel], "convert trigger recreated the wheel"
        wait_for(lambda: action_points() or None, "accessible convert wedges", 5)
        time.sleep(0.3)

    def offered_labels():
        hold_convert_wheel()
        try:
            names = set(action_points())
            xdo("keydown", "Escape")
            time.sleep(0.08)
            xdo("keyup", "Escape")
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)
        return names

    def convert(label):
        hold_convert_wheel()
        try:
            try:
                point = wait_for(lambda: action_points().get(label), f"accessible {label} wedge", 5)
            except RuntimeError:
                print("Requested wedge:", label, "| offered accessible wedges:", sorted(action_points()))
                raise
            xdo("mousemove", *point)
            time.sleep(0.08)
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)

    def scenario(name, files, label, spec, absent=()):
        directory = Path(scratch) / f"media-{name}"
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
        wait_for(lambda: len(visible_files(directory) - set(sources)) >= len(sources), f"{name} outputs", 90)
        time.sleep(0.5)
        created = sorted(visible_files(directory) - set(sources))
        assert len(created) == len(sources), (name, [p.name for p in created])
        validate = validator(label, spec)
        for output in created:
            assert output.suffix == f".{spec[0]}" and "_converted_" in output.name, output.name
            assert output.stat().st_size > 0, output.name
            validate(output)
        assert hashes == {path: digest(path) for path in sources}, f"{name}: source bytes changed"
        print(f"PASS: native {name} {label} wedge produced ffprobe-validated .{spec[0]} "
              f"({len(created)} output(s), codecs video={spec[3]} audio={spec[4]}); sources unchanged")

    audio_only = ("MP4", "MOV", "MKV", "WebM", "AVI", "WMV", "GIF", "TIFF", "TXT")
    for label, spec in AUDIO_TARGETS.items():
        scenario(f"wav-{spec[0]}", [("tone.wav", build_wav)], label, spec, absent=audio_only)
    for label, spec in VIDEO_TARGETS.items():
        scenario(f"mp4-{spec[0]}", [("clip.mp4", build_mp4)], label, spec, absent=("FLAC", "TIFF", "TXT"))
    # Positive control: a same-format WAV pair still opens the wheel and converts both files.
    scenario(
        "wav-pair-mp3",
        [("a_tone.wav", build_wav), ("b_tone.wav", build_wav)],
        "MP3", AUDIO_TARGETS["MP3"], absent=audio_only,
    )
    # Policy: different formats (WAV + MP4, even audio+video media) never show the wheel.
    from tauri_conversion_smoke import assert_cli_no_wheel, assert_no_wheel_for_selection, assert_xdnd_no_wheel
    directory = Path(scratch) / "media-mixed-wav-mp4-no-wheel"
    directory.mkdir()
    mixed = [directory / "a_tone.wav", directory / "b_clip.mp4"]
    build_wav(mixed[0])
    build_mp4(mixed[1])
    navigate(directory)
    assert_no_wheel_for_selection(xdo, source_window, app_pid, directory, "hold wav+mp4")
    print("PASS: native hold WAV+MP4: Shift, Ctrl and Alt never mapped the wheel (X MapNotify observer); no outputs, source hashes unchanged")
    if binary is not None:
        assert_cli_no_wheel(xdo, environment, binary, app_pid, directory, mixed, "cli wav+mp4")
        print("PASS: explicit CLI WAV+MP4: every --overlay category never mapped the wheel; no outputs, source hashes unchanged")
    assert_xdnd_no_wheel(xdo, wait_for, environment, wheel, app_pid, directory, mixed, "xdnd wav+mp4")
    print("PASS: XDND WAV+MP4: real source never produced a visible wheel or an accepted drop; no outputs, source hashes unchanged")
    print(
        "Media matrix: WAV -> MP3/M4A/FLAC/OGG/Opus/AIFF/WMA and MP4 -> MOV/MKV/WebM/AVI/WMV/GIF/MP3 (14 single-format "
        "routes) plus a same-format WAV pair control passed; WAV+MP4 is NO-WHEEL (hold, CLI if a binary was given, XDND). "
        "NOT claimed: genuine M4A input recognition (known pre-existing Unknown), "
        "WAV/MP4 identity, legacy office, or complete conversion acceptance"
    )
