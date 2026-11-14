// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native visual PDF organizer workspace.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::Read;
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
const THUMBNAIL_WIDTH: u32 = 160;
const THUMBNAIL_HEIGHT: u32 = 208;
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(30);
const THUMBNAIL_MAX_BYTES: u64 = 32 * 1024 * 1024;
const THUMBNAIL_QUEUE_LIMIT: usize = 32;
const MUTATION_RETRY: Duration = Duration::from_millis(10);

/// A page edit queued on the GTK thread until the shared model is free.
type Mutation = Box<dyn FnOnce(&OrganizerUi, &mut OrganizerDocument) -> Result<(), OrganizerError>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ThumbnailKey {
    id: PageId,
    rotation: i32,
}

impl From<&OrganizerPage> for ThumbnailKey {
    fn from(page: &OrganizerPage) -> Self {
        Self {
            id: page.id,
            rotation: page.rotation,
        }
    }
}

struct ThumbnailResult {
    output: Result<Option<PathBuf>, String>,
}

struct ThumbnailRequest {
    key: ThumbnailKey,
    output: PathBuf,
    result: Arc<Mutex<Option<ThumbnailResult>>>,
}

#[derive(Default)]
struct ThumbnailCache {
    entries: HashMap<ThumbnailKey, (PathBuf, u64, u64)>,
    bytes: u64,
    tick: u64,
}

impl ThumbnailCache {
    fn get(&mut self, id: ThumbnailKey) -> Option<PathBuf> {
        self.tick = self.tick.saturating_add(1);
        let entry = self.entries.get_mut(&id)?;
        entry.2 = self.tick;
        entry.0.is_file().then(|| entry.0.clone())
    }

    fn insert(&mut self, id: ThumbnailKey, path: PathBuf) {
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
    errors: gtk::Label,
    model: Arc<Mutex<OrganizerDocument>>,
    anchor: Cell<Option<usize>>,
    pictures: RefCell<HashMap<ThumbnailKey, gtk::Picture>>,
    rendering: RefCell<HashSet<ThumbnailKey>>,
    failed_thumbnails: RefCell<HashSet<ThumbnailKey>>,
    thumbnail_tx: mpsc::SyncSender<ThumbnailRequest>,
    thumbnail_dir: Arc<TempDir>,
    cancellation: CancellationToken,
    busy: Cell<bool>,
    refresh_pending: Cell<bool>,
    pending_mutations: RefCell<VecDeque<Mutation>>,
    mutation_retry_pending: Cell<bool>,
    model_controls: Vec<gtk::Widget>,
    import_failures: RefCell<Vec<String>>,
    cache: RefCell<ThumbnailCache>,
}

/// Open the dedicated PDF organizer with one or more source documents and
/// return its window so callers can react to it closing.
pub fn present_pdf_organizer(
    parent: Option<&adw::ApplicationWindow>,
    paths: Vec<PathBuf>,
) -> adw::Window {
    let window = adw::Window::builder()
        .title("Organize PDF")
        .default_width(980)
        .default_height(720)
        .build();
    window.set_transient_for(parent);
    window.set_modal(parent.is_some());
    if let Some(application) = gio::Application::default()
        .and_then(|application| application.downcast::<adw::Application>().ok())
    {
        window.set_application(Some(&application));
    }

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
    let errors = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .selectable(true)
        .lines(4)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .margin_start(14)
        .margin_end(14)
        .visible(false)
        .build();
    errors.add_css_class("error");
    root.append(&errors);
    window.set_content(Some(&root));

    let thumbnail_dir = match tempfile::Builder::new()
        .prefix("entropy-thumbnails-")
        .tempdir()
    {
        Ok(directory) => directory,
        Err(error) => {
            let message = format!(
                "The organizer could not create its private preview cache ({error}); \
                 {} requested PDF file(s) were not opened.",
                paths.len()
            );
            status.set_label("Organizer unavailable");
            errors.set_label(&message);
            errors.set_tooltip_text(Some(&message));
            errors.set_visible(true);
            window.present();
            return window;
        }
    };
    let thumbnail_dir = Arc::new(thumbnail_dir);
    let cancellation = CancellationToken::new();
    let model = Arc::new(Mutex::new(OrganizerDocument::new()));
    let (thumbnail_tx, thumbnail_rx) = mpsc::sync_channel(THUMBNAIL_QUEUE_LIMIT);
    spawn_thumbnail_worker(
        thumbnail_rx,
        Arc::clone(&model),
        Arc::clone(&thumbnail_dir),
        cancellation.clone(),
    );
    let model_controls = vec![
        add.clone().upcast(),
        undo.clone().upcast(),
        redo.clone().upcast(),
        export.clone().upcast(),
        toolbar.clone().upcast(),
        flow.clone().upcast(),
    ];

    let ui = Rc::new(OrganizerUi {
        window,
        flow,
        status,
        errors,
        model,
        anchor: Cell::new(None),
        pictures: RefCell::new(HashMap::new()),
        rendering: RefCell::new(HashSet::new()),
        failed_thumbnails: RefCell::new(HashSet::new()),
        thumbnail_tx,
        thumbnail_dir,
        cancellation,
        busy: Cell::new(false),
        refresh_pending: Cell::new(false),
        pending_mutations: RefCell::new(VecDeque::new()),
        mutation_retry_pending: Cell::new(false),
        model_controls,
        import_failures: RefCell::new(Vec::new()),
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
        if let Some(ui) = release_on_close.borrow().as_ref() {
            // Stops UI polling, the preview worker and its Ghostscript process group.
            ui.cancellation.cancel();
            ui.pending_mutations.borrow_mut().clear();
        }
        release_on_close.borrow_mut().take();
        glib::Propagation::Proceed
    });
    ui.window.present();
    import_queue(&ui, paths);
    ui.window.clone()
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
        if !ui.can_start_model_work() {
            return;
        }
        ui.set_busy(true);
        let dialog = gtk::FileDialog::builder()
            .title("Add PDF files")
            .modal(true)
            .build();
        let weak = Rc::downgrade(&ui);
        dialog.open_multiple(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_busy(false);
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
    let mutation = Rc::new(mutation);
    button.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        let mutation = Rc::clone(&mutation);
        ui.mutate(move |_, document| mutation(document));
    });
}

fn install_keyboard_actions(ui: &Rc<OrganizerUi>) {
    let keys = gtk::EventControllerKey::new();
    let weak = Rc::downgrade(ui);
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        let Some(ui) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        if ui.busy.get() {
            return glib::Propagation::Proceed;
        }
        if key == gdk::Key::Delete || key == gdk::Key::BackSpace {
            ui.mutate(|_, document| document.delete_selection());
            return glib::Propagation::Stop;
        }
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) && key == gdk::Key::a {
            ui.mutate(|_, document| {
                document.select_all();
                Ok(())
            });
            return glib::Propagation::Stop;
        }
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) && key == gdk::Key::z {
            ui.mutate(move |_, document| {
                if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                    document.redo()
                } else {
                    document.undo()
                }
            });
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    ui.window.add_controller(keys);
}

impl OrganizerUi {
    /// Queue a page edit and apply it as soon as the model is free.
    ///
    /// The GTK thread never blocks on the model: previews briefly hold it while
    /// snapshotting a page, so edits wait in FIFO order instead of being dropped.
    /// Long imports/exports set `busy`, which disables editing outright.
    fn mutate(
        self: &Rc<Self>,
        mutation: impl FnOnce(&OrganizerUi, &mut OrganizerDocument) -> Result<(), OrganizerError>
        + 'static,
    ) -> bool {
        if self.busy.get() || self.cancellation.is_cancelled() {
            return false;
        }
        self.pending_mutations
            .borrow_mut()
            .push_back(Box::new(mutation));
        self.apply_pending_mutations();
        true
    }

    fn apply_pending_mutations(self: &Rc<Self>) {
        if self.cancellation.is_cancelled() {
            self.pending_mutations.borrow_mut().clear();
            return;
        }
        if self.pending_mutations.borrow().is_empty() {
            return;
        }
        let mut applied = false;
        let mut failures = Vec::new();
        match self.model.try_lock() {
            Ok(mut document) => loop {
                let next = self.pending_mutations.borrow_mut().pop_front();
                let Some(mutation) = next else { break };
                match mutation(self, &mut document) {
                    Ok(()) => applied = true,
                    Err(error) => failures.push(error.to_string()),
                }
            },
            Err(std::sync::TryLockError::WouldBlock) => {
                if !self.mutation_retry_pending.replace(true) {
                    let weak = Rc::downgrade(self);
                    glib::timeout_add_local_once(MUTATION_RETRY, move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.mutation_retry_pending.set(false);
                            ui.apply_pending_mutations();
                        }
                    });
                }
                return;
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                self.pending_mutations.borrow_mut().clear();
                failures.push("Organizer state is unavailable".to_string());
            }
        }
        if applied {
            self.refresh();
        }
        if !failures.is_empty() {
            self.set_error(&failures.join("\n"));
        }
    }

    /// Whole-document work must observe every edit the user already made.
    fn can_start_model_work(&self) -> bool {
        if self.busy.get() || self.cancellation.is_cancelled() {
            return false;
        }
        if !self.pending_mutations.borrow().is_empty() {
            self.set_status("Applying page changes; try again in a moment.");
            return false;
        }
        true
    }

    fn set_busy(self: &Rc<Self>, busy: bool) {
        self.busy.set(busy);
        for control in &self.model_controls {
            control.set_sensitive(!busy);
        }
        if !busy {
            self.refill_thumbnails();
        }
    }

    /// Show a transient error while keeping every failed import visible.
    fn set_error(&self, message: &str) {
        let failures = self.import_failures.borrow();
        let text = if failures.is_empty() {
            message.to_string()
        } else {
            format!("{message}\n{}", failures.join("\n"))
        };
        self.errors.set_label(&text);
        self.errors.set_tooltip_text(Some(&text));
        self.errors.set_visible(true);
    }

    /// Replace transient errors with the persistent import failure list.
    fn show_import_failures(&self) {
        let failures = self.import_failures.borrow();
        if failures.is_empty() {
            self.errors.set_label("");
            self.errors.set_tooltip_text(None);
            self.errors.set_visible(false);
        } else {
            let text = failures.join("\n");
            self.errors.set_label(&text);
            self.errors.set_tooltip_text(Some(&text));
            self.errors.set_visible(true);
        }
    }

    fn set_status(&self, message: &str) {
        self.status.set_label(message);
    }

    fn refresh(self: &Rc<Self>) {
        let (pages, selected, can_undo, can_redo) = match self.model.try_lock() {
            Ok(document) => (
                document.pages().to_vec(),
                document.selection().iter().copied().collect::<HashSet<_>>(),
                document.can_undo(),
                document.can_redo(),
            ),
            Err(std::sync::TryLockError::WouldBlock) => {
                if !self.refresh_pending.replace(true) {
                    let weak = Rc::downgrade(self);
                    glib::timeout_add_local_once(Duration::from_millis(25), move || {
                        if let Some(ui) = weak.upgrade() {
                            ui.refresh_pending.set(false);
                            if !ui.cancellation.is_cancelled() && !ui.busy.get() {
                                ui.refresh();
                            }
                        }
                    });
                }
                return;
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                self.set_error("Organizer state is unavailable");
                return;
            }
        };
        while let Some(child) = self.flow.first_child() {
            self.flow.remove(&child);
        }
        self.pictures.borrow_mut().clear();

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
        self.show_import_failures();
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
        self.pictures
            .borrow_mut()
            .insert(ThumbnailKey::from(&page), picture.clone());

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
            if ui.busy.get() {
                return;
            }
            let modifiers = gesture.current_event_state();
            ui.mutate(move |ui, document| {
                if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                    document.select_range(ui.anchor.get().unwrap_or(index), index);
                } else if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
                    document.toggle_select(id);
                    ui.anchor.set(Some(index));
                } else {
                    document.select(id);
                    ui.anchor.set(Some(index));
                }
                Ok(())
            });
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
            ui.mutate(move |_, document| document.move_page(PageId::new(raw_id), index))
        });
        card.add_controller(drop);

        let weak = Rc::downgrade(self);
        picture.connect_map(move |_| {
            if let Some(ui) = weak.upgrade() {
                ui.request_thumbnail(ThumbnailKey::from(&page));
            }
        });
        card
    }

    fn request_thumbnail(self: &Rc<Self>, key: ThumbnailKey) {
        if self.busy.get()
            || self.cancellation.is_cancelled()
            || self.failed_thumbnails.borrow().contains(&key)
        {
            return;
        }
        if let Some(path) = self.cache.borrow_mut().get(key) {
            self.set_picture(key, &path);
            return;
        }
        if self.rendering.borrow().len() >= THUMBNAIL_QUEUE_LIMIT
            || !self.rendering.borrow_mut().insert(key)
        {
            return;
        }
        let output = self.thumbnail_dir.path().join(format!(
            "page-{}-{}.png",
            key.id.as_u64(),
            key.rotation
        ));
        let result = Arc::new(Mutex::new(None));
        let request = ThumbnailRequest {
            key,
            output,
            result: Arc::clone(&result),
        };
        match self.thumbnail_tx.try_send(request) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                self.rendering.borrow_mut().remove(&key);
                let weak = Rc::downgrade(self);
                glib::timeout_add_local_once(Duration::from_millis(25), move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.refill_thumbnails();
                    }
                });
                return;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.rendering.borrow_mut().remove(&key);
                self.failed_thumbnails.borrow_mut().insert(key);
                self.set_error(
                    "The page preview worker stopped. Close and reopen the organizer to retry.",
                );
                return;
            }
        }
        let weak = Rc::downgrade(self);
        poll_result(result, self.cancellation.clone(), move |thumbnail| {
            let Some(ui) = weak.upgrade() else { return };
            ui.rendering.borrow_mut().remove(&key);
            match thumbnail.output {
                Ok(Some(path)) => {
                    ui.cache.borrow_mut().insert(key, path.clone());
                    ui.set_picture(key, &path);
                }
                Ok(None) => {}
                Err(error) => {
                    ui.failed_thumbnails.borrow_mut().insert(key);
                    if let Some(picture) = ui.pictures.borrow().get(&key) {
                        picture.set_tooltip_text(Some(&format!("Preview unavailable: {error}")));
                    }
                }
            }
            ui.refill_thumbnails();
        });
    }

    fn refill_thumbnails(self: &Rc<Self>) {
        if self.cancellation.is_cancelled() || self.busy.get() {
            return;
        }
        // The mapped widgets retain demand when the bounded worker queue is full.
        // Do not consult the model here: imports and snapshots may hold its lock.
        let demand = self
            .pictures
            .borrow()
            .iter()
            .filter_map(|(&key, picture)| {
                (picture.is_mapped()
                    && picture.paintable().is_none()
                    && !self.rendering.borrow().contains(&key)
                    && !self.failed_thumbnails.borrow().contains(&key))
                .then_some(key)
            })
            .take(THUMBNAIL_QUEUE_LIMIT.saturating_sub(self.rendering.borrow().len()))
            .collect::<Vec<_>>();
        for key in demand {
            self.request_thumbnail(key);
        }
    }

    fn set_picture(&self, key: ThumbnailKey, path: &Path) {
        let Some(picture) = self.pictures.borrow().get(&key).cloned() else {
            return;
        };
        let file = gio::File::for_path(path);
        match gdk::Texture::from_file(&file) {
            Ok(texture)
                if texture.width() == THUMBNAIL_WIDTH as i32
                    && texture.height() == THUMBNAIL_HEIGHT as i32 =>
            {
                picture.set_paintable(Some(&texture));
            }
            Ok(_) | Err(_) => {
                self.failed_thumbnails.borrow_mut().insert(key);
                picture.set_tooltip_text(Some("Preview unavailable: invalid PNG image"));
            }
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
        ui.set_busy(false);
        ui.refresh();
        return;
    }
    if ui.cancellation.is_cancelled() {
        return;
    }
    ui.set_busy(true);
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
    poll_result(result, ui.cancellation.clone(), move |imported| {
        let Some(ui) = weak.upgrade() else { return };
        match imported {
            Ok(()) => {
                import_queue(&ui, paths);
            }
            Err(OrganizerError::PasswordRequired { .. }) => {
                prompt_password(&ui, path, paths);
            }
            Err(error @ OrganizerError::InvalidPassword { .. }) => {
                ui.set_error(&format!("{}: {error}", path.display()));
                prompt_password(&ui, path, paths);
            }
            Err(error) => {
                ui.import_failures
                    .borrow_mut()
                    .push(format!("{}: {error}", path.display()));
                ui.show_import_failures();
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

    let submitted = Rc::new(Cell::new(false));
    let closed_submission = Rc::clone(&submitted);
    let remaining_after_skip = remaining.clone();
    let skipped_path = path.clone();
    let weak = Rc::downgrade(ui);
    dialog.connect_closed(move |_| {
        if !closed_submission.replace(true)
            && let Some(ui) = weak.upgrade()
        {
            ui.import_failures.borrow_mut().push(format!(
                "{}: password entry was skipped; file was not imported",
                skipped_path.display()
            ));
            import_queue(&ui, remaining_after_skip.clone());
        }
    });
    let dialog_cancel = dialog.clone();
    cancel.connect_clicked(move |_| {
        dialog_cancel.close();
    });
    let dialog_open = dialog.clone();
    let password_open = password.clone();
    let weak = Rc::downgrade(ui);
    open.connect_clicked(move |_| {
        let Some(ui) = weak.upgrade() else { return };
        let entered = password_open.text().to_string();
        if submitted.replace(true) || ui.cancellation.is_cancelled() {
            return;
        }
        password_open.set_text("");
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
    if ui.busy.get() || ui.cancellation.is_cancelled() {
        return;
    }
    ui.set_busy(true);
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .initial_name(initial_name)
        .modal(true)
        .build();
    let weak = Rc::downgrade(ui);
    dialog.save(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.cancellation.is_cancelled() {
            return;
        }
        let Ok(file) = result else {
            ui.set_busy(false);
            return;
        };
        let Some(path) = file.path() else {
            ui.set_busy(false);
            ui.set_error("Choose a local output file.");
            return;
        };
        let model = Arc::clone(&ui.model);
        let outcome = Arc::new(Mutex::new(None));
        let worker_outcome = Arc::clone(&outcome);
        ui.set_status("Exporting and validating PDF…");
        ui.set_busy(true);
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
        poll_result(outcome, ui.cancellation.clone(), move |exported| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_busy(false);
            match exported {
                Ok(path) => ui.set_status(&format!("Validated PDF saved to {}", path.display())),
                Err(error) => ui.set_error(&error),
            }
        });
    });
}

fn choose_split_folder(ui: &Rc<OrganizerUi>) {
    if ui.busy.get() || ui.cancellation.is_cancelled() {
        return;
    }
    ui.set_busy(true);
    let dialog = gtk::FileDialog::builder()
        .title("Choose split output folder")
        .modal(true)
        .build();
    let weak = Rc::downgrade(ui);
    dialog.select_folder(Some(&ui.window), None::<&gio::Cancellable>, move |result| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.cancellation.is_cancelled() {
            return;
        }
        let Ok(folder) = result else {
            ui.set_busy(false);
            return;
        };
        let Some(path) = folder.path() else {
            ui.set_busy(false);
            ui.set_error("Choose a local output folder.");
            return;
        };
        let model = Arc::clone(&ui.model);
        let outcome = Arc::new(Mutex::new(None));
        let worker_outcome = Arc::clone(&outcome);
        ui.set_status("Splitting and validating PDFs…");
        ui.set_busy(true);
        std::thread::spawn(move || {
            let split = model
                .lock()
                .map_err(|_| "Organizer state is unavailable".to_string())
                .and_then(|document| {
                    let points = document
                        .selection()
                        .iter()
                        .filter_map(|id| document.index_of(*id))
                        .filter(|index| *index > 0)
                        .collect::<Vec<_>>();
                    document
                        .split(&points, &path, "split")
                        .map_err(|error| error.to_string())
                });
            if let Ok(mut slot) = worker_outcome.lock() {
                *slot = Some(split);
            }
        });
        let weak = Rc::downgrade(&ui);
        poll_result(outcome, ui.cancellation.clone(), move |split| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_busy(false);
            match split {
                Ok(paths) => ui.set_status(&format!("Created and validated {} PDFs", paths.len())),
                Err(error) => ui.set_error(&error),
            }
        });
    });
}

fn poll_result<T: 'static>(
    result: Arc<Mutex<Option<T>>>,
    cancellation: CancellationToken,
    callback: impl FnOnce(T) + 'static,
) {
    let callback = Rc::new(RefCell::new(Some(callback)));
    glib::timeout_add_local(Duration::from_millis(25), move || {
        if cancellation.is_cancelled() {
            return glib::ControlFlow::Break;
        }
        let value = result.try_lock().ok().and_then(|mut slot| slot.take());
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

fn spawn_thumbnail_worker(
    rx: mpsc::Receiver<ThumbnailRequest>,
    model: Arc<Mutex<OrganizerDocument>>,
    thumbnail_dir: Arc<TempDir>,
    cancellation: CancellationToken,
) {
    let install_root = crate::app::engine_install_root();
    std::thread::spawn(move || {
        // Keep the private cache alive until cancellation has reaped the renderer.
        let _thumbnail_dir = thumbnail_dir;

        let runner = install_root
            .and_then(|root| EngineBundle::open(root).map_err(|error| error.to_string()))
            .map(|bundle| Arc::new(ProcessRunner::new(Arc::new(bundle))));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        while !cancellation.is_cancelled() {
            let request = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(request) => request,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if cancellation.is_cancelled() {
                break;
            }
            let output = match (&runner, &runtime) {
                (Ok(runner), Ok(runtime)) => runtime.block_on(render_thumbnail_snapshot(
                    runner,
                    &model,
                    &request.key,
                    &request.output,
                    &cancellation,
                )),
                (Err(error), _) => Err(error.clone()),
                (_, Err(error)) => Err(format!("thumbnail runtime failed: {error}")),
            };
            if let Ok(mut slot) = request.result.lock() {
                *slot = Some(ThumbnailResult { output });
            }
        }
    });
}

async fn render_thumbnail_snapshot(
    runner: &ProcessRunner,
    model: &Arc<Mutex<OrganizerDocument>>,
    key: &ThumbnailKey,
    output: &Path,
    cancellation: &CancellationToken,
) -> Result<Option<PathBuf>, String> {
    if cancellation.is_cancelled() {
        return Err("cancelled".to_string());
    }
    let snapshot_dir = TempDir::new_in(output.parent().ok_or("missing thumbnail directory")?)
        .map_err(|error| error.to_string())?;
    let extract_path = snapshot_dir.path().join("snapshot.pdf");
    let rendered_path = snapshot_dir.path().join("preview.png");
    {
        let document = model
            .lock()
            .map_err(|_| "organizer state lock was poisoned".to_string())?;
        let Some(page) = document.page(key.id) else {
            return Ok(None);
        };
        if page.rotation != key.rotation {
            return Ok(None);
        }
        document
            .extract(&[key.id], &extract_path)
            .map_err(|error| error.to_string())?;
    }
    if cancellation.is_cancelled() {
        return Err("cancelled".to_string());
    }
    let mut output_argument = OsString::from("-sOutputFile=");
    output_argument.push(&rendered_path);
    let spec = ProcessSpec::new(
        EngineKind::Ghostscript,
        [
            OsString::from("-dSAFER"),
            OsString::from("-dBATCH"),
            OsString::from("-dNOPAUSE"),
            OsString::from("-dQUIET"),
            OsString::from("-sDEVICE=png16m"),
            OsString::from("-r96"),
            OsString::from("-g160x208"),
            OsString::from("-dFIXEDMEDIA"),
            OsString::from("-dPDFFitPage"),
            OsString::from("-dUseCropBox"),
            OsString::from("-dFirstPage=1"),
            OsString::from("-dLastPage=1"),
            output_argument,
            extract_path.as_os_str().to_os_string(),
        ],
    )
    .wall_timeout(THUMBNAIL_TIMEOUT)
    .output_file_limit(THUMBNAIL_MAX_BYTES);
    let process = runner
        .run(spec, cancellation.clone(), None)
        .await
        .map_err(|error| error.to_string())?;
    if !process.success() {
        return Err(format!(
            "thumbnail renderer failed: {}",
            process.stderr_string_lossy()
        ));
    }
    let file = std::fs::File::open(&rendered_path).map_err(|error| error.to_string())?;
    if file.metadata().map_err(|error| error.to_string())?.len() > THUMBNAIL_MAX_BYTES {
        return Err("thumbnail exceeds its byte limit".to_string());
    }
    validate_thumbnail_png(file)?;
    if cancellation.is_cancelled() {
        return Err("cancelled".to_string());
    }
    std::fs::rename(&rendered_path, output).map_err(|error| error.to_string())?;
    Ok(Some(output.to_path_buf()))
}

/// Check the bounded encoded file before GTK is allowed to decode it.
fn validate_thumbnail_png(reader: impl Read) -> Result<(), String> {
    let mut bounded = reader.take(THUMBNAIL_MAX_BYTES + 1);
    let mut header = [0_u8; 33];
    bounded
        .read_exact(&mut header)
        .map_err(|error| error.to_string())?;
    if &header[..8] != b"\x89PNG\r\n\x1a\n"
        || u32::from_be_bytes(header[8..12].try_into().expect("PNG chunk length")) != 13
        || &header[12..16] != b"IHDR"
        || u32::from_be_bytes(header[16..20].try_into().expect("PNG width")) != THUMBNAIL_WIDTH
        || u32::from_be_bytes(header[20..24].try_into().expect("PNG height")) != THUMBNAIL_HEIGHT
    {
        return Err("thumbnail renderer produced an invalid PNG canvas".to_string());
    }
    // Discard through a fixed-size I/O buffer, never allocate the encoded output.
    let remaining =
        std::io::copy(&mut bounded, &mut std::io::sink()).map_err(|error| error.to_string())?;
    if header.len() as u64 + remaining > THUMBNAIL_MAX_BYTES {
        return Err("thumbnail exceeds its byte limit".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13_u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
        bytes
    }

    #[test]
    fn thumbnail_canvas_rejects_zero_oversized_and_noncanvas_dimensions() {
        for (width, height) in [(0, 208), (160, 0), (161, 208), (160, 209), (120, 156)] {
            assert!(validate_thumbnail_png(Cursor::new(png_header(width, height))).is_err());
        }
        assert!(validate_thumbnail_png(Cursor::new(png_header(160, 208))).is_ok());
        assert!(validate_thumbnail_png(Cursor::new(b"not a PNG")).is_err());
    }

    #[test]
    fn thumbnail_reader_stops_at_byte_cap_even_for_unbounded_input() {
        struct UnboundedPng {
            header: Cursor<Vec<u8>>,
            consumed: u64,
        }
        impl Read for UnboundedPng {
            fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
                let count = if self.header.position() < self.header.get_ref().len() as u64 {
                    self.header.read(output)?
                } else {
                    output.fill(0);
                    output.len()
                };
                self.consumed += count as u64;
                Ok(count)
            }
        }
        let mut reader = UnboundedPng {
            header: Cursor::new(png_header(160, 208)),
            consumed: 0,
        };
        assert!(validate_thumbnail_png(&mut reader).is_err());
        assert_eq!(reader.consumed, THUMBNAIL_MAX_BYTES + 1);
    }

    #[test]
    fn rotation_cache_entries_are_independent_and_restore_on_undo() {
        let directory = tempfile::tempdir().expect("temporary cache");
        let original = directory.path().join("original.png");
        let rotated = directory.path().join("rotated.png");
        std::fs::File::create(&original)
            .unwrap()
            .write_all(b"original pixels")
            .unwrap();
        std::fs::File::create(&rotated)
            .unwrap()
            .write_all(b"rotated pixels")
            .unwrap();
        let original_key = ThumbnailKey {
            id: PageId::new(1),
            rotation: 0,
        };
        let rotated_key = ThumbnailKey {
            id: PageId::new(1),
            rotation: 90,
        };
        let mut cache = ThumbnailCache::default();
        cache.insert(original_key, original.clone());
        assert!(cache.get(rotated_key).is_none());
        cache.insert(rotated_key, rotated.clone());
        assert_eq!(cache.get(original_key), Some(original));
        assert_eq!(cache.get(rotated_key), Some(rotated));
    }
}
