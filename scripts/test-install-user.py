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
    return appdir


class UserInstallerTests(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main(verbosity=2)
