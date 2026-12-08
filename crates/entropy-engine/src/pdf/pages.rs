use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use entropy_core::jobs::{
    CollisionPolicy, ExtractPagesOptions, JobError, JobProgress, JobRequest, RotateAngle,
    RotateOptions, SplitOptions,
};
use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};

use crate::output::OutputTransaction;
use crate::scheduler::JobContext;

use super::PdfBackend;
use super::paths::{create_output_transaction, paths_refer_to_same_file, resolve_output_path};
use super::validation::PdfOutputValidator;
use super::worker::validate_and_load_pdf;

/// Walk up `/Parent` links to locate an inheritable page attribute (e.g. MediaBox, Resources, Rotate).
pub(super) fn find_inherited_attribute(
    doc: &Document,
    page_id: ObjectId,
    key: &[u8],
) -> Result<Object, lopdf::Error> {
    let mut current_id = page_id;
    for _ in 0..32 {
        let dict = doc.get_dictionary(current_id)?;
        if let Ok(obj) = dict.get(key) {
            return Ok(obj.clone());
        }
        if let Ok(parent) = dict.get(b"Parent").and_then(Object::as_reference) {
            current_id = parent;
        } else {
            break;
        }
    }
    Err(lopdf::Error::DictKey(
        String::from_utf8_lossy(key).into_owned(),
    ))
}

/// Copy selected page graphs, sharing indirect resources once per source.
///
/// Page-tree ancestors and references to unselected pages are deliberately not
/// imported: annotations and destinations must not pull private pages into an
/// otherwise public extraction.
pub(crate) fn selected_page_document(
    selections: &[(&Document, u32, Option<i64>)],
) -> Result<Document, JobError> {
    let mut output = Document::with_version("1.5");
    let pages_id = output.new_object_id();
    let mut maps: HashMap<usize, HashMap<ObjectId, ObjectId>> = HashMap::new();
    let mut selected: HashMap<usize, HashSet<ObjectId>> = HashMap::new();
    let mut page_copies = Vec::with_capacity(selections.len());
    for &(source, number, rotation) in selections {
        let source_key = std::ptr::from_ref(source) as usize;
        let source_pages = source.get_pages();
        let id = *source_pages
            .get(&number)
            .ok_or_else(|| JobError::InvalidRequest {
                message: format!(
                    "page index {number} out of bounds for {} pages",
                    source_pages.len()
                ),
            })?;
        let target = output.new_object_id();
        maps.entry(source_key)
            .or_default()
            .entry(id)
            .or_insert(target);
        selected.entry(source_key).or_default().insert(id);
        page_copies.push((source, source_key, id, target, rotation));
    }
    let mut kids = Vec::with_capacity(page_copies.len());
    for (source, key, id, target, rotation) in page_copies {
        let mut page = source
            .get_dictionary(id)
            .map_err(pdf_structure_error)?
            .clone();
        for attribute in [b"MediaBox".as_slice(), b"CropBox", b"Resources", b"Rotate"] {
            if !page.has(attribute)
                && let Ok(value) = find_inherited_attribute(source, id, attribute)
            {
                page.set(attribute, value);
            }
        }
        page.remove(b"Parent");
        let map_ref = maps.get_mut(&key).ok_or_else(|| JobError::InvalidRequest {
            message: format!("missing map for key {key}"),
        })?;
        let selected_ref = selected.get(&key).ok_or_else(|| JobError::InvalidRequest {
            message: format!("missing selected set for key {key}"),
        })?;
        let mut page = copy_page_object(
            source,
            &mut output,
            map_ref,
            selected_ref,
            &Object::Dictionary(page),
            0,
        )?
        .as_dict()
        .map_err(pdf_structure_error)?
        .clone();
        page.set("Parent", pages_id);
        if let Some(rotation) = rotation {
            page.set("Rotate", rotation.rem_euclid(360));
        }
        output.objects.insert(target, Object::Dictionary(page));
        kids.push(Object::Reference(target));
    }
    output.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids,
        }),
    );
    let catalog = output.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    output.trailer.set("Root", catalog);
    Ok(output)
}

fn pdf_structure_error(error: lopdf::Error) -> JobError {
    JobError::InvalidRequest {
        message: format!("invalid PDF page graph: {error}"),
    }
}

fn copy_page_object(
    source: &Document,
    output: &mut Document,
    remap: &mut HashMap<ObjectId, ObjectId>,
    selected: &HashSet<ObjectId>,
    object: &Object,
    depth: usize,
) -> Result<Object, JobError> {
    if depth > 128 {
        return Err(JobError::InvalidRequest {
            message: "PDF page graph nesting limit exceeded".into(),
        });
    }
    Ok(match object {
        Object::Reference(id) => {
            if let Some(target) = remap.get(id) {
                Object::Reference(*target)
            } else {
                let value = source.get_object(*id).map_err(pdf_structure_error)?;
                let kind = value
                    .as_dict()
                    .ok()
                    .and_then(|d| d.get(b"Type").ok())
                    .and_then(|o| o.as_name().ok());
                if matches!(kind, Some(b"Pages" | b"Catalog"))
                    || (kind == Some(b"Page") && !selected.contains(id))
                {
                    Object::Null
                } else {
                    let target = output.new_object_id();
                    remap.insert(*id, target);
                    let value =
                        copy_page_object(source, output, remap, selected, value, depth + 1)?;
                    output.objects.insert(target, value);
                    Object::Reference(target)
                }
            }
        }
        Object::Array(values) => Object::Array(
            values
                .iter()
                .map(|value| copy_page_object(source, output, remap, selected, value, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Object::Dictionary(dictionary) => {
            let mut copied = Dictionary::new();
            for (key, value) in dictionary {
                copied.set(
                    key.clone(),
                    copy_page_object(source, output, remap, selected, value, depth + 1)?,
                );
            }
            Object::Dictionary(copied)
        }
        Object::Stream(stream) => {
            let dictionary = copy_page_object(
                source,
                output,
                remap,
                selected,
                &Object::Dictionary(stream.dict.clone()),
                depth + 1,
            )?;
            let mut copied = stream.clone();
            copied.dict = dictionary.as_dict().map_err(pdf_structure_error)?.clone();
            Object::Stream(copied)
        }
        value => value.clone(),
    })
}

/// Structurally merge documents without importing unreachable private objects.
pub fn merge_documents(docs: &[Document]) -> Result<Document, JobError> {
    if docs.is_empty() {
        return Err(JobError::InvalidRequest {
            message: "no documents to merge".into(),
        });
    }
    let selections: Vec<_> = docs
        .iter()
        .flat_map(|doc| {
            doc.get_pages()
                .into_keys()
                .map(move |number| (doc, number, None))
        })
        .collect();
    selected_page_document(&selections)
}

/// Extract specific pages in exact requested order into a new document.
pub fn extract_pages_doc(doc: &Document, pages_to_extract: &[u32]) -> Result<Document, JobError> {
    if pages_to_extract.is_empty() {
        return Err(JobError::InvalidRequest {
            message: "no pages specified for extraction".to_string(),
        });
    }

    let selections: Vec<_> = pages_to_extract
        .iter()
        .map(|&number| (doc, number, None))
        .collect();
    selected_page_document(&selections)
}

/// Rotate all pages in the document by the specified angle.
pub fn rotate_doc(doc: &mut Document, angle: RotateAngle) -> Result<Vec<i64>, JobError> {
    let delta_degrees = match angle {
        RotateAngle::Cw90 => 90,
        RotateAngle::Rotate180 => 180,
        RotateAngle::Ccw90 => 270,
    };
    let mut rotations = Vec::new();
    for page_id in doc.get_pages().into_values() {
        let current = find_inherited_attribute(doc, page_id, b"Rotate")
            .and_then(|value| value.as_i64())
            .unwrap_or(0);
        let rotation = (current.rem_euclid(360) + delta_degrees) % 360;
        doc.get_dictionary_mut(page_id)
            .map_err(pdf_structure_error)?
            .set("Rotate", rotation);
        rotations.push(rotation);
    }
    Ok(rotations)
}

impl PdfBackend {
    pub(super) async fn execute_merge(
        &self,
        request: &JobRequest,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if request.inputs.is_empty() {
            errors.push(JobError::InvalidRequest {
                message: "no inputs provided for merge".to_string(),
            });
            return;
        }

        let mut docs = Vec::new();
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

            match validate_and_load_pdf(input) {
                Ok(doc) => docs.push(doc),
                Err(e) => {
                    errors.push(e);
                    return;
                }
            }
        }

        let expected_pages: usize = docs.iter().map(|d| d.get_pages().len()).sum();

        let mut merged_doc = match merge_documents(&docs) {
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
            Some("merged"),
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
            OutputTransaction::new_with_source(&dest, &request.inputs[0], request.output.collision)
                .map_err(JobError::from)
        } {
            Ok(tx) => tx,
            Err(e) => {
                errors.push(e);
                return;
            }
        };

        if let Err(e) = merged_doc.save(tx.staging_path()) {
            errors.push(JobError::EngineFailed {
                message: format!("failed to save merged PDF: {e}"),
            });
            return;
        }

        let validator = PdfOutputValidator::new().with_pages(expected_pages);
        match tx.commit(&validator) {
            Ok(published) => outputs.push(published),
            Err(e) => errors.push(e.into()),
        }
    }

    pub(super) async fn execute_split(
        &self,
        request: &JobRequest,
        options: &SplitOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if options.ranges.is_empty() {
            errors.push(JobError::InvalidRequest {
                message: "no page ranges specified for split".to_string(),
            });
            return;
        }

        for (input_idx, input) in request.inputs.iter().enumerate() {
            if context.is_cancelled() {
                errors.push(JobError::Cancelled);
                return;
            }

            let doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let total_pages = doc.get_pages().len() as u32;
            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("document");

            // Validate all ranges first
            for range in &options.ranges {
                if range.start == 0 || range.start > range.end || range.end > total_pages {
                    errors.push(JobError::InvalidRequest {
                        message: format!(
                            "invalid page range {}-{} for document with {} pages",
                            range.start, range.end, total_pages
                        ),
                    });
                    return;
                }
            }

            for (range_idx, range) in options.ranges.iter().enumerate() {
                if context.is_cancelled() {
                    errors.push(JobError::Cancelled);
                    return;
                }

                let range_pages: Vec<u32> = (range.start..=range.end).collect();
                let expected_pages = range_pages.len();

                let mut split_doc = match extract_pages_doc(&doc, &range_pages) {
                    Ok(d) => d,
                    Err(e) => {
                        errors.push(e);
                        continue;
                    }
                };

                // `<original>_split_part_<n>.pdf`
                let dest = match resolve_output_path(input, &request.output, Some("pdf"), None) {
                    Ok(p) => {
                        let base = p
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(stem)
                            .to_owned();
                        p.with_file_name(format!("{base}_part_{}.pdf", range_idx + 1))
                    }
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

                if let Err(e) = split_doc.save(tx.staging_path()) {
                    errors.push(JobError::EngineFailed {
                        message: format!("failed to save split PDF: {e}"),
                    });
                    continue;
                }

                let validator = PdfOutputValidator::new().with_pages(expected_pages);
                match tx.commit(&validator) {
                    Ok(published) => outputs.push(published),
                    Err(e) => errors.push(e.into()),
                }

                context.send_progress(JobProgress {
                    completed_items: input_idx as u64,
                    total_items: request.inputs.len() as u64,
                    fraction: ((input_idx as f64)
                        + ((range_idx + 1) as f64 / options.ranges.len() as f64))
                        / (request.inputs.len() as f64),
                    current_item: dest.file_name().map(|n| n.to_string_lossy().into_owned()),
                });
            }
        }
    }

    pub(super) async fn execute_extract_pages(
        &self,
        request: &JobRequest,
        options: &ExtractPagesOptions,
        context: &JobContext,
        outputs: &mut Vec<PathBuf>,
        errors: &mut Vec<JobError>,
    ) {
        if options.pages.is_empty() {
            errors.push(JobError::InvalidRequest {
                message: "no pages specified for extraction".to_string(),
            });
            return;
        }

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

            let doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let total_pages = doc.get_pages().len() as u32;
            for &p in &options.pages {
                if p == 0 || p > total_pages {
                    errors.push(JobError::InvalidRequest {
                        message: format!(
                            "page index {p} out of bounds for document with {total_pages} pages"
                        ),
                    });
                    return;
                }
            }

            let mut extracted_doc = match extract_pages_doc(&doc, &options.pages) {
                Ok(d) => d,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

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

            if let Err(e) = extracted_doc.save(tx.staging_path()) {
                errors.push(JobError::EngineFailed {
                    message: format!("failed to save extracted PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new().with_pages(options.pages.len());
            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        }
    }

    pub(super) async fn execute_rotate(
        &self,
        request: &JobRequest,
        options: &RotateOptions,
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
            let new_rotation = match rotate_doc(&mut doc, options.angle) {
                Ok(rot) => rot,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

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
                    message: format!("failed to save rotated PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new()
                .with_pages(expected_pages)
                .with_rotations(new_rotation);

            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }
        }
    }

    pub(super) async fn execute_organize(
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

            let mut doc = match validate_and_load_pdf(input) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };

            let expected_pages = doc.get_pages().len();
            doc.prune_objects();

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
                    message: format!("failed to save organized PDF: {e}"),
                });
                continue;
            }

            let validator = PdfOutputValidator::new().with_pages(expected_pages);
            match tx.commit(&validator) {
                Ok(published) => outputs.push(published),
                Err(e) => errors.push(e.into()),
            }

            context.send_progress(JobProgress {
                completed_items: (idx + 1) as u64,
                total_items: total,
                fraction: ((idx + 1) as f64) / (total as f64),
                current_item: None,
            });
        }
    }
}

#[cfg(test)]
mod tests;
