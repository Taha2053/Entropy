#!/usr/bin/env python3
"""Run a nonvisual GUI check on a fresh Xvfb display and private session bus."""

from __future__ import annotations

import argparse
import errno
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import sys


def unmount_private_documents(runtime: Path) -> None:
    """Detach only this run's portal mount before removing its private tree."""
    documents = runtime / "doc"
    try:
        mounted = documents.is_mount()
    except OSError as error:
        if error.errno != errno.ENOTCONN:
            raise
        mounted = True  # A stopped document portal leaves a disconnected FUSE mount.
    if not mounted:
        return
    result = subprocess.run(
        ["/usr/bin/fusermount3", "-u", "-z", "--", str(documents)],
        capture_output=True, text=True, check=False, timeout=5,
    )
    if result.returncode:
        raise RuntimeError(f"Cannot detach private document portal: {result.stderr.strip()}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--xvfb", type=Path, required=True)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a command is required after --")
    if not args.xvfb.is_absolute() or not args.xvfb.is_file():
        parser.error("--xvfb must be an absolute regular file")

    with tempfile.TemporaryDirectory(prefix="entropy-private-display-") as temporary:
        environment = os.environ.copy()
        # Host session hints (a Wayland/Hyprland login, input-method modules, toolkit backends)
        # would make the app and Dolphin treat the private X server as a Wayland session.
        for key in list(environment):
            if key.startswith(("HYPRLAND_", "SWAYSOCK", "NIRI_", "QT_", "CLUTTER_", "SDL_")) or key in (
                "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "SESSION_MANAGER",
                "XDG_SESSION_TYPE", "XDG_SESSION_DESKTOP", "XDG_CURRENT_DESKTOP", "DESKTOP_SESSION",
                "XDG_BACKEND", "XMODIFIERS", "GTK_IM_MODULE", "MOZ_ENABLE_WAYLAND", "XDG_CONFIG_DIRS",
            ):
                environment.pop(key)
        environment.update(XDG_SESSION_TYPE="x11", XDG_CURRENT_DESKTOP="KDE", QT_QPA_PLATFORM="xcb")
        for key, directory in (
            ("XDG_RUNTIME_DIR", "runtime"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
        ):
            path = Path(temporary) / directory
            path.mkdir(mode=0o700)
            environment[key] = str(path)
        environment["GDK_BACKEND"] = "x11"
        read_fd, write_fd = os.pipe()
        try:
            server = subprocess.Popen(
                [str(args.xvfb), "-displayfd", str(write_fd), "-screen", "0", "1280x1024x24", "-nolisten", "tcp", "-noreset"],
                env=environment,
                pass_fds=(write_fd,),
                start_new_session=True,
                stdout=subprocess.DEVNULL,
            )
        finally:
            os.close(write_fd)
        try:
            number = os.read(read_fd, 64).decode("ascii").strip()
            # Xvfb got :0 only if no X server owns it. On a developer machine that is the user's
            # desktop slot, so refuse; a CI runner (CI=true) has no desktop and :0 is private there.
            ci = os.environ.get("CI", "").lower() == "true"
            if not number.isdecimal() or (number == "0" and not ci):
                raise RuntimeError("Xvfb did not allocate a private nonzero display")
            environment["DISPLAY"] = f":{number}"
            print(f"Private display {environment['DISPLAY']}; isolated session bus", file=sys.stderr, flush=True)
            return subprocess.run(["dbus-run-session", "--", *command], env=environment, check=False).returncode
        finally:
            os.close(read_fd)
            if server.poll() is None:
                os.killpg(server.pid, signal.SIGTERM)
            server.wait(timeout=5)
            unmount_private_documents(Path(environment["XDG_RUNTIME_DIR"]))


if __name__ == "__main__":
    raise SystemExit(main())
