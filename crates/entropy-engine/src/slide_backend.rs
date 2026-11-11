// SPDX-License-Identifier: AGPL-3.0-or-later
//! Presentation slides processing backend for converting PPT and PPTX to PDF, JPG, and PNG.
//!
//! Supports PPTX (Office Open XML Presentation) and legacy PPT (PowerPoint 97-2004
//! binary compound document format). Converts slides to 16:9 widescreen PDF documents
//! and high-resolution JPG/PNG raster images.

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobRequest, JobResult, JobStatus, OperationOptions,
    OutputLocation, OutputSpec, validate_request,
};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::bundle::EngineKind;
use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::{Backend, JobContext};
use crate::slide_font::FONT_8X8;

/// Extracted data for a single presentation slide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlideData {
    pub slide_number: usize,
    pub title: String,
    pub paragraphs: Vec<String>,
}

/// Check whether a path represents a supported slide presentation format.
pub fn is_slide_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "pptx" | "ppsx" | "potx" | "ppt" | "pps" | "pot"
        ) {
            return true;
        }
    }
    if path.exists()
        && let Ok(det) = detect_file(path)
    {
        return det.kind == FileKind::Slide;
    }
    false
}

/// Parse and extract slides from an input presentation file (.pptx or .ppt).
pub fn extract_slides_from_file(path: &Path) -> Result<Vec<SlideData>, JobError> {
    let bytes = fs::read(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed reading {}: {e}", path.display()),
    })?;

    if is_pptx_bytes(&bytes) {
        extract_slides_from_pptx(&bytes)
    } else if is_ppt_bytes(&bytes) {
        extract_slides_from_ppt(&bytes)
    } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(ext_lower.as_str(), "pptx" | "ppsx" | "potx") {
            extract_slides_from_pptx(&bytes)
        } else {
            extract_slides_from_ppt(&bytes)
        }
    } else {
        extract_slides_from_pptx(&bytes).or_else(|_| extract_slides_from_ppt(&bytes))
    }
}

fn is_pptx_bytes(buf: &[u8]) -> bool {
    buf.starts_with(&[0x50, 0x4B, 0x03, 0x04])
}

fn is_ppt_bytes(buf: &[u8]) -> bool {
    buf.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
}

/// Extract slides from an Office Open XML presentation archive (.pptx).
pub fn extract_slides_from_pptx(bytes: &[u8]) -> Result<Vec<SlideData>, JobError> {
    let cursor = Cursor::new(bytes);
    let mut zip = zip::read::ZipArchive::new(cursor).map_err(|e| JobError::EngineFailed {
        message: format!("invalid pptx zip archive: {e}"),
    })?;

    let mut slide_names = Vec::new();

    // Check presentation relationships for ordered slides
    if let Ok(mut rels) = zip.by_name("ppt/_rels/presentation.xml.rels") {
        let mut rels_xml = String::new();
        if rels.read_to_string(&mut rels_xml).is_ok() {
            slide_names = parse_pptx_rels(&rels_xml);
        }
    }

    // Fallback: discover slide XML files directly
    if slide_names.is_empty() {
        let mut found = Vec::new();
        for i in 0..zip.len() {
            if let Ok(file) = zip.by_index(i)
                && let Ok(name) = file.name()
                && name.starts_with("ppt/slides/slide")
                && name.ends_with(".xml")
            {
                let num_str: String = name
                    .trim_start_matches("ppt/slides/slide")
                    .trim_end_matches(".xml")
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect();
                let num = num_str.parse::<usize>().unwrap_or(0);
                found.push((num, name.to_string()));
            }
        }
        found.sort_by_key(|(n, _)| *n);
        slide_names = found.into_iter().map(|(_, name)| name).collect();
    }

    if slide_names.is_empty() {
        return Err(JobError::EngineFailed {
            message: "no slides found in pptx presentation".to_string(),
        });
    }

    let mut slides = Vec::new();
    for (idx, name) in slide_names.iter().enumerate() {
        let mut xml = String::new();
        if let Ok(mut f) = zip.by_name(name) {
            let _ = f.read_to_string(&mut xml);
        } else if let Ok(mut f) = zip.by_name(&format!("ppt/{name}")) {
            let _ = f.read_to_string(&mut xml);
        }
        let slide = parse_pptx_slide_xml(&xml, idx + 1);
        slides.push(slide);
    }

    Ok(slides)
}

fn parse_pptx_rels(xml: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = xml;
    while let Some(rel_idx) = rest.find("<Relationship ") {
        let rel_body = &rest[rel_idx..];
        if let Some(close) = rel_body.find('>') {
            let tag = &rel_body[..close];
            if (tag.contains("/slide\"") || tag.contains("/slide'"))
                && let Some(target_idx) = tag.find("Target=\"")
            {
                let after = &tag[target_idx + 8..];
                if let Some(end_quote) = after.find('"') {
                    let target = &after[..end_quote];
                    let clean = if let Some(stripped) = target.strip_prefix('/') {
                        stripped.to_string()
                    } else if target.starts_with("slides/") {
                        format!("ppt/{target}")
                    } else {
                        target.to_string()
                    };
                    targets.push(clean);
                }
            }
            rest = &rel_body[close + 1..];
        } else {
            break;
        }
    }
    targets
}

fn parse_pptx_slide_xml(xml: &str, slide_num: usize) -> SlideData {
    let mut title = String::new();
    let mut paragraphs = Vec::new();

    let mut rest = xml;
    while let Some(open) = rest.find("<a:p>").or_else(|| rest.find("<a:p ")) {
        let after_p = &rest[open..];
        if let Some(close_tag) = after_p.find('>') {
            let p_content = &after_p[close_tag + 1..];
            if let Some(end_p) = p_content.find("</a:p>") {
                let inside_p = &p_content[..end_p];
                let text = extract_runs_text(inside_p);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let prior = &rest[..open];
                    let is_title_ph = prior.contains("type=\"title\"")
                        || prior.contains("type=\"ctrTitle\"")
                        || prior.contains("type=\"subTitle\"");

                    if (is_title_ph || (paragraphs.is_empty() && trimmed.len() <= 100))
                        && title.is_empty()
                    {
                        title = trimmed.to_string();
                    } else {
                        paragraphs.push(trimmed.to_string());
                    }
                }
                rest = &p_content[end_p + 6..];
                continue;
            }
        }
        break;
    }

    if title.is_empty() {
        if !paragraphs.is_empty() {
            title = paragraphs.remove(0);
        } else {
            title = format!("Slide {}", slide_num);
        }
    }

    SlideData {
        slide_number: slide_num,
        title,
        paragraphs,
    }
}

fn extract_runs_text(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(open) = rest.find("<a:t>").or_else(|| rest.find("<a:t ")) {
        let after = &rest[open..];
        if let Some(close_tag) = after.find('>') {
            let text_part = &after[close_tag + 1..];
            if let Some(end_t) = text_part.find("</a:t>") {
                let raw = &text_part[..end_t];
                out.push_str(&unescape_xml(raw));
                rest = &text_part[end_t + 6..];
                continue;
            }
        }
        break;
    }
    out
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Extract slides from a legacy Microsoft PowerPoint binary document (.ppt).
pub fn extract_slides_from_ppt(bytes: &[u8]) -> Result<Vec<SlideData>, JobError> {
    if bytes.len() < 512 {
        return Err(JobError::EngineFailed {
            message: "ppt file too small to be valid".to_string(),
        });
    }

    // Try extracting PowerPoint stream via OLE2 FAT assembly
    let stream_data = extract_ole2_powerpoint_stream(bytes).unwrap_or_else(|| bytes.to_vec());
    let slides = parse_ppt_records(&stream_data);
    if !slides.is_empty() {
        return Ok(slides);
    }

    // Fallback: parse records from raw bytes directly
    let direct_slides = parse_ppt_records(bytes);
    if !direct_slides.is_empty() {
        return Ok(direct_slides);
    }

    // Fallback: scan printable strings in file
    let fallback_slides = scan_ppt_fallback_text(bytes);
    if !fallback_slides.is_empty() {
        return Ok(fallback_slides);
    }

    Err(JobError::EngineFailed {
        message: "no extractable slides found in ppt presentation".to_string(),
    })
}

fn extract_ole2_powerpoint_stream(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        return None;
    }
    if bytes.len() < 512 {
        return None;
    }

    let sector_shift = u16::from_le_bytes([bytes[30], bytes[31]]) as usize;
    let sector_size = if (7..=14).contains(&sector_shift) {
        1 << sector_shift
    } else {
        512
    };

    let dir_start_sector =
        u32::from_le_bytes([bytes[48], bytes[49], bytes[50], bytes[51]]) as usize;

    let dir_offset = 512 + dir_start_sector * sector_size;
    if dir_offset + 128 > bytes.len() {
        return None;
    }

    // Walk directory entries (128 bytes each)
    let max_entries = (bytes.len().saturating_sub(dir_offset)) / 128;
    for i in 0..max_entries.min(64) {
        let entry_offset = dir_offset + i * 128;
        if entry_offset + 128 > bytes.len() {
            break;
        }
        let entry = &bytes[entry_offset..entry_offset + 128];
        let name_len = u16::from_le_bytes([entry[64], entry[65]]) as usize;
        if (4..=64).contains(&name_len) {
            let name_bytes = &entry[..name_len.saturating_sub(2)];
            let u16_chars: Vec<u16> = name_bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let name = String::from_utf16_lossy(&u16_chars);
            if name.eq_ignore_ascii_case("PowerPoint Document")
                || name.eq_ignore_ascii_case("Current User")
            {
                let start_sector =
                    u32::from_le_bytes([entry[116], entry[117], entry[118], entry[119]]) as usize;
                let size =
                    u32::from_le_bytes([entry[120], entry[121], entry[122], entry[123]]) as usize;
                if start_sector != 0xFFFFFFFE && start_sector != 0xFFFFFFFF {
                    let stream_offset = 512 + start_sector * sector_size;
                    if stream_offset < bytes.len() {
                        let avail = bytes.len() - stream_offset;
                        let take = size.min(avail).min(50 * 1024 * 1024);
                        if take > 0 {
                            return Some(bytes[stream_offset..stream_offset + take].to_vec());
                        }
                    }
                }
            }
        }
    }

    None
}

fn parse_ppt_records(data: &[u8]) -> Vec<SlideData> {
    let mut slides = Vec::new();
    let mut current_title = String::new();
    let mut current_paras = Vec::new();
    let mut in_slide = false;

    let mut offset = if data.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        512
    } else {
        0
    };
    while offset + 8 <= data.len() {
        let rec_ver_inst = u16::from_le_bytes([data[offset], data[offset + 1]]);
        let rec_type = u16::from_le_bytes([data[offset + 2], data[offset + 3]]);
        let rec_len = u32::from_le_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]) as usize;

        let is_container = (rec_ver_inst & 0x0F) == 0x0F;

        if rec_type == 0x03E8 {
            // SlideContainer
            if in_slide && (!current_title.is_empty() || !current_paras.is_empty()) {
                slides.push(SlideData {
                    slide_number: slides.len() + 1,
                    title: if current_title.is_empty() {
                        format!("Slide {}", slides.len() + 1)
                    } else {
                        current_title.clone()
                    },
                    paragraphs: current_paras.clone(),
                });
                current_title.clear();
                current_paras.clear();
            }
            in_slide = true;
            offset += 8;
            continue;
        }
        if !is_container && offset + 8 + rec_len > data.len() {
            offset += 1;
            continue;
        }

        let payload_end = (offset + 8 + rec_len).min(data.len());
        let payload = &data[offset + 8..payload_end];

        if rec_type == 0x0FA0 && rec_len >= 2 {
            // TextCharsAtom (UTF-16LE)
            let chars: Vec<u16> = payload
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let text = String::from_utf16_lossy(&chars);
            add_extracted_text(&text, &mut current_title, &mut current_paras);
        } else if rec_type == 0x0FA8 && !payload.is_empty() {
            // TextBytesAtom (ASCII/Latin1)
            let text = String::from_utf8_lossy(payload);
            add_extracted_text(&text, &mut current_title, &mut current_paras);
            offset += 8 + rec_len;
        } else if is_container {
            offset += 8;
        } else {
            offset += 8 + rec_len;
        }
    }

    if in_slide || !current_title.is_empty() || !current_paras.is_empty() {
        slides.push(SlideData {
            slide_number: slides.len() + 1,
            title: if current_title.is_empty() {
                format!("Slide {}", slides.len() + 1)
            } else {
                current_title
            },
            paragraphs: current_paras,
        });
    }

    slides
}

fn add_extracted_text(text: &str, title: &mut String, paras: &mut Vec<String>) {
    let cleaned = text.replace(['\r', '\x0c'], "\n");
    for line in cleaned.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            if title.is_empty() && trimmed.len() <= 100 {
                *title = trimmed.to_string();
            } else {
                paras.push(trimmed.to_string());
            }
        }
    }
}

fn scan_ppt_fallback_text(bytes: &[u8]) -> Vec<SlideData> {
    let mut slides = Vec::new();
    let mut current_paras = Vec::new();

    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let trimmed = line.trim();
        // Keep lines with readable characters
        let printable_count = trimmed
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_ascii_punctuation() || *c == ' ')
            .count();
        if printable_count >= 4 && printable_count * 2 >= trimmed.len() {
            current_paras.push(trimmed.to_string());
        }
    }

    if !current_paras.is_empty() {
        let title = current_paras.remove(0);
        slides.push(SlideData {
            slide_number: 1,
            title,
            paragraphs: current_paras,
        });
    }

    slides
}

/// Convert presentation slides into a clean 16:9 widescreen PDF document.
pub fn slides_to_pdf(slides: &[SlideData]) -> Result<Document, JobError> {
    let mut doc = Document::with_version("1.5");
    let pages_id: ObjectId = (2, 0);
    doc.max_id = 2;

    let font_regular = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    };
    let font_reg_id = doc.add_object(font_regular);

    let font_bold = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
    };
    let font_bold_id = doc.add_object(font_bold);

    let mut page_refs = Vec::new();
    let total_slides = slides.len().max(1);

    for slide in slides {
        let mut content = String::new();

        // 1. Top accent line (Entropy cobalt #3157D5)
        content.push_str("q 0.192 0.341 0.835 rg 54 500 852 4 re f Q\n");

        // 2. Title in Helvetica-Bold 22pt, slate-900 (0.06 0.09 0.16)
        let safe_title = sanitize_pdf_text(&slide.title);
        content.push_str("BT /F2 22 Tf 0.06 0.09 0.16 rg 54 460 Td\n");
        content.push_str(&format!("({}) Tj\nET\n", safe_title));

        // 3. Thin separator line under title
        content.push_str("q 0.88 0.90 0.94 rg 54 445 852 1 re f Q\n");

        // 4. Slide content paragraphs in Helvetica 14pt, slate-700
        content.push_str("BT /F1 14 Tf 22 TL 0.20 0.25 0.33 rg 54 410 Td\n");
        let mut lines_drawn = 0;
        for para in &slide.paragraphs {
            let safe_para = sanitize_pdf_text(para);
            for (idx, line) in wrap_text(&safe_para, 80).iter().enumerate() {
                if lines_drawn >= 15 {
                    break;
                }
                if idx == 0 {
                    content.push_str(&format!("(- {}) ' \n", line));
                } else {
                    content.push_str(&format!("(  {}) ' \n", line));
                }
                lines_drawn += 1;
            }
        }
        content.push_str("ET\n");

        // 5. Bottom separator line
        content.push_str("q 0.88 0.90 0.94 rg 54 52 852 1 re f Q\n");

        // 6. Footer metadata
        content.push_str("BT /F1 10 Tf 0.40 0.45 0.52 rg 54 36 Td (Entropy Presentation) Tj ET\n");
        let slide_label =
            sanitize_pdf_text(&format!("Slide {} of {}", slide.slide_number, total_slides));
        content.push_str(&format!(
            "BT /F1 10 Tf 0.40 0.45 0.52 rg 820 36 Td ({}) Tj ET\n",
            slide_label
        ));

        let content_stream = Stream::new(Dictionary::new(), content.into_bytes());
        let content_id = doc.add_object(content_stream);

        let resources = dictionary! {
            "Font" => dictionary! {
                "F1" => font_reg_id,
                "F2" => font_bold_id,
            },
        };

        // 16:9 widescreen presentation: 960 x 540 pt
        let page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 960.into(), 540.into()],
            "Contents" => content_id,
            "Resources" => resources,
        };
        let page_obj_id = doc.add_object(page_dict);
        page_refs.push(Object::Reference(page_obj_id));
    }

    if page_refs.is_empty() {
        let page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 960.into(), 540.into()],
            "Resources" => Dictionary::new(),
        };
        let page_obj_id = doc.add_object(page_dict);
        page_refs.push(Object::Reference(page_obj_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_refs,
        "Count" => total_slides as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);

    Ok(doc)
}

fn sanitize_pdf_text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' | '\r' => out.push(' '),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            '—' | '–' => out.push('-'),
            '“' | '”' => out.push('"'),
            '‘' | '’' => out.push('\''),
            '•' => out.push('*'),
            _ => out.push('?'),
        }
    }
    out
}

fn wrap_text(s: &str, max_len: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in s.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= max_len {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Render a presentation slide directly to an RGB raster image (1920x1080 Full HD).
pub fn render_slide_to_image(
    slide: &SlideData,
    total_slides: usize,
    width: u32,
    height: u32,
) -> RgbImage {
    let mut img = RgbImage::new(width, height);

    // Color tokens
    let bg_color = Rgb([248, 250, 252]); // slate-50
    let card_bg = Rgb([255, 255, 255]); // white
    let card_border = Rgb([226, 232, 240]); // slate-200
    let accent_color = Rgb([49, 87, 213]); // Entropy cobalt #3157D5
    let title_color = Rgb([15, 23, 42]); // slate-900
    let body_color = Rgb([51, 65, 85]); // slate-700
    let muted_color = Rgb([100, 116, 139]); // slate-500

    // 1. Canvas background
    draw_filled_rect(&mut img, 0, 0, width, height, bg_color);

    // 2. Central slide card
    let card_x = 80;
    let card_y = 60;
    let card_w = width.saturating_sub(160);
    let card_h = height.saturating_sub(120);

    draw_filled_rect(&mut img, card_x, card_y, card_w, card_h, card_bg);
    draw_rect(&mut img, card_x, card_y, card_w, card_h, card_border);

    // 3. Top accent bar on card
    draw_filled_rect(&mut img, card_x, card_y, card_w, 8, accent_color);

    // 4. Slide Title (scale 3 = 24x24 px per character)
    let title_x = card_x + 60;
    let title_y = card_y + 60;
    draw_text(&mut img, title_x, title_y, &slide.title, 3, title_color);

    // 5. Divider line below title
    let div_y = title_y + 40;
    draw_filled_rect(
        &mut img,
        title_x,
        div_y,
        card_w.saturating_sub(120),
        2,
        card_border,
    );

    // 6. Slide paragraphs with bullet points (scale 2 = 16x16 px per character)
    let mut cur_y = div_y + 40;
    for para in &slide.paragraphs {
        if cur_y + 40 >= card_y + card_h - 80 {
            break;
        }

        // Draw bullet point
        let bullet_x = title_x + 10;
        let bullet_y = cur_y + 8;
        draw_bullet(&mut img, bullet_x, bullet_y, 4, accent_color);

        // Draw paragraph text
        let text_x = title_x + 35;
        let wrapped = wrap_text(para, 75);
        for line in wrapped {
            if cur_y + 24 >= card_y + card_h - 80 {
                break;
            }
            draw_text(&mut img, text_x, cur_y, &line, 2, body_color);
            cur_y += 32;
        }
        cur_y += 12; // Paragraph spacing
    }

    // 7. Bottom card divider & footer
    let footer_line_y = card_y + card_h - 60;
    draw_filled_rect(
        &mut img,
        title_x,
        footer_line_y,
        card_w.saturating_sub(120),
        1,
        card_border,
    );

    let footer_y = footer_line_y + 18;
    draw_text(
        &mut img,
        title_x,
        footer_y,
        "Entropy Presentation",
        2,
        muted_color,
    );

    let slide_info = format!("Slide {} / {}", slide.slide_number, total_slides);
    let info_x = card_x + card_w.saturating_sub(60 + (slide_info.len() as u32 * 18));
    draw_text(&mut img, info_x, footer_y, &slide_info, 2, muted_color);

    img
}

fn draw_filled_rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Rgb<u8>) {
    let (max_w, max_h) = img.dimensions();
    let x_end = (x + w).min(max_w);
    let y_end = (y + h).min(max_h);
    for py in y..y_end {
        for px in x..x_end {
            img.put_pixel(px, py, color);
        }
    }
}

fn draw_rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Rgb<u8>) {
    draw_filled_rect(img, x, y, w, 1, color);
    draw_filled_rect(img, x, y + h.saturating_sub(1), w, 1, color);
    draw_filled_rect(img, x, y, 1, h, color);
    draw_filled_rect(img, x + w.saturating_sub(1), y, 1, h, color);
}

fn draw_bullet(img: &mut RgbImage, cx: u32, cy: u32, r: u32, color: Rgb<u8>) {
    let (max_w, max_h) = img.dimensions();
    let r_sq = (r * r) as i32;
    for dy in -(r as i32)..=(r as i32) {
        for dx in -(r as i32)..=(r as i32) {
            if dx * dx + dy * dy <= r_sq {
                let px = cx as i32 + dx;
                let py = cy as i32 + dy;
                if px >= 0 && px < max_w as i32 && py >= 0 && py < max_h as i32 {
                    img.put_pixel(px as u32, py as u32, color);
                }
            }
        }
    }
}

fn draw_char(img: &mut RgbImage, x: u32, y: u32, ch: char, scale: u32, color: Rgb<u8>) {
    let (max_w, max_h) = img.dimensions();
    let ascii = ch as usize;
    if !(32..=126).contains(&ascii) {
        return;
    }
    let glyph = FONT_8X8[ascii - 32];
    for (row_idx, row_byte) in glyph.iter().enumerate() {
        for col_idx in 0..8 {
            if (row_byte & (0x80 >> col_idx)) != 0 {
                let px_start = x + col_idx as u32 * scale;
                let py_start = y + row_idx as u32 * scale;
                for sy in 0..scale {
                    for sx in 0..scale {
                        let px = px_start + sx;
                        let py = py_start + sy;
                        if px < max_w && py < max_h {
                            img.put_pixel(px, py, color);
                        }
                    }
                }
            }
        }
    }
}

fn draw_text(
    img: &mut RgbImage,
    start_x: u32,
    start_y: u32,
    text: &str,
    scale: u32,
    color: Rgb<u8>,
) {
    let mut cur_x = start_x;
    for ch in text.chars() {
        if ch == '\n' {
            break;
        }
        draw_char(img, cur_x, start_y, ch, scale, color);
        cur_x += 8 * scale + scale.max(1);
    }
}

/// Slide presentation processing backend.
#[derive(Clone, Default)]
pub struct SlideBackend {
    runner: Option<Arc<ProcessRunner>>,
}

impl std::fmt::Debug for SlideBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlideBackend")
            .field("has_runner", &self.runner.is_some())
            .finish()
    }
}

impl SlideBackend {
    pub fn new() -> Self {
        Self { runner: None }
    }

    pub fn new_with_runner(runner: Arc<ProcessRunner>) -> Self {
        Self {
            runner: Some(runner),
        }
    }
}

#[async_trait::async_trait]
impl Backend for SlideBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        if request.inputs.is_empty() {
            return false;
        }
        if !request.inputs.iter().all(|p| is_slide_path(p)) {
            return false;
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => matches!(
                opts.format,
                ConvertFormat::Pdf | ConvertFormat::Jpeg | ConvertFormat::Png
            ),
            (OperationId::Inspect, OperationOptions::Inspect) => true,
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();

        let validation_errs = validate_request(&request);
        if !validation_errs.is_empty() {
            return JobResult {
                id: request.id,
                status: JobStatus::Failed,
                outputs: Vec::new(),
                errors: validation_errs
                    .into_iter()
                    .map(|e| JobError::InvalidRequest {
                        message: e.to_string(),
                    })
                    .collect(),
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        }

        let mut outputs = Vec::new();
        let mut errors = Vec::new();

        let OperationOptions::Convert(opts) = &request.options else {
            return JobResult {
                id: request.id,
                status: JobStatus::Completed,
                outputs,
                errors,
                duration_ms: started_at.elapsed().as_millis() as u64,
                size_delta: None,
            };
        };

        let target_ext = match opts.format {
            ConvertFormat::Pdf => "pdf",
            ConvertFormat::Jpeg => "jpg",
            ConvertFormat::Png => "png",
            _ => "bin",
        };

        for input in &request.inputs {
            if context.is_cancelled() {
                return JobResult {
                    id: request.id,
                    status: JobStatus::Cancelled,
                    outputs,
                    errors: vec![JobError::Cancelled],
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    size_delta: None,
                };
            }

            let slides = match extract_slides_from_file(input) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let dest = match resolve_dest_path(input, &request.output, target_ext) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let parent_dir = dest.parent().unwrap_or(Path::new("."));
            let base_stem = dest
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("presentation");

            if opts.format == ConvertFormat::Pdf {
                let mut tx = match create_output_transaction(&dest, input, request.output.collision)
                {
                    Ok(t) => t,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let mut pdf_doc = match slides_to_pdf(&slides) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                if let Err(e) = pdf_doc.save(tx.staging_path()) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed saving presentation PDF: {e}"),
                    });
                    continue;
                }

                match tx.commit(&NonEmptyValidator) {
                    Ok(pub_path) => outputs.push(pub_path),
                    Err(e) => errors.push(e.into()),
                }
            } else {
                // Check if runner with Ghostscript is available for 300 DPI rendering
                let has_gs = self
                    .runner
                    .as_ref()
                    .map(|r| r.bundle().path(EngineKind::Ghostscript).is_ok())
                    .unwrap_or(false);

                if has_gs {
                    let runner = self.runner.as_ref().unwrap();
                    let stage_dir = match tempfile::Builder::new()
                        .prefix(".entropy-slides-render-")
                        .tempdir_in(parent_dir)
                    {
                        Ok(d) => d,
                        Err(e) => {
                            errors.push(JobError::EngineFailed {
                                message: format!("failed creating staging directory: {e}"),
                            });
                            continue;
                        }
                    };

                    let temp_pdf_path = stage_dir.path().join("slides_temp.pdf");
                    if let Ok(mut pdf_doc) = slides_to_pdf(&slides) {
                        let _ = pdf_doc.save(&temp_pdf_path);
                    }

                    let gs_device = match opts.format {
                        ConvertFormat::Jpeg => "jpeg",
                        _ => "png16m",
                    };
                    let pattern = stage_dir.path().join(format!("page-%03d.{target_ext}"));
                    let out_arg = format!("-sOutputFile={}", pattern.display());
                    let spec = ProcessSpec::new(
                        EngineKind::Ghostscript,
                        vec![
                            std::ffi::OsString::from(format!("-sDEVICE={gs_device}")),
                            std::ffi::OsString::from("-r300"),
                            std::ffi::OsString::from("-dNOPAUSE"),
                            std::ffi::OsString::from("-dQUIET"),
                            std::ffi::OsString::from("-dBATCH"),
                            std::ffi::OsString::from(out_arg),
                            temp_pdf_path.as_os_str().to_os_string(),
                        ],
                    );

                    let rendered_via_gs =
                        match runner.run(spec, context.cancellation.clone(), None).await {
                            Ok(out) => out.success(),
                            Err(_) => false,
                        };

                    if rendered_via_gs {
                        let mut rendered_pages: Vec<PathBuf> = match fs::read_dir(stage_dir.path())
                        {
                            Ok(entries) => entries
                                .filter_map(|e| e.ok().map(|e| e.path()))
                                .filter(|p| {
                                    p.is_file()
                                        && p.extension()
                                            .and_then(|e| e.to_str())
                                            .is_some_and(|e| e == target_ext)
                                })
                                .collect(),
                            Err(_) => Vec::new(),
                        };
                        rendered_pages.sort();

                        if !rendered_pages.is_empty() {
                            if rendered_pages.len() == 1 {
                                let mut tx = match create_output_transaction(
                                    &dest,
                                    input,
                                    request.output.collision,
                                ) {
                                    Ok(t) => t,
                                    Err(e) => {
                                        errors.push(e);
                                        continue;
                                    }
                                };
                                let _ = fs::copy(&rendered_pages[0], tx.staging_path());
                                match tx.commit(&NonEmptyValidator) {
                                    Ok(pub_path) => outputs.push(pub_path),
                                    Err(e) => errors.push(e.into()),
                                }
                            } else {
                                for (p_idx, page_file) in rendered_pages.iter().enumerate() {
                                    let page_dest = parent_dir.join(format!(
                                        "{}_slide_{}.{}",
                                        base_stem,
                                        p_idx + 1,
                                        target_ext
                                    ));
                                    let mut tx = match create_output_transaction(
                                        &page_dest,
                                        input,
                                        request.output.collision,
                                    ) {
                                        Ok(t) => t,
                                        Err(e) => {
                                            errors.push(e);
                                            continue;
                                        }
                                    };
                                    let _ = fs::copy(page_file, tx.staging_path());
                                    match tx.commit(&NonEmptyValidator) {
                                        Ok(pub_path) => outputs.push(pub_path),
                                        Err(e) => errors.push(e.into()),
                                    }
                                }
                            }
                            continue;
                        }
                    }
                }

                // Pure Rust raster image rendering
                let img_format = match opts.format {
                    ConvertFormat::Jpeg => ImageFormat::Jpeg,
                    _ => ImageFormat::Png,
                };
                let total = slides.len();

                if total <= 1 {
                    let mut tx =
                        match create_output_transaction(&dest, input, request.output.collision) {
                            Ok(t) => t,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        };

                    let dummy = SlideData {
                        slide_number: 1,
                        title: "Slide 1".to_string(),
                        paragraphs: Vec::new(),
                    };
                    let slide_ref = slides.first().unwrap_or(&dummy);
                    let img = render_slide_to_image(slide_ref, total.max(1), 1920, 1080);
                    if let Err(e) =
                        DynamicImage::ImageRgb8(img).save_with_format(tx.staging_path(), img_format)
                    {
                        errors.push(JobError::EngineFailed {
                            message: format!("failed encoding slide image: {e}"),
                        });
                        continue;
                    }

                    match tx.commit(&NonEmptyValidator) {
                        Ok(pub_path) => outputs.push(pub_path),
                        Err(e) => errors.push(e.into()),
                    }
                } else {
                    for (idx, slide) in slides.iter().enumerate() {
                        let page_dest = parent_dir.join(format!(
                            "{}_slide_{}.{}",
                            base_stem,
                            idx + 1,
                            target_ext
                        ));
                        let mut tx = match create_output_transaction(
                            &page_dest,
                            input,
                            request.output.collision,
                        ) {
                            Ok(t) => t,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        };

                        let img = render_slide_to_image(slide, total, 1920, 1080);
                        if let Err(e) = DynamicImage::ImageRgb8(img)
                            .save_with_format(tx.staging_path(), img_format)
                        {
                            errors.push(JobError::EngineFailed {
                                message: format!("failed encoding slide image: {e}"),
                            });
                            continue;
                        }

                        match tx.commit(&NonEmptyValidator) {
                            Ok(pub_path) => outputs.push(pub_path),
                            Err(e) => errors.push(e.into()),
                        }
                    }
                }
            }
        }

        let status = if !errors.is_empty() && outputs.is_empty() {
            JobStatus::Failed
        } else {
            JobStatus::Completed
        };

        JobResult {
            id: request.id,
            status,
            outputs,
            errors,
            duration_ms: started_at.elapsed().as_millis() as u64,
            size_delta: None,
        }
    }
}

fn resolve_dest_path(
    input: &Path,
    output_spec: &OutputSpec,
    ext: &str,
) -> Result<PathBuf, JobError> {
    let parent = match &output_spec.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!("input has no parent: {}", input.display()),
            })?
            .to_path_buf(),
        OutputLocation::Directory(dir) => dir.clone(),
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("presentation");
    let file_name = format!(
        "{}{}{}.{}",
        output_spec.naming.prefix, stem, output_spec.naming.suffix, ext
    );
    Ok(parent.join(file_name))
}

fn create_output_transaction(
    dest: &Path,
    source: &Path,
    policy: CollisionPolicy,
) -> Result<OutputTransaction, JobError> {
    let same = paths_same(dest, source);
    if same && policy == CollisionPolicy::AutoRename {
        OutputTransaction::new(dest, CollisionPolicy::AutoRename).map_err(JobError::from)
    } else {
        OutputTransaction::new_with_source(dest, source, policy).map_err(JobError::from)
    }
}

fn paths_same(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::jobs::{ConvertOptions, JobId, JobProgress, OutputNaming};
    use std::io::Write;
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;
    use zip::write::{SimpleFileOptions, ZipWriter};

    fn make_test_pptx(slides_content: &[(&str, &[&str])]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut zip = ZipWriter::new(cursor);
        let opt = SimpleFileOptions::default();

        let count = slides_content.len().max(1);

        // [Content_Types].xml
        let mut types = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
"#,
        );
        for i in 1..=count {
            types.push_str(&format!(
                "  <Override PartName=\"/ppt/slides/slide{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>\n"
            ));
        }
        types.push_str("</Types>");
        zip.start_file("[Content_Types].xml", opt).unwrap();
        zip.write_all(types.as_bytes()).unwrap();

        // _rels/.rels
        zip.start_file("_rels/.rels", opt).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#,
        )
        .unwrap();

        // ppt/presentation.xml
        zip.start_file("ppt/presentation.xml", opt).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"/>"#,
        )
        .unwrap();

        // ppt/_rels/presentation.xml.rels
        let mut pres_rels = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
        );
        for i in 1..=count {
            pres_rels.push_str(&format!(
                "  <Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{i}.xml\"/>\n"
            ));
        }
        pres_rels.push_str("</Relationships>");
        zip.start_file("ppt/_rels/presentation.xml.rels", opt)
            .unwrap();
        zip.write_all(pres_rels.as_bytes()).unwrap();

        // Slides
        for (idx, (title, paras)) in slides_content.iter().enumerate() {
            let slide_idx = idx + 1;
            let mut slide_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>
        <p:txBody><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:txBody>
      </p:sp>
      <p:sp>
        <p:nvSpPr><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr>
        <p:txBody>
"#
            );
            for p in *paras {
                slide_xml.push_str(&format!("          <a:p><a:r><a:t>{p}</a:t></a:r></a:p>\n"));
            }
            slide_xml.push_str(
                "        </p:txBody>\n      </p:sp>\n    </p:spTree>\n  </p:cSld>\n</p:sld>",
            );

            zip.start_file(format!("ppt/slides/slide{slide_idx}.xml"), opt)
                .unwrap();
            zip.write_all(slide_xml.as_bytes()).unwrap();
        }

        zip.finish().unwrap().into_inner()
    }

    fn make_test_ppt(title: &str, bullets: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        // OLE2 magic bytes
        bytes.extend_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        // Padding to 512 bytes
        bytes.resize(512, 0);

        // SlideContainer record (recType = 0x03E8 = 1000)
        let slide_rec_header = [0x0F, 0x00, 0xE8, 0x03, 0x00, 0x00, 0x00, 0x00];
        bytes.extend_from_slice(&slide_rec_header);

        // Title as TextBytesAtom (recType = 0x0FA8 = 4008)
        let title_bytes = title.as_bytes();
        let title_len = title_bytes.len() as u32;
        bytes.extend_from_slice(&[0x00, 0x00, 0xA8, 0x0F]);
        bytes.extend_from_slice(&title_len.to_le_bytes());
        bytes.extend_from_slice(title_bytes);

        // Bullets
        for b in bullets {
            let b_bytes = b.as_bytes();
            let b_len = b_bytes.len() as u32;
            bytes.extend_from_slice(&[0x00, 0x00, 0xA8, 0x0F]);
            bytes.extend_from_slice(&b_len.to_le_bytes());
            bytes.extend_from_slice(b_bytes);
        }

        bytes
    }

    fn make_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
        let (tx, rx) = tokio::sync::mpsc::channel(100);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    #[test]
    fn test_is_slide_path_check() {
        assert!(is_slide_path(Path::new("deck.pptx")));
        assert!(is_slide_path(Path::new("slides.ppt")));
        assert!(is_slide_path(Path::new("slides.ppsx")));
        assert!(!is_slide_path(Path::new("document.docx")));
        assert!(!is_slide_path(Path::new("photo.png")));
        assert!(!is_slide_path(Path::new("clip.mp4")));
    }

    #[test]
    fn test_extract_slides_from_pptx_data() {
        let pptx_bytes = make_test_pptx(&[
            ("Intro Slide", &["Point 1", "Point 2"]),
            ("Details Slide", &["Deep dive"]),
        ]);

        let slides = extract_slides_from_pptx(&pptx_bytes).unwrap();
        assert_eq!(slides.len(), 2);
        assert_eq!(slides[0].title, "Intro Slide");
        assert_eq!(slides[0].paragraphs, vec!["Point 1", "Point 2"]);
        assert_eq!(slides[1].title, "Details Slide");
        assert_eq!(slides[1].paragraphs, vec!["Deep dive"]);
    }

    #[test]
    fn test_extract_slides_from_ppt_data() {
        let ppt_bytes = make_test_ppt("Legacy PPT Title", &["Bullet A", "Bullet B"]);
        let slides = extract_slides_from_ppt(&ppt_bytes).unwrap();
        assert_eq!(slides.len(), 1);
        assert_eq!(slides[0].title, "Legacy PPT Title");
        assert_eq!(slides[0].paragraphs, vec!["Bullet A", "Bullet B"]);
    }

    #[test]
    fn test_slides_to_pdf_generation() {
        let slides = vec![SlideData {
            slide_number: 1,
            title: "Financial Overview".to_string(),
            paragraphs: vec![
                "Revenue increased by 24% year-over-year.".to_string(),
                "Operational expenses remained bounded.".to_string(),
            ],
        }];

        let mut doc = slides_to_pdf(&slides).unwrap();
        let mut buffer = Vec::new();
        doc.save_to(&mut buffer).unwrap();
        assert!(!buffer.is_empty());

        // Validate with independent lopdf reload
        let loaded = lopdf::Document::load_mem(&buffer).unwrap();
        let pages = loaded.get_pages();
        assert_eq!(pages.len(), 1);
    }

    #[test]
    fn test_render_slide_to_image_pure_rust() {
        let slide = SlideData {
            slide_number: 1,
            title: "Quarterly Review".to_string(),
            paragraphs: vec!["Goal achievement: 98%".to_string()],
        };

        let img = render_slide_to_image(&slide, 1, 1920, 1080);
        assert_eq!(img.width(), 1920);
        assert_eq!(img.height(), 1080);

        let mut png_buf = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut png_buf), ImageFormat::Png)
            .unwrap();
        assert!(!png_buf.is_empty());

        // Independent validation with image decode
        let decoded = image::load_from_memory(&png_buf).unwrap();
        assert_eq!(decoded.width(), 1920);
        assert_eq!(decoded.height(), 1080);
    }

    #[tokio::test]
    async fn test_convert_pptx_to_pdf_jpg_png() {
        let dir = tempdir().unwrap();
        let pptx_path = dir.path().join("presentation.pptx");
        let pptx_bytes =
            make_test_pptx(&[("Product Strategy", &["Local processing", "Zero telemetry"])]);
        fs::write(&pptx_path, &pptx_bytes).unwrap();
        let src_hash_before = blake3::hash(&pptx_bytes);
        let backend = SlideBackend::new();

        for (fmt, ext) in [
            (ConvertFormat::Pdf, "pdf"),
            (ConvertFormat::Jpeg, "jpg"),
            (ConvertFormat::Png, "png"),
        ] {
            let (ctx, _rx) = make_context();
            let out_dir = dir.path().join(format!("out_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![pptx_path.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed, "failed for {ext}");
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            let content = fs::read(out_file).unwrap();
            assert!(!content.is_empty());

            if fmt == ConvertFormat::Pdf {
                let doc = lopdf::Document::load_mem(&content).unwrap();
                assert_eq!(doc.get_pages().len(), 1);
            } else {
                let img = image::load_from_memory(&content).unwrap();
                assert!(img.width() >= 960);
                assert!(img.height() >= 540);
            }
            assert_eq!(
                blake3::hash(&fs::read(&pptx_path).unwrap()),
                src_hash_before,
                "source hash changed"
            );
        }
    }

    #[tokio::test]
    async fn test_convert_ppt_to_pdf_jpg_png() {
        let dir = tempdir().unwrap();
        let ppt_path = dir.path().join("legacy.ppt");
        let ppt_bytes = make_test_ppt("Legacy Slides", &["Old format support"]);
        fs::write(&ppt_path, &ppt_bytes).unwrap();
        let src_hash_before = blake3::hash(&ppt_bytes);
        let backend = SlideBackend::new();

        for (fmt, ext) in [
            (ConvertFormat::Pdf, "pdf"),
            (ConvertFormat::Jpeg, "jpg"),
            (ConvertFormat::Png, "png"),
        ] {
            let (ctx, _rx) = make_context();
            let out_dir = dir.path().join(format!("out_ppt_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![ppt_path.clone()],
                output: OutputSpec {
                    location: OutputLocation::Directory(out_dir),
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Convert(ConvertOptions {
                    format: fmt,
                    quality: None,
                }),
            };

            assert!(backend.supports(&req));
            let res = backend.execute(req, ctx).await;
            assert_eq!(res.status, JobStatus::Completed, "failed for {ext}");
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));
            let content = fs::read(out_file).unwrap();
            assert!(!content.is_empty());
            if fmt == ConvertFormat::Pdf {
                let doc = lopdf::Document::load_mem(&content).unwrap();
                assert_eq!(doc.get_pages().len(), 1);
            } else {
                let img = image::load_from_memory(&content).unwrap();
                assert!(img.width() >= 960);
                assert!(img.height() >= 540);
            }
            assert_eq!(
                blake3::hash(&fs::read(&ppt_path).unwrap()),
                src_hash_before,
                "source hash changed"
            );
        }
    }

    #[tokio::test]
    async fn test_multi_slide_pptx_to_images() {
        let dir = tempdir().unwrap();
        let pptx_path = dir.path().join("multi.pptx");
        let pptx_bytes = make_test_pptx(&[
            ("Slide 1", &["First"]),
            ("Slide 2", &["Second"]),
            ("Slide 3", &["Third"]),
        ]);
        fs::write(&pptx_path, pptx_bytes).unwrap();

        let backend = SlideBackend::new();
        let (ctx, _rx) = make_context();
        let out_dir = dir.path().join("out_multi_png");
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![pptx_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Png,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 3);
        for (i, p) in res.outputs.iter().enumerate() {
            assert!(p.exists());
            assert!(
                p.to_string_lossy()
                    .contains(&format!("multi_slide_{}", i + 1))
            );
            let img = image::open(p).unwrap();
            assert_eq!(img.width(), 1920);
            assert_eq!(img.height(), 1080);
        }
    }
    #[tokio::test]
    async fn test_roundtrip_pdf_to_pptx_to_pdf_and_images() {
        let dir = tempdir().unwrap();
        // Export PPTX from PDF page texts
        let pages = vec![
            "Slide 1: Executive Summary\nEntropy runs fully local.".to_string(),
            "Slide 2: Architecture\nZero shell calls, private bundle.".to_string(),
        ];
        let pptx_bytes = crate::document_export::export_pdf_to_pptx(&pages).unwrap();
        let pptx_path = dir.path().join("from_pdf.pptx");
        fs::write(&pptx_path, pptx_bytes).unwrap();

        let backend = SlideBackend::new();

        // Convert generated PPTX to PDF
        let (ctx, _rx) = make_context();
        let out_dir = dir.path().join("out_roundtrip");
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![pptx_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir.clone()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let out_pdf = &res.outputs[0];
        assert!(out_pdf.exists());

        let pdf_data = fs::read(out_pdf).unwrap();
        let doc = lopdf::Document::load_mem(&pdf_data).unwrap();
        assert_eq!(doc.get_pages().len(), 2);
    }

    #[tokio::test]
    async fn test_collision_policy_auto_rename() {
        let dir = tempdir().unwrap();
        let pptx_path = dir.path().join("deck.pptx");
        let pptx_bytes = make_test_pptx(&[("Intro", &["Text"])]);
        fs::write(&pptx_path, pptx_bytes).unwrap();

        let out_dir = dir.path().join("out_collision");
        fs::create_dir_all(&out_dir).unwrap();
        let existing = out_dir.join("deck.pdf");
        fs::write(&existing, b"EXISTING").unwrap();

        let backend = SlideBackend::new();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![pptx_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let out_path = &res.outputs[0];
        assert_ne!(out_path, &existing);
        assert!(out_path.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"EXISTING");
    }

    #[tokio::test]
    async fn test_cancellation_stops_execution() {
        let dir = tempdir().unwrap();
        let pptx_path = dir.path().join("cancelled.pptx");
        let pptx_bytes = make_test_pptx(&[("Title", &["Body"])]);
        fs::write(&pptx_path, pptx_bytes).unwrap();

        let backend = SlideBackend::new();
        let (tx, _rx) = tokio::sync::mpsc::channel(100);
        let cancel_token = tokio_util::sync::CancellationToken::new();
        cancel_token.cancel(); // Pre-cancelled
        let ctx = JobContext::new(cancel_token, tx);

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![pptx_path],
            output: OutputSpec {
                location: OutputLocation::Directory(dir.path().to_path_buf()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Cancelled);
        assert!(res.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_malformed_input_handled_gracefully() {
        let dir = tempdir().unwrap();
        let bad_path = dir.path().join("broken.pptx");
        fs::write(&bad_path, b"NOT_A_VALID_ZIP_ARCHIVE").unwrap();

        let backend = SlideBackend::new();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![bad_path],
            output: OutputSpec {
                location: OutputLocation::Directory(dir.path().to_path_buf()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Pdf,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
        assert!(!res.errors.is_empty());
    }

    #[tokio::test]
    async fn test_inspect_operation_completes() {
        let dir = tempdir().unwrap();
        let pptx_path = dir.path().join("inspect_me.pptx");
        let pptx_bytes = make_test_pptx(&[("Title", &["Body"])]);
        fs::write(&pptx_path, pptx_bytes).unwrap();

        let backend = SlideBackend::new();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![pptx_path],
            output: OutputSpec {
                location: OutputLocation::SameDirectory,
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Inspect,
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
    }
}
