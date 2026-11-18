#!/usr/bin/env python3
"""Tests for the pinned Linux release build helpers in scripts/ci/."""

from __future__ import annotations

import hashlib
import http.server
import importlib.util
import json
from pathlib import Path
import tempfile
import threading
import unittest
import unittest.mock


def load_script(name: str, relative: str):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).parent / relative)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {relative}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


debs = load_script("entropy_ci_ubuntu_debs", "ci/ubuntu_debs.py")
metadata = load_script("entropy_ci_component_metadata", "ci/component_metadata.py")

PAYLOAD = b"not really a deb"


class Archive(http.server.BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802
        if self.path == "/ubuntu/20260101T000000Z/pool/main/a/a/a_1%3a2.0-1_amd64.deb":
            self.send_response(200)
            self.end_headers()
            self.wfile.write(PAYLOAD)
        else:
            self.send_response(404)
            self.end_headers()

    def log_message(self, *args) -> None:
        pass


class DebLockTests(unittest.TestCase):
    def setUp(self) -> None:
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Archive)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        patcher = unittest.mock.patch.object(debs, "RETRY_DELAY", 0)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def lock(self, sha256: str) -> dict:
        return {
            "mirror": f"http://127.0.0.1:{self.server.server_port}/ubuntu",
            "snapshot": "20260101T000000Z",
            "packages": {"a": {"version": "1:2.0-1", "sha256": sha256,
                               "filename": "pool/main/a/a/a_1%3a2.0-1_amd64.deb"}},
        }

    def test_download_verifies_pins_and_caches(self) -> None:
        good = hashlib.sha256(PAYLOAD).hexdigest()
        with tempfile.TemporaryDirectory() as directory:
            archives = Path(directory)
            debs.download(self.lock(good), archives, 2)
            cached = archives / "a_1%3a2.0-1_amd64.deb"
            self.assertEqual(cached.read_bytes(), PAYLOAD)
            self.assertEqual(list(archives.glob("*.part*")), [])
            self.server.shutdown()  # a second run must not need the network
            debs.download(self.lock(good), archives, 2)

    def test_download_rejects_a_hash_mismatch_without_keeping_the_file(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            archives = Path(directory)
            with self.assertRaises(debs.LockError):
                debs.download(self.lock("0" * 64), archives, 1)
            self.assertEqual(list(archives.iterdir()), [])

    def test_committed_lock_is_complete(self) -> None:
        lock = debs.load_lock(Path(__file__).parents[1] / "packaging/engines/ubuntu-debs.lock.json")
        self.assertIn("libreoffice-core", lock["packages"])
        self.assertTrue(lock["base_image"].startswith("ubuntu:24.04@sha256:"))
        self.assertFalse(set(lock["base"]) & set(lock["packages"]))
        for name, entry in lock["packages"].items():
            self.assertTrue(entry["filename"].startswith("pool/"), name)
        json.dumps(lock)


class LicenseDerivationTests(unittest.TestCase):
    def test_gnu_short_names_become_spdx(self) -> None:
        text = "Format: x\nFiles: *\nCopyright: a\nLicense: GPL-2+ or LGPL-2.1+ and Expat\n text\n"
        self.assertEqual(metadata.derive_spdx(text, "p"), "GPL-2.0-or-later OR LGPL-2.1-or-later AND MIT")

    def test_only_the_catch_all_stanza_counts(self) -> None:
        text = "Files: docs/*\nLicense: CC0-1.0\n\nFiles: *\nLicense: Zlib\n"
        self.assertEqual(metadata.derive_spdx(text, "p"), "Zlib")

    def test_unstructured_copyright_names_the_package(self) -> None:
        self.assertEqual(metadata.derive_spdx("Copyright 2000 Someone\n", "libfoo1"),
                         "LicenseRef-Ubuntu-libfoo1-copyright")


if __name__ == "__main__":
    unittest.main()
