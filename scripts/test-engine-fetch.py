#!/usr/bin/env python3
"""Security and deterministic-staging tests for pinned PDF engine fetchers."""

from __future__ import annotations

import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest


def load_script(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(filename))
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {filename}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


qpdf = load_script("entropy_fetch_qpdf", "fetch-qpdf.py")
ghostscript = load_script("entropy_fetch_ghostscript", "fetch-ghostscript.py")


class FetchSecurityTests(unittest.TestCase):
    def test_url_policy_rejects_insecure_and_lookalike_hosts(self) -> None:
        for module in (qpdf, ghostscript):
            module.verify_url("https://github.com/project/release.tar.xz")
            for url in (
                "http://github.com/project/release.tar.xz",
                "https://github.com.attacker.invalid/release.tar.xz",
                "file:///tmp/release.tar.xz",
            ):
                with self.assertRaises(ValueError):
                    module.verify_url(url)

    def test_destinations_must_be_new_absolute_non_system_paths(self) -> None:
        for module in (qpdf, ghostscript):
            with self.assertRaises(ValueError):
                module.validate_destination(Path("relative"), "output")
            with self.assertRaises(ValueError):
                module.validate_destination(Path("/usr"), "output")
            with tempfile.TemporaryDirectory() as existing:
                with self.assertRaises(FileExistsError):
                    module.validate_destination(Path(existing), "output")

    def test_traversal_and_links_are_rejected(self) -> None:
        for module in (qpdf, ghostscript):
            with tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                traversal = root / "traversal.tar"
                with tarfile.open(traversal, "w") as archive:
                    info = tarfile.TarInfo("../escape")
                    payload = b"escape"
                    info.size = len(payload)
                    archive.addfile(info, io.BytesIO(payload))
                with self.assertRaises(RuntimeError):
                    module.extract_archive_safely(traversal, root / "out")
                self.assertFalse((root / "escape").exists())

                linked = root / "link.tar"
                with tarfile.open(linked, "w") as archive:
                    info = tarfile.TarInfo("link")
                    info.type = tarfile.SYMTYPE
                    info.linkname = "/etc/passwd"
                    archive.addfile(info)
                with self.assertRaises(RuntimeError):
                    module.extract_archive_safely(linked, root / "links")

    def test_regular_archive_extracts_with_safe_permissions(self) -> None:
        for module in (qpdf, ghostscript):
            with tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                source = root / "source.tar"
                with tarfile.open(source, "w") as archive:
                    info = tarfile.TarInfo("project/file.txt")
                    info.mode = 0o666
                    payload = b"verified"
                    info.size = len(payload)
                    archive.addfile(info, io.BytesIO(payload))
                output = root / "output"
                module.extract_archive_safely(source, output)
                extracted = output / "project/file.txt"
                self.assertEqual(extracted.read_bytes(), b"verified")
                self.assertEqual(extracted.stat().st_mode & 0o022, 0)

    def test_ghostscript_resources_are_staged(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "source"
            (source / "Resource/Init").mkdir(parents=True)
            (source / "Resource/Init/gs_init.ps").write_text("% init\n", encoding="utf-8")
            (source / "iccprofiles").mkdir()
            (source / "iccprofiles/default_rgb.icc").write_bytes(b"icc")
            prefix = root / "prefix"
            counts = ghostscript.stage_ghostscript_resources(source, prefix)
            self.assertEqual(counts, {"Resource": 1, "iccprofiles": 1})
            self.assertTrue((prefix / "share/ghostscript/Resource/Init/gs_init.ps").is_file())
            self.assertTrue((prefix / "share/ghostscript/iccprofiles/default_rgb.icc").is_file())


if __name__ == "__main__":
    unittest.main()
