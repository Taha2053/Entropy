#!/usr/bin/env python3
"""Real native Convert-wheel checks for Office-family sources and targets.

Contract (same private-surface conventions as tauri_conversion_smoke):
    check_office_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch)
runs against an already-running Entropy daemon, a focused local Dolphin window on a private
nonzero X display, ENTROPY_INSTALL_ROOT pointing at the verified private bundle and an empty
private ``scratch`` directory. Run only through smoke-tauri-wheel.py --convert-office.

Each batch puts several same-format fixtures (distinct stems, so no output name is shared; XLSX and ODS run as separate batches because mixed formats never show the wheel) in one
directory, navigates real Dolphin there, selects everything, holds Shift, moves the pointer to
the wedge found through accessibility (action_points, never fixed slots) and releases. Every
published file is then decoded by validators that share no code with the product: the private
qpdf, Poppler (pdfinfo, pdftotext, pdftoppm from /usr/bin), Pillow, and stdlib csv/zipfile/
ElementTree. Source bytes, the exact set of published names (multi-sheet and multi-slide
sources publish one file per sheet or slide, every one of them is validated) and leftover
staging files are checked.

Matrix (routes from conversion_wheel_items in entropy-core/src/capabilities.rs):
    Slide        pptx, ppt (input-only), two-slide pptx -> PDF, JPG, PNG
    Spreadsheet  xlsx, ods, xls (input-only), two-sheet xlsx -> CSV, TSV, PDF; xlsx -> ODS and ods -> XLSX
                 (decoded from the package XML: sheet names and order, typed cells; one file per workbook)
    Document     docx -> PDF, EPUB, TXT (TXT also proves no silent overwrite: a decoy is planted
                 on the destination after the selection was captured, the output is renamed);
                 one- and two-page docx -> PAGES, Markdown, HTML (XML/HTML metacharacters in the text)
    PDF          one page with text and a filled rectangle -> DOCX, PPTX, JPG, PNG; text-only PDFs
                 (that page and a two-page, two-line-per-page one) -> PAGES, XLSX, EPUB, TXT, MD.
                 The plain-format targets are validated for page text, page order and package
                 structure only; PDF graphics are not asserted for them (the engine exports text).
                 PAGES is read as the shared engine's own format (a ZIP holding index.xml in the legacy
                 iWork XML schema), never assumed to be Apple's current proprietary container.

Fixtures: DOCX/PPTX/XLSX/ODS/PDF are built here from stdlib XML/ZIP/bytes. The binary legacy PPT
and XLS are written by the private LibreOffice itself (soffice.bin from the bundle manifest
under an env-cleared environment, isolated HOME and profile, absolute bundle paths, no PATH)
from those OOXML fixtures. No runtime PATH engine produces a fixture or an output.
"""
import csv
import hashlib
import io
import json
import posixpath
import re
import shutil
import subprocess
import tempfile
import time
import urllib.parse
import zipfile
from decimal import Decimal
from html.parser import HTMLParser
from pathlib import Path
from xml.etree import ElementTree
from xml.sax.saxutils import escape

from PIL import Image

POPPLER_PATH = "/usr/bin:/bin"
OFFICE_TIMEOUT = 150
NATIVE_TIMEOUT = 60

MODERN_ROUTES = (
    "slides-pdf", "slides-jpg", "slides-png",
    "sheets-csv", "sheets-tsv", "sheets-pdf",
    "docx-pdf", "docx-epub", "docx-txt",
    "pdf-docx", "pdf-pptx", "pdf-jpg", "pdf-png",
    "sheets-ods", "sheets-xlsx",
    "docx-pages", "docx-md", "docx-html",
    "pdf-pages", "pdf-xlsx", "pdf-epub", "pdf-txt", "pdf-md",
)
LEGACY_ROUTES = (
    "slides-pdf", "slides-jpg", "slides-png",
    "sheets-csv", "sheets-tsv", "sheets-pdf",
)

TABLE = [
    ["name", "note", "qty"],
    ["alpha", "has, comma", "1"],
    ["beta", 'say "hi"', "2.5"],
    ["café", "日本語", "3"],
]
SHEETS_TWO = {
    "Alpha": [["id", "label"], ["1", "first"], ["2", "second, with comma"]],
    "Beta": [["k", "v"], ["x", "café"], ["y", 'q"uote']],
}
DOC_LINES = ["Entropy office document", "Second paragraph, café"]
PDF_MARKER = "ENTROPY OFFICE PDF"
# Two DOCX pages (a page-break paragraph between them) with XML/HTML-significant characters.
DOC_MARKED_PAGES = [
    ["Fish & Chips <b>bold</b>", "Tom's \"quote\" café"],
    ["Second page line", "日本語 α"],
]
# Text-only PDF pages, one text object per line. ASCII only; the page font declares /WinAnsiEncoding so 0x27 is
# quotesingle in every reader (an unencoded Type1 Helvetica falls back to StandardEncoding, where 0x27 is quoteright).
PDF_TEXT_PAGES = [
    ["ENTROPY TABLE ONE", "alpha 1 & beta <2>"],
    ["ENTROPY TABLE TWO", "gamma 3.5 \"q\" 'x'"],
]

# Slide geometry shared by the fixture and the validators (EMU, 10 in x 5.625 in).
SLIDE_EMU = (9144000, 5143500)
SLIDE_PIXELS_300 = (3000, 1688)
SLIDE_POINTS = (720.0, 405.0)
SLIDE_RECT_CENTER = (0.25, 0.6667)  # fraction of the slide; filled black rectangle
SLIDE_TEXT_BAND = (0.05, 0.08, 0.65, 0.27)
PDF_POINTS = (200.0, 200.0)
PDF_PIXELS_300 = (833, 833)
PDF_RECT_CENTER = (0.35, 0.8)
PDF_TEXT_BAND = (0.08, 0.15, 0.9, 0.30)

NS_A = "http://schemas.openxmlformats.org/drawingml/2006/main"
NS_R = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
NS_P = "http://schemas.openxmlformats.org/presentationml/2006/main"
NS_S = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
NS_W = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
NS_PKG_REL = "http://schemas.openxmlformats.org/package/2006/relationships"
NS_CT = "http://schemas.openxmlformats.org/package/2006/content-types"
NS_OFFICE = "urn:oasis:names:tc:opendocument:xmlns:office:1.0"
NS_TABLE = "urn:oasis:names:tc:opendocument:xmlns:table:1.0"
NS_TEXT = "urn:oasis:names:tc:opendocument:xmlns:text:1.0"
NS_MANIFEST = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"
NS_OPS = "http://www.idpf.org/2007/ops"
NS_SL = "http://developer.apple.com/namespaces/sl"
NS_SF = "http://developer.apple.com/namespaces/sf"
NS_SFA = "http://developer.apple.com/namespaces/sfa"
ODS_MIMETYPE = "application/vnd.oasis.opendocument.spreadsheet"
XML_DECL = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
CT_MAIN = "application/vnd.openxmlformats-officedocument."
LEGACY_PPT_STREAM = "PowerPoint Document".encode("utf-16-le")
LEGACY_XLS_STREAMS = ("Workbook".encode("utf-16-le"), "Book".encode("utf-16-le"))
OLE_MAGIC = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"


# ----- Independent readers (no production code involved) -----

def local(tag):
    return tag.rsplit("}", 1)[-1]


def squash(text):
    return "".join(text.split())


def column_name(index):
    name = ""
    index += 1
    while index:
        index, remainder = divmod(index - 1, 26)
        name = chr(65 + remainder) + name
    return name


def is_number(text):
    return re.fullmatch(r"-?\d+(\.\d+)?", text) is not None


def table_bytes(table, delimiter):
    """RFC 4180 style records with CRLF, quoting only when needed (the stdlib writer's rules)."""
    buffer = io.StringIO()
    csv.writer(buffer, delimiter=delimiter, lineterminator="\r\n").writerows(table)
    return buffer.getvalue().encode("utf-8")


def sheet_pdf_lines(name, table):
    lines = [name]
    for row, record in enumerate(table, 1):
        for column, value in enumerate(record):
            lines.append(f"{column_name(column)}{row}: {value}")
    return lines


def opc_check(archive):
    """ZIP integrity plus OPC well-formedness; returns {part name: parsed XML root}."""
    names = archive.namelist()
    assert len(names) == len(set(names)), "duplicate ZIP entries"
    assert archive.testzip() is None, "corrupt ZIP member"
    assert "[Content_Types].xml" in names, "no [Content_Types].xml"
    parts = {}
    for name in names:
        if name.endswith((".xml", ".rels")):
            parts[name] = ElementTree.fromstring(archive.read(name))
    types = parts["[Content_Types].xml"]
    assert local(types.tag) == "Types", types.tag
    for element in types:
        if local(element.tag) == "Override":
            assert element.get("PartName").lstrip("/") in names, element.get("PartName")
    for name, root in parts.items():
        if not name.endswith(".rels"):
            continue
        base = posixpath.dirname(posixpath.dirname(name))
        for relationship in root:
            if relationship.get("TargetMode") == "External":
                continue
            target = relationship.get("Target")
            resolved = target.lstrip("/") if target.startswith("/") else posixpath.normpath(posixpath.join(base, target))
            assert resolved in names, (name, target)
    return parts


def relationship_targets(parts, rels_name, base):
    resolved = {}
    for relationship in parts[rels_name]:
        target = relationship.get("Target")
        resolved[relationship.get("Id")] = target.lstrip("/") if target.startswith("/") else posixpath.normpath(posixpath.join(base, target))
    return resolved


def pptx_facts(path):
    """(slide texts with whitespace removed, slide shape counts, (cx, cy) in EMU) of a PPTX."""
    with zipfile.ZipFile(path) as archive:
        parts = opc_check(archive)
    assert "ppt/presentation.xml" in parts, "not a PPTX: no ppt/presentation.xml"
    presentation = parts["ppt/presentation.xml"]
    size = [e for e in presentation.iter() if local(e.tag) == "sldSz"]
    assert len(size) == 1, "PPTX has no slide size"
    targets = relationship_targets(parts, "ppt/_rels/presentation.xml.rels", "ppt")
    texts, shapes = [], []
    for slide in (e for e in presentation.iter() if local(e.tag) == "sldId"):
        part = targets[slide.get(f"{{{NS_R}}}id")]
        root = parts[part]
        texts.append(squash("".join(e.text or "" for e in root.iter() if local(e.tag) == "t")))
        shapes.append(sum(1 for e in root.iter() if local(e.tag) in ("sp", "pic", "cxnSp", "graphicFrame")))
    return texts, shapes, (int(size[0].get("cx")), int(size[0].get("cy")))


def docx_facts(path):
    """(body text with whitespace removed, raw document.xml bytes) of a DOCX."""
    with zipfile.ZipFile(path) as archive:
        parts = opc_check(archive)
        raw = archive.read("word/document.xml")
    root = parts["word/document.xml"]
    assert local(root.tag) == "document", root.tag
    assert any(local(e.tag) == "body" for e in root), "DOCX has no body"
    return squash("".join(e.text or "" for e in root.iter() if local(e.tag) == "t")), raw


def epub_pages(path):
    with zipfile.ZipFile(path) as archive:
        assert archive.testzip() is None
        infos = archive.infolist()
        assert infos[0].filename == "mimetype" and infos[0].compress_type == zipfile.ZIP_STORED, "mimetype must be first and stored"
        assert archive.read("mimetype") == b"application/epub+zip"
        names = set(archive.namelist())
        container = ElementTree.fromstring(archive.read("META-INF/container.xml"))
        rootfiles = [e for e in container.iter() if local(e.tag) == "rootfile"]
        assert len(rootfiles) == 1, "EPUB needs exactly one rootfile"
        opf_path = rootfiles[0].get("full-path")
        opf = ElementTree.fromstring(archive.read(opf_path))
        base = posixpath.dirname(opf_path)
        assert any(local(e.tag) == "title" and (e.text or "").strip() for e in opf.iter()), "EPUB has no dc:title"
        assert any(local(e.tag) == "identifier" and (e.text or "").strip() for e in opf.iter()), "EPUB has no dc:identifier"
        manifest = {e.get("id"): e.get("href") for e in opf.iter() if local(e.tag) == "item"}
        for href in manifest.values():
            assert posixpath.normpath(posixpath.join(base, href)) in names, href
        spine = [e.get("idref") for e in opf.iter() if local(e.tag) == "itemref"]
        assert spine and all(idref in manifest for idref in spine), spine
        pages = []
        for idref in spine:
            page = ElementTree.fromstring(archive.read(posixpath.normpath(posixpath.join(base, manifest[idref]))))
            pages.append("".join(e.text or "" for e in page.iter() if local(e.tag) == "pre"))
        return pages


def cell_position(reference):
    """(zero-based row, zero-based column) of an A1 reference."""
    match = re.fullmatch(r"([A-Z]+)(\d+)", reference or "")
    assert match, f"bad cell reference {reference!r}"
    column = 0
    for letter in match.group(1):
        column = column * 26 + ord(letter) - 64
    return int(match.group(2)) - 1, column - 1


def expected_cells(table):
    """Typed cell map of a fixture table: numeric text is a number, anything else a string."""
    return {
        (row, column): ("n", Decimal(value)) if is_number(value) else ("s", value)
        for row, record in enumerate(table) for column, value in enumerate(record)
    }


def xlsx_sheets(path):
    """[(sheet name, {(row, column): (kind, value)})] of an XLSX, resolved through its package relationships."""
    with zipfile.ZipFile(path) as archive:
        parts = opc_check(archive)
    assert "xl/workbook.xml" in parts, "not an XLSX: no xl/workbook.xml"
    workbook = parts["xl/workbook.xml"]
    assert workbook.tag == f"{{{NS_S}}}workbook", workbook.tag
    overrides = {e.get("PartName"): e.get("ContentType") for e in parts["[Content_Types].xml"] if local(e.tag) == "Override"}
    assert overrides.get("/xl/workbook.xml") == CT_MAIN + "spreadsheetml.sheet.main+xml", overrides
    shared = []
    if "xl/sharedStrings.xml" in parts:
        shared = ["".join(t.text or "" for t in item.iter() if local(t.tag) == "t")
                  for item in parts["xl/sharedStrings.xml"] if local(item.tag) == "si"]
    targets = relationship_targets(parts, "xl/_rels/workbook.xml.rels", "xl")
    sheets, names, identifiers = [], set(), set()
    for sheet in (e for e in workbook.iter() if local(e.tag) == "sheet"):
        name, identifier = sheet.get("name"), sheet.get("sheetId")
        assert name and name not in names and identifier not in identifiers, (name, identifier)
        names.add(name)
        identifiers.add(identifier)
        part = targets[sheet.get(f"{{{NS_R}}}id")]
        assert overrides.get("/" + part) == CT_MAIN + "spreadsheetml.worksheet+xml", (part, overrides)
        worksheet = parts[part]
        assert worksheet.tag == f"{{{NS_S}}}worksheet", worksheet.tag
        cells, last = {}, (-1, -1)
        for row in (e for e in worksheet.iter() if local(e.tag) == "row"):
            for cell in (e for e in row if local(e.tag) == "c"):
                position = cell_position(cell.get("r"))
                assert position > last, f"{name}: cells out of order at {cell.get('r')}"
                if row.get("r") is not None:
                    assert int(row.get("r")) - 1 == position[0], f"{name}: cell {cell.get('r')} in row {row.get('r')}"
                last = position
                kind = cell.get("t")
                value = next((e for e in cell if local(e.tag) == "v"), None)
                inline = next((e for e in cell if local(e.tag) == "is"), None)
                if kind == "inlineStr":
                    assert inline is not None, f"{name}: inlineStr cell {cell.get('r')} has no <is>"
                    cells[position] = ("s", "".join(t.text or "" for t in inline.iter() if local(t.tag) == "t"))
                elif value is None:
                    continue
                elif kind == "s":
                    cells[position] = ("s", shared[int(value.text)])
                elif kind == "str":
                    cells[position] = ("s", value.text or "")
                elif kind in ("b", "e", "d"):
                    cells[position] = (kind, (value.text or "").strip())
                else:
                    assert kind in (None, "n"), f"{name}: unknown cell type {kind}"
                    cells[position] = ("n", Decimal((value.text or "").strip()))
        sheets.append((name, cells))
    assert sheets, "XLSX has no sheets"
    return sheets


def ods_inline(node):
    """ODF paragraph text: spaces, tabs and line breaks are elements, not characters."""
    text = node.text or ""
    for child in node:
        name = local(child.tag)
        if name == "s":
            text += " " * int(child.get(f"{{{NS_TEXT}}}c", "1"))
        elif name == "tab":
            text += "\t"
        elif name == "line-break":
            text += "\n"
        else:
            text += ods_inline(child)
        text += child.tail or ""
    return text


def ods_rows(parent):
    for child in parent:
        if local(child.tag) == "table-row":
            yield child
        elif local(child.tag) in ("table-row-group", "table-header-rows", "table-rows"):
            yield from ods_rows(child)


def ods_cell_value(cell):
    kind = cell.get(f"{{{NS_OFFICE}}}value-type")
    if kind is None:
        return None
    if kind in ("float", "percentage", "currency"):
        return "n", Decimal(cell.get(f"{{{NS_OFFICE}}}value"))
    if kind == "string":
        text = "\n".join(ods_inline(p) for p in cell if local(p.tag) == "p")
        attribute = cell.get(f"{{{NS_OFFICE}}}string-value")
        assert attribute is None or attribute == text, (attribute, text)
        return "s", text
    if kind == "boolean":
        return "b", cell.get(f"{{{NS_OFFICE}}}boolean-value")
    if kind == "date":
        return "d", cell.get(f"{{{NS_OFFICE}}}date-value")
    raise AssertionError(f"unknown ODS value type {kind}")


def ods_sheets(path):
    """[(table name, {(row, column): (kind, value)})] of an ODS, after the ODF packaging rules."""
    with zipfile.ZipFile(path) as archive:
        assert archive.testzip() is None, "corrupt ZIP member"
        infos = archive.infolist()
        names = [info.filename for info in infos]
        assert len(names) == len(set(names)), "duplicate ZIP entries"
        assert names[0] == "mimetype", f"ODS mimetype must be the first entry, got {names[0]}"
        assert infos[0].compress_type == zipfile.ZIP_STORED, \
            "ODS mimetype entry is compressed; ODF packaging requires it stored so the type can be sniffed"
        assert archive.read("mimetype") == ODS_MIMETYPE.encode("ascii"), archive.read("mimetype")
        manifest = ElementTree.fromstring(archive.read("META-INF/manifest.xml"))
        content = ElementTree.fromstring(archive.read("content.xml"))
    entries = {e.get(f"{{{NS_MANIFEST}}}full-path"): e.get(f"{{{NS_MANIFEST}}}media-type")
               for e in manifest if local(e.tag) == "file-entry"}
    assert entries.get("/") == ODS_MIMETYPE and entries.get("content.xml") == "text/xml", entries
    assert content.tag == f"{{{NS_OFFICE}}}document-content", content.tag
    spreadsheet = [e for e in content.iter() if local(e.tag) == "spreadsheet"]
    assert len(spreadsheet) == 1, "ODS needs exactly one office:spreadsheet"
    sheets = []
    for table in (e for e in spreadsheet[0] if local(e.tag) == "table"):
        cells, row = {}, 0
        for row_node in ods_rows(table):
            row_repeat = int(row_node.get(f"{{{NS_TABLE}}}number-rows-repeated", "1"))
            filled, column = [], 0
            for cell in row_node:
                if local(cell.tag) not in ("table-cell", "covered-table-cell"):
                    continue
                column_repeat = int(cell.get(f"{{{NS_TABLE}}}number-columns-repeated", "1"))
                value = ods_cell_value(cell)
                if value is not None:
                    assert column_repeat <= 1024, "implausible repeated value cells"
                    filled.extend((column + offset, value) for offset in range(column_repeat))
                column += column_repeat
            if filled:
                assert row_repeat <= 1024, "implausible repeated value rows"
                for offset in range(row_repeat):
                    for column, value in filled:
                        cells[(row + offset, column)] = value
            row += row_repeat
        sheets.append((table.get(f"{{{NS_TABLE}}}name"), cells))
    assert sheets and len({name for name, _ in sheets}) == len(sheets), [name for name, _ in sheets]
    return sheets


def pages_facts(path):
    """(title, generator, page texts) of the shared engine's Pages package (legacy iWork XML in index.xml)."""
    sf_p, sf_br, sf_tab, sf_pgbr = (f"{{{NS_SF}}}{name}" for name in ("p", "br", "tab", "pgbr"))
    with zipfile.ZipFile(path) as archive:
        assert archive.testzip() is None, "corrupt ZIP member"
        names = archive.namelist()
        assert len(names) == len(set(names)), "duplicate ZIP entries"
        assert "index.xml" in names, f"Pages package has no index.xml: {names}"
        assert not any(name.lower().endswith(".iwa") or name.startswith("Index/") for name in names), \
            f"unexpected modern Pages members: {names}"
        root = ElementTree.fromstring(archive.read("index.xml"))
    assert root.tag == f"{{{NS_SL}}}document", root.tag
    assert root.get(f"{{{NS_SL}}}version"), "Pages document has no sl:version"
    title_string = root.find(f"{{{NS_SF}}}metadata/{{{NS_SF}}}title/{{{NS_SF}}}string")
    assert title_string is not None, "Pages document has no sf:metadata title"
    bodies = [e for e in root if e.tag == f"{{{NS_SF}}}text-storage" and e.get(f"{{{NS_SF}}}kind") == "body"]
    assert len(bodies) == 1, "Pages document needs exactly one body text storage"
    text_bodies = [e for e in bodies[0] if e.tag == f"{{{NS_SF}}}text-body"]
    assert len(text_bodies) == 1, "Pages body has no single sf:text-body"
    pages, current = [], [""]

    def walk(node, inside):
        inside = inside or node.tag == sf_p
        if inside and node.text:
            current[0] += node.text
        for child in node:
            if inside and child.tag == sf_br:
                current[0] += "\n"
            elif inside and child.tag == sf_tab:
                current[0] += "\t"
            elif inside and child.tag == sf_pgbr:
                pages.append(current[0])
                current[0] = ""
            else:
                walk(child, inside)
            if inside and child.tail:
                current[0] += child.tail

    walk(text_bodies[0], False)
    pages.append(current[0])
    return title_string.get(f"{{{NS_SFA}}}string"), root.get(f"{{{NS_SL}}}generator"), pages


class HtmlFacts(HTMLParser):
    """Strict reader for exported HTML: balanced tags, head metadata and page/paragraph structure."""
    VOID = {"meta"}
    ALLOWED = {"html", "head", "meta", "title", "style", "body", "div", "h2", "p"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.stack, self.tags, self.pages = [], set(), []
        self.doctype = self.language = self.charset = None
        self.title = ""

    def handle_decl(self, decl):
        self.doctype = decl

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        self.tags.add(tag)
        if tag == "html":
            self.language = attrs.get("lang")
        elif tag == "meta":
            self.charset = attrs.get("charset")
        elif tag == "div":
            assert self.stack[-1:] == ["body"] and attrs.get("class") == "page", (self.stack, attrs)
            self.pages.append(["", []])
        elif tag == "h2":
            assert self.stack[-1:] == ["div"], self.stack
        elif tag == "p":
            assert self.stack[-1:] == ["div"], self.stack
            self.pages[-1][1].append("")
        if tag not in self.VOID:
            self.stack.append(tag)

    def handle_endtag(self, tag):
        assert self.stack and self.stack.pop() == tag, f"unbalanced </{tag}>"

    def handle_data(self, data):
        top = self.stack[-1] if self.stack else None
        if top == "title":
            self.title += data
        elif top == "h2":
            self.pages[-1][0] += data
        elif top == "p":
            self.pages[-1][1][-1] += data
        else:
            assert top == "style" or not data.strip(), f"stray text in <{top}>: {data!r}"


def html_facts(path):
    parser = HtmlFacts()
    parser.feed(path.read_bytes().decode("utf-8"))
    parser.close()
    assert not parser.stack, f"unclosed tags: {parser.stack}"
    return parser


def md_pages(path):
    """Page bodies of Markdown made of '# Page N' sections joined by horizontal rules."""
    data = path.read_bytes()
    assert not data.startswith(b"\xef\xbb\xbf") and b"\r" not in data, "unexpected BOM or CR"
    pages = []
    for number, chunk in enumerate(data.decode("utf-8").split("\n\n---\n\n"), 1):
        heading = f"# Page {number}\n\n"
        assert chunk.startswith(heading), (number, chunk[:60])
        pages.append(chunk[len(heading):])
    return pages


def epub_navigation(path):
    """(title, [(resolved href, label)] of the EPUB 3 nav document, resolved spine hrefs); checks the nav wiring."""
    with zipfile.ZipFile(path) as archive:
        container = ElementTree.fromstring(archive.read("META-INF/container.xml"))
        opf_path = next(e.get("full-path") for e in container.iter() if local(e.tag) == "rootfile")
        opf = ElementTree.fromstring(archive.read(opf_path))
        base = posixpath.dirname(opf_path)
        items = {e.get("id"): e for e in opf.iter() if local(e.tag) == "item"}
        navs = [e for e in items.values() if "nav" in (e.get("properties") or "").split()]
        assert len(navs) == 1, "EPUB 3 needs exactly one manifest item with properties=nav"
        nav_name = posixpath.normpath(posixpath.join(base, navs[0].get("href")))
        nav = ElementTree.fromstring(archive.read(nav_name))
    version, unique = opf.get("version"), opf.get("unique-identifier")
    assert version and version.startswith("3"), version
    assert any(local(e.tag) == "identifier" and e.get("id") == unique for e in opf.iter()), "unique-identifier unresolved"
    modified = [e.text or "" for e in opf.iter() if local(e.tag) == "meta" and e.get("property") == "dcterms:modified"]
    assert len(modified) == 1 and re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", modified[0]), modified
    toc = [e for e in nav.iter() if local(e.tag) == "nav" and e.get(f"{{{NS_OPS}}}type") == "toc"]
    assert len(toc) == 1, "nav document needs exactly one toc"
    entries = [(posixpath.normpath(posixpath.join(posixpath.dirname(nav_name), a.get("href"))), "".join(a.itertext()).strip())
               for a in toc[0].iter() if local(a.tag) == "a"]
    spine = [posixpath.normpath(posixpath.join(base, items[e.get("idref")].get("href")))
             for e in opf.iter() if local(e.tag) == "itemref"]
    title = next((e.text or "" for e in opf.iter() if local(e.tag) == "title"), "")
    return title, entries, spine


# ----- Fixture builders (stdlib XML/ZIP only) -----

def zip_parts(path, parts, first=None):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        if first:
            archive.writestr(zipfile.ZipInfo(first[0]), first[1], compress_type=zipfile.ZIP_STORED)
        for name, data in parts:
            archive.writestr(name, data)


def content_types(defaults, overrides):
    body = "".join(f'<Default Extension="{e}" ContentType="{t}"/>' for e, t in defaults)
    body += "".join(f'<Override PartName="{p}" ContentType="{t}"/>' for p, t in overrides)
    return XML_DECL + f'<Types xmlns="{NS_CT}">{body}</Types>'


def relationships(items):
    body = "".join(f'<Relationship Id="{i}" Type="{t}" Target="{g}"/>' for i, t, g in items)
    return XML_DECL + f'<Relationships xmlns="{NS_PKG_REL}">{body}</Relationships>'


RELS_XML = ("rels", "application/vnd.openxmlformats-package.relationships+xml")
DEFAULT_XML = ("xml", "application/xml")


def build_pptx(path, slides):
    ns = f'xmlns:a="{NS_A}" xmlns:r="{NS_R}" xmlns:p="{NS_P}"'
    group = ('<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm>'
             '<a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>')
    slide_rel = relationships([("rId1", NS_R + "/slideLayout", "../slideLayouts/slideLayout1.xml")])

    def slide(number):
        text = (
            '<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr>'
            '<a:xfrm><a:off x="457200" y="457200"/><a:ext cx="8229600" cy="914400"/></a:xfrm>'
            '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody>'
            '<a:bodyPr wrap="square" rtlCol="0"><a:noAutofit/></a:bodyPr><a:lstStyle/><a:p><a:r>'
            '<a:rPr lang="en-US" sz="4000"><a:solidFill><a:srgbClr val="000000"/></a:solidFill>'
            '<a:latin typeface="Noto Sans"/></a:rPr><a:t>ENTROPY SLIDE ' + str(number) + '</a:t></a:r></a:p></p:txBody></p:sp>'
        )
        block = (
            '<p:sp><p:nvSpPr><p:cNvPr id="3" name="Block"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr>'
            '<a:xfrm><a:off x="457200" y="2743200"/><a:ext cx="3657600" cy="1371600"/></a:xfrm>'
            '<a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="000000"/></a:solidFill>'
            '<a:ln><a:noFill/></a:ln></p:spPr></p:sp>'
        )
        return (XML_DECL + f'<p:sld {ns}><p:cSld><p:spTree>{group}{text}{block}</p:spTree></p:cSld>'
                '<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>')

    master = (
        XML_DECL + f'<p:sldMaster {ns}><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>'
        f'<a:effectLst/></p:bgPr></p:bg><p:spTree>{group}</p:spTree></p:cSld>'
        '<p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" '
        'accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>'
        '<p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst></p:sldMaster>'
    )
    layout = (
        XML_DECL + f'<p:sldLayout {ns} type="blank" preserve="1"><p:cSld name="Blank"><p:spTree>{group}</p:spTree></p:cSld>'
        '<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>'
    )

    def fills(count):
        return "".join('<a:solidFill><a:schemeClr val="phClr"/></a:solidFill>' for _ in range(count))

    lines = "".join('<a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln>' for _ in range(3))
    effects = "".join("<a:effectStyle><a:effectLst/></a:effectStyle>" for _ in range(3))
    accents = "".join(f'<a:accent{i}><a:srgbClr val="2447F5"/></a:accent{i}>' for i in range(1, 7))
    font = '<a:latin typeface="Noto Sans"/><a:ea typeface=""/><a:cs typeface=""/>'
    theme = (
        XML_DECL + f'<a:theme xmlns:a="{NS_A}" name="Entropy"><a:themeElements><a:clrScheme name="Entropy">'
        '<a:dk1><a:srgbClr val="000000"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1>'
        '<a:dk2><a:srgbClr val="1F2937"/></a:dk2><a:lt2><a:srgbClr val="F3F4F6"/></a:lt2>' + accents +
        '<a:hlink><a:srgbClr val="2447F5"/></a:hlink><a:folHlink><a:srgbClr val="2447F5"/></a:folHlink></a:clrScheme>'
        f'<a:fontScheme name="Entropy"><a:majorFont>{font}</a:majorFont><a:minorFont>{font}</a:minorFont></a:fontScheme>'
        f'<a:fmtScheme name="Entropy"><a:fillStyleLst>{fills(3)}</a:fillStyleLst><a:lnStyleLst>{lines}</a:lnStyleLst>'
        f'<a:effectStyleLst>{effects}</a:effectStyleLst><a:bgFillStyleLst>{fills(3)}</a:bgFillStyleLst></a:fmtScheme>'
        '</a:themeElements></a:theme>'
    )
    slide_ids = "".join(f'<p:sldId id="{255 + n}" r:id="rId{2 + n}"/>' for n in range(1, slides + 1))
    presentation = (
        XML_DECL + f'<p:presentation {ns}><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>'
        f'<p:sldIdLst>{slide_ids}</p:sldIdLst><p:sldSz cx="{SLIDE_EMU[0]}" cy="{SLIDE_EMU[1]}"/>'
        '<p:notesSz cx="6858000" cy="9144000"/></p:presentation>'
    )
    overrides = [
        ("/ppt/presentation.xml", CT_MAIN + "presentationml.presentation.main+xml"),
        ("/ppt/slideMasters/slideMaster1.xml", CT_MAIN + "presentationml.slideMaster+xml"),
        ("/ppt/slideLayouts/slideLayout1.xml", CT_MAIN + "presentationml.slideLayout+xml"),
        ("/ppt/theme/theme1.xml", CT_MAIN + "theme+xml"),
    ] + [(f"/ppt/slides/slide{n}.xml", CT_MAIN + "presentationml.slide+xml") for n in range(1, slides + 1)]
    presentation_rels = [("rId1", NS_R + "/slideMaster", "slideMasters/slideMaster1.xml"),
                         ("rId2", NS_R + "/theme", "theme/theme1.xml")]
    presentation_rels += [(f"rId{2 + n}", NS_R + "/slide", f"slides/slide{n}.xml") for n in range(1, slides + 1)]
    parts = [
        ("[Content_Types].xml", content_types([RELS_XML, DEFAULT_XML], overrides)),
        ("_rels/.rels", relationships([("rId1", NS_R + "/officeDocument", "ppt/presentation.xml")])),
        ("ppt/presentation.xml", presentation),
        ("ppt/_rels/presentation.xml.rels", relationships(presentation_rels)),
        ("ppt/slideMasters/slideMaster1.xml", master),
        ("ppt/slideMasters/_rels/slideMaster1.xml.rels", relationships([
            ("rId1", NS_R + "/slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("rId2", NS_R + "/theme", "../theme/theme1.xml")])),
        ("ppt/slideLayouts/slideLayout1.xml", layout),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels", relationships([
            ("rId1", NS_R + "/slideMaster", "../slideMasters/slideMaster1.xml")])),
        ("ppt/theme/theme1.xml", theme),
    ]
    for number in range(1, slides + 1):
        parts.append((f"ppt/slides/slide{number}.xml", slide(number)))
        parts.append((f"ppt/slides/_rels/slide{number}.xml.rels", slide_rel))
    zip_parts(path, parts)
    with zipfile.ZipFile(path) as archive:
        opc_check(archive)


def build_xlsx(path, sheets):
    strings, index = [], {}

    def shared(text):
        if text not in index:
            index[text] = len(strings)
            strings.append(text)
        return index[text]

    sheet_parts, workbook_sheets, workbook_rels, overrides = [], "", [], []
    for number, (name, table) in enumerate(sheets.items(), 1):
        rows = ""
        for row, record in enumerate(table, 1):
            cells = ""
            for column, value in enumerate(record):
                reference = f"{column_name(column)}{row}"
                if is_number(value):
                    cells += f'<c r="{reference}"><v>{value}</v></c>'
                else:
                    cells += f'<c r="{reference}" t="s"><v>{shared(value)}</v></c>'
            rows += f'<row r="{row}">{cells}</row>'
        sheet_parts.append((f"xl/worksheets/sheet{number}.xml",
                            XML_DECL + f'<worksheet xmlns="{NS_S}"><sheetData>{rows}</sheetData></worksheet>'))
        workbook_sheets += f'<sheet name="{escape(name)}" sheetId="{number}" r:id="rId{number}"/>'
        workbook_rels.append((f"rId{number}", NS_R + "/worksheet", f"worksheets/sheet{number}.xml"))
        overrides.append((f"/xl/worksheets/sheet{number}.xml", CT_MAIN + "spreadsheetml.worksheet+xml"))
    count = len(sheets)
    workbook_rels += [(f"rId{count + 1}", NS_R + "/sharedStrings", "sharedStrings.xml"),
                      (f"rId{count + 2}", NS_R + "/styles", "styles.xml")]
    overrides += [("/xl/workbook.xml", CT_MAIN + "spreadsheetml.sheet.main+xml"),
                  ("/xl/sharedStrings.xml", CT_MAIN + "spreadsheetml.sharedStrings+xml"),
                  ("/xl/styles.xml", CT_MAIN + "spreadsheetml.styles+xml")]
    shared_xml = "".join(f'<si><t xml:space="preserve">{escape(text)}</t></si>' for text in strings)
    styles = (
        XML_DECL + f'<styleSheet xmlns="{NS_S}"><fonts count="1"><font><sz val="11"/><name val="Noto Sans"/></font></fonts>'
        '<fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills>'
        '<borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders>'
        '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>'
        '<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs>'
        '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>'
    )
    parts = [
        ("[Content_Types].xml", content_types([RELS_XML, DEFAULT_XML], overrides)),
        ("_rels/.rels", relationships([("rId1", NS_R + "/officeDocument", "xl/workbook.xml")])),
        ("xl/workbook.xml", XML_DECL + f'<workbook xmlns="{NS_S}" xmlns:r="{NS_R}"><sheets>{workbook_sheets}</sheets></workbook>'),
        ("xl/_rels/workbook.xml.rels", relationships(workbook_rels)),
        ("xl/sharedStrings.xml", XML_DECL + f'<sst xmlns="{NS_S}" count="{len(strings)}" uniqueCount="{len(strings)}">{shared_xml}</sst>'),
        ("xl/styles.xml", styles),
    ] + sheet_parts
    zip_parts(path, parts)
    with zipfile.ZipFile(path) as archive:
        opc_check(archive)


def build_ods(path, sheets):
    office = "urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    table_ns = "urn:oasis:names:tc:opendocument:xmlns:table:1.0"
    text_ns = "urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    body = ""
    for name, table in sheets.items():
        rows = ""
        for record in table:
            cells = ""
            for value in record:
                if is_number(value):
                    cells += f'<table:table-cell office:value-type="float" office:value="{value}"><text:p>{value}</text:p></table:table-cell>'
                else:
                    cells += f'<table:table-cell office:value-type="string"><text:p>{escape(value)}</text:p></table:table-cell>'
            rows += f"<table:table-row>{cells}</table:table-row>"
        body += (f'<table:table table:name="{escape(name)}"><table:table-column table:number-columns-repeated="{len(table[0])}"/>'
                 f"{rows}</table:table>")
    mimetype = "application/vnd.oasis.opendocument.spreadsheet"
    content = (XML_DECL + f'<office:document-content xmlns:office="{office}" xmlns:table="{table_ns}" xmlns:text="{text_ns}" '
               f'office:version="1.2"><office:body><office:spreadsheet>{body}</office:spreadsheet></office:body></office:document-content>')
    manifest = (XML_DECL + '<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">'
                f'<manifest:file-entry manifest:full-path="/" manifest:media-type="{mimetype}"/>'
                '<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>')
    zip_parts(path, [("META-INF/manifest.xml", manifest), ("content.xml", content)], first=("mimetype", mimetype))
    with zipfile.ZipFile(path) as archive:
        assert archive.namelist()[0] == "mimetype" and archive.testzip() is None
        ElementTree.fromstring(archive.read("content.xml"))
        ElementTree.fromstring(archive.read("META-INF/manifest.xml"))


def build_docx(path, pages=None):
    """DOCX with one paragraph per line; several pages are separated by a page-break paragraph."""
    page_break = '<w:p><w:r><w:br w:type="page"/></w:r></w:p>'
    paragraphs = page_break.join(
        "".join(f'<w:p><w:r><w:t xml:space="preserve">{escape(line)}</w:t></w:r></w:p>' for line in lines)
        for lines in (pages or [DOC_LINES]))
    document = (XML_DECL + f'<w:document xmlns:w="{NS_W}"><w:body>{paragraphs}'
                '<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" '
                'w:header="708" w:footer="708" w:gutter="0"/></w:sectPr></w:body></w:document>')
    parts = [
        ("[Content_Types].xml", content_types([RELS_XML, DEFAULT_XML],
                                              [("/word/document.xml", CT_MAIN + "wordprocessingml.document.main+xml")])),
        ("_rels/.rels", relationships([("rId1", NS_R + "/officeDocument", "word/document.xml")])),
        ("word/document.xml", document),
    ]
    zip_parts(path, parts)
    with zipfile.ZipFile(path) as archive:
        opc_check(archive)


def write_pdf(path, objects):
    body = bytearray(b"%PDF-1.4\n")
    offsets = []
    for number, payload in enumerate(objects, 1):
        offsets.append(len(body))
        body += f"{number} 0 obj\n".encode() + payload + b"\nendobj\n"
    xref = len(body)
    body += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode()
    for offset in offsets:
        body += f"{offset:010d} 00000 n \n".encode()
    body += f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    path.write_bytes(bytes(body))


def build_office_pdf(path):
    """One 200x200 pt page: a black 100x40 rectangle and a line of text."""
    content = f"0 0 0 rg 20 20 100 40 re f BT /F1 14 Tf 20 150 Td ({PDF_MARKER}) Tj ET".encode("ascii")
    write_pdf(path, [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        f"<< /Length {len(content)} >>\nstream\n".encode() + content + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ])


def build_text_pdf(path):
    """PDF_TEXT_PAGES as 200x200 pt pages: one BT/ET text object per line, no graphics."""
    font = 3 + 2 * len(PDF_TEXT_PAGES)
    kids = " ".join(f"{3 + 2 * index} 0 R" for index in range(len(PDF_TEXT_PAGES)))
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>",
               f"<< /Type /Pages /Kids [{kids}] /Count {len(PDF_TEXT_PAGES)} >>".encode()]
    for index, lines in enumerate(PDF_TEXT_PAGES):
        escaped = [line.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") for line in lines]
        content = "".join(f"BT /F1 12 Tf 20 {150 - 20 * row} Td ({line}) Tj ET\n" for row, line in enumerate(escaped)).encode("ascii")
        objects.append(f"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {4 + 2 * index} 0 R "
                       f"/Resources << /Font << /F1 {font} 0 R >> >> >>".encode())
        objects.append(f"<< /Length {len(content)} >>\nstream\n".encode() + content + b"\nendstream")
    objects.append(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>")
    write_pdf(path, objects)


def check_office_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, legacy=False, routes=None):
    """Modern matrix by default (23 routes); legacy=True runs only the separate PPT/XLS diagnostic.

    `routes` optionally restricts to named routes for a focused rerun; names outside the mode are an error.
    """
    display = environment.get("DISPLAY", "")
    number = display[1:].split(".")[0] if display.startswith(":") else ""
    if not number.isdecimal() or int(number) == 0:
        raise RuntimeError("office conversion checks require a private nonzero local display")
    root = Path(environment.get("ENTROPY_INSTALL_ROOT", ""))
    engines = root / "engines"
    if not root.is_absolute() or not engines.is_dir():
        raise RuntimeError(f"ENTROPY_INSTALL_ROOT must be an absolute private bundle with engines/: {root}")
    scratch = Path(scratch)
    selected = set(LEGACY_ROUTES if legacy else MODERN_ROUTES)
    if routes:
        unknown = sorted(set(routes) - selected)
        if unknown:
            raise RuntimeError(f"unknown routes for this mode: {unknown}; valid: {sorted(selected)}")
        selected = set(routes)
    ran = set()
    work = scratch / ".office-work"
    work.mkdir()
    poppler_env = {"PATH": POPPLER_PATH, "LC_ALL": "C.UTF-8", "LANG": "C.UTF-8", "HOME": str(work)}
    manifest = json.loads((root / "share/entropy/engine-manifest.json").read_text(encoding="utf-8"))
    soffice = root / manifest["engines"]["libreoffice"]["path"]
    if not soffice.is_file():
        raise RuntimeError(f"private LibreOffice engine missing: {soffice}")

    def summary(result):
        return (result.stdout[-400:] + result.stderr[-400:]).decode("utf-8", "replace")

    def tool(name, *arguments):
        executable = engines / name
        if not executable.is_file():
            raise RuntimeError(f"private engine missing: {executable}")
        result = subprocess.run(
            [str(executable), *map(str, arguments)],
            env=environment, capture_output=True, timeout=60, check=False,
        )
        assert result.returncode == 0, (name, summary(result))
        return result.stdout

    def poppler(name, *arguments):
        executable = shutil.which(name, path=POPPLER_PATH)
        if not executable:
            raise RuntimeError(f"Poppler utility {name} missing from {POPPLER_PATH}; independent PDF validation cannot run")
        result = subprocess.run(
            [executable, *map(str, arguments)],
            env=poppler_env, capture_output=True, timeout=60, check=False,
        )
        assert result.returncode == 0, (name, summary(result))
        return result.stdout

    def digest(path):
        return hashlib.sha256(path.read_bytes()).digest()

    # ----- Private LibreOffice fixture generation: isolated HOME/profile, env cleared, no PATH -----
    library_dirs = sorted({str((root / name).parent) for name in manifest["libraries"]})
    fonts = root / "share/entropy/fonts"
    program = soffice.parent
    generated = [0]

    def office_write(source, filter_name, extension):
        generated[0] += 1
        run = work / f"gen-{generated[0]}"
        for sub in ("home/cache", "home/config", "home/data", "out"):
            (run / sub).mkdir(parents=True)
        profile = (run / "profile").resolve()
        url = "file://" + urllib.parse.quote(str(profile), safe="/-_.~")
        env = {
            "TZ": "UTC", "LC_ALL": "C.UTF-8", "LANG": "C.UTF-8",
            "LD_LIBRARY_PATH": ":".join(library_dirs),
            "TMPDIR": str(run), "HOME": str(run / "home"),
            "XDG_CACHE_HOME": str(run / "home/cache"), "XDG_CONFIG_HOME": str(run / "home/config"),
            "XDG_DATA_HOME": str(run / "home/data"),
            "URE_BOOTSTRAP": "vnd.sun.star.pathname:" + str(program / "fundamentalrc"),
            "SAL_USE_VCLPLUGIN": "svp", "SAL_DISABLE_OPENCL": "1",
            "FONTCONFIG_FILE": str(fonts / "fonts.conf"), "FONTCONFIG_PATH": str(fonts),
        }
        arguments = [
            str(soffice), f"-env:UserInstallation={url}", f"-env:UNO_SHARED_PACKAGES_CACHE={url}/shared-uno-packages",
            "--headless", "--nodefault", "--nolockcheck", "--nocrashreport", "--norestore", "--nologo",
            "--convert-to", filter_name, "--outdir", str(run / "out"), str(source),
        ]
        for attempt in range(2):
            result = subprocess.run(arguments, env=env, cwd=run, stdin=subprocess.DEVNULL,
                                    capture_output=True, timeout=90, check=False)
            # soffice.bin exits 81 after initialising a fresh profile and must be started once more.
            if result.returncode == 81 and attempt == 0:
                continue
            break
        assert result.returncode == 0, ("private LibreOffice fixture generation failed", summary(result))
        produced = run / "out" / f"{source.stem}.{extension}"
        assert produced.is_file() and produced.stat().st_size > 0, f"LibreOffice produced no {extension} for {source.name}"
        return produced

    def legacy_builder(stem, build_source, source_extension, filter_name, extension, signature):
        def build(path):
            source = work / f"{stem}-source" / f"{stem}.{source_extension}"
            source.parent.mkdir()
            build_source(source)
            produced = office_write(source, filter_name, extension)
            data = produced.read_bytes()
            assert data.startswith(OLE_MAGIC), f"generated .{extension} is not an OLE compound file"
            assert any(item in data for item in signature), f"generated .{extension} lacks its OLE stream name"
            shutil.copyfile(produced, path)
        return build

    # ----- Independent validators -----
    def pdf_facts(path):
        tool("qpdf", "--check", path)
        pages = int(tool("qpdf", "--show-npages", path))
        info = poppler("pdfinfo", "-enc", "UTF-8", "-f", 1, "-l", pages, path).decode("utf-8")
        assert int(re.search(r"^Pages:\s+(\d+)", info, re.M).group(1)) == pages, "qpdf and Poppler disagree on page count"
        sizes = [(float(w), float(h)) for _, w, h in re.findall(r"^Page\s+(\d+)\s+size:\s+([\d.]+) x ([\d.]+) pts", info, re.M)]
        assert len(sizes) == pages, (sizes, pages)
        return pages, sizes

    def pdf_page_lines(path, page):
        text = poppler("pdftotext", "-enc", "UTF-8", "-q", "-f", page, "-l", page, path, "-").decode("utf-8")
        return [line.strip() for line in text.replace("\f", "\n").splitlines() if line.strip()]

    def pixel_dark(gray, fraction):
        return gray.getpixel((int(fraction[0] * gray.width), int(fraction[1] * gray.height))) < 100

    def check_pdf_render(path, pages, rectangle):
        output = Path(tempfile.mkdtemp(prefix="render-", dir=work))
        poppler("pdftoppm", "-r", 40, "-png", path, output / "p")
        images = sorted(output.glob("p-*.png"))
        assert len(images) == pages, (len(images), pages)
        for image in images:
            with Image.open(image) as rendered:
                assert pixel_dark(rendered.convert("L"), rectangle), f"Poppler render of {image.name}: graphic missing"

    def check_slide_pdf(slides):
        def check(path):
            pages, sizes = pdf_facts(path)
            assert pages == slides, (pages, slides)
            for size in sizes:
                assert all(abs(a - b) <= 1.5 for a, b in zip(size, SLIDE_POINTS)), (size, SLIDE_POINTS)
            for page in range(1, pages + 1):
                assert f"ENTROPYSLIDE{page}" in squash("".join(pdf_page_lines(path, page))), f"slide {page} text missing"
            check_pdf_render(path, pages, SLIDE_RECT_CENTER)
        return check

    def check_raster(image_format, size, tolerance, rectangle, band):
        def check(path):
            with Image.open(path) as image:
                image.load()
                assert image.format == image_format, image.format
                assert all(abs(a - b) <= tolerance for a, b in zip(image.size, size)), (image.size, size)
                gray = image.convert("L")
            assert pixel_dark(gray, rectangle), "filled rectangle missing"
            assert gray.getpixel((int(0.9 * gray.width), int(0.1 * gray.height))) > 200, "page background is not white"
            box = (int(band[0] * gray.width), int(band[1] * gray.height), int(band[2] * gray.width), int(band[3] * gray.height))
            assert sum(1 for value in gray.crop(box).getdata() if value < 128) >= 100, "rendered text missing"
        return check

    def check_delimited(sheets, delimiter):
        def check(path):
            data = path.read_bytes()
            assert not data.startswith(b"\xef\xbb\xbf"), "unexpected BOM"
            assert data == table_bytes(sheets, delimiter), data
            with path.open(newline="", encoding="utf-8") as handle:
                assert list(csv.reader(handle, delimiter=delimiter)) == sheets
        return check

    def check_sheets_pdf(sheets):
        def check(path):
            pages, _ = pdf_facts(path)
            assert pages == len(sheets), (pages, len(sheets))
            for page, (name, table) in enumerate(sheets.items(), 1):
                assert pdf_page_lines(path, page) == sheet_pdf_lines(name, table), (page, pdf_page_lines(path, page))
        return check

    def check_docx_pdf(path):
        pages, _ = pdf_facts(path)
        assert pages == 1, pages
        assert pdf_page_lines(path, 1) == DOC_LINES, pdf_page_lines(path, 1)

    def check_docx_epub(path):
        assert epub_pages(path) == ["\n".join(DOC_LINES)], epub_pages(path)

    def check_docx_txt(path):
        assert path.read_bytes() == "\n".join(DOC_LINES).encode("utf-8"), path.read_bytes()

    def check_pdf_docx(path):
        text, raw = docx_facts(path)
        assert squash(PDF_MARKER) in text, text
        assert any(marker in raw for marker in (b"<w:drawing", b"<w:pict", b"<wps:wsp", b"<v:shape", b"<v:rect")), \
            "DOCX kept no page graphic"

    def check_pdf_pptx(path):
        texts, shapes, size = pptx_facts(path)
        assert len(texts) == 1, texts
        assert squash(PDF_MARKER) in texts[0], texts
        assert shapes[0] >= 2, f"PPTX slide kept {shapes[0]} shapes, need text and graphic"
        assert abs(size[0] - size[1]) <= 0.01 * size[0] and 2_400_000 <= size[0] <= 2_700_000, size

    # ----- Text-family target validators (PDF graphics are deliberately not asserted for these) -----
    def check_tables(reader, sheets):
        def check(path):
            got = reader(path)
            assert [name for name, _ in got] == list(sheets), ([name for name, _ in got], list(sheets))
            for (name, cells), table in zip(got, sheets.values()):
                assert cells == expected_cells(table), (name, cells)
        return check

    def check_pages_package(stem, pages, trim=False):
        def check(path):
            title, generator, got = pages_facts(path)
            assert title == stem, (title, stem)
            assert generator, "Pages document names no generator"
            if trim:  # the PDF text extractor ends each page's text with a line break
                got = [page.rstrip("\n") for page in got]
            assert got == ["\n".join(lines) for lines in pages], got
        return check

    def check_html(stem, pages):
        def check(path):
            facts = html_facts(path)
            assert (facts.doctype or "").lower() == "doctype html", facts.doctype
            assert facts.language == "en" and (facts.charset or "").lower() == "utf-8", (facts.language, facts.charset)
            assert facts.tags <= HtmlFacts.ALLOWED, f"unexpected elements (text must be escaped): {sorted(facts.tags - HtmlFacts.ALLOWED)}"
            assert facts.title == stem, (facts.title, stem)
            assert facts.pages == [[f"Page {number}", list(lines)] for number, lines in enumerate(pages, 1)], facts.pages
        return check

    def check_markdown(pages):
        def check(path):
            assert md_pages(path) == ["\n".join(lines) for lines in pages], md_pages(path)
        return check

    def check_pdf_txt(pages):
        def check(path):
            expected = "\n\n".join("\n".join(lines) for lines in pages).encode("utf-8")
            assert path.read_bytes() == expected, path.read_bytes()
        return check

    def check_pdf_xlsx(pages):
        """Engine contract: one sheet, column A only, a 'Page N' row then one row per non-empty text line."""
        def check(path):
            sheets = xlsx_sheets(path)
            assert len(sheets) == 1, [name for name, _ in sheets]
            rows = []
            for number, lines in enumerate(pages, 1):
                rows.append(f"Page {number}")
                rows.extend(lines)
            assert sheets[0][1] == {(row, 0): ("s", text) for row, text in enumerate(rows)}, sheets[0]
        return check

    def check_pdf_epub(stem, pages):
        def check(path):
            got = [page.rstrip("\n") for page in epub_pages(path)]
            assert got == ["\n".join(lines) for lines in pages], got
            title, entries, spine = epub_navigation(path)
            assert title == stem, (title, stem)
            assert [label for _, label in entries] == [f"Page {number}" for number in range(1, len(pages) + 1)], entries
            assert [href for href, _ in entries] == spine, (entries, spine)
        return check

    def source_report(directory):
        """Per source: what the core's bounded 8192-byte content sniff can see (detection.rs SNIFF_LIMIT)."""
        needle = LEGACY_PPT_STREAM
        lines = []
        for path in sorted(visible_files(directory)):
            data = path.read_bytes()
            head = data[:8192]
            offset = data.find(needle)
            lines.append(f"  {path.name}: size={len(data)} magic={head[:8].hex()} ole={head.startswith(OLE_MAGIC)} "
                         f"zip={head.startswith(b'PK')} ppt-stream-name-offset={offset} "
                         f"inside-first-8192={0 <= offset < 8192 - len(needle) + 1}")
        return "\n".join(lines)

    def wheel_report():
        """Bounded dump of native accessible nodes under every 'Entropy actions' panel (role, name, size, state)."""
        import wheel_accessibility_smoke as accessibility
        Atspi = accessibility.Atspi
        lines, queue, visited, panels = [], [Atspi.get_desktop(0)], 0, 0
        while queue and visited < 2048:
            node = queue.pop(0)
            visited += 1
            try:
                if node.get_name() == "Entropy actions":
                    panels += 1
                    showing = node.get_state_set().contains(Atspi.StateType.SHOWING)
                    lines.append(f"  panel showing={showing} children={node.get_child_count()}")
                    inner, seen = [node], 0
                    while inner and seen < 64:
                        item = inner.pop(0)
                        seen += 1
                        extents = item.get_component_iface().get_extents(Atspi.CoordType.SCREEN)
                        lines.append(f"    {item.get_role_name()!s} name={item.get_name()!r} "
                                     f"size={extents.width}x{extents.height}")
                        inner.extend(c for c in (item.get_child_at_index(i) for i in range(min(item.get_child_count(), 32)))
                                     if c is not None)
                    continue
                queue.extend(c for c in (node.get_child_at_index(i) for i in range(min(node.get_child_count(), 128)))
                             if c is not None)
            except Exception as error:
                lines.append(f"  (accessibility error: {error})")
        return f"panels found={panels}, nodes visited={visited}\n" + "\n".join(lines)

    # ----- Real native wheel interaction -----
    def navigate(directory):
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "ctrl+l")
        xdo("type", "--clearmodifiers", "--delay", "0", str(directory))
        xdo("key", "Return")
        wait_for(lambda: xdo("getwindowname", source_window).startswith(directory.name), "local Dolphin directory", 5)
        time.sleep(1)
        xdo("key", "Escape")

    def visible_files(directory):
        return {path for path in directory.iterdir() if not path.name.startswith(".")}

    def wheel_hidden():
        return not xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$")

    def hold_convert_wheel():
        from wheel_accessibility_smoke import action_points
        xdo("windowactivate", "--sync", source_window)
        xdo("key", "Escape")
        xdo("key", "ctrl+a")
        xdo("mousemove", "400", "300")
        xdo("keydown", "Shift_L")
        shown = wait_for(lambda: xdo("search", "--onlyvisible", "--name", "^Entropy Wheel$"), "convert wheel", 5).splitlines()
        assert shown == [wheel], "convert trigger recreated the wheel"
        try:
            wait_for(lambda: action_points() or None, "accessible convert wedges", 5)
        except RuntimeError:
            print("No accessible wedges for the selection in", current_directory[0])
            print("Source evidence:\n" + source_report(current_directory[0]))
            print("Native wheel accessibility:\n" + wheel_report())
            raise
        time.sleep(0.3)
        return action_points

    def offered_labels():
        """Labels shown for the current selection, cancelled with Escape; never converts."""
        points = hold_convert_wheel()
        try:
            names = set(points())
            xdo("keydown", "Escape")
            time.sleep(0.08)
            xdo("keyup", "Escape")
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)
        return names

    def convert(label, during_hold=None):
        points = hold_convert_wheel()
        try:
            try:
                point = wait_for(lambda: points().get(label), f"accessible {label} wedge", 5)
            except RuntimeError:
                print("Requested wedge:", label, "| offered accessible wedges:", sorted(points()))
                raise
            xdo("mousemove", *point)
            time.sleep(0.08)
            if during_hold:
                during_hold()
        finally:
            xdo("keyup", "Shift_L")
        wait_for(wheel_hidden, "wheel hide", 5)

    current_directory = [None]

    def scenario(name, files, label, extension, expect, timeout, absent=(), decoys=None, after=None, group=None):
        """One real wheel conversion of every file in `files`; `expect(source)` yields (output name, validator)."""
        if name not in selected:
            return
        ran.add(name)
        directory = scratch / (f"office-{name}-{group}" if group else f"office-{name}")
        current_directory[0] = directory
        directory.mkdir()
        sources = []
        for filename, build in files:
            path = directory / filename
            build(path)
            assert path.stat().st_size > 0, filename
            sources.append(path)
        hashes = {path: digest(path) for path in sources}
        expected = {}
        for source in sources:
            for output_name, validator in expect(source):
                assert output_name not in expected, f"duplicate expected output {output_name}"
                expected[output_name] = validator
        navigate(directory)
        offered = offered_labels()
        assert label in offered, (name, label, sorted(offered))
        wrong = offered & set(absent)
        assert not wrong, (name, "unsupported targets offered", sorted(wrong), sorted(offered))
        assert visible_files(directory) == set(sources), "cancelled wheel changed the directory"
        planted = {directory / output_name: b"DECOY: must never be overwritten\n" for output_name in (decoys or ())}

        def plant():
            # The selection was captured when the wheel opened; the decoy only occupies a destination.
            for decoy, data in planted.items():
                with decoy.open("xb") as handle:
                    handle.write(data)

        convert(label, plant if planted else None)

        def created():
            return visible_files(directory) - set(sources) - set(planted)

        try:
            wait_for(lambda: len(created()) >= len(expected), f"{name} outputs", timeout)
        except RuntimeError:
            print(f"{name}: expected {sorted(expected)}; directory has {sorted(p.name for p in directory.iterdir())}")
            raise
        time.sleep(1)
        outputs = {path.name: path for path in created()}
        validators = dict(expected)
        for decoy in planted:
            stem, dot, suffix = decoy.name.rpartition(".")
            renamed = [n for n in outputs if re.fullmatch(re.escape(stem) + r" \(\d+\)\." + re.escape(suffix), n)]
            assert len(renamed) == 1, (decoy.name, "expected exactly one renamed output", sorted(outputs))
            validators[renamed[0]] = validators.pop(decoy.name)
            assert decoy.read_bytes() == planted[decoy], f"{decoy.name}: existing file was overwritten"
        assert set(outputs) == set(validators), (name, sorted(outputs), sorted(validators))
        leftovers = [p.name for p in directory.iterdir() if p.name.startswith(".") and p.name != ".directory"]
        assert not leftovers, (name, "staging leftovers", leftovers)
        for output_name, path in sorted(outputs.items()):
            assert path.suffix == f".{extension}" and "_converted_" in path.name, path.name
            assert path.stat().st_size > 0, path.name
            validators[output_name](path)
        if after:
            after(sorted(outputs.values()))
        assert hashes == {path: digest(path) for path in sources}, f"{name}: source bytes changed"
        print(f"PASS: native {name} {label} wedge published {len(outputs)} independently validated .{extension} "
              f"file(s) {sorted(outputs)}; sources unchanged; offered {sorted(offered)}")

    # ----- Slide family -----
    modern_slide_files = [
        ("deck_ooxml.pptx", lambda path: build_pptx(path, 1)),
        ("deck_two.pptx", lambda path: build_pptx(path, 2)),
    ]
    legacy_slide_files = [
        ("deck_legacy.ppt", legacy_builder("deck_legacy", lambda path: build_pptx(path, 1), "pptx",
                                           "ppt:MS PowerPoint 97", "ppt", (LEGACY_PPT_STREAM,))),
    ]
    slide_files = legacy_slide_files if legacy else modern_slide_files
    slide_counts = {"deck_ooxml": 1, "deck_legacy": 1, "deck_two": 2}
    slide_absent = ("DOCX", "PPTX", "TXT", "XLSX", "CSV", "TSV", "MD", "EPUB", "TIFF")

    def slide_expect(image_format):
        suffix = {"JPEG": "jpg", "PNG": "png"}.get(image_format)

        def expect(source):
            count = slide_counts[source.stem]
            if image_format == "PDF":
                return [(f"{source.stem}_converted_pdf.pdf", check_slide_pdf(count))]
            check = check_raster(image_format, SLIDE_PIXELS_300, 6, SLIDE_RECT_CENTER, SLIDE_TEXT_BAND)
            if count == 1:
                return [(f"{source.stem}_converted_{suffix}.{suffix}", check)]
            return [(f"{source.stem}_converted_{suffix}_slide_{n}.{suffix}", check) for n in range(1, count + 1)]
        return expect

    def distinct_slides(outputs):
        """Slides of one deck must be different pictures, not one image written twice."""
        by_deck = {}
        for path in outputs:
            by_deck.setdefault(path.name.split("_converted_")[0], []).append(path)
        for deck, paths in by_deck.items():
            pixels = []
            for path in paths:
                with Image.open(path) as image:
                    pixels.append(hashlib.sha256(image.convert("RGB").tobytes()).digest())
            assert len(set(pixels)) == len(pixels), f"{deck}: slide images are identical"

    scenario("slides-pdf", slide_files, "PDF", "pdf", slide_expect("PDF"), OFFICE_TIMEOUT, absent=slide_absent)
    scenario("slides-jpg", slide_files, "JPG", "jpg", slide_expect("JPEG"), OFFICE_TIMEOUT, absent=slide_absent, after=distinct_slides)
    scenario("slides-png", slide_files, "PNG", "png", slide_expect("PNG"), OFFICE_TIMEOUT, absent=slide_absent, after=distinct_slides)

    # ----- Spreadsheet family -----
    single = {"Data": TABLE}
    workbooks = {
        "sheet_ooxml": single,
        "sheet_odf": single,
        "sheet_legacy": single,
        "sheets_two": SHEETS_TWO,
    }
    xlsx_only_files = [
        ("sheet_ooxml.xlsx", lambda path: build_xlsx(path, single)),
        ("sheets_two.xlsx", lambda path: build_xlsx(path, SHEETS_TWO)),
    ]
    ods_only_files = [
        ("sheet_odf.ods", lambda path: build_ods(path, single)),
        ("sheets_two.ods", lambda path: build_ods(path, SHEETS_TWO)),
    ]
    modern_sheet_groups = [("xlsx", xlsx_only_files), ("ods", ods_only_files)]
    legacy_sheet_files = [
        ("sheet_legacy.xls", legacy_builder("sheet_legacy", lambda path: build_xlsx(path, single), "xlsx",
                                            "xls:MS Excel 97", "xls", LEGACY_XLS_STREAMS)),
    ]
    legacy_sheet_groups = [("xls", legacy_sheet_files)]
    sheet_groups = legacy_sheet_groups if legacy else modern_sheet_groups
    sheet_absent = ("DOCX", "PPTX", "TXT", "JPG", "PNG", "HTML", "MD", "EPUB")

    def delimited_expect(extension, delimiter):
        def expect(source):
            sheets = workbooks[source.stem]
            if len(sheets) == 1:
                return [(f"{source.stem}_converted_{extension}.{extension}", check_delimited(TABLE, delimiter))]
            return [(f"{source.stem}-{name}_converted_{extension}.{extension}", check_delimited(table, delimiter))
                    for name, table in sheets.items()]
        return expect

    def sheet_pdf_expect(source):
        return [(f"{source.stem}_converted_pdf.pdf", check_sheets_pdf(workbooks[source.stem]))]

    # Different input formats never show the wheel, so XLSX and ODS run as separate homogeneous batches
    # (same fixtures, same validators, same collision/multi-sheet expectations as before).
    for group, group_files in sheet_groups:
        scenario("sheets-csv", group_files, "CSV", "csv", delimited_expect("csv", ","), NATIVE_TIMEOUT, absent=sheet_absent, group=group)
    for group, group_files in sheet_groups:
        scenario("sheets-tsv", group_files, "TSV", "tsv", delimited_expect("tsv", "\t"), NATIVE_TIMEOUT, absent=sheet_absent, group=group)
    for group, group_files in sheet_groups:
        scenario("sheets-pdf", group_files, "PDF", "pdf", sheet_pdf_expect, NATIVE_TIMEOUT, absent=sheet_absent, group=group)

    # ----- Document family (TXT also proves no-clobber publication) -----
    doc_files = [("doc_ooxml.docx", build_docx)]
    doc_absent = ("JPG", "PNG", "PPTX", "XLSX", "CSV", "TSV")
    scenario("docx-pdf", doc_files, "PDF", "pdf", lambda s: [(f"{s.stem}_converted_pdf.pdf", check_docx_pdf)],
             NATIVE_TIMEOUT, absent=doc_absent)
    scenario("docx-epub", doc_files, "EPUB", "epub", lambda s: [(f"{s.stem}_converted_epub.epub", check_docx_epub)],
             NATIVE_TIMEOUT, absent=doc_absent)
    scenario("docx-txt", doc_files, "TXT", "txt", lambda s: [(f"{s.stem}_converted_txt.txt", check_docx_txt)],
             NATIVE_TIMEOUT, absent=doc_absent, decoys=["doc_ooxml_converted_txt.txt"])

    # ----- PDF family -----
    pdf_files = [("paper_one.pdf", build_office_pdf)]
    pdf_absent = ("TIFF", "BMP", "WebP", "HTML", "CSV", "TSV")
    scenario("pdf-docx", pdf_files, "DOCX", "docx", lambda s: [(f"{s.stem}_converted_docx.docx", check_pdf_docx)],
             OFFICE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-pptx", pdf_files, "PPTX", "pptx", lambda s: [(f"{s.stem}_converted_pptx.pptx", check_pdf_pptx)],
             OFFICE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-jpg", pdf_files, "JPG", "jpg",
             lambda s: [(f"{s.stem}_converted_jpg.jpg", check_raster("JPEG", PDF_PIXELS_300, 2, PDF_RECT_CENTER, PDF_TEXT_BAND))],
             NATIVE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-png", pdf_files, "PNG", "png",
             lambda s: [(f"{s.stem}_converted_png.png", check_raster("PNG", PDF_PIXELS_300, 2, PDF_RECT_CENTER, PDF_TEXT_BAND))],
             NATIVE_TIMEOUT, absent=pdf_absent)

    # ----- Remaining Spreadsheet targets: XLSX <-> ODS (native; each source kind alone, no identity target) -----
    # xlsx_only_files / ods_only_files are defined with the Spreadsheet family above (one homogeneous group each).

    def workbook_expect(extension, reader):
        def expect(source):
            return [(f"{source.stem}_converted_{extension}.{extension}", check_tables(reader, workbooks[source.stem]))]
        return expect

    scenario("sheets-ods", xlsx_only_files, "ODS", "ods", workbook_expect("ods", ods_sheets), NATIVE_TIMEOUT, absent=sheet_absent)
    scenario("sheets-xlsx", ods_only_files, "XLSX", "xlsx", workbook_expect("xlsx", xlsx_sheets), NATIVE_TIMEOUT, absent=sheet_absent)

    # ----- Remaining Document targets: PAGES, Markdown, HTML (native) -----
    marked_doc_files = [
        ("doc_ooxml.docx", build_docx),
        ("doc_marked.docx", lambda path: build_docx(path, DOC_MARKED_PAGES)),
    ]
    document_pages = {"doc_ooxml": [DOC_LINES], "doc_marked": DOC_MARKED_PAGES}

    def document_expect(extension, check):
        def expect(source):
            return [(f"{source.stem}_converted_{extension}.{extension}", check(source.stem, document_pages[source.stem]))]
        return expect

    scenario("docx-pages", marked_doc_files, "PAGES", "pages", document_expect("pages", check_pages_package),
             NATIVE_TIMEOUT, absent=doc_absent)
    scenario("docx-md", marked_doc_files, "Markdown", "md", document_expect("md", lambda stem, pages: check_markdown(pages)),
             NATIVE_TIMEOUT, absent=doc_absent)
    scenario("docx-html", marked_doc_files, "HTML", "html", document_expect("html", check_html),
             NATIVE_TIMEOUT, absent=doc_absent)

    # ----- Remaining PDF targets: PAGES, XLSX, EPUB, TXT, MD (native text export of every page) -----
    text_pdf_files = [("paper_one.pdf", build_office_pdf), ("paper_two.pdf", build_text_pdf)]
    pdf_source_pages = {"paper_one": [[PDF_MARKER]], "paper_two": PDF_TEXT_PAGES}

    def pdf_text_expect(extension, check):
        def expect(source):
            pages = pdf_source_pages[source.stem]
            count, _ = pdf_facts(source)
            assert count == len(pages), (source.name, count)
            for number, lines in enumerate(pages, 1):  # the fixture itself is confirmed by Poppler, not assumed
                assert pdf_page_lines(source, number) == lines, (source.name, number, pdf_page_lines(source, number))
            return [(f"{source.stem}_converted_{extension}.{extension}", check(source.stem, pages))]
        return expect

    scenario("pdf-pages", text_pdf_files, "PAGES", "pages",
             pdf_text_expect("pages", lambda stem, pages: check_pages_package(stem, pages, trim=True)),
             NATIVE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-xlsx", text_pdf_files, "XLSX", "xlsx",
             pdf_text_expect("xlsx", lambda stem, pages: check_pdf_xlsx(pages)), NATIVE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-epub", text_pdf_files, "EPUB", "epub", pdf_text_expect("epub", check_pdf_epub), NATIVE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-txt", text_pdf_files, "TXT", "txt",
             pdf_text_expect("txt", lambda stem, pages: check_pdf_txt(pages)), NATIVE_TIMEOUT, absent=pdf_absent)
    scenario("pdf-md", text_pdf_files, "MD", "md",
             pdf_text_expect("md", lambda stem, pages: check_markdown(pages)), NATIVE_TIMEOUT, absent=pdf_absent)
    unrun = sorted(set(selected) - ran)
    assert not unrun, ("selected routes never ran", unrun)
    if legacy:
        print(
            f"LEGACY PPT/XLS DIAGNOSTIC ({len(ran)} route(s)) passed; this is a separate diagnostic, not office acceptance; "
            "run --convert-office for the modern matrix"
        )
    else:
        print(
            f"MODERN OFFICE MATRIX ({len(ran)} of {len(MODERN_ROUTES)} routes) is NOT complete office acceptance: legacy PPT/XLS "
            "sources are deliberately excluded here and stay a separate failing diagnostic in --convert-office-legacy "
            "(known defects preserved, nothing skipped as passing); Slide sources are only PDF/JPG/PNG targets; "
            "PDF-source graphics are asserted only for DOCX, PPTX, JPG and PNG (the TXT, MD, XLSX, EPUB and PAGES exports are "
            "validated for text, page order and package structure); PAGES is the engine's legacy iWork XML package, not "
            "Apple's current proprietary format; mixed-format selections (e.g. XLSX+ODS) never show the wheel, so each batch is one format and no-wheel eligibility is covered by --convert-mixed"
        )
