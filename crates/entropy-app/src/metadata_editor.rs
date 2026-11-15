// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small form for editing descriptive metadata (title, author, …).
//!
//! Fields shown depend on what the file type can store. For a single image or
//! PDF the current values are prefilled; a field the user does not change is
//! kept as is, and a field emptied by the user is removed from the file.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use entropy_core::detection::{DetectedFile, FileKind};
use entropy_core::jobs::MetadataFields;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Title,
    Author,
    Description,
    Copyright,
    Album,
    Date,
}

impl Field {
    fn label(self, kind: FileKind) -> &'static str {
        match (self, kind) {
            (Field::Title, _) => "Title",
            (Field::Author, FileKind::Audio | FileKind::Video) => "Artist",
            (Field::Author, _) => "Author",
            (Field::Description, FileKind::Pdf) => "Subject",
            (Field::Description, FileKind::Audio | FileKind::Video) => "Comment",
            (Field::Description, _) => "Description",
            (Field::Copyright, _) => "Copyright",
            (Field::Album, _) => "Album",
            (Field::Date, _) => "Date",
        }
    }

    fn slot(self, fields: &mut MetadataFields) -> &mut Option<String> {
        match self {
            Field::Title => &mut fields.title,
            Field::Author => &mut fields.author,
            Field::Description => &mut fields.description,
            Field::Copyright => &mut fields.copyright,
            Field::Album => &mut fields.album,
            Field::Date => &mut fields.date,
        }
    }
}

/// Fields each file kind can actually store.
fn fields_for(kind: FileKind) -> &'static [Field] {
    match kind {
        FileKind::Image => &[
            Field::Description,
            Field::Author,
            Field::Copyright,
            Field::Date,
        ],
        FileKind::Pdf => &[Field::Title, Field::Author, Field::Description],
        FileKind::Audio => &[
            Field::Title,
            Field::Author,
            Field::Album,
            Field::Date,
            Field::Description,
            Field::Copyright,
        ],
        _ => &[
            Field::Title,
            Field::Author,
            Field::Date,
            Field::Description,
            Field::Copyright,
        ],
    }
}

fn current_values(file: &DetectedFile) -> MetadataFields {
    match file.kind {
        FileKind::Image => entropy_engine::image_backend::read_image_metadata(&file.path),
        FileKind::Pdf => entropy_engine::pdf::read_pdf_metadata(&file.path),
        _ => MetadataFields::default(),
    }
}

/// Present the editor for `files` (all of one kind). `on_apply` receives the
/// changed fields only; `on_close` runs once when the dialog closes.
pub fn present_metadata_editor(
    parent: &adw::ApplicationWindow,
    files: &[DetectedFile],
    on_apply: impl FnOnce(MetadataFields) + 'static,
    on_close: impl FnOnce() + 'static,
) {
    let Some(first) = files.first() else {
        on_close();
        return;
    };
    let kind = first.kind;
    let mut current = if files.len() == 1 {
        current_values(first)
    } else {
        MetadataFields::default()
    };

    let dialog = adw::Dialog::builder()
        .title("Edit Metadata")
        .content_width(460)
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
    let cancel = gtk::Button::with_label("Cancel");
    let apply = gtk::Button::builder()
        .label("Save")
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&apply);
    toolbar.add_top_bar(&header);

    let group = adw::PreferencesGroup::builder()
        .title(match files {
            [file] => file
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            many => format!("{} files", many.len()),
        })
        .description(if files.len() == 1 {
            "Change any field. Clearing a field removes it from the file."
        } else {
            "Filled fields are written to every selected file; empty ones are left unchanged."
        })
        .margin_top(12)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();

    let rows: Rc<Vec<(Field, adw::EntryRow, String)>> = Rc::new(
        fields_for(kind)
            .iter()
            .map(|&field| {
                let original = field.slot(&mut current).clone().unwrap_or_default();
                let row = adw::EntryRow::builder()
                    .title(field.label(kind))
                    .text(&original)
                    .build();
                if field == Field::Date {
                    row.set_tooltip_text(Some("For example 2026-11-15"));
                }
                group.add(&row);
                (field, row, original)
            })
            .collect(),
    );

    // Only edited fields are sent; multi-file edits never clear values.
    let collect = {
        let rows = rows.clone();
        let many = files.len() > 1;
        move || {
            let mut fields = MetadataFields::default();
            for (field, row, original) in rows.iter() {
                let text = row.text().trim().to_owned();
                if text != *original && !(many && text.is_empty()) {
                    *field.slot(&mut fields) = Some(text);
                }
            }
            fields
        }
    };
    let collect = Rc::new(collect);
    for (_, row, _) in rows.iter() {
        let (apply, collect) = (apply.clone(), collect.clone());
        row.connect_changed(move |_| {
            apply.set_sensitive(collect().values().iter().any(|v| v.is_some()));
        });
    }

    toolbar.set_content(Some(&group));
    dialog.set_child(Some(&toolbar));

    {
        let dialog = dialog.clone();
        cancel.connect_clicked(move |_| {
            dialog.close();
        });
    }
    let on_apply = Rc::new(RefCell::new(Some(on_apply)));
    {
        let dialog = dialog.clone();
        apply.connect_clicked(move |_| {
            if let Some(callback) = on_apply.borrow_mut().take() {
                callback(collect());
            }
            dialog.close();
        });
    }
    dialog.present(Some(parent));
}

/// Whether every file can take metadata edits through one backend.
pub fn supports(files: &[DetectedFile]) -> bool {
    let Some(first) = files.first() else {
        return false;
    };
    files.iter().all(|f| f.kind == first.kind)
        && matches!(
            first.kind,
            FileKind::Image | FileKind::Pdf | FileKind::Audio | FileKind::Video
        )
        && files.iter().all(|f| !is_unsupported_image(&f.path, f.kind))
}

fn is_unsupported_image(path: &Path, kind: FileKind) -> bool {
    kind == FileKind::Image
        && !path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "tif" | "tiff"
            )
        })
}
