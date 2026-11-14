// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed operation configuration dialog.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use entropy_core::capabilities::OperationId;
use entropy_core::detection::{DetectedFile, FileKind};
use entropy_core::jobs::{
    ArchiveFormat, ChangeBitrateOptions, CollisionPolicy, CompressOptions, CompressionMode,
    ConvertFormat, ConvertOptions, CreateArchiveOptions, CropOptions, ExtractArchiveOptions,
    ExtractFramesOptions, ExtractPagesOptions, JobId, JobRequest, MAX_SELECTED_PAGES,
    MediaCompressOptions, MediaConvertOptions, MediaEncodingOptions, MediaPreset, OperationOptions,
    OutputNaming, OutputSpec, PageRange, RenameOptions, ResizeOptions, RotateAngle, RotateOptions,
    SplitOptions, TrimOptions, validate_request,
};

use crate::app::operation_label;

#[derive(Clone)]
struct Choice {
    widget: gtk::DropDown,
    labels: gtk::StringList,
    ids: Rc<RefCell<Vec<String>>>,
}

impl Choice {
    fn new() -> Self {
        let labels = gtk::StringList::new(&[]);
        Self {
            widget: gtk::DropDown::builder().model(&labels).build(),
            labels,
            ids: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn append(&self, id: &str, label: &str) {
        self.ids.borrow_mut().push(id.to_string());
        self.labels.append(label);
    }

    fn set_active_id(&self, id: &str) {
        if let Some(index) = self
            .ids
            .borrow()
            .iter()
            .position(|candidate| candidate == id)
        {
            self.widget.set_selected(index as u32);
        }
    }

    fn active_id(&self) -> Option<String> {
        self.ids
            .borrow()
            .get(self.widget.selected() as usize)
            .cloned()
    }
}

#[derive(Clone)]
struct Controls {
    format: Choice,
    preset: Choice,
    value_a: gtk::SpinButton,
    value_b: gtk::SpinButton,
    value_c: gtk::SpinButton,
    value_d: gtk::SpinButton,
    choice: Choice,
    text: gtk::Entry,
    lossy: gtk::CheckButton,
    suffix: gtk::Entry,
    collision: Choice,
    error: gtk::Label,
}

fn spin(max: f64, value: f64) -> gtk::SpinButton {
    let input = gtk::SpinButton::with_range(0.0, max, 1.0);
    input.set_value(value);
    input
}

fn append_row(container: &gtk::Box, title: &str, widget: &impl IsA<gtk::Widget>) {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    row.append(
        &gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    row.append(widget);
    container.append(&row);
}

fn add_format(combo: &Choice, id: &str, label: &str) {
    combo.append(id, label);
}

fn populate_formats(combo: &Choice, kind: FileKind) {
    match kind {
        FileKind::Image => {
            for (id, label) in [
                ("jpeg", "JPG"),
                ("png", "PNG"),
                ("webp", "WebP"),
                ("heic", "HEIC"),
                ("tiff", "TIFF"),
                ("avif", "AVIF"),
                ("bmp", "BMP"),
                ("pdf", "PDF"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("webp");
        }
        FileKind::Video => {
            for (id, label) in [
                ("mp4", "MP4"),
                ("mov", "QuickTime MOV"),
                ("mkv", "Matroska"),
                ("webm", "WebM"),
                ("avi", "AVI"),
                ("wmv", "WMV"),
                ("gif", "GIF"),
                ("mp3", "Extract MP3"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("mp4");
        }
        FileKind::Audio => {
            for (id, label) in [
                ("mp3", "MP3"),
                ("m4a", "M4A"),
                ("wav", "WAV"),
                ("flac", "FLAC"),
                ("ogg", "OGG"),
                ("opus", "Opus"),
                ("aiff", "AIFF"),
                ("wma", "WMA"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("mp3");
        }
        FileKind::Pdf => {
            for (id, label) in [
                ("docx", "Microsoft Word (DOCX)"),
                ("pages", "Apple Pages (PAGES)"),
                ("pptx", "PowerPoint (PPTX)"),
                ("xlsx", "Excel (XLSX)"),
                ("jpeg", "JPG (300 DPI)"),
                ("png", "PNG (300 DPI)"),
                ("epub", "EPUB eBook"),
                ("txt", "Plain Text (TXT)"),
                ("md", "Markdown (MD)"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("docx");
        }
        FileKind::Document => {
            for (id, label) in [
                ("docx", "Microsoft Word (DOCX)"),
                ("pages", "Apple Pages (PAGES)"),
                ("md", "Markdown (MD)"),
                ("txt", "Plain Text (TXT)"),
                ("epub", "EPUB eBook"),
                ("html", "HTML Document"),
                ("pdf", "PDF Document"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("docx");
        }
        FileKind::Slide => {
            for (id, label) in [("pdf", "PDF Document"), ("jpeg", "JPG"), ("png", "PNG")] {
                add_format(combo, id, label);
            }
            combo.set_active_id("pdf");
        }
        FileKind::Spreadsheet => {
            for (id, label) in [
                ("xlsx", "Microsoft Excel (XLSX)"),
                ("ods", "OpenDocument Spreadsheet (ODS)"),
                ("csv", "Comma-Separated Values (CSV)"),
                ("tsv", "Tab-Separated Values (TSV)"),
                ("pdf", "PDF Document"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("xlsx");
        }
        FileKind::Subtitle => {
            for (id, label) in [
                ("srt", "SubRip Subtitle (SRT)"),
                ("vtt", "WebVTT Subtitle (VTT)"),
                ("txt", "Plain Text Transcript (TXT)"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("srt");
        }
        FileKind::Archive => {
            for (id, label) in [
                ("zip", "ZIP Archive (.zip)"),
                ("tar", "TAR Archive (.tar)"),
                ("targz", "GZIP Tarball (.tar.gz)"),
            ] {
                add_format(combo, id, label);
            }
            combo.set_active_id("zip");
        }
        _ => {}
    }
}

fn selected_format(combo: &Choice) -> Result<ConvertFormat, String> {
    match combo.active_id().as_deref() {
        Some("png") => Ok(ConvertFormat::Png),
        Some("jpeg") => Ok(ConvertFormat::Jpeg),
        Some("webp") => Ok(ConvertFormat::WebP),
        Some("heic") => Ok(ConvertFormat::Heic),
        Some("avif") => Ok(ConvertFormat::Avif),
        Some("tiff") => Ok(ConvertFormat::Tiff),
        Some("bmp") => Ok(ConvertFormat::Bmp),
        Some("mp4") => Ok(ConvertFormat::Mp4),
        Some("mov") | Some("qt") => Ok(ConvertFormat::Mov),
        Some("mkv") => Ok(ConvertFormat::Mkv),
        Some("webm") => Ok(ConvertFormat::Webm),
        Some("avi") => Ok(ConvertFormat::Avi),
        Some("wmv") => Ok(ConvertFormat::Wmv),
        Some("mp3") => Ok(ConvertFormat::Mp3),
        Some("wav") => Ok(ConvertFormat::Wav),
        Some("flac") => Ok(ConvertFormat::Flac),
        Some("ogg") => Ok(ConvertFormat::Ogg),
        Some("opus") => Ok(ConvertFormat::Opus),
        Some("m4a") | Some("aac") => Ok(ConvertFormat::Aac),
        Some("aiff") => Ok(ConvertFormat::Aiff),
        Some("wma") => Ok(ConvertFormat::Wma),
        Some("gif") => Ok(ConvertFormat::Gif),
        Some("pdf") => Ok(ConvertFormat::Pdf),
        Some("docx") => Ok(ConvertFormat::Docx),
        Some("pages") => Ok(ConvertFormat::Pages),
        Some("pptx") => Ok(ConvertFormat::Pptx),
        Some("xlsx") => Ok(ConvertFormat::Xlsx),
        Some("epub") => Ok(ConvertFormat::Epub),
        Some("txt") => Ok(ConvertFormat::Txt),
        Some("md") => Ok(ConvertFormat::Md),
        Some("html") | Some("htm") => Ok(ConvertFormat::Html),
        Some("ods") => Ok(ConvertFormat::Ods),
        Some("csv") => Ok(ConvertFormat::Csv),
        Some("tsv") => Ok(ConvertFormat::Tsv),
        Some("srt") => Ok(ConvertFormat::Srt),
        Some("vtt") => Ok(ConvertFormat::Vtt),
        Some("zip") => Ok(ConvertFormat::Zip),
        Some("tar") => Ok(ConvertFormat::Tar),
        Some("targz") | Some("gz") => Ok(ConvertFormat::TarGz),
        _ => Err("Choose an output format".into()),
    }
}

fn selected_preset(combo: &Choice) -> MediaPreset {
    match combo.active_id().as_deref() {
        Some("high") => MediaPreset::HighQuality,
        Some("small") => MediaPreset::SmallFile,
        Some("web") => MediaPreset::WebOptimized,
        Some("custom") => MediaPreset::Custom,
        _ => MediaPreset::Balanced,
    }
}

fn positive(spin: &gtk::SpinButton, name: &str) -> Result<u32, String> {
    let value = spin.value_as_int();
    if value <= 0 {
        Err(format!("{name} must be greater than zero"))
    } else {
        Ok(value as u32)
    }
}

fn expand_page_ranges(value: &str) -> Result<Vec<u32>, String> {
    let ranges = parse_page_ranges(value)?;
    let count = ranges
        .iter()
        .try_fold(0u64, |total, range| {
            total.checked_add(u64::from(range.end) - u64::from(range.start) + 1)
        })
        .ok_or("Page selection is too large")?;
    if count > MAX_SELECTED_PAGES {
        return Err(format!("Select at most {MAX_SELECTED_PAGES} pages"));
    }
    let mut pages = Vec::with_capacity(count as usize);
    for range in ranges {
        pages.extend(range.start..=range.end);
    }
    Ok(pages)
}

fn custom_bitrates(kind: FileKind, video: u32, audio: u32) -> MediaEncodingOptions {
    MediaEncodingOptions {
        video_bitrate_kbps: (kind == FileKind::Video && video > 0).then_some(video),
        audio_bitrate_kbps: (audio > 0).then_some(audio),
        width: None,
        height: None,
    }
}

fn selection_supports_lossy(files: &[DetectedFile]) -> bool {
    !files.is_empty()
        && files.iter().all(|file| {
            file.kind == FileKind::Pdf
                || (file.kind == FileKind::Image
                    && matches!(
                        file.mime.as_str(),
                        "image/jpeg" | "image/webp" | "image/avif" | "image/heic" | "image/heif"
                    ))
        })
}

fn parse_page_ranges(value: &str) -> Result<Vec<PageRange>, String> {
    let mut ranges = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u32>(), b.trim().parse::<u32>()),
            None => {
                let page = part.parse::<u32>();
                (page.clone(), page)
            }
        };
        let (start, end) = (
            start.map_err(|_| "Invalid page range")?,
            end.map_err(|_| "Invalid page range")?,
        );
        if start == 0 || end < start {
            return Err("Page ranges must be 1-based and ascending".into());
        }
        ranges.push(PageRange { start, end });
    }
    if ranges.is_empty() {
        Err("Enter at least one page or range".into())
    } else {
        Ok(ranges)
    }
}

fn build_options(
    op: OperationId,
    kind: FileKind,
    c: &Controls,
    first: &DetectedFile,
) -> Result<OperationOptions, String> {
    let a = || c.value_a.value_as_int().max(0) as u32;
    let b = || c.value_b.value_as_int().max(0) as u32;
    Ok(match op {
        OperationId::Convert => {
            let format = selected_format(&c.format)?;
            if matches!(kind, FileKind::Video | FileKind::Audio) {
                let preset = selected_preset(&c.preset);
                let custom =
                    (preset == MediaPreset::Custom).then(|| custom_bitrates(kind, a(), b()));
                OperationOptions::MediaConvert(MediaConvertOptions {
                    format,
                    preset,
                    custom,
                })
            } else {
                OperationOptions::Convert(ConvertOptions {
                    format,
                    quality: c.lossy.is_active().then(|| a().clamp(1, 100) as u8),
                })
            }
        }
        OperationId::Compress => {
            if matches!(kind, FileKind::Video | FileKind::Audio) {
                let preset = selected_preset(&c.preset);
                OperationOptions::MediaCompress(MediaCompressOptions {
                    preset,
                    custom: (preset == MediaPreset::Custom)
                        .then(|| custom_bitrates(kind, a(), b())),
                })
            } else {
                let mode = if c.lossy.is_active() {
                    CompressionMode::Lossy {
                        quality: a().clamp(1, 100) as u8,
                    }
                } else {
                    CompressionMode::Lossless
                };
                OperationOptions::Compress(CompressOptions { mode })
            }
        }
        OperationId::ChangeBitrate => OperationOptions::ChangeBitrate(ChangeBitrateOptions::new(
            positive(&c.value_a, "Bitrate")?,
        )),
        OperationId::Resize => OperationOptions::Resize(ResizeOptions {
            width: (a() > 0).then(a),
            height: (b() > 0).then(b),
            maintain_aspect: c.lossy.is_active(),
        }),
        OperationId::Crop => OperationOptions::Crop(CropOptions {
            x: a(),
            y: b(),
            width: positive(&c.value_c, "Crop width")?,
            height: positive(&c.value_d, "Crop height")?,
        }),
        OperationId::Rotate => OperationOptions::Rotate(RotateOptions {
            angle: match c.choice.active_id().as_deref() {
                Some("180") => RotateAngle::Rotate180,
                Some("270") => RotateAngle::Ccw90,
                _ => RotateAngle::Cw90,
            },
        }),
        OperationId::RemoveMetadata => OperationOptions::RemoveMetadata,
        OperationId::Trim => OperationOptions::Trim(TrimOptions {
            start_ms: u64::from(a()) * 1000,
            end_ms: u64::from(positive(&c.value_b, "End time")?) * 1000,
        }),
        OperationId::ExtractAudio => OperationOptions::ExtractAudio,
        OperationId::ExtractFrames => OperationOptions::ExtractFrames(ExtractFramesOptions {
            interval_ms: u64::from(positive(&c.value_a, "Interval")?),
            max_frames: b(),
            format: selected_format(&c.format)?,
        }),
        OperationId::RemoveAudio => OperationOptions::RemoveAudio,
        OperationId::Inspect => OperationOptions::Inspect,
        OperationId::Merge => OperationOptions::Merge,
        OperationId::Split => OperationOptions::Split(SplitOptions {
            ranges: parse_page_ranges(c.text.text().as_str())?,
        }),
        OperationId::OrganizePdf => {
            return Err("Organize PDF opens in the organizer workspace".into());
        }
        OperationId::ExtractPages => OperationOptions::ExtractPages(ExtractPagesOptions {
            pages: expand_page_ranges(c.text.text().as_str())?,
        }),
        OperationId::CreateArchive => OperationOptions::CreateArchive(CreateArchiveOptions {
            format: match c.choice.active_id().as_deref() {
                Some("tar") => ArchiveFormat::Tar,
                Some("targz") => ArchiveFormat::TarGz,
                _ => ArchiveFormat::Zip,
            },
            compression_level: Some(a().min(9) as u8),
        }),
        OperationId::ExtractArchive => {
            let parent = first.path.parent().ok_or("Input has no parent directory")?;
            let stem = first
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("Input has no valid name")?;
            OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: parent.join(format!("{stem}-extracted")),
            })
        }
        OperationId::Rename => OperationOptions::Rename(RenameOptions {
            pattern: c.text.text().to_string(),
            start_number: a(),
        }),
        OperationId::FindDuplicates => OperationOptions::FindDuplicates,
    })
}

fn append_media_bitrates(
    body: &gtk::Box,
    kind: FileKind,
    preset: &Choice,
    video: &gtk::SpinButton,
    audio: &gtk::SpinButton,
) {
    if kind == FileKind::Video {
        append_row(body, "Video bitrate (kbps)", video);
    }
    append_row(body, "Audio bitrate (kbps)", audio);
    video.set_sensitive(false);
    audio.set_sensitive(false);
    let video = video.clone();
    let audio = audio.clone();
    let choice = preset.clone();
    preset.widget.connect_selected_notify(move |_| {
        let custom = selected_preset(&choice) == MediaPreset::Custom;
        video.set_sensitive(custom);
        audio.set_sensitive(custom);
    });
}

/// Present an operation-specific modal. The callback runs only for a valid typed request.
pub fn present_operation_dialog(
    parent: &adw::ApplicationWindow,
    op: OperationId,
    files: &[DetectedFile],
    output_defaults: OutputSpec,
    on_submit: impl FnOnce(JobRequest) + 'static,
    on_close: impl FnOnce() + 'static,
) {
    let Some(first) = files.first().cloned() else {
        return;
    };
    if op == OperationId::OrganizePdf {
        // Organizing is an interactive workspace, not a one-shot request.
        crate::pdf_organizer::present_pdf_organizer(
            Some(parent),
            files.iter().map(|f| f.path.clone()).collect(),
        );
        on_close();
        return;
    }
    let paths = files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
    let kind = first.kind;

    let dialog = adw::Dialog::builder()
        .title(operation_label(op))
        .content_width(440)
        .content_height(520)
        .build();
    let on_close = Rc::new(RefCell::new(Some(on_close)));
    {
        let on_close = on_close.clone();
        dialog.connect_closed(move |_| {
            if let Some(callback) = on_close.borrow_mut().take() {
                callback();
            }
        });
    }
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let cancel_button = gtk::Button::with_label("Cancel");
    let run_button = gtk::Button::builder()
        .label("Run")
        .css_classes(["suggested-action"])
        .build();
    header.pack_start(&cancel_button);
    header.pack_end(&run_button);
    toolbar.add_top_bar(&header);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let format = Choice::new();
    if op == OperationId::Convert {
        populate_formats(&format, kind);
    }
    let preset = Choice::new();
    for (id, label) in [
        ("high", "High quality"),
        ("balanced", "Balanced"),
        ("small", "Small file"),
        ("web", "Web optimized"),
        ("custom", "Custom bitrate"),
    ] {
        preset.append(id, label);
    }
    preset.set_active_id("balanced");
    let choice = Choice::new();
    let text = gtk::Entry::new();
    let lossy = gtk::CheckButton::with_label("Lossy / preserve aspect ratio");
    let value_a = spin(1_000_000.0, 85.0);
    let value_b = spin(1_000_000.0, 0.0);
    let value_c = spin(100_000.0, 512.0);
    let value_d = spin(100_000.0, 512.0);
    if matches!(op, OperationId::Convert | OperationId::Compress)
        && matches!(kind, FileKind::Video | FileKind::Audio)
    {
        value_a.set_range(0.0, 1_000_000.0);
        value_a.set_value(4000.0);
        value_b.set_range(0.0, 10_000.0);
        value_b.set_value(192.0);
    }

    match op {
        OperationId::Convert => {
            append_row(&body, "Output format", &format.widget);
            if matches!(kind, FileKind::Video | FileKind::Audio) {
                append_row(&body, "Encoding preset", &preset.widget);
                append_media_bitrates(&body, kind, &preset, &value_a, &value_b);
            } else {
                body.append(&lossy);
                append_row(&body, "Quality", &value_a);
            }
        }
        OperationId::Compress => {
            if matches!(kind, FileKind::Video | FileKind::Audio) {
                append_row(&body, "Encoding preset", &preset.widget);
                append_media_bitrates(&body, kind, &preset, &value_a, &value_b);
            } else {
                lossy.set_label(Some("Lossy compression"));
                if selection_supports_lossy(files) {
                    body.append(&lossy);
                    append_row(&body, "Lossy quality", &value_a);
                } else {
                    body.append(&gtk::Label::new(Some(
                        "Lossless compression preserves every selected file.",
                    )));
                }
            }
        }
        OperationId::ChangeBitrate => {
            value_a.set_value(192.0);
            append_row(&body, "Bitrate (kbps)", &value_a);
        }
        OperationId::Resize => {
            value_a.set_value(1280.0);
            body.append(&lossy);
            lossy.set_label(Some("Preserve aspect ratio"));
            append_row(&body, "Width (0 = auto)", &value_a);
            append_row(&body, "Height (0 = auto)", &value_b);
        }
        OperationId::Crop => {
            value_a.set_value(0.0);
            value_b.set_value(0.0);
            append_row(&body, "X", &value_a);
            append_row(&body, "Y", &value_b);
            append_row(&body, "Width", &value_c);
            append_row(&body, "Height", &value_d);
        }
        OperationId::Rotate => {
            for (id, label) in [
                ("90", "90° clockwise"),
                ("180", "180°"),
                ("270", "90° counter-clockwise"),
            ] {
                choice.append(id, label);
            }
            choice.set_active_id("90");
            append_row(&body, "Angle", &choice.widget);
        }
        OperationId::Trim => {
            value_a.set_value(0.0);
            value_b.set_value(10.0);
            append_row(&body, "Start (seconds)", &value_a);
            append_row(&body, "End (seconds)", &value_b);
        }
        OperationId::ExtractFrames => {
            value_a.set_value(1000.0);
            value_b.set_value(0.0);
            for (id, label) in [("png", "PNG"), ("jpeg", "JPEG")] {
                add_format(&format, id, label);
            }
            format.set_active_id("png");
            append_row(&body, "Interval (ms)", &value_a);
            append_row(&body, "Maximum (0 = all)", &value_b);
            append_row(&body, "Format", &format.widget);
        }
        OperationId::Split | OperationId::ExtractPages => {
            text.set_text("1");
            text.set_placeholder_text(Some("1-3, 5, 8-10"));
            append_row(&body, "Pages", &text);
        }
        OperationId::CreateArchive => {
            for (id, label) in [("zip", "ZIP"), ("targz", "TAR.GZ"), ("tar", "TAR")] {
                choice.append(id, label);
            }
            choice.set_active_id("zip");
            value_a.set_value(6.0);
            append_row(&body, "Format", &choice.widget);
            append_row(&body, "Compression level", &value_a);
        }
        OperationId::Rename => {
            text.set_text("{name}_renamed");
            value_a.set_value(1.0);
            append_row(&body, "Pattern", &text);
            append_row(&body, "Start number", &value_a);
        }
        _ => body.append(
            &gtk::Label::builder()
                .label(format!(
                    "Run {} on {} item{}?",
                    operation_label(op),
                    paths.len(),
                    if paths.len() == 1 { "" } else { "s" }
                ))
                .wrap(true)
                .build(),
        ),
    }

    let suffix = gtk::Entry::builder()
        .text(&output_defaults.naming.suffix)
        .build();
    append_row(&body, "Filename suffix", &suffix);
    let collision = Choice::new();
    collision.append("rename", "Auto-rename safely");
    collision.append("skip", "Skip existing");
    collision.append("fail", "Fail on collision");
    collision.set_active_id(match output_defaults.collision {
        CollisionPolicy::Skip => "skip",
        CollisionPolicy::Fail => "fail",
        _ => "rename",
    });
    append_row(&body, "Existing output", &collision.widget);
    let error = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .css_classes(["error"])
        .visible(false)
        .build();
    body.append(&error);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    let controls = Controls {
        format,
        preset,
        value_a,
        value_b,
        value_c,
        value_d,
        choice,
        text,
        lossy,
        suffix,
        collision,
        error,
    };
    let callback = Rc::new(RefCell::new(Some(on_submit)));
    let dialog_cancel = dialog.clone();
    cancel_button.connect_clicked(move |_| {
        dialog_cancel.close();
    });
    let dialog_run = dialog.clone();
    run_button.connect_clicked(move |_| {
        let options = match build_options(op, kind, &controls, &first) {
            Ok(value) => value,
            Err(message) => {
                controls.error.set_label(&message);
                controls.error.set_visible(true);
                return;
            }
        };
        let request = JobRequest {
            id: JobId::new(),
            operation: op,
            inputs: paths.clone(),
            output: OutputSpec {
                location: output_defaults.location.clone(),
                collision: match controls.collision.active_id().as_deref() {
                    Some("skip") => CollisionPolicy::Skip,
                    Some("fail") => CollisionPolicy::Fail,
                    _ => CollisionPolicy::AutoRename,
                },
                naming: OutputNaming {
                    prefix: output_defaults.naming.prefix.clone(),
                    suffix: controls.suffix.text().to_string(),
                    use_new_extension: true,
                },
            },
            options,
        };
        let errors = validate_request(&request);
        if !errors.is_empty() {
            controls.error.set_label(
                &errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            controls.error.set_visible(true);
            return;
        }
        on_close.borrow_mut().take();
        if let Some(callback) = callback.borrow_mut().take() {
            callback(request);
        }
        dialog_run.close();
    });
    dialog.present(Some(parent));
}
