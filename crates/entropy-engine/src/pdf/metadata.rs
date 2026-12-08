use std::path::{Path, PathBuf};

use entropy_core::jobs::{JobError, JobProgress, JobRequest, OutputLocation};
use lopdf::Document;

use crate::output::OutputTransaction;
use crate::scheduler::JobContext;

use super::PdfBackend;
use super::pages::find_inherited_attribute;
use super::paths::{create_output_transaction, resolve_output_path};
use super::validation::PdfOutputValidator;
use super::worker::validate_and_load_pdf;

/// Per-document inspection data published as the Inspect JSON report.
#[derive(Debug, serde::Serialize)]
struct PdfInspectReport {
    path: PathBuf,
    pdf_version: String,
    page_count: usize,
    pages: Vec<PdfInspectPage>,
}

#[derive(Debug, serde::Serialize)]
struct PdfInspectPage {
    number: u32,
    /// MediaBox width/height in PDF points, before `/Rotate`.
    width_pt: Option<f32>,
    height_pt: Option<f32>,
    rotation: i64,
}

impl PdfInspectReport {
    fn from_document(path: &Path, doc: &Document) -> Self {
        let pages = doc
            .get_pages()
            .into_iter()
            .map(|(number, page_id)| {
                let size = find_inherited_attribute(doc, page_id, b"MediaBox")
                    .ok()
                    .and_then(|object| {
                        let values = object.as_array().ok()?;
                        let coordinates: Vec<f32> = values
                            .iter()
                            .map(|value| value.as_float().ok())
                            .collect::<Option<_>>()?;
                        let [x0, y0, x1, y1] = coordinates.as_slice() else {
                            return None;
                        };
                        Some(((x1 - x0).abs(), (y1 - y0).abs()))
                    });
                let rotation = find_inherited_attribute(doc, page_id, b"Rotate")
                    .ok()
                    .and_then(|object| object.as_i64().ok())
                    .unwrap_or(0);
                PdfInspectPage {
                    number,
                    width_pt: size.map(|(width, _)| width),
                    height_pt: size.map(|(_, height)| height),
                    rotation,
                }
            })
            .collect::<Vec<_>>();
        Self {
            path: path.to_path_buf(),
            pdf_version: doc.version.clone(),
            page_count: pages.len(),
            pages,
        }
    }
}

/// Publish one JSON inspection report for the whole request.
pub(crate) fn publish_inspect_report<T: serde::Serialize + ?Sized>(
    request: &JobRequest,
    report: &T,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Result<PathBuf, JobError> {
    let directory = match &request.output.location {
        OutputLocation::Directory(directory) => directory.clone(),
        OutputLocation::SameDirectory => request
            .inputs
            .first()
            .and_then(|input| input.parent())
            .ok_or_else(|| JobError::InvalidRequest {
                message: "inspection input has no parent directory".into(),
            })?
            .to_path_buf(),
    };
    let destination = directory.join(format!("entropy-inspect-{}.json", request.id));
    OutputTransaction::new(destination, request.output.collision)
        .and_then(|mut transaction| transaction.commit_json_report(report, cancellation))
        .map_err(JobError::from)
}

/// Encode a PDF text string: PDFDocEncoding-compatible ASCII as a literal,
/// anything else as UTF-16BE with a byte-order mark.
fn pdf_text(value: &str) -> lopdf::Object {
    let bytes = if value.is_ascii() {
        value.as_bytes().to_vec()
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        bytes.extend(value.encode_utf16().flat_map(u16::to_be_bytes));
        bytes
    };
    lopdf::Object::String(bytes, lopdf::StringFormat::Literal)
}

fn pdf_text_value(object: &lopdf::Object) -> Option<String> {
    let lopdf::Object::String(bytes, _) = object else {
        return None;
    };
    Some(if let [0xFE, 0xFF, rest @ ..] = bytes.as_slice() {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        bytes.iter().map(|&b| char::from(b)).collect()
    })
}

type FieldAccess = fn(&entropy_core::jobs::MetadataFields) -> &Option<String>;

const PDF_INFO_KEYS: [(&[u8], FieldAccess); 3] = [
    (b"Title", |f| &f.title),
    (b"Author", |f| &f.author),
    (b"Subject", |f| &f.description),
];

/// Current Title/Author/Subject, for prefilling the editor.
pub fn read_pdf_metadata(path: &Path) -> entropy_core::jobs::MetadataFields {
    let mut fields = entropy_core::jobs::MetadataFields::default();
    let Ok(doc) = validate_and_load_pdf(path) else {
        return fields;
    };
    let info = doc.trailer.get(b"Info").ok().and_then(|o| match o {
        lopdf::Object::Reference(id) => doc.get_dictionary(*id).ok(),
        lopdf::Object::Dictionary(d) => Some(d),
        _ => None,
    });
    if let Some(info) = info {
        let get = |key: &[u8]| info.get(key).ok().and_then(pdf_text_value);
        fields.title = get(b"Title");
        fields.author = get(b"Author");
        fields.description = get(b"Subject");
    }
    fields
}

/// Set or clear Title/Author/Subject in the document information dictionary.
pub fn edit_metadata_doc(doc: &mut Document, fields: &entropy_core::jobs::MetadataFields) {
    let id = match doc.trailer.get(b"Info") {
        Ok(lopdf::Object::Reference(id)) => *id,
        _ => {
            let id = doc.add_object(lopdf::Dictionary::new());
            doc.trailer.set("Info", lopdf::Object::Reference(id));
            id
        }
    };
    if let Ok(info) = doc.get_dictionary_mut(id) {
        for (key, field) in PDF_INFO_KEYS {
            match field(fields) {
                Some(v) if v.is_empty() => {
                    info.remove(key);
                }
                Some(v) => info.set(key, pdf_text(v)),
                None => {}
            }
        }
    }
}

/// Strip document information dictionary and XMP metadata stream.
pub fn remove_metadata_doc(doc: &mut Document) -> Result<(), JobError> {
    doc.trailer.remove(b"Info");
    if let Ok(catalog) = doc.catalog_mut() {
        catalog.remove(b"Metadata");
        catalog.remove(b"PieceInfo");
    }
    let pages = doc.get_pages();
    for &page_id in pages.values() {
        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            page_dict.remove(b"PieceInfo");
            page_dict.remove(b"Metadata");
        }
    }
    doc.prune_objects();
    Ok(())
}

impl PdfBackend {
    pub(super) async fn execute_remove_metadata(
        &self,
        request: &JobRequest,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        let total = request.inputs.len() as u64;

        for (idx, input) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }

            context.send_progress(JobProgress {
                completed_items: idx as u64,
                total_items: total,
                fraction: (idx as f64) / (total as f64),
                current_item: input.file_name().map(|s| s.to_string_lossy().into_owned()),
            });

            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let expected_pages = doc.get_pages().len();
            if let Err(e) = remove_metadata_doc(&mut doc) {
                errors.push(e);
                continue;
            }

            let dest = match resolve_output_path(input, &request.output, Some("pdf"), None) {
                Ok(p) => p,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let mut tx = match create_output_transaction(&dest, input, request.output.collision) {
                Ok(tx) => tx,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            if let Err(e) = doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save sanitized PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new()
                .with_pages(expected_pages)
                .with_info_absent(true);

            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        }
    }

    pub(super) async fn execute_edit_metadata(
        &self,
        request: &JobRequest,
        fields: &entropy_core::jobs::MetadataFields,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        for input in &request.inputs {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }
            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            let expected_pages = doc.get_pages().len();
            edit_metadata_doc(&mut doc, fields);
            let result = resolve_output_path(input, &request.output, Some("pdf"), None)
                .and_then(|dest| create_output_transaction(&dest, input, request.output.collision))
                .and_then(|mut tx| {
                    doc.save(tx.staging_path())
                        .map_err(|e| JobError::EngineFailed {
                            message: format!("failed to save PDF: {e}"),
                        })?;
                    tx.commit(&PdfOutputValidator::new().with_pages(expected_pages))
                        .map_err(JobError::from)
                });
            match result {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e),
            }
        }
    }

    pub(super) async fn execute_inspect(
        &self,
        request: &JobRequest,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        let total = request.inputs.len() as u64;
        let mut reports = Vec::with_capacity(request.inputs.len());

        for (idx, input) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }

            context.send_progress(JobProgress {
                completed_items: idx as u64,
                total_items: total,
                fraction: (idx as f64) / (total as f64),
                current_item: input.file_name().map(|s| s.to_string_lossy().into_owned()),
            });

            match validate_and_load_pdf(input) {
                Ok(doc) => reports.push(PdfInspectReport::from_document(input, &doc)),
                Err(e) => errors.push(e),
            }
        }
        if !errors.is_empty() {
            return;
        }
        match publish_inspect_report(request, &reports, &context.cancellation) {
            Ok(path) => outputs.push(path),
            Err(error) => errors.push(error),
        }
    }
}

#[cfg(test)]
mod tests;
