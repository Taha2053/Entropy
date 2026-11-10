// SPDX-License-Identifier: AGPL-3.0-or-later
//! Document generator for exporting PDF content into DOCX, PAGES, PPTX, XLSX, EPUB, TXT, and MD.

use std::io::{Cursor, Write};

use entropy_core::jobs::JobError;
use zip::write::{SimpleFileOptions, ZipWriter};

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
        for line in page_text.lines() {
            let escaped = xml_escape(line);
            doc_xml.push_str("    <w:p><w:r><w:t>");
            doc_xml.push_str(&escaped);
            doc_xml.push_str("</w:t></w:r></w:p>\n");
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

/// Convert extracted PDF page texts into a standard Microsoft PowerPoint PPTX presentation.
pub fn export_pdf_to_pptx(pages: &[String]) -> Result<Vec<u8>, JobError> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let opt = SimpleFileOptions::default();

    let slide_count = pages.len().max(1);

    // 1. [Content_Types].xml
    let mut content_types = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
"#,
    );
    for i in 1..=slide_count {
        content_types.push_str(&format!(
            "  <Override PartName=\"/ppt/slides/slide{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>\n"
        ));
    }
    content_types.push_str("</Types>");

    zip.start_file("[Content_Types].xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx content types: {e}"),
        })?;
    zip.write_all(content_types.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx content types xml: {e}"),
        })?;

    // 2. _rels/.rels
    zip.start_file("_rels/.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx root rels: {e}"),
        })?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#,
    )
    .map_err(|e| JobError::EngineFailed {
        message: format!("failed writing pptx rels xml: {e}"),
    })?;

    // 3. ppt/presentation.xml
    let mut pres_xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <p:sldIdLst>
"#,
    );
    for i in 1..=slide_count {
        pres_xml.push_str(&format!(
            "    <p:sldId id=\"{}\" r:id=\"rId{}\"/>\n",
            255 + i,
            i
        ));
    }
    pres_xml.push_str("  </p:sldIdLst>\n</p:presentation>");

    zip.start_file("ppt/presentation.xml", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx presentation: {e}"),
        })?;
    zip.write_all(pres_xml.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx presentation xml: {e}"),
        })?;

    // 4. ppt/_rels/presentation.xml.rels
    let mut pres_rels = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
    );
    for i in 1..=slide_count {
        pres_rels.push_str(&format!(
            "  <Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{}.xml\"/>\n",
            i, i
        ));
    }
    pres_rels.push_str("</Relationships>");

    zip.start_file("ppt/_rels/presentation.xml.rels", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx presentation rels: {e}"),
        })?;
    zip.write_all(pres_rels.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pptx presentation rels xml: {e}"),
        })?;

    // 5. Slides
    for (idx, page_text) in pages.iter().enumerate() {
        let slide_num = idx + 1;
        let mut slide_xml = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr/>
      <p:sp>
        <p:nvSpPr><p:cNvPr id="2" name="Text"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="457200" y="457200"/><a:ext cx="8229600" cy="5943600"/></a:xfrm></p:spPr>
        <p:txBody>
          <a:bodyPr/>
"#,
        );
        for line in page_text.lines() {
            let escaped = xml_escape(line);
            slide_xml.push_str(&format!(
                "          <a:p><a:r><a:t>{}</a:t></a:r></a:p>\n",
                escaped
            ));
        }
        slide_xml.push_str(
            r#"        </p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
</p:sld>"#,
        );

        zip.start_file(format!("ppt/slides/slide{slide_num}.xml"), opt)
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed writing pptx slide {slide_num}: {e}"),
            })?;
        zip.write_all(slide_xml.as_bytes())
            .map_err(|e| JobError::EngineFailed {
                message: format!("failed writing pptx slide {slide_num} xml: {e}"),
            })?;
    }

    let res = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed finishing pptx zip archive: {e}"),
    })?;
    Ok(res.into_inner())
}

/// Convert extracted PDF page texts into a standard Microsoft Excel XLSX spreadsheet.
pub fn export_pdf_to_xlsx(pages: &[String]) -> Result<Vec<u8>, JobError> {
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
  </metadata>
  <manifest>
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

    // 4. XHTML Pages
    for (idx, page_text) in pages.iter().enumerate() {
        let page_num = idx + 1;
        let mut xhtml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Page {}</title></head>
<body>
  <h2>Page {}</h2>
"#,
            page_num, page_num
        );
        for line in page_text.lines() {
            let escaped = xml_escape(line.trim());
            if !escaped.is_empty() {
                xhtml.push_str(&format!("  <p>{}</p>\n", escaped));
            }
        }
        xhtml.push_str("</body>\n</html>");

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

/// Convert extracted PDF page texts into an Apple Pages document package archive.
pub fn export_pdf_to_pages(title: &str, pages: &[String]) -> Result<Vec<u8>, JobError> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let opt = SimpleFileOptions::default();

    // 1. Metadata/Properties.plist
    let plist_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>title</key>
  <string>{}</string>
  <key>pageCount</key>
  <integer>{}</integer>
</dict>
</plist>"#,
        xml_escape(title),
        pages.len()
    );

    zip.start_file("Metadata/Properties.plist", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pages metadata: {e}"),
        })?;
    zip.write_all(plist_xml.as_bytes())
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pages plist xml: {e}"),
        })?;

    // 2. Document text export
    let txt_content = export_pdf_to_txt(pages);
    zip.start_file("Document.txt", opt)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pages document text: {e}"),
        })?;
    zip.write_all(&txt_content)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed writing pages txt: {e}"),
        })?;

    let res = zip.finish().map_err(|e| JobError::EngineFailed {
        message: format!("failed finishing pages package: {e}"),
    })?;
    Ok(res.into_inner())
}

/// Extract text content from raw RTF bytes.
pub fn extract_text_from_rtf(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut i = 0;
    let len = bytes.len();
    let mut skip_depth = 0usize;
    let mut group_stack = Vec::new();

    while i < len {
        let b = bytes[i];
        match b {
            b'{' => {
                i += 1;
                group_stack.push(skip_depth > 0);
            }
            b'}' => {
                i += 1;
                if let Some(was_skipping) = group_stack.pop()
                    && !was_skipping
                    && skip_depth > 0
                {
                    skip_depth -= 1;
                }
            }
            b'\\' => {
                i += 1;
                if i >= len {
                    break;
                }
                let next = bytes[i];
                match next {
                    b'\\' | b'{' | b'}' => {
                        if skip_depth == 0 {
                            out.push(next as char);
                        }
                        i += 1;
                    }
                    b'\'' => {
                        i += 1;
                        if i + 2 <= len {
                            if let Ok(hex_str) = std::str::from_utf8(&bytes[i..i + 2])
                                && let Ok(val) = u8::from_str_radix(hex_str, 16)
                                && skip_depth == 0
                            {
                                out.push(val as char);
                            }
                            i += 2;
                        }
                    }
                    b'*' => {
                        skip_depth += 1;
                        i += 1;
                    }
                    _ => {
                        let start = i;
                        while i < len && bytes[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = &bytes[start..i];
                        if i < len && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) {
                            i += 1;
                            while i < len && bytes[i].is_ascii_digit() {
                                i += 1;
                            }
                        }
                        if i < len && bytes[i] == b' ' {
                            i += 1;
                        }

                        if word == b"fonttbl"
                            || word == b"colortbl"
                            || word == b"stylesheet"
                            || word == b"info"
                            || word == b"pict"
                        {
                            skip_depth += 1;
                        } else if word == b"par"
                            || word == b"line"
                            || word == b"row"
                            || word == b"sect"
                        {
                            if skip_depth == 0 {
                                out.push('\n');
                            }
                        } else if word == b"tab" && skip_depth == 0 {
                            out.push('\t');
                        }
                    }
                }
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            _ => {
                if skip_depth == 0 {
                    out.push(b as char);
                }
                i += 1;
            }
        }
    }
    out
}

/// Extract text content from an RTFD directory.
pub fn extract_text_from_rtfd(dir_path: &std::path::Path) -> Result<String, JobError> {
    let rtf_file = dir_path.join("TXT.rtf");
    if rtf_file.is_file() {
        let bytes = std::fs::read(&rtf_file).map_err(|e| JobError::EngineFailed {
            message: format!("failed reading {}: {e}", rtf_file.display()),
        })?;
        Ok(extract_text_from_rtf(&bytes))
    } else {
        for entry in std::fs::read_dir(dir_path).map_err(|e| JobError::EngineFailed {
            message: format!("failed reading directory {}: {e}", dir_path.display()),
        })? {
            let entry = entry.map_err(|e| JobError::EngineFailed {
                message: format!("failed reading entry in {}: {e}", dir_path.display()),
            })?;
            if entry
                .path()
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("rtf"))
            {
                let bytes = std::fs::read(entry.path()).map_err(|e| JobError::EngineFailed {
                    message: format!("failed reading {}: {e}", entry.path().display()),
                })?;
                return Ok(extract_text_from_rtf(&bytes));
            }
        }
        Err(JobError::EngineFailed {
            message: format!("no TXT.rtf found in RTFD bundle {}", dir_path.display()),
        })
    }
}

/// Extract text content from a .textclipping or .clipping file.
pub fn extract_text_from_textclipping(path: &std::path::Path) -> Result<String, JobError> {
    let bytes = std::fs::read(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed reading clipping {}: {e}", path.display()),
    })?;

    if bytes.starts_with(b"{\\rtf") {
        return Ok(extract_text_from_rtf(&bytes));
    }

    if let Ok(s) = std::str::from_utf8(&bytes) {
        if s.contains("<plist") && s.contains("<string>") {
            let mut result = String::new();
            let mut rest = s;
            while let Some(start) = rest.find("<string>") {
                let after_open = &rest[start + 8..];
                if let Some(end) = after_open.find("</string>") {
                    let text = &after_open[..end];
                    if !result.is_empty() {
                        result.push('\n');
                    }
                    result.push_str(text);
                    rest = &after_open[end + 9..];
                } else {
                    break;
                }
            }
            if !result.is_empty() {
                return Ok(result);
            }
        }
        return Ok(s.to_string());
    }

    let mut printable = String::new();
    for &b in &bytes {
        if b.is_ascii_graphic() || b == b' ' || b == b'\n' || b == b'\t' {
            printable.push(b as char);
        }
    }
    if !printable.is_empty() {
        Ok(printable)
    } else {
        Err(JobError::EngineFailed {
            message: format!("no extractable text found in clipping {}", path.display()),
        })
    }
}

/// Extract page texts from a Microsoft Word .docx file.
pub fn extract_text_from_docx(bytes: &[u8]) -> Result<Vec<String>, JobError> {
    let cursor = Cursor::new(bytes);
    let mut zip = zip::read::ZipArchive::new(cursor).map_err(|e| JobError::EngineFailed {
        message: format!("invalid docx zip container: {e}"),
    })?;

    let mut doc_file = zip
        .by_name("word/document.xml")
        .map_err(|e| JobError::EngineFailed {
            message: format!("missing word/document.xml in docx: {e}"),
        })?;

    let mut xml = String::new();
    use std::io::Read;
    doc_file
        .read_to_string(&mut xml)
        .map_err(|e| JobError::EngineFailed {
            message: format!("failed reading word/document.xml: {e}"),
        })?;

    let mut pages = Vec::new();
    let mut current_page = String::new();

    let mut rest = xml.as_str();
    while !rest.is_empty() {
        if let Some(open) = rest.find("<w:") {
            let tag_content = &rest[open..];
            if let Some(close) = tag_content.find('>') {
                let tag = &tag_content[..close + 1];
                if tag.starts_with("<w:t>") || tag.starts_with("<w:t ") {
                    let after_tag = &tag_content[close + 1..];
                    if let Some(end_tag) = after_tag.find("</w:t>") {
                        let text = &after_tag[..end_tag];
                        current_page.push_str(text);
                        rest = &after_tag[end_tag + 6..];
                        continue;
                    }
                } else if tag.contains("w:type=\"page\"") {
                    pages.push(current_page.clone());
                    current_page.clear();
                } else if tag == "</w:p>" {
                    current_page.push('\n');
                }
                rest = &tag_content[close + 1..];
            } else {
                break;
            }
        } else {
            break;
        }
    }
    if !current_page.trim().is_empty() || pages.is_empty() {
        pages.push(current_page);
    }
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
                let bytes = std::fs::read(path).map_err(|e| JobError::EngineFailed {
                    message: format!("failed reading {}: {e}", path.display()),
                })?;
                return Ok(vec![extract_text_from_rtf(&bytes)]);
            }
            "textclipping" | "clipping" => {
                let text = extract_text_from_textclipping(path)?;
                return Ok(vec![text]);
            }
            "docx" => {
                let bytes = std::fs::read(path).map_err(|e| JobError::EngineFailed {
                    message: format!("failed reading {}: {e}", path.display()),
                })?;
                return extract_text_from_docx(&bytes);
            }
            "pages" => {
                if let Ok(bytes) = std::fs::read(path) {
                    let cursor = Cursor::new(&bytes);
                    if let Ok(mut zip) = zip::read::ZipArchive::new(cursor) {
                        use std::io::Read;
                        if let Ok(mut f) = zip.by_name("Document.txt") {
                            let mut s = String::new();
                            if f.read_to_string(&mut s).is_ok() {
                                return Ok(vec![s]);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let bytes = std::fs::read(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed reading {}: {e}", path.display()),
    })?;
    if bytes.starts_with(b"{\\rtf") {
        return Ok(vec![extract_text_from_rtf(&bytes)]);
    }

    let text = String::from_utf8_lossy(&bytes).into_owned();
    let pages: Vec<String> = text
        .split('\x0c')
        .flat_map(|part| part.split("\n---\n"))
        .map(|s| s.to_string())
        .collect();

    Ok(pages)
}
