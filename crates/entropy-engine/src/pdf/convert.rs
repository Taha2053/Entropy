use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, ConvertOptions, JobError, JobProgress, JobRequest,
};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use image::GenericImageView;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

use crate::bundle::EngineKind;
use crate::output::OutputTransaction;
use crate::process::{ProcessRunner, ProcessSpec};
use crate::scheduler::JobContext;

use super::PdfBackend;
use super::paths::{create_output_transaction, paths_refer_to_same_file, resolve_output_path};
use super::validation::PdfOutputValidator;
use super::worker::validate_and_load_pdf;

/// Check whether a path represents an image by extension.
pub(super) fn is_image_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        matches!(
            ext_lower.as_str(),
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "bmp"
                | "tiff"
                | "tif"
                | "avif"
                | "heic"
                | "heif"
                | "svg"
        )
    } else {
        false
    }
}
/// Map target ConvertFormat to file extension.
fn format_to_extension(fmt: ConvertFormat) -> &'static str {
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

/// Convert multiple image files into a single multi-page PDF document.
pub fn images_to_pdf(
    image_paths: &[PathBuf],
    runner: Option<&ProcessRunner>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<Document, JobError> {
    if image_paths.is_empty() {
        return Err(JobError::InvalidRequest {
            message: "no images provided to convert to PDF".to_string(),
        });
    }

    let mut doc = Document::with_version("1.5");
    let catalog_id = (1, 0);
    let pages_id = (2, 0);
    doc.max_id = 2;

    let mut page_refs = Vec::new();

    for img_path in image_paths {
        if !img_path.exists() {
            return Err(JobError::InputNotFound {
                path: img_path.clone(),
            });
        }
        let dynamic_img =
            crate::image_backend::load_image_with_limits(img_path, runner, cancellation)?;
        let (width, height) = dynamic_img.dimensions();
        let rgb_img = dynamic_img.to_rgb8();
        let raw_bytes = rgb_img.into_raw();

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&raw_bytes)
            .map_err(|e| JobError::EngineFailed {
                message: format!("flate encode failed: {e}"),
            })?;
        let compressed = encoder.finish().map_err(|e| JobError::EngineFailed {
            message: format!("flate finish failed: {e}"),
        })?;

        let stream_dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width as i64,
            "Height" => height as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        };
        let image_stream = Stream::new(stream_dict, compressed);
        let img_xobject_id = doc.add_object(image_stream);

        let content_str = format!("q {width} 0 0 {height} 0 0 cm /Im1 Do Q\n");
        let content_stream = Stream::new(Dictionary::new(), content_str.into_bytes());
        let content_id = doc.add_object(content_stream);

        let res_id = doc.add_object(dictionary! {
            "XObject" => dictionary! {
                "Im1" => img_xobject_id,
            },
        });

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), (width as i64).into(), (height as i64).into()],
            "Contents" => content_id,
            "Resources" => res_id,
        });

        page_refs.push(Object::Reference(page_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_refs.clone(),
        "Count" => page_refs.len() as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog_dict = dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    };
    doc.objects
        .insert(catalog_id, Object::Dictionary(catalog_dict));
    doc.trailer.set("Root", catalog_id);

    Ok(doc)
}

impl PdfBackend {
    pub(super) async fn execute_convert(
        &self,
        request: &JobRequest,
        options: &ConvertOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if options.format == ConvertFormat::Pdf {
            // Images to PDF conversion
            let mut doc = match images_to_pdf(
                &request.inputs,
                self.runner.as_deref(),
                &context.cancellation,
            ) {
                Ok(d) => d,
                Err(e) => {
                    errors.push(e);
                    return;
                }
            };

            let dest = match resolve_output_path(
                &request.inputs[0],
                &request.output,
                Some("pdf"),
                Some("converted"),
            ) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    return;
                }
            };

            let is_any_input = request
                .inputs
                .iter()
                .any(|in_p| paths_refer_to_same_file(&dest, in_p));
            if dest.exists() || is_any_input {
                match request.output.collision {
                    CollisionPolicy::Fail | CollisionPolicy::Skip => {
                        errors.push(JobError::OutputCollision { path: dest });
                        return;
                    }
                    CollisionPolicy::AutoRename => {}
                }
            }

            let mut tx = match if is_any_input
                && request.output.collision == CollisionPolicy::AutoRename
            {
                OutputTransaction::new(&dest, CollisionPolicy::AutoRename).map_err(JobError::from)
            } else {
                OutputTransaction::new_with_source(
                    &dest,
                    &request.inputs[0],
                    request.output.collision,
                )
                .map_err(JobError::from)
            } {
                Ok(tx) => tx,
                Err(e) => {
                    errors.push(e);
                    return;
                }
            };

            if let Err(e) = doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save converted PDF: {e}"),
                });
                return;
            }

            let validator = PdfOutputValidator::new().with_pages(request.inputs.len());
            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        } else if options.format.is_image() {
            // PDF render to images via Ghostscript
            let has_gs = self
                .runner
                .as_ref()
                .map(|r| r.bundle().path(EngineKind::Ghostscript).is_ok())
                .unwrap_or(false);

            if !has_gs {
                errors.push(JobError::EngineNotAvailable {
                    operation: OperationId::Convert,
                });
                return;
            }

            let runner = self.runner.as_ref().unwrap();
            let target_ext = format_to_extension(options.format);
            let gs_device = match options.format {
                ConvertFormat::Png => "png16m",
                ConvertFormat::Jpeg => "jpeg",
                _ => "png16m",
            };

            for (idx, input) in request.inputs.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }

                let dest = match resolve_output_path(input, &request.output, Some(target_ext), None)
                {
                    Ok(p) => p,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let parent_dir = dest.parent().unwrap_or(Path::new("."));
                let stage_dir =
                    match crate::secure_fs::private_tempdir_in(parent_dir, ".entropy-render-") {
                        Ok(d) => d,
                        Err(e) => {
                            errors.push(JobError::EngineFailed {
                                message: format!("failed creating staging directory: {e}"),
                            });
                            continue;
                        }
                    };

                let pattern = stage_dir.path().join(format!("page-%03d.{target_ext}"));
                let out_arg = format!("-sOutputFile={}", pattern.display());
                let spec = ProcessSpec::new(
                    EngineKind::Ghostscript,
                    vec![
                        OsString::from(format!("-sDEVICE={gs_device}")),
                        OsString::from("-r300"), // High-resolution 300 DPI print quality
                        OsString::from("-dNOPAUSE"),
                        OsString::from("-dQUIET"),
                        OsString::from("-dBATCH"),
                        OsString::from(out_arg),
                        input.as_os_str().to_os_string(),
                    ],
                );

                match runner.run(spec, context.cancellation.clone(), None).await {
                    Ok(output) => {
                        if !output.success() {
                            errors.push(JobError::EngineFailed {
                                message: format!(
                                    "ghostscript render failed: {}",
                                    output.stderr_string_lossy()
                                ),
                            });
                            continue;
                        }
                    }
                    Err(e) => {
                        errors.push(e.into());
                        continue;
                    }
                }

                // Find all rendered page images in stage_dir
                let mut rendered_pages: Vec<PathBuf> = match fs::read_dir(stage_dir.path()) {
                    Ok(entries) => entries
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| p.is_file())
                        .collect(),
                    Err(e) => {
                        errors.push(JobError::EngineFailed {
                            message: format!("failed to read rendered page outputs: {e}"),
                        });
                        continue;
                    }
                };
                rendered_pages.sort();

                if rendered_pages.is_empty() {
                    errors.push(JobError::EngineFailed {
                        message: format!(
                            "ghostscript produced no output images for {}",
                            input.display()
                        ),
                    });
                    continue;
                }

                if rendered_pages.len() == 1 {
                    let mut tx =
                        match create_output_transaction(&dest, input, request.output.collision) {
                            Ok(tx) => tx,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        };
                    if fs::rename(&rendered_pages[0], tx.staging_path()).is_err() {
                        let _ = fs::copy(&rendered_pages[0], tx.staging_path());
                    }
                    match tx.commit(&crate::output::NonEmptyValidator) {
                        Ok(published) => outputs.push(published),
                        Err(e) => errors.push(e.into()),
                    }
                } else {
                    let base_stem = dest
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("document");

                    for (p_idx, page_file) in rendered_pages.iter().enumerate() {
                        let page_dest = parent_dir.join(format!(
                            "{}_page_{}.{}",
                            base_stem,
                            p_idx + 1,
                            target_ext
                        ));
                        let mut tx = match create_output_transaction(
                            &page_dest,
                            input,
                            request.output.collision,
                        ) {
                            Ok(tx) => tx,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        };
                        if fs::rename(page_file, tx.staging_path()).is_err() {
                            let _ = fs::copy(page_file, tx.staging_path());
                        }
                        match tx.commit(&crate::output::NonEmptyValidator) {
                            Ok(published) => outputs.push(published),
                            Err(e) => errors.push(e.into()),
                        }
                    }
                }

                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((idx + 1) as f64) / (request.inputs.len() as f64),
                    current_item: None,
                });
            }
        } else if matches!(options.format, ConvertFormat::Pptx | ConvertFormat::Docx) {
            let Some(runner) = self.runner.as_ref() else {
                errors.push(JobError::EngineNotAvailable {
                    operation: OperationId::Convert,
                });
                return;
            };
            let format = match options.format {
                ConvertFormat::Pptx => crate::office::PdfOfficeFormat::Pptx,
                ConvertFormat::Docx => crate::office::PdfOfficeFormat::Docx,
                _ => return,
            };
            let renderer = crate::office::OfficeRenderer::new(runner.clone());
            for (idx, input) in request.inputs.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }
                let dest = match resolve_output_path(
                    input,
                    &request.output,
                    Some(format_to_extension(options.format)),
                    None,
                ) {
                    Ok(path) => path,
                    Err(error) => {
                        errors.push(error);
                        continue;
                    }
                };
                let mut tx = match create_output_transaction(&dest, input, request.output.collision)
                {
                    Ok(transaction) => transaction,
                    Err(error) => {
                        errors.push(error);
                        continue;
                    }
                };
                if let Err(error) = renderer
                    .export_pdf(
                        input,
                        tx.staging_path(),
                        format,
                        context.cancellation.clone(),
                    )
                    .await
                {
                    errors.push(error);
                    continue;
                }
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }
                // Native re-import and bounded PDF page-count validation have
                // already succeeded; publication remains no-replace.
                match tx
                    .commit_cancellable(&crate::output::NonEmptyValidator, &context.cancellation)
                {
                    Ok(published) => outputs.push(published),
                    Err(error) => errors.push(error.into()),
                }
                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((idx + 1) as f64) / (request.inputs.len() as f64),
                    current_item: None,
                });
            }
        } else if options.format.is_document() {
            let target_ext = format_to_extension(options.format);
            for (idx, input) in request.inputs.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }

                let dest = match resolve_output_path(input, &request.output, Some(target_ext), None)
                {
                    Ok(p) => p,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let mut tx = match create_output_transaction(&dest, input, request.output.collision)
                {
                    Ok(tx) => tx,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let doc = match validate_and_load_pdf(input) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                let pages = doc.get_pages();
                let mut page_texts = Vec::with_capacity(pages.len());
                let mut sorted_keys: Vec<_> = pages.keys().copied().collect();
                sorted_keys.sort();
                let mut extraction_failed = false;
                for page_num in sorted_keys {
                    match doc.extract_text(&[page_num]) {
                        Ok(text) => page_texts.push(text),
                        Err(error) => {
                            errors.push(JobError::EngineFailed {
                                message: format!(
                                    "PDF text extraction failed on page {page_num}: {error}"
                                ),
                            });
                            extraction_failed = true;
                            break;
                        }
                    }
                }
                if extraction_failed {
                    continue;
                }

                let stem = input
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("document");

                let bytes = match options.format {
                    ConvertFormat::Txt => crate::document_export::export_pdf_to_txt(&page_texts),
                    ConvertFormat::Md => crate::document_export::export_pdf_to_md(&page_texts),
                    ConvertFormat::Html => {
                        crate::document_export::export_pdf_to_html(stem, &page_texts)
                    }
                    ConvertFormat::Xlsx => {
                        match crate::document_export::export_pdf_to_xlsx(&page_texts) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Ods | ConvertFormat::Csv | ConvertFormat::Tsv => {
                        match export_pdf_text_table(&page_texts, options.format) {
                            Ok(bytes) => bytes,
                            Err(error) => {
                                errors.push(error);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Epub => {
                        match crate::document_export::export_pdf_to_epub(stem, &page_texts) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    ConvertFormat::Pages => {
                        match crate::document_export::export_pdf_to_pages(stem, &page_texts) {
                            Ok(b) => b,
                            Err(e) => {
                                errors.push(e);
                                continue;
                            }
                        }
                    }
                    _ => {
                        errors.push(JobError::UnsupportedOperation {
                            operation: OperationId::Convert,
                            path: input.clone(),
                        });
                        continue;
                    }
                };

                if let Err(e) = fs::write(tx.staging_path(), bytes) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed writing output file: {e}"),
                    });
                    continue;
                }

                match tx
                    .commit_cancellable(&crate::output::NonEmptyValidator, &context.cancellation)
                {
                    Ok(published) => outputs.push(published),
                    Err(e) => errors.push(e.into()),
                }

                context.send_progress(JobProgress {
                    completed_items: (idx + 1) as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((idx + 1) as f64) / (request.inputs.len() as f64),
                    current_item: None,
                });
            }
        } else {
            errors.push(JobError::UnsupportedOperation {
                operation: OperationId::Convert,
                path: request.inputs.first().cloned().unwrap_or_default(),
            });
        }
    }
}

fn export_pdf_text_table(pages: &[String], format: ConvertFormat) -> Result<Vec<u8>, JobError> {
    use crate::spreadsheet_backend::{CellValue, SpreadsheetData, WorksheetData};
    let mut cells = std::collections::BTreeMap::new();
    let mut row_count = 0_u32;
    let mut text_bytes = 0_usize;
    for (page_index, page) in pages.iter().enumerate() {
        if page_index > 0 {
            row_count = row_count
                .checked_add(1)
                .ok_or_else(|| JobError::InvalidRequest {
                    message: "PDF spreadsheet row count overflow".into(),
                })?;
        }
        for line in page.lines() {
            text_bytes =
                text_bytes
                    .checked_add(line.len())
                    .ok_or_else(|| JobError::InvalidRequest {
                        message: "PDF spreadsheet text size overflow".into(),
                    })?;
            if row_count >= 1_000_000 || text_bytes > 16 * 1024 * 1024 {
                return Err(JobError::InvalidRequest {
                    message: "PDF spreadsheet exceeds row or text limits".into(),
                });
            }
            cells.insert((row_count, 0), CellValue::String(line.to_owned()));
            row_count += 1;
        }
    }
    let data = SpreadsheetData {
        sheets: vec![WorksheetData {
            name: "PDF pages".into(),
            cells,
            row_count,
            column_count: 1,
        }],
    };
    match format {
        ConvertFormat::Ods => crate::spreadsheet_backend::export_to_ods(&data),
        ConvertFormat::Csv => crate::spreadsheet_backend::export_text_table(&data, ','),
        ConvertFormat::Tsv => crate::spreadsheet_backend::export_text_table(&data, '\t'),
        _ => Err(JobError::InvalidRequest {
            message: "unsupported PDF spreadsheet destination".into(),
        }),
    }
}

#[cfg(test)]
mod tests;
