// SPDX-License-Identifier: AGPL-3.0-or-later
//! Bounded document readers and text exporters for DOCX, Pages, XLSX and EPUB.

use std::io::{Cursor, Read, Write};

use entropy_core::jobs::JobError;
use zip::write::{SimpleFileOptions, ZipWriter};

const MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
const MAX_XML_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_DOCUMENT_PAGES: usize = 4000;
const MAX_XML_NODES: u32 = 250_000;
const MAX_NESTING: usize = 256;

fn document_error(message: impl Into<String>) -> JobError {
    JobError::EngineFailed {
        message: message.into(),
    }
}

fn validate_xml_text(text: &str) -> Result<(), JobError> {
    if text.chars().any(|c| !matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')) {
        return Err(document_error("document contains a character forbidden by XML 1.0"));
    }
    Ok(())
}

fn validate_pages(pages: &[String]) -> Result<(), JobError> {
    if pages.is_empty() || pages.len() > MAX_DOCUMENT_PAGES {
        return Err(document_error("document page count exceeds limits"));
    }
    let mut size = 0usize;
    for page in pages {
        size = size
            .checked_add(page.len())
            .ok_or_else(|| document_error("document text limit exceeded"))?;
        if size > MAX_TEXT_BYTES {
            return Err(document_error("document text limit exceeded"));
        }
        validate_xml_text(page)?;
    }
    Ok(())
}

fn read_bounded(reader: impl Read, limit: usize) -> Result<Vec<u8>, JobError> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| document_error(format!("failed reading document: {e}")))?;
    if bytes.len() > limit {
        return Err(document_error("document decoded-byte limit exceeded"));
    }
    Ok(bytes)
}

fn read_document(path: &std::path::Path) -> Result<Vec<u8>, JobError> {
    let file = std::fs::File::open(path)
        .map_err(|e| document_error(format!("failed opening {}: {e}", path.display())))?;
    read_bounded_document_file(file)
}

fn read_bounded_document_file(file: std::fs::File) -> Result<Vec<u8>, JobError> {
    let metadata = file
        .metadata()
        .map_err(|e| document_error(format!("failed inspecting document: {e}")))?;
    if !metadata.is_file() || metadata.len() > MAX_DOCUMENT_BYTES as u64 {
        return Err(document_error("document must be a bounded regular file"));
    }
    read_bounded(file, MAX_DOCUMENT_BYTES)
}

fn decode_document_text(bytes: &[u8]) -> Result<String, JobError> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        if !bytes.len().is_multiple_of(2) {
            return Err(document_error("truncated UTF-16 document"));
        }
        let little_endian = bytes[0] == 0xff;
        let units: Vec<_> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if little_endian {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        String::from_utf16(&units).map_err(|_| document_error("invalid UTF-16 document"))
    } else {
        std::str::from_utf8(bytes)
            .map(|s| s.trim_start_matches('\u{feff}').to_owned())
            .map_err(|_| document_error("invalid UTF-8 document"))
    }
}

fn zip_member(
    zip: &mut zip::ZipArchive<Cursor<&[u8]>>,
    name: &str,
    budget: &mut usize,
) -> Result<String, JobError> {
    let member = zip
        .by_name(name)
        .map_err(|e| document_error(format!("missing document member {name}: {e}")))?;
    if member.size() > MAX_XML_BYTES as u64
        || member.size() > member.compressed_size().saturating_mul(200).max(4096)
    {
        return Err(document_error(
            "document ZIP member exceeds size or compression-ratio limit",
        ));
    }
    let bytes = read_bounded(member, MAX_XML_BYTES.min(*budget))?;
    *budget = budget
        .checked_sub(bytes.len())
        .ok_or_else(|| document_error("document ZIP decoded-byte limit exceeded"))?;
    String::from_utf8(bytes).map_err(|e| document_error(format!("document XML is not UTF-8: {e}")))
}

fn parse_xml(text: &str) -> Result<roxmltree::Document<'_>, JobError> {
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            nodes_limit: MAX_XML_NODES,
        },
    )
    .map_err(|e| document_error(format!("invalid document XML: {e}")))?;
    for node in doc.descendants() {
        if node.ancestors().count() > MAX_NESTING {
            return Err(document_error("document XML nesting limit exceeded"));
        }
    }
    Ok(doc)
}

/// Escape special characters for XML attribute and text nodes.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Convert extracted PDF page texts into a plain text document.
pub fn export_pdf_to_txt(pages: &[String]) -> Vec<u8> {
    let mut out = String::new();
    for (idx, page_text) in pages.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        out.push_str(page_text.trim());
    }
    out.into_bytes()
}

/// Convert extracted PDF page texts into a clean Markdown document.
pub fn export_pdf_to_md(pages: &[String]) -> Vec<u8> {
    let mut out = String::new();
    for (idx, page_text) in pages.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n---\n\n");
        }
        out.push_str(&format!("# Page {}\n\n", idx + 1));
        out.push_str(page_text.trim());
    }
    out.into_bytes()
}

/// Convert extracted PDF page texts into a clean standalone HTML document.
pub fn export_pdf_to_html(title: &str, pages: &[String]) -> Vec<u8> {
    let mut html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{}</title>
  <style>
    body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; line-height: 1.6; max-width: 800px; margin: 40px auto; padding: 0 20px; color: #222; }}
    .page {{ margin-bottom: 40px; padding-bottom: 20px; border-bottom: 1px solid #eee; }}
    h2 {{ color: #3157D5; margin-top: 0; }}
    p {{ margin: 0.5em 0; white-space: pre-wrap; }}
  </style>
</head>
<body>
"#,
        xml_escape(title)
    );

    for (idx, page_text) in pages.iter().enumerate() {
        let page_num = idx + 1;
        html.push_str(&format!(
            "  <div class=\"page\">\n    <h2>Page {}</h2>\n",
            page_num
        ));
        for line in page_text.lines() {
            let escaped = xml_escape(line.trim());
            if !escaped.is_empty() {
                html.push_str(&format!("    <p>{}</p>\n", escaped));
            }
        }
        html.push_str("  </div>\n");
    }

    html.push_str("</body>\n</html>\n");
    html.into_bytes()
}

/// Convert extracted PDF page texts into a standard Microsoft Word DOCX document.
pub fn export_pdf_to_docx(pages: &[String]) -> Result<Vec<u8>, JobError> {
    validate_pages(pages)?;
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let opt = SimpleFileOptions::default();

    // 1. [Content_Types].xml
    zip.start_file("[Content_Types].xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing docx content types: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing docx content types xml: {e}"),
    })?;

    // 2. _rels/.rels
    zip.start_file("_rels/.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing docx root rels: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing docx rels xml: {e}"),
    })?;

    // 3. word/document.xml
    let mut doc_xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
"#,
    );

    for (p_idx, page_text) in pages.iter().enumerate() {
        if p_idx > 0 {
            doc_xml.push_str("    <w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>\n");
        }
        for line in page_text.split('\n') {
            doc_xml.push_str("    <w:p><w:r>");
            for (index, part) in line.split('\t').enumerate() {
                if index > 0 {
                    doc_xml.push_str("<w:tab/>");
                }
                doc_xml.push_str("<w:t xml:space=\"preserve\">");
                doc_xml.push_str(&xml_escape(part));
                doc_xml.push_str("</w:t>");
            }
            doc_xml.push_str("</w:r></w:p>\n");
        }
    }
    doc_xml.push_str("  </w:body>\n</w:document>");

    zip.start_file("word/document.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing docx document: {e}"),
        })?;
    zip.write_all(doc_xml.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing docx document xml: {e}"),
        })?;

    let res = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed finishing docx zip archive: {e}"),
    })?;
    Ok(res.into_inner())
}

/// Convert extracted PDF page texts into a standard Microsoft Excel XLSX spreadsheet.
pub fn export_pdf_to_xlsx(pages: &[String]) -> Result<Vec<u8>, JobError> {
    validate_pages(pages)?;
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let opt = SimpleFileOptions::default();

    // 1. [Content_Types].xml
    zip.start_file("[Content_Types].xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx content types: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing xlsx content types xml: {e}"),
    })?;

    // 2. _rels/.rels
    zip.start_file("_rels/.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx root rels: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing xlsx rels xml: {e}"),
    })?;

    // 3. xl/workbook.xml
    zip.start_file("xl/workbook.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx workbook: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing xlsx workbook xml: {e}"),
    })?;

    // 4. xl/_rels/workbook.xml.rels
    zip.start_file("xl/_rels/workbook.xml.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx workbook rels: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing xlsx workbook rels xml: {e}"),
    })?;

    // 5. xl/worksheets/sheet1.xml
    let mut sheet_xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
"#,
    );

    let mut row_num = 1;
    for (p_idx, page_text) in pages.iter().enumerate() {
        sheet_xml.push_str(&format!(
            "    <row r=\"{}\"><c r=\"A{}\" t=\"inlineStr\"><is><t>Page {}</t></is></c></row>\n",
            row_num,
            row_num,
            p_idx + 1
        ));
        row_num += 1;

        for line in page_text.lines() {
            let line_trimmed = line.trim();
            if line_trimmed.is_empty() {
                continue;
            }
            let escaped = xml_escape(line_trimmed);
            sheet_xml.push_str(&format!(
                "    <row r=\"{}\"><c r=\"A{}\" t=\"inlineStr\"><is><t>{}</t></is></c></row>\n",
                row_num, row_num, escaped
            ));
            row_num += 1;
        }
    }
    sheet_xml.push_str("  </sheetData>\n</worksheet>");

    zip.start_file("xl/worksheets/sheet1.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx sheet: {e}"),
        })?;
    zip.write_all(sheet_xml.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing xlsx sheet xml: {e}"),
        })?;

    let res = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed finishing xlsx zip archive: {e}"),
    })?;
    Ok(res.into_inner())
}

/// Convert extracted PDF page texts into a standard IDPF EPUB v3.0 eBook container.
pub fn export_pdf_to_epub(title: &str, pages: &[String]) -> Result<Vec<u8>, JobError> {
    validate_xml_text(title)?;
    validate_pages(pages)?;
    let mut digest = blake3::Hasher::new();
    digest.update(title.as_bytes());
    for page in pages {
        digest.update(&(page.len() as u64).to_le_bytes());
        digest.update(page.as_bytes());
    }
    let identifier = format!("urn:blake3:{}", digest.finalize().to_hex());
    let modified = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string();
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);

    // 1. mimetype (MUST be first, uncompressed)
    let stored_opt =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("mimetype", stored_opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing epub mimetype: {e}"),
        })?;
    zip.write_all(b"application/epub+zip")
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing epub mimetype content: {e}"),
        })?;

    let deflated_opt = SimpleFileOptions::default();

    // 2. META-INF/container.xml
    zip.start_file("META-INF/container.xml", deflated_opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing epub container xml: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing epub container content: {e}"),
    })?;

    // 3. OEBPS/content.opf
    let mut opf_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="BookId" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{}</dc:title>
    <dc:language>en</dc:language>
    <dc:identifier id="BookId">{identifier}</dc:identifier>
    <meta property="dcterms:modified">{modified}</meta>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
"#,
        xml_escape(title)
    );

    for (i, _) in pages.iter().enumerate() {
        opf_xml.push_str(&format!(
            "    <item id=\"page{}\" href=\"page_{}.xhtml\" media-type=\"application/xhtml+xml\"/>\n",
            i + 1,
            i + 1
        ));
    }
    opf_xml.push_str("  </manifest>\n  <spine>\n");
    for (i, _) in pages.iter().enumerate() {
        opf_xml.push_str(&format!("    <itemref idref=\"page{}\"/>\n", i + 1));
    }
    opf_xml.push_str("  </spine>\n</package>");

    zip.start_file("OEBPS/content.opf", deflated_opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing epub content opf: {e}"),
        })?;
    zip.write_all(opf_xml.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing epub opf xml: {e}"),
        })?;
    let mut navigation = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><head><title>Contents</title></head><body><nav epub:type="toc" id="toc"><h1>Contents</h1><ol>"#,
    );
    for index in 1..=pages.len() {
        navigation.push_str(&format!(
            "<li><a href=\"page_{index}.xhtml\">Page {index}</a></li>"
        ));
    }
    navigation.push_str("</ol></nav></body></html>");
    zip.start_file("OEBPS/nav.xhtml", deflated_opt)
        .map_err(|e| document_error(format!("failed writing EPUB navigation: {e}")))?;
    zip.write_all(navigation.as_bytes())
        .map_err(|e| document_error(format!("failed writing EPUB navigation: {e}")))?;

    // 4. XHTML Pages
    for (idx, page_text) in pages.iter().enumerate() {
        let page_num = idx + 1;
        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><html xmlns=\"http://www.w3.org/1999/xhtml\"><head><title>Page {page_num}</title></head><body><pre>{}</pre></body></html>",
            xml_escape(page_text)
        );

        zip.start_file(format!("OEBPS/page_{page_num}.xhtml"), deflated_opt)
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed writing epub page {page_num}: {e}"),
            })?;
        zip.write_all(xhtml.as_bytes())
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed writing epub page {page_num} xhtml: {e}"),
            })?;
    }

    let res = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed finishing epub zip archive: {e}"),
    })?;
    Ok(res.into_inner())
}

/// Serialize text into the legacy Pages XML format, not a renamed text ZIP.
pub fn export_pdf_to_pages(title: &str, pages: &[String]) -> Result<Vec<u8>, JobError> {
    validate_xml_text(title)?;
    validate_pages(pages)?;
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<sl:document xmlns:sl="http://developer.apple.com/namespaces/sl" xmlns:sf="http://developer.apple.com/namespaces/sf" xmlns:sfa="http://developer.apple.com/namespaces/sfa" sl:version="92008102400" sl:generator="Entropy">
<sl:slprint-info sl:page-width="595" sl:page-height="842" sl:page-scale="1"/>
<sf:metadata><sf:title><sf:string sfa:string=""#,
    );
    xml.push_str(&xml_escape(title));
    xml.push_str(
        r#""/></sf:title></sf:metadata>
<sl:stylesheet sfa:ID="EntropyStyles"><sf:styles>
<sf:paragraph-style sfa:ID="Body" sf:ident="Body"><sf:property-map/></sf:paragraph-style>
<sf:layout-style sfa:ID="Layout" sf:ident="Layout"><sf:property-map/></sf:layout-style>
<sf:section-style sfa:ID="Section" sf:ident="Section"><sf:property-map/></sf:section-style>
</sf:styles></sl:stylesheet>
<sf:text-storage sf:kind="body" sfa:ID="EntropyBody"><sf:stylesheet-ref sfa:IDREF="EntropyStyles"/><sf:text-body><sf:section sf:name="Body" sf:style="Section"><sf:layout sf:style="Layout">"#,
    );
    for (page_index, page) in pages.iter().enumerate() {
        if page_index != 0 {
            xml.push_str(r#"<sf:p sf:style="Body"><sf:pgbr/></sf:p>"#);
        }
        let mut lines = page.split('\n').peekable();
        while let Some(line) = lines.next() {
            xml.push_str(r#"<sf:p sf:style="Body">"#);
            for (index, segment) in line.split('\t').enumerate() {
                if index != 0 {
                    xml.push_str("<sf:tab/>");
                }
                xml.push_str(&xml_escape(segment));
            }
            if lines.peek().is_some() {
                xml.push_str("<sf:br/>");
            }
            xml.push_str("</sf:p>");
        }
    }
    xml.push_str("</sf:layout></sf:section></sf:text-body></sf:text-storage></sl:document>");
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("index.xml", SimpleFileOptions::default())
        .map_err(|error| document_error(format!("failed creating Pages index: {error}")))?;
    zip.write_all(xml.as_bytes())
        .map_err(|error| document_error(format!("failed writing Pages index: {error}")))?;
    Ok(zip
        .finish()
        .map_err(|error| document_error(format!("failed finishing Pages package: {error}")))?
        .into_inner())
}

/// Read only the real document body, never template/prototype or header text.
pub fn extract_text_from_pages(bytes: &[u8]) -> Result<Vec<String>, JobError> {
    const SL: &str = "http://developer.apple.com/namespaces/sl";
    const SF: &str = "http://developer.apple.com/namespaces/sf";
    let mut zip = document_zip(bytes)?;
    let mut budget = MAX_DOCUMENT_BYTES;
    let mut has_plain_index = false;
    for name in zip.file_names() {
        let name =
            name.map_err(|error| document_error(format!("invalid Pages ZIP name: {error}")))?;
        has_plain_index |= name == "index.xml";
    }
    let xml = if has_plain_index {
        zip_member(&mut zip, "index.xml", &mut budget)?
    } else {
        let member = zip
            .by_name("index.xml.gz")
            .map_err(|error| document_error(format!("Pages XML index missing: {error}")))?;
        let decoded = read_bounded(flate2::read::MultiGzDecoder::new(member), MAX_XML_BYTES)?;
        String::from_utf8(decoded)
            .map_err(|error| document_error(format!("Pages XML is not UTF-8: {error}")))?
    };
    let document = parse_xml(&xml)?;
    let root = document.root_element();
    if !root.has_tag_name((SL, "document")) {
        return Err(document_error("invalid Pages document root or namespace"));
    }
    let mut bodies = root.children().filter(|node| {
        node.has_tag_name((SF, "text-storage")) && node.attribute((SF, "kind")) == Some("body")
    });
    let body = bodies
        .next()
        .ok_or_else(|| document_error("Pages document body missing"))?;
    if bodies.next().is_some() {
        return Err(document_error(
            "Pages document contains ambiguous body storages",
        ));
    }
    let text_body = body
        .children()
        .find(|node| node.has_tag_name((SF, "text-body")))
        .ok_or_else(|| document_error("Pages body text missing"))?;
    let mut pages = Vec::new();
    let mut text = String::new();
    for node in text_body.descendants() {
        // Ignore XML pretty-printing outside mixed-content paragraph elements.
        if !node
            .ancestors()
            .any(|ancestor| ancestor.has_tag_name((SF, "p")))
        {
            continue;
        }
        if node.is_text() {
            text.push_str(node.text().unwrap_or_default());
        } else if node.has_tag_name((SF, "br")) {
            text.push('\n');
        } else if node.has_tag_name((SF, "tab")) {
            text.push('\t');
        } else if node.has_tag_name((SF, "pgbr")) {
            pages.push(std::mem::take(&mut text));
        }
    }
    pages.push(text);
    validate_pages(&pages)?;
    Ok(pages)
}

/// Extract text content from raw RTF bytes.
pub fn extract_text_from_rtf(bytes: &[u8]) -> Result<String, JobError> {
    if bytes.len() > MAX_DOCUMENT_BYTES || !bytes.starts_with(b"{\\rtf") {
        return Err(document_error("invalid or oversized RTF document"));
    }
    #[derive(Clone, Copy)]
    struct State {
        skip: bool,
        encoding: &'static encoding_rs::Encoding,
        fallback: usize,
    }
    fn flush(pending: &mut Vec<u8>, state: State, units: &mut Vec<u16>) -> Result<(), JobError> {
        if !pending.is_empty() {
            let decoded = state
                .encoding
                .decode_without_bom_handling_and_without_replacement(pending)
                .ok_or_else(|| document_error("invalid RTF character encoding"))?;
            units.extend(decoded.encode_utf16());
            pending.clear();
        }
        if units.len() > MAX_TEXT_BYTES / 2 {
            return Err(document_error("RTF text limit exceeded"));
        }
        Ok(())
    }
    let mut state = State {
        skip: false,
        encoding: encoding_rs::WINDOWS_1252,
        fallback: 1,
    };
    let mut stack = Vec::new();
    let mut pending = Vec::new();
    let mut units = Vec::new();
    let mut fallback = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                flush(&mut pending, state, &mut units)?;
                if stack.len() >= MAX_NESTING {
                    return Err(document_error("RTF nesting limit exceeded"));
                }
                stack.push(state);
                i += 1;
            }
            b'}' => {
                flush(&mut pending, state, &mut units)?;
                state = stack
                    .pop()
                    .ok_or_else(|| document_error("unbalanced RTF group"))?;
                i += 1;
                if stack.is_empty() {
                    if bytes[i..].iter().any(|b| !b.is_ascii_whitespace()) {
                        return Err(document_error("data after RTF root group"));
                    }
                    break;
                }
            }
            b'\r' | b'\n' => i += 1,
            b'\\' => {
                i += 1;
                let symbol = *bytes
                    .get(i)
                    .ok_or_else(|| document_error("truncated RTF escape"))?;
                if matches!(symbol, b'\\' | b'{' | b'}' | b'\'') {
                    let value = if symbol == b'\'' {
                        let hex = bytes
                            .get(i + 1..i + 3)
                            .and_then(|s| std::str::from_utf8(s).ok())
                            .and_then(|s| u8::from_str_radix(s, 16).ok())
                            .ok_or_else(|| document_error("invalid RTF hex escape"))?;
                        i += 3;
                        hex
                    } else {
                        i += 1;
                        symbol
                    };
                    if fallback > 0 {
                        fallback -= 1;
                    } else if !state.skip {
                        pending.push(value);
                    }
                    continue;
                }
                flush(&mut pending, state, &mut units)?;
                if !symbol.is_ascii_alphabetic() {
                    i += 1;
                    if symbol == b'*' {
                        state.skip = true;
                    } else if fallback > 0 {
                        fallback -= 1;
                    } else if !state.skip {
                        match symbol {
                            b'~' => units.push(0x00a0),
                            b'_' => units.push(0x2011),
                            b'-' => units.push(0x00ad),
                            _ => {}
                        }
                    }
                    continue;
                }
                let start = i;
                while bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    i += 1;
                }
                let word = &bytes[start..i];
                let number_start = i;
                if bytes.get(i) == Some(&b'-') {
                    i += 1;
                }
                while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let number = if i > number_start {
                    Some(
                        std::str::from_utf8(&bytes[number_start..i])
                            .ok()
                            .and_then(|s| s.parse::<i32>().ok())
                            .ok_or_else(|| document_error("invalid RTF numeric parameter"))?,
                    )
                } else {
                    None
                };
                if bytes.get(i) == Some(&b' ') {
                    i += 1;
                }
                match word {
                    b"fonttbl" | b"colortbl" | b"stylesheet" | b"info" | b"pict" | b"object"
                    | b"header" | b"footer" | b"filetbl" | b"listtable" | b"listoverridetable"
                    | b"generator" | b"fldinst" => state.skip = true,
                    b"ansicpg" => {
                        let codepage =
                            number.ok_or_else(|| document_error("missing RTF code page"))?;
                        let label = match codepage {
                            932 => "shift_jis".into(),
                            936 => "gbk".into(),
                            949 => "euc-kr".into(),
                            950 => "big5".into(),
                            65001 => "utf-8".into(),
                            _ => format!("windows-{codepage}"),
                        };
                        state.encoding = encoding_rs::Encoding::for_label(label.as_bytes())
                            .ok_or_else(|| document_error("unsupported RTF code page"))?;
                    }
                    b"mac" => state.encoding = encoding_rs::MACINTOSH,
                    b"uc" => {
                        state.fallback = number
                            .and_then(|n| usize::try_from(n).ok())
                            .filter(|n| *n <= 32)
                            .ok_or_else(|| document_error("invalid RTF Unicode fallback count"))?;
                    }
                    b"u" => {
                        let value = number
                            .filter(|n| (-32768..=65535).contains(n))
                            .ok_or_else(|| document_error("invalid RTF Unicode escape"))?;
                        if !state.skip {
                            units.push(value as u16);
                        }
                        fallback = state.fallback;
                    }
                    b"bin" => {
                        let count = number
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or_else(|| document_error("invalid RTF binary length"))?;
                        i = i
                            .checked_add(count)
                            .filter(|end| *end <= bytes.len())
                            .ok_or_else(|| document_error("truncated RTF binary data"))?;
                    }
                    _ if !state.skip && fallback == 0 => {
                        let value = match word {
                            b"par" | b"line" | b"row" | b"sect" => Some('\n'),
                            b"tab" | b"cell" => Some('\t'),
                            b"emdash" => Some('—'),
                            b"endash" => Some('–'),
                            b"bullet" => Some('•'),
                            b"lquote" => Some('‘'),
                            b"rquote" => Some('’'),
                            b"ldblquote" => Some('“'),
                            b"rdblquote" => Some('”'),
                            _ => None,
                        };
                        if let Some(value) = value {
                            units.push(value as u16);
                        }
                    }
                    _ => {}
                }
            }
            byte => {
                if fallback > 0 {
                    fallback -= 1;
                } else if !state.skip {
                    pending.push(byte);
                }
                i += 1;
            }
        }
    }
    if !stack.is_empty() {
        return Err(document_error("unterminated RTF group"));
    }
    flush(&mut pending, state, &mut units)?;
    let text = String::from_utf16(&units)
        .map_err(|_| document_error("invalid RTF Unicode surrogate sequence"))?;
    if text.len() > MAX_TEXT_BYTES {
        return Err(document_error("RTF text limit exceeded"));
    }
    Ok(text)
}

/// Extract text content from an RTFD directory.
pub fn extract_text_from_rtfd(dir_path: &std::path::Path) -> Result<String, JobError> {
    let read_member = |path: &std::path::Path| {
        let file = crate::secure_fs::open_regular(path)
            .map_err(|e| document_error(format!("failed opening {}: {e}", path.display())))?;
        extract_text_from_rtf(&read_bounded_document_file(file)?)
    };
    let rtf_file = dir_path.join("TXT.rtf");
    if rtf_file
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink())
    {
        return read_member(&rtf_file);
    }

    for entry in std::fs::read_dir(dir_path).map_err(|e| JobError::EngineFailed {
        message: format!("failed reading directory {}: {e}", dir_path.display()),
    })? {
        let entry = entry.map_err(|e| JobError::EngineFailed {
            message: format!("failed reading entry in {}: {e}", dir_path.display()),
        })?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rtf"))
        {
            return read_member(&path);
        }
    }
    Err(JobError::EngineFailed {
        message: format!("no TXT.rtf found in RTFD bundle {}", dir_path.display()),
    })
}

const APPLE_PLIST_DOCTYPE: &str = r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#;

/// Remove only the exact standard Apple plist DOCTYPE (after an optional XML
/// declaration); any other DTD is left in place so `parse_xml` rejects it.
fn strip_apple_plist_doctype(text: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = text.trim_start();
    let decl_end = if trimmed.starts_with("<?xml") {
        match trimmed.find("?>") {
            Some(i) => i + 2,
            None => return std::borrow::Cow::Borrowed(text),
        }
    } else {
        0
    };
    let (decl, rest) = trimmed.split_at(decl_end);
    match rest.trim_start().strip_prefix(APPLE_PLIST_DOCTYPE) {
        Some(after) => std::borrow::Cow::Owned(format!("{decl}\n{after}")),
        None => std::borrow::Cow::Borrowed(text),
    }
}

/// Extract text content from a .textclipping or .clipping file.
pub fn extract_text_from_textclipping(path: &std::path::Path) -> Result<String, JobError> {
    let bytes = read_document(path)?;

    if bytes.starts_with(b"{\\rtf") {
        return extract_text_from_rtf(&bytes);
    }

    let text = std::str::from_utf8(&bytes)
        .map_err(|_| document_error("unsupported binary clipping encoding"))?;
    if text.trim_start().starts_with("<?xml") || text.trim_start().starts_with("<plist") {
        let text = strip_apple_plist_doctype(text);
        let document = parse_xml(&text)?;
        if !document.root_element().has_tag_name("plist") {
            return Err(document_error("invalid clipping property list"));
        }
        let strings: Vec<_> = document
            .descendants()
            .filter(|n| n.has_tag_name("string"))
            .map(|n| n.text().unwrap_or_default())
            .collect();
        if strings.is_empty() {
            return Err(document_error("clipping property list has no text"));
        }
        let text = strings.join("\n");
        validate_pages(std::slice::from_ref(&text))?;
        Ok(text)
    } else {
        validate_pages(&[text.to_owned()])?;
        Ok(text.to_owned())
    }
}

/// Extract page texts structurally, independent of the source namespace prefix.
pub fn extract_text_from_docx(bytes: &[u8]) -> Result<Vec<String>, JobError> {
    let mut zip = document_zip(bytes)?;
    let mut budget = MAX_DOCUMENT_BYTES;
    let xml = zip_member(&mut zip, "word/document.xml", &mut budget)?;
    let doc = parse_xml(&xml)?;
    let root = doc.root_element();
    let namespace = root
        .tag_name()
        .namespace()
        .ok_or_else(|| document_error("DOCX namespace missing"))?;
    if root.tag_name().name() != "document"
        || !matches!(
            namespace,
            "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                | "http://purl.oclc.org/ooxml/wordprocessingml/main"
        )
    {
        return Err(document_error("invalid DOCX document root"));
    }
    let body = root
        .children()
        .find(|n| n.has_tag_name((namespace, "body")))
        .ok_or_else(|| document_error("DOCX has no document body"))?;
    fn visit(
        node: roxmltree::Node<'_, '_>,
        ns: &str,
        pages: &mut Vec<String>,
        text: &mut String,
        paragraph: &mut bool,
    ) -> Result<(), JobError> {
        if node.has_tag_name((ns, "del")) || node.has_tag_name((ns, "moveFrom")) {
            return Ok(());
        }
        if node.has_tag_name((ns, "p")) {
            let only_page_break = node
                .descendants()
                .any(|n| n.has_tag_name((ns, "br")) && n.attribute((ns, "type")) == Some("page"))
                && !node
                    .descendants()
                    .any(|n| n.has_tag_name((ns, "t")) || n.has_tag_name((ns, "tab")));
            if !only_page_break {
                if *paragraph {
                    text.push('\n');
                }
                *paragraph = true;
            }
        } else if node.has_tag_name((ns, "tc")) {
            if node
                .prev_siblings()
                .skip(1)
                .any(|n| n.has_tag_name((ns, "tc")))
            {
                text.push('\t');
                *paragraph = false;
            }
        } else if node.has_tag_name((ns, "t")) {
            for child in node.children().filter(|n| n.is_text()) {
                text.push_str(child.text().unwrap_or_default());
            }
        } else if node.has_tag_name((ns, "tab")) {
            text.push('\t');
        } else if node.has_tag_name((ns, "br")) || node.has_tag_name((ns, "cr")) {
            if node.attribute((ns, "type")) == Some("page") {
                pages.push(std::mem::take(text));
                *paragraph = false;
            } else {
                text.push('\n');
            }
        } else if node.has_tag_name((ns, "noBreakHyphen")) {
            text.push('\u{2011}');
        }
        for child in node.children().filter(|n| n.is_element()) {
            visit(child, ns, pages, text, paragraph)?;
        }
        if text.len() > MAX_TEXT_BYTES || pages.len() > 4000 {
            return Err(document_error("DOCX text/page limit exceeded"));
        }
        Ok(())
    }
    let mut pages = Vec::new();
    let mut text = String::new();
    visit(body, namespace, &mut pages, &mut text, &mut false)?;
    pages.push(text);
    validate_pages(&pages)?;
    Ok(pages)
}

fn document_zip(bytes: &[u8]) -> Result<zip::ZipArchive<Cursor<&[u8]>>, JobError> {
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(document_error("document input limit exceeded"));
    }
    let mut reader = Cursor::new(bytes);
    let limits = crate::archive::ArchiveLimits {
        max_files: 4096,
        ..Default::default()
    };
    crate::archive::preflight_zip(&mut reader, &limits, None)
        .map_err(|e| document_error(format!("invalid document ZIP: {e}")))?;
    reader.set_position(0);
    let mut zip = zip::ZipArchive::new(reader)
        .map_err(|e| document_error(format!("invalid document ZIP: {e}")))?;
    let mut names = std::collections::BTreeSet::new();
    let mut expanded = 0u64;
    for index in 0..zip.len() {
        let (name, size) = {
            let member = zip
                .by_index(index)
                .map_err(|e| document_error(format!("invalid document ZIP member: {e}")))?;
            let name = member
                .name()
                .map_err(|e| document_error(format!("invalid document ZIP name: {e}")))?
                .into_owned();
            (name, member.size())
        };
        if !names.insert(name) {
            return Err(document_error("duplicate document ZIP member"));
        }
        expanded = expanded
            .checked_add(size)
            .filter(|size| *size <= (MAX_DOCUMENT_BYTES * 2) as u64)
            .ok_or_else(|| document_error("document ZIP expanded-byte limit exceeded"))?;
    }
    Ok(zip)
}

fn html_text(html: &str) -> Result<String, JobError> {
    if html.len() > MAX_XML_BYTES {
        return Err(document_error("HTML input limit exceeded"));
    }
    let doc = scraper::Html::parse_document(html);
    let mut text = String::new();

    fn visit_html_node(
        node: ego_tree::NodeRef<'_, scraper::Node>,
        text: &mut String,
        in_ignore: bool,
        depth: usize,
    ) -> Result<(), JobError> {
        if depth > MAX_NESTING {
            return Err(document_error("HTML nesting limit exceeded"));
        }
        let ignore = in_ignore
            || matches!(node.value(), scraper::Node::Element(e) if matches!(e.name(), "script" | "style" | "head" | "template"));

        match node.value() {
            scraper::Node::Text(value) => {
                if !ignore {
                    text.push_str(value.as_ref());
                }
            }
            scraper::Node::Element(element) if element.name() == "br" && !ignore => {
                text.push('\n');
            }
            _ => {}
        }

        for child in node.children() {
            visit_html_node(child, text, ignore, depth + 1)?;
        }

        if matches!(node.value(), scraper::Node::Element(e) if matches!(e.name(), "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "pre"))
            && !ignore
        {
            text.push('\n');
        }

        if text.len() > MAX_TEXT_BYTES {
            return Err(document_error("HTML text limit exceeded"));
        }
        Ok(())
    }

    visit_html_node(doc.tree.root(), &mut text, false, 0)?;
    Ok(text)
}

fn epub_text(bytes: &[u8]) -> Result<Vec<String>, JobError> {
    let mut zip = document_zip(bytes)?;
    let mut budget = MAX_DOCUMENT_BYTES;
    let container = zip_member(&mut zip, "META-INF/container.xml", &mut budget)?;
    let container = parse_xml(&container)?;
    let package = container
        .descendants()
        .find(|n| {
            n.has_tag_name((
                "urn:oasis:names:tc:opendocument:xmlns:container",
                "rootfile",
            ))
        })
        .and_then(|n| n.attribute("full-path"))
        .ok_or_else(|| document_error("EPUB missing package root"))?;
    let opf = zip_member(&mut zip, package, &mut budget)?;
    let opf = parse_xml(&opf)?;
    const OPF: &str = "http://www.idpf.org/2007/opf";
    let base = package.rsplit_once('/').map_or("", |(base, _)| base);
    let spine = opf
        .descendants()
        .filter(|n| n.has_tag_name((OPF, "itemref")));
    let page_count = spine.clone().take(MAX_DOCUMENT_PAGES + 1).count();
    if page_count == 0 {
        return Err(document_error("EPUB has an empty spine"));
    }
    if page_count > MAX_DOCUMENT_PAGES {
        return Err(document_error("document page count exceeds limits"));
    }

    let mut manifest = std::collections::HashMap::new();
    for item in opf.descendants().filter(|n| n.has_tag_name((OPF, "item"))) {
        if let Some(id) = item.attribute("id") {
            manifest.entry(id).or_insert_with(|| item.attribute("href"));
        }
    }

    let mut pages = Vec::with_capacity(page_count);
    for reference in spine {
        let id = reference
            .attribute("idref")
            .ok_or_else(|| document_error("EPUB missing spine idref"))?;
        let href = manifest
            .get(id)
            .ok_or_else(|| document_error("EPUB unresolved spine item"))?
            .ok_or_else(|| document_error("EPUB missing item href"))?;
        if href.contains(':') || href.starts_with('/') || href.split('/').any(|c| c == "..") {
            return Err(document_error("EPUB external or escaping spine reference"));
        }
        let resolved;
        let member = if base.is_empty() {
            href
        } else {
            resolved = format!("{base}/{href}");
            &resolved
        };
        pages.push(html_text(&zip_member(&mut zip, member, &mut budget)?)?);
    }
    validate_pages(&pages)?;
    Ok(pages)
}

/// Extract document page texts from an input document file.
pub fn extract_text_from_document_file(path: &std::path::Path) -> Result<Vec<String>, JobError> {
    if path.is_dir() {
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rtfd"))
        {
            let text = extract_text_from_rtfd(path)?;
            return Ok(vec![text]);
        }
        return Err(JobError::InvalidRequest {
            message: format!("unsupported directory document: {}", path.display()),
        });
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        match ext_lower.as_str() {
            "rtf" => {
                let bytes = read_document(path)?;
                return Ok(vec![extract_text_from_rtf(&bytes)?]);
            }
            "textclipping" | "clipping" => {
                let text = extract_text_from_textclipping(path)?;
                return Ok(vec![text]);
            }
            "docx" => {
                let bytes = read_document(path)?;
                return extract_text_from_docx(&bytes);
            }
            "pages" => {
                let bytes = read_document(path)?;
                return extract_text_from_pages(&bytes);
            }
            "epub" => {
                let bytes = read_document(path)?;
                return epub_text(&bytes);
            }
            "html" | "htm" => {
                let bytes = read_document(path)?;
                let html = String::from_utf8(bytes)
                    .map_err(|e| document_error(format!("HTML not UTF-8: {e}")))?;
                let text = html_text(&html)?;
                return Ok(vec![text]);
            }
            "md" | "markdown" | "txt" => {
                let bytes = read_document(path)?;
                let text = decode_document_text(&bytes)?;
                let pages: Vec<String> = text
                    .split('\x0c')
                    .flat_map(|part| part.split("\n---\n"))
                    .map(|s| s.to_string())
                    .collect();
                validate_pages(&pages)?;
                return Ok(pages);
            }
            _ => {}
        }
    }

    let bytes = read_document(path)?;
    if bytes.starts_with(b"{\\rtf") {
        return Ok(vec![extract_text_from_rtf(&bytes)?]);
    }

    Err(document_error("unrecognized document format"))
}

#[cfg(test)]
mod pages_tests {
    use super::*;

    fn package_index(name: &str, content: &str) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn body_excludes_template_and_header_text_without_duplicating_spans() {
        let xml = r#"<sl:document xmlns:sl="http://developer.apple.com/namespaces/sl" xmlns:sf="http://developer.apple.com/namespaces/sf">
<sl:section-prototypes><sl:prototype><sf:text-storage sf:kind="body"><sf:text-body><sf:p>PRIVATE TEMPLATE</sf:p></sf:text-body></sf:text-storage></sl:prototype></sl:section-prototypes>
<sf:headers><sf:p>PRIVATE HEADER</sf:p></sf:headers>
<sf:text-storage sf:kind="body"><sf:text-body><sf:section><sf:layout><sf:p> Main <sf:span>&amp; Ω </sf:span><sf:br/></sf:p><sf:p><sf:span>مرحبا</sf:span></sf:p></sf:layout></sf:section></sf:text-body></sf:text-storage>
</sl:document>"#;
        let bytes = package_index("index.xml", xml);
        assert_eq!(
            extract_text_from_pages(&bytes).unwrap(),
            [" Main & Ω \nمرحبا"]
        );
    }

    #[test]
    fn preserves_page_boundaries_blank_pages_and_text_whitespace() {
        let pages = vec![" \tA & <B>\n\n".into(), String::new(), "مرحبا 中文 ".into()];
        let bytes = export_pdf_to_pages("Title & <metadata>", &pages).unwrap();
        assert_eq!(extract_text_from_pages(&bytes).unwrap(), pages);
    }

    #[test]
    fn rejects_plain_text_zip_disguised_as_pages() {
        let bytes = package_index("Document.txt", "not a Pages document");
        assert!(extract_text_from_pages(&bytes).is_err());
    }
}

#[cfg(test)]
mod textclipping_tests {
    use super::*;

    fn clipping(name: &str, contents: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "entropy-{}-{name}.textClipping",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn accepts_standard_apple_plist_doctype() {
        let path = clipping(
            "apple",
            &format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{APPLE_PLIST_DOCTYPE}\n<plist version=\"1.0\"><dict><string>hello</string></dict></plist>"
            ),
        );
        let result = extract_text_from_textclipping(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(result.unwrap(), "hello");
    }

    #[test]
    fn rejects_plist_with_internal_subset_entity() {
        let path = clipping(
            "entity",
            "<?xml version=\"1.0\"?>\n<!DOCTYPE plist [<!ENTITY x \"boom\">]>\n<plist version=\"1.0\"><dict><string>&x;</string></dict></plist>",
        );
        let result = extract_text_from_textclipping(&path);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
    }
}

#[cfg(test)]
mod document_reader_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn rtfd_refuses_symlinked_members() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let bundle = root.join("document.rtfd");
        std::fs::create_dir(&bundle).unwrap();
        let target = root.join("outside.rtf");
        std::fs::write(&target, br"{\rtf1 outside the bundle}").unwrap();

        let preferred = bundle.join("TXT.rtf");
        std::os::unix::fs::symlink(&target, &preferred).unwrap();
        assert!(extract_text_from_rtfd(&bundle).is_err());

        std::fs::rename(&preferred, bundle.join("fallback.rtf")).unwrap();
        assert!(extract_text_from_rtfd(&bundle).is_err());
    }

    #[test]
    fn epub_rejects_oversized_spine_before_reading_chapters() {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("META-INF/container.xml", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf"/></rootfiles></container>"#)
            .unwrap();
        zip.start_file("content.opf", SimpleFileOptions::default())
            .unwrap();
        write!(
            zip,
            r#"<package xmlns="http://www.idpf.org/2007/opf"><manifest><item id="chapter" href="missing.xhtml"/></manifest><spine>{}</spine></package>"#,
            r#"<itemref idref="chapter"/>"#.repeat(MAX_DOCUMENT_PAGES + 1),
        )
        .unwrap();
        let bytes = zip.finish().unwrap().into_inner();

        assert!(matches!(
            epub_text(&bytes),
            Err(JobError::EngineFailed { message }) if message == "document page count exceeds limits"
        ));
    }
}
