#!/usr/bin/env python3
"""Unit tests for Entropy AppDir and AppImage packaging pipeline.

Tests transactional building, deterministic layout, permission and symlink checks,
manifest validation, library closure / rpaths verification, cache rewriting,
and offline smoke execution with PATH empty.
"""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest

# Import packaging module under test
sys.path.insert(0, str(Path(__file__).resolve().parent))
import importlib

packager = importlib.import_module("package-appimage")
PackagingError = packager.PackagingError


def create_minimal_manifest(engines_dir: Path, lib_dir: Path) -> dict:
    """Create dummy engine and companion files and return a valid manifest."""
    engines_data = {}
    engine_files = {
        "ffmpeg": engines_dir / "ffmpeg",
        "ffprobe": engines_dir / "ffprobe",
        "qpdf": engines_dir / "qpdf",
        "ghostscript": engines_dir / "gs",
    }
    for kind, path in engine_files.items():
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
        # Shell script with version output
        with open(path, "w", encoding="utf-8") as f:
            f.write("#!/bin/sh\necho \"version 1.0.0\"\nexit 0\n")
        os.chmod(path, 0o755)
        sha = packager.compute_sha256(path)
        engines_data[kind] = {
            "path": f"engines/{path.name}",
            "version": "1.0.0",
            "sha256": sha,
            "license": "LGPL",
            "executable": True,
            "libraries": [],
        }

    # PDFium shared library
    pdfium_path = lib_dir / "libpdfium.so"
    pdfium_path.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
    with open(pdfium_path, "wb") as f:
        f.write(b"\x7fELFfake-pdfium-bytes")
    os.chmod(pdfium_path, 0o755)
    engines_data["pdfium"] = {
        "path": "lib/libpdfium.so",
        "version": "1.0.0",
        "sha256": packager.compute_sha256(pdfium_path),
        "license": "BSD-3-Clause",
        "executable": False,
        "libraries": [],
    }

    return {
        "schema_version": 1,
        "engines": engines_data,
        "libraries": {},
    }


def create_mock_staged_root(root_dir: Path) -> Path:
    """Populate a directory with a valid mock staged engines tree."""
    engines_dir = root_dir / "engines"
    lib_dir = root_dir / "lib"
    share_dir = root_dir / "share" / "entropy"
    share_dir.mkdir(parents=True, exist_ok=True, mode=0o755)

    manifest_data = create_minimal_manifest(engines_dir, lib_dir)
    manifest_file = share_dir / "engine-manifest.json"
    with open(manifest_file, "w", encoding="utf-8") as f:
        json.dump(manifest_data, f, indent=2)
    os.chmod(manifest_file, 0o644)

    # Licenses
    lic_dir = root_dir / "share" / "licenses" / "entropy"
    lic_dir.mkdir(parents=True, exist_ok=True, mode=0o755)
    lic_file = lic_dir / "LICENSE"
    with open(lic_file, "w", encoding="utf-8") as f:
        f.write("License test content\n")
    os.chmod(lic_file, 0o644)

    return root_dir


class TestPackageAppImage(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory(prefix="test-entropy-pkg-")
        self.tmp_path = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def test_cli_args_validation(self) -> None:
        """Verify CLI fails when mandatory arguments are missing."""
        from unittest.mock import patch
        with patch("sys.stderr"):
            with self.assertRaises(SystemExit):
                packager.parse_args([])
            with self.assertRaises(SystemExit):
                packager.parse_args(["--binary", "some/path"])
    def test_validate_no_symlinks(self) -> None:
        """Verify that any symlink inside AppDir raises PackagingError."""
        appdir = self.tmp_path / "AppDir"
        appdir.mkdir(parents=True, mode=0o755)

        target = appdir / "target.txt"
        with open(target, "w") as f:
            f.write("hello")
        os.chmod(target, 0o644)

        link = appdir / "link.txt"
        link.symlink_to(target)

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_no_symlinks_and_safety(appdir)
        self.assertIn("Symlink found", str(ctx.exception))

    def test_validate_unsafe_permissions(self) -> None:
        """Verify that group/world writable files or dirs raise PackagingError."""
        appdir = self.tmp_path / "AppDir"
        appdir.mkdir(parents=True, mode=0o755)

        unsafe_file = appdir / "file.txt"
        with open(unsafe_file, "w") as f:
            f.write("data")
        os.chmod(unsafe_file, 0o666)  # Group/world writable

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_no_symlinks_and_safety(appdir)
        self.assertIn("writable by group/world", str(ctx.exception))

    def test_validate_manifest_missing_engine(self) -> None:
        """Verify manifest missing a required engine raises PackagingError."""
        appdir = self.tmp_path / "AppDir"
        manifest_dir = appdir / "usr" / "share" / "entropy"
        manifest_dir.mkdir(parents=True, mode=0o755)

        # Missing qpdf and ghostscript
        bad_manifest = {
            "schema_version": 1,
            "engines": {"ffmpeg": {"path": "engines/ffmpeg", "sha256": "x", "executable": True}},
        }
        with open(manifest_dir / "engine-manifest.json", "w") as f:
            json.dump(bad_manifest, f)

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_manifest_and_engines(appdir)
        self.assertIn("missing from manifest", str(ctx.exception))

    def test_validate_manifest_hash_mismatch(self) -> None:
        """Verify tampered engine binary with wrong hash raises PackagingError."""
        appdir = self.tmp_path / "AppDir"
        usr_dir = appdir / "usr"
        create_mock_staged_root(usr_dir)

        # Corrupt ffmpeg content
        ffmpeg = usr_dir / "engines" / "ffmpeg"
        with open(ffmpeg, "a") as f:
            f.write("# tampered")

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_manifest_and_engines(appdir)
        self.assertIn("SHA-256 mismatch", str(ctx.exception))

    def test_validate_manifest_missing_file(self) -> None:
        """Verify manifest referencing missing engine file raises PackagingError."""
        appdir = self.tmp_path / "AppDir"
        usr_dir = appdir / "usr"
        create_mock_staged_root(usr_dir)

        # Delete ffprobe
        (usr_dir / "engines" / "ffprobe").unlink()

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_manifest_and_engines(appdir)
        self.assertIn("does not exist on disk", str(ctx.exception))

    def test_validate_manifest_executable_bit_missing(self) -> None:
        """Verify engine marked executable lacking execute bit raises PackagingError."""
        appdir = self.tmp_path / "AppDir"
        usr_dir = appdir / "usr"
        create_mock_staged_root(usr_dir)

        # Remove executable bit
        qpdf = usr_dir / "engines" / "qpdf"
        os.chmod(qpdf, 0o644)

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_manifest_and_engines(appdir)
        self.assertIn("lacks executable bits", str(ctx.exception))

    def test_gdk_pixbuf_loaders_cache_rewriting(self) -> None:
        """Verify absolute paths in loaders.cache are rewritten to bare filenames."""
        appdir = self.tmp_path / "AppDir"
        loaders_dir = appdir / "usr" / "lib" / "gdk-pixbuf-2.0" / "2.10.0" / "loaders"
        loaders_dir.mkdir(parents=True, mode=0o755)

        # Create dummy loader plugins.
        for name in ("libpixbufloader-svg.so", "libpixbufloader-bmp.so"):
            with open(loaders_dir / name, "wb") as f:
                f.write(b"fake-so")

        # Fake host cache with absolute paths
        host_cache = self.tmp_path / "host-loaders.cache"
        with open(host_cache, "w") as f:
            f.write(
                '"/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-svg.so"\n'
                '"svg" 6 "gdk-pixbuf" "SVG" "LGPL"\n'
                '"image/svg+xml" ""\n\n'
                '"/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-bmp.so"\n'
                '"bmp" 5 "gdk-pixbuf" "BMP" "LGPL"\n'
                '"image/bmp" ""\n\n'
                '"/usr/lib/x86_64-linux-gnu/gdk-pixbuf-2.0/2.10.0/loaders/libpixbufloader-unbundled.so"\n'
                '"unbundled" 4 "gdk-pixbuf" "Unbundled" "LGPL"\n'
            )

        packager.rewrite_gdk_pixbuf_loaders_cache(appdir, host_cache_override=host_cache)

        dest_cache = appdir / "usr" / "lib" / "gdk-pixbuf-2.0" / "2.10.0" / "loaders.cache"
        self.assertTrue(dest_cache.is_file())

        with open(dest_cache, "r") as f:
            content = f.read()

        # Should contain bare "libpixbufloader-svg.so"
        self.assertIn('"libpixbufloader-svg.so"', content)
        self.assertIn(
            '"image/svg+xml" ""\n\n"libpixbufloader-bmp.so"',
            content,
        )
        # Should NOT contain absolute path
        self.assertNotIn("/usr/lib", content)
        # Should omit unbundled loader
        self.assertNotIn("libpixbufloader-unbundled.so", content)

        # Validate cache paths check passes
        packager.validate_cache_paths(appdir)

    def test_validate_cache_paths_rejects_absolute_path(self) -> None:
        """Verify that absolute host paths in loaders.cache are rejected."""
        appdir = self.tmp_path / "AppDir"
        cache_dir = appdir / "usr" / "lib" / "gdk-pixbuf-2.0" / "2.10.0"
        cache_dir.mkdir(parents=True, mode=0o755)

        cache_file = cache_dir / "loaders.cache"
        with open(cache_file, "w") as f:
            f.write('"/usr/lib/x86_64-linux-gnu/loaders/libpixbufloader-svg.so"\n"svg" 6 "gdk-pixbuf"\n')

        with self.assertRaises(PackagingError) as ctx:
            packager.validate_cache_paths(appdir)
        self.assertIn("Absolute host path found in loaders.cache", str(ctx.exception))

    def test_deterministic_layout_and_permissions(self) -> None:
        """Full mock build verifies deterministic layout, regular file .DirIcon, and safe permissions."""
        staged_root = create_mock_staged_root(self.tmp_path / "staged")

        # Mock binary
        bin_dir = self.tmp_path / "bin"
        bin_dir.mkdir(parents=True, mode=0o755)
        mock_bin = bin_dir / "entropy"
        with open(mock_bin, "w") as f:
            f.write("#!/bin/sh\ncase \"$1\" in --help|-h) echo \"Usage: entropy [OPTION...]\"; exit 0 ;; *) exit 0 ;; esac\n")
        os.chmod(mock_bin, 0o755)

        # Mock AppRun
        apprun = self.tmp_path / "AppRun"
        with open(apprun, "w") as f:
            f.write("#!/bin/sh\nexport APPDIR=\"$(cd \"${0%/*}\" && pwd)\"\nexec \"${APPDIR}/usr/bin/entropy\" \"$@\"\n")
        os.chmod(apprun, 0o755)

        # Mock desktop and icon
        desktop = self.tmp_path / "io.entropy.Entropy.desktop"
        with open(desktop, "w") as f:
            f.write("[Desktop Entry]\nName=Entropy\nExec=entropy %F\nIcon=io.entropy.Entropy\n")

        icon = self.tmp_path / "io.entropy.Entropy.svg"
        with open(icon, "w") as f:
            f.write("<svg></svg>")

        output_dir = self.tmp_path / "dist"
        appdir, _ = packager.build_appdir(
            binary_path=mock_bin,
            staged_engines_dir=staged_root,
            output_dir=output_dir,
            apprun_src=apprun,
            desktop_src=desktop,
            icon_src=icon,
            source_date_epoch=1700000000,
            skip_smoke=False,
        )

        self.assertTrue(appdir.is_dir())
        self.assertTrue((appdir / "AppRun").is_file())
        self.assertTrue((appdir / "io.entropy.Entropy.desktop").is_file())
        self.assertTrue((appdir / "io.entropy.Entropy.svg").is_file())

        # .DirIcon MUST be a regular file, never a symlink
        diricon = appdir / ".DirIcon"
        self.assertTrue(diricon.is_file())
        self.assertFalse(diricon.is_symlink())

        # Subdirectories and engines
        self.assertTrue((appdir / "usr" / "bin" / "entropy").is_file())
        self.assertTrue((appdir / "usr" / "engines" / "ffmpeg").is_file())
        self.assertTrue((appdir / "usr" / "engines" / "ffprobe").is_file())
        self.assertTrue((appdir / "usr" / "engines" / "gs").is_file())
        self.assertTrue((appdir / "usr" / "engines" / "qpdf").is_file())
        self.assertTrue((appdir / "usr" / "lib" / "libpdfium.so").is_file())
        self.assertTrue((appdir / "usr" / "share" / "entropy" / "engine-manifest.json").is_file())
        self.assertTrue((appdir / "usr" / "share" / "applications" / "io.entropy.Entropy.desktop").is_file())
        self.assertTrue((appdir / "usr" / "share" / "icons" / "hicolor" / "scalable" / "apps" / "io.entropy.Entropy.svg").is_file())
        self.assertTrue((appdir / "usr" / "share" / "kio" / "servicemenus" / "entropy.desktop").is_file())
        self.assertTrue((appdir / "usr" / "share" / "kservices5" / "ServiceMenus" / "entropy.desktop").is_file())
        self.assertTrue((appdir / "usr" / "share" / "nautilus" / "scripts" / "Entropy").is_file())
        self.assertTrue((appdir / "usr" / "share" / "nautilus-scripts" / "Entropy").is_file())


        # Permissions check
        self.assertEqual(oct(stat.S_IMODE((appdir / "AppRun").stat().st_mode)), "0o755")
        self.assertEqual(oct(stat.S_IMODE((appdir / "usr" / "bin" / "entropy").stat().st_mode)), "0o755")
        self.assertEqual(oct(stat.S_IMODE(diricon.stat().st_mode)), "0o644")
        self.assertEqual(oct(stat.S_IMODE((appdir / "usr" / "share" / "entropy" / "engine-manifest.json").stat().st_mode)), "0o644")
        self.assertEqual(oct(stat.S_IMODE((appdir / "usr" / "share" / "kio" / "servicemenus" / "entropy.desktop").stat().st_mode)), "0o644")
        self.assertEqual(oct(stat.S_IMODE((appdir / "usr" / "share" / "kservices5" / "ServiceMenus" / "entropy.desktop").stat().st_mode)), "0o644")
        self.assertEqual(oct(stat.S_IMODE((appdir / "usr" / "share" / "nautilus" / "scripts" / "Entropy").stat().st_mode)), "0o755")
        self.assertEqual(oct(stat.S_IMODE((appdir / "usr" / "share" / "nautilus-scripts" / "Entropy").stat().st_mode)), "0o755")

        # Timestamp check
        self.assertEqual(int(diricon.stat().st_mtime), 1700000000)

    def test_transactional_rollback_on_failure(self) -> None:
        """Verify that failure during packaging cleans up without creating or modifying final AppDir."""
        staged_root = create_mock_staged_root(self.tmp_path / "staged")

        # Corrupt staged manifest hash so build fails during validation
        manifest_file = staged_root / "share" / "entropy" / "engine-manifest.json"
        with open(manifest_file, "r") as f:
            data = json.load(f)
        data["engines"]["ffmpeg"]["sha256"] = "0" * 64
        with open(manifest_file, "w") as f:
            json.dump(data, f)

        mock_bin = self.tmp_path / "entropy"
        with open(mock_bin, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(mock_bin, 0o755)

        apprun = self.tmp_path / "AppRun"
        with open(apprun, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(apprun, 0o755)

        desktop = self.tmp_path / "io.entropy.Entropy.desktop"
        with open(desktop, "w") as f:
            f.write("[Desktop Entry]\n")

        icon = self.tmp_path / "io.entropy.Entropy.svg"
        with open(icon, "w") as f:
            f.write("<svg></svg>")

        output_dir = self.tmp_path / "dist"
        target_appdir = output_dir / "io.entropy.Entropy.AppDir"

        with self.assertRaises(PackagingError):
            packager.build_appdir(
                binary_path=mock_bin,
                staged_engines_dir=staged_root,
                output_dir=output_dir,
                apprun_src=apprun,
                desktop_src=desktop,
                icon_src=icon,
            )

        # Destination must not exist
        self.assertFalse(target_appdir.exists())

    def test_offline_smoke_with_empty_path(self) -> None:
        """Verify offline smoke execution verifies AppRun and engines when PATH is empty."""
        appdir = self.tmp_path / "AppDir"
        appdir.mkdir(parents=True, mode=0o755)
        create_mock_staged_root(appdir / "usr")

        apprun = appdir / "AppRun"
        with open(apprun, "w") as f:
            f.write("#!/bin/sh\ncase \"$1\" in --help|-h) echo \"Usage: entropy [OPTION...]\"; exit 0 ;; *) exit 1 ;; esac\n")
        os.chmod(apprun, 0o755)

        packager.validate_offline_smoke(appdir, smoke_engines=True)

    def test_appimagetool_reproducible_call(self) -> None:
        """Verify appimagetool is invoked with SOURCE_DATE_EPOCH and --no-appstream."""
        appdir = self.tmp_path / "AppDir"
        appdir.mkdir(parents=True, mode=0o755)

        # Mock appimagetool script
        mock_tool = self.tmp_path / "mock-appimagetool"
        with open(mock_tool, "w") as f:
            f.write("""#!/bin/sh
if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
    echo "SOURCE_DATE_EPOCH not set" >&2
    exit 1
fi
if [ "$1" != "--no-appstream" ]; then
    echo "--no-appstream not passed" >&2
    exit 1
fi
# Touch output file
out="$3"
echo "#!/bin/sh" > "$out"
echo "echo 'Mock AppImage launch'" >> "$out"
chmod 755 "$out"
exit 0
""")
        os.chmod(mock_tool, 0o755)

        out_image = self.tmp_path / "Entropy-x86_64.AppImage"
        created = packager.create_appimage(
            appdir=appdir,
            output_appimage=out_image,
            appimagetool=mock_tool,
            source_date_epoch=1700000000,
        )
        self.assertTrue(created.is_file())

    def test_validate_rpaths_closure_unresolved_dependency(self) -> None:
        """Verify that an unbundled non-system dependency raises PackagingError."""
        from unittest.mock import patch
        appdir = self.tmp_path / "AppDir"
        usr_bin = appdir / "usr" / "bin"
        usr_bin.mkdir(parents=True, mode=0o755)
        fake_elf = usr_bin / "mock_elf"
        with open(fake_elf, "wb") as f:
            f.write(b"\x7fELFfake")

        with patch.object(packager, "get_elf_needed_and_rpaths", return_value=(["libmissing.so.1"], [])):
            with self.assertRaises(PackagingError) as ctx:
                packager.validate_rpaths_and_closure(appdir, packager.DEFAULT_EXCLUDED_DEPENDENCIES)
            self.assertIn("Unresolved library dependency 'libmissing.so.1'", str(ctx.exception))

    def test_validate_rpaths_closure_system_excluded(self) -> None:
        """Verify that excluded system libraries (libc, libm, ld-linux) are allowed without error."""
        from unittest.mock import patch
        appdir = self.tmp_path / "AppDir"
        usr_bin = appdir / "usr" / "bin"
        usr_bin.mkdir(parents=True, mode=0o755)
        fake_elf = usr_bin / "mock_elf"
        with open(fake_elf, "wb") as f:
            f.write(b"\x7fELFfake")

        with patch.object(packager, "get_elf_needed_and_rpaths", return_value=(["libc.so.6", "libm.so.6"], [])):
            # Should pass without raising
            packager.validate_rpaths_and_closure(appdir, packager.DEFAULT_EXCLUDED_DEPENDENCIES)

    def test_validate_rpaths_unsafe_rpath(self) -> None:
        """Verify that hardcoded host user/build directories in RPATH raise PackagingError."""
        from unittest.mock import patch
        appdir = self.tmp_path / "AppDir"
        usr_bin = appdir / "usr" / "bin"
        usr_bin.mkdir(parents=True, mode=0o755)
        fake_elf = usr_bin / "mock_elf"
        with open(fake_elf, "wb") as f:
            f.write(b"\x7fELFfake")

        with patch.object(packager, "get_elf_needed_and_rpaths", return_value=([], ["/home/builder/workspace"])):
            with self.assertRaises(PackagingError) as ctx:
                packager.validate_rpaths_and_closure(appdir, packager.DEFAULT_EXCLUDED_DEPENDENCIES)
            self.assertIn("unsafe hardcoded external RPATH", str(ctx.exception))

    def test_no_engine_path_discovery(self) -> None:
        """Verify that engines are never discovered from PATH or downloaded if staged dir missing."""
        mock_bin = self.tmp_path / "entropy"
        with open(mock_bin, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(mock_bin, 0o755)

        output_dir = self.tmp_path / "dist"
        non_existent_staged = self.tmp_path / "does-not-exist"

        with self.assertRaises(PackagingError) as ctx:
            packager.build_appdir(
                binary_path=mock_bin,
                staged_engines_dir=non_existent_staged,
                output_dir=output_dir,
            )
        self.assertIn("does not exist", str(ctx.exception))


    def test_dolphin_and_nautilus_integration_artifacts_and_permissions(self) -> None:
        """Verify that Dolphin service menus and Nautilus scripts are packaged into standard usr/share locations."""
        staged_root = create_mock_staged_root(self.tmp_path / "staged")
        bin_dir = self.tmp_path / "bin"
        bin_dir.mkdir(parents=True, mode=0o755)
        mock_bin = bin_dir / "entropy"
        with open(mock_bin, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(mock_bin, 0o755)

        apprun = self.tmp_path / "AppRun"
        with open(apprun, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(apprun, 0o755)

        desktop = self.tmp_path / "io.entropy.Entropy.desktop"
        with open(desktop, "w") as f:
            f.write("[Desktop Entry]\nName=Entropy\nExec=entropy %F\nIcon=io.entropy.Entropy\n")

        icon = self.tmp_path / "io.entropy.Entropy.svg"
        with open(icon, "w") as f:
            f.write("<svg></svg>")

        output_dir = self.tmp_path / "dist"
        appdir, _ = packager.build_appdir(
            binary_path=mock_bin,
            staged_engines_dir=staged_root,
            output_dir=output_dir,
            apprun_src=apprun,
            desktop_src=desktop,
            icon_src=icon,
            skip_smoke=True,
        )

        kio_dest = appdir / "usr" / "share" / "kio" / "servicemenus" / "entropy.desktop"
        kf5_dest = appdir / "usr" / "share" / "kservices5" / "ServiceMenus" / "entropy.desktop"
        nautilus_dest = appdir / "usr" / "share" / "nautilus" / "scripts" / "Entropy"
        nautilus_legacy_dest = appdir / "usr" / "share" / "nautilus-scripts" / "Entropy"

        for path in (kio_dest, kf5_dest, nautilus_dest, nautilus_legacy_dest):
            self.assertTrue(path.is_file(), f"Artifact missing: {path}")
            self.assertFalse(path.is_symlink(), f"Artifact must not be symlink: {path}")

        self.assertEqual(oct(stat.S_IMODE(kio_dest.stat().st_mode)), "0o644")
        self.assertEqual(oct(stat.S_IMODE(kf5_dest.stat().st_mode)), "0o644")
        self.assertEqual(oct(stat.S_IMODE(nautilus_dest.stat().st_mode)), "0o755")
        self.assertEqual(oct(stat.S_IMODE(nautilus_legacy_dest.stat().st_mode)), "0o755")

    def test_dolphin_service_menu_syntax_and_action_commands(self) -> None:
        """Validate Dolphin service menu standard KF5/KF6 syntax, %F multi-file, and fallback labels."""
        repo_root = Path(__file__).resolve().parents[1]
        kio_file = repo_root / "packaging" / "kio-servicemenus" / "entropy.desktop"
        self.assertTrue(kio_file.is_file())

        content = kio_file.read_text(encoding="utf-8")
        lines = [line.strip() for line in content.splitlines() if line.strip() and not line.startswith("#")]

        # Parse desktop sections
        sections: dict[str, dict[str, str]] = {}
        curr_section = None
        for line in lines:
            if line.startswith("[") and line.endswith("]"):
                curr_section = line[1:-1]
                sections[curr_section] = {}
            elif "=" in line and curr_section:
                key, val = line.split("=", 1)
                sections[curr_section][key.strip()] = val.strip()

        self.assertIn("Desktop Entry", sections)
        main_entry = sections["Desktop Entry"]
        self.assertEqual(main_entry.get("Type"), "Service")
        self.assertEqual(main_entry.get("X-KDE-ServiceTypes"), "KonqPopupMenu/Plugin")

        # Must support both files and directories
        mimes = main_entry.get("MimeType", "")
        self.assertIn("all/allfiles", mimes)
        self.assertIn("inode/directory", mimes)

        # Must define actions
        actions = main_entry.get("Actions", "")
        self.assertIn("ConversionWheel", actions)
        self.assertIn("ToolsWheel", actions)
        self.assertIn("ActionsWheel", actions)

        # Submenu label must use fallback / native action and must NOT claim global drag
        submenu = main_entry.get("X-KDE-Submenu", "")
        self.assertTrue("Fallback" in submenu or "Native Action" in submenu)
        self.assertNotIn("drag", submenu.lower())

        # Check action definitions
        expected_actions = {
            "Desktop Action ConversionWheel": "conversion",
            "Desktop Action ToolsWheel": "tools",
            "Desktop Action ActionsWheel": "actions",
        }
        for sec_name, category in expected_actions.items():
            self.assertIn(sec_name, sections)
            act = sections[sec_name]
            exec_cmd = act.get("Exec", "")
            self.assertTrue(
                "@ENTROPY_EXEC@" in exec_cmd or "entropy" in exec_cmd.lower(),
                f"Action Exec must reference @ENTROPY_EXEC@ placeholder or entropy, got: {exec_cmd}",
            )
            self.assertIn("--overlay", exec_cmd)
            self.assertIn(f"--wheel {category}", exec_cmd)
            self.assertIn("%F", exec_cmd)

            # Name label must explicitly indicate fallback and not claim modifier drag
            name = act.get("Name", "")
            self.assertTrue("Fallback" in name or "Native Action" in name)
            self.assertNotIn("drag", name.lower())
            self.assertNotIn("(Shift)", name)
            self.assertNotIn("(Ctrl)", name)
            self.assertNotIn("(Alt)", name)

    def test_apprun_install_service_menus_reaches_binary(self) -> None:
        """Verify AppRun executes bundled binary when --install-service-menus is invoked."""
        repo_root = Path(__file__).resolve().parents[1]
        apprun_source = repo_root / "packaging" / "appimage" / "AppRun"
        self.assertTrue(apprun_source.is_file())

        appdir = self.tmp_path / "AppRunTestAppDir"
        usr_bin = appdir / "usr" / "bin"
        usr_bin.mkdir(parents=True, mode=0o755)

        apprun_dest = appdir / "AppRun"
        shutil.copyfile(apprun_source, apprun_dest)
        os.chmod(apprun_dest, 0o755)

        # Create mock entropy binary that records sys.argv into a file
        log_file = self.tmp_path / "apprun_call.json"
        mock_entropy = usr_bin / "entropy"
        with open(mock_entropy, "w", encoding="utf-8") as f:
            f.write(f"""#!/usr/bin/env python3
import sys, json
with open({json.dumps(str(log_file))}, "w", encoding="utf-8") as out:
    json.dump({{"argv": sys.argv}}, out)
sys.exit(0)
""")
        os.chmod(mock_entropy, 0o755)

        env = os.environ.copy()
        env["APPDIR"] = str(appdir)
        proc = subprocess.run(
            [str(apprun_dest), "--install-service-menus"],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"AppRun failed: {proc.stderr}")
        self.assertTrue(log_file.is_file())
        with open(log_file, "r", encoding="utf-8") as f:
            data = json.load(f)
        self.assertEqual(data["argv"][1:], ["--install-service-menus"])

    def test_argument_preservation_spaces_and_unicode(self) -> None:
        """Verify AppRun and Nautilus script preserve separate argument boundaries for spaces and Unicode."""
        repo_root = Path(__file__).resolve().parents[1]

        # 1. Test AppRun preserves spaces and Unicode
        appdir = self.tmp_path / "AppRunArgsDir"
        usr_bin = appdir / "usr" / "bin"
        usr_bin.mkdir(parents=True, mode=0o755)

        apprun_dest = appdir / "AppRun"
        shutil.copyfile(repo_root / "packaging" / "appimage" / "AppRun", apprun_dest)
        os.chmod(apprun_dest, 0o755)

        log_file = self.tmp_path / "apprun_args.json"
        mock_entropy = usr_bin / "entropy"
        with open(mock_entropy, "w", encoding="utf-8") as f:
            f.write(f"""#!/usr/bin/env python3
import sys, json
with open({json.dumps(str(log_file))}, "w", encoding="utf-8") as out:
    json.dump({{"argv": sys.argv[1:]}}, out)
sys.exit(0)
""")
        os.chmod(mock_entropy, 0o755)

        test_args = [
            "--overlay",
            "--wheel",
            "conversion",
            "--",
            "file with spaces.png",
            "путь/к/файлу с пробелами.pdf",
            "中文 测试/图片.jpg",
            "special chars & 'quotes' !.txt",
        ]

        env = os.environ.copy()
        env["APPDIR"] = str(appdir)
        proc = subprocess.run(
            [str(apprun_dest)] + test_args,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"AppRun failed: {proc.stderr}")
        self.assertTrue(log_file.is_file())
        with open(log_file, "r", encoding="utf-8") as f:
            result = json.load(f)
        self.assertEqual(result["argv"], test_args)

        # 2. Test Nautilus script preserves spaces and Unicode
        nautilus_script = repo_root / "packaging" / "nautilus-scripts" / "Entropy"
        self.assertTrue(nautilus_script.is_file())

        nautilus_log = self.tmp_path / "nautilus_args.json"
        temp_bin_dir = self.tmp_path / "path_bin"
        temp_bin_dir.mkdir(parents=True, mode=0o755)
        path_mock_entropy = temp_bin_dir / "entropy"
        with open(path_mock_entropy, "w", encoding="utf-8") as f:
            f.write(f"""#!/usr/bin/env python3
import sys, json
with open({json.dumps(str(nautilus_log))}, "w", encoding="utf-8") as out:
    json.dump({{"argv": sys.argv[1:]}}, out)
sys.exit(0)
""")
        os.chmod(path_mock_entropy, 0o755)

        nautilus_test_files = [
            "path with spaces/image 1.png",
            "документ/с/пробелами и кириллицей.pdf",
            "日本語のファイル (Unicode).txt",
        ]
        nautilus_env = os.environ.copy()
        nautilus_env["PATH"] = f"{temp_bin_dir}:{nautilus_env.get('PATH', '')}"

        nproc = subprocess.run(
            [str(nautilus_script)] + nautilus_test_files,
            env=nautilus_env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(nproc.returncode, 0, f"Nautilus script failed: {nproc.stderr}")
        self.assertTrue(nautilus_log.is_file())
        with open(nautilus_log, "r", encoding="utf-8") as f:
            n_result = json.load(f)
        expected_nautilus_argv = ["--overlay", "--"] + nautilus_test_files
        self.assertEqual(n_result["argv"], expected_nautilus_argv)

if __name__ == "__main__":
    unittest.main()
