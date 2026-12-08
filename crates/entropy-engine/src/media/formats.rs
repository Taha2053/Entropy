use std::path::Path;

use entropy_core::jobs::ConvertFormat;

/// Standard file extension for a given [`ConvertFormat`].
pub fn format_extension(fmt: ConvertFormat) -> &'static str {
    match fmt {
        ConvertFormat::Png => "png",
        ConvertFormat::Jpeg => "jpg",
        ConvertFormat::WebP => "webp",
        ConvertFormat::Heic => "heic",
        ConvertFormat::Avif => "avif",
        ConvertFormat::Tiff => "tiff",
        ConvertFormat::Bmp => "bmp",
        ConvertFormat::Mp4 => "mp4",
        ConvertFormat::Mov => "mov",
        ConvertFormat::Mkv => "mkv",
        ConvertFormat::Webm => "webm",
        ConvertFormat::Avi => "avi",
        ConvertFormat::Wmv => "wmv",
        ConvertFormat::Mp3 => "mp3",
        ConvertFormat::Flac => "flac",
        ConvertFormat::Ogg => "ogg",
        ConvertFormat::Wav => "wav",
        ConvertFormat::Opus => "opus",
        ConvertFormat::Aac => "m4a",
        ConvertFormat::Aiff => "aiff",
        ConvertFormat::Wma => "wma",
        ConvertFormat::Gif => "gif",
        ConvertFormat::Pdf => "pdf",
        ConvertFormat::Docx => "docx",
        ConvertFormat::Pages => "pages",
        ConvertFormat::Pptx => "pptx",
        ConvertFormat::Xlsx => "xlsx",
        ConvertFormat::Epub => "epub",
        ConvertFormat::Txt => "txt",
        ConvertFormat::Md => "md",
        ConvertFormat::Html => "html",
        ConvertFormat::Ods => "ods",
        ConvertFormat::Csv => "csv",
        ConvertFormat::Tsv => "tsv",
        ConvertFormat::Srt => "srt",
        ConvertFormat::Vtt => "vtt",
        ConvertFormat::Zip => "zip",
        ConvertFormat::Tar => "tar",
        ConvertFormat::TarGz => "tar.gz",
    }
}

/// Infer [`ConvertFormat`] from file extension.
pub fn format_from_extension(ext: &str) -> Option<ConvertFormat> {
    match ext.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" => Some(ConvertFormat::Mp4),
        "mov" | "qt" => Some(ConvertFormat::Mov),
        "mkv" => Some(ConvertFormat::Mkv),
        "webm" => Some(ConvertFormat::Webm),
        "avi" => Some(ConvertFormat::Avi),
        "wmv" => Some(ConvertFormat::Wmv),
        "gif" => Some(ConvertFormat::Gif),
        "mp3" => Some(ConvertFormat::Mp3),
        "wav" => Some(ConvertFormat::Wav),
        "flac" => Some(ConvertFormat::Flac),
        "ogg" => Some(ConvertFormat::Ogg),
        "opus" => Some(ConvertFormat::Opus),
        "aac" | "m4a" => Some(ConvertFormat::Aac),
        "aiff" | "aif" => Some(ConvertFormat::Aiff),
        "wma" => Some(ConvertFormat::Wma),
        "png" => Some(ConvertFormat::Png),
        "jpg" | "jpeg" => Some(ConvertFormat::Jpeg),
        "webp" => Some(ConvertFormat::WebP),
        "heic" | "heif" => Some(ConvertFormat::Heic),
        "avif" => Some(ConvertFormat::Avif),
        "bmp" => Some(ConvertFormat::Bmp),
        "pdf" => Some(ConvertFormat::Pdf),
        "docx" => Some(ConvertFormat::Docx),
        "pages" => Some(ConvertFormat::Pages),
        "pptx" => Some(ConvertFormat::Pptx),
        "xlsx" => Some(ConvertFormat::Xlsx),
        "epub" => Some(ConvertFormat::Epub),
        "txt" => Some(ConvertFormat::Txt),
        "md" => Some(ConvertFormat::Md),
        "ods" | "ots" => Some(ConvertFormat::Ods),
        "csv" => Some(ConvertFormat::Csv),
        "tsv" | "tab" => Some(ConvertFormat::Tsv),
        "srt" => Some(ConvertFormat::Srt),
        "vtt" => Some(ConvertFormat::Vtt),
        "zip" => Some(ConvertFormat::Zip),
        "tar" => Some(ConvertFormat::Tar),
        "tar.gz" | "tgz" => Some(ConvertFormat::TarGz),
        _ => None,
    }
}

/// Determine whether a format is handled by [`MediaBackend`](super::MediaBackend).
pub fn is_media_format(fmt: ConvertFormat) -> bool {
    fmt.is_media() || matches!(fmt, ConvertFormat::Gif)
}

/// Check whether a path has a media extension.
pub fn has_media_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(format_from_extension)
        .map(is_media_format)
        .unwrap_or(false)
}

/// Check whether the probe format name contains the expected container tokens.
pub fn matches_container(format_name: &str, expected: ConvertFormat) -> bool {
    let lower = format_name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split(',').map(|s| s.trim()).collect();
    match expected {
        ConvertFormat::Mp4 => {
            tokens.contains(&"mp4")
                || tokens.contains(&"mov")
                || tokens.contains(&"m4a")
                || tokens.contains(&"3gp")
        }
        ConvertFormat::Mov => {
            tokens.contains(&"mov")
                || tokens.contains(&"mp4")
                || tokens.contains(&"m4a")
                || tokens.contains(&"3gp")
        }
        ConvertFormat::Mkv => tokens.contains(&"matroska"),
        ConvertFormat::Webm => {
            tokens.contains(&"webm")
                || tokens.contains(&"matroska")
                || lower.contains("webm")
                || lower.contains("matroska")
        }
        ConvertFormat::Avi => tokens.contains(&"avi"),
        ConvertFormat::Wmv => tokens.contains(&"asf"),
        ConvertFormat::Gif => tokens.contains(&"gif"),
        ConvertFormat::Mp3 => tokens.contains(&"mp3"),
        ConvertFormat::Wav => tokens.contains(&"wav"),
        ConvertFormat::Flac => tokens.contains(&"flac"),
        ConvertFormat::Ogg => tokens.contains(&"ogg"),
        ConvertFormat::Opus => tokens.contains(&"ogg") || tokens.contains(&"opus"),
        ConvertFormat::Aac => {
            tokens.contains(&"ipod")
                || tokens.contains(&"m4a")
                || tokens.contains(&"mov")
                || tokens.contains(&"mp4")
                || tokens.contains(&"aac")
                || tokens.contains(&"adts")
        }
        ConvertFormat::Aiff => tokens.contains(&"aiff"),
        ConvertFormat::Wma => tokens.contains(&"asf"),
        ConvertFormat::Png => tokens.contains(&"png_pipe") || tokens.contains(&"image2"),
        ConvertFormat::Jpeg => tokens.contains(&"image2") || tokens.contains(&"jpeg_pipe"),
        ConvertFormat::WebP => tokens.contains(&"webp") || tokens.contains(&"image2"),
        _ => true,
    }
}

pub(super) fn muxer_name(format: ConvertFormat) -> Option<&'static str> {
    match format {
        ConvertFormat::Mp4 => Some("mp4"),
        ConvertFormat::Mov => Some("mov"),
        ConvertFormat::Mkv => Some("matroska"),
        ConvertFormat::Webm => Some("webm"),
        ConvertFormat::Avi => Some("avi"),
        ConvertFormat::Wmv => Some("asf"),
        ConvertFormat::Gif => Some("gif"),
        ConvertFormat::Mp3 => Some("mp3"),
        ConvertFormat::Flac => Some("flac"),
        ConvertFormat::Ogg => Some("ogg"),
        ConvertFormat::Wav => Some("wav"),
        ConvertFormat::Opus => Some("opus"),
        ConvertFormat::Aac => Some("ipod"),
        ConvertFormat::Aiff => Some("aiff"),
        ConvertFormat::Wma => Some("asf"),
        ConvertFormat::Png
        | ConvertFormat::Jpeg
        | ConvertFormat::WebP
        | ConvertFormat::Heic
        | ConvertFormat::Avif
        | ConvertFormat::Tiff
        | ConvertFormat::Bmp => Some("image2"),
        ConvertFormat::Pdf
        | ConvertFormat::Docx
        | ConvertFormat::Pages
        | ConvertFormat::Pptx
        | ConvertFormat::Xlsx
        | ConvertFormat::Epub
        | ConvertFormat::Txt
        | ConvertFormat::Md
        | ConvertFormat::Ods
        | ConvertFormat::Csv
        | ConvertFormat::Tsv
        | ConvertFormat::Html
        | ConvertFormat::Srt
        | ConvertFormat::Vtt
        | ConvertFormat::Zip
        | ConvertFormat::Tar
        | ConvertFormat::TarGz => None,
    }
}

#[cfg(test)]
mod tests;
