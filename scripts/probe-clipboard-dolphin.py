#!/usr/bin/env python3
"""Nested-session clipboard fallback probe for Dolphin.

Snapshots every Qt-visible clipboard MIME target and payload, issues Ctrl+C to the
focused Dolphin window, reads copied URLs, then restores the snapshot. Run only
in an isolated X11 session: clipboard-manager history cannot be restored safely.
"""

import argparse
import json
import subprocess
import time
from typing import Dict, Optional

from PyQt5.QtCore import QMimeData
from PyQt5.QtWidgets import QApplication


def pump(app: QApplication, milliseconds: int) -> None:
    deadline = time.monotonic() + milliseconds / 1000.0
    while time.monotonic() < deadline:
        app.processEvents()
        time.sleep(0.005)


def snapshot_mime(mime: QMimeData) -> Dict[str, bytes]:
    return {fmt: bytes(mime.data(fmt)) for fmt in mime.formats()}


def restore_mime(clipboard, snapshot: Dict[str, bytes]) -> None:
    restored = QMimeData()
    for fmt, payload in snapshot.items():
        restored.setData(fmt, payload)
    clipboard.setMimeData(restored)


def command_output(*args: str) -> Optional[str]:
    try:
        return subprocess.check_output(args, text=True, stderr=subprocess.DEVNULL).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def klipper_history() -> Optional[list[str]]:
    items = []
    for index in range(5):
        item = command_output(
            "qdbus",
            "org.kde.klipper",
            "/klipper",
            "org.kde.klipper.klipper.getClipboardHistoryItem",
            str(index),
        )
        if item is None:
            return None
        items.append(item)
    return items


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--settle-ms", type=int, default=100)
    args = parser.parse_args()

    app = QApplication([])
    clipboard = app.clipboard()
    before_focus = command_output("xdotool", "getwindowfocus")
    before_history = klipper_history()
    before = snapshot_mime(clipboard.mimeData())

    started = time.monotonic()
    subprocess.run(["xdotool", "key", "ctrl+c"], check=True)
    pump(app, args.settle_ms)
    copied = clipboard.mimeData()
    copied_formats = list(copied.formats())
    copied_urls = [url.toLocalFile() if url.isLocalFile() else url.toString() for url in copied.urls()]
    copy_latency_ms = (time.monotonic() - started) * 1000.0

    restore_mime(clipboard, before)
    pump(app, args.settle_ms)
    after = snapshot_mime(clipboard.mimeData())
    after_focus = command_output("xdotool", "getwindowfocus")
    after_history = klipper_history()

    result = {
        "ok": True,
        "copied_urls": copied_urls,
        "copy_latency_ms": round(copy_latency_ms, 3),
        "copied_formats": copied_formats,
        "snapshot_targets": sorted(before),
        "restored_targets": sorted(after),
        "clipboard_restored_exactly": before == after,
        "focus_unchanged": before_focus == after_focus,
        "focus_before": before_focus,
        "focus_after": after_focus,
        "klipper_history_sample_available": before_history is not None and after_history is not None,
        "klipper_history_polluted": (
            None if before_history is None or after_history is None else before_history != after_history
        ),
    }
    print(json.dumps(result, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
