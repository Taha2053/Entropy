#!/usr/bin/env python3
"""Automated nested-session integration test for Entropy native drag-and-drop on X11.

Exercises end-to-end scenarios under isolated Xvfb + D-Bus session:
1. Idle invisibility: no Entropy window visible when no drag is active.
2. Controlled XDND source drop: valid PNG file dropped on Wedge 0 converts to WebP.
3. Source preservation: source file is never moved or modified (SHA-256 verified).
4. Safety replies: target replies with XdndActionCopy exclusively.
5. Center dead-zone cancellation: drop on center cancels cleanly, no output.
6. Outside-wheel cancellation: drop outside wheel radius cancels cleanly, no output.
7. Leave cancellation: XdndLeave unmaps the overlay, no stuck window.
8. Escape cancellation: pressing Escape unmaps the overlay, no stuck window.
9. Payload validation fail-safe:
   - Malformed / non-file:// URI rejected.
   - Missing path rejected.
   - Symlink rejected.
   - Character device (/dev/null) rejected.
10. Multi-file drop: multiple items converted simultaneously.
11. Category switching: modifier tap (Alt) switches to FileActions -> Duplicate.
12. Real Dolphin drag driven by xdotool: diagnostic verification recording exact stage.
"""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time


def find_free_display() -> str:
    num = 185
    while Path(f"/tmp/.X11-unix/X{num}").exists() or Path(f"/tmp/.X{num}-lock").exists():
        num += 1
    return f":{num}"


def compute_sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


class NestedXdndTestRunner:
    def __init__(self) -> None:
        self.repo_root = Path(__file__).resolve().parents[1]
        self.entropy_bin = self.repo_root / "target" / "debug" / "entropy"
        self.test_source_bin = self.repo_root / "target" / "debug" / "examples" / "xdnd_test_source"
        assert self.entropy_bin.is_file(), f"Entropy binary not found: {self.entropy_bin}"
        assert self.test_source_bin.is_file(), f"Test source binary not found: {self.test_source_bin}"

        self.sysroot = self.repo_root / ".sysroot" / "root"
        self.xvfb_bin = self.sysroot / "usr" / "bin" / "Xvfb"
        self.xdotool_bin = self.sysroot / "usr" / "bin" / "xdotool"
        self.lib_dir = self.sysroot / "usr" / "lib" / "x86_64-linux-gnu"

        self.scratch = Path(tempfile.mkdtemp(prefix="entropy-xdnd-test-"))
        self.display = find_free_display()
        print(f"[*] Nested display: {self.display}, scratch: {self.scratch}")

        self.env = os.environ.copy()
        self.env.pop("WAYLAND_DISPLAY", None)
        self.env.update({
            "DISPLAY": self.display,
            "XDG_SESSION_TYPE": "x11",
            "ENTROPY_INSTALL_ROOT": str((self.repo_root / "dist" / "io.entropy.Entropy.AppDir" / "usr").resolve()),
            "LD_LIBRARY_PATH": f"{self.lib_dir}:{self.env.get('LD_LIBRARY_PATH', '')}",
            "HOME": str(self.scratch),
            "XDG_CONFIG_HOME": str(self.scratch / "config"),
            "XDG_DATA_HOME": str(self.scratch / "data"),
            "XDG_RUNTIME_DIR": str(self.scratch / "runtime"),
            "QT_ACCESSIBILITY": "1",
            "QT_LINUX_ACCESSIBILITY_ALWAYS_ON": "1",
            "NO_AT_BRIDGE": "0",
        })
        for d in ["config", "data", "runtime", "fixtures"]:
            (self.scratch / d).mkdir(parents=True, exist_ok=True)
        os.chmod(self.scratch / "runtime", 0o700)

        self.xvfb_proc: subprocess.Popen | None = None
        self.a11y_proc: subprocess.Popen | None = None
        self.daemon_proc: subprocess.Popen | None = None
        self.daemon_log: Path | None = None

    def start_environment(self) -> None:
        # 1. Start Xvfb
        self.xvfb_proc = subprocess.Popen(
            [str(self.xvfb_bin), self.display, "-screen", "0", "1280x1024x24", "-ac", "-noreset"],
            env=self.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        time.sleep(0.8)

        # 2. Launch AT-SPI bus launcher if present
        if Path("/usr/libexec/at-spi-bus-launcher").is_file():
            self.a11y_proc = subprocess.Popen(
                ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately"],
                env=self.env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            time.sleep(0.5)

        # 3. Start Entropy daemon
        self.daemon_log = self.scratch / "daemon.log"
        daemon_out = open(self.daemon_log, "w")
        self.daemon_proc = subprocess.Popen(
            [str(self.entropy_bin), "--daemon"],
            env=self.env,
            stdout=daemon_out,
            stderr=daemon_out,
        )
        time.sleep(1.2)

    def run_source(self, *args: str) -> dict:
        cmd = [str(self.test_source_bin), *args]
        if "--timeout-ms" not in args:
            cmd.extend(["--timeout-ms", "15000"])
        res = subprocess.run(cmd, env=self.env, capture_output=True, text=True, check=False)
        if res.returncode != 0:
            print(f"[xdnd_test_source error]: {res.stderr.strip()}", file=sys.stderr)
            raise RuntimeError(f"xdnd_test_source failed (rc={res.returncode}): {res.stderr}")
        return json.loads(res.stdout)

    @staticmethod
    def assert_rejected(res: dict, label: str) -> None:
        assert res["finished_received"], f"{label}: XdndFinished was not received"
        assert not res["finished_success"], f"{label}: drop was accepted"
        assert res["finished_action"] == "XdndActionCopy", (
            f"{label}: rejection did not preserve Copy action"
        )
        assert res["target_unmapped"], f"{label}: target remained mapped"

    def xdotool(self, *args: str) -> str:
        cmd = [str(self.xdotool_bin), *args]
        res = subprocess.run(cmd, env=self.env, text=True, capture_output=True, check=False)
        return res.stdout.strip()

    def test_idle_invisibility(self) -> None:
        print("[TEST 1] Testing idle invisibility (daemon is windowless)...")
        w = self.xdotool("search", "--onlyvisible", "--name", "Entropy")
        assert not w, f"Entropy window visible while idle: {w}"
        overlay = self.xdotool("search", "--onlyvisible", "--name", "Entropy Radial Overlay")
        assert not overlay, f"Overlay visible while idle: {overlay}"
        print("  [PASS] Scenario 1 passed: no Entropy windows visible while idle.")

    def test_controlled_source_drop_and_convert(self) -> None:
        print("[TEST 2] Testing controlled XDND source drop, latency, and conversion...")
        fixture_dir = self.scratch / "fixtures" / "test2"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        sample_png = fixture_dir / "sample.png"
        from PIL import Image
        Image.new("RGB", (64, 64), color="#3157D5").save(str(sample_png))
        initial_hash = compute_sha256(sample_png)

        res = self.run_source(
            "--source-x", "400",
            "--source-y", "300",
            "--drag-dx", "30",
            "--drag-dy", "0",
            "--target-offset-x", "0",
            "--target-offset-y", "-100", # Wedge 0 (WebP)
            "--action", "drop",
            "--payload-uris", str(sample_png),
            "--source-file", str(sample_png),
        )

        assert res["target_window"] is not None, "Target window was not discovered"
        latency = res["target_mapped_latency_ms"]
        assert latency is not None and latency < 350.0, f"Map latency too high: {latency} ms"
        assert res["status_received"], "XdndStatus was not received"
        assert res["status_accepted"], "XdndStatus rejected drop on wedge"
        assert res["status_action"] == "XdndActionCopy", f"Invalid action: {res['status_action']}"
        assert res["selection_requested"], "Selection was not requested"
        assert res["finished_received"], "XdndFinished was not received"
        assert res["finished_success"], "XdndFinished indicated failure"
        assert res["finished_action"] == "XdndActionCopy", f"Invalid action: {res['finished_action']}"
        assert res["target_unmapped"], "Target window remained mapped"
        assert res["source_intact"], "Source file was modified or deleted"
        assert compute_sha256(sample_png) == initial_hash, "Source hash changed"

        # Check conversion output
        expected_output = fixture_dir / "sample.webp"
        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline and not expected_output.is_file():
            time.sleep(0.1)

        assert expected_output.is_file(), f"Converted output file was not created: {expected_output}"
        assert expected_output.stat().st_size > 0, "Converted file is empty"
        print(f"  [+] Map latency: {latency:.2f} ms")
        print(f"  [+] Output created: {expected_output} ({expected_output.stat().st_size} bytes)")
        print("  [PASS] Scenario 2 passed: drop on wedge executed conversion and preserved source.")

    def test_center_dead_zone_cancel(self) -> None:
        print("[TEST 3] Testing drop in center dead zone cancels...")
        fixture_dir = self.scratch / "fixtures" / "test3"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        sample = fixture_dir / "test.png"
        sample.write_bytes(b"dummy")

        res = self.run_source(
            "--source-x", "400",
            "--source-y", "300",
            "--target-offset-x", "0",
            "--target-offset-y", "0", # Center dead zone
            "--action", "drop",
            "--payload-uris", str(sample),
        )

        assert not res["status_accepted"], "Center dead zone was accepted in XdndStatus"
        assert not res["finished_success"], "Center dead zone indicated finished success"
        assert res["target_unmapped"], "Target remained mapped after center cancel"
        print("  [PASS] Scenario 3 passed: center dead zone cancels cleanly.")

    def test_outside_wheel_cancel(self) -> None:
        print("[TEST 4] Testing drop outside wheel radius cancels...")
        fixture_dir = self.scratch / "fixtures" / "test4"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        sample = fixture_dir / "test.png"
        sample.write_bytes(b"dummy")

        res = self.run_source(
            "--source-x", "400",
            "--source-y", "300",
            "--target-offset-x", "0",
            "--target-offset-y", "-250", # Beyond 180px radius
            "--action", "drop",
            "--payload-uris", str(sample),
        )

        assert not res["status_accepted"], "Outside wheel was accepted in XdndStatus"
        assert not res["finished_success"], "Outside wheel indicated finished success"
        assert res["target_unmapped"], "Target remained mapped after outside cancel"
        print("  [PASS] Scenario 4 passed: outside wheel cancels cleanly.")

    def test_leave_and_escape(self) -> None:
        print("[TEST 5] Testing XdndLeave and Escape unmapping...")
        fixture_dir = self.scratch / "fixtures" / "test5"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        sample = fixture_dir / "test.png"
        sample.write_bytes(b"dummy")

        # Leave
        res_leave = self.run_source(
            "--source-x", "400",
            "--source-y", "300",
            "--action", "leave",
            "--payload-uris", str(sample),
        )
        assert res_leave["target_unmapped"], "Target remained mapped after XdndLeave"

        # Escape
        res_esc = self.run_source(
            "--source-x", "400",
            "--source-y", "300",
            "--action", "escape",
            "--payload-uris", str(sample),
        )
        assert res_esc["target_unmapped"], "Target remained mapped after Escape"
        print("  [PASS] Scenario 5 passed: leave and escape unmap overlay without stuck window.")

    def test_payload_validation_failsafes(self) -> None:
        print("[TEST 6] Testing payload validation fail-safes (whole-transaction rejection)...")
        fixture_dir = self.scratch / "fixtures" / "test6"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        valid_file = fixture_dir / "valid.txt"
        valid_file.write_text("valid")

        # 1. Non-file URI
        res = self.run_source(
            "--action", "drop",
            "--raw-payload", f"file://{valid_file}\r\nhttps://example.com/bad\r\n",
        )
        self.assert_rejected(res, "Non-file URI")

        # 2. Missing path
        missing_file = fixture_dir / "does_not_exist.txt"
        res = self.run_source(
            "--action", "drop",
            "--payload-uris", str(missing_file),
        )
        self.assert_rejected(res, "Missing path")

        # 3. Symlink
        symlink_file = fixture_dir / "link.txt"
        try:
            symlink_file.symlink_to(valid_file)
        except OSError:
            pass
        if symlink_file.is_symlink():
            res = self.run_source(
                "--action", "drop",
                "--payload-uris", str(symlink_file),
            )
            self.assert_rejected(res, "Symlink")

        # 4. Device (/dev/null)
        res = self.run_source(
            "--action", "drop",
            "--payload-uris", "/dev/null",
        )
        self.assert_rejected(res, "Character device")

        # 5. FIFO
        fifo = fixture_dir / "pipe"
        os.mkfifo(fifo)
        res = self.run_source(
            "--action", "drop",
            "--payload-uris", str(fifo),
        )
        self.assert_rejected(res, "FIFO")

        # 6. Unix socket
        import socket
        socket_path = fixture_dir / "socket"
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(socket_path))
            res = self.run_source(
                "--action", "drop",
                "--payload-uris", str(socket_path),
            )
        self.assert_rejected(res, "Unix socket")

        print(
            "  [PASS] Scenario 6 passed: non-file, missing, symlink, "
            "device, FIFO, and socket rejected."
        )

    def test_multi_file_drop(self) -> None:
        print("[TEST 7] Testing multi-file drop...")
        fixture_dir = self.scratch / "fixtures" / "test7"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        from PIL import Image
        f1 = fixture_dir / "f1.png"
        f2 = fixture_dir / "f2.png"
        Image.new("RGB", (32, 32), color="#FF0000").save(str(f1))
        Image.new("RGB", (32, 32), color="#00FF00").save(str(f2))

        res = self.run_source(
            "--action", "drop",
            "--target-offset-x", "0",
            "--target-offset-y", "-100",
            "--payload-uris", f"{f1},{f2}",
        )
        assert res["finished_success"], "Multi-file drop failed"

        out1 = fixture_dir / "f1.webp"
        out2 = fixture_dir / "f2.webp"
        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline and not (out1.is_file() and out2.is_file()):
            time.sleep(0.1)

        assert out1.is_file() and out2.is_file(), "Multi-file outputs were not created"
        print("  [PASS] Scenario 7 passed: multi-file drop processed all inputs.")

    def test_folder_drop(self) -> None:
        print("[TEST 8] Testing folder drop (Ctrl -> Tools -> Create Archive)...")
        fixture_dir = self.scratch / "fixtures" / "test8"
        folder = fixture_dir / "folder"
        folder.mkdir(parents=True, exist_ok=True)
        nested = folder / "nested.txt"
        nested.write_text("folder payload")
        source_hash = compute_sha256(nested)

        res = self.run_source(
            "--action", "drop",
            "--tap-modifier", "ctrl",
            "--target-offset-x", "0",
            "--target-offset-y", "-100",
            "--payload-uris", str(folder),
        )
        assert res["finished_success"], "Folder drop was not accepted"
        archive = fixture_dir / "folder.zip"
        deadline = time.monotonic() + 30.0
        while time.monotonic() < deadline and not archive.is_file():
            time.sleep(0.1)
        assert archive.is_file(), "Folder archive output was not created"
        import zipfile
        with zipfile.ZipFile(archive) as opened:
            names = opened.namelist()
            archived = next(name for name in names if name.endswith("nested.txt"))
            assert opened.read(archived) == b"folder payload"
        assert nested.is_file() and compute_sha256(nested) == source_hash
        print("  [PASS] Scenario 8 passed: folder archived and source preserved.")

    def test_category_switching_and_duplicate(self) -> None:
        print("[TEST 9] Testing modifier category switching (Alt -> FileActions -> Duplicate)...")
        fixture_dir = self.scratch / "fixtures" / "test9"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        sample = fixture_dir / "item.txt"
        sample.write_text("content to duplicate")
        initial_hash = compute_sha256(sample)

        # Tap Alt during drag -> switches to FileActions where Wedge 0 is Duplicate
        res = self.run_source(
            "--action", "drop",
            "--tap-modifier", "alt",
            "--target-offset-x", "0",
            "--target-offset-y", "-100", # Wedge 0 (Duplicate on FileActions)
            "--payload-uris", str(sample),
            "--source-file", str(sample),
        )
        assert res["finished_success"], "FileActions Duplicate drop failed"
        assert res["source_intact"], "Source was modified during duplicate"
        assert compute_sha256(sample) == initial_hash, "Source hash changed"

        # Check for duplicated file: item (copy).txt or item (1).txt
        time.sleep(0.5)
        files = list(fixture_dir.glob("*"))
        assert len(files) >= 2, f"Expected duplicate file in {fixture_dir}, found: {files}"
        print(f"  [+] Created files: {[f.name for f in files]}")
        print("  [PASS] Scenario 9 passed: modifier category switch executed Duplicate.")

    def test_real_dolphin_drag_diagnostic(self) -> None:
        print("[TEST 10] Testing a real Dolphin XDND drag driven by xdotool...")
        fixture_dir = self.scratch / "fixtures" / "test10"
        fixture_dir.mkdir(parents=True, exist_ok=True)
        sample = fixture_dir / "dolphin_sample.png"
        from PIL import Image
        Image.new("RGB", (64, 64), color="#123456").save(str(sample))
        source_hash = compute_sha256(sample)
        log_offset = self.daemon_log.stat().st_size if self.daemon_log else 0

        dolphin = subprocess.Popen(["dolphin", "--new-window", str(fixture_dir)], env=self.env)
        try:
            deadline = time.monotonic() + 8.0
            win_id = ""
            while time.monotonic() < deadline:
                windows = self.xdotool("search", "--onlyvisible", "--class", "dolphin")
                if windows:
                    win_id = windows.splitlines()[0]
                    break
                time.sleep(0.1)
            assert win_id, "Dolphin window did not appear"

            self.xdotool("windowmove", "--sync", win_id, "0", "0")
            self.xdotool("windowsize", "--sync", win_id, "900", "700")
            self.xdotool("windowfocus", "--sync", win_id)
            self.xdotool("key", "--window", win_id, "Home")
            time.sleep(0.5)

            # The fixed window has a 262 px Places sidebar; the first icon is
            # centered near (330, 100). Dolphin claims XdndSelection only after
            # its own drag threshold, so continue motion until Entropy maps.
            self.xdotool("mousemove", "--sync", "330", "100")
            self.xdotool("mousedown", "1")
            time.sleep(0.08)
            overlay_id = ""
            anchor_x, anchor_y = 0, 0
            for candidate_x, candidate_y in (
                (370, 160),
                (400, 190),
                (430, 220),
                (460, 250),
            ):
                self.xdotool(
                    "mousemove", "--sync", str(candidate_x), str(candidate_y)
                )
                anchor_x, anchor_y = candidate_x, candidate_y
                deadline = time.monotonic() + 0.6
                while time.monotonic() < deadline:
                    overlay = self.xdotool(
                        "search", "--onlyvisible", "--name", "Entropy Radial Overlay"
                    )
                    if overlay:
                        overlay_id = overlay.splitlines()[0]
                        break
                    time.sleep(0.03)
                if overlay_id:
                    break

            new_log = ""
            if self.daemon_log:
                with open(self.daemon_log, "r", encoding="utf-8") as log:
                    log.seek(log_offset)
                    new_log = log.read()
            if not overlay_id:
                self.xdotool("mouseup", "1")
                stages = {
                    "owner": "owner-acquired" in new_log,
                    "target_mapped": "target-mapped" in new_log,
                    "enter": " enter " in new_log,
                    "position": "ClientMessage" in new_log,
                    "drop": "drop accepted" in new_log,
                }
                raise AssertionError(
                    f"Real Dolphin drag did not map the visual overlay; stages={stages}; "
                    f"drag_log={new_log!r}"
                )

            geometry = self.xdotool("getwindowgeometry", "--shell", overlay_id)
            values = dict(
                line.split("=", 1) for line in geometry.splitlines() if "=" in line
            )
            center_x = int(values["X"]) + int(values["WIDTH"]) // 2
            center_y = int(values["Y"]) + int(values["HEIGHT"]) // 2
            assert abs(center_x - anchor_x) <= 24 and abs(center_y - anchor_y) <= 24, (
                f"Overlay center {(center_x, center_y)} not near drag anchor "
                f"{(anchor_x, anchor_y)}"
            )

            # Move into top conversion wedge and release.
            self.xdotool("mousemove", "--sync", str(anchor_x), str(anchor_y - 100))
            time.sleep(0.08)
            self.xdotool("mouseup", "1")

            output = fixture_dir / "dolphin_sample.webp"
            deadline = time.monotonic() + 30.0
            while time.monotonic() < deadline and not output.is_file():
                time.sleep(0.1)
            assert output.is_file(), (
                "Dolphin delivered no conversion output; "
                f"transaction_log={new_log!r}"
            )
            assert compute_sha256(sample) == source_hash, "Dolphin source file changed"
            assert not self.xdotool(
                "search", "--onlyvisible", "--name", "Entropy Radial Overlay"
            ), "Overlay remained visible after Dolphin drop"
            print(
                f"  [+] Overlay center={(center_x, center_y)}, "
                f"output={output.name} ({output.stat().st_size} bytes)"
            )
            print("  [PASS] Scenario 10 passed: real Dolphin delivered and executed the drop.")
        finally:
            self.xdotool("mouseup", "1")
            dolphin.terminate()
            dolphin.wait()

    def cleanup(self) -> None:
        for proc in [self.daemon_proc, self.a11y_proc, self.xvfb_proc]:
            if proc and proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    proc.kill()
        shutil.rmtree(self.scratch, ignore_errors=True)
        print("[*] Environment cleaned up.")


def main() -> int:
    if os.environ.get("ENTROPY_NESTED_DBUS") != "1":
        dbus_session_bin = shutil.which("dbus-run-session")
        if dbus_session_bin:
            env = os.environ.copy()
            env["ENTROPY_NESTED_DBUS"] = "1"
            proc = subprocess.run([dbus_session_bin, "--", sys.executable, *sys.argv], env=env)
            return proc.returncode
    runner = NestedXdndTestRunner()
    try:
        runner.start_environment()
        runner.test_idle_invisibility()
        runner.test_controlled_source_drop_and_convert()
        runner.test_center_dead_zone_cancel()
        runner.test_outside_wheel_cancel()
        runner.test_leave_and_escape()
        runner.test_payload_validation_failsafes()
        runner.test_multi_file_drop()
        runner.test_folder_drop()
        runner.test_category_switching_and_duplicate()
        runner.test_real_dolphin_drag_diagnostic()
        print("\n[SUCCESS] ALL XDND drag nested-session integration scenarios PASSED!")
        return 0
    except Exception as exc:
        print(f"\n[FAILURE] Test run failed: {exc}", file=sys.stderr)
        if runner.daemon_log and runner.daemon_log.is_file():
            print(f"\n--- Daemon Log ---\n{runner.daemon_log.read_text()}\n--- End Daemon Log ---", file=sys.stderr)
        return 1
    finally:
        runner.cleanup()


if __name__ == "__main__":
    sys.exit(main())
