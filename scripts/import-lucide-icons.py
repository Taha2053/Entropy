#!/usr/bin/env python3
"""Imports official Lucide vector icons into Entropy's bundled asset directories.

Sources official SVGs from the lucide-static distribution, maps them to Entropy's
symbolic naming scheme, and keeps data/entropy.gresource.xml synchronized.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys

REPO_ROOT = Path(__file__).resolve().parent.parent
ICONS_DIR = REPO_ROOT / "data" / "icons"
WHEEL_DIR = ICONS_DIR / "wheel"
UI_DIR = ICONS_DIR / "ui"
RESOURCE_XML = REPO_ROOT / "data" / "entropy.gresource.xml"

# Wheel operation mapping: (Entropy symbolic name, Official Lucide icon name)
WHEEL_ICONS: dict[str, str] = {
    "entropy-convert-symbolic.svg": "refresh-cw.svg",
    "entropy-compress-symbolic.svg": "minimize-2.svg",
    "entropy-resize-symbolic.svg": "maximize-2.svg",
    "entropy-crop-symbolic.svg": "crop.svg",
    "entropy-rotate-symbolic.svg": "rotate-cw.svg",
    "entropy-trim-symbolic.svg": "scissors.svg",
    "entropy-metadata-symbolic.svg": "tag.svg",
    "entropy-pdf-symbolic.svg": "file-text.svg",
    "entropy-archive-symbolic.svg": "archive.svg",
    "entropy-inspect-symbolic.svg": "eye.svg",
    "entropy-duplicate-symbolic.svg": "copy-plus.svg",
    "entropy-copy-symbolic.svg": "copy.svg",
    "entropy-move-symbolic.svg": "folder-input.svg",
    "entropy-path-symbolic.svg": "link-2.svg",
    "entropy-search-symbolic.svg": "search.svg",
    "entropy-rename-symbolic.svg": "pencil.svg",
    "entropy-more-symbolic.svg": "more-horizontal.svg",
}

# UI and window controls mapping: (Entropy symbolic name, Official Lucide icon name)
UI_ICONS: dict[str, str] = {
    "entropy-settings-symbolic.svg": "settings.svg",
    "entropy-history-symbolic.svg": "history.svg",
    "entropy-general-symbolic.svg": "sliders.svg",
    "entropy-wheel-symbolic.svg": "disc.svg",
    "entropy-shortcuts-symbolic.svg": "keyboard.svg",
    "entropy-output-symbolic.svg": "folder.svg",
    "entropy-advanced-symbolic.svg": "wrench.svg",
    "entropy-add-symbolic.svg": "plus.svg",
    "entropy-undo-symbolic.svg": "undo-2.svg",
    "entropy-redo-symbolic.svg": "redo-2.svg",
    "entropy-trash-symbolic.svg": "trash-2.svg",
    "entropy-export-symbolic.svg": "download.svg",
    "entropy-fullscreen-symbolic.svg": "maximize.svg",
    "entropy-close-symbolic.svg": "x.svg",
}


def ensure_lucide_package() -> Path:
    """Ensure lucide-static is downloaded in a temporary cache."""
    cache_dir = Path("/tmp/entropy-lucide-cache")
    icons_src = cache_dir / "node_modules" / "lucide-static" / "icons"
    if icons_src.is_dir():
        return icons_src

    cache_dir.mkdir(parents=True, exist_ok=True)
    print("Fetching official lucide-static package via bun...", file=sys.stderr)
    subprocess.run(["bun", "add", "lucide-static@1.70.0"], cwd=cache_dir, check=True)
    if not icons_src.is_dir():
        raise RuntimeError(f"Expected Lucide icons directory at {icons_src}")
    return icons_src


def import_icons(source_dir: Path) -> None:
    WHEEL_DIR.mkdir(parents=True, exist_ok=True)
    UI_DIR.mkdir(parents=True, exist_ok=True)

    for target_name, src_name in WHEEL_ICONS.items():
        src_file = source_dir / src_name
        dest_file = WHEEL_DIR / target_name.replace("entropy-", "")
        if not src_file.is_file():
            raise FileNotFoundError(f"Missing upstream Lucide icon: {src_file}")
        shutil.copyfile(src_file, dest_file)
        print(f"Imported wheel icon: {src_name} -> {dest_file.name}")

    for target_name, src_name in UI_ICONS.items():
        src_file = source_dir / src_name
        dest_file = UI_DIR / target_name.replace("entropy-", "")
        if not src_file.is_file():
            raise FileNotFoundError(f"Missing upstream Lucide icon: {src_file}")
        shutil.copyfile(src_file, dest_file)
        print(f"Imported UI icon: {src_name} -> {dest_file.name}")


def generate_gresource_xml() -> None:
    lines = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        '<gresources>',
        '  <gresource prefix="/io/entropy/Entropy/icons/scalable/actions">',
    ]

    for target_name in sorted(WHEEL_ICONS.keys()):
        alias = target_name
        path = f"icons/wheel/{target_name.replace('entropy-', '')}"
        lines.append(f'    <file alias="{alias}">{path}</file>')

    for target_name in sorted(UI_ICONS.keys()):
        alias = target_name
        path = f"icons/ui/{target_name.replace('entropy-', '')}"
        lines.append(f'    <file alias="{alias}">{path}</file>')

    lines.append('  </gresource>')
    lines.append('  <gresource prefix="/io/entropy/Entropy/icons/scalable/apps">')
    lines.append('    <file alias="io.entropy.Entropy.svg">icons/io.entropy.Entropy.svg</file>')
    lines.append('  </gresource>')
    lines.append('</gresources>')
    lines.append('')

    RESOURCE_XML.write_text("\n".join(lines), encoding="utf-8")
    print(f"Updated {RESOURCE_XML}")


def main() -> None:
    source_dir = ensure_lucide_package()
    import_icons(source_dir)
    generate_gresource_xml()
    print("All Lucide icons successfully imported and resource manifest generated.")


if __name__ == "__main__":
    main()
