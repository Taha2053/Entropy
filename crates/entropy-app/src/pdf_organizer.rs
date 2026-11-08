// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native visual PDF organizer workspace.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use adw::prelude::*;
use entropy_engine::bundle::{EngineBundle, EngineKind};
use entropy_engine::pdf_organizer::{OrganizerDocument, OrganizerError, OrganizerPage, PageId};
use entropy_engine::{ProcessRunner, ProcessSpec};
use gtk::{gdk, gio, glib};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const THUMBNAIL_CACHE_LIMIT: u64 = 128 * 1024 * 1024;
const THUMBNAIL_MAX_BYTES: u64 = 32 * 1024 * 1024;

struct ThumbnailResult {
    page_id: PageId,
    output: Result<PathBuf, String>,
}

struct ThumbnailRequest {
    page: OrganizerPage,
    output: PathBuf,
    result: Arc<Mutex<Option<ThumbnailResult>>>,
}

#[derive(Default)]
struct ThumbnailCache {
    entries: HashMap<PageId, (PathBuf, u64, u64)>,
    bytes: u64,
    tick: u64,
}

impl ThumbnailCache {
    fn get(&mut self, id: PageId) -> Option<PathBuf> {
        self.tick = self.tick.saturating_add(1);
        let entry = self.entries.get_mut(&id)?;
        entry.2 = self.tick;
        entry.0.is_file().then(|| entry.0.clone())
    }

    fn insert(&mut self, id: PageId, path: PathBuf) {
        let Ok(metadata) = std::fs::metadata(&path) else {
            return;
        };
        let size = metadata.len();
        if size == 0 || size > THUMBNAIL_MAX_BYTES {
            let _ = std::fs::remove_file(path);
            return;
        }
        self.tick = self.tick.saturating_add(1);
        if let Some((old, old_size, _)) = self.entries.remove(&id) {
            self.bytes = self.bytes.saturating_sub(old_size);
            if old != path {
                let _ = std::fs::remove_file(old);
            }
        }
        self.bytes = self.bytes.saturating_add(size);
        self.entries.insert(id, (path, size, self.tick));
        while self.bytes > THUMBNAIL_CACHE_LIMIT {
            let Some((&oldest, _)) = self.entries.iter().min_by_key(|(_, entry)| entry.2) else {
                break;
            };
            if let Some((old_path, old_size, _)) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old_size);
                let _ = std::fs::remove_file(old_path);
            }
        }
    }
}

struct OrganizerUi {
    window: adw::Window,
    flow: gtk::FlowBox,
    status: gtk::Label,
    model: Arc<Mutex<OrganizerDocument>>,
    anchor: Cell<Option<usize>>,
    pictures: RefCell<HashMap<PageId, gtk::Picture>>,
    rendering: RefCell<HashSet<PageId>>,
    thumbnail_tx: mpsc::SyncSender<ThumbnailRequest>,
    thumbnail_dir: TempDir,
    cache: RefCell<ThumbnailCache>,
}

/// Open the dedicated PDF organizer with one or more source documents.
pub fn present_pdf_organizer(parent: &adw::ApplicationWindow, paths: Vec<PathBuf>) {
    let window = adw::Window::builder()
        .title("Organize PDF")
        .transient_for(parent)
        .modal(true)
        .default_width(980)
        .default_height(720)
        .build();

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let header = adw::HeaderBar::new();
    let add = gtk::Button::builder()
        .icon_name("entropy-add-symbolic")
        .tooltip_text("Add PDF files")
        .build();
    let undo = gtk::Button::builder()
        .icon_name("entropy-undo-symbolic")
        .tooltip_text("Undo")
        .build();
    let redo = gtk::Button::builder()
        .icon_name("entropy-redo-symbolic")
        .tooltip_text("Redo")
        .build();
    let export = gtk::Button::builder()
        .label("Export PDF")
        .css_classes(["suggested-action"])
        .build();
    header.pack_start(&add);
    header.pack_start(&undo);
    header.pack_start(&redo);
    header.pack_end(&export);
    root.append(&header);

    let toolbar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(12)
        .margin_end(12)
        .build();
    let duplicate = toolbar_button("entropy-duplicate-symbolic", "Duplicate");
    let rotate_left = toolbar_button("entropy-rotate-symbolic", "Rotate left");
    let rotate_right = toolbar_button("entropy-rotate-symbolic", "Rotate right");
    let delete = toolbar_button("entropy-trash-symbolic", "Delete");
    let extract = gtk::Button::with_label("Extract selection");
    let split = gtk::Button::with_label("Split at selection");
    for button in [
        &duplicate,
        &rotate_left,
        &rotate_right,
        &delete,
        &extract,
        &split,
    ] {
        toolbar.append(button);
    }
    root.append(&toolbar);

    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(14)
        .row_spacing(14)
        .homogeneous(true)
        .max_children_per_line(6)
        .min_children_per_line(2)
        .margin_top(16)
        .margin_bottom(24)
        .margin_start(18)
        .margin_end(18)
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&flow)
        .build();
    root.append(&scroller);

    let status = gtk::Label::builder()
        .label("Loading documents…")
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(14)
        .margin_end(14)
        .build();
    status.add_css_class("dim-label");
    root.append(&status);
    window.set_content(Some(&root));

    let thumbnail_dir = match tempfile::Builder::new()
        .prefix("entropy-thumbnails-")
        .tempdir()
    {
        Ok(directory) => directory,
        Err(error) => {
            status.set_label(&format!("Thumbnail cache unavailable: {error}"));
            tempfile::tempdir().expect("temporary directory must be available")
        }
    };
    let (thumbnail_tx, thumbnail_rx) = mpsc::sync_channel(32);
    spawn_thumbnail_worker(thumbnail_rx);

    let ui = Rc::new(OrganizerUi {
        window,
        flow,
        status,
        model: Arc::new(Mutex::new(OrganizerDocument::new())),
        anchor: Cell::new(None),
        pictures: RefCell::new(HashMap::new()),
        rendering: RefCell::new(HashSet::new()),
        thumbnail_tx,
        thumbnail_dir,
        cache: RefCell::new(ThumbnailCache::default()),
    });

    connect_actions(
        &ui,
        ActionButtons {
            add,
            undo,
            redo,
            duplicate,
            rotate_left,
            rotate_right,
            delete,
            extract,
            split,
            export,
        },
    );
    install_keyboard_actions(&ui);
    let keep_alive = Rc::new(RefCell::new(Some(Rc::clone(&ui))));
    let release_on_close = Rc::clone(&keep_alive);
    ui.window.connect_close_request(move |_| {
        release_on_close.borrow_mut().take();
        glib::Propagation::Proceed
    });
    ui.window.present();
    import_queue(&ui, paths);
}

struct ActionButtons {
    add: gtk::Button,
    undo: gtk::Button,
    redo: gtk::Button,
    duplicate: gtk::Button,
    rotate_left: gtk::Button,
    rotate_right: gtk::Button,
    delete: gtk::Button,
    extract: gtk::Button,
    split: gtk::Button,
    export: gtk::Button,
}

fn toolbar_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .build()
}

fn connect_actions(ui: &Rc<OrganizerUi>, buttons: ActionButtons) {
    let ActionButtons {
        add,
        undo,
        redo,
        duplicate,
        rotate_left,
        rotate_right,
        delete,
        extract,
        split,
        export,
    } = buttons;
    let weak = Rc::downgrade(ui);
    add.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        let dialog = gtk::FileDialog::builder()
            .title("Add PDF files")
            .modal(true)
            .build();
        let weak = Rc::downgrade(&ui);
        dialog.open_multiple(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
            let Some(ui) = weak.upgrade() else { return };
            if let Ok(files) = result {
                let paths = (0..files.n_items())
                    .filter_map(|index| files.item(index))
                    .filter_map(|item| item.downcast::<gio::File>().ok())
                    .filter_map(|file| file.path())
                    .collect();
                import_queue(&ui, paths);
            }
        });
    });

    connect_mutation(ui, undo, |document| document.undo().map(|_| ()));
    connect_mutation(ui, redo, |document| document.redo().map(|_| ()));
    connect_mutation(ui, duplicate, |document| {
        document.duplicate_selection().map(|_| ())
    });
    connect_mutation(ui, rotate_left, |document| document.rotate_selection(-90));
    connect_mutation(ui, rotate_right, |document| document.rotate_selection(90));
    connect_mutation(ui, delete, |document| document.delete_selection());

    let weak = Rc::downgrade(ui);
    extract.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        save_pdf_dialog(
            &ui,
            "Extract selected pages",
            "extracted.pdf",
            ExportKind::Selection,
        );
    });

    let weak = Rc::downgrade(ui);
    split.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        choose_split_folder(&ui);
    });

    let weak = Rc::downgrade(ui);
    export.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        save_pdf_dialog(
            &ui,
            "Export organized PDF",
            "organized.pdf",
            ExportKind::Document,
        );
    });
}

fn connect_mutation<F>(ui: &Rc<OrganizerUi>, button: gtk::Button, mutation: F)
where
    F: Fn(&mut OrganizerDocument) -> Result<(), OrganizerError> + 'static,
{
    let weak = Rc::downgrade(ui);
    button.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        let result = ui
            .model
            .lock()
            .map_err(|_| "Organizer state is unavailable".to_string())
            .and_then(|mut document| mutation(&mut document).map_err(|error| error.to_string()));
        match result {
            Ok(()) => ui.refresh(),
            Err(error) => ui.set_error(&error),
        }
    });
}

fn install_keyboard_actions(ui: &Rc<OrganizerUi>) {
    let keys = gtk::EventControllerKey::new();
    let weak = Rc::downgrade(ui);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(ui) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if key == gdk::Key::Delete || key == gdk::Key::BackSpace {
            if let Ok(mut document) = ui.model.lock() {
                let _ = document.delete_selection();
            }
            ui.refresh();
            return glib::Propagation::Stop;
        }
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) && key == gdk::Key::a {
            if let Ok(mut document) = ui.model.lock() {
                document.select_all();
            }
            ui.refresh();
            return glib::Propagation::Stop;
        }
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) && key == gdk::Key::z {
            if let Ok(mut document) = ui.model.lock() {
                let _ = if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                    document.redo()
                } else {
                    document.undo()
                };
            }
            ui.refresh();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    ui.window.add_controller(keys);
}

impl OrganizerUi {
    fn set_error(&self, message: &str) {
        self.status.set_label(message);
        self.status.add_css_class("error");
    }

    fn set_status(&self, message: &str) {
        self.status.remove_css_class("error");
        self.status.set_label(message);
    }

    fn refresh(self: &Rc<Self>) {
        while let Some(child) = self.flow.first_child() {
            self.flow.remove(&child);
        }
        self.pictures.borrow_mut().clear();

        let (pages, selected, can_undo, can_redo) = match self.model.lock() {
            Ok(document) => (
                document.pages().to_vec(),
                document.selection().iter().copied().collect::<HashSet<_>>(),
                document.can_undo(),
                document.can_redo(),
            ),
            Err(_) => {
                self.set_error("Organizer state is unavailable");
                return;
            }
        };

        for (index, page) in pages.iter().cloned().enumerate() {
            let card = self.page_card(index, page.clone(), selected.contains(&page.id));
            self.flow.insert(&card, -1);
        }
        self.set_status(&format!(
            "{} page{} · {} selected · Undo {} · Redo {}",
            pages.len(),
            if pages.len() == 1 { "" } else { "s" },
            selected.len(),
            if can_undo { "available" } else { "empty" },
            if can_redo { "available" } else { "empty" },
        ));
    }

    fn page_card(self: &Rc<Self>, index: usize, page: OrganizerPage, selected: bool) -> gtk::Box {
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .width_request(132)
            .margin_top(3)
            .margin_bottom(3)
            .margin_start(3)
            .margin_end(3)
            .build();
        card.add_css_class("card");
        if selected {
            card.add_css_class("accent");
        }

        let picture = gtk::Picture::builder()
            .width_request(120)
            .height_request(156)
            .can_shrink(true)
            .content_fit(gtk::ContentFit::Contain)
            .alternative_text(format!("Thumbnail for page {}", index + 1))
            .build();
        picture.add_css_class("thumbnail");
        card.append(&picture);
        self.pictures.borrow_mut().insert(page.id, picture.clone());

        let title = gtk::Label::builder()
            .label(format!("Page {}", index + 1))
            .xalign(0.5)
            .build();
        title.add_css_class("heading");
        card.append(&title);
        let source = page
            .source_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("PDF");
        let detail = gtk::Label::builder()
            .label(format!(
                "{source} · source {} · {}°",
                page.source_page_number, page.rotation
            ))
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .tooltip_text(page.source_path.display().to_string())
            .build();
        detail.add_css_class("caption");
        detail.add_css_class("dim-label");
        card.append(&detail);

        let click = gtk::GestureClick::new();
        let weak = Rc::downgrade(self);
        let id = page.id;
        click.connect_released(move |gesture, _, _, _| {
            let Some(ui) = weak.upgrade() else { return };
            let modifiers = gesture.current_event_state();
            if let Ok(mut document) = ui.model.lock() {
                if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                    document.select_range(ui.anchor.get().unwrap_or(index), index);
                } else if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                    document.toggle_select(id);
                    ui.anchor.set(Some(index));
                } else {
                    document.select(id);
                    ui.anchor.set(Some(index));
                }
            }
            ui.refresh();
        });
        card.add_controller(click);

        let drag = gtk::DragSource::builder()
            .actions(gdk::DragAction::MOVE)
            .build();
        let drag_id = page.id.to_string();
        drag.connect_prepare(move |_, _, _| {
            Some(gdk::ContentProvider::for_value(&drag_id.to_value()))
        });
        card.add_controller(drag);

        let drop = gtk::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let Ok(raw) = value.get::<String>() else {
                return false;
            };
            let Ok(raw_id) = raw.parse::<u64>() else {
                return false;
            };
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            let result = ui
                .model
                .lock()
                .ok()
                .and_then(|mut document| document.move_page(PageId::new(raw_id), index).ok());
            if result.is_some() {
                ui.refresh();
                true
            } else {
                false
            }
        });
        card.add_controller(drop);

        let weak = Rc::downgrade(self);
        picture.connect_map(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.request_thumbnail(page.clone());
            }
        });
        card
    }

    fn request_thumbnail(self: &Rc<Self>, page: OrganizerPage) {
        if let Some(path) = self.cache.borrow_mut().get(page.id) {
            self.set_picture(page.id, &path);
            return;
        }
        if !self.rendering.borrow_mut().insert(page.id) {
            return;
        }
        let output = self
            .thumbnail_dir
            .path()
            .join(format!("page-{}.png", page.id.as_u64()));
        let result = Arc::new(Mutex::new(None));
        let page_id = page.id;
        let request = ThumbnailRequest {
            page,
            output,
            result: Arc::clone(&result),
        };
        if self.thumbnail_tx.try_send(request).is_err() {
            self.rendering.borrow_mut().remove(&page_id);
            return;
        }
        let weak = Rc::downgrade(self);
        poll_result(result, move |thumbnail| {
            let Some(ui) = weak.upgrade() else { return };
            ui.rendering.borrow_mut().remove(&thumbnail.page_id);
            if let Ok(path) = thumbnail.output {
                ui.cache
                    .borrow_mut()
                    .insert(thumbnail.page_id, path.clone());
                ui.set_picture(thumbnail.page_id, &path);
            }
        });
    }

    fn set_picture(&self, id: PageId, path: &Path) {
        let Some(picture) = self.pictures.borrow().get(&id).cloned() else {
            return;
        };
        let file = gio::File::for_path(path);
        if let Ok(texture) = gdk::Texture::from_file(&file) {
            picture.set_paintable(Some(&texture));
        }
    }
}

fn import_queue(ui: &Rc<OrganizerUi>, paths: Vec<PathBuf>) {
    import_queue_with_password(ui, paths, None);
}

fn import_queue_with_password(
    ui: &Rc<OrganizerUi>,
    mut paths: Vec<PathBuf>,
    password: Option<String>,
) {
    if paths.is_empty() {
        ui.refresh();
        return;
    }
    let path = paths.remove(0);
    ui.set_status(&format!("Importing {}…", path.display()));
    let result = Arc::new(Mutex::new(None));
    let worker_result = Arc::clone(&result);
    let model = Arc::clone(&ui.model);
    let worker_path = path.clone();
    std::thread::spawn(move || {
        let imported = model
            .lock()
            .map_err(|_| OrganizerError::ValidationFailed {
                message: "organizer state lock was poisoned".to_string(),
            })
            .and_then(|mut document| {
                document
                    .import_with_password(&worker_path, password.as_deref())
                    .map(|_| ())
            });
        if let Ok(mut slot) = worker_result.lock() {
            *slot = Some(imported);
        }
    });
    let weak = Rc::downgrade(ui);
    poll_result(result, move |imported| {
        let Some(ui) = weak.upgrade() else { return };
        match imported {
            Ok(()) => {
                ui.refresh();
                import_queue(&ui, paths);
            }
            Err(OrganizerError::PasswordRequired { .. })
            | Err(OrganizerError::InvalidPassword { .. }) => {
                prompt_password(&ui, path, paths);
            }
            Err(error) => {
                ui.set_error(&error.to_string());
                import_queue(&ui, paths);
            }
        }
    });
}

fn prompt_password(ui: &Rc<OrganizerUi>, path: PathBuf, remaining: Vec<PathBuf>) {
    let dialog = adw::Dialog::builder()
        .title("PDF password required")
        .content_width(420)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    content.append(
        &gtk::Label::builder()
            .label(format!("Enter the password for {}", path.display()))
            .wrap(true)
            .xalign(0.0)
            .build(),
    );
    let password = gtk::PasswordEntry::builder().show_peek_icon(true).build();
    content.append(&password);
    let buttons = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::End)
        .build();
    let cancel = gtk::Button::with_label("Skip");
    let open = gtk::Button::builder()
        .label("Open")
        .css_classes(["suggested-action"])
        .build();
    buttons.append(&cancel);
    buttons.append(&open);
    content.append(&buttons);
    dialog.set_child(Some(&content));

    let dialog_cancel = dialog.clone();
    let remaining_after_skip = remaining.clone();
    let weak = Rc::downgrade(ui);
    cancel.connect_clicked(move |_| {
        dialog_cancel.close();
        if let Some(ui) = weak.upgrade() {
            import_queue(&ui, remaining_after_skip.clone());
        }
    });
    let dialog_open = dialog.clone();
    let password_open = password.clone();
    let weak = Rc::downgrade(ui);
    open.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        let entered = password_open.text().to_string();
        dialog_open.close();
        let mut retry = vec![path.clone()];
        retry.extend(remaining.clone());
        import_queue_with_password(&ui, retry, Some(entered));
    });
    dialog.present(Some(&ui.window));
    password.grab_focus();
}

enum ExportKind {
    Document,
    Selection,
}

fn save_pdf_dialog(ui: &Rc<OrganizerUi>, title: &str, initial_name: &str, kind: ExportKind) {
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .initial_name(initial_name)
        .modal(true)
        .build();
    let weak = Rc::downgrade(ui);
    dialog.save(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(file) = result else { return };
        let Some(path) = file.path() else { return };
        let model = Arc::clone(&ui.model);
        let outcome = Arc::new(Mutex::new(None));
        let worker_outcome = Arc::clone(&outcome);
        ui.set_status("Exporting and validating PDF…");
        std::thread::spawn(move || {
            let exported = model
                .lock()
                .map_err(|_| "Organizer state is unavailable".to_string())
                .and_then(|document| {
                    match kind {
                        ExportKind::Document => document.export(&path),
                        ExportKind::Selection => document.extract_selection(&path),
                    }
                    .map_err(|error| error.to_string())
                });
            if let Ok(mut slot) = worker_outcome.lock() {
                *slot = Some(exported.map(|_| path));
            }
        });
        let weak = Rc::downgrade(&ui);
        poll_result(outcome, move |exported| {
            let Some(ui) = weak.upgrade() else { return };
            match exported {
                Ok(path) => ui.set_status(&format!("Validated PDF saved to {}", path.display())),
                Err(error) => ui.set_error(&error),
            }
        });
    });
}

fn choose_split_folder(ui: &Rc<OrganizerUi>) {
    let dialog = gtk::FileDialog::builder()
        .title("Choose split output folder")
        .modal(true)
        .build();
    let weak = Rc::downgrade(ui);
    dialog.select_folder(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(folder) = result else { return };
        let Some(path) = folder.path() else { return };
        let (points, model) = match ui.model.lock() {
            Ok(document) => {
                let points = document
                    .selection()
                    .iter()
                    .filter_map(|id| document.index_of(*id))
                    .filter(|index| *index > 0)
                    .collect::<Vec<_>>();
                (points, Arc::clone(&ui.model))
            }
            Err(_) => {
                ui.set_error("Organizer state is unavailable");
                return;
            }
        };
        let outcome = Arc::new(Mutex::new(None));
        let worker_outcome = Arc::clone(&outcome);
        ui.set_status("Splitting and validating PDFs…");
        std::thread::spawn(move || {
            let split = model
                .lock()
                .map_err(|_| "Organizer state is unavailable".to_string())
                .and_then(|document| {
                    document
                        .split(&points, &path, "split")
                        .map_err(|error| error.to_string())
                });
            if let Ok(mut slot) = worker_outcome.lock() {
                *slot = Some(split);
            }
        });
        let weak = Rc::downgrade(&ui);
        poll_result(outcome, move |split| {
            let Some(ui) = weak.upgrade() else { return };
            match split {
                Ok(paths) => ui.set_status(&format!("Created and validated {} PDFs", paths.len())),
                Err(error) => ui.set_error(&error),
            }
        });
    });
}

fn poll_result<T: 'static>(result: Arc<Mutex<Option<T>>>, callback: impl FnOnce(T) + 'static) {
    let callback = Rc::new(RefCell::new(Some(callback)));
    glib::timeout_add_local(Duration::from_millis(25), move || {
        let value = result.lock().ok().and_then(|mut slot| slot.take());
        if let Some(value) = value {
            if let Some(callback) = callback.borrow_mut().take() {
                callback(value);
            }
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

fn spawn_thumbnail_worker(rx: mpsc::Receiver<ThumbnailRequest>) {
    let install_root = crate::app::engine_install_root();
    std::thread::spawn(move || {
        let runner = install_root
            .and_then(|root| EngineBundle::open(root).map_err(|error| error.to_string()))
            .map(|bundle| Arc::new(ProcessRunner::new(Arc::new(bundle))));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        while let Ok(request) = rx.recv() {
            let output = match (&runner, &runtime) {
                (Ok(runner), Ok(runtime)) => {
                    runtime.block_on(render_thumbnail(runner, &request.page, &request.output))
                }
                (Err(error), _) => Err(error.clone()),
                (_, Err(error)) => Err(format!("thumbnail runtime failed: {error}")),
            };
            if let Ok(mut slot) = request.result.lock() {
                *slot = Some(ThumbnailResult {
                    page_id: request.page.id,
                    output,
                });
            }
        }
    });
}

async fn render_thumbnail(
    runner: &ProcessRunner,
    page: &OrganizerPage,
    output: &Path,
) -> Result<PathBuf, String> {
    let page_number = page.source_page_number;
    let spec = ProcessSpec::new(
        EngineKind::Ghostscript,
        [
            OsString::from("-dSAFER"),
            OsString::from("-dBATCH"),
            OsString::from("-dNOPAUSE"),
            OsString::from("-dQUIET"),
            OsString::from("-sDEVICE=png16m"),
            OsString::from("-r96"),
            OsString::from("-dUseCropBox"),
            OsString::from(format!("-dFirstPage={page_number}")),
            OsString::from(format!("-dLastPage={page_number}")),
            OsString::from(format!("-sOutputFile={}", output.display())),
            page.source_path.as_os_str().to_os_string(),
        ],
    );
    let process = runner
        .run(spec, CancellationToken::new(), None)
        .await
        .map_err(|error| error.to_string())?;
    if !process.success() {
        return Err(format!(
            "thumbnail renderer failed: {}",
            process.stderr_string_lossy()
        ));
    }
    let bytes = std::fs::read(output).map_err(|error| error.to_string())?;
    if bytes.len() < 8
        || &bytes[..8] != b"\x89PNG\r\n\x1a\n"
        || bytes.len() as u64 > THUMBNAIL_MAX_BYTES
    {
        let _ = std::fs::remove_file(output);
        return Err("thumbnail renderer produced an invalid PNG".to_string());
    }
    Ok(output.to_path_buf())
}
