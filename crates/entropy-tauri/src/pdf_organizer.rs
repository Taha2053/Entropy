// SPDX-License-Identifier: AGPL-3.0-or-later
//! Native PDF organizer session.
//!
//! Every PDF operation stays in the shared
//! engine `OrganizerDocument`; this module owns the window, the native pickers,
//! the bounded Ghostscript page previews and the one session the dedicated
//! `pdf-organizer` WebView talks to. The renderer only ever sees an opaque
//! session id, opaque page ids and display names: source and output paths are
//! chosen, validated and consumed natively.
//!
//! There is at most one organizer session. Opening the organizer again while
//! it is running appends the new PDFs unless exporting or splitting. Closing
//! the window (or a failed load) revokes the session, cancels previews and
//! drops queued imports and any pending password. A window is never closed
//! while an export or split is writing, so no work is orphaned.
//!
//! Lock order is always `document` then `ctl`; `thumbs` is never held together
//! with either of them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::Read;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::Duration;

use entropy_core::detection::{DetectedFile, FileKind};
use entropy_core::jobs::JobId;
use entropy_desktop::desktop_trigger::paths::{MAX_DROPPED_PATHS, validate_local_paths};
use entropy_engine::pdf_organizer::{OrganizerDocument, OrganizerError, PageId};
use entropy_engine::{EngineBundle, EngineKind, ProcessRunner, ProcessSpec};
use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_dialog::DialogExt;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use crate::actions;
use crate::tool_window::{self, WindowGate};

/// Window label; the renderer-facing commands only work from this window.
pub const LABEL: &str = "pdf-organizer";
/// Page the window loads (a Vite entry next to `index.html`).
const URL: &str = "pdf-organizer.html";
/// Event carrying a complete [`View`] from background work to the renderer.
const EVENT_VIEW: &str = "pdf-organizer:view";
/// A window whose renderer never announces readiness is torn down after this.
const READY_TIMEOUT: Duration = Duration::from_secs(15);

// Preview bounds: fixed limits for the organizer.
const THUMBNAIL_CACHE_LIMIT: u64 = 128 * 1024 * 1024;
const THUMBNAIL_WIDTH: u32 = 160;
const THUMBNAIL_HEIGHT: u32 = 208;
const THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(30);
const THUMBNAIL_MAX_BYTES: u64 = 32 * 1024 * 1024;
const THUMBNAIL_QUEUE_LIMIT: usize = 32;

/// `pdf_organizer_thumbnail` rejection: queue full or operation running; retry later.
const THUMBNAIL_BUSY: &str = "thumbnail-busy";
/// `pdf_organizer_thumbnail` rejection: the page changed or was removed; drop the request.
const THUMBNAIL_STALE: &str = "thumbnail-stale";

/// Files that may wait in the import queue at once.
const MAX_PENDING_IMPORTS: usize = MAX_DROPPED_PATHS;
/// Hostile-renderer bound on a submitted password.
const MAX_PASSWORD_CHARS: usize = 1024;

const STATE_UNAVAILABLE: &str = "Organizer state is unavailable";
const BUSY_MESSAGE: &str = "Wait for the current operation to finish.";
const INACTIVE: &str = "This PDF organizer is no longer active";

// ---------------------------------------------------------------------------
// Wire types (display data only; never a path)
// ---------------------------------------------------------------------------

/// One page card.
#[derive(Debug, Clone, Serialize)]
pub struct PageView {
    id: u64,
    /// Index into [`View::sources`].
    source: u32,
    source_page: u32,
    rotation: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum BusyKind {
    Choosing,
    Importing,
    Exporting,
    Splitting,
}

impl BusyKind {
    fn write_name(self) -> Option<&'static str> {
        match self {
            Self::Exporting => Some("PDF export"),
            Self::Splitting => Some("PDF split"),
            Self::Choosing | Self::Importing => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BusyView {
    kind: BusyKind,
    label: String,
    /// Files finished in this import batch.
    done: usize,
    /// Files still waiting behind the current one.
    pending: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptView {
    file: String,
    /// The previous password was wrong.
    retry: bool,
}

/// Complete renderer state. Consumers apply it only when `revision` is newer.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    revision: u64,
    sources: Vec<String>,
    pages: Vec<PageView>,
    selected: Vec<u64>,
    can_undo: bool,
    can_redo: bool,
    busy: Option<BusyView>,
    prompt: Option<PromptView>,
    /// Imports that failed; kept for the whole session.
    failures: Vec<String>,
    notice: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Payload {
    session: String,
    view: View,
    thumbnail: ThumbnailSpec,
}

#[derive(Debug, Serialize)]
struct ThumbnailSpec {
    width: u32,
    height: u32,
}

/// Selection gesture; the wire form is `{ mode, page? }`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum SelectAction {
    Replace { page: u64 },
    Toggle { page: u64 },
    Range { page: u64 },
    All,
    Clear,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditAction {
    Undo,
    Redo,
    Duplicate,
    RotateLeft,
    RotateRight,
    Delete,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteKind {
    /// Export the whole organized document.
    Document,
    /// Extract the selected pages into a new PDF.
    Selection,
}

// ---------------------------------------------------------------------------
// Preview cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ThumbKey {
    id: PageId,
    rotation: i32,
}

#[derive(Default)]
struct ThumbnailCache {
    entries: HashMap<ThumbKey, (PathBuf, u64, u64)>,
    bytes: u64,
    tick: u64,
}

impl ThumbnailCache {
    fn get(&mut self, key: ThumbKey) -> Option<PathBuf> {
        self.tick = self.tick.saturating_add(1);
        let entry = self.entries.get_mut(&key)?;
        entry.2 = self.tick;
        entry.0.is_file().then(|| entry.0.clone())
    }

    /// Account a rendered file; returns whether it was kept.
    fn insert(&mut self, key: ThumbKey, path: PathBuf) -> bool {
        let Ok(metadata) = std::fs::metadata(&path) else {
            return false;
        };
        let size = metadata.len();
        if size == 0 || size > THUMBNAIL_MAX_BYTES {
            let _ = std::fs::remove_file(path);
            return false;
        }
        self.tick = self.tick.saturating_add(1);
        if let Some((old, old_size, _)) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old_size);
            if old != path {
                let _ = std::fs::remove_file(old);
            }
        }
        self.bytes = self.bytes.saturating_add(size);
        self.entries.insert(key, (path, size, self.tick));
        while self.bytes > THUMBNAIL_CACHE_LIMIT {
            let Some((&oldest, _)) = self.entries.iter().min_by_key(|(_, entry)| entry.2) else {
                break;
            };
            if let Some((old_path, old_size, _)) = self.entries.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old_size);
                let _ = std::fs::remove_file(old_path);
            }
        }
        true
    }
}

#[derive(Default)]
struct Thumbs {
    cache: ThumbnailCache,
    rendering: HashSet<ThumbKey>,
    failed: HashSet<ThumbKey>,
}

struct ThumbRequest {
    key: ThumbKey,
    reply: tauri::async_runtime::Sender<Result<(), String>>,
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// One file waiting to be imported.
struct QueuedImport {
    path: PathBuf,
    password: Option<String>,
    /// Insertion index, or `None` to append.
    at: Option<usize>,
}

struct Prompt {
    entry: QueuedImport,
    file: String,
    retry: bool,
}

struct Busy {
    kind: BusyKind,
    label: String,
}

/// Everything the renderer can see plus the queue state; guarded by one mutex.
struct Control {
    ready: bool,
    /// Dropping this sender wakes the readiness watchdog immediately.
    ready_cancel: Option<mpsc::Sender<()>>,
    revision: u64,
    sources: Vec<String>,
    pages: Vec<PageView>,
    selected: Vec<u64>,
    can_undo: bool,
    can_redo: bool,
    busy: Option<Busy>,
    queue: VecDeque<QueuedImport>,
    pumping: bool,
    prompt: Option<Prompt>,
    imported: usize,
    failures: Vec<String>,
    notice: Option<String>,
    error: Option<String>,
    /// Shift-click anchor.
    anchor: Option<PageId>,
}

impl Control {
    fn view(&self) -> View {
        View {
            revision: self.revision,
            sources: self.sources.clone(),
            pages: self.pages.clone(),
            selected: self.selected.clone(),
            can_undo: self.can_undo,
            can_redo: self.can_redo,
            busy: self.busy.as_ref().map(|busy| BusyView {
                kind: busy.kind,
                label: busy.label.clone(),
                done: self.imported,
                pending: self.queue.len(),
            }),
            prompt: self.prompt.as_ref().map(|prompt| PromptView {
                file: prompt.file.clone(),
                retry: prompt.retry,
            }),
            failures: self.failures.clone(),
            notice: self.notice.clone(),
            error: self.error.clone(),
        }
    }

    /// Mirror the document. Callers hold the document lock.
    fn sync(&mut self, document: &OrganizerDocument) {
        let mut index: HashMap<&Path, u32> = HashMap::new();
        let mut sources = Vec::new();
        self.pages = document
            .pages()
            .iter()
            .map(|page| {
                let next = sources.len() as u32;
                let source = *index.entry(page.source_path.as_path()).or_insert_with(|| {
                    sources.push(display_name(&page.source_path));
                    next
                });
                PageView {
                    id: page.id.as_u64(),
                    source,
                    source_page: page.source_page_number,
                    rotation: page.rotation,
                }
            })
            .collect();
        self.sources = sources;
        self.selected = document.selection().iter().map(|id| id.as_u64()).collect();
        self.can_undo = document.can_undo();
        self.can_redo = document.can_redo();
    }

    /// Index to insert at so new pages land after the last selected page.
    fn insertion_point(&self) -> Option<usize> {
        let selected: HashSet<u64> = self.selected.iter().copied().collect();
        self.pages
            .iter()
            .rposition(|page| selected.contains(&page.id))
            .map(|index| index + 1)
    }
}

struct Session {
    id: String,
    app: AppHandle,
    document: Mutex<OrganizerDocument>,
    ctl: Mutex<Control>,
    thumbs: Mutex<Thumbs>,
    /// Private preview cache; removed once the session and its worker are gone.
    thumb_dir: TempDir,
    thumb_tx: mpsc::SyncSender<ThumbRequest>,
    cancel: CancellationToken,
    closed: AtomicBool,
}

impl Session {
    fn update<R>(&self, f: impl FnOnce(&mut Control) -> R) -> R {
        let mut ctl = self.ctl.lock().expect("organizer control lock");
        let result = f(&mut ctl);
        ctl.revision += 1;
        result
    }

    fn snapshot(&self) -> View {
        self.ctl.lock().expect("organizer control lock").view()
    }

    fn publish(&self) {
        if !self.is_closed() {
            let _ = self.app.emit_to(LABEL, EVENT_VIEW, self.snapshot());
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn ensure_open(&self) -> Result<(), String> {
        if self.is_closed() {
            Err(INACTIVE.into())
        } else {
            Ok(())
        }
    }

    /// Show a transient error and return the new state.
    fn fail(&self, message: impl Into<String>) -> View {
        let message = message.into();
        self.update(|ctl| ctl.error = Some(message));
        self.snapshot()
    }

    fn write_in_flight(&self) -> Option<&'static str> {
        self.ctl
            .lock()
            .expect("organizer control lock")
            .busy
            .as_ref()
            .and_then(|busy| busy.kind.write_name())
    }

    /// Claim the single operation slot, or say why it is taken.
    fn try_begin(&self, kind: BusyKind, label: &str) -> Result<(), String> {
        self.ensure_open()?;
        {
            let mut ctl = self.ctl.lock().expect("organizer control lock");
            if ctl.busy.is_some() || ctl.prompt.is_some() {
                return Err(BUSY_MESSAGE.into());
            }
            ctl.busy = Some(Busy {
                kind,
                label: label.to_owned(),
            });
            ctl.error = None;
            ctl.notice = None;
            ctl.revision += 1;
        }
        self.publish();
        Ok(())
    }

    /// Release a [`BusyKind::Choosing`] slot.
    fn end_choosing(self: &Arc<Self>) {
        self.update(|ctl| {
            if ctl
                .busy
                .as_ref()
                .is_some_and(|busy| busy.kind == BusyKind::Choosing)
            {
                ctl.busy = None;
            }
        });
        self.kick();
    }

    /// Apply one edit. Page changes wait for the model but never run while an
    /// import, export or picker owns the operation slot.
    fn mutate(
        &self,
        edit: impl FnOnce(&mut OrganizerDocument, &mut Option<PageId>) -> Result<(), OrganizerError>,
    ) -> Result<View, String> {
        self.ensure_open()?;
        {
            let ctl = self.ctl.lock().expect("organizer control lock");
            if ctl.busy.is_some() || ctl.prompt.is_some() {
                return Err(BUSY_MESSAGE.into());
            }
        }
        let mut document = self.document.lock().map_err(|_| STATE_UNAVAILABLE)?;
        let mut anchor = {
            let ctl = self.ctl.lock().expect("organizer control lock");
            if ctl.busy.is_some() || ctl.prompt.is_some() {
                return Err(BUSY_MESSAGE.into());
            }
            ctl.anchor
        };
        let result = edit(&mut document, &mut anchor);
        self.update(|ctl| {
            ctl.sync(&document);
            ctl.anchor = anchor;
            match &result {
                Ok(()) => {
                    ctl.error = None;
                    ctl.notice = None;
                }
                Err(error) => ctl.error = Some(error.to_string()),
            }
        });
        drop(document);
        Ok(self.snapshot())
    }

    /// Queue validated files and start importing when idle. Invalid files are
    /// reported individually; valid siblings still import.
    fn enqueue(self: &Arc<Self>, paths: Vec<PathBuf>, at: Option<usize>, from_picker: bool) {
        let mut accepted = Vec::new();
        let mut rejected = Vec::new();
        for path in paths {
            match validate_local_paths(std::slice::from_ref(&path)) {
                Ok(_) => accepted.push(path),
                Err(error) => rejected.push(format!("{}: {error}", display_name(&path))),
            }
        }
        self.update(|ctl| {
            if from_picker
                && ctl
                    .busy
                    .as_ref()
                    .is_some_and(|busy| busy.kind == BusyKind::Choosing)
            {
                ctl.busy = None;
            }
            ctl.failures.extend(rejected);
            for path in accepted {
                if ctl.queue.len() >= MAX_PENDING_IMPORTS {
                    ctl.failures.push(format!(
                        "{}: too many files are waiting to be imported",
                        display_name(&path)
                    ));
                    continue;
                }
                ctl.queue.push_back(QueuedImport {
                    path,
                    password: None,
                    at,
                });
            }
        });
        self.kick();
        self.publish();
    }

    /// Start the import worker if files are waiting and nothing else is running.
    fn kick(self: &Arc<Self>) {
        let start = self.update(|ctl| {
            let idle = ctl
                .busy
                .as_ref()
                .is_none_or(|busy| busy.kind == BusyKind::Importing);
            if self.is_closed()
                || !ctl.ready
                || ctl.pumping
                || ctl.prompt.is_some()
                || ctl.queue.is_empty()
                || !idle
            {
                return false;
            }
            ctl.pumping = true;
            ctl.error = None;
            ctl.notice = None;
            ctl.busy = Some(Busy {
                kind: BusyKind::Importing,
                label: "Importing…".into(),
            });
            true
        });
        if !start {
            return;
        }
        let worker = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("entropy-pdf-import".into())
            .spawn(move || {
                let session = worker;
                guarded(&session, || pump_imports(&session));
            });
        if let Err(error) = spawned {
            self.update(|ctl| {
                ctl.pumping = false;
                ctl.busy = None;
                ctl.error = Some(format!("Could not start importing: {error}"));
            });
        }
        self.publish();
    }

    fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancel.cancel();
        let mut ctl = self.ctl.lock().expect("organizer control lock");
        ctl.queue.clear();
        ctl.prompt = None;
        ctl.ready_cancel = None;
    }
}

/// Run background work; a panic must never leave the operation slot claimed.
fn guarded(session: &Arc<Session>, work: impl FnOnce()) {
    if std::panic::catch_unwind(AssertUnwindSafe(work)).is_err() {
        session.update(|ctl| {
            ctl.pumping = false;
            ctl.busy = None;
            ctl.prompt = None;
            ctl.error = Some("The organizer stopped unexpectedly. Close and reopen it.".into());
        });
        session.publish();
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "PDF".to_owned())
}

/// Replace known absolute paths in an engine message with file names so the
/// renderer never receives a location.
fn redact(message: &str, paths: &[&Path]) -> String {
    let mut text = message.to_owned();
    for path in paths {
        let name = display_name(path);
        if let Ok(canonical) = path.canonicalize() {
            text = text.replace(&canonical.display().to_string(), &name);
        }
        text = text.replace(&path.display().to_string(), &name);
    }
    text
}

fn poisoned() -> OrganizerError {
    OrganizerError::ValidationFailed {
        message: "organizer state lock was poisoned".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Import queue
// ---------------------------------------------------------------------------

fn import_one(session: &Session, entry: &QueuedImport) -> Result<usize, OrganizerError> {
    let mut passwords = HashMap::new();
    if let Some(password) = &entry.password {
        passwords.insert(entry.path.clone(), password.clone());
        if let Ok(canonical) = entry.path.canonicalize() {
            passwords.insert(canonical, password.clone());
        }
    }
    let mut document = session.document.lock().map_err(|_| poisoned())?;
    let ids = match entry.at {
        Some(position) => document.import_insert(&entry.path, &passwords, position)?,
        None => document.import(&entry.path, &passwords)?,
    };
    session.update(|ctl| ctl.sync(&document));
    Ok(ids.len())
}

enum Step {
    Stop,
    Import(QueuedImport),
}

fn pump_imports(session: &Arc<Session>) {
    loop {
        let step = session.update(|ctl| {
            if session.is_closed() {
                ctl.pumping = false;
                ctl.queue.clear();
                return Step::Stop;
            }
            match ctl.queue.pop_front() {
                None => {
                    ctl.pumping = false;
                    ctl.busy = None;
                    ctl.imported = 0;
                    Step::Stop
                }
                Some(entry) => {
                    ctl.busy = Some(Busy {
                        kind: BusyKind::Importing,
                        label: format!("Importing {}…", display_name(&entry.path)),
                    });
                    Step::Import(entry)
                }
            }
        });
        session.publish();
        let Step::Import(entry) = step else { return };

        let outcome = import_one(session, &entry);
        let name = display_name(&entry.path);
        let waiting_for_password = session.update(|ctl| match outcome {
            Ok(pages) => {
                ctl.imported += 1;
                if pages > 0 {
                    for queued in &mut ctl.queue {
                        if let Some(at) = queued.at.as_mut() {
                            *at += pages;
                        }
                    }
                }
                false
            }
            Err(
                error @ (OrganizerError::PasswordRequired { .. }
                | OrganizerError::InvalidPassword { .. }),
            ) => {
                let retry = matches!(error, OrganizerError::InvalidPassword { .. });
                ctl.pumping = false;
                ctl.busy = Some(Busy {
                    kind: BusyKind::Importing,
                    label: format!("Waiting for the password for {name}"),
                });
                ctl.prompt = Some(Prompt {
                    entry: QueuedImport {
                        password: None,
                        ..entry
                    },
                    file: name,
                    retry,
                });
                true
            }
            Err(error) => {
                let message = redact(&error.to_string(), &[&entry.path]);
                ctl.failures.push(format!("{name}: {message}"));
                ctl.imported += 1;
                false
            }
        });
        if waiting_for_password {
            session.publish();
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Exports (worker thread)
// ---------------------------------------------------------------------------

enum WriteJob {
    Document(PathBuf),
    Selection(PathBuf),
    Split(PathBuf),
}

fn start_write(session: &Arc<Session>, job: WriteJob) -> Result<(), String> {
    let (kind, label) = match &job {
        WriteJob::Document(_) | WriteJob::Selection(_) => {
            (BusyKind::Exporting, "Exporting and validating PDF…")
        }
        WriteJob::Split(_) => (BusyKind::Splitting, "Splitting and validating PDFs…"),
    };
    session.update(|ctl| {
        ctl.busy = Some(Busy {
            kind,
            label: label.to_owned(),
        });
    });
    session.publish();
    let worker = Arc::clone(session);
    std::thread::Builder::new()
        .name("entropy-pdf-export".into())
        .spawn(move || {
            let session = worker;
            guarded(&session, || run_write(&session, job));
        })
        .map(|_| ())
        .map_err(|error| {
            session.update(|ctl| ctl.busy = None);
            session.publish();
            format!("Could not start the export: {error}")
        })
}

fn run_write(session: &Arc<Session>, job: WriteJob) {
    let outcome: Result<String, String> = match session.document.lock() {
        Err(_) => Err(STATE_UNAVAILABLE.to_owned()),
        Ok(document) => {
            let sources: HashSet<&Path> = document
                .pages()
                .iter()
                .map(|page| page.source_path.as_path())
                .collect();
            let mut known: Vec<&Path> = sources.into_iter().collect();
            let result = match &job {
                WriteJob::Document(dest) => {
                    known.push(dest);
                    document
                        .export(dest)
                        .map(|()| format!("Validated PDF saved as {}", display_name(dest)))
                }
                WriteJob::Selection(dest) => {
                    known.push(dest);
                    document
                        .extract_selection(dest)
                        .map(|()| format!("Validated PDF saved as {}", display_name(dest)))
                }
                WriteJob::Split(dir) => {
                    known.push(dir);
                    let points = document
                        .selection()
                        .iter()
                        .filter_map(|id| document.index_of(*id))
                        .filter(|index| *index > 0)
                        .collect::<Vec<_>>();
                    document
                        .split(&points, dir, "split")
                        .map(|paths| format!("Created and validated {} PDFs", paths.len()))
                }
            };
            result.map_err(|error| redact(&error.to_string(), &known))
        }
    };
    session.update(|ctl| {
        ctl.busy = None;
        match outcome {
            Ok(message) => {
                ctl.notice = Some(message);
                ctl.error = None;
            }
            Err(message) => ctl.error = Some(message),
        }
    });
    session.publish();
    session.kick();
}

fn with_pdf_extension(mut path: PathBuf) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension("pdf");
    }
    path
}

fn checked_output_file(path: PathBuf) -> Result<PathBuf, String> {
    let path = with_pdf_extension(path);
    if !path.is_absolute() || path.file_name().is_none() {
        return Err("Choose a local output file.".into());
    }
    match path.parent() {
        Some(parent) if parent.is_dir() => Ok(path),
        _ => Err("Choose an existing folder for the output file.".into()),
    }
}

fn checked_output_folder(path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute() && path.is_dir() {
        Ok(path)
    } else {
        Err("Choose a local output folder.".into())
    }
}

// ---------------------------------------------------------------------------
// Page previews
// ---------------------------------------------------------------------------

fn spawn_thumbnail_worker(
    session: Weak<Session>,
    requests: mpsc::Receiver<ThumbRequest>,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("entropy-pdf-thumbnails".into())
        .spawn(move || {
            // Read-only previews run through the private bundled Ghostscript.
            let runner = entropy_desktop::engine::install_root()
                .and_then(|root| EngineBundle::open(root).map_err(|error| error.to_string()))
                .map(|bundle| ProcessRunner::new(Arc::new(bundle)));
            while !cancel.is_cancelled() {
                let request = match requests.recv_timeout(Duration::from_millis(100)) {
                    Ok(request) => request,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let Some(session) = session.upgrade() else {
                    break;
                };
                let rendered = match &runner {
                    Ok(runner) => render_thumbnail(runner, &session, request.key, &cancel),
                    Err(error) => Err(error.clone()),
                };
                let reply = {
                    let mut thumbs = session.thumbs.lock().expect("organizer thumbnail lock");
                    thumbs.rendering.remove(&request.key);
                    match rendered {
                        Ok(Some(path)) => {
                            if thumbs.cache.insert(request.key, path) {
                                Ok(())
                            } else {
                                thumbs.failed.insert(request.key);
                                Err("thumbnail exceeds its byte limit".to_owned())
                            }
                        }
                        Ok(None) => Err(THUMBNAIL_STALE.to_owned()),
                        Err(error) => {
                            if !cancel.is_cancelled() {
                                thumbs.failed.insert(request.key);
                            }
                            Err(error)
                        }
                    }
                };
                let _ = request.reply.blocking_send(reply);
            }
        })
        .map(|_| ())
}

/// Render one page to a bounded 160x208 PNG inside the private cache.
/// `Ok(None)` means the page no longer exists with that rotation.
fn render_thumbnail(
    runner: &ProcessRunner,
    session: &Session,
    key: ThumbKey,
    cancel: &CancellationToken,
) -> Result<Option<PathBuf>, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    let cache_dir = session.thumb_dir.path();
    let output = cache_dir.join(format!("page-{}-{}.png", key.id.as_u64(), key.rotation));
    let snapshot_dir = TempDir::new_in(cache_dir).map_err(|error| error.to_string())?;
    let extract_path = snapshot_dir.path().join("snapshot.pdf");
    let rendered_path = snapshot_dir.path().join("preview.png");
    {
        let document = session
            .document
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
    if cancel.is_cancelled() {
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
        .run_blocking(spec, cancel.clone(), None)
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
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    std::fs::rename(&rendered_path, &output).map_err(|error| error.to_string())?;
    Ok(Some(output))
}

const PNG_HEADER_LEN: usize = 33;

fn check_png_header(header: &[u8]) -> Result<(), String> {
    if header.len() < PNG_HEADER_LEN
        || &header[..8] != b"\x89PNG\r\n\x1a\n"
        || u32::from_be_bytes(header[8..12].try_into().expect("PNG chunk length")) != 13
        || &header[12..16] != b"IHDR"
        || u32::from_be_bytes(header[16..20].try_into().expect("PNG width")) != THUMBNAIL_WIDTH
        || u32::from_be_bytes(header[20..24].try_into().expect("PNG height")) != THUMBNAIL_HEIGHT
    {
        return Err("thumbnail renderer produced an invalid PNG canvas".to_string());
    }
    Ok(())
}

/// Check the bounded encoded file before the renderer is allowed to decode it.
fn validate_thumbnail_png(reader: impl Read) -> Result<(), String> {
    let mut bounded = reader.take(THUMBNAIL_MAX_BYTES + 1);
    let mut header = [0_u8; PNG_HEADER_LEN];
    bounded
        .read_exact(&mut header)
        .map_err(|error| error.to_string())?;
    check_png_header(&header)?;
    // Discard through a fixed-size I/O buffer, never allocate the encoded output.
    let remaining =
        std::io::copy(&mut bounded, &mut std::io::sink()).map_err(|error| error.to_string())?;
    if header.len() as u64 + remaining > THUMBNAIL_MAX_BYTES {
        return Err("thumbnail exceeds its byte limit".to_string());
    }
    Ok(())
}

/// Read a cached preview for the renderer, re-checking its bounds.
fn read_thumbnail(path: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if length == 0 || length > THUMBNAIL_MAX_BYTES {
        return Err("thumbnail exceeds its byte limit".to_string());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(THUMBNAIL_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > THUMBNAIL_MAX_BYTES {
        return Err("thumbnail exceeds its byte limit".to_string());
    }
    check_png_header(&bytes)?;
    Ok(bytes)
}

// ---------------------------------------------------------------------------
// Managed state and window lifecycle
// ---------------------------------------------------------------------------

/// Native managed state: at most one organizer session.
#[derive(Default)]
pub struct PdfOrganizerState {
    session: Mutex<Option<Arc<Session>>>,
    window: WindowGate,
}

impl PdfOrganizerState {
    fn current(&self, id: &str) -> Option<Arc<Session>> {
        self.session
            .lock()
            .expect("organizer session lock")
            .as_ref()
            .filter(|session| session.id == id)
            .cloned()
    }

    /// Drop the session only if it is still `id`; cancels its work.
    fn revoke(&self, id: &str) {
        let taken = {
            let mut session = self.session.lock().expect("organizer session lock");
            if session.as_ref().is_some_and(|s| s.id == id) {
                session.take()
            } else {
                None
            }
        };
        if let Some(session) = taken {
            session.shutdown();
        }
    }
}

/// Only Organize PDF reaches this window. Keep the open document and append
/// validated PDFs, except during a write. Other PDF actions use their own
/// operation dialog and never append to this document.
pub fn open(app: &AppHandle, paths: &[PathBuf], detected: &[DetectedFile]) -> Result<(), String> {
    if paths.is_empty()
        || detected.len() != paths.len()
        || detected.iter().any(|file| file.kind != FileKind::Pdf)
    {
        return Err("Organize PDF needs one or more PDF files".into());
    }
    let validated = validate_local_paths(paths).map_err(|error| error.to_string())?;
    if paths
        .iter()
        .zip(detected)
        .any(|(path, file)| path != &file.path)
    {
        return Err("The detected PDF selection no longer matches its files".into());
    }

    let state = app.state::<PdfOrganizerState>();
    let id = {
        let mut slot = state.session.lock().expect("organizer session lock");
        if let Some(existing) = slot.as_ref().filter(|session| !session.is_closed()) {
            if let Some(name) = existing.write_in_flight() {
                drop(slot);
                tool_window::focus(app, LABEL);
                return Err(format!(
                    "{name} is still running. Wait for it to finish before adding files."
                ));
            }
            existing.enqueue(validated, None, false);
            let ready = existing.snapshot_ready();
            drop(slot);
            if ready && let Some(window) = app.get_webview_window(LABEL) {
                crate::native_window::present(&window)?;
            }
            return Ok(());
        }
        let id = JobId::new().as_uuid().to_string();
        *slot = Some(new_session(app, id.clone(), validated)?);
        id
    };

    // WebView2 creation inside an event callback can deadlock; build on a worker.
    let handle = app.clone();
    let worker_id = id.clone();
    let started = std::thread::Builder::new()
        .name("entropy-pdf-organizer-window".into())
        .spawn(move || {
            let state = handle.state::<PdfOrganizerState>();
            if let Err(error) = state.window.build(
                &handle,
                LABEL,
                &worker_id,
                || state.current(&worker_id).is_some(),
                || build_window(&handle, &worker_id),
            ) {
                state.revoke(&worker_id);
                actions::status_error(
                    &handle,
                    &format!("Could not open the PDF organizer: {error}"),
                );
            }
        });
    if let Err(error) = started {
        state.revoke(&id);
        return Err(format!("Could not open the PDF organizer: {error}"));
    }
    Ok(())
}

impl Session {
    fn snapshot_ready(&self) -> bool {
        self.ctl.lock().expect("organizer control lock").ready
    }
}

fn new_session(app: &AppHandle, id: String, paths: Vec<PathBuf>) -> Result<Arc<Session>, String> {
    let thumb_dir = tempfile::Builder::new()
        .prefix("entropy-thumbnails-")
        .tempdir()
        .map_err(|error| {
            format!("The organizer could not create its private preview cache ({error})")
        })?;
    let (thumb_tx, thumb_rx) = mpsc::sync_channel(THUMBNAIL_QUEUE_LIMIT);
    let queue: VecDeque<QueuedImport> = paths
        .into_iter()
        .take(MAX_PENDING_IMPORTS)
        .map(|path| QueuedImport {
            path,
            password: None,
            at: None,
        })
        .collect();
    let busy = (!queue.is_empty()).then(|| Busy {
        kind: BusyKind::Importing,
        label: "Loading documents…".to_owned(),
    });
    let session = Arc::new(Session {
        id,
        app: app.clone(),
        document: Mutex::new(OrganizerDocument::new()),
        ctl: Mutex::new(Control {
            ready: false,
            ready_cancel: None,
            revision: 0,
            sources: Vec::new(),
            pages: Vec::new(),
            selected: Vec::new(),
            can_undo: false,
            can_redo: false,
            busy,
            queue,
            pumping: false,
            prompt: None,
            imported: 0,
            failures: Vec::new(),
            notice: None,
            error: None,
            anchor: None,
        }),
        thumbs: Mutex::new(Thumbs::default()),
        thumb_dir,
        thumb_tx,
        cancel: CancellationToken::new(),
        closed: AtomicBool::new(false),
    });
    spawn_thumbnail_worker(Arc::downgrade(&session), thumb_rx, session.cancel.clone())
        .map_err(|error| format!("Could not start the page preview worker: {error}"))?;
    Ok(session)
}

fn build_window(app: &AppHandle, id: &str) -> Result<(), String> {
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(URL.into()))
        .title("Organize PDF")
        .inner_size(980.0, 720.0)
        .min_inner_size(560.0, 420.0)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        .center()
        .visible(false)
        // Page reordering uses HTML5 drag and drop, which WebView2 only
        // delivers when Tauri's own file-drop handler is disabled.
        .disable_drag_drop_handler()
        .build()
        .map_err(|error| error.to_string())?;

    // Native close, Escape-driven close and destruction all revoke the session;
    // a close request while an export is writing is refused instead.
    let (handle, window_session) = (app.clone(), id.to_owned());
    window.on_window_event(move |event| {
        let state = handle.state::<PdfOrganizerState>();
        match event {
            WindowEvent::CloseRequested { api, .. } => {
                if let Some(session) = state.current(&window_session)
                    && let Some(name) = session.write_in_flight()
                {
                    api.prevent_close();
                    session.fail(format!(
                        "{name} is still running. Wait for it to finish before closing."
                    ));
                    session.publish();
                } else {
                    state.revoke(&window_session);
                }
            }
            WindowEvent::Destroyed => state.revoke(&window_session),
            _ => {}
        }
    });

    // Revoked while the window was being created.
    if app.state::<PdfOrganizerState>().current(id).is_none() {
        let _ = window.destroy();
        return Ok(());
    }

    // Cancel the one readiness wait as soon as this session is ready or closed.
    let (cancel, cancelled) = mpsc::channel();
    {
        let Some(session) = app.state::<PdfOrganizerState>().current(id) else {
            let _ = window.destroy();
            return Ok(());
        };
        let mut ctl = session.ctl.lock().expect("organizer control lock");
        if ctl.ready {
            return Ok(());
        }
        ctl.ready_cancel = Some(cancel);
    }
    let (handle, watched) = (app.clone(), id.to_owned());
    std::thread::Builder::new()
        .name("entropy-pdf-organizer-watchdog".into())
        .spawn(move || {
            if cancelled.recv_timeout(READY_TIMEOUT) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            let window = handle.get_webview_window(LABEL);
            let state = handle.state::<PdfOrganizerState>();
            let Some(session) = state.current(&watched) else {
                return;
            };
            if !session.snapshot_ready() {
                state.revoke(&watched);
                if let Some(window) = window {
                    let _ = window.destroy();
                }
                actions::status_error(&handle, "The PDF organizer did not load");
            }
        })
        .map_err(|error| {
            let _ = window.destroy();
            format!("Could not watch the PDF organizer: {error}")
        })?;
    Ok(())
}

fn require_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == LABEL {
        Ok(())
    } else {
        Err("PDF organizer commands require the PDF organizer window".into())
    }
}

/// The live session if the caller window and session id match.
fn session_for(
    state: &PdfOrganizerState,
    window: &WebviewWindow,
    id: &str,
) -> Result<Arc<Session>, String> {
    require_window(window)?;
    state
        .current(id)
        .filter(|session| !session.is_closed())
        .ok_or_else(|| INACTIVE.to_owned())
}

// ---------------------------------------------------------------------------
// Commands (organizer window only)
// ---------------------------------------------------------------------------

/// Initial state and the opaque session id for the window that just loaded.
/// Safe to call again after a reload.
#[tauri::command]
pub fn pdf_organizer_payload(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
) -> Result<Payload, String> {
    require_window(&window)?;
    let session = state
        .session
        .lock()
        .expect("organizer session lock")
        .clone()
        .filter(|session| state.window.owns(&session.id) && !session.is_closed())
        .ok_or("No PDF organizer is active")?;
    Ok(Payload {
        session: session.id.clone(),
        view: session.snapshot(),
        thumbnail: ThumbnailSpec {
            width: THUMBNAIL_WIDTH,
            height: THUMBNAIL_HEIGHT,
        },
    })
}

/// The renderer committed the themed organizer: reveal the window and start
/// the queued imports (events registered by the renderer cannot be missed).
#[tauri::command]
pub fn pdf_organizer_ready(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
) -> Result<(), String> {
    let session = session_for(&state, &window, &session)?;
    session.update(|ctl| {
        ctl.ready = true;
        ctl.ready_cancel = None;
    });
    crate::native_window::present(&window)?;
    session.kick();
    Ok(())
}

/// Page selection gestures (click, Ctrl/Shift-click, select all, clear).
#[tauri::command(async)]
pub fn pdf_organizer_select(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    action: SelectAction,
) -> Result<View, String> {
    session_for(&state, &window, &session)?.mutate(|document, anchor| {
        match action {
            SelectAction::Replace { page } => {
                let id = PageId::new(page);
                document.select(id);
                *anchor = Some(id);
            }
            SelectAction::Toggle { page } => {
                let id = PageId::new(page);
                document.toggle_select(id);
                *anchor = Some(id);
            }
            SelectAction::Range { page } => {
                let id = PageId::new(page);
                let to = document
                    .index_of(id)
                    .ok_or(OrganizerError::PageNotFound(id))?;
                let from = anchor
                    .and_then(|anchor| document.index_of(anchor))
                    .unwrap_or(to);
                document.select_range(from, to);
            }
            SelectAction::All => document.select_all(),
            SelectAction::Clear => document.clear_selection(),
        }
        Ok(())
    })
}

/// Undo, redo, duplicate, rotate and delete on the current selection.
#[tauri::command(async)]
pub fn pdf_organizer_edit(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    action: EditAction,
) -> Result<View, String> {
    session_for(&state, &window, &session)?.mutate(|document, _| match action {
        EditAction::Undo => match document.undo() {
            Err(OrganizerError::NothingToUndo) => Ok(()),
            other => other,
        },
        EditAction::Redo => match document.redo() {
            Err(OrganizerError::NothingToRedo) => Ok(()),
            other => other,
        },
        EditAction::Duplicate => document.duplicate_selection().map(|_| ()),
        EditAction::RotateLeft => document.rotate_selection(-90),
        EditAction::RotateRight => document.rotate_selection(90),
        EditAction::Delete => document.delete_selection(),
    })
}

/// Index among the unselected pages where a dragged selection is reinserted
/// when dropped on `target`: after it when moving down, before it when moving up.
fn group_drop_position(pages: &[PageId], selected: &HashSet<PageId>, target: usize) -> usize {
    let before = pages[..target]
        .iter()
        .filter(|id| !selected.contains(id))
        .count();
    let first_selected = pages.iter().position(|id| selected.contains(id));
    match first_selected {
        Some(first) if first < target => before + 1,
        _ => before,
    }
}

/// Drop `page` on the card of `target`. A selected page dragged out of a
/// multi-page selection moves the whole selection; any other page moves alone.
#[tauri::command(async)]
pub fn pdf_organizer_move(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    page: u64,
    target: u64,
) -> Result<View, String> {
    session_for(&state, &window, &session)?.mutate(|document, _| {
        let (page, target) = (PageId::new(page), PageId::new(target));
        let to = document
            .index_of(target)
            .ok_or(OrganizerError::PageNotFound(target))?;
        if document.index_of(page).is_none() {
            return Err(OrganizerError::PageNotFound(page));
        }
        if document.selection().len() > 1 && document.is_selected(page) {
            if document.is_selected(target) {
                return Ok(());
            }
            let selected: HashSet<PageId> = document.selection().iter().copied().collect();
            let order: Vec<PageId> = document.pages().iter().map(|p| p.id).collect();
            document.reorder_selection(group_drop_position(&order, &selected, to))
        } else {
            document.move_page(page, to)
        }
    })
}

/// Native PDF picker, then queue the chosen files. With `after_selection` they
/// are inserted behind the last selected page instead of appended.
#[tauri::command]
pub async fn pdf_organizer_add(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    after_selection: bool,
) -> Result<View, String> {
    let session = session_for(&state, &window, &session)?;
    let at = if after_selection {
        let point = session
            .ctl
            .lock()
            .expect("organizer control lock")
            .insertion_point();
        match point {
            Some(point) => Some(point),
            None => return Ok(session.fail("Select the page to insert after.")),
        }
    } else {
        None
    };
    session.try_begin(BusyKind::Choosing, "Choosing PDF files…")?;
    let picker = window.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        picker
            .dialog()
            .file()
            .set_title("Add PDF files")
            .set_parent(&picker)
            .blocking_pick_files()
    })
    .await;
    let picked = match picked {
        Ok(picked) => picked,
        Err(error) => {
            session.end_choosing();
            session.publish();
            return Err(error.to_string());
        }
    };
    if session.is_closed() {
        return Err(INACTIVE.into());
    }
    let Some(picked) = picked else {
        session.end_choosing();
        session.publish();
        return Ok(session.snapshot());
    };
    let mut paths = Vec::with_capacity(picked.len());
    for file in picked {
        match file.into_path() {
            Ok(path) => paths.push(path),
            Err(_) => {
                session.update(|ctl| {
                    ctl.failures
                        .push("A chosen file is not a local file".into())
                });
            }
        }
    }
    session.enqueue(paths, at, true);
    Ok(session.snapshot())
}

/// Answer the pending password prompt; `None` skips the file. The password is
/// used for that one import and never stored.
#[tauri::command(async)]
pub fn pdf_organizer_password(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    password: Option<String>,
) -> Result<View, String> {
    let session = session_for(&state, &window, &session)?;
    if password
        .as_ref()
        .is_some_and(|password| password.chars().count() > MAX_PASSWORD_CHARS)
    {
        return Err("The password is too long".into());
    }
    let answered = session.update(|ctl| {
        let Some(prompt) = ctl.prompt.take() else {
            return false;
        };
        match password {
            Some(password) => ctl.queue.push_front(QueuedImport {
                password: Some(password),
                ..prompt.entry
            }),
            None => {
                ctl.failures.push(format!(
                    "{}: password entry was skipped; file was not imported",
                    prompt.file
                ));
                ctl.imported += 1;
            }
        }
        true
    });
    if !answered {
        return Err("No password is being requested".into());
    }
    session.kick();
    // Skipping the last waiting file leaves nothing to pump.
    session.update(|ctl| {
        if !ctl.pumping && ctl.queue.is_empty() && ctl.prompt.is_none() {
            if ctl
                .busy
                .as_ref()
                .is_some_and(|busy| busy.kind == BusyKind::Importing)
            {
                ctl.busy = None;
            }
            ctl.imported = 0;
        }
    });
    session.publish();
    Ok(session.snapshot())
}

/// Drop the files still waiting behind the current import.
#[tauri::command(async)]
pub fn pdf_organizer_skip_imports(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
) -> Result<View, String> {
    let session = session_for(&state, &window, &session)?;
    session.update(|ctl| {
        let skipped = ctl.queue.len();
        ctl.queue.clear();
        if skipped > 0 {
            ctl.notice = Some(format!(
                "Skipped {skipped} waiting file{}",
                if skipped == 1 { "" } else { "s" }
            ));
        }
    });
    Ok(session.snapshot())
}

/// Native save dialog, then export the whole document or the selection through
/// the engine's staged, validated, no-clobber export on a worker thread.
#[tauri::command]
pub async fn pdf_organizer_export(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    kind: WriteKind,
) -> Result<View, String> {
    let session = session_for(&state, &window, &session)?;
    {
        let ctl = session.ctl.lock().expect("organizer control lock");
        let problem = match kind {
            WriteKind::Document if ctl.pages.is_empty() => Some("There are no pages to export."),
            WriteKind::Selection if ctl.selected.is_empty() => {
                Some("Select the pages to extract first.")
            }
            _ => None,
        };
        drop(ctl);
        if let Some(problem) = problem {
            return Ok(session.fail(problem));
        }
    }
    session.try_begin(BusyKind::Choosing, "Choosing where to save…")?;
    let (title, name) = match kind {
        WriteKind::Document => ("Export organized PDF", "organized.pdf"),
        WriteKind::Selection => ("Extract selected pages", "extracted.pdf"),
    };
    let picker = window.clone();
    let chosen = tauri::async_runtime::spawn_blocking(move || {
        picker
            .dialog()
            .file()
            .set_title(title)
            .set_file_name(name)
            .add_filter("PDF document", &["pdf"])
            .set_parent(&picker)
            .blocking_save_file()
    })
    .await;
    let chosen = match chosen {
        Ok(chosen) => chosen,
        Err(error) => {
            session.end_choosing();
            session.publish();
            return Err(error.to_string());
        }
    };
    if session.is_closed() {
        return Err(INACTIVE.into());
    }
    let Some(chosen) = chosen else {
        session.end_choosing();
        session.publish();
        return Ok(session.snapshot());
    };
    let destination = chosen
        .into_path()
        .map_err(|_| "Choose a local output file.".to_owned())
        .and_then(checked_output_file);
    let destination = match destination {
        Ok(destination) => destination,
        Err(message) => {
            session.end_choosing();
            return Ok(session.fail(message));
        }
    };
    let job = match kind {
        WriteKind::Document => WriteJob::Document(destination),
        WriteKind::Selection => WriteJob::Selection(destination),
    };
    if let Err(message) = start_write(&session, job) {
        return Ok(session.fail(message));
    }
    Ok(session.snapshot())
}

/// Native folder dialog, then split the document at the selected pages.
#[tauri::command]
pub async fn pdf_organizer_split(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
) -> Result<View, String> {
    let session = session_for(&state, &window, &session)?;
    session.try_begin(BusyKind::Choosing, "Choosing the output folder…")?;
    let picker = window.clone();
    let chosen = tauri::async_runtime::spawn_blocking(move || {
        picker
            .dialog()
            .file()
            .set_title("Choose split output folder")
            .set_parent(&picker)
            .blocking_pick_folder()
    })
    .await;
    let chosen = match chosen {
        Ok(chosen) => chosen,
        Err(error) => {
            session.end_choosing();
            session.publish();
            return Err(error.to_string());
        }
    };
    if session.is_closed() {
        return Err(INACTIVE.into());
    }
    let Some(chosen) = chosen else {
        session.end_choosing();
        session.publish();
        return Ok(session.snapshot());
    };
    let folder = chosen
        .into_path()
        .map_err(|_| "Choose a local output folder.".to_owned())
        .and_then(checked_output_folder);
    let folder = match folder {
        Ok(folder) => folder,
        Err(message) => {
            session.end_choosing();
            return Ok(session.fail(message));
        }
    };
    if let Err(message) = start_write(&session, WriteJob::Split(folder)) {
        return Ok(session.fail(message));
    }
    Ok(session.snapshot())
}

/// One page preview as raw PNG bytes (exactly 160x208, size-capped). Rejects with
/// `thumbnail-busy` (retry later) or `thumbnail-stale` (page changed); any other
/// error is final for that page and rotation.
#[tauri::command]
pub async fn pdf_organizer_thumbnail(
    window: WebviewWindow,
    state: State<'_, PdfOrganizerState>,
    session: String,
    page: u64,
    rotation: i32,
) -> Result<tauri::ipc::Response, String> {
    let session = session_for(&state, &window, &session)?;
    let key = ThumbKey {
        id: PageId::new(page),
        rotation,
    };
    {
        // Previews pause while an import or export owns the model.
        let ctl = session.ctl.lock().expect("organizer control lock");
        if ctl.busy.is_some() {
            return Err(THUMBNAIL_BUSY.into());
        }
        match ctl.pages.iter().find(|view| view.id == page) {
            Some(view) if view.rotation == rotation => {}
            _ => return Err(THUMBNAIL_STALE.into()),
        }
    }
    let mut reply = {
        let mut thumbs = session.thumbs.lock().expect("organizer thumbnail lock");
        if thumbs.failed.contains(&key) {
            return Err("Preview unavailable".into());
        }
        if let Some(path) = thumbs.cache.get(key) {
            drop(thumbs);
            return read_thumbnail(&path).map(tauri::ipc::Response::new);
        }
        if thumbs.rendering.len() >= THUMBNAIL_QUEUE_LIMIT || thumbs.rendering.contains(&key) {
            return Err(THUMBNAIL_BUSY.into());
        }
        let (tx, rx) = tauri::async_runtime::channel(1);
        match session.thumb_tx.try_send(ThumbRequest { key, reply: tx }) {
            Ok(()) => {
                thumbs.rendering.insert(key);
                rx
            }
            Err(mpsc::TrySendError::Full(_)) => return Err(THUMBNAIL_BUSY.into()),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                thumbs.failed.insert(key);
                return Err("The page preview worker stopped".into());
            }
        }
    };
    match reply.recv().await {
        Some(Ok(())) => {
            let path = session
                .thumbs
                .lock()
                .expect("organizer thumbnail lock")
                .cache
                .get(key);
            match path {
                Some(path) => read_thumbnail(&path).map(tauri::ipc::Response::new),
                // Evicted between render and read.
                None => Err(THUMBNAIL_BUSY.into()),
            }
        }
        Some(Err(error)) => Err(error),
        None => Err("The page preview worker stopped".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    #[test]
    fn adding_pdfs_waits_only_for_writes_and_names_the_operation() {
        assert_eq!(BusyKind::Choosing.write_name(), None);
        assert_eq!(BusyKind::Importing.write_name(), None);
        assert_eq!(BusyKind::Exporting.write_name(), Some("PDF export"));
        assert_eq!(BusyKind::Splitting.write_name(), Some("PDF split"));
    }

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
            assert!(check_png_header(&png_header(width, height)).is_err());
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
    fn rotation_cache_entries_are_independent() {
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
        let original_key = ThumbKey {
            id: PageId::new(1),
            rotation: 0,
        };
        let rotated_key = ThumbKey {
            id: PageId::new(1),
            rotation: 90,
        };
        let mut cache = ThumbnailCache::default();
        assert!(cache.insert(original_key, original.clone()));
        assert!(cache.get(rotated_key).is_none());
        assert!(cache.insert(rotated_key, rotated.clone()));
        assert_eq!(cache.get(original_key), Some(original));
        assert_eq!(cache.get(rotated_key), Some(rotated));
    }

    #[test]
    fn selection_drops_land_after_when_moving_down_and_before_when_moving_up() {
        let pages: Vec<PageId> = (0..6).map(PageId::new).collect();
        let selected: HashSet<PageId> = [PageId::new(1), PageId::new(2)].into();
        // Dropped on page 4 (index 4): the unselected pages before it are 0,3.
        assert_eq!(group_drop_position(&pages, &selected, 4), 3);
        // Dropped on page 0: before it.
        assert_eq!(group_drop_position(&pages, &selected, 0), 0);
    }

    #[test]
    fn engine_messages_lose_absolute_paths() {
        let path = Path::new("/definitely/missing/secret.pdf");
        let text = redact(
            "malformed PDF: /definitely/missing/secret.pdf: boom",
            &[path],
        );
        assert_eq!(text, "malformed PDF: secret.pdf: boom");
    }
}
