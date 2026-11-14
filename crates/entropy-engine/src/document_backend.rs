// SPDX-License-Identifier: AGPL-3.0-or-later
//! Document processing backend for converting between document formats.
//!
//! Supports DOCX, PAGES, Markdown, TXT, EPUB, HTML, RTF, RTFD, and text clippings.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::scheduler::{Backend, JobContext};
use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobProgress, JobRequest, JobResult, JobStatus,
    OperationOptions, OutputLocation, OutputSpec, validate_request,
};
use krilla::geom::Point;
use krilla::page::PageSettings;
use krilla::text::{Font, GlyphId, KrillaGlyph};
use lopdf::Document;
use rustybuzz::{Direction, Face, UnicodeBuffer};
use std::ops::Range;
use std::sync::LazyLock;
use unicode_bidi::{BidiInfo, ParagraphInfo};
use unicode_linebreak::linebreaks;
use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;

/// Check whether a path represents a supported document format.
pub fn is_document_path(path: &Path) -> bool {
    if path.is_dir() {
        return path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rtfd"));
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "docx"
                | "pages"
                | "md"
                | "markdown"
                | "txt"
                | "epub"
                | "html"
                | "htm"
                | "rtf"
                | "textclipping"
                | "clipping"
        ) {
            return true;
        }
    }
    if path.exists()
        && let Ok(det) = detect_file(path)
    {
        return det.kind == FileKind::Document;
    }
    false
}

const NOTO_SANS_TTF: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");
const NOTO_ARABIC_TTF: &[u8] = include_bytes!("../assets/fonts/NotoSansArabic-Regular.ttf");
const NOTO_CJK_OTF: &[u8] = include_bytes!("../assets/fonts/NotoSansCJK-Regular.otf");

static LATIN_FONT: LazyLock<Result<Font, String>> = LazyLock::new(|| {
    Font::new(NOTO_SANS_TTF.to_vec().into(), 0).ok_or_else(|| "failed loading Latin font".into())
});

static ARABIC_FONT: LazyLock<Result<Font, String>> = LazyLock::new(|| {
    Font::new(NOTO_ARABIC_TTF.to_vec().into(), 0).ok_or_else(|| "failed loading Arabic font".into())
});

static CJK_FONT: LazyLock<Result<Font, String>> = LazyLock::new(|| {
    Font::new(NOTO_CJK_OTF.to_vec().into(), 0).ok_or_else(|| "failed loading CJK font".into())
});

static LATIN_FACE: LazyLock<Result<Face<'static>, String>> = LazyLock::new(|| {
    Face::from_slice(NOTO_SANS_TTF, 0).ok_or_else(|| "failed loading Latin face".into())
});

static ARABIC_FACE: LazyLock<Result<Face<'static>, String>> = LazyLock::new(|| {
    Face::from_slice(NOTO_ARABIC_TTF, 0).ok_or_else(|| "failed loading Arabic face".into())
});

static CJK_FACE: LazyLock<Result<Face<'static>, String>> = LazyLock::new(|| {
    Face::from_slice(NOTO_CJK_OTF, 0).ok_or_else(|| "failed loading CJK face".into())
});

const MAX_LAYOUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_LAYOUT_PAGES: usize = 10_000;
const MAX_GRAPHEME_BYTES: usize = 8192;
const LAYOUT_WINDOW_GRAPHEMES: usize = 256;

struct PdfFonts<'a> {
    fonts: [Font; 3],
    faces: [&'a Face<'static>; 3],
}

struct ShapedTextRun {
    range: Range<usize>,
    font: usize,
    glyphs: Vec<KrillaGlyph>,
    x: f32,
    width: f32,
}

fn layout_error(message: &str) -> JobError {
    JobError::ValidationFailed {
        message: message.into(),
    }
}

fn strong_script(text: &str) -> Option<Script> {
    text.chars()
        .map(|c| c.script())
        .find(|script| !matches!(script, Script::Common | Script::Inherited | Script::Unknown))
}

impl PdfFonts<'_> {
    fn font_for(&self, text: &str, script: Script, inherited: usize) -> Result<usize, JobError> {
        let preferred = match script {
            Script::Arabic => 1,
            Script::Han
            | Script::Hiragana
            | Script::Katakana
            | Script::Hangul
            | Script::Bopomofo => 2,
            Script::Common | Script::Inherited | Script::Unknown => inherited,
            _ => 0,
        };
        for index in [preferred, 0, 1, 2] {
            if text.chars().all(|c| {
                c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                        | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{fe00}'..='\u{fe0f}')
                    || self.faces[index].glyph_index(c).is_some()
            }) {
                return Ok(index);
            }
        }
        Err(layout_error(
            "text contains a grapheme unsupported by the bundled PDF fonts",
        ))
    }

    /// Shape exactly the runs that will be drawn. Only the bounded line slice is
    /// cloned: BidiInfo::visual_runs otherwise clones the entire paragraph on
    /// every wrapping probe, making long paragraphs quadratic.
    fn shape_line(
        &self,
        bidi: &BidiInfo<'_>,
        paragraph: &ParagraphInfo,
        range: Range<usize>,
        size: f32,
    ) -> Result<Vec<ShapedTextRun>, JobError> {
        let text = &bidi.text[range.clone()];
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let local_paragraph = ParagraphInfo {
            range: 0..text.len(),
            level: paragraph.level,
        };
        let local = BidiInfo {
            text,
            original_classes: bidi.original_classes[range.clone()].to_vec(),
            levels: bidi.levels[range.clone()].to_vec(),
            paragraphs: vec![local_paragraph.clone()],
        };
        let (levels, visual_runs) = local.visual_runs(&local_paragraph, 0..text.len());
        let mut shaped = Vec::new();
        let mut x = 0.0;
        for run in visual_runs {
            let rtl = levels[run.start].is_rtl();
            let run_text = &text[run.clone()];
            let mut script = strong_script(run_text).unwrap_or(Script::Common);
            let mut inherited = match script {
                Script::Arabic => 1,
                Script::Han
                | Script::Hiragana
                | Script::Katakana
                | Script::Hangul
                | Script::Bopomofo => 2,
                _ => 0,
            };
            // Split only on font changes: krilla emits one text object per
            // draw, and extractors (lopdf) break lines at every ET. Scripts
            // sharing a font (Latin/Greek/Cyrillic, Han/Kana) shape together
            // with the default shaper.
            let mut items: Vec<(Range<usize>, usize)> = Vec::new();
            for (offset, grapheme) in run_text.grapheme_indices(true) {
                if let Some(strong) = strong_script(grapheme) {
                    script = strong;
                }
                let font = self.font_for(grapheme, script, inherited)?;
                inherited = font;
                let start = run.start + offset;
                let end = start + grapheme.len();
                if let Some((previous, previous_font)) = items.last_mut()
                    && *previous_font == font
                {
                    previous.end = end;
                } else {
                    items.push((start..end, font));
                }
            }
            // UAX #9 orders bidi runs, not fallback-font/script subruns inside
            // them. RTL subruns must also be traversed in visual order.
            if rtl {
                items.reverse();
            }
            for (item, font) in items {
                let item_text = &text[item.clone()];
                let face = self.faces[font];
                let mut buffer = UnicodeBuffer::new();
                buffer.push_str(item_text);
                buffer.guess_segment_properties();
                buffer.set_direction(if rtl {
                    Direction::RightToLeft
                } else {
                    Direction::LeftToRight
                });
                let output = rustybuzz::shape(face, &[], buffer);
                let infos = output.glyph_infos();
                let positions = output.glyph_positions();
                let units = face.units_per_em() as f32;
                let mut glyphs = Vec::with_capacity(infos.len());
                let mut groups = Vec::new();
                let mut start = 0;
                let mut pen = 0.0;
                while start < infos.len() {
                    let cluster = infos[start].cluster as usize;
                    let mut end = start + 1;
                    while end < infos.len() && infos[end].cluster == infos[start].cluster {
                        end += 1;
                    }
                    let text_end = if rtl {
                        start.checked_sub(1).map(|i| infos[i].cluster as usize)
                    } else {
                        infos.get(end).map(|info| info.cluster as usize)
                    }
                    .unwrap_or(item_text.len());
                    let group_start = glyphs.len();
                    for index in start..end {
                        let position = positions[index];
                        glyphs.push(KrillaGlyph::new(
                            GlyphId::new(infos[index].glyph_id),
                            position.x_advance as f32 / units,
                            position.x_offset as f32 / units,
                            position.y_offset as f32 / units,
                            position.y_advance as f32 / units,
                            cluster..text_end,
                            None,
                        ));
                    }
                    groups.push((group_start..glyphs.len(), pen));
                    pen += positions[start..end]
                        .iter()
                        .map(|position| position.x_advance as f32 / units)
                        .sum::<f32>();
                    start = end;
                }
                if rtl {
                    // Serialize clusters in logical reading order while keeping
                    // their shaped visual positions. PDF TJ positioning supports
                    // these offsets directly; readers need not implement the
                    // optional ReversedChars marked-content convention.
                    let mut logical = Vec::with_capacity(glyphs.len());
                    let mut logical_pen = 0.0;
                    for (group, visual_pen) in groups.into_iter().rev() {
                        let shift = visual_pen - logical_pen;
                        for mut glyph in glyphs[group].iter().cloned() {
                            glyph.x_offset += shift;
                            logical_pen += glyph.x_advance;
                            logical.push(glyph);
                        }
                    }
                    glyphs = logical;
                }
                let width = pen * size;
                shaped.push(ShapedTextRun {
                    range: range.start + item.start..range.start + item.end,
                    font,
                    glyphs,
                    x,
                    width,
                });
                x += width;
            }
        }
        Ok(shaped)
    }
}

/// Render locally with bundled Noto fonts, shaped glyphs, Unicode maps and
/// grapheme-safe measured wrapping. Each source page starts a physical page,
/// including blank pages; overflow adds pages without merging source pages.
pub fn text_pages_to_pdf(pages: &[String]) -> Result<Document, JobError> {
    let total_bytes = pages
        .iter()
        .try_fold(0usize, |total, page| total.checked_add(page.len()));
    if pages.len() > MAX_LAYOUT_PAGES || total_bytes.is_none_or(|bytes| bytes > MAX_LAYOUT_BYTES) {
        return Err(layout_error("text exceeds PDF layout bounds"));
    }
    let font_result = |font: &Result<Font, String>| {
        font.as_ref()
            .cloned()
            .map_err(|message| JobError::EngineFailed {
                message: message.clone(),
            })
    };
    let face_result = |face: &'static Result<Face<'static>, String>| {
        face.as_ref().map_err(|message| JobError::EngineFailed {
            message: message.clone(),
        })
    };
    let fonts = PdfFonts {
        fonts: [
            font_result(&LATIN_FONT)?,
            font_result(&ARABIC_FONT)?,
            font_result(&CJK_FONT)?,
        ],
        faces: [
            face_result(&LATIN_FACE)?,
            face_result(&ARABIC_FACE)?,
            face_result(&CJK_FACE)?,
        ],
    };
    if fonts.faces.iter().any(|face| face.units_per_em() == 0) {
        return Err(layout_error("bundled font has invalid metrics"));
    }
    let page_width = 595.28f32;
    let page_height = 841.89f32;
    let margin = 72.0f32;
    let content_width = page_width - margin * 2.0;
    let font_size = 11.0f32;
    let leading = fonts
        .faces
        .iter()
        .map(|face| {
            let height = i32::from(face.ascender()) - i32::from(face.descender())
                + i32::from(face.line_gap());
            height as f32 * font_size / face.units_per_em() as f32
        })
        .fold(font_size * 1.4, f32::max)
        .ceil()
        + 2.0;
    let page_settings = PageSettings::from_wh(page_width, page_height)
        .ok_or_else(|| layout_error("invalid PDF page dimensions"))?;
    let mut document = krilla::Document::new();
    let mut page = document.start_page_with(page_settings.clone());
    let mut surface = page.surface();
    let mut current_y = margin;
    let mut physical_pages = 1;
    for (source_index, source) in pages.iter().enumerate() {
        if source_index > 0 {
            physical_pages += 1;
            if physical_pages > MAX_LAYOUT_PAGES {
                return Err(layout_error("text exceeds PDF page bounds"));
            }
            surface.finish();
            page.finish();
            page = document.start_page_with(page_settings.clone());
            surface = page.surface();
            current_y = margin;
        }
        if source.is_empty() || source == "\u{0c}" {
            continue;
        }
        for raw_line in source.split('\n') {
            let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let bidi = BidiInfo::new(raw_line, None);
            // Empty input still consumes a line. Explicit bidi paragraphs are
            // laid out separately, preserving their resolved paragraph level.
            let empty = ParagraphInfo {
                range: 0..0,
                level: unicode_bidi::Level::ltr(),
            };
            let paragraphs = if bidi.paragraphs.is_empty() {
                std::slice::from_ref(&empty)
            } else {
                &bidi.paragraphs
            };
            for paragraph in paragraphs {
                let text = &raw_line[paragraph.range.clone()];
                let mut boundaries = Vec::new();
                for (offset, grapheme) in text.grapheme_indices(true) {
                    if grapheme.len() > MAX_GRAPHEME_BYTES {
                        return Err(layout_error("text grapheme exceeds PDF layout bounds"));
                    }
                    boundaries.push(paragraph.range.start + offset + grapheme.len());
                }
                let breaks: Vec<usize> = linebreaks(text)
                    .map(|(offset, _)| paragraph.range.start + offset)
                    .collect();
                let mut first = 0;
                let mut start = paragraph.range.start;
                loop {
                    let mut shaped = Vec::new();
                    let mut end = start;
                    if first < boundaries.len() {
                        let window_end = (first + LAYOUT_WINDOW_GRAPHEMES).min(boundaries.len());
                        let mut low = first;
                        let mut high = window_end;
                        while low < high {
                            let middle = low + (high - low) / 2;
                            let candidate = fonts.shape_line(
                                &bidi,
                                paragraph,
                                start..boundaries[middle],
                                font_size,
                            )?;
                            let width: f32 = candidate.iter().map(|run| run.width).sum();
                            if width <= content_width {
                                end = boundaries[middle];
                                shaped = candidate;
                                low = middle + 1;
                            } else {
                                high = middle;
                            }
                        }
                        if end == start {
                            return Err(layout_error(
                                "a text grapheme is wider than the PDF content area",
                            ));
                        }
                        // Do not treat the end of a probe window as a mandatory
                        // break. Unicode linebreaks were computed once for the
                        // complete paragraph, not repeatedly for each suffix.
                        if let Some(&word_end) =
                            breaks[..breaks.partition_point(|offset| *offset <= end)].last()
                            && word_end > start
                            && boundaries.binary_search(&word_end).is_ok()
                            && word_end != end
                        {
                            end = word_end;
                            shaped = fonts.shape_line(&bidi, paragraph, start..end, font_size)?;
                        }
                    }
                    if current_y + leading > page_height - margin {
                        physical_pages += 1;
                        if physical_pages > MAX_LAYOUT_PAGES {
                            return Err(layout_error("text exceeds PDF page bounds"));
                        }
                        surface.finish();
                        page.finish();
                        page = document.start_page_with(page_settings.clone());
                        surface = page.surface();
                        current_y = margin;
                    }
                    // Keep logical stream order even when fallback subruns have
                    // different visual positions. Each glyph uses exactly the
                    // font, direction and advances measured above.
                    shaped.sort_by_key(|run| run.range.start);
                    for run in shaped {
                        surface.draw_glyphs(
                            Point::from_xy(margin + run.x, current_y),
                            &run.glyphs,
                            fonts.fonts[run.font].clone(),
                            &raw_line[run.range],
                            font_size,
                            false,
                        );
                    }
                    current_y += leading;
                    if end == paragraph.range.end {
                        break;
                    }
                    first = boundaries.partition_point(|offset| *offset <= end);
                    start = end;
                }
            }
        }
    }
    surface.finish();
    page.finish();
    let bytes = document.finish().map_err(|error| JobError::EngineFailed {
        message: format!("failed generating Unicode PDF: {error}"),
    })?;
    Document::load_mem(&bytes).map_err(|error| JobError::EngineFailed {
        message: format!("failed parsing generated Unicode PDF: {error}"),
    })
}

/// Backend executing conversions for document formats.
#[derive(Debug, Clone, Default)]
pub struct DocumentBackend;

impl DocumentBackend {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Backend for DocumentBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        if request.inputs.is_empty() {
            return false;
        }
        if !request.inputs.iter().all(|p| is_document_path(p)) {
            return false;
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => opts.format.is_document(),
            (OperationId::Inspect, OperationOptions::Inspect) => true,
            _ => false,
        }
    }

    async fn execute(&self, request: JobRequest, context: JobContext) -> JobResult {
        let started_at = Instant::now();
        let total_items = request.inputs.len() as u64;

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
            ConvertFormat::Docx => "docx",
            ConvertFormat::Pages => "pages",
            ConvertFormat::Md => "md",
            ConvertFormat::Txt => "txt",
            ConvertFormat::Epub => "epub",
            ConvertFormat::Html => "html",
            ConvertFormat::Pdf => "pdf",
            _ => "bin",
        };

        for (idx, input) in request.inputs.iter().enumerate() {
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

            let dest = match resolve_dest_path(input, &request.output, target_ext) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let mut tx = match create_output_transaction(&dest, input, request.output.collision) {
                Ok(t) => t,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let pages = match crate::document_export::extract_text_from_document_file(input) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("document");

            // TXT is the one target with no container: a document with an
            // empty body legitimately yields an empty file. Validate it by
            // exact UTF-8 content instead of rejecting zero bytes.
            let mut expected_txt: Option<Vec<u8>> = None;
            if opts.format == ConvertFormat::Pdf {
                let mut doc = match text_pages_to_pdf(&pages) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };
                if let Err(e) = doc.save(tx.staging_path()) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed saving PDF: {e}"),
                    });
                    continue;
                }
            } else {
                let bytes = match opts.format {
                    ConvertFormat::Txt => crate::document_export::export_pdf_to_txt(&pages),
                    ConvertFormat::Md => crate::document_export::export_pdf_to_md(&pages),
                    ConvertFormat::Docx => {
                        match crate::document_export::export_pdf_to_docx(&pages) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Pages => {
                        match crate::document_export::export_pdf_to_pages(stem, &pages) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Epub => {
                        match crate::document_export::export_pdf_to_epub(stem, &pages) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Html => crate::document_export::export_pdf_to_html(stem, &pages),
                    _ => {
                        errors.push(JobError::UnsupportedOperation {
                            operation: OperationId::Convert,
                            path: input.clone(),
                        });
                        continue;
                    }
                };

                if opts.format == ConvertFormat::Txt {
                    expected_txt = Some(bytes.clone());
                }
                if let Err(e) = fs::write(tx.staging_path(), bytes) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed writing staging file: {e}"),
                    });
                    continue;
                }
            }

            let committed = match &expected_txt {
                Some(expected) => {
                    let validator = |path: &Path| -> Result<(), crate::EngineError> {
                        let meta = fs::symlink_metadata(path).map_err(crate::EngineError::Io)?;
                        let written = fs::read(path).map_err(crate::EngineError::Io)?;
                        if !meta.file_type().is_file()
                            || written != *expected
                            || std::str::from_utf8(&written).is_err()
                        {
                            return Err(crate::EngineError::ValidationFailed {
                                message: format!(
                                    "TXT output does not match its source: {}",
                                    path.display()
                                ),
                            });
                        }
                        Ok(())
                    };
                    tx.commit_cancellable(&validator, &context.cancellation)
                }
                None => tx.commit_cancellable(&NonEmptyValidator, &context.cancellation),
            };

            match committed {
                Ok(p) => outputs.push(p),
                Err(e) => errors.push(e.into()),
            }

            context.send_progress(JobProgress {
                completed_items: (idx + 1) as u64,
                total_items,
                fraction: ((idx + 1) as f64) / (total_items as f64),
                current_item: None,
            });
        }

        let status = if errors.len() == request.inputs.len() && !request.inputs.is_empty() {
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

fn resolve_dest_path(input: &Path, output: &OutputSpec, ext: &str) -> Result<PathBuf, JobError> {
    let parent = match &output.location {
        OutputLocation::SameDirectory => input
            .parent()
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!("input has no parent: {}", input.display()),
            })?
            .to_path_buf(),
        OutputLocation::Directory(d) => d.clone(),
    };
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("document");
    let name = format!(
        "{}{}{}.{}",
        output.naming.prefix, stem, output.naming.suffix, ext
    );
    Ok(parent.join(name))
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
    use entropy_core::jobs::{ConvertOptions, JobId, OutputNaming};
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn make_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    #[tokio::test]
    async fn test_convert_rtf_to_all_document_formats() {
        let temp = tempdir().unwrap();
        let rtf_path = temp.path().join("sample.rtf");
        let rtf_data = br#"{\rtf1\ansi\deff0{\fonttbl{\f0 Times New Roman;}}\f0\fs24 Hello \b Rich Text\b0!\par Second paragraph.\par}"#;
        fs::write(&rtf_path, rtf_data).unwrap();

        let backend = DocumentBackend::new();

        for (fmt, ext) in [
            (ConvertFormat::Docx, "docx"),
            (ConvertFormat::Pages, "pages"),
            (ConvertFormat::Md, "md"),
            (ConvertFormat::Txt, "txt"),
            (ConvertFormat::Epub, "epub"),
            (ConvertFormat::Html, "html"),
            (ConvertFormat::Pdf, "pdf"),
        ] {
            let out_dir = temp.path().join(format!("out_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![rtf_path.clone()],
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
            let (ctx, _rx) = make_context();
            let res = backend.execute(req, ctx).await;
            assert_eq!(
                res.status,
                JobStatus::Completed,
                "Failed converting RTF to {ext}"
            );
            assert_eq!(res.outputs.len(), 1);
            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            let content = fs::read(out_file).unwrap();
            assert!(!content.is_empty());

            if fmt == ConvertFormat::Txt || fmt == ConvertFormat::Md || fmt == ConvertFormat::Html {
                let text = String::from_utf8(content).unwrap();
                assert!(text.contains("Hello"));
                assert!(text.contains("Rich Text"));
            }
        }
    }

    #[tokio::test]
    async fn test_convert_rtfd_and_textclipping() {
        let temp = tempdir().unwrap();

        // 1. RTFD bundle
        let rtfd_dir = temp.path().join("article.rtfd");
        fs::create_dir_all(&rtfd_dir).unwrap();
        let rtf_data = br#"{\rtf1\ansi Hello RTFD bundle!\par}"#;
        fs::write(rtfd_dir.join("TXT.rtf"), rtf_data).unwrap();

        let backend = DocumentBackend::new();
        let out_dir1 = temp.path().join("out_rtfd");
        fs::create_dir_all(&out_dir1).unwrap();

        let req1 = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![rtfd_dir.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir1),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Txt,
                quality: None,
            }),
        };

        assert!(backend.supports(&req1));
        let (ctx1, _rx1) = make_context();
        let res1 = backend.execute(req1, ctx1).await;
        assert_eq!(res1.status, JobStatus::Completed, "{:?}", res1.errors);
        let txt1 = fs::read_to_string(&res1.outputs[0]).unwrap();
        assert!(txt1.contains("Hello RTFD bundle!"));

        // 2. Text clipping
        let clip_path = temp.path().join("snippet.textClipping");
        let clip_data = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.traditional-mac-plain-text</key>
    <string>Clipped text from desktop</string>
</dict>
</plist>"#;
        fs::write(&clip_path, clip_data).unwrap();

        let out_dir2 = temp.path().join("out_clip");
        fs::create_dir_all(&out_dir2).unwrap();

        let req2 = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![clip_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir2),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Html,
                quality: None,
            }),
        };

        assert!(backend.supports(&req2));
        let (ctx2, _rx2) = make_context();
        let res2 = backend.execute(req2, ctx2).await;
        assert_eq!(res2.status, JobStatus::Completed, "{:?}", res2.errors);
        let html2 = fs::read_to_string(&res2.outputs[0]).unwrap();
        assert!(html2.contains("Clipped text from desktop"));
    }

    #[test]
    fn test_semantic_multilingual_pdf_conversion() {
        let multi_page_text = vec![
            "Éléonore — Greek Ω and café.".to_string(),
            "مرحبا، العالم! النص العربي.".to_string(),
            "日本語のテスト：東京と大阪。".to_string(),
        ];
        let doc = text_pages_to_pdf(&multi_page_text).unwrap();
        assert_eq!(doc.get_pages().len(), 3);
        for (index, expected) in multi_page_text.iter().enumerate() {
            let actual = doc.extract_text(&[index as u32 + 1]).unwrap();
            assert_eq!(actual.trim(), expected);
        }
    }

    #[test]
    fn unicode_pdf_roundtrip_preserves_blanks_and_overflow_order() {
        let long = format!("{}END", "e\u{301}".repeat(2048));
        let mut doc = text_pages_to_pdf(&[
            long.clone(),
            String::new(),
            "\u{0c}".into(),
            "Last source page".into(),
        ])
        .unwrap();
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let reopened = Document::load_mem(&bytes).unwrap();
        let count = reopened.get_pages().len() as u32;
        assert!(
            count > 4,
            "long source text must overflow onto additional pages"
        );
        let overflow_pages: Vec<_> = (1..count - 2).collect();
        let extracted = reopened.extract_text(&overflow_pages).unwrap();
        assert_wrapped_text_eq(&extracted, &long);
        assert!(
            reopened
                .extract_text(&[count - 2])
                .unwrap()
                .trim()
                .is_empty()
        );
        assert!(
            reopened
                .extract_text(&[count - 1])
                .unwrap()
                .trim()
                .is_empty()
        );
        assert_eq!(
            reopened.extract_text(&[count]).unwrap().trim(),
            "Last source page"
        );
    }

    /// Wrapping breaks an unbroken run across lines; extractors insert a
    /// separator (newline/space) at each wrap boundary. Those separators are
    /// reader artifacts, so compare with whitespace removed: every source
    /// character present, in order, and nothing else.
    fn assert_wrapped_text_eq(extracted: &str, source: &str) {
        assert!(!source.chars().any(char::is_whitespace));
        let content: String = extracted.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(content, source);
    }

    #[test]
    fn long_unbroken_cell_retains_every_character() {
        let text = format!("{}CELL_END", "x".repeat(32_000));
        let document = text_pages_to_pdf(std::slice::from_ref(&text)).unwrap();
        let pages: Vec<_> = document.get_pages().keys().copied().collect();
        assert!(pages.len() > 1);
        assert_wrapped_text_eq(&document.extract_text(&pages).unwrap(), &text);
    }

    #[test]
    fn layout_rejects_oversized_graphemes_and_source_page_counts() {
        let grapheme = format!("e{}", "\u{301}".repeat(MAX_GRAPHEME_BYTES / 2));
        assert!(text_pages_to_pdf(&[grapheme]).is_err());
        assert!(text_pages_to_pdf(&vec![String::new(); MAX_LAYOUT_PAGES + 1]).is_err());
        assert!(text_pages_to_pdf(&["x".repeat(MAX_LAYOUT_BYTES + 1)]).is_err());
    }

    #[test]
    fn rtl_fallback_subruns_are_visually_ordered_with_inherited_neutrals() {
        let fonts = PdfFonts {
            fonts: [
                LATIN_FONT.as_ref().unwrap().clone(),
                ARABIC_FONT.as_ref().unwrap().clone(),
                CJK_FONT.as_ref().unwrap().clone(),
            ],
            faces: [
                LATIN_FACE.as_ref().unwrap(),
                ARABIC_FACE.as_ref().unwrap(),
                CJK_FACE.as_ref().unwrap(),
            ],
        };
        // RTL paragraph with an embedded LTR CJK run between Arabic runs.
        let text = "سلام، 東京 عالم";
        let bidi = BidiInfo::new(text, None);
        let paragraph = &bidi.paragraphs[0];
        let runs = fonts
            .shape_line(&bidi, paragraph, paragraph.range.clone(), 11.0)
            .unwrap();
        let texts: Vec<_> = runs.iter().map(|run| &text[run.range.clone()]).collect();
        // Neutral spaces/punctuation stay in the Arabic font, not the fallback.
        assert_eq!(texts, [" عالم", "東京", "سلام، "]);
        assert_eq!(
            runs.iter().map(|run| run.font).collect::<Vec<_>>(),
            [1, 2, 1]
        );
        // Visual left-to-right placement: the logically last subrun is leftmost.
        assert!(
            runs.windows(2)
                .all(|pair| pair[0].x + pair[0].width <= pair[1].x + 0.001)
        );
        // Measured width is the width that is drawn.
        for run in &runs {
            let drawn: f32 = run.glyphs.iter().map(|glyph| glyph.x_advance).sum::<f32>() * 11.0;
            assert!((drawn - run.width).abs() < 0.01);
        }
    }

    #[test]
    fn incoming_unicode_cmap_accepts_standard_metadata_and_dict_dup() {
        use lopdf::{Object, Stream, dictionary};
        // Independently construct an incoming PDF, rather than rewriting a
        // krilla CMap. CIDToGIDMap makes the embedded Latin glyphs real too.
        let mut document = Document::with_version("1.7");
        let pages = document.new_object_id();
        let font_file = document.add_object(Stream::new(
            dictionary! {
                "Length1" => NOTO_SANS_TTF.len() as i64,
            },
            NOTO_SANS_TTF.to_vec(),
        ));
        let descriptor = document.add_object(dictionary! {
            "Type" => "FontDescriptor", "FontName" => "NotoSans",
            "Flags" => 32, "FontBBox" => vec![(-621).into(), (-389).into(), 2800.into(), 1067.into()],
            "ItalicAngle" => 0, "Ascent" => 1069, "Descent" => -293,
            "CapHeight" => 714, "StemV" => 80, "FontFile2" => font_file,
        });
        let face = LATIN_FACE.as_ref().unwrap();
        let mut mapping = vec![0, 0];
        for character in ['é', 'Ω'] {
            mapping.extend_from_slice(&face.glyph_index(character).unwrap().0.to_be_bytes());
        }
        let mapping = document.add_object(Stream::new(dictionary! {}, mapping));
        let descendant = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "NotoSans",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"), "Supplement" => 0,
            },
            "FontDescriptor" => descriptor, "CIDToGIDMap" => mapping, "DW" => 600,
        });
        let cmap = document.add_object(Stream::new(
            dictionary! {},
            br#"/CIDInit /ProcSet findresource begin
12 dict begin
begincmap
/CIDSystemInfo 3 dict dup begin
/Registry (Adobe) def
/Ordering (UCS) def
/Supplement 0 def
end def
/CMapName /IncomingUnicode def
/CMapVersion 1.0 def
/CMapType 2 def
/WMode 0 def
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
2 beginbfchar
<0001> <00E9>
<0002> <03A9>
endbfchar
endcmap
CMapName currentdict /CMap defineresource pop
end
end
"#
            .to_vec(),
        ));
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "NotoSans",
            "Encoding" => "Identity-H", "DescendantFonts" => vec![descendant.into()],
            "ToUnicode" => cmap,
        });
        let content = document.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 11 Tf 72 720 Td <00010002> Tj ET".to_vec(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        });
        document.objects.insert(
            pages,
            dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            }
            .into(),
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        let incoming = Document::load_mem(&bytes).unwrap();
        assert_eq!(incoming.extract_text(&[1]).unwrap().trim(), "éΩ");
    }
}
