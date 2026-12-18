//! Structural PDF organizer document model for Entropy.
//!
//! Provides an in-memory organizer that can load pages from multiple PDF files,
//! reorder/move/duplicate/delete/rotate them with bounded undo/redo (default limit 100),
//! and export the result as a new PDF preserving all vector graphics, embedded fonts,
//! and selectable text via `lopdf` structural page copying — strictly no rasterization.
//!
//! Invariants:
//! - Original PDF files are never modified (read-only import).
//! - Page identity ([`PageId`]) is stable across all mutations and reorderings.
//! - Export uses atomic no-clobber staging and publication.
//! - Post-export validation reopens the staged PDF before publication and asserts
//!   page count, per-page rotation, and content preservation.
//! - Encrypted PDFs accept a `path → password` map; legitimate `lopdf` decryption
//!   is used, or typed [`OrganizerError::PasswordRequired`]/[`OrganizerError::InvalidPassword`]
//!   errors are returned.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use lopdf::{Document, Object, ObjectId};

use crate::pdf::MAX_PDF_INPUT_BYTES;

const MAX_ORGANIZER_SOURCE_BYTES: u64 = 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Stable page identity
// ---------------------------------------------------------------------------

/// Monotonically increasing page identifier. Stable across all mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId(pub u64);

impl PageId {
    /// Construct a new [`PageId`] from a raw integer.
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Return the raw integer value of this [`PageId`].
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    fn next(counter: &mut u64) -> Self {
        let id = *counter;
        *counter += 1;
        Self(id)
    }
}

impl fmt::Display for PageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

// ---------------------------------------------------------------------------
// Organizer errors
// ---------------------------------------------------------------------------

/// Typed errors produced by the organizer model.
#[derive(Debug, thiserror::Error)]
pub enum OrganizerError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("malformed PDF: {path}: {detail}")]
    MalformedPdf { path: PathBuf, detail: String },

    #[error("password required for encrypted PDF: {}", path.display())]
    PasswordRequired { path: PathBuf },

    #[error("invalid password for encrypted PDF: {}", path.display())]
    InvalidPassword { path: PathBuf },

    #[error("PDF input exceeds organizer safety limit: {}", path.display())]
    InputTooLarge { path: PathBuf },

    #[error("page not found: {0}")]
    PageNotFound(PageId),

    #[error("index {index} out of bounds (document has {len} pages)")]
    IndexOutOfBounds { index: usize, len: usize },

    #[error("invalid rotation angle: {0} (must be a multiple of 90 degrees)")]
    InvalidRotation(i32),

    #[error("document is empty — nothing to export")]
    EmptyDocument,

    #[error("output file already exists: {}", path.display())]
    OutputExists { path: PathBuf },

    #[error("export validation failed: {message}")]
    ValidationFailed { message: String },

    #[error("lopdf error: {0}")]
    Lopdf(#[from] lopdf::Error),

    #[error("nothing to undo")]
    NothingToUndo,

    #[error("nothing to redo")]
    NothingToRedo,
}

// ---------------------------------------------------------------------------
// Per-page state
// ---------------------------------------------------------------------------

/// A single page inside the organizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizerPage {
    /// Stable identity.
    pub id: PageId,
    /// Path to the source PDF this page was imported from.
    pub source_path: PathBuf,
    /// 1-based page number in the source PDF.
    pub source_page_number: u32,
    /// Cumulative rotation in degrees (0, 90, 180, 270).
    pub rotation: i32,
}

// ---------------------------------------------------------------------------
// Undo / Redo snapshot
// ---------------------------------------------------------------------------

/// Snapshot of the ordered page list and selection for bounded undo/redo.
#[derive(Debug, Clone)]
struct Snapshot {
    pages: Vec<OrganizerPage>,
    selection: Vec<PageId>,
}

// ---------------------------------------------------------------------------
// Document model
// ---------------------------------------------------------------------------

/// The main organizer document. Holds an ordered list of pages sourced from
/// one or more PDF files and provides mutations with bounded undo/redo.
#[derive(Debug)]
pub struct OrganizerDocument {
    /// Ordered pages.
    pages: Vec<OrganizerPage>,
    /// Set of currently selected page IDs (in document order).
    selection: Vec<PageId>,
    /// Monotonic page-ID counter.
    id_counter: u64,
    /// Undo stack (bounded).
    undo_stack: Vec<Snapshot>,
    /// Redo stack (cleared on new mutation).
    redo_stack: Vec<Snapshot>,
    /// Maximum undo depth (default 100).
    max_undo: usize,
    /// Loaded and decrypted `lopdf::Document` objects keyed by canonical path.
    loaded_docs: HashMap<PathBuf, Document>,
    loaded_source_bytes: u64,
}

impl OrganizerDocument {
    // -- construction -------------------------------------------------------

    /// Create an empty organizer document with the default undo limit (100).
    pub fn new() -> Self {
        Self::with_undo_limit(100)
    }

    /// Create an empty organizer with a custom undo limit.
    pub fn with_undo_limit(max_undo: usize) -> Self {
        Self {
            pages: Vec::new(),
            selection: Vec::new(),
            id_counter: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            max_undo,
            loaded_docs: HashMap::new(),
            loaded_source_bytes: 0,
        }
    }

    // -- accessors ----------------------------------------------------------

    /// Number of pages in the document.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Whether the document contains zero pages.
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Ordered slice of all pages.
    pub fn pages(&self) -> &[OrganizerPage] {
        &self.pages
    }

    /// Lookup a page by its stable ID.
    pub fn page(&self, id: PageId) -> Option<&OrganizerPage> {
        self.pages.iter().find(|p| p.id == id)
    }

    /// Positional index of a page by ID, or `None`.
    pub fn index_of(&self, id: PageId) -> Option<usize> {
        self.pages.iter().position(|p| p.id == id)
    }

    /// The current selection (ordered by document position).
    pub fn selection(&self) -> &[PageId] {
        &self.selection
    }

    /// Check if a page is currently selected.
    pub fn is_selected(&self, id: PageId) -> bool {
        self.selection.contains(&id)
    }

    /// Whether undo is available.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Whether redo is available.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Current number of available undo steps.
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    /// Current number of available redo steps.
    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Clear the undo and redo history (e.g. after initial file load).
    pub fn clear_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    // -- selection ----------------------------------------------------------

    /// Replace the selection with a single page.
    pub fn select(&mut self, id: PageId) {
        if self.pages.iter().any(|p| p.id == id) {
            self.selection = vec![id];
        }
    }

    /// Toggle a page in the selection (multi-select).
    pub fn toggle_select(&mut self, id: PageId) {
        if !self.pages.iter().any(|p| p.id == id) {
            return;
        }
        if let Some(pos) = self.selection.iter().position(|&s| s == id) {
            self.selection.remove(pos);
        } else {
            self.selection.push(id);
            self.sort_selection();
        }
    }

    /// Select a contiguous range of pages by index (inclusive).
    pub fn select_range(&mut self, from: usize, to: usize) {
        if self.pages.is_empty() {
            self.selection.clear();
            return;
        }
        let lo = from.min(to).min(self.pages.len() - 1);
        let hi = from.max(to).min(self.pages.len() - 1);
        self.selection = self.pages[lo..=hi].iter().map(|p| p.id).collect();
    }

    /// Select all pages.
    pub fn select_all(&mut self) {
        self.selection = self.pages.iter().map(|p| p.id).collect();
    }

    /// Clear selection.
    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    /// Explicitly set the active selection from a slice of page IDs.
    pub fn set_selection(&mut self, ids: &[PageId]) {
        let valid_ids: HashSet<PageId> = self.pages.iter().map(|p| p.id).collect();
        self.selection = ids
            .iter()
            .copied()
            .filter(|id| valid_ids.contains(id))
            .collect();
        self.sort_selection();
    }

    // -- import -------------------------------------------------------------

    /// Import all pages from a PDF file, appending them to the end.
    ///
    /// If the PDF is encrypted, `passwords` is consulted. Returns the
    /// [`PageId`]s of the newly imported pages.
    pub fn import(
        &mut self,
        path: &Path,
        passwords: &HashMap<PathBuf, String>,
    ) -> Result<Vec<PageId>, OrganizerError> {
        self.import_insert(path, passwords, self.pages.len())
    }

    /// Import all pages from a PDF, inserting them at `position`.
    pub fn import_insert(
        &mut self,
        path: &Path,
        passwords: &HashMap<PathBuf, String>,
        position: usize,
    ) -> Result<Vec<PageId>, OrganizerError> {
        let canon = canonicalize_path(path)?;
        let source_pages = {
            let doc = self.load_document(path, &canon, passwords)?;
            let mut source_pages: Vec<(u32, i32)> = doc
                .get_pages()
                .into_iter()
                .map(|(page_number, object_id)| (page_number, source_page_rotation(doc, object_id)))
                .collect();
            source_pages.sort_by_key(|&(page_number, _)| page_number);
            source_pages
        };

        let insert_at = position.min(self.pages.len());
        self.push_undo();

        let mut new_ids = Vec::with_capacity(source_pages.len());
        for (offset, (source_page_number, rotation)) in source_pages.into_iter().enumerate() {
            let id = PageId::next(&mut self.id_counter);
            self.pages.insert(
                insert_at + offset,
                OrganizerPage {
                    id,
                    source_path: canon.clone(),
                    source_page_number,
                    rotation,
                },
            );
            new_ids.push(id);
        }
        self.prune_selection();
        Ok(new_ids)
    }

    /// Convenience helper to import a single PDF with an optional password.
    pub fn import_with_password(
        &mut self,
        path: &Path,
        password: Option<&str>,
    ) -> Result<Vec<PageId>, OrganizerError> {
        let mut passwords = HashMap::new();
        if let Some(pw) = password {
            passwords.insert(path.to_path_buf(), pw.to_string());
            if let Ok(canon) = canonicalize_path(path) {
                passwords.insert(canon, pw.to_string());
            }
        }
        self.import(path, &passwords)
    }

    /// Import multiple PDF files sequentially, appending them in order.
    pub fn import_multiple(
        &mut self,
        paths: &[PathBuf],
        passwords: &HashMap<PathBuf, String>,
    ) -> Result<Vec<PageId>, OrganizerError> {
        let mut all_ids = Vec::new();
        for p in paths {
            let ids = self.import(p, passwords)?;
            all_ids.extend(ids);
        }
        Ok(all_ids)
    }

    // -- mutations ----------------------------------------------------------

    /// Move a single page from its current position to `to` (clamped).
    pub fn move_page(&mut self, id: PageId, to: usize) -> Result<(), OrganizerError> {
        let from = self.index_of(id).ok_or(OrganizerError::PageNotFound(id))?;
        if from == to.min(self.pages.len().saturating_sub(1)) {
            return Ok(());
        }
        self.push_undo();
        let page = self.pages.remove(from);
        let dest = to.min(self.pages.len());
        self.pages.insert(dest, page);
        self.sort_selection();
        Ok(())
    }

    /// Move a page one position up (earlier in document), if possible.
    pub fn move_page_up(&mut self, id: PageId) -> Result<(), OrganizerError> {
        let idx = self.index_of(id).ok_or(OrganizerError::PageNotFound(id))?;
        if idx > 0 {
            self.move_page(id, idx - 1)
        } else {
            Ok(())
        }
    }

    /// Move a page one position down (later in document), if possible.
    pub fn move_page_down(&mut self, id: PageId) -> Result<(), OrganizerError> {
        let idx = self.index_of(id).ok_or(OrganizerError::PageNotFound(id))?;
        if idx + 1 < self.pages.len() {
            self.move_page(id, idx + 1)
        } else {
            Ok(())
        }
    }

    /// Reorder selected pages to start at `to` while preserving their relative
    /// order. Unselected pages keep their relative order.
    pub fn reorder_selection(&mut self, to: usize) -> Result<(), OrganizerError> {
        if self.selection.is_empty() {
            return Ok(());
        }
        self.push_undo();

        let sel_set: HashSet<PageId> = self.selection.iter().copied().collect();
        let selected: Vec<OrganizerPage> = self
            .pages
            .iter()
            .filter(|p| sel_set.contains(&p.id))
            .cloned()
            .collect();
        let mut remaining: Vec<OrganizerPage> = self
            .pages
            .iter()
            .filter(|p| !sel_set.contains(&p.id))
            .cloned()
            .collect();
        let insert_at = to.min(remaining.len());
        for (i, page) in selected.into_iter().enumerate() {
            remaining.insert(insert_at + i, page);
        }
        self.pages = remaining;
        self.sort_selection();
        Ok(())
    }

    /// Delete pages by their IDs.
    pub fn delete(&mut self, ids: &[PageId]) -> Result<(), OrganizerError> {
        for &id in ids {
            if !self.pages.iter().any(|p| p.id == id) {
                return Err(OrganizerError::PageNotFound(id));
            }
        }
        self.push_undo();
        let id_set: HashSet<PageId> = ids.iter().copied().collect();
        self.pages.retain(|p| !id_set.contains(&p.id));
        self.selection.retain(|s| !id_set.contains(s));
        Ok(())
    }

    /// Delete the currently selected pages.
    pub fn delete_selection(&mut self) -> Result<(), OrganizerError> {
        if self.selection.is_empty() {
            return Ok(());
        }
        let ids: Vec<PageId> = self.selection.clone();
        self.delete(&ids)
    }

    /// Duplicate pages by their IDs, inserting copies immediately after each
    /// original. Returns the new page IDs in document order.
    pub fn duplicate(&mut self, ids: &[PageId]) -> Result<Vec<PageId>, OrganizerError> {
        for &id in ids {
            if !self.pages.iter().any(|p| p.id == id) {
                return Err(OrganizerError::PageNotFound(id));
            }
        }
        self.push_undo();
        let mut new_ids = Vec::with_capacity(ids.len());
        // Process in reverse document order so insertions don't shift earlier indices.
        let mut positions: Vec<(usize, OrganizerPage)> = ids
            .iter()
            .filter_map(|&id| {
                self.pages
                    .iter()
                    .position(|p| p.id == id)
                    .map(|idx| (idx, self.pages[idx].clone()))
            })
            .collect();
        // Deduplicate by index (in case the same ID is passed multiple times)
        positions.sort_by_key(|(idx, _)| *idx);
        positions.dedup_by_key(|(idx, _)| *idx);

        for (idx, orig) in positions.into_iter().rev() {
            let new_id = PageId::next(&mut self.id_counter);
            let copy = OrganizerPage {
                id: new_id,
                source_path: orig.source_path.clone(),
                source_page_number: orig.source_page_number,
                rotation: orig.rotation,
            };
            self.pages.insert(idx + 1, copy);
            new_ids.push(new_id);
        }
        new_ids.reverse(); // document order
        Ok(new_ids)
    }

    /// Duplicate the currently selected pages.
    pub fn duplicate_selection(&mut self) -> Result<Vec<PageId>, OrganizerError> {
        if self.selection.is_empty() {
            return Ok(Vec::new());
        }
        let sel = self.selection.clone();
        self.duplicate(&sel)
    }

    /// Rotate pages by `angle` degrees (must be a non-zero multiple of 90 degrees).
    pub fn rotate(&mut self, ids: &[PageId], angle: i32) -> Result<(), OrganizerError> {
        let norm = angle.rem_euclid(360);
        if norm != 90 && norm != 180 && norm != 270 {
            return Err(OrganizerError::InvalidRotation(angle));
        }
        for &id in ids {
            if !self.pages.iter().any(|p| p.id == id) {
                return Err(OrganizerError::PageNotFound(id));
            }
        }
        self.push_undo();
        let id_set: HashSet<PageId> = ids.iter().copied().collect();
        for page in &mut self.pages {
            if id_set.contains(&page.id) {
                page.rotation = (page.rotation + norm).rem_euclid(360);
            }
        }
        Ok(())
    }

    /// Rotate the currently selected pages by `angle` degrees.
    pub fn rotate_selection(&mut self, angle: i32) -> Result<(), OrganizerError> {
        if self.selection.is_empty() {
            return Ok(());
        }
        let sel = self.selection.clone();
        self.rotate(&sel, angle)
    }

    // -- insert (from already-imported sources) -----------------------------

    /// Insert a page from an already-loaded source at a given position.
    pub fn insert_page(
        &mut self,
        source_path: &Path,
        source_page_number: u32,
        position: usize,
    ) -> Result<PageId, OrganizerError> {
        let canon = canonicalize_path(source_path)?;
        let doc = self
            .loaded_docs
            .get(&canon)
            .ok_or_else(|| OrganizerError::MalformedPdf {
                path: canon.clone(),
                detail: "source document not loaded".to_string(),
            })?;
        let page_map = doc.get_pages();
        if !page_map.contains_key(&source_page_number) {
            return Err(OrganizerError::IndexOutOfBounds {
                index: source_page_number as usize,
                len: page_map.len(),
            });
        }
        let page_obj_id = page_map[&source_page_number];
        let rotation = source_page_rotation(doc, page_obj_id);

        self.push_undo();
        let id = PageId::next(&mut self.id_counter);
        let page = OrganizerPage {
            id,
            source_path: canon,
            source_page_number,
            rotation,
        };
        let pos = position.min(self.pages.len());
        self.pages.insert(pos, page);
        Ok(id)
    }

    // -- undo / redo --------------------------------------------------------

    /// Undo the last mutation, restoring previous pages and selection.
    pub fn undo(&mut self) -> Result<(), OrganizerError> {
        let snapshot = self.undo_stack.pop().ok_or(OrganizerError::NothingToUndo)?;
        self.redo_stack.push(Snapshot {
            pages: self.pages.clone(),
            selection: self.selection.clone(),
        });
        self.pages = snapshot.pages;
        self.selection = snapshot.selection;
        self.prune_selection();
        Ok(())
    }

    /// Redo the last undone mutation, restoring succeeding pages and selection.
    pub fn redo(&mut self) -> Result<(), OrganizerError> {
        let snapshot = self.redo_stack.pop().ok_or(OrganizerError::NothingToRedo)?;
        self.undo_stack.push(Snapshot {
            pages: self.pages.clone(),
            selection: self.selection.clone(),
        });
        self.pages = snapshot.pages;
        self.selection = snapshot.selection;
        self.prune_selection();
        Ok(())
    }

    // -- export / extract / split -------------------------------------------

    /// Export the entire organizer document to a single PDF file.
    ///
    /// Uses structural `lopdf` page copying — strictly no rasterization.
    /// Output is staged atomically and validated before publication.
    /// Returns an error if `dest` already exists (no-clobber).
    pub fn export(&self, dest: &Path) -> Result<(), OrganizerError> {
        if self.pages.is_empty() {
            return Err(OrganizerError::EmptyDocument);
        }
        let mut doc = self.build_document(&self.pages)?;
        self.atomic_save_and_validate(&mut doc, dest, &self.pages)
    }

    /// Extract a subset of pages (by ID) into a new PDF.
    pub fn extract(&self, ids: &[PageId], dest: &Path) -> Result<(), OrganizerError> {
        let pages = self.resolve_pages(ids)?;
        if pages.is_empty() {
            return Err(OrganizerError::EmptyDocument);
        }
        let mut doc = self.build_document(&pages)?;
        self.atomic_save_and_validate(&mut doc, dest, &pages)
    }

    /// Extract the currently selected pages into a new PDF.
    pub fn extract_selection(&self, dest: &Path) -> Result<(), OrganizerError> {
        if self.selection.is_empty() {
            return Err(OrganizerError::EmptyDocument);
        }
        self.extract(&self.selection, dest)
    }

    /// Split the document at the given indices, producing one PDF per segment.
    ///
    /// `split_points` are 0-based indices where a new segment begins.
    /// E.g. for 5 pages, split_points `[2]` produces `[0,1]` and `[2,3,4]`.
    pub fn split(
        &self,
        split_points: &[usize],
        dest_dir: &Path,
        stem: &str,
    ) -> Result<Vec<PathBuf>, OrganizerError> {
        if self.pages.is_empty() {
            return Err(OrganizerError::EmptyDocument);
        }

        let mut points: Vec<usize> = split_points.to_vec();
        points.sort_unstable();
        points.dedup();
        points.retain(|&p| p > 0 && p < self.pages.len());

        // Build segments
        let mut segments: Vec<&[OrganizerPage]> = Vec::new();
        let mut prev = 0;
        for &p in &points {
            segments.push(&self.pages[prev..p]);
            prev = p;
        }
        segments.push(&self.pages[prev..]);

        std::fs::create_dir_all(dest_dir)?;

        // Pre-validate that no destination file exists before doing any work
        let mut dest_paths = Vec::with_capacity(segments.len());
        for i in 0..segments.len() {
            let filename = format!("{stem}_{}.pdf", i + 1);
            let dest = dest_dir.join(&filename);
            if dest.exists() {
                return Err(OrganizerError::OutputExists { path: dest });
            }
            dest_paths.push(dest);
        }

        let mut published = Vec::with_capacity(segments.len());
        for (segment, dest) in segments.iter().zip(dest_paths) {
            let mut doc = self.build_document(segment)?;
            self.atomic_save_and_validate(&mut doc, &dest, segment)?;
            published.push(dest);
        }
        Ok(published)
    }

    // -- internal helpers ---------------------------------------------------

    /// Push a snapshot onto the undo stack and clear the redo stack.
    fn push_undo(&mut self) {
        self.redo_stack.clear();
        if self.undo_stack.len() >= self.max_undo {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(Snapshot {
            pages: self.pages.clone(),
            selection: self.selection.clone(),
        });
    }

    /// Keep selection in sync with actual pages after undo/redo or delete.
    fn prune_selection(&mut self) {
        let id_set: HashSet<PageId> = self.pages.iter().map(|p| p.id).collect();
        self.selection.retain(|s| id_set.contains(s));
    }

    /// Ensure the selection is ordered by document position.
    fn sort_selection(&mut self) {
        let index_map: HashMap<PageId, usize> = self
            .pages
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id, i))
            .collect();
        self.selection
            .sort_by_key(|id| index_map.get(id).copied().unwrap_or(usize::MAX));
    }

    /// Load a PDF document, handling encryption via the password map.
    fn load_document(
        &mut self,
        path: &Path,
        canon: &Path,
        passwords: &HashMap<PathBuf, String>,
    ) -> Result<&Document, OrganizerError> {
        if self.loaded_docs.contains_key(canon) {
            return Ok(&self.loaded_docs[canon]);
        }
        let source_bytes = std::fs::metadata(canon)?.len();
        if source_bytes > MAX_PDF_INPUT_BYTES
            || self.loaded_source_bytes.saturating_add(source_bytes) > MAX_ORGANIZER_SOURCE_BYTES
        {
            return Err(OrganizerError::InputTooLarge {
                path: canon.to_path_buf(),
            });
        }

        // Sniff header for %PDF- magic bytes
        {
            let mut file = std::fs::File::open(canon)?;
            let mut head = [0u8; 1024];
            use std::io::Read;
            let n = file.read(&mut head)?;
            if !head[..n].windows(5).any(|w| w == b"%PDF-") {
                return Err(OrganizerError::MalformedPdf {
                    path: canon.to_path_buf(),
                    detail: "missing %PDF- header".to_string(),
                });
            }
        }

        let password = source_password(passwords, path, canon);
        let doc = match crate::pdf::open_pdf_isolated(canon, password) {
            Ok(doc) => doc,
            Err(crate::pdf::PdfOpenError::PasswordRequired) => {
                return Err(OrganizerError::PasswordRequired {
                    path: canon.to_path_buf(),
                });
            }
            Err(crate::pdf::PdfOpenError::IncorrectPassword) => {
                return Err(OrganizerError::InvalidPassword {
                    path: canon.to_path_buf(),
                });
            }
            Err(crate::pdf::PdfOpenError::Failed(error)) => {
                return Err(OrganizerError::MalformedPdf {
                    path: canon.to_path_buf(),
                    detail: error.to_string(),
                });
            }
        };

        self.loaded_docs.insert(canon.to_path_buf(), doc);
        self.loaded_source_bytes = self.loaded_source_bytes.saturating_add(source_bytes);
        Ok(&self.loaded_docs[canon])
    }

    /// Resolve a list of PageIds to their OrganizerPage data.
    fn resolve_pages(&self, ids: &[PageId]) -> Result<Vec<OrganizerPage>, OrganizerError> {
        let mut result = Vec::with_capacity(ids.len());
        for &id in ids {
            let page = self
                .pages
                .iter()
                .find(|p| p.id == id)
                .ok_or(OrganizerError::PageNotFound(id))?;
            result.push(page.clone());
        }
        Ok(result)
    }

    /// Build a `lopdf::Document` from the given organizer pages by structural
    /// page copying. Applies per-page rotation and inherits inheritable page attributes.
    fn build_document(&self, pages: &[OrganizerPage]) -> Result<Document, OrganizerError> {
        // Duplication can grow the page list without bound; share the request ceiling.
        if pages.len() as u64 > entropy_core::jobs::MAX_SELECTED_PAGES {
            return Err(OrganizerError::ValidationFailed {
                message: format!(
                    "output exceeds {} pages",
                    entropy_core::jobs::MAX_SELECTED_PAGES
                ),
            });
        }
        let selections = pages
            .iter()
            .map(|page| {
                let source = self.loaded_docs.get(&page.source_path).ok_or_else(|| {
                    OrganizerError::MalformedPdf {
                        path: page.source_path.clone(),
                        detail: "source document not loaded".to_string(),
                    }
                })?;
                Ok((
                    source,
                    page.source_page_number,
                    Some(i64::from(page.rotation)),
                ))
            })
            .collect::<Result<Vec<_>, OrganizerError>>()?;
        // Share the same selected-page graph boundary as ordinary PDF extraction.
        // It excludes page-tree ancestors, unreachable objects and unselected pages
        // even when annotations refer back to them, and deduplicates source resources.
        crate::pdf::selected_page_document(&selections).map_err(|error| {
            OrganizerError::ValidationFailed {
                message: format!("cannot copy selected PDF page graph: {error}"),
            }
        })
    }

    /// Save a document to a destination atomically with no-clobber and validation
    /// on the staged file before publication.
    fn atomic_save_and_validate(
        &self,
        doc: &mut Document,
        dest: &Path,
        expected_pages: &[OrganizerPage],
    ) -> Result<(), OrganizerError> {
        if dest.exists() {
            return Err(OrganizerError::OutputExists {
                path: dest.to_path_buf(),
            });
        }

        let parent = dest.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;

        #[cfg(windows)]
        let staging = crate::secure_fs::private_tempdir_in(parent, ".entropy-organizer-")?;
        #[cfg(windows)]
        let parent = staging.path();
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        let mut writer = BufWriter::new(tmp.as_file_mut());
        doc.save_to(&mut writer)
            .and_then(|()| writer.flush())
            .map_err(|e| OrganizerError::MalformedPdf {
                path: dest.to_path_buf(),
                detail: format!("failed to save staged PDF: {e}"),
            })?;
        drop(writer);

        // 1. Validate the staged file BEFORE publication
        self.validate_export(tmp.path(), expected_pages)?;

        // 2. Atomically publish with no-clobber
        tmp.persist_noclobber(dest)
            .map_err(|err| match err.error.kind() {
                std::io::ErrorKind::AlreadyExists => OrganizerError::OutputExists {
                    path: dest.to_path_buf(),
                },
                _ => OrganizerError::Io(err.error),
            })?;

        Ok(())
    }

    /// Validate a freshly exported PDF (can be run on staging or published path).
    fn validate_export(
        &self,
        path: &Path,
        expected_pages: &[OrganizerPage],
    ) -> Result<(), OrganizerError> {
        let doc = crate::pdf::parse_pdf_bounded(path, None).map_err(|e| {
            OrganizerError::ValidationFailed {
                message: format!("failed to reopen exported PDF: {e}"),
            }
        })?;
        let actual_pages = doc.get_pages();

        // Validate page count
        if actual_pages.len() != expected_pages.len() {
            return Err(OrganizerError::ValidationFailed {
                message: format!(
                    "expected {} pages, got {}",
                    expected_pages.len(),
                    actual_pages.len()
                ),
            });
        }

        // Validate per-page rotation
        let mut sorted_actual: Vec<(u32, ObjectId)> = actual_pages.into_iter().collect();
        sorted_actual.sort_by_key(|&(n, _)| n);

        for (i, &(page_num, page_obj_id)) in sorted_actual.iter().enumerate() {
            if i >= expected_pages.len() {
                break;
            }
            let expected_rot = expected_pages[i].rotation as i64;
            let actual_rot = doc
                .get_dictionary(page_obj_id)
                .ok()
                .and_then(|d| d.get(b"Rotate").and_then(Object::as_i64).ok())
                .unwrap_or(0);

            if actual_rot != expected_rot {
                return Err(OrganizerError::ValidationFailed {
                    message: format!(
                        "page {} (1-based: {page_num}): expected rotation {expected_rot}, got {actual_rot}",
                        i + 1,
                    ),
                });
            }
            let expected = &expected_pages[i];
            let source = self.loaded_docs.get(&expected.source_path).ok_or_else(|| {
                OrganizerError::ValidationFailed {
                    message: "source snapshot missing during export validation".into(),
                }
            })?;
            let source_page = *source
                .get_pages()
                .get(&expected.source_page_number)
                .ok_or_else(|| OrganizerError::ValidationFailed {
                    message: "source page missing during export validation".into(),
                })?;
            for key in [b"MediaBox".as_slice(), b"CropBox"] {
                if effective_page_box(source, source_page, key)?
                    != effective_page_box(&doc, page_obj_id, key)?
                {
                    return Err(OrganizerError::ValidationFailed {
                        message: format!(
                            "page {page_num}: {} changed",
                            String::from_utf8_lossy(key)
                        ),
                    });
                }
            }
            if source.get_page_content(source_page) != doc.get_page_content(page_obj_id) {
                return Err(OrganizerError::ValidationFailed {
                    message: format!("page {page_num}: content changed during structural export"),
                });
            }
        }

        Ok(())
    }
}

impl Default for OrganizerDocument {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// Canonicalize a path, returning a clean [`OrganizerError::Io`] on failure.
fn canonicalize_path(path: &Path) -> Result<PathBuf, OrganizerError> {
    Ok(path.canonicalize()?)
}

/// Credentials belong to one source identity: the supplied or canonical path,
/// or keys that normalize to that same file. Filenames never select a password,
/// and conflicting normalized entries supply none rather than guessing.
fn source_password<'a>(
    passwords: &'a HashMap<PathBuf, String>,
    path: &Path,
    canon: &Path,
) -> Option<&'a str> {
    if let Some(password) = passwords.get(canon).or_else(|| passwords.get(path)) {
        return Some(password);
    }
    let mut normalized = passwords
        .iter()
        .filter(|(key, _)| key.canonicalize().is_ok_and(|key| key == canon))
        .map(|(_, password)| password.as_str());
    let password = normalized.next()?;
    normalized
        .all(|other| other == password)
        .then_some(password)
}

/// Read the `/Rotate` value from a page dictionary, walking up `/Parent`.
fn source_page_rotation(doc: &Document, page_id: ObjectId) -> i32 {
    if let Ok(dictionary) = doc.get_dictionary(page_id)
        && let Ok(rotation) = dictionary.get(b"Rotate").and_then(Object::as_i64)
    {
        return rotation.rem_euclid(360) as i32;
    }
    // Try inherited from parent
    if let Ok(object) = find_inherited_attribute(doc, page_id, b"Rotate")
        && let Ok(rotation) = object.as_i64()
    {
        return rotation.rem_euclid(360) as i32;
    }
    0
}

/// Resolve the actual visible rectangle rather than comparing remapped references.
fn effective_page_box(
    doc: &Document,
    page: ObjectId,
    key: &[u8],
) -> Result<Vec<f32>, OrganizerError> {
    let read = || -> Result<Vec<f32>, lopdf::Error> {
        let value = find_inherited_attribute(doc, page, key).or_else(|error| {
            if key == b"CropBox" {
                find_inherited_attribute(doc, page, b"MediaBox")
            } else {
                Err(error)
            }
        })?;
        doc.dereference(&value)?
            .1
            .as_array()?
            .iter()
            .map(|coordinate| doc.dereference(coordinate)?.1.as_float())
            .collect()
    };
    let rectangle = read().map_err(|error| OrganizerError::ValidationFailed {
        message: format!("invalid page rectangle: {error}"),
    })?;
    if rectangle.len() != 4 || rectangle.iter().any(|value| !value.is_finite()) {
        return Err(OrganizerError::ValidationFailed {
            message: "page rectangle must have four finite coordinates".into(),
        });
    }
    Ok(rectangle)
}

/// Walk up `/Parent` links to locate an inheritable page attribute.
fn find_inherited_attribute(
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

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Document, Object, Stream, dictionary};
    use std::collections::HashMap;
    use tempfile::tempdir;

    /// Create a minimal valid PDF with `n` pages, each containing selectable
    /// text `"Page N"` and fonts for content preservation verification.
    fn create_test_pdf(path: &Path, n: u32) {
        let mut doc = Document::with_version("1.5");
        let pages_id: ObjectId = (1, 0);
        let catalog_id: ObjectId = (2, 0);
        doc.max_id = 2;

        let mut page_refs = Vec::new();

        for i in 1..=n {
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });

            let resources_id = doc.add_object(dictionary! {
                "Font" => dictionary! {
                    "F1" => font_id,
                },
            });

            let content_str = format!("BT /F1 12 Tf 100 700 Td (Page {i}) Tj ET");
            let content_stream = Stream::new(dictionary! {}, content_str.as_bytes().to_vec());
            let content_id = doc.add_object(Object::Stream(content_stream));

            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => resources_id,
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

        doc.save(path).unwrap();
    }

    /// Create a test PDF whose pages have a specific source rotation.
    fn create_rotated_pdf(path: &Path, n: u32, rotation: i64) {
        let mut doc = Document::with_version("1.5");
        let pages_id: ObjectId = (1, 0);
        let catalog_id: ObjectId = (2, 0);
        doc.max_id = 2;

        let mut page_refs = Vec::new();

        for i in 1..=n {
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
            });

            let resources_id = doc.add_object(dictionary! {
                "Font" => dictionary! {
                    "F1" => font_id,
                },
            });

            let content_str = format!("BT /F1 12 Tf 100 700 Td (Rotated {i}) Tj ET");
            let content_stream = Stream::new(dictionary! {}, content_str.as_bytes().to_vec());
            let content_id = doc.add_object(Object::Stream(content_stream));

            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Contents" => content_id,
                "Resources" => resources_id,
                "Rotate" => rotation,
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

        doc.save(path).unwrap();
    }

    /// Write invalid bytes to simulate a malformed PDF without a `%PDF-` header.
    fn create_malformed_file(path: &Path) {
        std::fs::write(path, b"This is not a PDF at all.").unwrap();
    }

    /// Write bytes with valid `%PDF-` header but corrupted body.
    fn create_corrupt_pdf_with_header(path: &Path) {
        std::fs::write(path, b"%PDF-1.5\ncorrupted bytes without trailer").unwrap();
    }

    /// Encrypt actual page content with a valid Standard security handler and ID.
    fn create_encrypted_pdf(path: &Path) {
        create_test_pdf(path, 1);
        let mut doc = Document::load(path).unwrap();
        let identifier = Object::String(
            b"entropy-fixture!".to_vec(),
            lopdf::StringFormat::Hexadecimal,
        );
        doc.trailer.set("ID", vec![identifier.clone(), identifier]);
        let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V1 {
            document: &doc,
            owner_password: "owner-password",
            user_password: "correct-password",
            permissions: lopdf::Permissions::PRINTABLE | lopdf::Permissions::COPYABLE,
        })
        .unwrap();
        doc.encrypt(&state).unwrap();
        doc.save(path).unwrap();
    }

    // -----------------------------------------------------------------------
    // Import tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_import_single_pdf() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        assert_eq!(ids.len(), 3);
        assert_eq!(doc.page_count(), 3);
        assert!(!doc.is_empty());
        assert_eq!(doc.pages()[0].source_page_number, 1);
        assert_eq!(doc.pages()[1].source_page_number, 2);
        assert_eq!(doc.pages()[2].source_page_number, 3);
    }

    #[test]
    fn test_import_multiple_pdfs_order() {
        let dir = tempdir().unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        create_test_pdf(&pdf_a, 2);
        create_test_pdf(&pdf_b, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids_a = doc.import(&pdf_a, &pw).unwrap();
        let ids_b = doc.import(&pdf_b, &pw).unwrap();

        assert_eq!(ids_a.len(), 2);
        assert_eq!(ids_b.len(), 3);
        assert_eq!(doc.page_count(), 5);

        // First 2 from a.pdf, next 3 from b.pdf
        assert_eq!(doc.pages()[0].source_path, pdf_a.canonicalize().unwrap());
        assert_eq!(doc.pages()[1].source_path, pdf_a.canonicalize().unwrap());
        assert_eq!(doc.pages()[2].source_path, pdf_b.canonicalize().unwrap());
        assert_eq!(doc.pages()[3].source_path, pdf_b.canonicalize().unwrap());
        assert_eq!(doc.pages()[4].source_path, pdf_b.canonicalize().unwrap());
    }

    #[test]
    fn test_import_multiple_helper() {
        let dir = tempdir().unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        create_test_pdf(&pdf_a, 2);
        create_test_pdf(&pdf_b, 1);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import_multiple(&[pdf_a, pdf_b], &pw).unwrap();
        assert_eq!(ids.len(), 3);
        assert_eq!(doc.page_count(), 3);
    }

    #[test]
    fn test_import_insert_at_position() {
        let dir = tempdir().unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        create_test_pdf(&pdf_a, 2);
        create_test_pdf(&pdf_b, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf_a, &pw).unwrap();

        // Insert b.pdf at position 1 (between page 1 and page 2 of a.pdf)
        let ids_b = doc.import_insert(&pdf_b, &pw, 1).unwrap();
        assert_eq!(ids_b.len(), 2);
        assert_eq!(doc.page_count(), 4);

        let canon_a = pdf_a.canonicalize().unwrap();
        let canon_b = pdf_b.canonicalize().unwrap();

        assert_eq!(doc.pages()[0].source_path, canon_a);
        assert_eq!(doc.pages()[0].source_page_number, 1);
        assert_eq!(doc.pages()[1].source_path, canon_b);
        assert_eq!(doc.pages()[1].source_page_number, 1);
        assert_eq!(doc.pages()[2].source_path, canon_b);
        assert_eq!(doc.pages()[2].source_page_number, 2);
        assert_eq!(doc.pages()[3].source_path, canon_a);
        assert_eq!(doc.pages()[3].source_page_number, 2);
    }

    // -----------------------------------------------------------------------
    // Mutation tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_move_page() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Move first page to last position
        doc.move_page(ids[0], 2).unwrap();
        assert_eq!(doc.pages()[0].id, ids[1]);
        assert_eq!(doc.pages()[1].id, ids[2]);
        assert_eq!(doc.pages()[2].id, ids[0]);
    }

    #[test]
    fn test_move_page_up_down() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Move page 1 down
        doc.move_page_down(ids[0]).unwrap();
        assert_eq!(doc.pages()[0].id, ids[1]);
        assert_eq!(doc.pages()[1].id, ids[0]);

        // Move page 1 up
        doc.move_page_up(ids[0]).unwrap();
        assert_eq!(doc.pages()[0].id, ids[0]);
        assert_eq!(doc.pages()[1].id, ids[1]);

        // Moving top page up is no-op
        doc.move_page_up(ids[0]).unwrap();
        assert_eq!(doc.pages()[0].id, ids[0]);
    }

    #[test]
    fn test_reorder_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 5);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Select pages 0 and 1, move them to position 3
        doc.select(ids[0]);
        doc.toggle_select(ids[1]);
        doc.reorder_selection(3).unwrap();

        // Original remaining: [ids[2], ids[3], ids[4]]
        // Selected: [ids[0], ids[1]] inserted at index 3 of remaining
        // Result: [ids[2], ids[3], ids[4], ids[0], ids[1]]
        assert_eq!(doc.pages()[0].id, ids[2]);
        assert_eq!(doc.pages()[1].id, ids[3]);
        assert_eq!(doc.pages()[2].id, ids[4]);
        assert_eq!(doc.pages()[3].id, ids[0]);
        assert_eq!(doc.pages()[4].id, ids[1]);
    }

    #[test]
    fn test_delete_pages() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.delete(&[ids[1], ids[3]]).unwrap();
        assert_eq!(doc.page_count(), 2);
        assert_eq!(doc.pages()[0].id, ids[0]);
        assert_eq!(doc.pages()[1].id, ids[2]);
    }

    #[test]
    fn test_delete_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.select(ids[0]);
        doc.toggle_select(ids[2]);
        doc.delete_selection().unwrap();
        assert_eq!(doc.page_count(), 1);
        assert_eq!(doc.pages()[0].id, ids[1]);
        assert!(doc.selection().is_empty());
    }

    #[test]
    fn test_delete_nonexistent_page() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 1);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();

        let fake_id = PageId::new(9999);
        let err = doc.delete(&[fake_id]).unwrap_err();
        assert!(matches!(err, OrganizerError::PageNotFound(id) if id == fake_id));
    }

    #[test]
    fn test_duplicate_pages() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Duplicate page 0 and page 2
        let new_ids = doc.duplicate(&[ids[0], ids[2]]).unwrap();
        assert_eq!(new_ids.len(), 2);
        assert_eq!(doc.page_count(), 5);

        // Document order: [ids[0], new_ids[0], ids[1], ids[2], new_ids[1]]
        assert_eq!(doc.pages()[0].id, ids[0]);
        assert_eq!(doc.pages()[1].id, new_ids[0]);
        assert_eq!(doc.pages()[2].id, ids[1]);
        assert_eq!(doc.pages()[3].id, ids[2]);
        assert_eq!(doc.pages()[4].id, new_ids[1]);

        // Copies inherit source properties
        assert_eq!(
            doc.pages()[1].source_page_number,
            doc.pages()[0].source_page_number
        );
        assert_eq!(
            doc.pages()[4].source_page_number,
            doc.pages()[3].source_page_number
        );
    }

    #[test]
    fn test_duplicate_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.select(ids[0]);
        let new_ids = doc.duplicate_selection().unwrap();
        assert_eq!(new_ids.len(), 1);
        assert_eq!(doc.page_count(), 3);
        assert_eq!(doc.pages()[1].id, new_ids[0]);
    }

    #[test]
    fn test_rotate_pages() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Rotate page 1 by 90
        doc.rotate(&[ids[1]], 90).unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 0);
        assert_eq!(doc.page(ids[1]).unwrap().rotation, 90);
        assert_eq!(doc.page(ids[2]).unwrap().rotation, 0);

        // Rotate again by 180 → 270
        doc.rotate(&[ids[1]], 180).unwrap();
        assert_eq!(doc.page(ids[1]).unwrap().rotation, 270);

        // Rotate by 270 wraps to 180
        doc.rotate(&[ids[1]], 270).unwrap();
        assert_eq!(doc.page(ids[1]).unwrap().rotation, 180);
    }

    #[test]
    fn test_rotate_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.select(ids[1]);
        doc.rotate_selection(90).unwrap();
        assert_eq!(doc.page(ids[1]).unwrap().rotation, 90);
    }

    #[test]
    fn test_rotate_invalid_angle() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 1);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        let err = doc.rotate(&ids, 45).unwrap_err();
        assert!(matches!(err, OrganizerError::InvalidRotation(45)));
    }

    #[test]
    fn test_rotate_negative_angle() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 1);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // -90 is 270 degrees counter-clockwise
        doc.rotate(&ids, -90).unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 270);
    }

    #[test]
    fn test_rotate_imports_source_rotation() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("rot.pdf");
        create_rotated_pdf(&pdf, 2, 90);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Imported rotation is 90
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 90);
        assert_eq!(doc.page(ids[1]).unwrap().rotation, 90);

        // Rotate by 90 more → 180
        doc.rotate(&[ids[0]], 90).unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 180);
    }

    // -----------------------------------------------------------------------
    // Selection tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Single select
        doc.select(ids[2]);
        assert_eq!(doc.selection(), &[ids[2]]);
        assert!(doc.is_selected(ids[2]));
        assert!(!doc.is_selected(ids[0]));

        // Toggle adds
        doc.toggle_select(ids[0]);
        assert_eq!(doc.selection(), &[ids[0], ids[2]]); // sorted by position

        // Toggle removes
        doc.toggle_select(ids[2]);
        assert_eq!(doc.selection(), &[ids[0]]);

        // Range select
        doc.select_range(1, 3);
        assert_eq!(doc.selection(), &[ids[1], ids[2], ids[3]]);

        // Select all
        doc.select_all();
        assert_eq!(doc.selection().len(), 4);

        // Clear
        doc.clear_selection();
        assert!(doc.selection().is_empty());
    }

    #[test]
    fn test_set_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Pass out of order and including a nonexistent ID
        doc.set_selection(&[ids[3], PageId::new(9999), ids[1]]);
        assert_eq!(doc.selection(), &[ids[1], ids[3]]); // in document order, invalid ignored
    }

    // -----------------------------------------------------------------------
    // Undo / Redo tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_undo_redo_delete() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.delete(&[ids[1]]).unwrap();
        assert_eq!(doc.page_count(), 2);

        doc.undo().unwrap();
        assert_eq!(doc.page_count(), 3);
        assert_eq!(doc.pages()[1].id, ids[1]);

        doc.redo().unwrap();
        assert_eq!(doc.page_count(), 2);
        assert_eq!(doc.pages()[0].id, ids[0]);
        assert_eq!(doc.pages()[1].id, ids[2]);
    }

    #[test]
    fn test_undo_redo_rotate() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 1);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.rotate(&[ids[0]], 90).unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 90);

        doc.undo().unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 0);

        doc.redo().unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 90);
    }

    #[test]
    fn test_undo_redo_move() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.move_page(ids[0], 2).unwrap();
        assert_eq!(doc.pages()[2].id, ids[0]);

        doc.undo().unwrap();
        assert_eq!(doc.pages()[0].id, ids[0]);

        doc.redo().unwrap();
        assert_eq!(doc.pages()[2].id, ids[0]);
    }

    #[test]
    fn test_undo_redo_duplicate() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.duplicate(&[ids[0]]).unwrap();
        assert_eq!(doc.page_count(), 3);

        doc.undo().unwrap();
        assert_eq!(doc.page_count(), 2);

        doc.redo().unwrap();
        assert_eq!(doc.page_count(), 3);
    }

    #[test]
    fn test_undo_clears_redo() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.rotate(&[ids[0]], 90).unwrap();
        doc.undo().unwrap();
        assert!(doc.can_redo());

        // A new mutation invalidates the redo stack
        doc.rotate(&[ids[0]], 180).unwrap();
        assert!(!doc.can_redo());
    }

    #[test]
    fn test_bounded_undo() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 1);

        // Limit to 3 undo steps
        let mut doc = OrganizerDocument::with_undo_limit(3);
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // 5 mutations
        for _ in 0..5 {
            doc.rotate(&[ids[0]], 90).unwrap();
        }

        // Only 3 should be undoable
        assert_eq!(doc.undo_depth(), 3);
        assert!(doc.undo().is_ok());
        assert!(doc.undo().is_ok());
        assert!(doc.undo().is_ok());
        assert!(doc.undo().is_err());
    }

    #[test]
    fn test_undo_empty() {
        let doc = OrganizerDocument::new();
        assert!(!doc.can_undo());
    }

    #[test]
    fn test_redo_empty() {
        let doc = OrganizerDocument::new();
        assert!(!doc.can_redo());
    }

    #[test]
    fn test_undo_error() {
        let mut doc = OrganizerDocument::new();
        let err = doc.undo().unwrap_err();
        assert!(matches!(err, OrganizerError::NothingToUndo));
    }

    #[test]
    fn test_redo_error() {
        let mut doc = OrganizerDocument::new();
        let err = doc.redo().unwrap_err();
        assert!(matches!(err, OrganizerError::NothingToRedo));
    }

    #[test]
    fn test_clear_history() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();
        doc.rotate(&[ids[0]], 90).unwrap();
        assert!(doc.can_undo());

        doc.clear_history();
        assert!(!doc.can_undo());
        assert!(!doc.can_redo());
    }

    // -----------------------------------------------------------------------
    // Export tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_export_basic() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();

        let out = dir.path().join("out.pdf");
        doc.export(&out).unwrap();

        assert!(out.exists());
        let result = Document::load(&out).unwrap();
        assert_eq!(result.get_pages().len(), 3);
    }

    #[test]
    fn extraction_excludes_private_pages_orphans_and_annotation_backreferences() {
        let dir = tempdir().unwrap();
        let input = dir.path().join("source.pdf");
        create_test_pdf(&input, 2);
        let mut source = Document::load(&input).unwrap();
        let source_pages = source.get_pages();
        let public = source_pages[&1];
        let private = source_pages[&2];
        let private_content = source.add_object(Stream::new(
            dictionary! {},
            b"BT (PRIVATE-PAGE-MARKER) Tj ET".to_vec(),
        ));
        source
            .get_dictionary_mut(private)
            .unwrap()
            .set("Contents", private_content);
        source.add_object(Stream::new(
            dictionary! {},
            b"PRIVATE-ORPHAN-MARKER".to_vec(),
        ));
        let annotation = source.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "P" => public,
            "Dest" => vec![Object::Reference(private), Object::Name(b"Fit".to_vec())],
        });
        source
            .get_dictionary_mut(public)
            .unwrap()
            .set("Annots", vec![Object::Reference(annotation)]);
        source.save(&input).unwrap();
        let original = std::fs::read(&input).unwrap();

        let mut organizer = OrganizerDocument::new();
        let pages = organizer.import(&input, &HashMap::new()).unwrap();
        let output = dir.path().join("public-only.pdf");
        organizer.extract(&pages[..1], &output).unwrap();
        let exported = Document::load(&output).unwrap();
        assert_eq!(exported.get_pages().len(), 1);
        assert!(exported.extract_text(&[1]).unwrap().contains("Page 1"));
        assert_eq!(
            exported
                .objects
                .values()
                .filter(|object| {
                    object
                        .as_dict()
                        .ok()
                        .and_then(|dictionary| dictionary.get(b"Type").ok())
                        .and_then(|kind| kind.as_name().ok())
                        == Some(b"Page")
                })
                .count(),
            1,
            "unselected pages must not survive as unreachable objects",
        );
        for object in exported.objects.values() {
            if let Object::Stream(stream) = object {
                let decoded = if stream.dict.has(b"Filter") {
                    stream.decompressed_content().unwrap()
                } else {
                    stream.content.clone()
                };
                assert!(
                    !decoded
                        .windows(b"PRIVATE-".len())
                        .any(|part| part == b"PRIVATE-")
                );
            }
        }
        let page = exported.get_pages()[&1];
        let annots = exported
            .get_dictionary(page)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let annotation = exported
            .get_dictionary(annots[0].as_reference().unwrap())
            .unwrap();
        assert_eq!(
            annotation.get(b"Dest").unwrap().as_array().unwrap()[0],
            Object::Null
        );
        assert_eq!(std::fs::read(&input).unwrap(), original);
    }

    #[test]
    fn repeated_page_exports_share_content_and_resources_without_page_identity_aliases() {
        let dir = tempdir().unwrap();
        let input = dir.path().join("source.pdf");
        create_test_pdf(&input, 1);
        let mut organizer = OrganizerDocument::new();
        let ids = organizer.import(&input, &HashMap::new()).unwrap();
        let pages = vec![organizer.page(ids[0]).unwrap().clone(); 40];
        let exported = organizer.build_document(&pages).unwrap();
        let page_ids: HashSet<_> = exported.get_pages().into_values().collect();
        assert_eq!(
            page_ids.len(),
            40,
            "duplicate pages need independent dictionaries"
        );
        for key in [b"Resources".as_slice(), b"Contents"] {
            let references: HashSet<_> = page_ids
                .iter()
                .map(|id| {
                    exported
                        .get_dictionary(*id)
                        .unwrap()
                        .get(key)
                        .unwrap()
                        .as_reference()
                        .unwrap()
                })
                .collect();
            assert_eq!(
                references.len(),
                1,
                "source resources must be remapped once"
            );
        }
        assert!(exported.objects.len() < pages.len() + 10);
    }

    #[test]
    fn export_preserves_inherited_boxes_and_each_pages_effective_rotation() {
        let dir = tempdir().unwrap();
        let input = dir.path().join("inherited.pdf");
        create_test_pdf(&input, 2);
        let mut source = Document::load(&input).unwrap();
        let pages = source.get_pages();
        let parent = source
            .get_dictionary(pages[&1])
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap();
        source.get_dictionary_mut(parent).unwrap().set("Rotate", 90);
        source.get_dictionary_mut(parent).unwrap().set(
            "CropBox",
            vec![10.into(), 20.into(), 590.into(), 760.into()],
        );
        source
            .get_dictionary_mut(parent)
            .unwrap()
            .set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
        for id in pages.values() {
            source.get_dictionary_mut(*id).unwrap().remove(b"MediaBox");
        }
        source
            .get_dictionary_mut(pages[&2])
            .unwrap()
            .set("Rotate", 180);
        source.save(&input).unwrap();

        let mut organizer = OrganizerDocument::new();
        let ids = organizer.import(&input, &HashMap::new()).unwrap();
        assert_eq!(organizer.page(ids[0]).unwrap().rotation, 90);
        assert_eq!(organizer.page(ids[1]).unwrap().rotation, 180);
        organizer.rotate(&ids, 90).unwrap();
        let output = dir.path().join("rotated.pdf");
        organizer.export(&output).unwrap();
        let exported = Document::load(&output).unwrap();
        for (number, expected_rotation) in [(1, 180), (2, 270)] {
            let id = exported.get_pages()[&number];
            assert_eq!(source_page_rotation(&exported, id), expected_rotation);
            assert_eq!(
                effective_page_box(&exported, id, b"MediaBox").unwrap(),
                vec![0., 0., 612., 792.]
            );
            assert_eq!(
                effective_page_box(&exported, id, b"CropBox").unwrap(),
                vec![10., 20., 590., 760.]
            );
        }
    }

    #[test]
    fn export_validation_rejects_changed_content_or_crop_before_publication() {
        let dir = tempdir().unwrap();
        let input = dir.path().join("source.pdf");
        create_test_pdf(&input, 1);
        let mut organizer = OrganizerDocument::new();
        organizer.import(&input, &HashMap::new()).unwrap();
        let stage = dir.path().join("stage.pdf");
        let mut changed = organizer.build_document(organizer.pages()).unwrap();
        let id = changed.get_pages()[&1];
        let replacement = changed.add_object(Stream::new(
            dictionary! {},
            b"BT (wrong content) Tj ET".to_vec(),
        ));
        changed
            .get_dictionary_mut(id)
            .unwrap()
            .set("Contents", replacement);
        changed.save(&stage).unwrap();
        assert!(matches!(
            organizer.validate_export(&stage, organizer.pages()),
            Err(OrganizerError::ValidationFailed { .. })
        ));
        let mut changed = organizer.build_document(organizer.pages()).unwrap();
        let id = changed.get_pages()[&1];
        changed
            .get_dictionary_mut(id)
            .unwrap()
            .set("CropBox", vec![0.into(), 0.into(), 100.into(), 100.into()]);
        changed.save(&stage).unwrap();
        assert!(matches!(
            organizer.validate_export(&stage, organizer.pages()),
            Err(OrganizerError::ValidationFailed { .. })
        ));
    }

    #[test]
    fn test_export_preserves_text() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();

        let out = dir.path().join("out.pdf");
        doc.export(&out).unwrap();

        let result = Document::load(&out).unwrap();
        let text_p1 = result.extract_text(&[1]).unwrap_or_default();
        let text_p2 = result.extract_text(&[2]).unwrap_or_default();
        assert!(
            text_p1.contains("Page 1"),
            "page 1 text not preserved: {text_p1}"
        );
        assert!(
            text_p2.contains("Page 2"),
            "page 2 text not preserved: {text_p2}"
        );
    }

    #[test]
    fn test_export_rotation() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.rotate(&[ids[0]], 90).unwrap();
        doc.rotate(&[ids[1]], 270).unwrap();

        let out = dir.path().join("rotated.pdf");
        doc.export(&out).unwrap();

        let result = Document::load(&out).unwrap();
        let pages = result.get_pages();
        let mut sorted: Vec<(u32, ObjectId)> = pages.into_iter().collect();
        sorted.sort_by_key(|&(n, _)| n);

        let rot1 = result
            .get_dictionary(sorted[0].1)
            .unwrap()
            .get(b"Rotate")
            .and_then(Object::as_i64)
            .unwrap_or(0);
        let rot2 = result
            .get_dictionary(sorted[1].1)
            .unwrap()
            .get(b"Rotate")
            .and_then(Object::as_i64)
            .unwrap_or(0);

        assert_eq!(rot1, 90);
        assert_eq!(rot2, 270);
    }

    #[test]
    fn test_export_multi_source_order() {
        let dir = tempdir().unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        create_test_pdf(&pdf_a, 2);
        create_test_pdf(&pdf_b, 2);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids_a = doc.import(&pdf_a, &pw).unwrap();
        let ids_b = doc.import(&pdf_b, &pw).unwrap();

        // Interleave order: B1, A2, A1, B2
        doc.move_page(ids_b[0], 0).unwrap();
        doc.move_page(ids_a[1], 1).unwrap();

        let out = dir.path().join("mixed.pdf");
        doc.export(&out).unwrap();

        let result = Document::load(&out).unwrap();
        assert_eq!(result.get_pages().len(), 4);

        let text_p1 = result.extract_text(&[1]).unwrap_or_default();
        let text_p2 = result.extract_text(&[2]).unwrap_or_default();
        let text_p3 = result.extract_text(&[3]).unwrap_or_default();
        let text_p4 = result.extract_text(&[4]).unwrap_or_default();

        assert!(text_p1.contains("Page 1"));
        assert!(text_p2.contains("Page 2"));
        assert!(text_p3.contains("Page 1"));
        assert!(text_p4.contains("Page 2"));
    }

    #[test]
    fn test_export_empty_document() {
        let dir = tempdir().unwrap();
        let doc = OrganizerDocument::new();
        let out = dir.path().join("empty.pdf");
        let err = doc.export(&out).unwrap_err();
        assert!(matches!(err, OrganizerError::EmptyDocument));
    }

    #[test]
    fn test_export_no_clobber() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 1);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();

        let out = dir.path().join("existing.pdf");
        std::fs::write(&out, b"existing").unwrap();

        let err = doc.export(&out).unwrap_err();
        assert!(matches!(err, OrganizerError::OutputExists { .. }));

        // Verify existing file is untouched
        assert_eq!(std::fs::read(&out).unwrap(), b"existing");
    }

    // -----------------------------------------------------------------------
    // Extract tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_pages() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Extract pages 1 and 3
        let out = dir.path().join("extracted.pdf");
        doc.extract(&[ids[1], ids[3]], &out).unwrap();

        let result = Document::load(&out).unwrap();
        assert_eq!(result.get_pages().len(), 2);

        let t1 = result.extract_text(&[1]).unwrap_or_default();
        let t2 = result.extract_text(&[2]).unwrap_or_default();
        assert!(t1.contains("Page 2"));
        assert!(t2.contains("Page 4"));
    }

    #[test]
    fn test_extract_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.select(ids[0]);
        doc.toggle_select(ids[2]);

        let out = dir.path().join("extracted_sel.pdf");
        doc.extract_selection(&out).unwrap();

        let result = Document::load(&out).unwrap();
        assert_eq!(result.get_pages().len(), 2);
    }

    // -----------------------------------------------------------------------
    // Split tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_split() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 5);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();

        // Split points [2, 4] → [0, 1] (2 pages), [2, 3] (2 pages), [4] (1 page)
        let out_dir = dir.path().join("split_out");
        let files = doc.split(&[2, 4], &out_dir, "segment").unwrap();

        assert_eq!(files.len(), 3);
        assert_eq!(Document::load(&files[0]).unwrap().get_pages().len(), 2);
        assert_eq!(Document::load(&files[1]).unwrap().get_pages().len(), 2);
        assert_eq!(Document::load(&files[2]).unwrap().get_pages().len(), 1);
    }

    #[test]
    fn test_split_no_split_points() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();

        let out_dir = dir.path().join("split_single");
        let files = doc.split(&[], &out_dir, "single").unwrap();
        assert_eq!(files.len(), 1);

        let d = Document::load(&files[0]).unwrap();
        assert_eq!(d.get_pages().len(), 3);
    }

    // -----------------------------------------------------------------------
    // Malformed / Nonexistent PDF tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_import_malformed_pdf() {
        let dir = tempdir().unwrap();
        let bad = dir.path().join("bad.pdf");
        create_malformed_file(&bad);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let err = doc.import(&bad, &pw).unwrap_err();
        assert!(matches!(err, OrganizerError::MalformedPdf { .. }));
    }

    #[test]
    fn test_import_corrupted_pdf_with_header() {
        let dir = tempdir().unwrap();
        let bad = dir.path().join("corrupt_with_header.pdf");
        create_corrupt_pdf_with_header(&bad);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let err = doc.import(&bad, &pw).unwrap_err();
        assert!(matches!(err, OrganizerError::MalformedPdf { .. }));
    }

    #[test]
    fn test_import_nonexistent_pdf() {
        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let err = doc
            .import(Path::new("/nonexistent/file.pdf"), &pw)
            .unwrap_err();
        assert!(matches!(err, OrganizerError::Io(_)));
    }

    // -----------------------------------------------------------------------
    // Encrypted PDF tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_import_encrypted_no_password() {
        let dir = tempdir().unwrap();
        let enc = dir.path().join("encrypted.pdf");
        create_encrypted_pdf(&enc);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let err = doc.import(&enc, &pw).unwrap_err();
        assert!(
            matches!(err, OrganizerError::PasswordRequired { .. }),
            "expected PasswordRequired, got: {err:?}"
        );
    }

    #[test]
    fn test_import_encrypted_wrong_password() {
        let dir = tempdir().unwrap();
        let enc = dir.path().join("encrypted.pdf");
        create_encrypted_pdf(&enc);

        let mut doc = OrganizerDocument::new();
        let canon = enc.canonicalize().unwrap();
        let mut pw = HashMap::new();
        pw.insert(canon, "wrong_password".to_string());
        let err = doc.import(&enc, &pw).unwrap_err();
        assert!(
            matches!(err, OrganizerError::InvalidPassword { .. }),
            "expected InvalidPassword, got: {err:?}"
        );
    }

    #[test]
    fn test_import_encrypted_correct_password_decrypts_pages() {
        let dir = tempdir().unwrap();
        let enc = dir.path().join("encrypted.pdf");
        create_encrypted_pdf(&enc);
        let original = std::fs::read(&enc).unwrap();

        let mut doc = OrganizerDocument::new();
        let mut pw = HashMap::new();
        pw.insert(enc.clone(), "correct-password".to_string());
        let ids = doc.import(&enc, &pw).unwrap();
        assert_eq!(ids.len(), 1);

        let out = dir.path().join("decrypted.pdf");
        doc.export(&out).unwrap();
        let exported = Document::load(&out).unwrap();
        assert!(!exported.was_encrypted());
        assert_eq!(exported.get_pages().len(), 1);
        assert_eq!(std::fs::read(&enc).unwrap(), original);
    }

    #[test]
    fn test_password_for_same_filename_elsewhere_is_not_used() {
        let dir = tempdir().unwrap();
        let enc = dir.path().join("encrypted.pdf");
        create_encrypted_pdf(&enc);
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let decoy = other.join("encrypted.pdf");
        create_test_pdf(&decoy, 1);

        let mut doc = OrganizerDocument::new();
        let mut pw = HashMap::new();
        pw.insert(decoy, "correct-password".to_string());
        let err = doc.import(&enc, &pw).unwrap_err();
        assert!(
            matches!(err, OrganizerError::PasswordRequired { .. }),
            "expected PasswordRequired, got: {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Originals remain byte-identical
    // -----------------------------------------------------------------------

    #[test]
    fn test_originals_untouched() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("original.pdf");
        create_test_pdf(&pdf, 3);

        let original_bytes = std::fs::read(&pdf).unwrap();

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Perform mutations and exports
        doc.rotate(&[ids[0]], 90).unwrap();
        doc.move_page(ids[1], 0).unwrap();
        doc.delete(&[ids[2]]).unwrap();

        let out = dir.path().join("out.pdf");
        doc.export(&out).unwrap();

        // Re-read source and assert byte equality
        let after_bytes = std::fs::read(&pdf).unwrap();
        assert_eq!(
            original_bytes, after_bytes,
            "original source PDF was modified!"
        );
    }

    // -----------------------------------------------------------------------
    // PageId stability
    // -----------------------------------------------------------------------

    #[test]
    fn test_page_id_stability() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        let id0 = ids[0];
        let id1 = ids[1];
        let id2 = ids[2];
        let id3 = ids[3];

        // Move page 0 to position 2
        doc.move_page(id0, 2).unwrap();
        assert_eq!(doc.pages()[2].id, id0);
        assert_eq!(doc.pages()[0].id, id1);

        // Rotate page 0
        doc.rotate(&[id0], 90).unwrap();
        assert_eq!(doc.page(id0).unwrap().id, id0);
        assert_eq!(doc.page(id0).unwrap().rotation, 90);

        // Delete page 1
        doc.delete(&[id1]).unwrap();
        assert!(doc.page(id1).is_none());
        assert_eq!(doc.page(id0).unwrap().id, id0);
        assert_eq!(doc.page(id2).unwrap().id, id2);
        assert_eq!(doc.page(id3).unwrap().id, id3);

        // IDs should still be usable
        assert!(doc.page(id0).is_some());
        assert!(doc.page(id2).is_some());
        assert_eq!(doc.page(id0).unwrap().rotation, 90);
    }

    // -----------------------------------------------------------------------
    // Page count validation
    // -----------------------------------------------------------------------

    #[test]
    fn test_export_page_count_matches() {
        let dir = tempdir().unwrap();
        let pdf_a = dir.path().join("a.pdf");
        let pdf_b = dir.path().join("b.pdf");
        create_test_pdf(&pdf_a, 2);
        create_test_pdf(&pdf_b, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf_a, &pw).unwrap();
        doc.import(&pdf_b, &pw).unwrap();

        let out = dir.path().join("all.pdf");
        doc.export(&out).unwrap();

        let loaded = Document::load(&out).unwrap();
        assert_eq!(loaded.get_pages().len(), 5);
    }

    // -----------------------------------------------------------------------
    // Undo/redo after import
    // -----------------------------------------------------------------------

    #[test]
    fn test_undo_import() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 3);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        doc.import(&pdf, &pw).unwrap();
        assert_eq!(doc.page_count(), 3);

        doc.undo().unwrap();
        assert_eq!(doc.page_count(), 0);

        doc.redo().unwrap();
        assert_eq!(doc.page_count(), 3);
    }

    // -----------------------------------------------------------------------
    // Undo/redo reorder selection
    // -----------------------------------------------------------------------

    #[test]
    fn test_undo_reorder_selection() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.select(ids[3]);
        doc.reorder_selection(0).unwrap();
        // Now: [3, 0, 1, 2]
        assert_eq!(doc.pages()[0].id, ids[3]);

        doc.undo().unwrap();
        assert_eq!(doc.pages()[0].id, ids[0]);
        assert_eq!(doc.pages()[3].id, ids[3]);
    }

    // -----------------------------------------------------------------------
    // Export with rotation sourced from already-rotated PDF
    // -----------------------------------------------------------------------

    #[test]
    fn test_export_preserves_source_rotation_plus_user_rotation() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("rot.pdf");
        create_rotated_pdf(&pdf, 1, 90);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        // Source had 90; user rotates by 180 more → 270
        doc.rotate(&[ids[0]], 180).unwrap();
        assert_eq!(doc.page(ids[0]).unwrap().rotation, 270);

        let out = dir.path().join("out.pdf");
        doc.export(&out).unwrap();

        let result = Document::load(&out).unwrap();
        let pages = result.get_pages();
        let mut sorted: Vec<(u32, ObjectId)> = pages.into_iter().collect();
        sorted.sort_by_key(|&(n, _)| n);
        let rot = result
            .get_dictionary(sorted[0].1)
            .unwrap()
            .get(b"Rotate")
            .and_then(Object::as_i64)
            .unwrap_or(0);
        assert_eq!(rot, 270);
    }

    // -----------------------------------------------------------------------
    // Split with rotation preserved
    // -----------------------------------------------------------------------

    #[test]
    fn test_split_preserves_rotation() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("test.pdf");
        create_test_pdf(&pdf, 4);

        let mut doc = OrganizerDocument::new();
        let pw = HashMap::new();
        let ids = doc.import(&pdf, &pw).unwrap();

        doc.rotate(&[ids[0]], 90).unwrap();
        doc.rotate(&[ids[2]], 270).unwrap();

        let out_dir = dir.path().join("split_rot");
        let files = doc.split(&[2], &out_dir, "part").unwrap();

        let d1 = Document::load(&files[0]).unwrap();
        let pages1 = d1.get_pages();
        let mut sorted1: Vec<(u32, ObjectId)> = pages1.into_iter().collect();
        sorted1.sort_by_key(|&(n, _)| n);
        let rot0 = d1
            .get_dictionary(sorted1[0].1)
            .unwrap()
            .get(b"Rotate")
            .and_then(Object::as_i64)
            .unwrap_or(0);
        assert_eq!(rot0, 90);

        let d2 = Document::load(&files[1]).unwrap();
        let pages2 = d2.get_pages();
        let mut sorted2: Vec<(u32, ObjectId)> = pages2.into_iter().collect();
        sorted2.sort_by_key(|&(n, _)| n);
        let rot2 = d2
            .get_dictionary(sorted2[0].1)
            .unwrap()
            .get(b"Rotate")
            .and_then(Object::as_i64)
            .unwrap_or(0);
        assert_eq!(rot2, 270);
    }
}

#[cfg(test)]
mod repository_fixture_tests {
    use super::*;

    #[test]
    fn imports_repository_pdf_fixture() {
        // Cargo runs tests from the crate root, even after moving a cached build.
        let fixture = Path::new("../../tests/fixtures/sample.pdf");
        let mut organizer = OrganizerDocument::new();
        organizer
            .import(fixture, &HashMap::new())
            .expect("repository PDF fixture must import");
        assert_eq!(organizer.page_count(), 3);
    }
}
