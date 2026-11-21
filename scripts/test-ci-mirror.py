#!/usr/bin/env python3
"""Tests for the engine mirror: fetcher preference/fallback and mirror-engines.py enumeration."""

from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
import unittest.mock

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))


def load_script(name: str, relative: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / relative)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {relative}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


engine_mirror = load_script("entropy_engine_mirror_t", "engine_mirror.py")
ffmpeg = load_script("entropy_fetch_ffmpeg_t", "fetch-ffmpeg.py")
winengines = load_script("entropy_fetch_winengines_t", "fetch-windows-engines.py")
mirror_engines = load_script("entropy_mirror_engines_t", "ci/mirror-engines.py")

PAYLOAD = b"pinned archive bytes"
SHA = hashlib.sha256(PAYLOAD).hexdigest()


class MirrorPreferenceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.mirror = Path(self.tmp.name) / "mirror"
        self.mirror.mkdir()
        patcher = unittest.mock.patch.dict(os.environ, {"ENTROPY_ENGINE_MIRROR": str(self.mirror)})
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_matching_mirror_file_is_used_without_network(self) -> None:
        (self.mirror / "a.tar.xz").write_bytes(PAYLOAD)
        out = Path(self.tmp.name) / "out"
        with unittest.mock.patch.object(ffmpeg, "download", side_effect=AssertionError("network used")):
            self.assertTrue(engine_mirror.fetch("a.tar.xz", SHA, out))
        self.assertEqual(out.read_bytes(), PAYLOAD)

    def test_wrong_sha_mirror_file_is_ignored(self) -> None:
        (self.mirror / "a.tar.xz").write_bytes(b"tampered")
        out = Path(self.tmp.name) / "out"
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(engine_mirror.fetch("a.tar.xz", SHA, out))
        self.assertFalse(out.exists())

    def test_symlink_and_path_names_are_ignored(self) -> None:
        real = Path(self.tmp.name) / "real"
        real.write_bytes(PAYLOAD)
        (self.mirror / "link").symlink_to(real)
        self.assertIsNone(engine_mirror.find("link", SHA))
        self.assertIsNone(engine_mirror.find("../real", SHA))

    def test_unset_env_means_no_mirror(self) -> None:
        with unittest.mock.patch.dict(os.environ):
            os.environ.pop("ENTROPY_ENGINE_MIRROR")
            self.assertIsNone(engine_mirror.find("a.tar.xz", SHA))

    def test_windows_download_uses_mirror_then_falls_back(self) -> None:
        cache = Path(self.tmp.name) / "cache"
        (self.mirror / "w.zip").write_bytes(PAYLOAD)
        with unittest.mock.patch.object(winengines.urllib.request, "urlopen", side_effect=AssertionError("network used")):
            winengines.download("https://example.invalid/w.zip", cache / "w.zip", SHA)
        self.assertEqual((cache / "w.zip").read_bytes(), PAYLOAD)

        (self.mirror / "x.zip").write_bytes(b"tampered")
        response = io.BytesIO(PAYLOAD)
        response.__enter__ = lambda self=response: self  # type: ignore[method-assign]
        response.__exit__ = lambda *a: None  # type: ignore[method-assign]
        with unittest.mock.patch.object(winengines.urllib.request, "urlopen", return_value=response) as opened, \
                contextlib.redirect_stdout(io.StringIO()):
            winengines.download("https://example.invalid/x.zip", cache / "x.zip", SHA)
        opened.assert_called_once()
        self.assertEqual((cache / "x.zip").read_bytes(), PAYLOAD)


class MirrorEnumerationTests(unittest.TestCase):
    def test_dry_run_lists_every_mirrorable_lock_entry(self) -> None:
        names = {e["filename"] for e in mirror_engines.entries()}
        ffmpeg_lock = json.loads((SCRIPTS.parent / "packaging/engines/ffmpeg.lock.json").read_text())
        win = json.loads((SCRIPTS.parent / "packaging/windows/engines.lock.json").read_text())
        self.assertIn(ffmpeg_lock["name"], names)
        for artifact in win["artifacts"].values():
            self.assertIn(artifact["filename"], names)
        self.assertIn("llvm-mingw", " ".join(names))
        self.assertTrue(any(n.startswith("innosetup-") for n in names))
        self.assertFalse(any(n.endswith(".pkg.tar.zst") for n in names))

        out = io.StringIO()
        with unittest.mock.patch.object(mirror_engines, "gh") as gh, \
                unittest.mock.patch.object(mirror_engines, "release_assets", return_value=set()), \
                unittest.mock.patch.object(sys, "argv", ["mirror-engines.py", "--dry-run"]), \
                contextlib.redirect_stdout(out):
            self.assertEqual(mirror_engines.main(), 0)
        gh.assert_not_called()
        for name in names:
            self.assertIn(name, out.getvalue())
        self.assertIn(f"would mirror {len(names)} of {len(names)}", out.getvalue())

    def test_present_assets_are_skipped(self) -> None:
        names = {e["filename"] for e in mirror_engines.entries()}
        out = io.StringIO()
        with unittest.mock.patch.object(mirror_engines, "release_assets", return_value=names), \
                unittest.mock.patch.object(sys, "argv", ["mirror-engines.py", "--dry-run"]), \
                contextlib.redirect_stdout(out):
            mirror_engines.main()
        self.assertIn(f"would mirror 0 of {len(names)}", out.getvalue())


if __name__ == "__main__":
    unittest.main()
