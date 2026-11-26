"""Verify native history output opening through a private OS MIME association."""
import hashlib
import json
import os
from pathlib import Path

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from PIL import Image

from tauri_shelf_smoke import named, nodes


class HistoryProbe:
    def __init__(self, root, environment):
        self.root = Path(root)
        self.record = self.root / "opened-history-output.json"
        handler = self.root / "history-viewer.py"
        handler.write_text('''import hashlib,json,os,sys
from pathlib import Path
from urllib.parse import urlsplit,unquote_to_bytes
value=sys.argv[2]
path=os.fsdecode(unquote_to_bytes(urlsplit(value).path)) if value.startswith("file:") else value
Path(sys.argv[1]).write_text(json.dumps({"path":path,"sha256":hashlib.sha256(Path(path).read_bytes()).hexdigest()}))
''')
        applications = Path(environment["XDG_DATA_HOME"]) / "applications"
        applications.mkdir(parents=True, exist_ok=True)
        identifier = "entropy-history-smoke.desktop"
        (applications / identifier).write_text(
            "[Desktop Entry]\nType=Application\nName=Entropy history fixture\n"
            f"Exec=/usr/bin/python3 {handler} {self.record} %u\n"
            "Terminal=false\nMimeType=image/webp;image/jpeg;\n"
        )
        (Path(environment["XDG_CONFIG_HOME"]) / "mimeapps.list").write_text(
            "[Default Applications]\n"
            f"image/webp={identifier}\nimage/jpeg={identifier}\n"
        )
        self.raw_directory = self.root / os.fsdecode(b"history-\xff")
        self.lookalike_directory = self.root / "history-\ufffd"
        self.raw_directory.mkdir()
        self.lookalike_directory.mkdir()
        self.source = self.raw_directory / "native-open.png"
        Image.new("RGB", (7, 9), "red").save(self.source)
        self.original = hashlib.sha256(self.source.read_bytes()).hexdigest()

    @staticmethod
    def open_buttons():
        result = []
        for node in nodes():
            try:
                if (node.get_name() == "Open output"
                        and node.get_role() == Atspi.Role.PUSH_BUTTON
                        and node.get_state_set().contains(Atspi.StateType.SHOWING)):
                    result.append(node)
            except GLib.Error:
                continue
        return result

    def check(self, cli, xdo, wait_for, wheel):
        # This job completes before creating the deferred main WebView.
        cli("--overlay", "--", str(self.source))
        wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$") == wheel,
                 "native-path history conversion wheel")
        wait_for(lambda: xdo("getwindowfocus") == wheel, "history conversion focus")
        xdo("key", "1")
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "history conversion commit")
        output = wait_for(lambda: next(self.raw_directory.glob("native-open_converted_*.webp"), None), "native-path history output")
        with Image.open(output) as decoded:
            decoded.load()
            assert decoded.format == "WEBP" and decoded.size == (7, 9)
        output_digest = hashlib.sha256(output.read_bytes()).hexdigest()
        decoy = self.lookalike_directory / output.name
        Image.new("RGB", (19, 21), "blue").save(decoy)
        decoy_digest = hashlib.sha256(decoy.read_bytes()).hexdigest()

        cli("--settings")
        tab = wait_for(lambda: named("History", Atspi.Role.PAGE_TAB), "history section")
        assert tab.get_action_iface().do_action(0)
        # The fixture saves history_limit=2 with history disabled. Session jobs
        # still backfill, oldest finished rows do not grow without the limit.
        buttons = wait_for(lambda: self.open_buttons() if len(self.open_buttons()) == 2 else None,
                           "bounded current-session history outputs")
        assert buttons[0].get_action_iface().do_action(0)
        opened = wait_for(lambda: json.loads(self.record.read_text()) if self.record.exists() else None,
                          "native OS file-association invocation")
        assert Path(opened["path"]) == output, "opened the Unicode lookalike rather than the native output"
        assert opened["sha256"] == output_digest
        assert hashlib.sha256(decoy.read_bytes()).hexdigest() == decoy_digest
        assert hashlib.sha256(self.source.read_bytes()).hexdigest() == self.original

        clear = wait_for(lambda: named("Clear history", Atspi.Role.PUSH_BUTTON), "clear history control")
        assert clear.get_action_iface().do_action(0)
        wait_for(lambda: not self.open_buttons(), "cleared output references")
        print("PASS: deferred history backfills with history disabled, respects its limit, opens the native non-UTF8 output through the real OS association rather than a lookalike, and clears without changing files")
