// SPDX-License-Identifier: AGPL-3.0-or-later
//! Selection model: holds the current set of detected files and exposes a GTK
//! strip widget with kind, size, and actionable error display.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use entropy_core::detection::{
    DetectedFile, DetectionError as CoreDetectionError, FileKind, detect_paths,
};
use gtk::prelude::*;

// ── Tiny helpers ────────────────────────────────────────────

/// Human-readable file size in SI-style.
fn human_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn kind_label(kind: FileKind) -> &'static str {
    match kind {
        FileKind::Image => "Image",
        FileKind::Video => "Video",
        FileKind::Audio => "Audio",
        FileKind::Pdf => "PDF",
        FileKind::Document => "Document",
        FileKind::Slide => "Slide",
        FileKind::Spreadsheet => "Spreadsheet",
        FileKind::Subtitle => "Subtitle",
        FileKind::Archive => "Archive",
        FileKind::Directory => "Folder",
        FileKind::Unknown => "Unknown",
    }
}

// ── Error entry ─────────────────────────────────────────────

/// A path that failed detection together with an actionable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionError {
    pub path: PathBuf,
    pub message: String,
    pub corrective_action: String,
}

// ── Selection state ─────────────────────────────────────────

/// Shared mutable selection state backing the strip widget.
#[derive(Debug, Clone, Default)]
pub struct SelectionState {
    pub files: Vec<DetectedFile>,
    pub errors: Vec<DetectionError>,
}

/// Listener callback invoked whenever the selection changes.
type SelectionListener = Box<dyn Fn(&SelectionState)>;

/// The `SelectionModel` owns the state and broadcasts changes.
#[derive(Clone)]
pub struct SelectionModel {
    state: Rc<RefCell<SelectionState>>,
    /// Listeners invoked whenever the selection changes.
    listeners: Rc<RefCell<Vec<SelectionListener>>>,
}

impl SelectionModel {
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(SelectionState::default())),
            listeners: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// Replace the entire selection from a set of paths.
    /// Runs detection synchronously (detection is header-only and bounded).
    pub fn set_paths(&self, paths: Vec<PathBuf>) {
        let (detected, raw_errors) = detect_paths(&paths);
        let mut errors = Vec::new();

        for err in raw_errors {
            let (path, message, corrective_action) = match err {
                CoreDetectionError::NotFound { path } => {
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    (
                        path,
                        format!("\"{file_name}\" does not exist."),
                        "Check that the file path is correct and try again.".to_string(),
                    )
                }
                CoreDetectionError::PermissionDenied { path } => {
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    (
                        path,
                        format!("Permission denied reading \"{file_name}\"."),
                        "Check file permissions or run with sufficient access.".to_string(),
                    )
                }
                CoreDetectionError::NotFileOrDirectory { path } => {
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    (
                        path,
                        format!("\"{file_name}\" is not a regular file or directory."),
                        "Select regular files or folders to process.".to_string(),
                    )
                }
                CoreDetectionError::Io { path, source } => {
                    let file_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    (
                        path,
                        format!("Error reading \"{file_name}\": {source}."),
                        "Ensure the storage media is mounted and the file is accessible."
                            .to_string(),
                    )
                }
            };
            errors.push(DetectionError {
                path,
                message,
                corrective_action,
            });
        }

        // Unknown files get an actionable note informing the user of supported formats.
        for f in &detected {
            if f.kind == FileKind::Unknown {
                let file_name = f
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| f.path.display().to_string());
                errors.push(DetectionError {
                    path: f.path.clone(),
                    message: format!("\"{file_name}\" has an unrecognised file type."),
                    corrective_action:
                        "Only common image, video, audio, PDF, and archive formats are supported."
                            .into(),
                });
            }
        }

        {
            let mut state = self.state.borrow_mut();
            state.files = detected;
            state.errors = errors;
        }
        self.notify();
    }

    /// Add paths to the existing selection without replacing currently selected items.
    pub fn add_paths(&self, new_paths: Vec<PathBuf>) {
        let mut current_paths = self.paths();
        for p in new_paths {
            if !current_paths.contains(&p) {
                current_paths.push(p);
            }
        }
        self.set_paths(current_paths);
    }

    /// Remove a specific file from the selection.
    pub fn remove_path(&self, target: &Path) {
        let remaining: Vec<PathBuf> = self
            .paths()
            .into_iter()
            .filter(|p| p.as_path() != target)
            .collect();
        self.set_paths(remaining);
    }

    /// Clear the selection entirely.
    pub fn clear(&self) {
        {
            let mut state = self.state.borrow_mut();
            state.files.clear();
            state.errors.clear();
        }
        self.notify();
    }

    pub fn is_empty(&self) -> bool {
        self.state.borrow().files.is_empty()
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.state
            .borrow()
            .files
            .iter()
            .map(|f| f.path.clone())
            .collect()
    }

    /// Register a change listener. Called on the main UI thread.
    pub fn connect_changed<F: Fn(&SelectionState) + 'static>(&self, f: F) {
        self.listeners.borrow_mut().push(Box::new(f));
    }

    /// Snapshot the current state.
    pub fn snapshot(&self) -> SelectionState {
        self.state.borrow().clone()
    }

    fn notify(&self) {
        let state = self.state.borrow();
        for cb in self.listeners.borrow().iter() {
            cb(&state);
        }
    }
}

impl Default for SelectionModel {
    fn default() -> Self {
        Self::new()
    }
}

// ── Strip widget ────────────────────────────────────────────

/// Builds the selection strip `gtk::Box` that observes a `SelectionModel` and
/// keeps the list up to date. Returns the outer container.
pub fn build_selection_strip(model: &SelectionModel) -> gtk::Box {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["selection-strip"])
        .build();

    let inner = container.clone();
    let model_clone = model.clone();

    // Initial + reactive rebuild.
    let rebuild = move || {
        // Remove all children.
        while let Some(child) = inner.first_child() {
            inner.remove(&child);
        }

        let state = model_clone.snapshot();

        if state.files.is_empty() && state.errors.is_empty() {
            return;
        }

        // Render each detected file.
        for file in &state.files {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(12)
                .css_classes(["selection-item"])
                .build();

            // Kind badge
            let badge_classes = if file.kind == FileKind::Unknown {
                vec!["selection-kind-badge", "selection-kind-unknown"]
            } else {
                vec!["selection-kind-badge"]
            };
            let badge = gtk::Label::builder()
                .label(kind_label(file.kind))
                .css_classes(badge_classes)
                .build();
            row.append(&badge);

            // File name
            let name = file
                .path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| file.path.display().to_string());
            let name_label = gtk::Label::builder()
                .label(&name)
                .css_classes(["selection-item-name"])
                .hexpand(true)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build();
            row.append(&name_label);

            // Size
            let size_label = gtk::Label::builder()
                .label(human_size(file.size))
                .css_classes(["selection-item-meta"])
                .build();
            row.append(&size_label);

            // MIME
            let mime_label = gtk::Label::builder()
                .label(&file.mime)
                .css_classes(["selection-item-meta"])
                .build();
            row.append(&mime_label);

            // Remove button
            let remove_btn = gtk::Button::builder()
                .icon_name("entropy-close-symbolic")
                .has_frame(false)
                .tooltip_text("Remove from selection")
                .css_classes(["flat", "circular"])
                .build();
            let path_for_remove = file.path.clone();
            let model_for_remove = model_clone.clone();
            remove_btn.connect_clicked(move |_| {
                model_for_remove.remove_path(&path_for_remove);
            });
            row.append(&remove_btn);

            container_append_accessible(&inner, &row, &name);
        }

        // Render actionable errors.
        for err in &state.errors {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .css_classes(["selection-item", "error-banner"])
                .build();

            let error_label = gtk::Label::builder()
                .label(&err.message)
                .css_classes(["selection-item-error"])
                .xalign(0.0)
                .wrap(true)
                .build();
            row.append(&error_label);

            let action_label = gtk::Label::builder()
                .label(format!("Action: {}", err.corrective_action))
                .css_classes(["error-banner-action"])
                .xalign(0.0)
                .wrap(true)
                .build();
            row.append(&action_label);

            inner.append(&row);
        }
    };

    let rebuild_clone = {
        let rebuild = rebuild.clone();
        move |_: &SelectionState| rebuild()
    };
    model.connect_changed(rebuild_clone);

    // Initial render.
    rebuild();

    container
}

fn container_append_accessible(container: &gtk::Box, widget: &gtk::Box, name: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
    container.append(widget);
}

// ── Tests ───────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_formats_correctly() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(1048576), "1.0 MiB");
        assert_eq!(human_size(1073741824), "1.0 GiB");
    }

    #[test]
    fn kind_labels_are_complete() {
        let kinds = [
            FileKind::Image,
            FileKind::Video,
            FileKind::Audio,
            FileKind::Pdf,
            FileKind::Document,
            FileKind::Slide,
            FileKind::Spreadsheet,
            FileKind::Subtitle,
            FileKind::Archive,
            FileKind::Directory,
            FileKind::Unknown,
        ];
        for k in kinds {
            assert!(!kind_label(k).is_empty());
        }
    }
}
