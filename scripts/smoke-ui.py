#!/usr/bin/env python3
"""UI smoke test validation helper for Entropy GTK application.

Validates screenshot dimensions, file existence, and ensures test run integrity.
Does not mock the application.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import struct
import sys


def get_png_dimensions(filepath: Path) -> tuple[int, int] | None:
    """Read PNG width and height from IHDR chunk without third-party dependencies."""
    try:
        with open(filepath, "rb") as f:
            header = f.read(24)
            if len(header) < 24:
                return None
            # Check PNG magic bytes
            if header[:8] != b"\x89PNG\r\n\x1a\n":
                return None
            # Check IHDR chunk header
            if header[12:16] != b"IHDR":
                return None
            width, height = struct.unpack(">II", header[16:24])
            return width, height
    except Exception as exc:
        print(f"Error reading PNG {filepath}: {exc}", file=sys.stderr)
        return None


def inspect_screenshot(filepath: Path, min_w: int = 400, min_h: int = 300) -> bool:
    """Inspect and validate screenshot dimensions."""
    if not filepath.is_file():
        print(f"FAIL: Screenshot file not found: {filepath}", file=sys.stderr)
        return False

    file_size = filepath.stat().st_size
    if file_size == 0:
        print(f"FAIL: Screenshot file is empty: {filepath}", file=sys.stderr)
        return False

    dims = get_png_dimensions(filepath)
    if dims is None:
        # Fallback to PIL if PNG unpack failed for some reason
        try:
            from PIL import Image

            with Image.open(filepath) as img:
                dims = img.size
        except Exception:
            dims = None

    if dims is None:
        print(f"FAIL: Could not determine PNG dimensions for {filepath}", file=sys.stderr)
        return False

    width, height = dims
    print(f"EVIDENCE: Screenshot {filepath} dimensions: {width}x{height} (size: {file_size} bytes)")

    if width < min_w or height < min_h:
        print(
            f"FAIL: Screenshot dimensions {width}x{height} smaller than expected {min_w}x{min_h}",
            file=sys.stderr,
        )
        return False

    return True


def check_paths_exist(paths: list[str]) -> bool:
    """Validate that specified evidence or artifact paths exist."""
    all_ok = True
    for p in paths:
        path_obj = Path(p)
        if not path_obj.exists():
            print(f"FAIL: Required path does not exist: {p}", file=sys.stderr)
            all_ok = False
        else:
            print(f"EVIDENCE: Path verified: {path_obj.resolve()}")
    return all_ok


def check_not_running(pids: list[int]) -> bool:
    """Verify that process IDs are not running."""
    all_dead = True
    for pid in pids:
        if pid <= 0:
            continue
        try:
            os.kill(pid, 0)
            print(f"FAIL: Process with PID {pid} is still running!", file=sys.stderr)
            all_dead = False
        except OSError:
            # Process does not exist or we cannot signal it
            print(f"EVIDENCE: Process {pid} cleanly terminated.")
    return all_dead


def main() -> int:
    parser = argparse.ArgumentParser(description="Entropy UI Smoke Helper")
    subparsers = parser.add_subparsers(dest="command", required=True)

    # inspect-screenshot
    p_inspect = subparsers.add_parser("inspect-screenshot")
    p_inspect.add_argument("screenshot_path", type=str, help="Path to PNG screenshot")
    p_inspect.add_argument("--min-width", type=int, default=400, help="Minimum width in px")
    p_inspect.add_argument("--min-height", type=int, default=300, help="Minimum height in px")

    # verify-paths
    p_paths = subparsers.add_parser("verify-paths")
    p_paths.add_argument("paths", nargs="+", help="Paths that must exist")

    # verify-terminated
    p_dead = subparsers.add_parser("verify-terminated")
    p_dead.add_argument("pids", nargs="+", type=int, help="PIDs that must be terminated")

    args = parser.parse_args()

    if args.command == "inspect-screenshot":
        ok = inspect_screenshot(Path(args.screenshot_path), args.min_width, args.min_height)
        return 0 if ok else 1
    elif args.command == "verify-paths":
        ok = check_paths_exist(args.paths)
        return 0 if ok else 1
    elif args.command == "verify-terminated":
        ok = check_not_running(args.pids)
        return 0 if ok else 1

    return 0


if __name__ == "__main__":
    sys.exit(main())
