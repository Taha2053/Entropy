// SPDX-License-Identifier: AGPL-3.0-or-later
//! Document processing backend for converting between document formats.
//!
//! Supports DOCX, PAGES, Markdown, TXT, EPUB, HTML, RTF, RTFD, and text clippings.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use entropy_core::capabilities::OperationId;
use entropy_core::detection::{FileKind, detect_file};
use entropy_core::jobs::{
    CollisionPolicy, ConvertFormat, JobError, JobProgress, JobRequest, JobResult, JobStatus,
    OperationOptions, OutputLocation, OutputSpec, validate_request,
};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::output::{NonEmptyValidator, OutputTransaction};
use crate::scheduler::{Backend, JobContext};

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

/// Convert multiple text pages into a clean PDF document using lopdf.
pub fn text_pages_to_pdf(pages: &[String]) -> Result<Document, JobError> {
    let mut doc = Document::with_version("1.5");
    let catalog_id: ObjectId = (1, 0);
    let pages_id: ObjectId = (2, 0);
    doc.max_id = 2;

    let font_dict = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    };
    let font_id = doc.add_object(font_dict);

    let mut page_refs = Vec::new();

    for page_text in pages {
        let mut content = String::from("BT\n/F1 11 Tf\n16 TL\n72 720 Td\n");
        for line in page_text.lines() {
            let sanitized = line
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)");
            content.push_str(&format!("({}) ' \n", sanitized));
        }
        content.push_str("ET\n");

        let content_stream = Stream::new(Dictionary::new(), content.into_bytes());
        let content_id = doc.add_object(content_stream);

        let resources = dictionary! {
            "Font" => dictionary! {
                "F1" => font_id,
            },
        };

        let page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()], // A4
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
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        };
        let page_obj_id = doc.add_object(page_dict);
        page_refs.push(Object::Reference(page_obj_id));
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

                if let Err(e) = fs::write(tx.staging_path(), bytes) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed writing staging file: {e}"),
                    });
                    continue;
                }
            }

            match tx.commit(&NonEmptyValidator) {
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
        assert_eq!(res1.status, JobStatus::Completed);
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
        assert_eq!(res2.status, JobStatus::Completed);
        let html2 = fs::read_to_string(&res2.outputs[0]).unwrap();
        assert!(html2.contains("Clipped text from desktop"));
    }
}
