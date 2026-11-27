#!/usr/bin/env python3
"""Real native Convert-wheel checks for Office-family sources and targets.

Contract (same private-surface conventions as tauri_conversion_smoke):
    check_office_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch)
runs against an already-running Entropy daemon, a focused local Dolphin window on a private
nonzero X display, ENTROPY_INSTALL_ROOT pointing at the verified private bundle and an empty
private ``scratch`` directory. Run only through smoke-tauri-wheel.py --convert-office.

Each batch puts several same-kind fixtures (distinct stems, so no output name is shared) in one
directory, navigates real Dolphin there, selects everything, holds Shift, moves the pointer to
the wedge found through accessibility (action_points, never fixed slots) and releases. Every
published file is then decoded by validators that share no code with the product: the private
qpdf, Poppler (pdfinfo, pdftotext, pdftoppm from /usr/bin), Pillow, and stdlib csv/zipfile/
ElementTree. Source bytes, the exact set of published names (multi-sheet and multi-slide
sources publish one file per sheet or slide, every one of them is validated) and leftover
staging files are checked.

Matrix (routes from conversion_wheel_items in entropy-core/src/capabilities.rs):
    Slide        pptx, ppt (input-only), two-slide pptx -> PDF, JPG, PNG
    Spreadsheet  xlsx, ods, xls (input-only), two-sheet xlsx -> CSV, TSV, PDF
    Document     docx -> PDF, EPUB, TXT (TXT also proves no silent overwrite: a decoy is planted
                 on the destination after the selection was captured, the output is renamed)
    PDF          one page with text and a filled rectangle -> DOCX, PPTX, JPG, PNG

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


def build_docx(path):
    paragraphs = "".join(f'<w:p><w:r><w:t xml:space="preserve">{escape(line)}</w:t></w:r></w:p>' for line in DOC_LINES)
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


def build_office_pdf(path):
    """One 200x200 pt page: a black 100x40 rectangle and a line of text."""
    content = f"0 0 0 rg 20 20 100 40 re f BT /F1 14 Tf 20 150 Td ({PDF_MARKER}) Tj ET".encode("ascii")
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        f"<< /Length {len(content)} >>\nstream\n".encode() + content + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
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


def check_office_conversions(xdo, wait_for, environment, source_window, wheel, app_pid, scratch, legacy=False, routes=None):
    """Modern matrix by default (13 routes); legacy=True runs only the separate PPT/XLS diagnostic.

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

    def scenario(name, files, label, extension, expect, timeout, absent=(), decoys=None, after=None):
        """One real wheel conversion of every file in `files`; `expect(source)` yields (output name, validator)."""
        if name not in selected:
            return
        ran.add(name)
        directory = scratch / f"office-{name}"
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
    modern_sheet_files = [
        ("sheet_ooxml.xlsx", lambda path: build_xlsx(path, single)),
        ("sheet_odf.ods", lambda path: build_ods(path, single)),
        ("sheets_two.xlsx", lambda path: build_xlsx(path, SHEETS_TWO)),
    ]
    legacy_sheet_files = [
        ("sheet_legacy.xls", legacy_builder("sheet_legacy", lambda path: build_xlsx(path, single), "xlsx",
                                            "xls:MS Excel 97", "xls", LEGACY_XLS_STREAMS)),
    ]
    sheet_files = legacy_sheet_files if legacy else modern_sheet_files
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

    scenario("sheets-csv", sheet_files, "CSV", "csv", delimited_expect("csv", ","), NATIVE_TIMEOUT, absent=sheet_absent)
    scenario("sheets-tsv", sheet_files, "TSV", "tsv", delimited_expect("tsv", "\t"), NATIVE_TIMEOUT, absent=sheet_absent)
    scenario("sheets-pdf", sheet_files, "PDF", "pdf", sheet_pdf_expect, NATIVE_TIMEOUT, absent=sheet_absent)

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
            "Spreadsheet XLSX/ODS targets, Document DOCX/PAGES/Markdown/HTML targets and PDF PAGES/XLSX/EPUB/TXT/MD "
            "targets are outside this matrix; the mixed-kind selection defect stays isolated in --convert-mixed"
        )
