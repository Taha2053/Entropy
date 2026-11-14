#!/usr/bin/env python3
"""Install a verified Entropy AppDir for one desktop user.

The installer copies an already-built AppDir into a stable per-user location,
then installs launcher, icon, autostart, Dolphin, and Nautilus integration files.
Source and copied AppDirs must be link-free and not group/world writable,
including their roots. Existing installations and CLI launchers are refused
unless --replace is explicit; replacements preserve timestamped backups.
An exact existing CLI symlink to the installed AppRun is left unchanged.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shlex
import shutil
import stat
import tempfile
import time
from typing import Iterable

APP_ID = "io.entropy.Entropy"
APP_DIR_NAME = "app"
MAX_MANIFEST_BYTES = 8 * 1024 * 1024
RESOURCE_PREFIXES = ("share/ghostscript/", "engines/libreoffice/", "share/entropy/fonts/")
PRIVATE_RUNTIME_TREES = (
    "lib/engine-libraries", "lib/heif/plugins", "share/ghostscript",
    "engines/libreoffice", "share/entropy/fonts",
)
OFFICE_REQUIRED_RESOURCES = tuple(
    f"engines/libreoffice/program/{name}"
    for name in ("fundamentalrc", "unorc", "bootstraprc", "sofficerc", "services.rdb", "types.rdb")
)
FONT_SUFFIXES = {".ttf", ".ttc", ".otf", ".otc", ".woff", ".woff2", ".pfa", ".pfb"}


class InstallError(RuntimeError):
    """A user-install validation or publication failure."""


@dataclass(frozen=True)
class InstallResult:
    install_root: Path
    desktop_entry: Path
    autostart_entry: Path | None
    service_menu: Path
    backup_root: Path | None


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _safe_manifest_path(root: Path, value: object) -> Path:
    if not isinstance(value, str) or not value or "\0" in value:
        raise InstallError("Engine manifest contains an empty or non-string path")
    relative = PurePosixPath(value)
    if relative.is_absolute() or ".." in relative.parts or relative.as_posix() != value or value == ".":
        raise InstallError(f"Engine manifest contains unsafe path: {value!r}")
    resolved = root
    for part in ("", *relative.parts):
        resolved /= part
        try:
            mode = resolved.lstat().st_mode
        except OSError as error:
            raise InstallError(f"Engine manifest file is missing or unsafe: {value}") from error
        if stat.S_ISLNK(mode) or mode & 0o022:
            raise InstallError(f"Engine manifest path is unsafe: {value}")
        if resolved != root.joinpath(*relative.parts) and not stat.S_ISDIR(mode):
            raise InstallError(f"Engine manifest ancestor is unsafe: {value}")
    if not stat.S_ISREG(mode):
        raise InstallError(f"Engine manifest file is missing or unsafe: {value}")
    return resolved


def validate_appdir(appdir: Path) -> None:
    """Reject unsafe content and verify manifest files and private runtime inventories."""
    try:
        root_mode = appdir.lstat().st_mode
    except OSError as error:
        raise InstallError(f"AppDir root is unreadable: {appdir}: {error}") from error
    if not stat.S_ISDIR(root_mode):
        raise InstallError(f"AppDir root is not a regular directory: {appdir}")
    if root_mode & 0o022:
        raise InstallError(f"AppDir root is writable by group/world: {appdir}")

    def walk_error(error: OSError) -> None:
        raise InstallError(f"AppDir traversal failed: {error}") from error

    for root, directories, files in os.walk(appdir, onerror=walk_error):
        for names, is_directory in ((directories, True), (files, False)):
            for name in names:
                candidate = Path(root) / name
                mode = candidate.lstat().st_mode
                expected_type = stat.S_ISDIR if is_directory else stat.S_ISREG
                if not expected_type(mode):
                    kind = "non-directory entry" if is_directory else "non-regular file entry"
                    raise InstallError(f"AppDir contains {kind}: {candidate}")
                if mode & 0o022:
                    raise InstallError(f"AppDir entry is writable by group/world: {candidate}")

    required = [
        appdir / "AppRun",
        appdir / f"{APP_ID}.desktop",
        appdir / f"{APP_ID}.svg",
        appdir / "usr/bin/entropy",
        appdir / "usr/share/entropy/engine-manifest.json",
        appdir / "usr/share/kio/servicemenus/entropy.desktop",
    ]
    missing = [str(path) for path in required if not path.is_file()]
    if missing:
        raise InstallError("AppDir is incomplete; missing: " + ", ".join(missing))
    if not os.access(appdir / "AppRun", os.X_OK):
        raise InstallError("AppDir AppRun is not executable")
    if not os.access(appdir / "usr/bin/entropy", os.X_OK):
        raise InstallError("AppDir Entropy binary is not executable")

    manifest_path = appdir / "usr/share/entropy/engine-manifest.json"
    if manifest_path.stat().st_size > MAX_MANIFEST_BYTES:
        raise InstallError("Engine manifest exceeds the 8 MiB install limit")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise InstallError(f"Engine manifest is unreadable: {error}") from error
    if not isinstance(manifest, dict) or manifest.get("schema_version") != 1:
        raise InstallError("Engine manifest schema_version must be 1")

    sections = {}
    for section in ("engines", "libraries", "resources"):
        entries = manifest.get(section, {})
        if not isinstance(entries, dict):
            raise InstallError(f"Engine manifest {section} must be an object")
        sections[section] = entries
    records: Iterable[tuple[str, object]] = [
        *sections["engines"].items(),
        *((name, {**info, "path": name} if isinstance(info, dict) else info)
          for section in ("libraries", "resources")
          for name, info in sections[section].items()),
    ]
    seen = 0
    for name, raw_info in records:
        if not isinstance(raw_info, dict):
            raise InstallError(f"Engine manifest entry {name!r} is not an object")
        file_path = _safe_manifest_path(appdir / "usr", raw_info.get("path"))
        expected = raw_info.get("sha256")
        if not isinstance(expected, str) or len(expected) != 64 or any(c not in "0123456789abcdefABCDEF" for c in expected):
            raise InstallError(f"Engine manifest entry {name!r} has no valid SHA-256")
        actual = _sha256(file_path)
        if actual != expected.lower():
            raise InstallError(
                f"Engine manifest checksum mismatch for {name!r}: expected {expected}, got {actual}"
            )
        seen += 1
    if seen == 0:
        raise InstallError("Engine manifest contains no protected files")
    for relative in sections["resources"]:
        if not relative.startswith(RESOURCE_PREFIXES):
            raise InstallError(f"Unexpected runtime resource path: {relative!r}")
        resource = _safe_manifest_path(appdir / "usr", relative)
        with resource.open("rb") as handle:
            is_elf = handle.read(4) == b"\x7fELF"
        if relative in sections["libraries"] or any(
            info.get("path") == relative for info in sections["engines"].values()
        ) or is_elf:
            raise InstallError(f"Binary/resource inventory overlap: {relative!r}")
    for info in sections["engines"].values():
        if "executable" in info and not isinstance(info["executable"], bool):
            raise InstallError("Engine manifest executable must be a boolean")
        if info.get("executable") and not _safe_manifest_path(appdir / "usr", info.get("path")).stat().st_mode & 0o111:
            raise InstallError(f"Engine marked executable lacks executable bits: {info.get('path')!r}")
        if not isinstance(info.get("libraries", []), list) or any(
            not isinstance(relative, str) for relative in info.get("libraries", [])
        ):
            raise InstallError("Engine manifest libraries must be a string array")
        for relative in info.get("libraries", []):
            if relative not in sections["libraries"]:
                raise InstallError(f"Companion library has no checksum entry: {relative!r}")
    protected = sections["libraries"].keys() | sections["resources"].keys() | {
        info["path"] for info in sections["engines"].values()
    }
    for relative in PRIVATE_RUNTIME_TREES:
        directory = appdir / "usr" / relative
        if directory.exists():
            for candidate in directory.rglob("*"):
                if candidate.is_file() and candidate.relative_to(appdir / "usr").as_posix() not in protected:
                    raise InstallError(f"Unlisted private runtime file: {candidate}")
    resources = sections["resources"]
    if "ghostscript" in sections["engines"] and (
        "share/ghostscript/Resource/Init/gs_init.ps" not in resources
        or not any(path.startswith("share/ghostscript/Resource/Font/") for path in resources)
        or not any(path.startswith("share/ghostscript/iccprofiles/") for path in resources)
    ):
        raise InstallError("Ghostscript runtime resource inventory is incomplete")
    if "libreoffice" in sections["engines"] and (
        any(path not in resources for path in OFFICE_REQUIRED_RESOURCES)
        or not any(path.startswith("engines/libreoffice/share/registry/")
                   and PurePosixPath(path).suffix in {".xcu", ".xcd"} for path in resources)
        or "share/entropy/fonts/fonts.conf" not in resources
        or not any(path.startswith("share/entropy/fonts/")
                   and PurePosixPath(path).suffix.lower() in FONT_SUFFIXES for path in resources)
    ):
        raise InstallError("LibreOffice runtime resource inventory is incomplete")


def _desktop_exec(path: Path) -> str:
    value = str(path)
    if not value or any(character in value for character in "\n\r\0") or "=" in value:
        raise InstallError("Launcher path cannot be represented in a desktop entry")
    reserved = set(" \t\"\\'<>~|&;$*?#()`%")
    if not any(character in reserved for character in value):
        return value
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\\\"')
        .replace("%", "%%")
        .replace("$", "\\$")
        .replace("`", "\\`")
    )
    return f'"{escaped}"'


def _rewrite_desktop_entry(template: str, launcher: Path) -> str:
    command = _desktop_exec(launcher)
    output: list[str] = []
    replaced_exec = False
    for line in template.splitlines():
        if line.startswith("Exec=entropy"):
            line = f"Exec={command}{line[len('Exec=entropy'):]}"
            replaced_exec = True
        elif line.startswith("TryExec="):
            line = f"TryExec={launcher.resolve()}"
        output.append(line)
    if not replaced_exec:
        raise InstallError("Desktop entry has no Entropy Exec line")
    return "\n".join(output) + "\n"


def _rewrite_service_menu(template: str, launcher: Path) -> str:
    command = _desktop_exec(launcher)
    if "@ENTROPY_EXEC@" in template:
        return template.replace("@ENTROPY_EXEC@", command)
    if "Exec=entropy " in template:
        return template.replace("Exec=entropy ", f"Exec={command} ")
    raise InstallError("Dolphin ServiceMenu has no launcher placeholder")


def _rewrite_nautilus_script(template: str, launcher: Path) -> str:
    command = shlex.quote(str(launcher))
    if "@ENTROPY_EXEC@" in template:
        return template.replace("@ENTROPY_EXEC@", command)
    if "exec entropy " in template:
        return template.replace("exec entropy ", f"exec {command} ")
    raise InstallError("Nautilus script has no launcher placeholder")


def _backup_path(path: Path, suffix: str) -> Path:
    candidate = path.with_name(f"{path.name}.backup-{suffix}")
    counter = 1
    while os.path.lexists(candidate):
        candidate = path.with_name(f"{path.name}.backup-{suffix}-{counter}")
        counter += 1
    return candidate


def _publish_file(path: Path, content: bytes, mode: int, replace: bool, suffix: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    if path.exists():
        if path.is_symlink() or not path.is_file():
            raise InstallError(f"Refusing to replace non-regular integration path: {path}")
        if path.read_bytes() == content:
            os.chmod(path, mode)
            return
        if not replace:
            raise InstallError(f"Integration file already exists; use --replace: {path}")
        backup = _backup_path(path, suffix)
        if os.path.lexists(backup) and os.path.islink(backup):
            os.unlink(backup)
        shutil.copy2(path, backup, follow_symlinks=False)

    descriptor, temporary_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temporary, mode)
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def _validate_cli_link(path: Path, launcher: Path, replace: bool) -> bool:
    """Only the exact launcher symlink is an idempotent existing CLI entry."""
    if not os.path.lexists(path):
        return False
    if path.is_symlink() and os.readlink(path) == str(launcher):
        return True
    if not path.is_symlink() and not path.is_file():
        raise InstallError(f"Refusing to replace non-file CLI launcher: {path}")
    if not replace:
        raise InstallError(f"CLI launcher already exists; use --replace: {path}")
    return False


def _publish_cli_link(path: Path, launcher: Path, replace: bool, suffix: str) -> None:
    """Preserve replaced files or links without overwriting a backup collision."""
    if _validate_cli_link(path, launcher, replace):
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    if not os.path.lexists(path):
        path.symlink_to(launcher)
        return
    with tempfile.TemporaryDirectory(prefix=f".{path.name}.", dir=path.parent) as directory:
        temporary = Path(directory) / path.name
        temporary.symlink_to(launcher)
        while True:
            backup = _backup_path(path, suffix)
            try:
                os.link(path, backup, follow_symlinks=False)
                break
            except FileExistsError:
                continue
        os.replace(temporary, path)


def _ensure_trusted_parent(directory: Path) -> None:
    """Create missing directories 0755 regardless of umask and reject ancestors the runtime
    bundle check refuses (group/world-writable without sticky bit, setuid/setgid, foreign owner)."""
    missing = [path for path in (directory, *directory.parents) if not os.path.lexists(path)]
    existing = directory.parents[len(missing) - 1] if missing else directory
    for path in (existing, *existing.parents):
        info = path.lstat()
        if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
            raise InstallError(f"Install path ancestor is not a real directory: {path}")
        mode = stat.S_IMODE(info.st_mode)
        if (
            info.st_uid not in (0, os.geteuid())
            or (mode & 0o022 and not mode & stat.S_ISVTX)
            or mode & 0o6000
        ):
            raise InstallError(
                f"Install path ancestor {path} (mode {mode:o}) is writable by other users or "
                "not owned by you or root; Entropy refuses to load engines beneath it. "
                "Fix it (e.g. chmod go-w) or choose --install-root elsewhere."
            )
    for path in reversed(missing):
        path.mkdir(mode=0o755)
        os.chmod(path, 0o755)


def _copy_and_publish_appdir(
    source: Path, destination: Path, replace: bool, suffix: str
) -> Path | None:
    _ensure_trusted_parent(destination.parent)
    if destination.exists():
        if destination.is_symlink() or not destination.is_dir():
            raise InstallError(f"Refusing to replace non-directory install path: {destination}")
        if not replace:
            raise InstallError(f"Entropy is already installed at {destination}; use --replace")
    staging_parent = Path(
        tempfile.mkdtemp(prefix=f".{destination.name}.stage-", dir=destination.parent)
    )
    staged = staging_parent / destination.name
    backup: Path | None = None
    try:
        shutil.copytree(source, staged, symlinks=True)
        validate_appdir(staged)
        if destination.exists():
            backup = _backup_path(destination, suffix)
            os.replace(destination, backup)
        try:
            os.replace(staged, destination)
        except BaseException:
            if backup is not None and not destination.exists():
                os.replace(backup, destination)
            raise
    finally:
        shutil.rmtree(staging_parent, ignore_errors=True)
    return backup


def install_user(
    source_appdir: Path,
    home: Path,
    install_root: Path | None = None,
    *,
    replace: bool = False,
    autostart: bool = True,
    xdg_data_home: Path | None = None,
    xdg_config_home: Path | None = None,
) -> InstallResult:
    source = source_appdir.expanduser()
    validate_appdir(source)
    source = source.resolve()
    home = home.expanduser().resolve()
    data_home = (xdg_data_home or home / ".local/share").expanduser().resolve()
    config_home = (xdg_config_home or home / ".config").expanduser().resolve()
    install_root = (
        install_root.expanduser().resolve()
        if install_root is not None
        else data_home / "entropy" / APP_DIR_NAME
    )
    if (
        install_root == source
        or source in install_root.parents
        or install_root in source.parents
    ):
        raise InstallError("Install source and destination must not contain each other")
    if not (install_root.is_relative_to(home) or install_root.is_relative_to(data_home)):
        raise InstallError(
            "Install destination must reside within the target user home or data directory"
        )

    suffix = time.strftime("%Y%m%d-%H%M%S", time.localtime())
    cli_link = home / ".local/bin/entropy"
    _validate_cli_link(cli_link, install_root / "AppRun", replace)
    backup = _copy_and_publish_appdir(source, install_root, replace, suffix)

    launcher = install_root / "AppRun"
    desktop_template = (install_root / f"{APP_ID}.desktop").read_text(encoding="utf-8")
    desktop_content = _rewrite_desktop_entry(desktop_template, launcher).encode()
    desktop_entry = data_home / "applications" / f"{APP_ID}.desktop"
    _publish_file(desktop_entry, desktop_content, 0o644, replace, suffix)

    icon_source = install_root / f"{APP_ID}.svg"
    icon_destination = data_home / "icons/hicolor/scalable/apps" / f"{APP_ID}.svg"
    _publish_file(icon_destination, icon_source.read_bytes(), 0o644, replace, suffix)

    service_template = (
        install_root / "usr/share/kio/servicemenus/entropy.desktop"
    ).read_text(encoding="utf-8")
    service_content = _rewrite_service_menu(service_template, launcher).encode()
    service_menu = data_home / "kio/servicemenus/entropy.desktop"
    _publish_file(service_menu, service_content, 0o644, replace, suffix)
    _publish_file(
        data_home / "kservices5/ServiceMenus/entropy.desktop",
        service_content,
        0o644,
        replace,
        suffix,
    )

    nautilus_template_path = install_root / "usr/share/nautilus/scripts/Entropy"
    if not nautilus_template_path.is_file():
        nautilus_template_path = install_root / "usr/share/nautilus-scripts/Entropy"
    if nautilus_template_path.is_file():
        nautilus_content = _rewrite_nautilus_script(
            nautilus_template_path.read_text(encoding="utf-8"), launcher
        ).encode()
        _publish_file(
            data_home / "nautilus/scripts/Entropy",
            nautilus_content,
            0o755,
            replace,
            suffix,
        )

    autostart_entry: Path | None = None
    if autostart:
        autostart_entry = config_home / "autostart" / f"{APP_ID}.desktop"
        autostart_content = (
            "[Desktop Entry]\n"
            "Type=Application\n"
            "Name=Entropy\n"
            "Comment=Run the local Entropy file-action wheel\n"
            f"Exec={_desktop_exec(launcher)} --daemon\n"
            f"Icon={APP_ID}\n"
            "Terminal=false\n"
            "NoDisplay=true\n"
            "X-GNOME-Autostart-enabled=true\n"
        ).encode()
        _publish_file(autostart_entry, autostart_content, 0o600, replace, suffix)

    _publish_cli_link(cli_link, launcher, replace, suffix)

    return InstallResult(
        install_root=install_root,
        desktop_entry=desktop_entry,
        autostart_entry=autostart_entry,
        service_menu=service_menu,
        backup_root=backup,
    )


def _default_paths(home: Path) -> tuple[Path, Path, Path]:
    data_home = Path(os.environ.get("XDG_DATA_HOME", home / ".local/share"))
    config_home = Path(os.environ.get("XDG_CONFIG_HOME", home / ".config"))
    return data_home, config_home, data_home / "entropy" / APP_DIR_NAME


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Install a verified Entropy AppDir for the current desktop user."
    )
    parser.add_argument("--appdir", required=True, type=Path, help="Built Entropy AppDir")
    parser.add_argument("--home", type=Path, default=Path.home(), help=argparse.SUPPRESS)
    parser.add_argument("--install-root", type=Path, default=None)
    parser.add_argument("--xdg-data-home", type=Path, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--xdg-config-home", type=Path, default=None, help=argparse.SUPPRESS)
    parser.add_argument(
        "--replace",
        action="store_true",
        help="Replace an existing install after preserving timestamped backups.",
    )
    parser.add_argument(
        "--no-autostart",
        action="store_true",
        help="Do not create the per-user login autostart entry.",
    )
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    try:
        result = install_user(
            args.appdir,
            args.home,
            args.install_root,
            replace=args.replace,
            autostart=not args.no_autostart,
            xdg_data_home=args.xdg_data_home,
            xdg_config_home=args.xdg_config_home,
        )
    except (InstallError, OSError) as error:
        print(f"Entropy install failed: {error}", file=os.sys.stderr)
        return 1

    print(f"Installed Entropy AppDir: {result.install_root}")
    print(f"Installed application launcher: {result.desktop_entry}")
    print(f"Installed Dolphin integration: {result.service_menu}")
    if result.autostart_entry is not None:
        print(f"Enabled login autostart: {result.autostart_entry}")
    if result.backup_root is not None:
        print(f"Preserved previous install: {result.backup_root}")
    print(f"Start now: {result.install_root / 'AppRun'} --daemon")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
