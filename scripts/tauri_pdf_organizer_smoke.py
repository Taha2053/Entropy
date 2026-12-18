#!/usr/bin/env python3
"""Private-display PDF organizer controls; qpdf/Poppler validate real outputs."""
from collections import deque
import hashlib
import json
from pathlib import Path
import subprocess
import time

import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib
from x11_smoke import request_window_close


def write_pdf(path, labels):
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", b"", b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    pages = []
    for label in labels:
        page = len(objects) + 1
        pages.append(page)
        stream = f"BT /F1 18 Tf 50 740 Td ({label}) Tj ET\n".encode("ascii")
        objects.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {page + 1} 0 R >>".encode())
        objects.append(f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"endstream")
    objects[1] = f"<< /Type /Pages /Count {len(pages)} /Kids [{' '.join(f'{p} 0 R' for p in pages)}] >>".encode()
    content = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = [0]
    for index, obj in enumerate(objects, 1):
        offsets.append(len(content))
        content.extend(f"{index} 0 obj\n".encode() + obj + b"\nendobj\n")
    xref = len(content)
    content.extend(f"xref\n0 {len(offsets)}\n0000000000 65535 f \n".encode())
    for offset in offsets[1:]:
        content.extend(f"{offset:010} 00000 n \n".encode())
    content.extend(f"trailer\n<< /Size {len(offsets)} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode())
    path.write_bytes(content)


def check_pdf_organizer(xdo, wait_for, environment, source_window, wheel, app_pid, scratch):
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("organizer checks require a private nonzero display")
    root = Path(scratch)
    input_dir = root / "pdf-organizer"
    input_dir.mkdir()
    source = input_dir / "source.pdf"
    write_pdf(source, ["PAGE_A", "PAGE_B", "PAGE_C"])
    original = hashlib.sha256(source.read_bytes()).digest()
    output_dir = root / "pdf-outputs"
    output_dir.mkdir()
    qpdf = Path(environment["ENTROPY_INSTALL_ROOT"]) / "engines/qpdf"

    def command(arguments):
        return subprocess.run([str(arg) for arg in arguments], env=environment, capture_output=True, text=True, timeout=20, check=True).stdout

    command([qpdf, "--check", source])

    def nodes(start=None, pid=app_pid):
        if start is None:
            desktop = Atspi.get_desktop(0)
            queue = deque(
                app for index in range(desktop.get_child_count())
                if (app := desktop.get_child_at_index(index)) is not None
                and app.get_process_id() == pid
            )
        else:
            queue = deque([start])
        visited = 0
        while queue and visited < 2048:
            node = queue.popleft()
            visited += 1
            try:
                name, role = node.get_name(), node.get_role_name()
                yield node, name, role
                for index in range(min(node.get_child_count(), 128)):
                    child = node.get_child_at_index(index)
                    if child is not None:
                        queue.append(child)
            except GLib.Error:
                continue

    def find(label, role=None, prefix=False):
        return next((node for node, name, kind in nodes() if (name.startswith(label) if prefix else name == label) and (role is None or kind == role)), None)

    def activate(label):
        node = wait_for(lambda: find(label, "push button"), f"{label} control", 8)
        assert node.get_action_iface().do_action(0), label

    def pages(count):
        return wait_for(
            lambda: find(f"Page {count}, ", prefix=True)
            and not find(f"Page {count + 1}, ", prefix=True),
            f"{count} organizer pages", 40,
        )

    def card(index):
        return wait_for(lambda: find(f"Page {index}, ", prefix=True), f"page {index} card", 8)

    def click_page(index):
        bounds = card(index).get_component_iface().get_extents(Atspi.CoordType.SCREEN)
        xdo("mousemove", str(bounds.x + bounds.width // 2), str(bounds.y + bounds.height // 2))
        xdo("click", "1")
        wait_for(lambda: card(index).get_state_set().contains(Atspi.StateType.SELECTED), f"page {index} selection", 5)

    def picker(title):
        window = wait_for(lambda: xdo("search", "--onlyvisible", "--name", f"^{title}$"), title, 8).splitlines()[0]
        wait_for(lambda: xdo("getwindowfocus") == window, f"{title} focus", 5)
        # The native chooser belongs to the portal, not Entropy.
        picker_pid = int(xdo("getwindowpid", window))
        return wait_for(
            lambda: next((node for node, name, role in nodes(pid=picker_pid)
                          if name.startswith(title) and role in ("dialog", "frame", "file chooser")
                          and any(kind == "combo box" for _, _, kind in nodes(node))), None),
            f"{title} populated chooser", 5,
        )

    def filename(chooser, path):
        def labelled_name(node, name, role):
            if role != "combo box":
                return False
            if name == "Name:":
                return True
            return any(
                relation.get_target(index).get_name() == "Name:"
                for relation in node.get_relation_set()
                if relation.get_relation_type() == Atspi.RelationType.LABELLED_BY
                for index in range(relation.get_n_targets())
            )
        name_field = next((node for node, name, role in nodes(chooser) if labelled_name(node, name, role)), None)
        assert name_field is not None, [(name, role) for _, name, role in nodes(chooser) if role == "combo box"]
        entry = next(node for node, _, role in nodes(name_field) if role in ("text", "entry"))
        assert entry.get_component_iface().grab_focus()
        xdo("key", "ctrl+a")
        xdo("type", "--clearmodifiers", "--delay", "0", str(path))
        wait_for(lambda: Atspi.Text.get_text(entry, 0, -1) == str(path), "explicit PDF filename", 5)

    def save(label, title, path):
        activate(label)
        chooser = picker(title)
        filename(chooser, path)
        save_button = next(node for node, name, role in nodes(chooser) if role == "push button" and name == "Save")
        assert save_button.get_action_iface().do_action(0)
        wait_for(path.is_file, f"validated {path.name}", 20)
        command([qpdf, "--check", path])

    def add(label, path):
        activate(label)
        chooser = picker("Add PDF files")
        filename(chooser, path)
        open_button = next(node for node, name, role in nodes(chooser) if role == "push button" and name == "Open")
        assert open_button.get_action_iface().do_action(0)
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Add PDF files$"), "PDF picker confirmation", 5)

    def prompt_has_text(phrase):
        prompt = find("PDF password required", "dialog")
        if prompt is None:
            return False
        for node, _, _ in nodes(prompt):
            try:
                text = node.get_text_iface()
                if text is not None and phrase in Atspi.Text.get_text(node, 0, -1):
                    return True
            except GLib.Error:
                pass
        return False

    def validate(path, labels, rotations):
        document = json.loads(command([qpdf, "--json", "--json-key=pages", "--json-key=qpdf", path]))
        assert len(document["pages"]) == len(labels)
        objects = document["qpdf"][1]
        for index, (page, label, rotation) in enumerate(zip(document["pages"], labels, rotations), 1):
            extracted = command(["/usr/bin/pdftotext", "-f", str(index), "-l", str(index), path, "-"])
            assert extracted.strip() == label, (index, extracted, label)
            dictionary = objects[f"obj:{page['object']}"]["value"]
            assert dictionary.get("/Rotate", 0) % 360 == rotation, dictionary

    xdo("windowactivate", "--sync", source_window)
    xdo("key", "ctrl+l")
    xdo("type", "--clearmodifiers", "--delay", "0", str(input_dir))
    xdo("key", "Return")
    wait_for(lambda: xdo("getwindowname", source_window).startswith(input_dir.name), "PDF source directory", 5)
    time.sleep(1)

    def open_wedge(label):
        def wedge_point():
            for panel, name, _ in nodes():
                if name != "Entropy actions" or not panel.get_state_set().contains(Atspi.StateType.SHOWING):
                    continue
                for node, action, _ in nodes(panel):
                    if action == label and node.get_role() == Atspi.Role.IMAGE:
                        bounds = node.get_component_iface().get_extents(Atspi.CoordType.SCREEN)
                        if bounds.width > 0 and bounds.height > 0:
                            return bounds.x + bounds.width // 2, bounds.y + bounds.height // 2
            return None

        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Control_L")
        try:
            shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "PDF tools wheel", 5)
            assert shown.splitlines() == [wheel]
            point = wait_for(wedge_point, f"accessible {label} wedge", 5)
            xdo("mousemove", *point)
            time.sleep(0.08)
        finally:
            xdo("keyup", "Control_L")

    open_wedge("Organize PDF")
    def organizer_window():
        windows = xdo("search", "--onlyvisible", "--pid", str(app_pid)).splitlines()
        return next((identifier for identifier in windows if identifier != wheel and xdo("getwindowname", identifier) == "Organize PDF"), None)
    organizer = wait_for(organizer_window, "native organizer", 15)
    wait_for(lambda: xdo("getwindowfocus") == organizer, "organizer focus", 5)
    try:
        pages(3)
        activate("Export PDF")
        picker("Export organized PDF")
        xdo("key", "Escape")
        wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Export organized PDF$"), "export cancellation", 5)
        assert not list(output_dir.iterdir())
        click_page(1)
        activate("Rotate right")
        click_page(2)
        activate("Duplicate")
        pages(4)
        activate("Undo")
        pages(3)
        activate("Redo")
        pages(4)
        click_page(4)
        activate("Delete")
        pages(3)
        exported = output_dir / "organized.pdf"
        save("Export PDF", "Export organized PDF", exported)
        validate(exported, ["PAGE_A", "PAGE_B", "PAGE_B"], [90, 0, 0])
        click_page(1)
        extracted = output_dir / "extracted.pdf"
        save("Extract selection", "Extract selected pages", extracted)
        validate(extracted, ["PAGE_A"], [90])
        click_page(2)
        split_dir = output_dir / "split"
        split_dir.mkdir()
        activate("Split at selection")
        chooser = picker("Choose split output folder")
        location = next(node for node, _, role in nodes(chooser) if role == "combo box")
        entry = next(node for node, _, role in nodes(location) if role in ("text", "entry"))
        assert entry.get_component_iface().grab_focus()
        xdo("key", "ctrl+a")
        folder = f"{split_dir}/"
        xdo("type", "--clearmodifiers", "--delay", "0", folder)
        wait_for(lambda: Atspi.Text.get_text(entry, 0, -1) == folder, "explicit folder location", 5)
        xdo("key", "Return")
        time.sleep(0.3)
        if xdo("search", "--onlyvisible", "--name", "^Choose split output folder$"):
            accept = next(node for node, name, role in nodes(chooser)
                          if role == "push button" and name in ("OK", "Select", "Open"))
            assert accept.get_action_iface().do_action(0)
            wait_for(lambda: not xdo("search", "--onlyvisible", "--name", "^Choose split output folder$"), "folder confirmation", 5)
        wait_for(lambda: len(list(split_dir.glob("*.pdf"))) == 2, "split publications", 20)
        split = sorted(split_dir.glob("*.pdf"))
        for path in split:
            command([qpdf, "--check", path])
        validate(split[0], ["PAGE_A"], [90])
        validate(split[1], ["PAGE_B", "PAGE_B"], [0, 0])
        assert hashlib.sha256(source.read_bytes()).digest() == original
        added = input_dir / "added.pdf"
        inserted = input_dir / "inserted.pdf"
        plain = input_dir / "plain.pdf"
        encrypted = input_dir / "encrypted.pdf"
        write_pdf(added, ["PAGE_D"])
        write_pdf(inserted, ["PAGE_E"])
        write_pdf(plain, ["PAGE_F"])
        command([qpdf, "--encrypt", "entropy-smoke", "entropy-owner", "256", "--", plain, encrypted])
        originals = {path: hashlib.sha256(path.read_bytes()).digest() for path in (source, added, inserted, encrypted)}
        add("Add PDFs", added)
        pages(4)
        click_page(2)
        add("Insert PDFs after the last selected page", inserted)
        pages(5)
        assert find("Page 3, inserted.pdf page 1, 0 degrees") is not None
        start = card(5).get_component_iface().get_extents(Atspi.CoordType.SCREEN)
        target = card(1).get_component_iface().get_extents(Atspi.CoordType.SCREEN)
        sx, sy = start.x + start.width // 2, start.y + start.height // 2
        tx, ty = target.x + target.width // 2, target.y + target.height // 2
        xdo("mousemove", str(sx), str(sy))
        xdo("mousedown", "1")
        time.sleep(0.15)
        for step in range(1, 13):
            xdo("mousemove", str(round(sx + (tx - sx) * step / 12)), str(round(sy + (ty - sy) * step / 12)))
            time.sleep(0.03)
        xdo("mouseup", "1")
        wait_for(lambda: find("Page 1, added.pdf page 1, 0 degrees"), "native page drag reorder", 5)
        add("Add PDFs", encrypted)
        field = wait_for(lambda: find("Password for encrypted.pdf"), "password prompt", 15)
        assert field.get_component_iface().grab_focus()
        xdo("type", "--clearmodifiers", "--delay", "0", "wrong-password")
        xdo("key", "Return")
        wait_for(lambda: prompt_has_text("That password did not open the file. Try again."), "password retry", 15)
        field = find("Password for encrypted.pdf")
        assert field is not None and field.get_component_iface().grab_focus()
        xdo("type", "--clearmodifiers", "--delay", "0", "entropy-smoke")
        xdo("key", "Return")
        pages(6)
        combined = output_dir / "combined.pdf"
        save("Export PDF", "Export organized PDF", combined)
        validate(combined, ["PAGE_D", "PAGE_A", "PAGE_B", "PAGE_E", "PAGE_B", "PAGE_F"], [0, 90, 0, 0, 0, 0])
        for path, digest in originals.items():
            assert hashlib.sha256(path.read_bytes()).digest() == digest, path
        request_window_close(organizer)
        wait_for(lambda: not xdo("getwindowgeometry", organizer), "organizer destruction", 8)
        print("PASS: native isolated PDF import, rotate/duplicate/delete/undo/redo, export Cancel/Run, extraction, split, append/insert, drag reorder and password retry; qpdf rotations and Poppler selectable text; all source SHA-256 unchanged")
    except Exception:
        frame = find("Organize PDF", "frame")
        for node, name, role in nodes(frame):
            text = ""
            if role not in ("entry", "password text"):
                try:
                    if node.get_text_iface() is not None:
                        text = Atspi.Text.get_text(node, 0, 2048)
                except GLib.Error:
                    pass
            if name or text:
                print("Organizer accessibility:", role, repr(name), repr(text))
        print("Output directory entries:", [path.name for path in output_dir.iterdir()])
        print("Fixture PDF locations:", sorted(str(path.relative_to(root)) for path in root.rglob("*.pdf")))
        raise
