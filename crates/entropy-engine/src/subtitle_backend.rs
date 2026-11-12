// SPDX-License-Identifier: AGPL-3.0-or-later
//! Subtitle processing backend for converting between SubRip (SRT), WebVTT (VTT),
//! and plain text transcript export (TXT).
//!
//! Preserves cue timing and indices during SRT <-> VTT conversion, and provides
//! clean formatting tag stripping for plain text transcript export.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobRequest, JobResult, JobStatus, OperationOptions,
    OutputLocation, OutputSpec, validate_request,
};

use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::scheduler::{Backend, JobContext};

/// A single subtitle cue with timing and text lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleCue {
    pub index: Option<usize>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub lines: Vec<String>,
}

/// A parsed subtitle document consisting of ordered subtitle cues.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubtitleDocument {
    pub cues: Vec<SubtitleCue>,
}

/// Check whether a path represents a supported subtitle format.
pub fn is_subtitle_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(ext_lower.as_str(), "srt" | "vtt") {
            return true;
        }
    }
    if path.exists()
        && let Ok(det) = detect_file(path)
    {
        return det.kind == FileKind::Subtitle;
    }
    false
}

/// Parse a subtitle document from an input file path (.srt or .vtt).
pub fn parse_subtitle_from_file(path: &Path) -> Result<SubtitleDocument, JobError> {
    let bytes = fs::read(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed reading {}: {e}", path.display()),
    })?;

    let text = decode_text(&bytes);

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if ext_lower == "vtt" {
            return parse_vtt(&text);
        } else if ext_lower == "srt" {
            return parse_srt(&text);
        }
    }

    if text.starts_with("WEBVTT") || text.starts_with("\u{FEFF}WEBVTT") {
        parse_vtt(&text)
    } else {
        parse_srt(&text).or_else(|_| parse_vtt(&text))
    }
}

fn decode_text(bytes: &[u8]) -> String {
    // Check UTF-16LE BOM
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    // Check UTF-16BE BOM
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    // Default UTF-8 with BOM stripping or lossy
    let s = String::from_utf8_lossy(bytes);
    s.trim_start_matches('\u{FEFF}').to_string()
}

// ---------------------------------------------------------------------------
// Timestamp Parsing and Formatting
// ---------------------------------------------------------------------------

/// Parse an SRT or VTT timestamp into total milliseconds.
/// Supports `HH:MM:SS,mmm`, `HH:MM:SS.mmm`, and `MM:SS.mmm`.
pub fn parse_timestamp(s: &str) -> Option<u64> {
    let clean = s.trim();
    // In VTT, cue settings might follow the timestamp (e.g. `00:00.000 align:start`)
    let ts_part = clean.split_whitespace().next()?;

    let (time_part, ms_part) = if let Some((t, m)) = ts_part.split_once(',') {
        (t, m)
    } else if let Some((t, m)) = ts_part.split_once('.') {
        (t, m)
    } else {
        (ts_part, "0")
    };

    let ms: u64 = match ms_part.len() {
        1 => ms_part.parse::<u64>().ok()? * 100,
        2 => ms_part.parse::<u64>().ok()? * 10,
        3 => ms_part.parse::<u64>().ok()?,
        _ => ms_part[..3].parse::<u64>().ok()?,
    };

    let segments: Vec<&str> = time_part.split(':').collect();
    let (hours, minutes, seconds) = match segments.len() {
        3 => {
            let h = segments[0].parse::<u64>().ok()?;
            let m = segments[1].parse::<u64>().ok()?;
            let s = segments[2].parse::<u64>().ok()?;
            (h, m, s)
        }
        2 => {
            let m = segments[0].parse::<u64>().ok()?;
            let s = segments[1].parse::<u64>().ok()?;
            (0, m, s)
        }
        _ => return None,
    };

    Some(hours * 3_600_000 + minutes * 60_000 + seconds * 1_000 + ms)
}

/// Format milliseconds into SubRip timestamp (`HH:MM:SS,mmm`).
pub fn format_srt_timestamp(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let minutes = (ms % 3_600_000) / 60_000;
    let seconds = (ms % 60_000) / 1_000;
    let millis = ms % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// Format milliseconds into WebVTT timestamp (`HH:MM:SS.mmm`).
pub fn format_vtt_timestamp(ms: u64) -> String {
    let hours = ms / 3_600_000;
    let minutes = (ms % 3_600_000) / 60_000;
    let seconds = (ms % 60_000) / 1_000;
    let millis = ms % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

// ---------------------------------------------------------------------------
// Parsers
// ---------------------------------------------------------------------------

/// Parse SubRip (.srt) subtitle text.
pub fn parse_srt(text: &str) -> Result<SubtitleDocument, JobError> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let blocks = normalized.split("\n\n");
    let mut cues = Vec::new();

    for block in blocks {
        let lines: Vec<&str> = block
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }

        let mut line_idx = 0;
        let mut cue_idx = None;

        // Check if first line is a numeric sequence index
        if let Ok(idx) = lines[0].parse::<usize>() {
            cue_idx = Some(idx);
            line_idx = 1;
        }

        if line_idx >= lines.len() {
            continue;
        }

        // Timestamp line containing `-->`
        let ts_line = lines[line_idx];
        if let Some((start_s, end_s)) = ts_line.split_once("-->") {
            let start_ms = parse_timestamp(start_s).unwrap_or(0);
            let end_ms = parse_timestamp(end_s).unwrap_or(start_ms);

            let cue_lines: Vec<String> = lines[line_idx + 1..]
                .iter()
                .map(|s| s.to_string())
                .collect();

            if !cue_lines.is_empty() {
                cues.push(SubtitleCue {
                    index: cue_idx,
                    start_ms,
                    end_ms,
                    lines: cue_lines,
                });
            }
        }
    }

    Ok(SubtitleDocument { cues })
}

/// Parse WebVTT (.vtt) subtitle text.
pub fn parse_vtt(text: &str) -> Result<SubtitleDocument, JobError> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let blocks = normalized.split("\n\n");
    let mut cues = Vec::new();

    for block in blocks {
        let lines: Vec<&str> = block
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }

        // Skip WebVTT header block or comments
        if lines[0].starts_with("WEBVTT")
            || lines[0].starts_with("NOTE")
            || lines[0].starts_with("STYLE")
            || lines[0].starts_with("REGION")
        {
            continue;
        }

        let mut line_idx = 0;
        let mut cue_idx = None;

        // An optional identifier may precede the timestamp line
        if !lines[0].contains("-->") {
            if let Ok(idx) = lines[0].parse::<usize>() {
                cue_idx = Some(idx);
            }
            line_idx = 1;
        }

        if line_idx >= lines.len() {
            continue;
        }

        let ts_line = lines[line_idx];
        if let Some((start_s, end_s)) = ts_line.split_once("-->") {
            let start_ms = parse_timestamp(start_s).unwrap_or(0);
            let end_ms = parse_timestamp(end_s).unwrap_or(start_ms);

            let cue_lines: Vec<String> = lines[line_idx + 1..]
                .iter()
                .map(|s| s.to_string())
                .collect();

            if !cue_lines.is_empty() {
                cues.push(SubtitleCue {
                    index: cue_idx,
                    start_ms,
                    end_ms,
                    lines: cue_lines,
                });
            }
        }
    }

    Ok(SubtitleDocument { cues })
}

// ---------------------------------------------------------------------------
// Exporters: SRT, VTT, TXT
// ---------------------------------------------------------------------------

/// Export subtitle document to SubRip (.srt) byte format.
pub fn export_to_srt(doc: &SubtitleDocument) -> Result<Vec<u8>, JobError> {
    let mut out = String::new();
    for (i, cue) in doc.cues.iter().enumerate() {
        let num = i + 1;
        let start = format_srt_timestamp(cue.start_ms);
        let end = format_srt_timestamp(cue.end_ms);

        out.push_str(&format!("{num}\n{start} --> {end}\n"));
        for line in &cue.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    Ok(out.into_bytes())
}

/// Export subtitle document to WebVTT (.vtt) byte format.
pub fn export_to_vtt(doc: &SubtitleDocument) -> Result<Vec<u8>, JobError> {
    let mut out = String::from("WEBVTT\n\n");
    for (i, cue) in doc.cues.iter().enumerate() {
        let num = i + 1;
        let start = format_vtt_timestamp(cue.start_ms);
        let end = format_vtt_timestamp(cue.end_ms);

        out.push_str(&format!("{num}\n{start} --> {end}\n"));
        for line in &cue.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    Ok(out.into_bytes())
}

/// Export subtitle document into a clean plain text transcript (.txt).
/// Strips timestamp lines, cue indices, and HTML/formatting tags.
pub fn export_to_txt(doc: &SubtitleDocument) -> Result<Vec<u8>, JobError> {
    let mut out = String::new();
    let mut last_text = String::new();

    for cue in &doc.cues {
        let text_block: String = cue
            .lines
            .iter()
            .map(|l| strip_subtitle_tags(l))
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        if !text_block.is_empty() && text_block != last_text {
            out.push_str(&text_block);
            out.push('\n');
            last_text = text_block;
        }
    }

    Ok(out.into_bytes())
}

/// Strip formatting and positioning tags (e.g. `<b>`, `<i>`, `<font color="...">`, `<v Speaker>`).
fn strip_subtitle_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(c);
        }
    }
    out.trim().to_string()
}

// ---------------------------------------------------------------------------
// Backend Implementation
// ---------------------------------------------------------------------------

/// Subtitle processing backend.
#[derive(Debug, Clone, Default)]
pub struct SubtitleBackend;

impl SubtitleBackend {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl Backend for SubtitleBackend {
    fn supports(&self, request: &JobRequest) -> bool {
        if request.inputs.is_empty() {
            return false;
        }
        if !request.inputs.iter().all(|p| is_subtitle_path(p)) {
            return false;
        }

        match (&request.operation, &request.options) {
            (OperationId::Convert, OperationOptions::Convert(opts)) => matches!(
                opts.format,
                ConvertFormat::Srt | ConvertFormat::Vtt | ConvertFormat::Txt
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
            ConvertFormat::Srt => "srt",
            ConvertFormat::Vtt => "vtt",
            ConvertFormat::Txt => "txt",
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

            let doc = match parse_subtitle_from_file(input) {
                Ok(d) => d,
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

            let mut tx = match create_output_transaction(&dest, input, request.output.collision) {
                Ok(t) => t,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let bytes = match opts.format {
                ConvertFormat::Srt => export_to_srt(&doc),
                ConvertFormat::Vtt => export_to_vtt(&doc),
                ConvertFormat::Txt => export_to_txt(&doc),
                _ => Err(JobError::InvalidRequest {
                    message: format!("unsupported target format: {:?}", opts.format),
                }),
            };

            let content = match bytes {
                Ok(b) => b,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            if let Err(e) = fs::write(tx.staging_path(), &content) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed writing output subtitle: {e}"),
                });
                continue;
            }

            match tx.commit(&NonEmptyValidator) {
                Ok(pub_path) => outputs.push(pub_path),
                Err(e) => errors.push(e.into()),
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
        .unwrap_or("subtitles");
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
    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    fn sample_srt_content() -> &'static str {
        "1\n00:00:01,000 --> 00:00:04,000\nHello world!\nWelcome to Entropy.\n\n2\n00:00:05,500 --> 00:00:08,250\nFast, private file actions.\n"
    }

    fn sample_vtt_content() -> &'static str {
        "WEBVTT\n\n1\n00:00:01.000 --> 00:00:04.000\nHello world!\nWelcome to Entropy.\n\n2\n00:00:05.500 --> 00:00:08.250\nFast, private file actions.\n"
    }

    fn make_context() -> (JobContext, tokio::sync::mpsc::Receiver<JobProgress>) {
        let (tx, rx) = tokio::sync::mpsc::channel(100);
        (JobContext::new(CancellationToken::new(), tx), rx)
    }

    #[test]
    fn test_is_subtitle_path_checks() {
        assert!(is_subtitle_path(Path::new("movie.srt")));
        assert!(is_subtitle_path(Path::new("video.vtt")));
        assert!(!is_subtitle_path(Path::new("notes.txt")));
        assert!(!is_subtitle_path(Path::new("sheet.xlsx")));
    }

    #[test]
    fn test_parse_timestamps() {
        assert_eq!(parse_timestamp("00:00:01,000"), Some(1000));
        assert_eq!(parse_timestamp("00:01:23,456"), Some(83456));
        assert_eq!(parse_timestamp("01:00:00.500"), Some(3600500));
        assert_eq!(parse_timestamp("02:15.200"), Some(135200));
        assert_eq!(
            parse_timestamp("00:01:00.000 align:start position:10%"),
            Some(60000)
        );
    }

    #[test]
    fn test_format_timestamps() {
        assert_eq!(format_srt_timestamp(83456), "00:01:23,456");
        assert_eq!(format_vtt_timestamp(83456), "00:01:23.456");
        assert_eq!(format_srt_timestamp(3661005), "01:01:01,005");
        assert_eq!(format_vtt_timestamp(3661005), "01:01:01.005");
    }

    #[test]
    fn test_srt_parsing_and_conversion_to_vtt() {
        let doc = parse_srt(sample_srt_content()).unwrap();
        assert_eq!(doc.cues.len(), 2);
        assert_eq!(doc.cues[0].start_ms, 1000);
        assert_eq!(doc.cues[0].end_ms, 4000);
        assert_eq!(
            doc.cues[0].lines,
            vec!["Hello world!", "Welcome to Entropy."]
        );

        let vtt_bytes = export_to_vtt(&doc).unwrap();
        let vtt_str = String::from_utf8(vtt_bytes).unwrap();
        assert!(vtt_str.starts_with("WEBVTT"));
        assert!(vtt_str.contains("00:00:01.000 --> 00:00:04.000"));
        assert!(vtt_str.contains("Hello world!"));
    }

    #[test]
    fn test_vtt_parsing_and_conversion_to_srt() {
        let doc = parse_vtt(sample_vtt_content()).unwrap();
        assert_eq!(doc.cues.len(), 2);
        assert_eq!(doc.cues[1].start_ms, 5500);
        assert_eq!(doc.cues[1].end_ms, 8250);

        let srt_bytes = export_to_srt(&doc).unwrap();
        let srt_str = String::from_utf8(srt_bytes).unwrap();
        assert!(!srt_str.starts_with("WEBVTT"));
        assert!(srt_str.contains("00:00:05,500 --> 00:00:08,250"));
        assert!(srt_str.contains("Fast, private file actions."));
    }

    #[test]
    fn test_export_to_txt_transcript() {
        let srt_with_tags = "1\n00:00:01,000 --> 00:00:03,000\n<b>Speaker:</b> <i>Hello!</i>\n";
        let doc = parse_srt(srt_with_tags).unwrap();
        let txt_bytes = export_to_txt(&doc).unwrap();
        let txt_str = String::from_utf8(txt_bytes).unwrap();
        assert_eq!(txt_str.trim(), "Speaker: Hello!");
    }

    #[tokio::test]
    async fn test_convert_srt_to_vtt_and_txt() {
        let dir = tempdir().unwrap();
        let srt_path = dir.path().join("dialogue.srt");
        fs::write(&srt_path, sample_srt_content()).unwrap();
        let src_hash = blake3::hash(sample_srt_content().as_bytes());

        let backend = SubtitleBackend::new();

        for (fmt, ext) in [(ConvertFormat::Vtt, "vtt"), (ConvertFormat::Txt, "txt")] {
            let (ctx, _rx) = make_context();
            let out_dir = dir.path().join(format!("out_{ext}"));
            fs::create_dir_all(&out_dir).unwrap();

            let req = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: vec![srt_path.clone()],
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
            assert_eq!(res.status, JobStatus::Completed);
            assert_eq!(res.outputs.len(), 1);

            let out_file = &res.outputs[0];
            assert!(out_file.exists());
            assert!(out_file.to_string_lossy().ends_with(&format!(".{ext}")));

            let content = fs::read_to_string(out_file).unwrap();
            assert!(!content.is_empty());
            assert!(content.contains("Hello world!"));

            // Source hash preserved
            assert_eq!(blake3::hash(&fs::read(&srt_path).unwrap()), src_hash);
        }
    }

    #[tokio::test]
    async fn test_convert_vtt_to_srt() {
        let dir = tempdir().unwrap();
        let vtt_path = dir.path().join("captions.vtt");
        fs::write(&vtt_path, sample_vtt_content()).unwrap();
        let src_hash = blake3::hash(sample_vtt_content().as_bytes());

        let backend = SubtitleBackend::new();
        let (ctx, _rx) = make_context();
        let out_dir = dir.path().join("out_srt");
        fs::create_dir_all(&out_dir).unwrap();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![vtt_path.clone()],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Srt,
                quality: None,
            }),
        };

        assert!(backend.supports(&req));
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);

        let out_file = &res.outputs[0];
        assert!(out_file.exists());
        let srt_content = fs::read_to_string(out_file).unwrap();
        assert!(srt_content.contains("00:00:01,000 --> 00:00:04,000"));

        assert_eq!(blake3::hash(&fs::read(&vtt_path).unwrap()), src_hash);
    }

    #[tokio::test]
    async fn test_cancellation_cleans_up() {
        let dir = tempdir().unwrap();
        let srt_path = dir.path().join("cancel.srt");
        fs::write(&srt_path, sample_srt_content()).unwrap();

        let backend = SubtitleBackend::new();
        let (tx, _rx) = tokio::sync::mpsc::channel(100);
        let cancel_token = CancellationToken::new();
        cancel_token.cancel();
        let ctx = JobContext::new(cancel_token, tx);

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![srt_path],
            output: OutputSpec {
                location: OutputLocation::Directory(dir.path().to_path_buf()),
                collision: CollisionPolicy::Fail,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Vtt,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Cancelled);
        assert!(res.outputs.is_empty());
    }

    #[tokio::test]
    async fn test_collision_auto_rename() {
        let dir = tempdir().unwrap();
        let srt_path = dir.path().join("dialogue.srt");
        fs::write(&srt_path, sample_srt_content()).unwrap();

        let out_dir = dir.path().join("out_collision");
        fs::create_dir_all(&out_dir).unwrap();
        let existing = out_dir.join("dialogue.vtt");
        fs::write(&existing, b"PREEXISTING_VTT").unwrap();

        let backend = SubtitleBackend::new();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Convert,
            inputs: vec![srt_path],
            output: OutputSpec {
                location: OutputLocation::Directory(out_dir),
                collision: CollisionPolicy::AutoRename,
                naming: OutputNaming::default(),
            },
            options: OperationOptions::Convert(ConvertOptions {
                format: ConvertFormat::Vtt,
                quality: None,
            }),
        };

        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Completed);
        assert_eq!(res.outputs.len(), 1);
        let out_file = &res.outputs[0];
        assert_ne!(out_file, &existing);
        assert!(out_file.exists());
        assert_eq!(fs::read(&existing).unwrap(), b"PREEXISTING_VTT");
    }

    #[tokio::test]
    async fn test_inspect_operation_completes() {
        let dir = tempdir().unwrap();
        let srt_path = dir.path().join("inspect.srt");
        fs::write(&srt_path, sample_srt_content()).unwrap();

        let backend = SubtitleBackend::new();
        let (ctx, _rx) = make_context();

        let req = JobRequest {
            id: JobId::new(),
            operation: OperationId::Inspect,
            inputs: vec![srt_path],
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
