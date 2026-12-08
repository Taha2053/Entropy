#!/usr/bin/env python3
"""Fixture tests for the Tauri packaging scripts, bundle config and workflows (runs in seconds).

Needs no network, no engines, no Tauri CLI and no Windows: it builds tiny stage trees and checks
tauri_stage.py, package-tauri-deb.py, build-tauri-windows.py, crates/entropy-tauri/tauri.conf.json,
packaging/tauri/nsis-hooks.nsh and the workflow files. dpkg-deb / readelf tests are skipped where the
tool is absent. NSIS, WebView2 detection and a real install are NOT exercised here.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
sys.path.insert(0, str(SCRIPTS))
import tauri_stage  # noqa: E402


def load_script(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / filename)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {filename}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


tauri_deb = load_script("entropy_package_tauri_deb", "package-tauri-deb.py")
tauri_win = load_script("entropy_build_tauri_windows", "build-tauri-windows.py")

ENGINE_PATHS = {
    "ffmpeg": "engines/ffmpeg",
    "ffprobe": "engines/ffprobe",
    "ghostscript": "engines/gs",
    "jpegtran": "engines/jpegtran",
    "libreoffice": "engines/libreoffice/program/soffice.bin",
    "heif-dec": "engines/heif-dec",
    "heif-enc": "engines/heif-enc",
    "bsdtar": "engines/bsdtar",
}


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def make_stage(root: Path) -> Path:
    """A minimal tree the verifier accepts: every required engine plus one resource and one library."""
    manifest = {"schema_version": 1, "engines": {}, "libraries": {}, "resources": {}}
    for name, relative in ENGINE_PATHS.items():
        data = f"fake {name}".encode()
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        path.chmod(0o644)
        manifest["engines"][name] = {"path": relative, "sha256": sha(data), "executable": True}
    library = b"fake library"
    (root / "lib/engine-libraries").mkdir(parents=True)
    (root / "lib/engine-libraries/libfake.so.1").write_bytes(library)
    manifest["libraries"]["lib/engine-libraries/libfake.so.1"] = {"sha256": sha(library)}
    resource = b"%!PS"
    (root / "share/ghostscript/Resource/Init").mkdir(parents=True)
    (root / "share/ghostscript/Resource/Init/gs_init.ps").write_bytes(resource)
    manifest["resources"]["share/ghostscript/Resource/Init/gs_init.ps"] = {"sha256": sha(resource)}
    (root / "share/entropy").mkdir(parents=True, exist_ok=True)
    (root / tauri_stage.MANIFEST_REL).write_text(json.dumps(manifest), encoding="utf-8")
    return root


class StageTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.stage = make_stage(Path(self.tmp.name) / "stage")

    def test_valid_stage_passes(self) -> None:
        summary = tauri_stage.verify_stage(self.stage)
        self.assertEqual(summary["entries"], len(ENGINE_PATHS) + 2)

    def test_hash_mismatch_is_refused(self) -> None:
        (self.stage / "engines/ffmpeg").write_bytes(b"tampered")
        with self.assertRaisesRegex(tauri_stage.StageError, "hash mismatch"):
            tauri_stage.verify_stage(self.stage)

    def test_symlink_is_refused(self) -> None:
        os.symlink("ffmpeg", self.stage / "engines/alias")
        with self.assertRaisesRegex(tauri_stage.StageError, "symlink"):
            tauri_stage.verify_stage(self.stage)

    def test_unlisted_file_in_a_verified_tree_is_refused(self) -> None:
        (self.stage / "share/ghostscript/extra.ps").write_bytes(b"x")
        with self.assertRaisesRegex(tauri_stage.StageError, "unlisted file"):
            tauri_stage.verify_stage(self.stage)

    def test_missing_required_engine_is_refused(self) -> None:
        path = self.stage / tauri_stage.MANIFEST_REL
        manifest = json.loads(path.read_text())
        del manifest["engines"]["bsdtar"]
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(tauri_stage.StageError, "bsdtar"):
            tauri_stage.verify_stage(self.stage)

    def test_unexpected_top_level_entry_is_refused(self) -> None:
        (self.stage / "usr").mkdir()
        with self.assertRaisesRegex(tauri_stage.StageError, "may only contain"):
            tauri_stage.verify_stage(self.stage)

    def test_manifest_paths_must_stay_inside_the_stage(self) -> None:
        path = self.stage / tauri_stage.MANIFEST_REL
        manifest = json.loads(path.read_text())
        manifest["resources"]["../escape"] = {"sha256": "0" * 64}
        path.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(tauri_stage.StageError, "unsafe"):
            tauri_stage.verify_stage(self.stage)


class StageBoundsTests(unittest.TestCase):
    """Malformed manifests and over-budget trees fail with StageError, using tiny injected limits."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.stage = make_stage(Path(self.tmp.name) / "stage")
        self.manifest_path = self.stage / tauri_stage.MANIFEST_REL

    def edit_manifest(self, change) -> None:
        manifest = json.loads(self.manifest_path.read_text())
        change(manifest)
        self.manifest_path.write_text(json.dumps(manifest))

    def test_manifest_read_is_bounded_and_exact_at_the_limit(self) -> None:
        size = self.manifest_path.stat().st_size
        tauri_stage.load_manifest(self.stage, tauri_stage.Limits(max_manifest_bytes=size))
        with self.assertRaisesRegex(tauri_stage.StageError, "exceeds"):
            tauri_stage.load_manifest(self.stage, tauri_stage.Limits(max_manifest_bytes=size - 1))
        with self.assertRaisesRegex(tauri_stage.StageError, "exceeds"):
            tauri_stage.verify_stage(self.stage, tauri_stage.Limits(max_manifest_bytes=64))

    def test_unreadable_manifests_are_stage_errors(self) -> None:
        for payload in (b"{not json", b"\xff\xfe\x00", b"[" * 200_000, b"[]", b'{"schema_version": 2}'):
            self.manifest_path.write_bytes(payload)
            with self.assertRaises(tauri_stage.StageError, msg=payload[:12]):
                tauri_stage.verify_stage(self.stage)

    def test_symlinked_manifest_is_refused(self) -> None:
        self.manifest_path.rename(self.stage / "share/real-manifest.json")
        os.symlink("../real-manifest.json", self.manifest_path)
        with self.assertRaises(tauri_stage.StageError):
            tauri_stage.verify_stage(self.stage)

    def test_non_object_sections_and_entries_are_stage_errors(self) -> None:
        original = self.manifest_path.read_text()
        changes = (
            ("engines", lambda m: m.__setitem__("engines", [])),
            ("libraries", lambda m: m.__setitem__("libraries", "x")),
            ("resources", lambda m: m.__setitem__("resources", None)),
            ("engine entry", lambda m: m["engines"].__setitem__("ffmpeg", "engines/ffmpeg")),
            ("library entry", lambda m: m["libraries"].__setitem__("lib/engine-libraries/libfake.so.1", ["sha"])),
            ("resource entry", lambda m: m["resources"].__setitem__("share/ghostscript/Resource/Init/gs_init.ps", 7)),
        )
        for label, change in changes:
            self.manifest_path.write_text(original)
            self.edit_manifest(change)
            with self.assertRaises(tauri_stage.StageError, msg=label):
                tauri_stage.verify_stage(self.stage)

    def test_bad_paths_and_digests_are_stage_errors(self) -> None:
        original = self.manifest_path.read_text()
        changes = (
            ("engine path missing", lambda m: m["engines"]["ffmpeg"].pop("path")),
            ("engine path not a string", lambda m: m["engines"]["ffmpeg"].__setitem__("path", 5)),
            ("engine path absolute", lambda m: m["engines"]["ffmpeg"].__setitem__("path", "/etc/passwd")),
            ("digest missing", lambda m: m["engines"]["ffmpeg"].pop("sha256")),
            ("digest uppercase", lambda m: m["engines"]["ffmpeg"].__setitem__("sha256", m["engines"]["ffmpeg"]["sha256"].upper())),
            ("digest wrong type", lambda m: m["libraries"]["lib/engine-libraries/libfake.so.1"].__setitem__("sha256", 1)),
            ("backslash path", lambda m: m["resources"].__setitem__("share\\x", {"sha256": "0" * 64})),
        )
        for label, change in changes:
            self.manifest_path.write_text(original)
            self.edit_manifest(change)
            with self.assertRaises(tauri_stage.StageError, msg=label):
                tauri_stage.verify_stage(self.stage)

    def test_entry_file_and_depth_limits(self) -> None:
        total_entries = sum(1 for _ in self.stage.rglob("*"))
        files = len(tauri_stage.stage_files(self.stage))
        with self.assertRaisesRegex(tauri_stage.StageError, "entries"):
            tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_entries=total_entries - 1))
        with self.assertRaisesRegex(tauri_stage.StageError, "files"):
            tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_files=files - 1))
        with self.assertRaisesRegex(tauri_stage.StageError, "deeper"):
            tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_depth=3))
        self.assertEqual(len(tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_entries=total_entries, max_files=files))), files)

    def test_byte_limits_apply_per_file_and_in_total(self) -> None:
        largest = max(tauri_stage.scan_stage(self.stage).values())
        with self.assertRaisesRegex(tauri_stage.StageError, "per-file"):
            tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_file_bytes=largest - 1))
        total = sum(tauri_stage.scan_stage(self.stage).values())
        with self.assertRaisesRegex(tauri_stage.StageError, "total"):
            tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_total_bytes=total - 1))
        tauri_stage.scan_stage(self.stage, tauri_stage.Limits(max_total_bytes=total))

    def test_default_depth_and_sparse_oversize_file_are_refused_without_hashing(self) -> None:
        deep = self.stage / "share" / "/".join(["d"] * 40)
        deep.mkdir(parents=True)
        (deep / "f").write_bytes(b"x")
        with self.assertRaisesRegex(tauri_stage.StageError, "deeper"):
            tauri_stage.verify_stage(self.stage)
        shutil.rmtree(self.stage / "share" / "d")
        with open(self.stage / "share" / "huge.bin", "wb") as handle:
            handle.truncate(tauri_stage.DEFAULT_LIMITS.max_file_bytes + 1)  # sparse; never read
        with self.assertRaisesRegex(tauri_stage.StageError, "per-file"):
            tauri_stage.verify_stage(self.stage)

    def test_limits_are_enforced_before_any_file_is_hashed(self) -> None:
        calls = []
        original = tauri_stage.sha256_file
        tauri_stage.sha256_file = lambda *a, **k: calls.append(a) or original(*a, **k)
        self.addCleanup(setattr, tauri_stage, "sha256_file", original)
        with self.assertRaises(tauri_stage.StageError):
            tauri_stage.verify_stage(self.stage, tauri_stage.Limits(max_files=2))
        with self.assertRaises(tauri_stage.StageError):
            tauri_stage.verify_stage(self.stage, tauri_stage.Limits(max_total_bytes=10))
        self.assertEqual(calls, [])

    def test_hashing_stops_when_a_file_grows_past_its_limit(self) -> None:
        with self.assertRaisesRegex(tauri_stage.StageError, "exceeds"):
            tauri_stage.sha256_file(self.stage / "engines/ffmpeg", 3)
        self.assertEqual(
            tauri_stage.sha256_file(self.stage / "engines/ffmpeg", len(b"fake ffmpeg")),
            sha(b"fake ffmpeg"),
        )


class PublishTests(unittest.TestCase):
    """Real-filesystem tests of no-replace publication (helpers only; no NSIS, no Tauri)."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.out = self.root / "out"
        self.out.mkdir()
        self.source = self.root / "installer.exe"
        self.source.write_bytes(b"installer-bytes")
        self.artifact = self.out / "entropy-tauri_0.2.0_x64-setup.exe"
        self.checksum = self.out / "entropy-tauri_0.2.0_x64-setup.exe.sha256"

    def names(self) -> list:
        return sorted(p.name for p in self.out.iterdir())

    def test_publishes_a_private_copy_and_leaves_no_staging_file(self) -> None:
        tauri_stage.publish_file_no_replace(self.source, self.artifact)
        self.assertEqual(self.artifact.read_bytes(), b"installer-bytes")
        if os.name != "nt":
            self.assertEqual(self.artifact.stat().st_mode & 0o777, 0o644)
        self.assertEqual(self.names(), [self.artifact.name])
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")
        self.assertEqual(self.artifact.stat().st_nlink, 1)  # the staging link is gone

    def test_existing_destination_is_preserved(self) -> None:
        self.artifact.write_bytes(b"older release")
        with self.assertRaisesRegex(tauri_stage.StageError, "already exists"):
            tauri_stage.publish_file_no_replace(self.source, self.artifact)
        self.assertEqual(self.artifact.read_bytes(), b"older release")
        self.assertEqual(self.names(), [self.artifact.name])
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")

    @unittest.skipIf(os.name == "nt", "symlink creation needs privileges on Windows")
    def test_existing_symlink_destination_is_never_followed_or_replaced(self) -> None:
        victim = self.root / "victim"
        victim.write_bytes(b"victim")
        os.symlink(victim, self.artifact)
        with self.assertRaises(tauri_stage.StageError):
            tauri_stage.publish_file_no_replace(self.source, self.artifact)
        self.assertTrue(self.artifact.is_symlink())
        self.assertEqual(victim.read_bytes(), b"victim")
        dangling = self.out / "dangling"
        os.symlink(self.root / "not-created", dangling)
        with self.assertRaises(tauri_stage.StageError):
            tauri_stage.publish_bytes_no_replace(b"x", dangling)
        self.assertFalse((self.root / "not-created").exists())

    def test_a_preexisting_part_file_is_neither_clobbered_nor_used(self) -> None:
        part = self.out / (self.artifact.name + ".part")
        part.write_bytes(b"someone else's partial download")
        tauri_stage.publish_file_no_replace(self.source, self.artifact)
        self.assertEqual(part.read_bytes(), b"someone else's partial download")
        self.assertEqual(self.artifact.read_bytes(), b"installer-bytes")

    def test_destination_created_while_staging_is_not_replaced(self) -> None:
        def fill(handle) -> None:
            handle.write(b"ours")
            self.artifact.write_bytes(b"competitor")  # appears after any precheck, before publication

        with self.assertRaisesRegex(tauri_stage.StageError, "appeared"):
            tauri_stage._publish_no_replace(self.artifact, fill)
        self.assertEqual(self.artifact.read_bytes(), b"competitor")
        self.assertEqual(self.names(), [self.artifact.name])  # only our own staging file was removed

    def test_a_filesystem_without_hard_links_fails_clearly_and_overwrites_nothing(self) -> None:
        with unittest.mock.patch.object(os, "link", side_effect=PermissionError("hard links unsupported")):
            with self.assertRaisesRegex(tauri_stage.StageError, "no-replace"):
                tauri_stage.publish_file_no_replace(self.source, self.artifact)
        self.assertEqual(self.names(), [])
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")

    def test_source_must_be_a_regular_file(self) -> None:
        with self.assertRaises(tauri_stage.StageError):
            tauri_stage.publish_file_no_replace(self.root, self.artifact)
        self.assertEqual(self.names(), [])

    def test_installer_and_matching_checksum_are_published_together(self) -> None:
        digest = tauri_win.publish_installer(self.source, self.artifact)
        self.assertEqual(digest, sha(b"installer-bytes"))
        self.assertEqual(self.checksum.read_text(), f"{digest}  {self.artifact.name}\n")
        self.assertEqual(self.names(), sorted([self.artifact.name, self.checksum.name]))

    def race_before_publishing(self, target: Path, action):
        """Run `action` (a competing writer) just before `target` is published, on the real filesystem."""
        real = tauri_stage.publish_staged

        def wrapper(temporary, destination):
            if Path(destination) == target:
                action()
            return real(temporary, destination)

        return unittest.mock.patch.object(tauri_stage, "publish_staged", wrapper)

    def test_existing_checksum_is_preserved_and_nothing_is_published(self) -> None:
        self.checksum.write_bytes(b"older checksum")
        with self.assertRaisesRegex(tauri_stage.StageError, "already exists"):
            tauri_win.publish_installer(self.source, self.artifact)
        self.assertEqual(self.checksum.read_bytes(), b"older checksum")
        self.assertEqual(self.names(), [self.checksum.name])  # no installer, no staging leftovers
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")

    def test_existing_installer_is_preserved_and_no_checksum_is_created(self) -> None:
        self.artifact.write_bytes(b"older release")
        with self.assertRaises(tauri_stage.StageError):
            tauri_win.publish_installer(self.source, self.artifact)
        self.assertEqual(self.artifact.read_bytes(), b"older release")
        self.assertEqual(self.names(), [self.artifact.name])
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")

    def test_installer_created_after_the_precheck_is_not_replaced_and_no_checksum_follows(self) -> None:
        with self.race_before_publishing(self.artifact, lambda: self.artifact.write_bytes(b"competing installer")):
            with self.assertRaises(tauri_stage.StageError) as raised:
                tauri_win.publish_installer(self.source, self.artifact)
        self.assertNotIsInstance(raised.exception, tauri_stage.PartialPublicationError)
        self.assertEqual(self.artifact.read_bytes(), b"competing installer")
        self.assertEqual(self.names(), [self.artifact.name])
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")

    def test_checksum_appearing_after_the_installer_is_an_explicit_partial_publication(self) -> None:
        with self.race_before_publishing(self.checksum, lambda: self.checksum.write_bytes(b"competing checksum")):
            with self.assertRaises(tauri_stage.PartialPublicationError) as raised:
                tauri_win.publish_installer(self.source, self.artifact)
        self.assertIn(str(self.artifact), str(raised.exception))
        self.assertIn("PARTIAL PUBLICATION", str(raised.exception))
        self.assertEqual(self.artifact.read_bytes(), b"installer-bytes")  # the published installer stays
        self.assertEqual(self.checksum.read_bytes(), b"competing checksum")
        self.assertEqual(self.names(), sorted([self.artifact.name, self.checksum.name]))
        self.assertEqual(self.source.read_bytes(), b"installer-bytes")

    def test_a_file_that_replaced_our_installer_is_never_deleted(self) -> None:
        def competing_writer() -> None:
            self.artifact.unlink()
            self.artifact.write_bytes(b"someone else's installer")
            self.checksum.write_bytes(b"competing checksum")

        with self.race_before_publishing(self.checksum, competing_writer):
            with self.assertRaises(tauri_stage.PartialPublicationError):
                tauri_win.publish_installer(self.source, self.artifact)
        self.assertEqual(self.artifact.read_bytes(), b"someone else's installer")
        self.assertEqual(self.checksum.read_bytes(), b"competing checksum")
        self.assertEqual(self.names(), sorted([self.artifact.name, self.checksum.name]))

    def test_checksum_publication_failure_without_a_race_keeps_the_installer(self) -> None:
        real = os.link
        calls = []

        def link(source, destination, *args, **kwargs):
            calls.append(destination)
            if len(calls) == 2:
                raise PermissionError("hard links unsupported")
            return real(source, destination, *args, **kwargs)

        with unittest.mock.patch.object(os, "link", link):
            with self.assertRaisesRegex(tauri_stage.PartialPublicationError, "no-replace"):
                tauri_win.publish_installer(self.source, self.artifact)
        self.assertEqual(self.artifact.read_bytes(), b"installer-bytes")
        self.assertEqual(self.names(), [self.artifact.name])


class DebTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.work = Path(self.tmp.name)
        self.stage = make_stage(self.work / "stage")
        true = shutil.which("true")
        self.binary = self.work / "entropy"
        if true:
            shutil.copyfile(true, self.binary)
            self.binary.chmod(0o755)
        false = shutil.which("false")
        self.input_helper = self.work / "entropy-input"
        if false:
            shutil.copyfile(false, self.input_helper)
            self.input_helper.chmod(0o755)

    def test_glibc_requirement_is_the_highest_symbol_version(self) -> None:
        text = "  Name: GLIBC_2.2.5  Flags: none\n  Name: GLIBC_2.41  Flags: none\n  Name: GLIBC_2.34\n  Name: libc.so.6\n"
        self.assertEqual(tauri_deb.glibc_requirement(text), (2, 41))
        with self.assertRaises(tauri_deb.PackagingError):
            tauri_deb.glibc_requirement("no versions here")

    def test_depends_libc_floor_is_ubuntu_2404_and_follows_a_newer_binary(self) -> None:
        self.assertTrue(tauri_deb.depends_line((2, 34)).startswith("libc6 (>= 2.39)"))
        self.assertTrue(tauri_deb.depends_line((2, 43)).startswith("libc6 (>= 2.43)"))

    @unittest.skipUnless(sys.platform == "linux" and shutil.which("true") and shutil.which("false") and shutil.which("readelf"), "needs Linux ELF binaries and readelf")
    def test_package_tree_is_separate_from_the_gtk_package(self) -> None:
        root = tauri_deb.assemble(self.binary, self.input_helper, self.stage, "0.2.0", self.work / "scratch")
        files = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file() or p.is_symlink()}
        for expected in (
            "opt/entropy-tauri/bin/entropy",
            "opt/entropy-tauri/bin/entropy-input",
            "opt/entropy-tauri/share/entropy/engine-manifest.json",
            "opt/entropy-tauri/engines/ffmpeg",
            "opt/entropy-tauri/lib/engine-libraries/libfake.so.1",
            "opt/entropy-tauri/share/ghostscript/Resource/Init/gs_init.ps",
            "usr/bin/entropy-tauri",
            "usr/lib/systemd/system/entropy-input.socket",
            "usr/lib/systemd/system/entropy-input.service",
            "usr/lib/sysusers.d/entropy-input.conf",
            "usr/share/applications/entropy-tauri.desktop",
            "usr/share/icons/hicolor/128x128/apps/entropy-tauri.png",
            "usr/share/doc/entropy-tauri/LICENSE",
            "usr/share/doc/entropy-tauri/copyright",
            "DEBIAN/control",
        ):
            self.assertIn(expected, files)
        for forbidden in files:
            self.assertFalse(forbidden.startswith("opt/entropy/"), forbidden)
            self.assertNotEqual(forbidden, "usr/bin/entropy")
            self.assertFalse(forbidden.startswith("etc/xdg/autostart"), forbidden)
            self.assertNotIn("io.entropy.Entropy", forbidden)
            self.assertFalse(forbidden.startswith("usr/lib/udev/"), forbidden)
            self.assertFalse(forbidden.startswith("usr/lib/systemd/user/"), forbidden)
        self.assertEqual(os.readlink(root / "usr/bin/entropy-tauri"), "../../opt/entropy-tauri/bin/entropy")
        self.assertEqual((root / "opt/entropy-tauri/engines/ffmpeg").stat().st_mode & 0o777, 0o755)
        self.assertEqual((root / "opt/entropy-tauri/lib/engine-libraries/libfake.so.1").stat().st_mode & 0o777, 0o644)
        self.assertEqual((root / "opt/entropy-tauri/bin/entropy").stat().st_mode & 0o777, 0o755)
        packaged_helper = root / "opt/entropy-tauri/bin/entropy-input"
        self.assertEqual(packaged_helper.stat().st_mode & 0o777, 0o755)
        self.assertEqual(packaged_helper.read_bytes(), self.input_helper.read_bytes())
        copyright_text = (root / "usr/share/doc/entropy-tauri/copyright").read_bytes()
        for name in tauri_stage.LICENSE_FILES:
            self.assertIn((ROOT / name).read_bytes(), copyright_text)
        self.assertIn("Version: 0.2.0\n", (root / "DEBIAN/control").read_text())

    @unittest.skipUnless(sys.platform == "linux" and shutil.which("true") and shutil.which("false") and shutil.which("readelf") and shutil.which("dpkg-deb"), "needs Linux ELF binaries, readelf and dpkg-deb")
    def test_built_deb_lists_the_expected_paths_and_refuses_overwrite(self) -> None:
        out = self.work / "out"
        deb = tauri_deb.build(self.binary, self.input_helper, self.stage, "0.2.0~ci.1", out)
        self.assertEqual(deb.name, "entropy-tauri_0.2.0~ci.1_amd64.deb")
        listing = subprocess.run(["dpkg-deb", "-c", str(deb)], check=True, capture_output=True, text=True).stdout
        self.assertIn("./opt/entropy-tauri/share/entropy/engine-manifest.json", listing)
        self.assertIn("./usr/bin/entropy-tauri -> ../../opt/entropy-tauri/bin/entropy", listing)
        self.assertNotIn(" ./opt/entropy/", listing)
        for path in ("systemd/system/entropy-input.socket", "systemd/system/entropy-input.service",
                     "sysusers.d/entropy-input.conf"):
            self.assertIn(f"./usr/lib/{path}", listing)
        self.assertNotIn("./usr/lib/udev/", listing)
        self.assertNotIn("./usr/lib/systemd/user/", listing)
        control = self.work / "control"
        subprocess.run(["dpkg-deb", "-e", str(deb), str(control)], check=True)
        for script in ("preinst", "postinst", "prerm", "postrm"):
            path = control / script
            self.assertTrue(os.access(path, os.X_OK))
            subprocess.run(["/bin/sh", "-n", str(path)], check=True)
        with self.assertRaisesRegex(tauri_deb.PackagingError, "already exists"):
            tauri_deb.build(self.binary, self.input_helper, self.stage, "0.2.0~ci.1", out)

    def test_invalid_stage_stops_before_packaging(self) -> None:
        (self.stage / "engines/ffmpeg").write_bytes(b"tampered")
        with self.assertRaises(tauri_stage.StageError):
            tauri_deb.assemble(self.binary, self.input_helper, self.stage, "0.2.0", self.work / "scratch")


class WindowsTests(unittest.TestCase):
    def test_resource_map_covers_every_present_stage_tree(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            stage = make_stage(Path(directory) / "stage")
            licenses = tauri_win.stage_licenses(Path(directory) / "licenses")
            resources = tauri_win.resource_map(stage, licenses)
            self.assertEqual(resources[(stage / "engines").as_posix()], "engines")
            self.assertEqual(resources[(stage / "lib").as_posix()], "lib")
            self.assertEqual(resources[(stage / "share").as_posix()], "share")
            self.assertEqual(resources[licenses.as_posix()], "share/licenses/entropy")
            self.assertEqual(len(resources), 4)
            self.assertEqual(sorted(p.name for p in licenses.iterdir()), sorted(tauri_stage.LICENSE_FILES))
            self.assertEqual((licenses / "LICENSE").read_bytes(), (ROOT / "LICENSE").read_bytes())
            shutil.rmtree(stage / "lib")  # a stage without lib/ maps only what exists
            self.assertNotIn((stage / "lib").as_posix(), tauri_win.resource_map(stage, licenses))

    def test_windows_installer_refuses_non_windows_hosts(self) -> None:
        if sys.platform == "win32":
            self.skipTest("host is Windows")
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(tauri_win.BuildError, "native Windows"):
                tauri_win.build(Path(directory), "0.2.0", Path(directory) / "out", Path(directory) / "t", None)

    def test_bad_version_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            stage = make_stage(Path(directory) / "stage")
            with self.assertRaisesRegex(tauri_win.BuildError, "bad version"):
                tauri_win.build(stage, "v1", Path(directory) / "out", Path(directory) / "t", None, host_check=False)

    def test_single_installer_must_be_found(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory)
            with self.assertRaisesRegex(tauri_win.BuildError, "exactly one"):
                tauri_win.find_installer(target)
            bundle = target / "release" / "bundle" / "nsis"
            bundle.mkdir(parents=True)
            (bundle / "Entropy_0.2.0_x64-setup.exe").write_bytes(b"MZ")
            self.assertEqual(tauri_win.find_installer(target).name, "Entropy_0.2.0_x64-setup.exe")
            (bundle / "Other_0.2.0_x64-setup.exe").write_bytes(b"MZ")
            with self.assertRaisesRegex(tauri_win.BuildError, "exactly one"):
                tauri_win.find_installer(target)


if __name__ == "__main__":
    unittest.main()
