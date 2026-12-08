use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::EngineError;
use crate::output::OutputValidator;

use super::pages::find_inherited_attribute;
use super::worker::parse_pdf_bounded;

/// Output validator for staged PDF files.
///
/// Ensures the staged file is a regular non-empty file, contains valid `%PDF-`
/// header and `%%EOF` trailer markers, successfully reopens with `lopdf`, and
/// matches expected page count, orientation, metadata absence, and text markers.
#[derive(Debug, Clone, Default)]
pub struct PdfOutputValidator {
    pub expected_pages: Option<usize>,
    pub expected_rotation: Option<i64>,
    pub expected_rotations: Vec<i64>,
    pub expected_text_markers: Vec<String>,
    pub expected_info_absent: bool,
}

impl PdfOutputValidator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_pages(mut self, pages: usize) -> Self {
        self.expected_pages = Some(pages);
        self
    }

    pub fn with_rotation(mut self, rotation: i64) -> Self {
        self.expected_rotation = Some(rotation);
        self
    }

    pub fn with_rotations(mut self, rotations: impl IntoIterator<Item = i64>) -> Self {
        self.expected_rotations = rotations.into_iter().collect();
        self
    }

    pub fn with_info_absent(mut self, absent: bool) -> Self {
        self.expected_info_absent = absent;
        self
    }

    pub fn with_text_markers(
        mut self,
        markers: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.expected_text_markers = markers.into_iter().map(Into::into).collect();
        self
    }
}

impl OutputValidator for PdfOutputValidator {
    fn validate(&self, output: &Path) -> Result<(), EngineError> {
        // 1. Regular file check & non-empty
        let meta = fs::symlink_metadata(output).map_err(EngineError::Io)?;
        if !meta.file_type().is_file() || meta.len() == 0 {
            return Err(EngineError::ValidationFailed {
                message: format!(
                    "output is empty or not a regular file: {}",
                    output.display()
                ),
            });
        }

        // 2. Header and trailer check
        let mut file = File::open(output).map_err(EngineError::Io)?;
        let mut head = [0u8; 1024];
        let bytes_read = file.read(&mut head).map_err(EngineError::Io)?;
        let head_slice = &head[..bytes_read];
        if !head_slice.windows(5).any(|w| w == b"%PDF-") {
            return Err(EngineError::ValidationFailed {
                message: format!("output missing %PDF- header: {}", output.display()),
            });
        }

        // Check %%EOF within last 1024 bytes
        let file_len = meta.len();
        let tail_len = file_len.min(1024);
        file.seek(SeekFrom::End(-(tail_len as i64)))
            .map_err(EngineError::Io)?;
        let mut tail = vec![0u8; tail_len as usize];
        file.read_exact(&mut tail).map_err(EngineError::Io)?;
        if !tail.windows(5).any(|w| w == b"%%EOF") {
            return Err(EngineError::ValidationFailed {
                message: format!("output missing %%EOF marker: {}", output.display()),
            });
        }

        // 3. Reopen with bounded parser
        let doc = parse_pdf_bounded(output, None).map_err(|e| EngineError::ValidationFailed {
            message: format!("failed to reopen produced PDF {}: {e}", output.display()),
        })?;

        // 4. Assert page count
        let pages = doc.get_pages();
        if let Some(expected_count) = self.expected_pages
            && pages.len() != expected_count
        {
            return Err(EngineError::ValidationFailed {
                message: format!(
                    "expected {} pages, but produced PDF has {}",
                    expected_count,
                    pages.len()
                ),
            });
        }

        // 5. Assert per-page rotation sequence
        if !self.expected_rotations.is_empty() || self.expected_rotation.is_some() {
            let mut sorted_pages: Vec<_> = pages.iter().collect();
            sorted_pages.sort_by_key(|&(num, _)| num);
            for (idx, (page_num, page_id)) in sorted_pages.iter().map(|&(n, p)| (n, *p)).enumerate()
            {
                let effective_rot = find_inherited_attribute(&doc, page_id, b"Rotate")
                    .and_then(|o| o.as_i64())
                    .unwrap_or(0_i64)
                    .rem_euclid(360);
                let expected_rot = if let Some(rot) = self.expected_rotations.get(idx).copied() {
                    rot
                } else {
                    self.expected_rotation.unwrap_or_default()
                }
                .rem_euclid(360);

                if effective_rot != expected_rot {
                    return Err(EngineError::ValidationFailed {
                        message: format!(
                            "expected page {page_num} rotation {expected_rot}, but found effective rotation {effective_rot}"
                        ),
                    });
                }
            }
        }

        // 6. Assert metadata absent
        if self.expected_info_absent {
            if doc.trailer.has(b"Info") {
                return Err(EngineError::ValidationFailed {
                    message: "trailer still contains Info dictionary".to_string(),
                });
            }
            if let Ok(catalog) = doc.catalog()
                && catalog.has(b"Metadata")
            {
                return Err(EngineError::ValidationFailed {
                    message: "catalog still contains Metadata stream".to_string(),
                });
            }
        }

        // 7. Assert expected text markers in order
        if !self.expected_text_markers.is_empty() {
            for (idx, marker) in self.expected_text_markers.iter().enumerate() {
                let page_num = (idx + 1) as u32;
                if page_num <= pages.len() as u32 {
                    let text = doc.extract_text(&[page_num]).unwrap_or_default();
                    if !text.contains(marker) {
                        return Err(EngineError::ValidationFailed {
                            message: format!(
                                "page {page_num} missing expected text marker '{marker}'"
                            ),
                        });
                    }
                }
            }
        }

        Ok(())
    }
}
