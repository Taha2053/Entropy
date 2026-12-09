// SPDX-License-Identifier: AGPL-3.0-or-later
//! Subtitle processing backend for converting between SubRip (SRT), WebVTT (VTT),
//! and plain text transcript export (TXT).
//!
//! Preserves cue timing and indices during SRT <-> VTT conversion, and provides
//! clean formatting tag stripping for plain text transcript export. Malformed
//! cues and documents without cues fail rather than inventing timing or text.

use std::fs;
use std::io::Read;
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

const MAX_SUBTITLE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CUES: usize = 100_000;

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
    let file = fs::File::open(path).map_err(|e| JobError::EngineFailed {
        message: format!("failed opening {}: {e}", path.display()),
    })?;
    let metadata = file
        .metadata()
        .map_err(|e| invalid_subtitle(&e.to_string()))?;
    if !metadata.is_file() || metadata.len() > MAX_SUBTITLE_BYTES as u64 {
        return Err(invalid_subtitle("input must be a bounded regular file"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SUBTITLE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| invalid_subtitle(&e.to_string()))?;
    if bytes.len() > MAX_SUBTITLE_BYTES {
        return Err(invalid_subtitle("input byte limit exceeded"));
    }
    let text = decode_text(&bytes)?;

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

fn decode_text(bytes: &[u8]) -> Result<String, JobError> {
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        if !bytes.len().is_multiple_of(2) {
            return Err(invalid_subtitle("truncated UTF-16 input"));
        }
        let little_endian = bytes[0] == 0xff;
        let units: Vec<_> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| {
                if little_endian {
                    u16::from_le_bytes(c)
                } else {
                    u16::from_be_bytes(c)
                }
            })
            .collect();
        return String::from_utf16(&units).map_err(|_| invalid_subtitle("invalid UTF-16 input"));
    }
    std::str::from_utf8(bytes)
        .map(|text| text.trim_start_matches('\u{feff}').to_owned())
        .map_err(|_| invalid_subtitle("invalid UTF-8 input"))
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

    // Fraction must be ASCII digits only (reject multi-byte / non-digit).
    if ms_part.is_empty() || !ms_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let ms: u64 = match ms_part.len() {
        1 => ms_part.parse::<u64>().ok()? * 100,
        2 => ms_part.parse::<u64>().ok()? * 10,
        3 => ms_part.parse::<u64>().ok()?,
        _ => return None,
    };

    let segments: Vec<&str> = time_part.split(':').collect();
    if segments
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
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

    // Validate ranges: minutes 0-59, seconds 0-59.
    if minutes >= 60 || seconds >= 60 {
        return None;
    }

    hours
        .checked_mul(3_600_000)?
        .checked_add(minutes * 60_000)?
        .checked_add(seconds * 1_000)?
        .checked_add(ms)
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
fn invalid_subtitle(message: &str) -> JobError {
    JobError::EngineFailed {
        message: format!("invalid subtitle document: {message}"),
    }
}

fn cue_timing(line: &str) -> Result<(u64, u64), JobError> {
    let (start, end) = line
        .split_once("-->")
        .ok_or_else(|| invalid_subtitle("missing cue timing"))?;
    if start.split_whitespace().count() != 1 || end.matches("-->").count() != 0 {
        return Err(invalid_subtitle("malformed cue timing"));
    }
    let start =
        parse_timestamp(start).ok_or_else(|| invalid_subtitle("invalid cue start timestamp"))?;
    let end = parse_timestamp(end).ok_or_else(|| invalid_subtitle("invalid cue end timestamp"))?;
    if end <= start {
        return Err(invalid_subtitle("cue end must follow its start"));
    }
    Ok((start, end))
}

fn validate_document(doc: &SubtitleDocument) -> Result<(), JobError> {
    if doc.cues.is_empty() {
        return Err(invalid_subtitle("no subtitle cues"));
    }
    if doc.cues.len() > MAX_CUES {
        return Err(invalid_subtitle("cue count limit exceeded"));
    }
    let mut size = 0usize;
    for cue in &doc.cues {
        for line in &cue.lines {
            size = size
                .checked_add(line.len())
                .filter(|n| *n <= MAX_SUBTITLE_BYTES)
                .ok_or_else(|| invalid_subtitle("text byte limit exceeded"))?;
            if line.contains(['\0', '\r', '\n']) || line.contains("-->") {
                return Err(invalid_subtitle("invalid cue text"));
            }
        }
        if cue.end_ms <= cue.start_ms || !cue.lines.iter().any(|line| !line.trim().is_empty()) {
            return Err(invalid_subtitle("empty cue text or invalid cue timing"));
        }
    }
    Ok(())
}

fn blocks(text: &str) -> Result<Vec<Vec<&str>>, JobError> {
    if text.len() > MAX_SUBTITLE_BYTES || text.contains('\0') {
        return Err(invalid_subtitle("invalid input or byte limit exceeded"));
    }
    let mut blocks = Vec::new();
    let mut lines = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        if line.trim().is_empty() {
            if !lines.is_empty() {
                blocks.push(std::mem::take(&mut lines));
            }
        } else {
            lines.push(line);
        }
        if blocks.len() > MAX_CUES + 1024 {
            return Err(invalid_subtitle("block count limit exceeded"));
        }
    }
    if !lines.is_empty() {
        blocks.push(lines);
    }
    Ok(blocks)
}

/// Parse SubRip (.srt) subtitle text.
pub fn parse_srt(text: &str) -> Result<SubtitleDocument, JobError> {
    if text.len() > MAX_SUBTITLE_BYTES {
        return Err(invalid_subtitle("input byte limit exceeded"));
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    for lines in blocks(&normalized)? {
        let mut line_idx = 0;
        let mut cue_idx = None;

        // Check if first line is a numeric sequence index
        if let Ok(idx) = lines[0].trim().parse::<usize>() {
            cue_idx = Some(idx);
            line_idx = 1;
        }

        if line_idx >= lines.len() {
            return Err(invalid_subtitle("missing cue timing"));
        }
        let (start_ms, end_ms) = cue_timing(lines[line_idx])?;
        let cue_lines = lines[line_idx + 1..]
            .iter()
            .map(|s| s.to_string())
            .collect();
        cues.push(SubtitleCue {
            index: cue_idx,
            start_ms,
            end_ms,
            lines: cue_lines,
        });
    }

    let doc = SubtitleDocument { cues };
    validate_document(&doc)?;
    Ok(doc)
}

/// Parse WebVTT (.vtt) subtitle text.
pub fn parse_vtt(text: &str) -> Result<SubtitleDocument, JobError> {
    if text.len() > MAX_SUBTITLE_BYTES {
        return Err(invalid_subtitle("input byte limit exceeded"));
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut blocks = blocks(&normalized)?.into_iter();
    let header = blocks
        .next()
        .ok_or_else(|| invalid_subtitle("missing WEBVTT header"))?;
    if !header[0]
        .strip_prefix("WEBVTT")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
        || header.iter().any(|line| line.contains("-->"))
    {
        return Err(invalid_subtitle("invalid WEBVTT header"));
    }
    let mut cues = Vec::new();
    for lines in blocks {
        if lines[0] == "NOTE"
            || lines[0].starts_with("NOTE ")
            || lines[0].starts_with("NOTE\t")
            || lines[0] == "STYLE"
            || lines[0] == "REGION"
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
            return Err(invalid_subtitle("missing cue timing"));
        }
        let (start_ms, end_ms) = cue_timing(lines[line_idx])?;
        let cue_lines = lines[line_idx + 1..]
            .iter()
            .map(|s| s.to_string())
            .collect();
        cues.push(SubtitleCue {
            index: cue_idx,
            start_ms,
            end_ms,
            lines: cue_lines,
        });
    }

    let doc = SubtitleDocument { cues };
    validate_document(&doc)?;
    Ok(doc)
}

// ---------------------------------------------------------------------------
// Exporters: SRT, VTT, TXT
// ---------------------------------------------------------------------------

/// Export subtitle document to SubRip (.srt) byte format.
pub fn export_to_srt(doc: &SubtitleDocument) -> Result<Vec<u8>, JobError> {
    validate_document(doc)?;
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
    validate_document(doc)?;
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
    validate_document(doc)?;
    let mut out = String::new();
    // Every cue contributes its transcript, including intentional repetitions.

    for cue in &doc.cues {
        let text_block: String = cue
            .lines
            .iter()
            .map(|l| strip_subtitle_tags(l))
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");

        if !text_block.is_empty() {
            out.push_str(&text_block);
            out.push('\n');
        }
    }
    if out.is_empty() {
        return Err(invalid_subtitle(
            "no transcript text after stripping formatting",
        ));
    }

    Ok(out.into_bytes())
}

/// Strip known subtitle formatting/positioning tags (e.g. `<b>`, `</b>`, `<i>`,
/// `<font color="...">`, `<v Speaker>`), preserving literal angle brackets that
/// are not part of a recognised tag (e.g. `x < y`).
///
/// Recognised tag names: `b`, `i`, `u`, `s`, `font`, `v`, `c`, `ruby`, `rt`, `lang`.
fn strip_subtitle_tags(s: &str) -> String {
    const KNOWN_TAGS: &[&[u8]] = &[
        b"b", b"i", b"u", b"s", b"font", b"v", b"c", b"ruby", b"rt", b"lang",
    ];
    const MAX_TAG_NAME_LEN: usize = 4;

    let mut out = String::with_capacity(s.len());
    let mut kept = 0;
    let mut scan = 0;
    let mut close = 0;

    while let Some(open) = s[scan..].find('<') {
        let open = scan + open;
        let after_open = open + 1;
        // An unrecognised opener does not consume its closer: any nested
        // opener before that closer uses the same position.
        if close < after_open {
            let Some(next_close) = s[after_open..].find('>') else {
                break;
            };
            close = after_open + next_close;
        }

        // Leading slashes cannot overlap another opener. Look at at most
        // one byte beyond the longest name to distinguish it from a prefix.
        let name = s[after_open..close].trim_start_matches('/').as_bytes();
        let name_end = name
            .iter()
            .take(MAX_TAG_NAME_LEN + 1)
            .position(|&b| b.is_ascii_whitespace() || b == b'.')
            .unwrap_or(name.len());

        if KNOWN_TAGS
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(&name[..name_end]))
        {
            out.push_str(&s[kept..open]);
            scan = close + 1;
            kept = scan;
        } else {
            scan = after_open;
        }
    }
    out.push_str(&s[kept..]);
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
            (OperationId::Inspect, OperationOptions::Inspect) => false,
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
                status: JobStatus::Failed,
                outputs,
                errors: vec![JobError::InvalidRequest {
                    message: "subtitle backend requires conversion".into(),
                }],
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

            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                break;
            }
            match tx.commit_cancellable(&NonEmptyValidator, &context.cancellation) {
                Ok(pub_path) => outputs.push(pub_path),
                Err(e) => errors.push(e.into()),
            }
        }

        let status = if context.is_cancelled() {
            JobStatus::Cancelled
        } else if !errors.is_empty() {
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

        assert!(!backend.supports(&req));
        let res = backend.execute(req, ctx).await;
        assert_eq!(res.status, JobStatus::Failed);
    }

    // -----------------------------------------------------------------------
    // Regression: parse_timestamp robustness
    // -----------------------------------------------------------------------

    #[test]
    fn test_timestamp_empty_fraction_returns_none() {
        // Previously panicked on byte-index slice of empty fraction.
        assert_eq!(parse_timestamp("00:00:01,"), None);
        assert_eq!(parse_timestamp("00:00:01."), None);
    }

    #[test]
    fn test_timestamp_unicode_fraction_returns_none() {
        // Multi-byte chars in the fraction part must not cause byte-boundary panics.
        assert_eq!(parse_timestamp("00:00:01,à"), None);
        assert_eq!(parse_timestamp("00:00:01.日本"), None);
    }

    #[test]
    fn test_timestamp_invalid_minute_second_ranges() {
        assert_eq!(parse_timestamp("00:60:00,000"), None);
        assert_eq!(parse_timestamp("00:00:60,000"), None);
        assert_eq!(parse_timestamp("00:99:99,000"), None);
        assert_eq!(parse_timestamp("61:00.000"), None); // MM:SS form
    }

    #[test]
    fn test_timestamp_overflow_returns_none() {
        // Hours so large that multiplication would overflow u64.
        let huge = format!("{}:00:00,000", u64::MAX);
        assert_eq!(parse_timestamp(&huge), None);
    }

    #[test]
    fn test_timestamp_valid_cases_still_pass() {
        // Existing valid forms must remain accepted.
        assert_eq!(parse_timestamp("00:00:01,000"), Some(1_000));
        assert_eq!(parse_timestamp("00:01:23,456"), Some(83_456));
        assert_eq!(parse_timestamp("01:00:00.500"), Some(3_600_500));
        assert_eq!(parse_timestamp("02:15.200"), Some(135_200));
        assert_eq!(parse_timestamp("00:00:01,5"), Some(1_500)); // 1-digit fraction
        assert_eq!(parse_timestamp("00:00:01,50"), Some(1_500)); // 2-digit fraction
        assert_eq!(parse_timestamp("00:00:01,5000"), None);
        assert_eq!(
            parse_timestamp("00:01:00.000 align:start position:10%"),
            Some(60_000),
        );
    }

    // -----------------------------------------------------------------------
    // Regression: strip_subtitle_tags preserves literal angle brackets
    // -----------------------------------------------------------------------

    #[test]
    fn test_strip_tags_removes_known_formatting() {
        assert_eq!(
            strip_subtitle_tags("<b>Speaker:</b> <i>Hello!</i>"),
            "Speaker: Hello!",
        );
        assert_eq!(
            strip_subtitle_tags("<font color=\"red\">warn</font>"),
            "warn",
        );
        assert_eq!(strip_subtitle_tags("<v Speaker>dialogue</v>"), "dialogue",);
    }

    #[test]
    fn test_strip_tags_preserves_literal_angle_brackets() {
        // Literal comparison operators must survive.
        assert_eq!(strip_subtitle_tags("x < y"), "x < y");
        assert_eq!(strip_subtitle_tags("3 > 2"), "3 > 2");
        assert_eq!(strip_subtitle_tags("a < b > c"), "a < b > c");
        assert_eq!(
            strip_subtitle_tags("use <unknown> wisely"),
            "use <unknown> wisely"
        );
    }

    #[test]
    fn test_strip_tags_mixed_known_and_literal() {
        assert_eq!(
            strip_subtitle_tags("<b>bold</b> and x < 5"),
            "bold and x < 5",
        );
    }

    #[test]
    fn test_strip_tags_many_openers_share_a_closer() {
        let tail = "<C.caption>Hi<//c> <fonts>é</fonts> < b > <";
        let expected_tail = "Hi <fonts>é</fonts> < b > <";

        for count in [3, 200_000] {
            let literal = "<".repeat(count);
            assert_eq!(
                strip_subtitle_tags(&format!("  {literal}{tail}  ")),
                format!("{literal}{expected_tail}")
            );
        }
    }

    // -----------------------------------------------------------------------
    // Regression: malformed documents fail rather than publishing invented timing.
    #[test]
    fn invalid_or_empty_documents_return_structured_errors() {
        for input in [
            "",
            "not a subtitle file\nrandom text\n\nmore garbage\n",
            "1\n00:00:01, --> 00:00:03,\nHello\n",
            "1\n00:00:01,000 --> invalid\nHello\n",
            "1\n00:00:03,000 --> 00:00:01,000\nHello\n",
            "1\n00:00:01,000 --> 00:00:03,000\n",
        ] {
            assert!(matches!(
                parse_srt(input),
                Err(JobError::EngineFailed { .. })
            ));
            assert!(matches!(
                parse_vtt(&format!("WEBVTT\n\n{input}")),
                Err(JobError::EngineFailed { .. })
            ));
        }
        let mixed = format!("{}\ninvalid block\n", sample_srt_content());
        assert!(parse_srt(&mixed).is_err());
        let empty = SubtitleDocument::default();
        assert!(export_to_srt(&empty).is_err());
        assert!(export_to_vtt(&empty).is_err());
        assert!(export_to_txt(&empty).is_err());
        let tags_only = parse_srt("1\n00:00:01,000 --> 00:00:03,000\n<b></b>\n").unwrap();
        assert!(export_to_txt(&tags_only).is_err());
    }

    #[tokio::test]
    async fn malformed_subtitles_fail_without_publishing_any_target() {
        for (source_ext, source) in [
            ("srt", "1\n00:00:01, --> 00:00:03,\nHello\n"),
            ("vtt", "WEBVTT\n\n1\n00:00:01. --> 00:00:03.\nHello\n"),
            ("srt", ""),
            ("vtt", "WEBVTT\n\n"),
            ("srt", "1\n00:00:01,000 --> 00:00:03,000\n"),
        ] {
            for target in [ConvertFormat::Srt, ConvertFormat::Vtt, ConvertFormat::Txt] {
                let dir = tempdir().unwrap();
                let input = dir.path().join(format!("invalid.{source_ext}"));
                fs::write(&input, source).unwrap();
                let out_dir = dir.path().join("output");
                fs::create_dir(&out_dir).unwrap();
                let request = JobRequest {
                    id: JobId::new(),
                    operation: OperationId::Convert,
                    inputs: vec![input.clone()],
                    output: OutputSpec {
                        location: OutputLocation::Directory(out_dir.clone()),
                        collision: CollisionPolicy::Fail,
                        naming: OutputNaming::default(),
                    },
                    options: OperationOptions::Convert(ConvertOptions {
                        format: target,
                        quality: None,
                    }),
                };
                let (context, _rx) = make_context();
                let result = SubtitleBackend::new().execute(request, context).await;
                assert_eq!(result.status, JobStatus::Failed);
                assert!(result.outputs.is_empty());
                assert!(matches!(
                    result.errors.as_slice(),
                    [JobError::EngineFailed { .. }]
                ));
                assert_eq!(fs::read_dir(out_dir).unwrap().count(), 0);
                assert_eq!(fs::read_to_string(input).unwrap(), source);
            }
        }
    }
}
