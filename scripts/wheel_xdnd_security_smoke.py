#!/usr/bin/env python3
"""Private-display XDND security checks against a real XDND source.

The source (`xdnd_source_fixture.XdndSource`) is a genuine X11 client: it presses
button 1, owns XdndSelection, drags until Entropy's XdndAware v5 destination maps,
then negotiates XdndEnter/Position/SelectionRequest/Drop for real and records every
XdndStatus and XdndFinished. Positive controls (Copy proposed, and Move proposed
by a source that also supports Copy, as when a user holds Shift) prove the fixture
and the destination converting over Copy-only answers. Negative cases then prove:

* symlinks (final component, parent component, dangling), FIFOs, sockets, character
  devices, missing paths, non-file and remote-authority URIs, mixed transactions and
  a text-only offer are all refused, never accepted, never executed;
* a file swapped for a symlink between preview and drop is refused at the drop;
* a source offering only Move or only Link is refused;
* regular source bytes never change, no output appears, no Move/Link is ever
  answered, the one hidden wheel surface is reused, and Entropy survives.
"""
from __future__ import annotations

import hashlib
import os
from pathlib import Path
import socket
import time

from PIL import Image

from wheel_accessibility_smoke import action_points
from xdnd_source_fixture import PLAIN_TEXT, URI_LIST, RawProperty, XdndSource, private_display_name

ORIGIN = (950, 480)


def uri_list(*paths):
    return b"".join(Path(path).as_uri().encode("utf-8") + b"\r\n" for path in paths)


def check_xdnd_security(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = private_display_name(environment.get("DISPLAY"))
    root = Path(scratch) / "xdnd-security"
    root.mkdir()

    def visible():
        return xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$").splitlines()

    def surfaces():
        return xdo("search", "--name", "^Entropy Wheel$").splitlines()

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    def listing(directory):
        return {path.name for path in directory.iterdir()}

    def case_directory(name, colour="#3157D5"):
        directory = root / name
        directory.mkdir()
        valid = directory / "valid.png"
        Image.new("RGB", (64, 64), colour).save(valid)
        return directory, valid

    def assert_healthy(description):
        os.kill(app_pid, 0)  # Entropy must survive hostile payloads.
        assert surfaces() == [wheel], f"{description}: the wheel surface was recreated"
        assert not visible(), f"{description}: the wheel stayed visible"

    def finish_quietly(description, directory, before, protected):
        wait_for(lambda: not visible(), f"{description} wheel hide", 5)
        time.sleep(0.75)  # A wrongly started job must have time to write.
        assert listing(directory) == before, f"{description}: unexpected output {sorted(listing(directory) - before)}"
        for path, expected in protected.items():
            assert digest(path) == expected, f"{description}: {path.name} changed"
        assert_healthy(description)

    def wedge_ready(source, target, proposed):
        source.enter(target)
        source.hover_until(
            target, source.anchor,
            lambda: source.accepted_quiescent() and visible() == [wheel],
            "drag wheel and accepting status", wait_for, action=proposed,
        )
        assert source.requests == [URI_LIST], source.requests
        point = wait_for(lambda: action_points().get("JPG"), "accessible JPG wedge", 5)
        xdo("mousemove", *point)
        mark = len(source.statuses)
        source.position(target, *point, proposed)
        sent = time.monotonic()
        wait_for(
            source.polled(lambda: time.monotonic() - sent >= 0.4 and source.accepted_quiescent(mark)),
            "accepting status on the JPG wedge", 8,
        )
        return point

    def accepted(name, proposed, actions=("copy", "move", "link")):
        directory, valid = case_directory(name)
        original = digest(valid)
        before = listing(directory)
        with XdndSource(xdo, display) as source:
            target = source.start(ORIGIN, {URI_LIST: uri_list(valid)}, actions=actions)
            wedge_ready(source, target, proposed)
            source.drop(target)
            source.release_button()
            wait_for(source.polled(lambda: source.finished is not None), f"{name} XdndFinished", 15)
            assert source.finished == (True, "copy"), source.finished
            assert source.copy_only_negotiation() == [], source.copy_only_negotiation()
            assert all(status.action in ("none", "copy") for status in source.statuses), source.statuses
        wait_for(lambda: not visible(), f"{name} wheel hide", 5)
        wait_for(lambda: len(listing(directory) - before) >= 1, f"{name} output", 30)
        time.sleep(0.75)
        created = sorted(listing(directory) - before)
        assert len(created) == 1 and created[0].startswith("valid_converted_") and created[0].endswith(".jpg"), created
        with Image.open(directory / created[0]) as image:
            image.load()
            assert image.format == "JPEG" and image.size == (64, 64), (image.format, image.size)
        assert digest(valid) == original, f"{name}: the source changed"
        assert_healthy(name)
        print(f"PASS: XDND {name}: real source negotiated Copy-only, JPEG output decoded, source SHA-256 unchanged, one wheel reused")

    def rejected(name, directory, valid, payloads, expect_request=True, keep=()):
        original = digest(valid)
        before = listing(directory)
        protected = {valid: original}
        with XdndSource(xdo, display) as source:
            target = source.start(ORIGIN, payloads, actions=("copy", "move", "link"))
            source.enter(target)
            wheel_seen = []

            def refused():
                if visible():
                    wheel_seen.append(True)
                return not source.is_viewable(target)

            source.hover_until(target, source.anchor, refused, f"{name} refusal unmaps the destination", wait_for)
            assert source.requests == ([URI_LIST] if expect_request else []), (
                f"{name}: selection negotiation was {source.requests}"
            )
            assert not wheel_seen, f"{name}: the wheel became visible for a rejected payload"
            assert not source.accepted_since(0), f"{name}: accepted {source.statuses}"
            # The same owner keeps the button held and keeps moving: no recapture.
            for step in range(1, 9):
                xdo("mousemove", source.anchor[0] + step * 8, source.anchor[1])
                source.pump(0.05)
                assert not source.is_viewable(target) and not visible(), f"{name}: the destination was recaptured"
            # A hostile source drops anyway: nothing may run, nothing may be moved or linked.
            source.drop(target)
            source.pump(0.6)
            if source.finished is not None:
                assert not source.finished.success, f"{name}: hostile drop finished successfully"
            assert source.copy_only_negotiation() == [], source.copy_only_negotiation()
            source.release_button()
        finish_quietly(name, directory, before, protected)
        print(f"PASS: XDND {name} refused: real selection negotiation, never accepted, no output, regular bytes unchanged, one wheel reused")

    def run_rejections():
        directory, valid = case_directory("https-uri")
        rejected("https-uri", directory, valid, {URI_LIST: b"https://example.com/valid.png\r\n"})

        directory, valid = case_directory("remote-authority")
        rejected("remote-authority", directory, valid, {URI_LIST: b"file://example.com" + str(valid).encode() + b"\r\n"})

        directory, valid = case_directory("valid-plus-https")
        rejected(
            "valid-plus-https", directory, valid,
            {URI_LIST: uri_list(valid) + b"https://example.com/other.png\r\n"},
        )

        directory, valid = case_directory("symlink-to-regular")
        link = directory / "link.png"
        link.symlink_to(valid.name)
        rejected("symlink-to-regular", directory, valid, {URI_LIST: uri_list(link)})

        directory, valid = case_directory("valid-plus-symlink")
        link = directory / "link.png"
        link.symlink_to(valid.name)
        rejected("valid-plus-symlink", directory, valid, {URI_LIST: uri_list(valid, link)})

        directory, valid = case_directory("symlink-parent")
        real = directory / "real"
        real.mkdir()
        Image.new("RGB", (32, 32), "#D53157").save(real / "inner.png")
        (directory / "alias").symlink_to("real", target_is_directory=True)
        rejected("symlink-parent", directory, valid, {URI_LIST: uri_list(directory / "alias" / "inner.png")})

        directory, valid = case_directory("dangling-symlink")
        (directory / "dangling.png").symlink_to("does-not-exist.png")
        rejected("dangling-symlink", directory, valid, {URI_LIST: uri_list(directory / "dangling.png")})

        directory, valid = case_directory("missing-path")
        rejected("missing-path", directory, valid, {URI_LIST: uri_list(directory / "gone.png")})

        directory, valid = case_directory("fifo")
        os.mkfifo(directory / "pipe")
        rejected("fifo", directory, valid, {URI_LIST: uri_list(directory / "pipe")})

        directory, valid = case_directory("valid-plus-fifo")
        os.mkfifo(directory / "pipe")
        rejected("valid-plus-fifo", directory, valid, {URI_LIST: uri_list(valid, directory / "pipe")})

        directory, valid = case_directory("unix-socket")
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(directory / "sock"))
            rejected("unix-socket", directory, valid, {URI_LIST: uri_list(directory / "sock")})

        directory, valid = case_directory("character-device")
        rejected("character-device", directory, valid, {URI_LIST: uri_list("/dev/null")})

        directory, valid = case_directory("text-only-offer")
        rejected(
            "text-only-offer", directory, valid,
            {PLAIN_TEXT: valid.as_uri().encode("utf-8")}, expect_request=False,
        )

    def swapped_after_preview():
        name = "swap-after-preview"
        directory, victim = case_directory(name)
        other = directory / "other.png"
        Image.new("RGB", (64, 64), "#D53157").save(other)
        held = directory / "victim.held"
        victim_digest, other_digest = digest(victim), digest(other)
        with XdndSource(xdo, display) as source:
            target = source.start(ORIGIN, {URI_LIST: uri_list(victim)}, actions=("copy", "move", "link"))
            wedge_ready(source, target, "copy")
            # The preview validated a regular file; replace it by a symlink before the drop.
            os.replace(victim, held)
            victim.symlink_to(other.name)
            source.drop(target)
            source.release_button()
            wait_for(source.polled(lambda: source.finished is not None), f"{name} XdndFinished", 15)
            assert not source.finished.success, f"{name}: the swapped path was accepted"
            assert source.copy_only_negotiation() == [], source.copy_only_negotiation()
        wait_for(lambda: not visible(), f"{name} wheel hide", 5)
        time.sleep(0.75)
        expected_names = {victim.name, held.name, other.name}
        assert listing(directory) == expected_names, sorted(listing(directory))
        assert victim.is_symlink() and digest(held) == victim_digest and digest(other) == other_digest, (
            f"{name}: source bytes changed"
        )
        assert_healthy(name)
        print("PASS: XDND a file swapped for a symlink after preview is refused at the drop; both regular files keep their bytes; no output")

    def revoked_after_preview():
        name = "copy-revoked-after-preview"
        directory, valid = case_directory(name)
        original = digest(valid)
        before = listing(directory)
        with XdndSource(xdo, display) as source:
            target = source.start(ORIGIN, {URI_LIST: uri_list(valid)}, actions=("copy", "move"))
            wedge_ready(source, target, "copy")
            source._set_action_list(("move",))
            source.x.XSync(source.dpy, 0)
            source.drop(target)
            source.release_button()
            wait_for(source.polled(lambda: source.finished is not None), f"{name} XdndFinished", 15)
            assert not source.finished.success, f"{name}: revoked Copy permission was accepted"
            assert source.copy_only_negotiation() == [], source.copy_only_negotiation()
        finish_quietly(name, directory, before, {valid: original})
        print("PASS: XDND Copy permission revoked after preview is rechecked at drop; no output or source change")

    def offered_only(name, action, actions="only-action", description=None):
        """A source whose offer must be refused. By default it lists only `action`; None omits the list."""
        offered = (action,) if actions == "only-action" else actions
        description = description or f"supports only {action}"
        directory, valid = case_directory(name)
        original = digest(valid)
        before = listing(directory)
        with XdndSource(xdo, display) as source:
            target = source.start(ORIGIN, {URI_LIST: uri_list(valid)}, actions=offered)
            source.enter(target)
            source.hover_until(
                target, source.anchor, lambda: bool(source.statuses),
                f"{name} action negotiation", wait_for, action=action,
            )
            deadline = time.monotonic() + 1.5
            while time.monotonic() < deadline:
                source.pump(0.05)
            accepted_statuses = [status for status in source.statuses if status.accepted]
            assert not accepted_statuses, (
                f"{name}: the destination accepted a source that {description}; "
                f"statuses={source.statuses}; it must refuse unless Copy is validly offered"
            )
            point = action_points().get("JPG") if visible() else None
            if point is not None:
                xdo("mousemove", *point)
                source.position(target, *point, action)
            source.drop(target)
            source.pump(0.8)
            if source.finished is not None:
                assert not source.finished.success, f"{name}: hostile drop from a source that {description} finished successfully"
            assert source.copy_only_negotiation() == [], source.copy_only_negotiation()
            source.release_button()
        finish_quietly(name, directory, before, {valid: original})
        print(f"PASS: XDND {name}: a source that {description} was refused; no output; regular bytes unchanged; one wheel reused")

    accepted("copy-proposed-baseline", "copy")
    accepted("copy-proposed-no-action-list", "copy", actions=None)
    accepted("move-proposed-copy-supported", "move")
    run_rejections()
    swapped_after_preview()
    revoked_after_preview()
    offered_only("move-only-offer", "move")
    offered_only("link-only-offer", "link")
    offered_only("move-proposed-no-action-list", "move", actions=None, description="proposes Move with no XdndActionList")
    offered_only(
        "empty-action-list", "copy", actions=RawProperty("ATOM", 32, []),
        description="publishes an explicitly empty XdndActionList",
    )
    offered_only(
        "unknown-action-list", "copy", actions=RawProperty("ATOM", 32, ["XdndActionBogus"]),
        description="lists only an unknown action",
    )
    offered_only(
        "wrong-type-action-list", "copy", actions=RawProperty("CARDINAL", 32, ["copy"]),
        description="publishes XdndActionList with the wrong property type",
    )
    offered_only(
        "truncated-action-list", "copy", actions=RawProperty("ATOM", 8, b"\x01\x02\x03\x04\x05\x06"),
        description="publishes a truncated 8-bit XdndActionList",
    )
    offered_only(
        "short-format-action-list", "copy", actions=RawProperty("ATOM", 16, [1, 2, 3]),
        description="publishes a 16-bit XdndActionList",
    )
    offered_only(
        "oversized-action-list", "copy", actions=("copy",) * 17,
        description="exceeds the bounded action-list read",
    )
    print("PASS: XDND security: every real negative payload and offer was refused over Copy-only negotiation; the one wheel was reused and Entropy survived")
