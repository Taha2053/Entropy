#!/usr/bin/env python3
"""Regression tests for the transactional Entropy per-user installer."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import stat
import tempfile
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).with_name("install-user.py")
SPEC = importlib.util.spec_from_file_location("entropy_install_user", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
installer = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = installer
SPEC.loader.exec_module(installer)


def _write(path: Path, content: bytes, mode: int = 0o644) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    os.chmod(path, mode)


def _fixture_appdir(root: Path) -> Path:
    appdir = root / "Entropy.AppDir"
    _write(appdir / "AppRun", b"#!/bin/sh\nexit 0\n", 0o755)
    _write(appdir / "usr/bin/entropy", b"#!/bin/sh\nexit 0\n", 0o755)
    _write(appdir / "io.entropy.Entropy.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>\n")
    _write(
        appdir / "io.entropy.Entropy.desktop",
        b"[Desktop Entry]\nType=Application\nName=Entropy\nExec=entropy %F\n"
        b"TryExec=entropy\nIcon=io.entropy.Entropy\nActions=settings;\n\n"
        b"[Desktop Action settings]\nName=Settings\nExec=entropy --settings\n",
    )
    _write(
        appdir / "usr/share/kio/servicemenus/entropy.desktop",
        b"[Desktop Entry]\nType=Service\nActions=Wheel;\n\n[Desktop Action Wheel]\n"
        b"Exec=@ENTROPY_EXEC@ --overlay --wheel conversion -- %F\n",
    )
    _write(
        appdir / "usr/share/nautilus/scripts/Entropy",
        b"#!/bin/sh\nexec entropy --overlay -- \"$@\"\n",
        0o755,
    )
    engine = appdir / "usr/engines/ffmpeg"
    _write(engine, b"fixture engine\n", 0o755)
    digest = hashlib.sha256(engine.read_bytes()).hexdigest()
    _write(
        appdir / "usr/share/entropy/engine-manifest.json",
        (
            json.dumps(
                {
                    "schema_version": 1,
                    "engines": {
                        "ffmpeg": {
                            "path": "engines/ffmpeg",
                            "sha256": digest,
                        }
                    },
                    "libraries": {},
                }
            )
            + "\n"
        ).encode(),
    )
    for directory, _, _ in os.walk(appdir):
        os.chmod(directory, 0o755)
    return appdir


def _fixture_office_appdir(root: Path) -> Path:
    appdir = _fixture_appdir(root)
    manifest_path = appdir / "usr/share/entropy/engine-manifest.json"
    manifest = json.loads(manifest_path.read_text())
    native = Path("/bin/true").read_bytes()
    for relative, mode in (
        ("engines/libreoffice/program/soffice.bin", 0o755),
        ("engines/libreoffice/program/helpers/native-helper", 0o755),
        ("engines/libreoffice/program/libfixture.so", 0o644),
    ):
        _write(appdir / "usr" / relative, native, mode)
        entry = {"sha256": hashlib.sha256(native).hexdigest()}
        if relative.endswith("/soffice.bin"):
            manifest["engines"]["libreoffice"] = {
                **entry, "path": relative, "executable": True, "libraries": [],
            }
        else:
            manifest["libraries"][relative] = entry
    for relative in (
        "engines/libreoffice/program/fundamentalrc",
        "engines/libreoffice/program/unorc",
        "engines/libreoffice/program/bootstraprc",
        "engines/libreoffice/program/sofficerc",
        "engines/libreoffice/program/services.rdb",
        "engines/libreoffice/program/types.rdb",
        "engines/libreoffice/share/registry/main.xcd",
        "share/entropy/fonts/fonts.conf",
        "share/entropy/fonts/NotoSansCJK-Regular.ttc",
    ):
        content = b"private office fixture\n"
        _write(appdir / "usr" / relative, content)
        manifest.setdefault("resources", {})[relative] = {
            "sha256": hashlib.sha256(content).hexdigest(),
        }
    manifest_path.write_text(json.dumps(manifest))
    for directory, _, _ in os.walk(appdir):
        os.chmod(directory, 0o755)
    return appdir


class UserInstallerTests(unittest.TestCase):
    def test_fixture_permissions_ignore_group_writable_umask(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            previous = os.umask(0o002)
            try:
                source = _fixture_appdir(Path(directory))
            finally:
                os.umask(previous)
            installer.validate_appdir(source)
            for root, _, _ in os.walk(source):
                self.assertEqual(stat.S_IMODE(Path(root).stat().st_mode), 0o755)

    def test_resource_and_private_library_inventory(self) -> None:
        for relative in ("share/ghostscript/iccprofiles/test.icc", "lib/heif/plugins/test.so",
                         "lib/engine-libraries/test.so", "engines/libreoffice/share/fixture",
                         "share/entropy/fonts/fixture.ttf"):
            with self.subTest(relative=relative), tempfile.TemporaryDirectory() as directory:
                source = _fixture_appdir(Path(directory))
                resource = source / "usr" / relative
                _write(resource, b"verified bytes")
                for root, _, _ in os.walk(source):
                    os.chmod(root, 0o755)
                manifest_path = source / "usr/share/entropy/engine-manifest.json"
                manifest = json.loads(manifest_path.read_text())
                section = "resources" if relative.startswith(("share/", "engines/")) else "libraries"
                manifest.setdefault(section, {})[relative] = {
                    "sha256": hashlib.sha256(resource.read_bytes()).hexdigest()
                }
                manifest_path.write_text(json.dumps(manifest))
                installer.validate_appdir(source)
                resource.write_bytes(b"tampered")
                with self.assertRaisesRegex(installer.InstallError, "checksum mismatch"):
                    installer.validate_appdir(source)
                resource.write_bytes(b"verified bytes")
                del manifest[section][relative]
                manifest_path.write_text(json.dumps(manifest))
                with self.assertRaisesRegex(installer.InstallError, "Unlisted private"):
                    installer.validate_appdir(source)

    def test_installs_complete_private_office_inventory_and_preserves_nested_modes(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = _fixture_office_appdir(root / "source")
            result = installer.install_user(source, root / "home")
            installer.validate_appdir(result.install_root)
            manifest = json.loads((source / "usr/share/entropy/engine-manifest.json").read_text())
            for section in ("libraries", "resources"):
                for relative, entry in manifest[section].items():
                    installed = result.install_root / "usr" / relative
                    original = source / "usr" / relative
                    self.assertEqual(hashlib.sha256(installed.read_bytes()).hexdigest(), entry["sha256"])
                    self.assertEqual(installed.read_bytes(), original.read_bytes())
                    self.assertEqual(stat.S_IMODE(installed.stat().st_mode), stat.S_IMODE(original.stat().st_mode))
            for relative in (
                "engines/libreoffice/program/soffice.bin",
                "engines/libreoffice/program/helpers/native-helper",
            ):
                self.assertEqual(stat.S_IMODE((result.install_root / "usr" / relative).stat().st_mode), 0o755)

    def test_large_office_manifest_uses_runtime_eight_mib_limit(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            source = _fixture_office_appdir(Path(directory))
            manifest_path = source / "usr/share/entropy/engine-manifest.json"
            manifest = json.loads(manifest_path.read_text())
            manifest["provenance"] = "x" * (1024 * 1024)
            manifest_path.write_text(json.dumps(manifest))
            installer.validate_appdir(source)
            manifest_path.write_text(" " * (8 * 1024 * 1024 + 1))
            with self.assertRaisesRegex(installer.InstallError, "exceeds the 8 MiB"):
                installer.validate_appdir(source)

    def test_office_inventory_rejects_missing_required_resources(self) -> None:
        for missing in (
            "engines/libreoffice/program/fundamentalrc",
            "engines/libreoffice/program/unorc",
            "engines/libreoffice/program/bootstraprc",
            "engines/libreoffice/program/sofficerc",
            "engines/libreoffice/program/services.rdb",
            "engines/libreoffice/program/types.rdb",
            "engines/libreoffice/share/registry/main.xcd",
            "share/entropy/fonts/fonts.conf",
            "share/entropy/fonts/NotoSansCJK-Regular.ttc",
        ):
            with self.subTest(missing=missing), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                source = _fixture_office_appdir(root / "source")
                manifest_path = source / "usr/share/entropy/engine-manifest.json"
                manifest = json.loads(manifest_path.read_text())
                del manifest["resources"][missing]
                (source / "usr" / missing).unlink()
                manifest_path.write_text(json.dumps(manifest))
                with self.assertRaisesRegex(installer.InstallError, "LibreOffice runtime resource inventory is incomplete"):
                    installer.install_user(source, root / "home")
                self.assertFalse((root / "home/.local/share/entropy/app").exists())

    def test_office_resources_reject_unsafe_paths_native_code_and_inventory_overlap(self) -> None:
        for relative in (
            "engines/libreoffice-evil/settings",
            "share/entropy/fonts-evil/font",
            "share/ghostscript-evil/settings",
            "engines/libreoffice/../../bin/other",
            "share/entropy/fonts/./font",
            "engines/libreoffice/program/disguised",
            "engines/libreoffice/program/soffice.bin",
        ):
            with self.subTest(relative=relative), tempfile.TemporaryDirectory() as directory:
                source = _fixture_office_appdir(Path(directory))
                resource = source / "usr" / relative
                if not resource.exists():
                    _write(resource, b"\x7fELFnative" if relative.endswith("disguised") else b"resource")
                manifest_path = source / "usr/share/entropy/engine-manifest.json"
                manifest = json.loads(manifest_path.read_text())
                manifest["resources"][relative] = {"sha256": hashlib.sha256(resource.read_bytes()).hexdigest()}
                manifest_path.write_text(json.dumps(manifest))
                with self.assertRaises(installer.InstallError):
                    installer.validate_appdir(source)

    def test_engine_entry_requires_explicit_path(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            source = _fixture_appdir(Path(directory))
            # A file named like the engine kind must not satisfy an entry that omits its path.
            _write(source / "usr/ffmpeg", (source / "usr/engines/ffmpeg").read_bytes(), 0o755)
            manifest_path = source / "usr/share/entropy/engine-manifest.json"
            manifest = json.loads(manifest_path.read_text())
            del manifest["engines"]["ffmpeg"]["path"]
            manifest_path.write_text(json.dumps(manifest))
            with self.assertRaisesRegex(installer.InstallError, "empty or non-string path"):
                installer.validate_appdir(source)

    def test_office_engine_must_remain_executable(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            source = _fixture_office_appdir(Path(directory))
            (source / "usr/engines/libreoffice/program/soffice.bin").chmod(0o644)
            with self.assertRaisesRegex(installer.InstallError, "lacks executable bits"):
                installer.validate_appdir(source)

    def test_installs_native_desktop_surface_and_autostart(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            home = root / "home"
            data_home = home / ".local/share"
            config_home = home / ".config"
            install_root = data_home / "entropy/app"

            result = installer.install_user(
                source,
                home,
                install_root,
                xdg_data_home=data_home,
                xdg_config_home=config_home,
            )

            launcher = install_root / "AppRun"
            self.assertEqual(result.install_root, install_root.resolve())
            self.assertTrue(launcher.is_file())
            desktop = result.desktop_entry.read_text(encoding="utf-8")
            self.assertIn(f"Exec={launcher} %F", desktop)
            self.assertIn(f"Exec={launcher} --settings", desktop)
            self.assertIn(f"TryExec={launcher}", desktop)
            self.assertNotIn("Exec=entropy", desktop)

            service = result.service_menu.read_text(encoding="utf-8")
            self.assertIn(f"Exec={launcher} --overlay", service)
            self.assertNotIn("@ENTROPY_EXEC@", service)
            legacy = data_home / "kservices5/ServiceMenus/entropy.desktop"
            self.assertEqual(legacy.read_text(encoding="utf-8"), service)

            nautilus = data_home / "nautilus/scripts/Entropy"
            self.assertIn(f"exec {launcher} --overlay", nautilus.read_text(encoding="utf-8"))
            self.assertTrue(nautilus.stat().st_mode & stat.S_IXUSR)

            assert result.autostart_entry is not None
            autostart = result.autostart_entry.read_text(encoding="utf-8")
            self.assertIn(f"Exec={launcher} --daemon", autostart)
            self.assertEqual(result.autostart_entry.stat().st_mode & 0o777, 0o600)

    def test_install_parents_ignore_umask_and_reject_writable_ancestors(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            os.chmod(root, 0o700)
            source = _fixture_appdir(root / "source")
            home = root / "home"
            home.mkdir(mode=0o700)
            install_root = home / ".local/share/entropy/app"
            previous = os.umask(0o002)
            try:
                installer.install_user(source, home, install_root, autostart=False)
            finally:
                os.umask(previous)
            for path in (home / ".local", home / ".local/share", home / ".local/share/entropy"):
                self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o755, path)

            other = root / "other"
            (other / ".local/share").mkdir(parents=True)
            os.chmod(other / ".local/share", 0o775)
            with self.assertRaisesRegex(installer.InstallError, "writable by other users"):
                installer.install_user(source, other, other / ".local/share/entropy/app", autostart=False)
            self.assertFalse((other / ".local/share/entropy/app").exists())

    def test_refuses_overwrite_and_preserves_replaced_install(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            home = root / "home"
            data_home = home / ".local/share"
            config_home = home / ".config"
            install_root = data_home / "entropy/app"
            installer.install_user(
                source,
                home,
                install_root,
                xdg_data_home=data_home,
                xdg_config_home=config_home,
            )

            with self.assertRaises(installer.InstallError):
                installer.install_user(
                    source,
                    home,
                    install_root,
                    xdg_data_home=data_home,
                    xdg_config_home=config_home,
                )

            old_icon = (install_root / "io.entropy.Entropy.svg").read_bytes()
            _write(
                source / "io.entropy.Entropy.svg",
                b"<svg xmlns='http://www.w3.org/2000/svg'><path/></svg>\n",
            )
            result = installer.install_user(
                source,
                home,
                install_root,
                replace=True,
                xdg_data_home=data_home,
                xdg_config_home=config_home,
            )
            self.assertIsNotNone(result.backup_root)
            assert result.backup_root is not None
            self.assertEqual(
                (result.backup_root / "io.entropy.Entropy.svg").read_bytes(), old_icon
            )
            self.assertNotEqual(
                (install_root / "io.entropy.Entropy.svg").read_bytes(), old_icon
            )

    def test_escaping_with_special_characters_in_launcher_path(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            home = root / "home with spaces"
            data_home = home / "local-share with $VAR and `cmd` and \"quotes\""
            config_home = home / "config"
            install_root = data_home / "entropy/app"

            result = installer.install_user(
                source,
                home,
                install_root,
                xdg_data_home=data_home,
                xdg_config_home=config_home,
            )

            launcher = install_root / "AppRun"
            desktop = result.desktop_entry.read_text(encoding="utf-8")
            # TryExec must NEVER be quoted
            self.assertIn(f"TryExec={launcher}", desktop)
            self.assertNotIn(f'TryExec="{launcher}"', desktop)
            # Exec must escape quotes, dollars, backticks
            self.assertIn(r'\\"quotes\\"', desktop)
            self.assertIn(r'\$VAR', desktop)
            self.assertIn(r'\`cmd\`', desktop)

    def test_rejects_symlink_or_fifo_in_appdir(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            link = source / "sneaky_link"
            link.symlink_to(Path("/etc/passwd"))

            home = root / "home"
            data_home = home / ".local/share"
            config_home = home / ".config"
            install_root = data_home / "entropy/app"

            with self.assertRaises(installer.InstallError) as ctx:
                installer.install_user(
                    source,
                    home,
                    install_root,
                    xdg_data_home=data_home,
                    xdg_config_home=config_home,
                )
            self.assertIn("non-regular file entry", str(ctx.exception))

    def test_backup_handles_dangling_symlinks_safely(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            home = root / "home"
            data_home = home / ".local/share"
            config_home = home / ".config"
            install_root = data_home / "entropy/app"

            installer.install_user(
                source,
                home,
                install_root,
                xdg_data_home=data_home,
                xdg_config_home=config_home,
            )

            # Create a dangling symlink targeting a sensitive dummy file
            sensitive = root / "sensitive.txt"
            sensitive.write_text("original secret")
            desktop_entry = data_home / "applications/io.entropy.Entropy.desktop"
            dangling = desktop_entry.with_name(f"{desktop_entry.name}.backup-target")
            dangling.symlink_to(sensitive)

            # Replace installation
            installer.install_user(
                source,
                home,
                install_root,
                replace=True,
                xdg_data_home=data_home,
                xdg_config_home=config_home,
            )

            # Sensitive file must remain untouched
            self.assertEqual(sensitive.read_text(), "original secret")

    def test_rejects_group_or_world_writable_source_entries(self) -> None:
        for entry in (".", "usr", "AppRun", "usr/bin/entropy", "io.entropy.Entropy.svg"):
            for write_bit in (0o020, 0o002):
                with self.subTest(entry=entry, write_bit=write_bit):
                    with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
                        root = Path(directory)
                        source = _fixture_appdir(root / "source")
                        candidate = source / entry
                        candidate.chmod(stat.S_IMODE(candidate.stat().st_mode) | write_bit)
                        home = root / "home"
                        with self.assertRaisesRegex(installer.InstallError, "writable by group/world"):
                            installer.install_user(source, home)
                        self.assertFalse((home / ".local/share/entropy/app").exists())

    def test_revalidates_permissions_after_copy(self) -> None:
        for entry in (".", "usr", "AppRun", "usr/bin/entropy"):
            with self.subTest(entry=entry):
                with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
                    root = Path(directory)
                    source = _fixture_appdir(root / "source")
                    copytree = installer.shutil.copytree

                    def unsafe_copy(source_path, destination, *args, **kwargs):
                        result = copytree(source_path, destination, *args, **kwargs)
                        if Path(source_path) == source:
                            candidate = Path(destination) / entry
                            candidate.chmod(stat.S_IMODE(candidate.stat().st_mode) | 0o022)
                        return result

                    home = root / "home"
                    with patch.object(installer.shutil, "copytree", side_effect=unsafe_copy):
                        with self.assertRaisesRegex(installer.InstallError, "writable by group/world"):
                            installer.install_user(source, home)
                    self.assertFalse((home / ".local/share/entropy/app").exists())
                    self.assertEqual(list((home / ".local/share/entropy").iterdir()), [])

    def test_rejects_appdir_root_symlink_before_resolution(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            alias = root / "alias.AppDir"
            alias.symlink_to(source, target_is_directory=True)
            for validate in (
                lambda: installer.validate_appdir(alias),
                lambda: installer.install_user(alias, root / "home"),
            ):
                with self.assertRaisesRegex(installer.InstallError, "root is not a regular directory"):
                    validate()
            self.assertTrue(alias.is_symlink())
            self.assertFalse((root / "home").exists())

    def test_cli_conflicts_are_refused_without_replace(self) -> None:
        for kind in ("file", "symlink", "dangling", "relative-launcher"):
            with self.subTest(kind=kind):
                with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
                    root = Path(directory)
                    source = _fixture_appdir(root / "source")
                    home = root / "home"
                    cli = home / ".local/bin/entropy"
                    cli.parent.mkdir(parents=True)
                    for path in (home, home / ".local"):
                        os.chmod(path, 0o755)
                    target = root / "custom-wrapper"
                    _write(target, b"custom launcher\n", 0o755)
                    if kind == "file":
                        _write(cli, b"user wrapper\n", 0o755)
                    elif kind == "relative-launcher":
                        cli.symlink_to("../share/entropy/app/AppRun")
                    else:
                        cli.symlink_to(target if kind == "symlink" else root / "missing")
                    original = cli.lstat()
                    original_target = os.readlink(cli) if cli.is_symlink() else None
                    with self.assertRaisesRegex(installer.InstallError, "CLI launcher already exists"):
                        installer.install_user(source, home)
                    self.assertEqual(cli.lstat().st_ino, original.st_ino)
                    if original_target is not None:
                        self.assertEqual(os.readlink(cli), original_target)
                    else:
                        self.assertEqual(cli.read_bytes(), b"user wrapper\n")
                    self.assertEqual(target.read_bytes(), b"custom launcher\n")
                    self.assertFalse((home / ".local/share/entropy/app").exists())

    def test_cli_replacement_preserves_files_and_links_and_backup_collisions(self) -> None:
        for kind in ("file", "symlink", "dangling"):
            with self.subTest(kind=kind):
                with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
                    root = Path(directory)
                    source = _fixture_appdir(root / "source")
                    home = root / "home"
                    cli = home / ".local/bin/entropy"
                    cli.parent.mkdir(parents=True)
                    for path in (home, home / ".local"):
                        os.chmod(path, 0o755)
                    sensitive = root / "sensitive"
                    _write(sensitive, b"keep sensitive\n")
                    if kind == "file":
                        _write(cli, b"user wrapper\n", 0o751)
                    else:
                        cli.symlink_to(sensitive if kind == "symlink" else root / "missing")
                    old_target = os.readlink(cli) if cli.is_symlink() else None
                    collision = cli.with_name("entropy.backup-fixed")
                    collision.symlink_to(sensitive)
                    second_collision = cli.with_name("entropy.backup-fixed-1")
                    _write(second_collision, b"older backup\n")
                    race_collision = cli.with_name("entropy.backup-fixed-2")
                    link = installer.os.link

                    def collide_once(source_path, backup_path, **kwargs):
                        if Path(backup_path) == race_collision:
                            _write(race_collision, b"concurrent backup\n")
                        return link(source_path, backup_path, **kwargs)

                    with patch.object(installer.time, "strftime", return_value="fixed"):
                        with patch.object(installer.os, "link", side_effect=collide_once):
                            result = installer.install_user(source, home, replace=True)
                    backup = cli.with_name("entropy.backup-fixed-3")
                    if old_target is None:
                        self.assertFalse(backup.is_symlink())
                        self.assertEqual(backup.read_bytes(), b"user wrapper\n")
                        self.assertEqual(stat.S_IMODE(backup.stat().st_mode), 0o751)
                    else:
                        self.assertTrue(backup.is_symlink())
                        self.assertEqual(os.readlink(backup), old_target)
                    self.assertEqual(os.readlink(cli), str(result.install_root / "AppRun"))
                    self.assertTrue(collision.is_symlink())
                    self.assertEqual(os.readlink(collision), str(sensitive))
                    self.assertEqual(second_collision.read_bytes(), b"older backup\n")
                    self.assertEqual(race_collision.read_bytes(), b"concurrent backup\n")
                    self.assertEqual(sensitive.read_bytes(), b"keep sensitive\n")

    def test_exact_cli_link_is_idempotent(self) -> None:
        with tempfile.TemporaryDirectory(prefix="entropy-install-test-") as directory:
            root = Path(directory)
            source = _fixture_appdir(root / "source")
            home = root / "home"
            cli = home / ".local/bin/entropy"
            cli.parent.mkdir(parents=True)
            for path in (home, home / ".local"):
                os.chmod(path, 0o755)
            launcher = home / ".local/share/entropy/app/AppRun"
            cli.symlink_to(launcher)
            inode = cli.lstat().st_ino
            installer.install_user(source, home)
            installer.install_user(source, home, replace=True)
            self.assertEqual(cli.lstat().st_ino, inode)
            self.assertEqual(os.readlink(cli), str(launcher))
            self.assertEqual(list(cli.parent.glob("entropy.backup-*")), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
