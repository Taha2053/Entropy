// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windowless daemon shell, explicit-file overlays, settings, onboarding,
//! processing history, and byte-preserving local file actions.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use entropy_core::capabilities::{FileManagementAction, OperationId, WheelAction, WheelCategory};
use entropy_core::config::{ConfigStore, Settings, ThemeMode};
use entropy_core::jobs::{
    ArchiveFormat, CompressOptions, CompressionMode, ConvertFormat, ConvertOptions,
    CreateArchiveOptions, ExtractArchiveOptions, JobError, JobId, JobProgress, JobRequest,
    JobResult, JobStatus, MediaCompressOptions, MediaConvertOptions, MediaPreset, OperationOptions,
    OutputLocation, OutputNaming, OutputSpec, RotateAngle, RotateOptions,
};
use gtk::gio;
use gtk::glib;

use crate::platform::NotificationController;
use crate::processing::{Event as ProcessingEvent, ProcessingService};

// ── Job status surface state ───────────────────────────────

#[derive(Debug, Clone)]
pub struct JobView {
    pub id: JobId,
    pub label: String,
    pub input_count: usize,
    pub status: JobStatus,
    pub progress: JobProgress,
    pub outputs: Vec<PathBuf>,
    pub errors: Vec<JobError>,
    pub duration_ms: u64,
    pub size_delta: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct StatusState {
    pub jobs: Vec<JobView>,
    pub fatal_error: Option<String>,
    /// Bumped on every new fatal error, so repeats of one message still count.
    pub fatal_generation: u64,
    pub info_message: Option<String>,
}

type StatusListener = Rc<dyn Fn(&StatusState)>;
type WeakStatusListener = Weak<dyn Fn(&StatusState)>;

#[derive(Clone)]
pub struct StatusModel {
    state: Rc<RefCell<StatusState>>,
    listeners: Rc<RefCell<Vec<WeakStatusListener>>>,
    history_limit: Rc<Cell<usize>>,
}

impl StatusModel {
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(StatusState::default())),
            listeners: Rc::new(RefCell::new(Vec::new())),
            history_limit: Rc::new(Cell::new(Settings::default().history_limit as usize)),
        }
    }

    pub fn enqueue(&self, request: &JobRequest) {
        self.state.borrow_mut().jobs.push(JobView {
            id: request.id,
            label: operation_label(request.operation).to_string(),
            input_count: request.inputs.len(),
            status: JobStatus::Pending,
            progress: JobProgress::zero(request.inputs.len() as u64),
            outputs: Vec::new(),
            errors: Vec::new(),
            duration_ms: 0,
            size_delta: None,
        });
        self.notify();
    }

    pub fn apply_event(&self, event: ProcessingEvent) {
        let mut state = self.state.borrow_mut();
        match event {
            ProcessingEvent::Queued(id) => {
                if let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) {
                    job.status = JobStatus::Pending;
                }
            }
            ProcessingEvent::Progress(id, progress) => {
                if let Some(job) = state.jobs.iter_mut().find(|job| job.id == id) {
                    job.status = JobStatus::Running;
                    job.progress = progress;
                }
            }
            ProcessingEvent::Finished(result) => Self::apply_result(&mut state, result),
            ProcessingEvent::History(results) => {
                for result in results {
                    Self::apply_result(&mut state, result);
                }
            }
            ProcessingEvent::Fatal(message) => {
                for job in &mut state.jobs {
                    if matches!(job.status, JobStatus::Pending | JobStatus::Running) {
                        job.status = JobStatus::Failed;
                        job.errors.push(JobError::EngineFailed {
                            message: message.clone(),
                        });
                    }
                }
                state.fatal_error = Some(message);
                state.fatal_generation = state.fatal_generation.wrapping_add(1);
            }
        }
        drop(state);
        self.notify();
    }

    fn apply_result(state: &mut StatusState, result: JobResult) {
        if let Some(job) = state.jobs.iter_mut().find(|job| job.id == result.id) {
            job.status = result.status;
            job.outputs = result.outputs;
            job.errors = result.errors;
            job.duration_ms = result.duration_ms;
            job.size_delta = result.size_delta;
            if job.status == JobStatus::Completed {
                job.progress.fraction = 1.0;
                job.progress.completed_items = job.progress.total_items;
            }
        }
    }

    pub fn set_fatal(&self, message: impl Into<String>) {
        let mut state = self.state.borrow_mut();
        state.fatal_error = Some(message.into());
        state.fatal_generation = state.fatal_generation.wrapping_add(1);
        drop(state);
        self.notify();
    }
    pub fn set_info(&self, message: impl Into<String>) {
        self.state.borrow_mut().info_message = Some(message.into());
        self.notify();
    }

    pub fn clear_history(&self) {
        self.state
            .borrow_mut()
            .jobs
            .retain(|job| matches!(job.status, JobStatus::Pending | JobStatus::Running));
        self.notify();
    }

    pub fn snapshot(&self) -> StatusState {
        self.state.borrow().clone()
    }

    pub fn set_history_limit(&self, limit: usize) {
        self.history_limit.set(limit);
        self.notify();
    }

    /// The view owns its subscription; dropping it disconnects the callback.
    pub fn connect_changed<F: Fn(&StatusState) + 'static>(&self, callback: F) -> StatusListener {
        let callback: StatusListener = Rc::new(callback);
        callback(&self.snapshot());
        self.listeners.borrow_mut().push(Rc::downgrade(&callback));
        callback
    }

    fn notify(&self) {
        let limit = self.history_limit.get();
        let mut state = self.state.borrow_mut();
        let mut discard = state
            .jobs
            .iter()
            .filter(|job| !matches!(job.status, JobStatus::Pending | JobStatus::Running))
            .count()
            .saturating_sub(limit);
        state.jobs.retain(|job| {
            if discard > 0 && !matches!(job.status, JobStatus::Pending | JobStatus::Running) {
                discard -= 1;
                false
            } else {
                true
            }
        });
        drop(state);
        let state = self.snapshot();
        let mut callbacks = Vec::new();
        self.listeners.borrow_mut().retain(|listener| {
            if let Some(listener) = listener.upgrade() {
                callbacks.push(listener);
                true
            } else {
                false
            }
        });
        for callback in callbacks {
            callback(&state);
        }
    }
}

impl Default for StatusModel {
    fn default() -> Self {
        Self::new()
    }
}

// ── Application builder ────────────────────────────────────

#[cfg(unix)]
unsafe extern "C" {
    // libglib-2.0 (already linked through glib-sys); glib-rs 0.22 moved the
    // safe wrapper into the separate `glib-unix` crate.
    fn g_unix_signal_add_full(
        priority: libc::c_int,
        signum: libc::c_int,
        handler: unsafe extern "C" fn(*mut libc::c_void) -> libc::c_int,
        user_data: *mut libc::c_void,
        notify: Option<unsafe extern "C" fn(*mut libc::c_void)>,
    ) -> libc::c_uint;
}

#[cfg(unix)]
unsafe extern "C" fn quit_on_signal(_: *mut libc::c_void) -> libc::c_int {
    if let Some(app) = gio::Application::default() {
        app.quit();
    }
    1
}

/// Routes SIGTERM/SIGINT/SIGHUP through `Application::quit`, the same path as
/// tray Quit, so `connect_shutdown` cancels and drains processing jobs and
/// their staging instead of the process dying with the default action.
#[cfg(unix)]
fn install_quit_signal_handlers() {
    for signum in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only touches the default main context's
        // application on the main thread; no user data is passed.
        unsafe {
            g_unix_signal_add_full(0, signum, quit_on_signal, std::ptr::null_mut(), None);
        }
    }
}

/// Build and wire the full Entropy application, returning the `adw::Application`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchCommand {
    Daemon,
    Settings,
    Onboarding,
    Standard {
        paths: Vec<PathBuf>,
    },
    Overlay {
        category: WheelCategory,
        paths: Vec<PathBuf>,
    },
    InstallServiceMenus,
}

fn parse_wheel_category(s: &str) -> Result<WheelCategory, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "conversion" => Ok(WheelCategory::Conversion),
        "tools" | "processing" => Ok(WheelCategory::ProcessingTools),
        "actions" | "fileactions" => Ok(WheelCategory::FileActions),
        other => Err(format!(
            "invalid wheel category '{other}': expected conversion, tools, or actions"
        )),
    }
}

pub fn parse_launch_command<S: AsRef<OsStr>>(args: &[S]) -> Result<LaunchCommand, String> {
    let mut is_daemon = false;
    let mut is_overlay = false;
    let mut show_settings = false;
    let mut show_onboarding = false;
    let mut category: Option<WheelCategory> = None;
    let mut install_menus = false;
    let mut paths = Vec::new();
    let mut after_dash_dash = false;

    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        let arg = arg.as_ref();
        if after_dash_dash {
            paths.push(PathBuf::from(arg));
        } else if arg == "--" {
            after_dash_dash = true;
        } else if arg == "--daemon" {
            is_daemon = true;
        } else if arg == "--settings" {
            show_settings = true;
        } else if arg == "--overlay" {
            is_overlay = true;
        } else if arg == "--onboarding" {
            show_onboarding = true;
        } else if arg == "--install-service-menus" {
            install_menus = true;
        } else if arg == "--wheel" {
            is_overlay = true;
            let cat_str = iter.next().ok_or_else(|| {
                "missing argument for --wheel: expected conversion, tools, or actions".to_string()
            })?;
            category = Some(parse_wheel_category(
                cat_str
                    .as_ref()
                    .to_str()
                    .ok_or_else(|| "wheel category must be UTF-8".to_string())?,
            )?);
        } else if let Some(cat_str) = arg.to_str().and_then(|arg| arg.strip_prefix("--wheel=")) {
            is_overlay = true;
            category = Some(parse_wheel_category(cat_str)?);
        } else if !arg.as_encoded_bytes().starts_with(b"-") {
            paths.push(PathBuf::from(arg));
        } else {
            return Err(format!("unknown option '{}'", arg.to_string_lossy()));
        }
    }

    if is_daemon {
        if is_overlay || show_settings || show_onboarding || install_menus || !paths.is_empty() {
            return Err("cannot combine --daemon with other options or paths".to_string());
        }
        Ok(LaunchCommand::Daemon)
    } else if show_settings {
        if is_overlay || show_onboarding || install_menus || !paths.is_empty() {
            return Err("cannot combine --settings with other options or paths".to_string());
        }
        Ok(LaunchCommand::Settings)
    } else if show_onboarding {
        if is_overlay || install_menus || !paths.is_empty() {
            return Err("cannot combine --onboarding with other options or paths".to_string());
        }
        Ok(LaunchCommand::Onboarding)
    } else if install_menus {
        Ok(LaunchCommand::InstallServiceMenus)
    } else if is_overlay {
        if paths.is_empty() {
            return Err("overlay mode requires at least one file path".to_string());
        }
        Ok(LaunchCommand::Overlay {
            category: category.unwrap_or(WheelCategory::Conversion),
            paths,
        })
    } else {
        Ok(LaunchCommand::Standard { paths })
    }
}

/// Build and wire the full Entropy application, returning the `adw::Application`.
pub fn build_app() -> adw::Application {
    let app = adw::Application::builder()
        .application_id("io.entropy.Entropy")
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE | gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|_app| {
        // Termination signals quit through the same path as tray Quit so
        // `connect_shutdown` cancels and drains processing jobs. Windows has
        // no signal equivalent for a GUI process: it exits through tray Quit
        // or the session ending, both of which reach `connect_shutdown`.
        #[cfg(unix)]
        install_quit_signal_handlers();
        crate::wheel::register_icon_resources();
        load_css();
    });

    app.connect_activate(on_activate);
    app.connect_open(on_open);
    app.connect_command_line(on_command_line);
    app.connect_shutdown(|_| {
        DAEMON_HOLDER.with(|cell| {
            if let Some(mut holder) = cell.borrow_mut().take() {
                if let Some(mut handle) = holder.handle.take() {
                    handle.stop();
                }
                holder.overlay.cancel();
                if let Some(processing) = holder.overlay.processing() {
                    processing.shutdown();
                }
            }
        });
        #[cfg(windows)]
        {
            crate::file_actions::cancel_bluetooth_send();
            crate::file_actions::release_share_staging();
        }
    });

    app
}

// ── Activate (no files) ────────────────────────────────────

fn on_activate(app: &adw::Application) {
    open_main_ui(app);
}

// ── Open (desktop actions / command-line paths) ────────────

fn on_open(app: &adw::Application, files: &[gio::File], _hint: &str) {
    let paths: Vec<PathBuf> = files.iter().filter_map(|f| f.path()).collect();
    if paths.is_empty() {
        open_main_ui(app);
    } else {
        crate::overlay::build_overlay_window(app, WheelCategory::Conversion, &paths);
    }
}

// ── Command line handler (D-Bus / CLI / ServiceMenus) ─────

fn on_command_line(
    app: &adw::Application,
    cmdline: &gio::ApplicationCommandLine,
) -> glib::ExitCode {
    let raw_args = cmdline.arguments();
    let cwd = cmdline.cwd();

    let mut cmd = match parse_launch_command(&raw_args) {
        Ok(cmd) => cmd,
        Err(err) => {
            eprintln!("entropy: {err}");
            return glib::ExitCode::FAILURE;
        }
    };

    if let Some(cwd_path) = cwd {
        match &mut cmd {
            LaunchCommand::Overlay { paths, .. } | LaunchCommand::Standard { paths } => {
                for p in paths.iter_mut() {
                    if p.is_relative() {
                        *p = cwd_path.join(&p);
                    }
                }
            }
            LaunchCommand::InstallServiceMenus
            | LaunchCommand::Daemon
            | LaunchCommand::Settings
            | LaunchCommand::Onboarding => {}
        }
    }

    match cmd {
        LaunchCommand::Daemon => {
            ensure_daemon_running(app);
            glib::ExitCode::SUCCESS
        }
        LaunchCommand::Settings => {
            open_settings_ui(app);
            glib::ExitCode::SUCCESS
        }
        LaunchCommand::Onboarding => {
            ensure_daemon_running(app);
            let config_store = Rc::new(ConfigStore::default_location());
            let settings = config_store.load().unwrap_or_default();
            let status = StatusModel::new();
            present_standalone_onboarding(
                app,
                Rc::new(RefCell::new(settings)),
                config_store,
                status,
            );
            glib::ExitCode::SUCCESS
        }
        LaunchCommand::InstallServiceMenus => {
            match crate::platform::install_desktop_service_menus() {
                Ok(path) => {
                    let target = if cfg!(windows) {
                        "Explorer context menu"
                    } else {
                        "Dolphin ServiceMenu"
                    };
                    println!("Installed {target} at: {}", path.display());
                    glib::ExitCode::SUCCESS
                }
                Err(err) => {
                    let target = if cfg!(windows) {
                        "Explorer context menu"
                    } else {
                        "Dolphin ServiceMenu"
                    };
                    eprintln!("Failed to install {target}: {err}");
                    glib::ExitCode::FAILURE
                }
            }
        }
        LaunchCommand::Overlay { category, paths } => {
            // Explorer launches the verb once per selected item; merge those
            // launches into one overlay. Dolphin passes the whole selection
            // in a single launch, so Linux shows the overlay directly.
            #[cfg(windows)]
            coalesce_explorer_overlay(app, category, paths);
            #[cfg(not(windows))]
            crate::overlay::build_overlay_window(app, category, &paths);
            glib::ExitCode::SUCCESS
        }
        LaunchCommand::Standard { paths } => {
            if paths.is_empty() {
                open_main_ui(app);
            } else {
                crate::overlay::build_overlay_window(app, WheelCategory::Conversion, &paths);
            }
            glib::ExitCode::SUCCESS
        }
    }
}

// ── Explorer multi-select coalescing ───────────────────────

/// Quiet period after the last per-item Explorer launch before the merged
/// overlay is shown.
#[cfg(windows)]
const EXPLORER_COALESCE_WINDOW: Duration = Duration::from_millis(250);

/// Overlay request accumulated from one or more Explorer per-item launches.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingOverlay {
    category: WheelCategory,
    paths: Vec<PathBuf>,
}

/// Pure merge buffer: same-category requests are unioned (deduplicated, order
/// preserved, bounded by `MAX_DROPPED_PATHS`); a different category flushes
/// the buffered request so it is never mixed with the new one.
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct OverlayCoalescer {
    pending: Option<PendingOverlay>,
}

#[cfg(any(windows, test))]
impl OverlayCoalescer {
    /// Buffer `paths`; returns the previously buffered request when its
    /// category differs from `category`.
    fn push(&mut self, category: WheelCategory, paths: Vec<PathBuf>) -> Option<PendingOverlay> {
        use crate::desktop_trigger::paths::MAX_DROPPED_PATHS;

        let flushed = match &self.pending {
            Some(pending) if pending.category != category => self.pending.take(),
            _ => None,
        };
        let pending = self.pending.get_or_insert_with(|| PendingOverlay {
            category,
            paths: Vec::new(),
        });
        for path in paths {
            if pending.paths.len() >= MAX_DROPPED_PATHS {
                break;
            }
            if !pending.paths.contains(&path) {
                pending.paths.push(path);
            }
        }
        flushed
    }

    fn take(&mut self) -> Option<PendingOverlay> {
        self.pending.take()
    }
}

#[cfg(windows)]
#[derive(Default)]
struct ExplorerBatch {
    coalescer: OverlayCoalescer,
    timer: Option<glib::SourceId>,
    hold: Option<gio::ApplicationHoldGuard>,
}

#[cfg(windows)]
thread_local! {
    static EXPLORER_BATCH: RefCell<ExplorerBatch> = RefCell::new(ExplorerBatch::default());
}

/// Buffer an Explorer overlay launch and (re)start the quiet-period timer.
/// The application is held until the merged overlay has been shown, so a
/// first launch with no daemon does not exit before the timer fires.
#[cfg(windows)]
fn coalesce_explorer_overlay(app: &adw::Application, category: WheelCategory, paths: Vec<PathBuf>) {
    let flushed = EXPLORER_BATCH.with(|batch| {
        let mut batch = batch.borrow_mut();
        let flushed = batch.coalescer.push(category, paths);
        if let Some(timer) = batch.timer.take() {
            timer.remove();
        }
        if batch.hold.is_none() {
            batch.hold = Some(app.hold());
        }
        let app = app.clone();
        batch.timer = Some(glib::timeout_add_local(
            EXPLORER_COALESCE_WINDOW,
            move || {
                let (pending, hold) = EXPLORER_BATCH.with(|batch| {
                    let mut batch = batch.borrow_mut();
                    batch.timer = None;
                    (batch.coalescer.take(), batch.hold.take())
                });
                if let Some(pending) = pending {
                    crate::overlay::build_overlay_window(&app, pending.category, &pending.paths);
                }
                drop(hold);
                glib::ControlFlow::Break
            },
        ));
        flushed
    });
    if let Some(pending) = flushed {
        crate::overlay::build_overlay_window(app, pending.category, &pending.paths);
    }
}

thread_local! {
    static DAEMON_HOLDER: RefCell<Option<DaemonHolder>> = const { RefCell::new(None) };
}

struct DaemonHolder {
    _hold_guard: gio::ApplicationHoldGuard,
    _error_notifier: StatusListener,
    handle: Option<crate::desktop_trigger::daemon::TriggerDaemonHandle>,
    overlay: Rc<crate::overlay::OverlaySession>,
    settings: Rc<RefCell<Settings>>,
}

pub(crate) fn daemon_overlay(app: &adw::Application) -> Rc<crate::overlay::OverlaySession> {
    ensure_daemon_running(app);
    DAEMON_HOLDER.with(|cell| {
        cell.borrow()
            .as_ref()
            .expect("daemon initialized")
            .overlay
            .clone()
    })
}

fn ensure_daemon_running(app: &adw::Application) {
    DAEMON_HOLDER.with(|cell| {
        let mut holder = cell.borrow_mut();
        if holder.is_some() {
            return;
        }

        let hold_guard = app.hold();
        let config_store = Rc::new(ConfigStore::default_location());
        let mut initial_settings = config_store.load().unwrap_or_default();
        initial_settings.autostart_enabled = crate::platform::autostart_is_enabled();
        crate::tray::set_triggers_paused(initial_settings.triggers_paused);
        let settings = Rc::new(RefCell::new(initial_settings));

        apply_theme(&settings.borrow());
        // Packaged launches (AppRun sets APPDIR on Linux; an engine manifest
        // beside the executable on Windows) keep each user's file-manager
        // integration pointing at the installed launcher, so right-click works
        // for every account without a per-user installer.
        if packaged_launch()
            && let Err(error) = crate::platform::install_desktop_service_menus()
        {
            eprintln!("File manager integration unavailable: {error}");
        }
        if let Err(error) = crate::tray::install(app) {
            eprintln!("StatusNotifier unavailable: {error}");
        }
        let processing_result = engine_install_root().and_then(|root| {
            ProcessingService::new(
                root,
                settings.borrow().concurrency as usize,
                settings.borrow().history_limit as usize,
            )
            .map(Rc::new)
            .map_err(|error| error.to_string())
        });
        let (processing, startup_error) = match processing_result {
            Ok(processing) => (Some(processing), None),
            Err(error) => (None, Some(error)),
        };

        let processing_poll_active = Rc::new(Cell::new(false));
        let notifications =
            NotificationController::new(app, settings.borrow().notifications_enabled);

        let overlay_session = crate::overlay::OverlaySession::new(
            app,
            settings.clone(),
            processing.clone(),
            processing_poll_active.clone(),
            notifications.clone(),
        );
        overlay_session
            .status()
            .set_history_limit(settings.borrow().history_limit as usize);
        if let Some(error) = startup_error {
            overlay_session
                .status()
                .set_fatal(format!("Processing engines unavailable: {error}"));
        }
        if let Some(processing) = processing {
            start_processing_poll(
                processing,
                overlay_session.status(),
                processing_poll_active,
                notifications.clone(),
            );
        }

        let handle = crate::desktop_trigger::daemon::start_trigger_daemon(
            overlay_session.clone(),
            settings.clone(),
        );

        // Daemon actions have no window to show errors in: surface each new
        // fatal status (e.g. a failed Bluetooth share) as a notification.
        let seen = Cell::new(overlay_session.status().snapshot().fatal_generation);
        let error_notifier = overlay_session.status().connect_changed(move |state| {
            if state.fatal_generation != seen.get() {
                seen.set(state.fatal_generation);
                if let Some(message) = &state.fatal_error {
                    notifications.notify_error(message);
                }
            }
        });

        *holder = Some(DaemonHolder {
            _hold_guard: hold_guard,
            _error_notifier: error_notifier,
            handle,
            overlay: overlay_session,
            settings,
        });
    });
}

pub(crate) fn update_daemon_settings(new_settings: &Settings) {
    DAEMON_HOLDER.with(|cell| {
        let mut holder = cell.borrow_mut();
        if let Some(holder) = holder.as_mut() {
            *holder.settings.borrow_mut() = new_settings.clone();
            holder.overlay.update_visual_settings(new_settings);
            holder
                .overlay
                .set_notifications_enabled(new_settings.notifications_enabled);
            holder
                .overlay
                .status()
                .set_history_limit(new_settings.history_limit as usize);
            if let Some(service) = holder.overlay.processing()
                && let Err(error) = service.set_concurrency(new_settings.concurrency as usize)
            {
                holder
                    .overlay
                    .status()
                    .set_fatal(format!("Could not apply processing concurrency: {error}"));
            }
            crate::tray::set_triggers_paused(new_settings.triggers_paused);
            if let Some(mut handle) = holder.handle.take() {
                handle.stop();
            }
            holder.handle = crate::desktop_trigger::daemon::start_trigger_daemon(
                holder.overlay.clone(),
                holder.settings.clone(),
            );
        }
    });
}

pub fn open_history_window(app: &adw::Application) {
    ensure_daemon_running(app);
    for window in app.windows() {
        if window.title().as_deref() == Some("Entropy History") {
            window.present();
            return;
        }
    }
    DAEMON_HOLDER.with(|cell| {
        let holder = cell.borrow();
        if let Some(holder) = holder.as_ref() {
            let parent = adw::ApplicationWindow::builder()
                .application(app)
                .title("Entropy History")
                .default_width(620)
                .default_height(520)
                .build();
            present_history(
                &parent,
                &holder.overlay.status(),
                holder.overlay.processing().as_ref(),
            );
            parent.present();
        }
    });
}

fn open_main_ui(app: &adw::Application) {
    ensure_daemon_running(app);
    let config_store = Rc::new(ConfigStore::default_location());
    let settings = config_store.load().unwrap_or_default();
    if !settings.onboarding_completed {
        let status = StatusModel::new();
        present_standalone_onboarding(app, Rc::new(RefCell::new(settings)), config_store, status);
    } else {
        present_standalone_settings(app, settings, config_store);
    }
}

fn open_settings_ui(app: &adw::Application) {
    ensure_daemon_running(app);
    let config_store = Rc::new(ConfigStore::default_location());
    let settings = config_store.load().unwrap_or_default();
    present_standalone_settings(app, settings, config_store);
}

fn build_onboarding_content_box(
    subtitle: &str,
    hint: &str,
) -> (gtk::Box, gtk::Button, Vec<gtk::Label>) {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(28)
        .margin_end(28)
        .css_classes(["onboarding"])
        .build();

    let app_icon = gtk::Image::builder()
        .icon_name("io.entropy.Entropy")
        .pixel_size(64)
        .halign(gtk::Align::Center)
        .css_classes(["onboarding-app-icon"])
        .build();
    content.append(&app_icon);

    content.append(
        &gtk::Label::builder()
            .label("File actions at the point of intent")
            .css_classes(["title-1"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build(),
    );

    content.append(
        &gtk::Label::builder()
            .label(subtitle)
            .wrap(true)
            .max_width_chars(52)
            .justify(gtk::Justification::Center)
            .build(),
    );

    let demo = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .halign(gtk::Align::Center)
        .build();

    let cards = [
        ("Shift", "entropy-convert-symbolic", "Convert"),
        ("Ctrl", "entropy-compress-symbolic", "Tools"),
        ("Alt", "entropy-duplicate-symbolic", "Actions"),
    ];

    let mut key_badges = Vec::new();
    for (key, icon_name, label) in cards {
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .valign(gtk::Align::Center)
            .css_classes(["onboarding-keycap"])
            .build();
        let key_label = gtk::Label::builder()
            .label(key)
            .css_classes(["wheel-keycap", "active"])
            .build();
        key_badges.push(key_label.clone());
        let icon = gtk::Image::builder()
            .icon_name(icon_name)
            .pixel_size(20)
            .build();
        let name_label = gtk::Label::builder()
            .label(label)
            .css_classes(["onboarding-card-title"])
            .build();
        card.append(&key_label);
        card.append(&icon);
        card.append(&name_label);
        demo.append(&card);
    }
    content.append(&demo);

    let hint_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk::Align::Center)
        .css_classes(["dim-label"])
        .build();
    let hint_icon = gtk::Image::builder()
        .icon_name("entropy-more-symbolic")
        .pixel_size(16)
        .build();
    let hint_label = gtk::Label::builder()
        .label(hint)
        .wrap(true)
        .max_width_chars(52)
        .justify(gtk::Justification::Center)
        .build();
    hint_row.append(&hint_icon);
    hint_row.append(&hint_label);
    content.append(&hint_row);

    let done = gtk::Button::builder()
        .label("Start using Entropy")
        .halign(gtk::Align::Center)
        .css_classes(["suggested-action", "pill"])
        .build();
    content.append(&done);

    (content, done, key_badges)
}

fn present_standalone_onboarding(
    app: &adw::Application,
    settings: Rc<RefCell<Settings>>,
    store: Rc<ConfigStore>,
    status: StatusModel,
) {
    for win in app.windows() {
        if win.title().as_deref() == Some("Welcome to Entropy") {
            win.present();
            return;
        }
    }

    let window = adw::Window::builder()
        .application(app)
        .title("Welcome to Entropy")
        .default_width(540)
        .default_height(470)
        .build();
    let (content, done, _keycaps) = build_onboarding_content_box(
        "Select files in Dolphin and hold Shift (Convert), Ctrl (Tools), or Alt (Actions) to trigger the wheel. Or drag files directly.",
        "Drag files from Dolphin directly, or right-click files → Actions → Entropy.",
    );
    window.set_content(Some(&content));

    let completed = Rc::new(Cell::new(false));
    let finish = {
        let settings = settings.clone();
        let store = store.clone();
        let status = status.clone();
        let completed = completed.clone();
        let parent = window.downgrade();
        Rc::new(move || {
            if completed.get() {
                return true;
            }
            let mut updated = settings.borrow().clone();
            updated.onboarding_completed = true;
            if let Err(error) = store.save(&updated) {
                let message = format!("Could not save onboarding state: {error}");
                status.set_fatal(&message);
                let dialog = adw::AlertDialog::builder()
                    .heading("Could not save onboarding")
                    .body(message)
                    .build();
                dialog.add_response("close", "Close");
                dialog.present(parent.upgrade().as_ref());
                return false;
            }
            *settings.borrow_mut() = updated.clone();
            update_daemon_settings(&updated);
            completed.set(true);
            true
        })
    };
    {
        let finish = finish.clone();
        let window = window.downgrade();
        done.connect_clicked(move |_| {
            if finish()
                && let Some(window) = window.upgrade()
            {
                window.close();
            }
        });
    }
    {
        let finish = finish.clone();
        window.connect_close_request(move |_| {
            if finish() {
                glib::Propagation::Proceed
            } else {
                glib::Propagation::Stop
            }
        });
    }

    window.present();
}

fn present_standalone_settings(app: &adw::Application, current: Settings, store: Rc<ConfigStore>) {
    for win in app.windows() {
        if let Ok(pref) = win.clone().downcast::<adw::PreferencesWindow>() {
            pref.present();
            return;
        }
    }

    let dummy_parent = adw::ApplicationWindow::builder()
        .application(app)
        .title("Entropy Settings")
        .visible(false)
        .build();
    let dummy_clone = dummy_parent.clone();
    crate::settings::present_settings(&dummy_parent, current, move |new_settings| {
        let report_error = |message: String| {
            DAEMON_HOLDER.with(|cell| {
                if let Some(holder) = cell.borrow().as_ref() {
                    holder.overlay.status().set_fatal(message.clone());
                }
            });
            let dialog = adw::AlertDialog::builder()
                .heading("Could not save settings")
                .body(&message)
                .build();
            dialog.add_response("close", "Close");
            dialog.present(None::<&gtk::Window>);
        };
        if let Err(error) = store.save(&new_settings) {
            report_error(format!("Could not persist settings: {error}"));
            dummy_clone.close();
            return;
        }
        apply_theme(&new_settings);
        if let Err(error) = crate::platform::set_autostart_enabled(new_settings.autostart_enabled) {
            report_error(format!("Could not update autostart: {error}"));
        }
        update_daemon_settings(&new_settings);
        dummy_clone.close();
    });
    for widget in gtk::Window::list_toplevels() {
        if let Ok(preferences) = widget.downcast::<adw::PreferencesWindow>()
            && preferences.transient_for().as_ref() == Some(dummy_parent.upcast_ref())
        {
            preferences.set_application(Some(app));
            let parent = dummy_parent.downgrade();
            preferences.connect_close_request(move |_| {
                if let Some(parent) = parent.upgrade() {
                    parent.close();
                }
                glib::Propagation::Proceed
            });
        }
    }
}

// ── Operation dispatcher ───────────────────────────────────

/// Shared daemon handles needed to submit and track a dialog-configured job.
struct DispatchHandles<'a> {
    status: &'a StatusModel,
    processing: Option<&'a Rc<ProcessingService>>,
    poll_active: &'a Rc<Cell<bool>>,
    notifications: &'a NotificationController,
    settings: &'a Rc<RefCell<Settings>>,
}

fn dispatch_operation(
    op: OperationId,
    files: &[entropy_core::detection::DetectedFile],
    window: Option<&adw::ApplicationWindow>,
    handles: DispatchHandles<'_>,
) -> bool {
    let DispatchHandles {
        status,
        processing,
        poll_active,
        notifications,
        settings,
    } = handles;
    if files.is_empty() {
        return false;
    }

    let overlay_parent = window.is_some_and(crate::overlay::is_overlay_window);

    let Some(processing) = processing.cloned() else {
        status.set_fatal(
            "Processing engines are unavailable; reinstall the complete Entropy package",
        );
        if overlay_parent && let Some(window) = window {
            window.set_focusable(false);
            window.set_visible(false);
        }
        return false;
    };
    let status = status.clone();
    let poll_active = poll_active.clone();
    let notifications = notifications.clone();
    if let Some(window) = window {
        if overlay_parent {
            window.set_focusable(true);
        }
        let dialog_parent = window.clone();
        let cancel_parent = window.clone();
        // The dialog derives the `<original>_<action>` suffix from the options
        // the user builds; only location and collision come from here.
        let output_defaults = settings_output_spec(
            &settings.borrow(),
            &OperationOptions::Inspect,
            op == OperationId::Convert,
        );
        crate::operation_dialog::present_operation_dialog(
            window,
            op,
            files,
            output_defaults,
            move |request| {
                if overlay_parent {
                    dialog_parent.set_focusable(false);
                    dialog_parent.close();
                }
                match processing.submit(request.clone()) {
                    Ok(_) => {
                        status.enqueue(&request);
                        start_processing_poll(
                            processing.clone(),
                            status.clone(),
                            poll_active.clone(),
                            notifications.clone(),
                        );
                    }
                    Err(error) => status.set_fatal(error.to_string()),
                }
            },
            move || {
                if overlay_parent {
                    cancel_parent.set_focusable(false);
                    cancel_parent.close();
                }
            },
        );
        true
    } else {
        false
    }
}

fn start_processing_poll(
    processing: Rc<ProcessingService>,
    status: StatusModel,
    poll_active: Rc<Cell<bool>>,
    notifications: NotificationController,
) {
    if poll_active.replace(true) {
        return;
    }
    let app = notifications.application().clone();
    let mut hold_guard = Some(app.hold());
    glib::timeout_add_local(Duration::from_millis(50), move || {
        loop {
            match processing.try_recv() {
                Ok(event) => {
                    if let ProcessingEvent::Finished(result) = &event {
                        notifications.notify_result(result);
                    }
                    status.apply_event(event);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if status
                        .snapshot()
                        .jobs
                        .iter()
                        .any(|job| matches!(job.status, JobStatus::Pending | JobStatus::Running))
                    {
                        status.apply_event(ProcessingEvent::Fatal(
                            "Processing worker stopped before completing its jobs".into(),
                        ));
                    }
                    poll_active.set(false);
                    drop(hold_guard.take());
                    return glib::ControlFlow::Break;
                }
            }
        }
        let has_active_jobs = status
            .snapshot()
            .jobs
            .iter()
            .any(|job| matches!(job.status, JobStatus::Pending | JobStatus::Running));
        if has_active_jobs || processing.is_initializing() {
            glib::ControlFlow::Continue
        } else {
            poll_active.set(false);
            drop(hold_guard.take());
            glib::ControlFlow::Break
        }
    });
}

// ── Status bar ─────────────────────────────────────────────

fn build_status_bar(
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
) -> (gtk::Box, StatusListener) {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .css_classes(["status-bar"])
        .build();
    let summary_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let label = gtk::Label::builder()
        .label("Ready")
        .xalign(0.0)
        .hexpand(true)
        .build();
    summary_row.append(&label);
    if let Some(service) = processing.cloned() {
        let cancel_all = gtk::Button::builder()
            .label("Cancel all")
            .css_classes(["flat"])
            .build();
        let status = status.clone();
        cancel_all.connect_clicked(move |_| {
            if let Err(error) = service.cancel_all() {
                status.set_fatal(format!("Could not cancel operations: {error}"));
            }
        });
        summary_row.append(&cancel_all);
    }
    container.append(&summary_row);

    let jobs_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    container.append(&jobs_box);
    let label_c = label.downgrade();
    let jobs_c = jobs_box.downgrade();
    let service = processing.cloned();
    let status_c = status.clone();
    let listener = status.connect_changed(move |state| {
        let (Some(label_c), Some(jobs_c)) = (label_c.upgrade(), jobs_c.upgrade()) else {
            return;
        };
        let active = state
            .jobs
            .iter()
            .filter(|job| matches!(job.status, JobStatus::Pending | JobStatus::Running))
            .count();
        if let Some(error) = &state.fatal_error {
            label_c.set_label(error);
            label_c.add_css_class("error");
        } else if active > 0 {
            label_c.remove_css_class("error");
            let summary = format!(
                "{active} active operation{}",
                if active == 1 { "" } else { "s" }
            );
            label_c.set_label(&summary);
        } else if let Some(info) = &state.info_message {
            label_c.remove_css_class("error");
            label_c.set_label(info);
        } else {
            label_c.remove_css_class("error");
            label_c.set_label("Ready");
        }

        while let Some(child) = jobs_c.first_child() {
            jobs_c.remove(&child);
        }
        for job in state.jobs.iter().rev() {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .css_classes(["job-item"])
                .build();
            let details = if let Some(error) = job.errors.first() {
                format!("{} — {}", job.label, error)
            } else {
                format!(
                    "{} — {} item{} — {:?}",
                    job.label,
                    job.input_count,
                    if job.input_count == 1 { "" } else { "s" },
                    job.status
                )
            };
            let details = format!(
                "{details} · {} ms{}",
                job.duration_ms,
                job.size_delta
                    .map(|delta| format!(" · {delta:+} bytes"))
                    .unwrap_or_default()
            );
            row.append(
                &gtk::Label::builder()
                    .label(details)
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build(),
            );
            if job.status == JobStatus::Running {
                row.append(
                    &gtk::ProgressBar::builder()
                        .fraction(job.progress.fraction.clamp(0.0, 1.0))
                        .width_request(120)
                        .build(),
                );
            }
            if matches!(job.status, JobStatus::Pending | JobStatus::Running)
                && let Some(service) = service.clone()
            {
                let id = job.id;
                let cancel = gtk::Button::builder()
                    .icon_name("entropy-close-symbolic")
                    .tooltip_text("Cancel operation")
                    .css_classes(["flat"])
                    .build();
                let status = status_c.clone();
                cancel.connect_clicked(move |_| {
                    if let Err(error) = service.cancel(id) {
                        status.set_fatal(format!("Could not cancel operation: {error}"));
                    }
                });
                row.append(&cancel);
            } else if let Some(output) = job.outputs.first() {
                let file = gio::File::for_path(output);
                let open = gtk::Button::builder()
                    .icon_name("entropy-output-symbolic")
                    .tooltip_text("Open output")
                    .css_classes(["flat"])
                    .build();
                let status = status_c.clone();
                open.connect_clicked(move |_| {
                    if let Err(error) = gio::AppInfo::launch_default_for_uri(
                        &file.uri(),
                        None::<&gio::AppLaunchContext>,
                    ) {
                        status.set_fatal(format!("Could not open output: {error}"));
                    }
                });
                row.append(&open);
            }
            jobs_c.append(&row);
        }
    });
    (container, listener)
}

fn present_history(
    parent: &adw::ApplicationWindow,
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
) {
    let (status_bar, listener) = build_status_bar(status, processing);
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    if let Some(service) = processing.cloned() {
        let clear = gtk::Button::with_label("Clear");
        let status = status.clone();
        clear.connect_clicked(move |_| match service.clear_history() {
            Ok(()) => status.clear_history(),
            Err(error) => status.set_fatal(format!("Could not clear history: {error}")),
        });
        header.pack_end(&clear);
    }
    if let Some(service) = processing
        && let Err(error) = service.request_history()
    {
        status.set_fatal(format!("Could not load history: {error}"));
    }
    toolbar.add_top_bar(&header);
    let listener = RefCell::new(Some(listener));
    parent.connect_close_request(move |_| {
        listener.borrow_mut().take();
        glib::Propagation::Proceed
    });
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&status_bar)
        .build();
    toolbar.set_content(Some(&scroller));
    parent.set_content(Some(&toolbar));
    let escape = gtk::ShortcutController::new();
    escape.set_scope(gtk::ShortcutScope::Managed);
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    parent.add_controller(escape);
}

pub(crate) fn detect_files_helper(paths: &[PathBuf]) -> Vec<entropy_core::detection::DetectedFile> {
    crate::selection::detect_selection(paths).unwrap_or_default()
}

/// Output location and collision policy from settings; the filename always
/// follows `<original>_<action>` via [`OperationOptions::output_suffix`].
fn settings_output_spec(
    settings: &Settings,
    options: &OperationOptions,
    use_new_ext: bool,
) -> OutputSpec {
    let location = if settings.output_directory.trim().is_empty() {
        OutputLocation::SameDirectory
    } else {
        OutputLocation::Directory(PathBuf::from(settings.output_directory.trim()))
    };
    let collision = match settings.collision_policy {
        entropy_core::config::CollisionPolicy::Rename
        | entropy_core::config::CollisionPolicy::Ask => {
            entropy_core::jobs::CollisionPolicy::AutoRename
        }
        entropy_core::config::CollisionPolicy::Skip => entropy_core::jobs::CollisionPolicy::Skip,
    };
    OutputSpec {
        location,
        collision,
        naming: OutputNaming {
            prefix: String::new(),
            suffix: options.output_suffix(),
            use_new_extension: use_new_ext,
        },
    }
}
fn submit_direct_request(
    request: JobRequest,
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
    poll_active: &Rc<Cell<bool>>,
    notifications: &NotificationController,
) -> bool {
    if let Some(service) = processing {
        match service.submit(request.clone()) {
            Ok(_) => {
                status.enqueue(&request);
                start_processing_poll(
                    (*service).clone(),
                    status.clone(),
                    poll_active.clone(),
                    notifications.clone(),
                );
                true
            }
            Err(error) => {
                status.set_fatal(error.to_string());
                false
            }
        }
    } else {
        status.set_fatal(
            "Processing engines are unavailable; reinstall the complete Entropy package",
        );
        false
    }
}

pub(crate) fn wheel_action_requires_dialog(action: &WheelAction) -> bool {
    match action {
        WheelAction::Tool(operation) => !matches!(
            operation,
            OperationId::Compress
                | OperationId::RemoveMetadata
                | OperationId::ExtractAudio
                | OperationId::RemoveAudio
                | OperationId::ExtractArchive
                | OperationId::CreateArchive
                | OperationId::Merge
        ),
        WheelAction::FileAction(FileManagementAction::Rename | FileManagementAction::Move) => true,
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_wheel_action(
    action: WheelAction,
    paths: &[PathBuf],
    pre_detected: Option<&[entropy_core::detection::DetectedFile]>,
    window: Option<&adw::ApplicationWindow>,
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
    poll_active: &Rc<Cell<bool>>,
    notifications: &NotificationController,
    settings: &Rc<RefCell<Settings>>,
) -> bool {
    if paths.is_empty() {
        return false;
    }

    let detected_storage;
    let detected = match pre_detected {
        Some(d) => d,
        None => {
            detected_storage = detect_files_helper(paths);
            &detected_storage
        }
    };
    if detected.len() != paths.len()
        || detected
            .iter()
            .zip(paths)
            .any(|(file, path)| &file.path != path)
    {
        status
            .set_fatal("The complete file selection is no longer readable; select the files again");
        return false;
    }

    // A single raster image opens the visual editor for crop/resize/rotate.
    if let WheelAction::Tool(op @ (OperationId::Resize | OperationId::Crop | OperationId::Rotate)) =
        action
        && let Some(window) = window
        && let [file] = detected
        && file.kind == entropy_core::detection::FileKind::Image
        && file.mime != "image/svg+xml"
        && let Ok(preview) = crate::image_editor::load_preview(&file.path)
    {
        let overlay_parent = crate::overlay::is_overlay_window(window);
        if overlay_parent {
            window.set_focusable(true);
        }
        let inputs = vec![file.path.clone()];
        let (status, processing, poll_active, notifications, settings) = (
            status.clone(),
            processing.cloned(),
            poll_active.clone(),
            notifications.clone(),
            settings.clone(),
        );
        let close_parent = window.clone();
        crate::image_editor::present_image_editor(
            window,
            op,
            preview,
            move |options| {
                let request = JobRequest {
                    id: JobId::new(),
                    operation: op,
                    inputs,
                    output: settings_output_spec(&settings.borrow(), &options, false),
                    options,
                };
                submit_direct_request(
                    request,
                    &status,
                    processing.as_ref(),
                    &poll_active,
                    &notifications,
                );
            },
            move || {
                if overlay_parent {
                    close_parent.set_focusable(false);
                    close_parent.close();
                }
            },
        );
        return true;
    }

    if action == WheelAction::Tool(OperationId::EditMetadata)
        && let Some(window) = window
        && crate::metadata_editor::supports(detected)
    {
        let overlay_parent = crate::overlay::is_overlay_window(window);
        if overlay_parent {
            window.set_focusable(true);
        }
        let inputs = paths.to_vec();
        let (status, processing, poll_active, notifications, settings) = (
            status.clone(),
            processing.cloned(),
            poll_active.clone(),
            notifications.clone(),
            settings.clone(),
        );
        let close_parent = window.clone();
        crate::metadata_editor::present_metadata_editor(
            window,
            detected,
            move |fields| {
                let options = OperationOptions::EditMetadata(fields);
                let request = JobRequest {
                    id: JobId::new(),
                    operation: OperationId::EditMetadata,
                    inputs,
                    output: settings_output_spec(&settings.borrow(), &options, false),
                    options,
                };
                submit_direct_request(
                    request,
                    &status,
                    processing.as_ref(),
                    &poll_active,
                    &notifications,
                );
            },
            move || {
                if overlay_parent {
                    close_parent.set_focusable(false);
                    close_parent.close();
                }
            },
        );
        return true;
    }

    match action {
        WheelAction::Convert(format) => {
            let is_media = !detected.is_empty()
                && detected.iter().all(|f| {
                    matches!(
                        f.kind,
                        entropy_core::detection::FileKind::Video
                            | entropy_core::detection::FileKind::Audio
                    )
                });
            let options = if is_media {
                OperationOptions::MediaConvert(MediaConvertOptions {
                    format,
                    preset: MediaPreset::Balanced,
                    custom: None,
                })
            } else {
                OperationOptions::Convert(ConvertOptions {
                    format,
                    quality: match format {
                        ConvertFormat::Png | ConvertFormat::Tiff | ConvertFormat::Bmp => None,
                        _ => Some(85),
                    },
                })
            };
            let out_spec = settings_output_spec(&settings.borrow(), &options, true);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!(
                "Converting {} file(s) to {:?}",
                paths.len(),
                format
            ));
            ok
        }
        WheelAction::Tool(OperationId::Compress) => {
            let is_media = !detected.is_empty()
                && detected.iter().all(|f| {
                    matches!(
                        f.kind,
                        entropy_core::detection::FileKind::Video
                            | entropy_core::detection::FileKind::Audio
                    )
                });
            // The Settings compression preset sets strength. Every level keeps
            // files visually equivalent; results that do not shrink are
            // discarded by the engine.
            let preset = settings.borrow().compression_preset;
            let options = if is_media {
                OperationOptions::MediaCompress(MediaCompressOptions {
                    preset: match preset {
                        entropy_core::config::CompressionPreset::Fast => MediaPreset::HighQuality,
                        entropy_core::config::CompressionPreset::Balanced => MediaPreset::Balanced,
                        entropy_core::config::CompressionPreset::Max => MediaPreset::SmallFile,
                    },
                    custom: None,
                })
            } else {
                OperationOptions::Compress(CompressOptions {
                    mode: CompressionMode::Lossy {
                        quality: match preset {
                            entropy_core::config::CompressionPreset::Fast => 90,
                            entropy_core::config::CompressionPreset::Balanced => 80,
                            entropy_core::config::CompressionPreset::Max => 65,
                        },
                    },
                })
            };
            let out_spec = settings_output_spec(&settings.borrow(), &options, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Compress,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Compressing {} file(s)", paths.len()));
            ok
        }
        WheelAction::Tool(OperationId::OrganizePdf) => {
            let organizer = crate::pdf_organizer::present_pdf_organizer(window, paths.to_vec());
            if let Some(parent) = window
                .filter(|window| crate::overlay::is_overlay_window(*window))
                .cloned()
            {
                organizer.connect_destroy(move |_| {
                    parent.set_focusable(false);
                    parent.close();
                });
            }
            true
        }
        WheelAction::Tool(OperationId::Rotate) => {
            let options = OperationOptions::Rotate(RotateOptions {
                angle: RotateAngle::Cw90,
            });
            let out_spec = settings_output_spec(&settings.borrow(), &options, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Rotate,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Rotating {} file(s)", paths.len()));
            // Rotate keeps the overlay open in case it becomes an editor; a
            // direct batch rotate has no window to show, so release it.
            if let Some(window) = window.filter(|w| crate::overlay::is_overlay_window(*w)) {
                window.set_focusable(false);
                window.close();
            }
            ok
        }
        WheelAction::Tool(OperationId::RemoveMetadata) => {
            let out_spec =
                settings_output_spec(&settings.borrow(), &OperationOptions::RemoveMetadata, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::RemoveMetadata,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::RemoveMetadata,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Stripping metadata from {} file(s)", paths.len()));
            ok
        }
        WheelAction::Tool(OperationId::ExtractAudio) => {
            let out_spec =
                settings_output_spec(&settings.borrow(), &OperationOptions::ExtractAudio, true);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractAudio,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::ExtractAudio,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Extracting audio from {} file(s)", paths.len()));
            ok
        }
        WheelAction::Tool(OperationId::RemoveAudio) => {
            let out_spec =
                settings_output_spec(&settings.borrow(), &OperationOptions::RemoveAudio, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::RemoveAudio,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::RemoveAudio,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Removing audio from {} file(s)", paths.len()));
            ok
        }
        WheelAction::Tool(OperationId::ExtractArchive) => {
            let dest_dir = paths
                .first()
                .and_then(|p| p.parent())
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let options = OperationOptions::ExtractArchive(ExtractArchiveOptions {
                destination: dest_dir,
            });
            let out_spec = settings_output_spec(&settings.borrow(), &options, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractArchive,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Extracting {} archive(s)", paths.len()));
            ok
        }
        WheelAction::Tool(OperationId::CreateArchive) => {
            let options = OperationOptions::CreateArchive(CreateArchiveOptions {
                format: ArchiveFormat::Zip,
                compression_level: Some(6),
            });
            let out_spec = settings_output_spec(&settings.borrow(), &options, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::CreateArchive,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Creating archive for {} item(s)", paths.len()));
            ok
        }
        WheelAction::Tool(OperationId::Merge) => {
            let options = OperationOptions::Merge;
            let out_spec = settings_output_spec(&settings.borrow(), &options, false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Merge,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            let ok = submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Merging {} file(s)", paths.len()));
            ok
        }
        WheelAction::Tool(op) => dispatch_operation(
            op,
            detected,
            window,
            DispatchHandles {
                status,
                processing,
                poll_active,
                notifications,
                settings,
            },
        ),
        WheelAction::FileAction(FileManagementAction::Rename) => dispatch_operation(
            OperationId::Rename,
            detected,
            window,
            DispatchHandles {
                status,
                processing,
                poll_active,
                notifications,
                settings,
            },
        ),
        WheelAction::FileAction(FileManagementAction::Move) => {
            dispatch_move_with_picker(paths, window, status)
        }
        WheelAction::FileAction(action) => {
            execute_file_action(action, paths, status, &settings.borrow())
        }
        WheelAction::More => false,
    }
}
struct FileActionTask {
    action: FileManagementAction,
    paths: Vec<PathBuf>,
    output_directory: PathBuf,
    sender: mpsc::SyncSender<Result<String, String>>,
}

static FILE_ACTION_QUEUE: std::sync::LazyLock<mpsc::SyncSender<FileActionTask>> =
    std::sync::LazyLock::new(|| {
        let (tx, rx) = mpsc::sync_channel::<FileActionTask>(16);
        let _ = std::thread::Builder::new()
            .name("entropy-file-action-worker".to_string())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    let result =
                        perform_file_action(task.action, &task.paths, &task.output_directory);
                    let _ = task.sender.send(result);
                }
            });
        tx
    });

const MAX_FILE_ACTION_ENTRIES: u64 = 100_000;
const MAX_FILE_ACTION_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_FILE_ACTION_DEPTH: usize = 64;
static COPY_STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default)]
struct CopyBudget {
    entries: u64,
    bytes: u64,
}

pub(crate) fn execute_file_action(
    action: FileManagementAction,
    paths: &[PathBuf],
    status: &StatusModel,
    settings: &Settings,
) -> bool {
    #[cfg(windows)]
    if action == FileManagementAction::SendBluetooth {
        return start_bluetooth_send(paths, status, settings.notifications_enabled);
    }
    if action == FileManagementAction::Share {
        match crate::file_actions::share(paths) {
            Err(error) => {
                status.set_fatal(error);
                return false;
            }
            Ok(receiver) => {
                status.set_info(if cfg!(windows) {
                    "Preparing share; folders are sent as ZIP"
                } else {
                    "Preparing Bluetooth share; folders are sent as ZIP"
                });
                let status = status.clone();
                let hold = gio::Application::default().map(|application| application.hold());
                glib::timeout_add_local(Duration::from_millis(100), move || {
                    let _keep_application_alive = &hold;
                    match receiver.try_recv() {
                        Ok(Ok(())) => status.set_info(if cfg!(windows) {
                            "Share sheet opened"
                        } else {
                            "Bluetooth recipient picker finished"
                        }),
                        Ok(Err(error)) => status.set_fatal(error),
                        Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            status.set_fatal(if cfg!(windows) {
                                "Share worker stopped"
                            } else {
                                "Bluetooth share worker stopped"
                            })
                        }
                    }
                    glib::ControlFlow::Break
                });
                return true;
            }
        }
    }
    let desktop_result = match action {
        FileManagementAction::Float => Some(crate::floating_shelf::show(paths)),
        FileManagementAction::Terminal => Some(crate::file_actions::terminal(paths)),
        FileManagementAction::Copy => Some(crate::file_actions::copy(paths)),
        _ => None,
    };
    if let Some(result) = desktop_result {
        match result {
            Ok(()) => {
                status.set_info("File action handed to the desktop");
                return true;
            }
            Err(error) => {
                status.set_fatal(error);
                return false;
            }
        }
    }
    if action == FileManagementAction::Move {
        return dispatch_move_with_picker(paths, None, status);
    }
    if action == FileManagementAction::CopyPath {
        match crate::file_actions::copy_paths(paths) {
            Ok(()) => {
                status.set_info(format!("Copied {} path(s) to clipboard", paths.len()));
                return true;
            }
            Err(error) => {
                status.set_fatal(error);
                return false;
            }
        }
    }

    if !matches!(
        action,
        FileManagementAction::Duplicate | FileManagementAction::Copy | FileManagementAction::Move
    ) {
        return false;
    }
    enqueue_file_action(action, paths, status, Path::new(&settings.output_directory))
}

/// Opens the Bluetooth device picker and follows the transfer on the UI
/// thread: progress goes to the status line, the outcome to a tray
/// notification (when notifications are on) or, for a failure, a fatal status
/// that the daemon surfaces as its own notification.
#[cfg(windows)]
fn start_bluetooth_send(paths: &[PathBuf], status: &StatusModel, notify: bool) -> bool {
    use crate::file_actions::BluetoothEvent;
    let receiver = match crate::file_actions::send_bluetooth(paths) {
        Ok(receiver) => receiver,
        Err(error) => {
            status.set_fatal(error);
            return false;
        }
    };
    status.set_info("Choose a phone to send to");
    let status = status.clone();
    let hold = gio::Application::default().map(|application| application.hold());
    glib::timeout_add_local(Duration::from_millis(100), move || {
        let _keep_application_alive = &hold;
        loop {
            match receiver.try_recv() {
                Ok(BluetoothEvent::Connecting { device }) => {
                    status.set_info(format!("Connecting to {device}"));
                }
                Ok(BluetoothEvent::Progress {
                    device,
                    file,
                    file_index,
                    file_count,
                    percent,
                }) => status.set_info(if file_count > 1 {
                    format!(
                        "Sending {file} ({} of {file_count}) to {device}: {percent}%",
                        file_index + 1
                    )
                } else {
                    format!("Sending {file} to {device}: {percent}%")
                }),
                Ok(BluetoothEvent::Dismissed) => {
                    status.set_info("Bluetooth send cancelled");
                    return glib::ControlFlow::Break;
                }
                Ok(BluetoothEvent::Finished(Ok(summary))) => {
                    status.set_info(summary.clone());
                    if notify {
                        crate::tray::notify("Sent over Bluetooth", &summary);
                    }
                    return glib::ControlFlow::Break;
                }
                Ok(BluetoothEvent::Finished(Err(error))) => {
                    status.set_fatal(error);
                    return glib::ControlFlow::Break;
                }
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    status.set_fatal("Bluetooth send worker stopped");
                    return glib::ControlFlow::Break;
                }
            }
        }
    });
    true
}

fn enqueue_file_action(
    action: FileManagementAction,
    paths: &[PathBuf],
    status: &StatusModel,
    output_directory: &Path,
) -> bool {
    let paths = paths.to_vec();
    let output_directory = output_directory.to_path_buf();
    let status = status.clone();
    let (sender, receiver) = mpsc::sync_channel(1);
    if let Err(error) = FILE_ACTION_QUEUE.try_send(FileActionTask {
        action,
        paths,
        output_directory,
        sender,
    }) {
        let message = match error {
            mpsc::TrySendError::Full(_) => {
                "Too many active file operations; please wait".to_string()
            }
            mpsc::TrySendError::Disconnected(_) => "File action worker is unavailable".to_string(),
        };
        status.set_fatal(message);
        return false;
    }

    let hold = gio::Application::default().map(|application| application.hold());
    glib::timeout_add_local(Duration::from_millis(16), move || {
        let _keep_application_alive = &hold;
        match receiver.try_recv() {
            Ok(Ok(message)) => {
                status.set_info(message);
                glib::ControlFlow::Break
            }
            Ok(Err(error)) => {
                status.set_fatal(error);
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => {
                status.set_fatal("File action worker stopped without a result");
                glib::ControlFlow::Break
            }
        }
    });
    true
}

fn perform_file_action(
    action: FileManagementAction,
    paths: &[PathBuf],
    output_directory: impl AsRef<Path>,
) -> Result<String, String> {
    let output_directory = output_directory.as_ref();
    if paths.is_empty() {
        return Err("No files were supplied".to_owned());
    }
    for path in paths {
        validate_file_action_source(path)?;
    }

    let output = if output_directory.as_os_str().is_empty() {
        None
    } else {
        let output = output_directory.to_path_buf();
        let metadata = std::fs::symlink_metadata(&output)
            .map_err(|error| format!("Output directory is unavailable: {error}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Output directory must be a real local directory".to_owned());
        }
        Some(output)
    };

    let mut completed = 0_usize;
    for source in paths {
        match action {
            FileManagementAction::Duplicate => {
                let parent = source
                    .parent()
                    .ok_or_else(|| "Source has no parent directory".to_owned())?;
                copy_with_unique_name(source, parent, true)
                    .map_err(|error| format!("Could not duplicate an item: {error}"))?;
                completed += 1;
            }
            FileManagementAction::Copy => {
                let destination = output
                    .as_deref()
                    .or_else(|| source.parent())
                    .ok_or_else(|| "Source has no destination directory".to_owned())?;
                copy_with_unique_name(source, destination, false)
                    .map_err(|error| format!("Could not copy an item: {error}"))?;
                completed += 1;
            }
            FileManagementAction::Move => {
                let destination = output
                    .as_deref()
                    .or_else(|| source.parent())
                    .ok_or_else(|| "Source has no destination directory".to_owned())?;
                if source.parent() == Some(destination) {
                    continue;
                }
                move_with_unique_name(source, destination)
                    .map_err(|error| format!("Could not move an item: {error}"))?;
                completed += 1;
            }
            _ => unreachable!("file action filtered before worker dispatch"),
        }
    }

    let verb = match action {
        FileManagementAction::Duplicate => "Duplicated",
        FileManagementAction::Copy => "Copied",
        FileManagementAction::Move => "Moved",
        _ => unreachable!("file action filtered before worker dispatch"),
    };
    Ok(format!("{verb} {completed} item(s)"))
}

fn validate_file_action_source(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Source is unavailable: {error}"))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() || (!file_type.is_file() && !file_type.is_dir()) {
        return Err("Source must be a regular file or directory".to_owned());
    }
    Ok(())
}

fn copy_with_unique_name(
    source: &Path,
    destination: &Path,
    duplicate: bool,
) -> io::Result<PathBuf> {
    for index in 0..10_000_u32 {
        let candidate = unique_destination(source, destination, duplicate, index)?;
        let mut budget = CopyBudget::default();
        match copy_entry_new(source, &candidate, 0, &mut budget) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no collision-free output name is available",
    ))
}

fn unique_destination(
    source: &Path,
    destination: &Path,
    duplicate: bool,
    index: u32,
) -> io::Result<PathBuf> {
    let file_name = source
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?;
    if !duplicate && index == 0 && destination.join(file_name) != source {
        return Ok(destination.join(file_name));
    }

    let stem = source.file_stem().unwrap_or(file_name);
    let mut name = stem.to_os_string();
    if duplicate {
        // `<original>_duplicated`, then `<original>_duplicated (2)` …
        name.push("_duplicated");
        if index > 0 {
            name.push(format!(" ({})", index + 1));
        }
    } else {
        let suffix = if destination.join(file_name) == source {
            index + 1
        } else {
            index
        };
        name.push(format!(" ({suffix})"));
    }
    if let Some(extension) = source.extension() {
        name.push(".");
        name.push(extension);
    }
    Ok(destination.join(name))
}

fn copy_entry_new(
    source: &Path,
    destination: &Path,
    depth: usize,
    budget: &mut CopyBudget,
) -> io::Result<()> {
    if depth > MAX_FILE_ACTION_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory nesting exceeds the safety bound",
        ));
    }
    budget.entries = budget.entries.saturating_add(1);
    if budget.entries > MAX_FILE_ACTION_ENTRIES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "directory entry count exceeds the safety bound",
        ));
    }

    let metadata = std::fs::symlink_metadata(source)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "symbolic links are not copied",
        ));
    }
    if file_type.is_file() {
        budget.bytes = budget.bytes.saturating_add(metadata.len());
        if budget.bytes > MAX_FILE_ACTION_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "copy size exceeds the safety bound",
            ));
        }
        #[cfg(unix)]
        let mut input = {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(source)?
        };
        // Opened with FILE_FLAG_OPEN_REPARSE_POINT; links and junctions are rejected.
        #[cfg(windows)]
        let mut input = entropy_engine::secure_fs::open_regular(source)?;
        let (staging, mut output) = create_staging_file(destination)?;
        let result = (|| {
            let copied = io::copy(
                &mut std::io::Read::by_ref(&mut input).take(metadata.len().saturating_add(1)),
                &mut output,
            )?;
            if copied != metadata.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "source changed while it was copied",
                ));
            }
            output.flush()?;
            output.sync_all()?;
            drop(output);
            rename_noreplace(&staging, destination)?;
            std::fs::set_permissions(destination, metadata.permissions())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&staging);
        }
        return result;
    }
    if !file_type.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported filesystem entry",
        ));
    }

    let staging = create_staging_directory(destination)?;
    let copy_result = (|| {
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_entry_new(
                &entry.path(),
                &staging.join(entry.file_name()),
                depth + 1,
                budget,
            )?;
        }
        rename_noreplace(&staging, destination)?;
        std::fs::set_permissions(destination, metadata.permissions())?;
        Ok(())
    })();
    if copy_result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    copy_result
}

fn staging_path(destination: &Path) -> io::Result<PathBuf> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    let sequence = COPY_STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".entropy-stage-{}-{sequence}", std::process::id())))
}

fn create_staging_file(destination: &Path) -> io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..100 {
        let staging = staging_path(destination)?;
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::OpenOptionsExt as _;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staging)
        };
        // create_new through a link-free ancestor chain.
        #[cfg(windows)]
        let created = entropy_engine::secure_fs::create_regular(&staging);
        match created {
            Ok(file) => return Ok((staging, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a private staging file",
    ))
}

fn create_staging_directory(destination: &Path) -> io::Result<PathBuf> {
    for _ in 0..100 {
        let staging = staging_path(destination)?;
        #[cfg_attr(windows, allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        #[cfg(windows)]
        entropy_engine::secure_fs::verify_parent(&staging)?;
        match builder.create(&staging) {
            Ok(()) => return Ok(staging),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a private staging directory",
    ))
}

fn move_with_unique_name(source: &Path, destination: &Path) -> io::Result<PathBuf> {
    for index in 0..10_000_u32 {
        let candidate = unique_destination(source, destination, false, index)?;
        match rename_noreplace(source, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no collision-free output name is available",
    ))
}

#[cfg(unix)]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "source contains NUL"))?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "destination contains NUL"))?;
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `MoveFileExW` without replace-existing, after rejecting linked ancestors.
#[cfg(windows)]
fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    entropy_engine::secure_fs::rename_noreplace(source, destination)
}

/// True when running from an installed package, whose launcher path is stable
/// enough to register with the file manager.
#[cfg(unix)]
fn packaged_launch() -> bool {
    std::env::var_os("APPDIR").is_some()
}

#[cfg(windows)]
fn packaged_launch() -> bool {
    std::env::var_os("ENTROPY_INSTALL_ROOT").is_none() && engine_install_root().is_ok()
}

// ── Move (folder picker → bounded worker) ──────────────────

fn dispatch_move_with_picker(
    paths: &[PathBuf],
    window: Option<&adw::ApplicationWindow>,
    status: &StatusModel,
) -> bool {
    let dialog = gtk::FileDialog::builder()
        .title("Choose move destination")
        .modal(true)
        .build();

    // Set initial folder to the first file's parent, if available.
    if let Some(parent) = paths.first().and_then(|p| p.parent()) {
        dialog.set_initial_folder(Some(&gio::File::for_path(parent)));
    }

    let paths = paths.to_vec();
    let status = status.clone();

    let overlay_parent = window
        .filter(|window| crate::overlay::is_overlay_window(*window))
        .cloned();
    let hold = gio::Application::default().map(|application| application.hold());

    dialog.select_folder(window, None::<&gio::Cancellable>, move |result| {
        let _keep_application_alive = &hold;
        if let Some(window) = overlay_parent {
            window.set_focusable(false);
            window.close();
        }
        let folder = match result {
            Ok(folder) => folder,
            Err(error) => {
                if error.matches(gtk::DialogError::Dismissed)
                    || error.matches(gtk::DialogError::Cancelled)
                    || error.matches(gio::IOErrorEnum::Cancelled)
                {
                    status.set_info("Move cancelled");
                } else {
                    status.set_fatal(format!("Could not choose move destination: {error}"));
                }
                return;
            }
        };
        let Some(dest) = folder.path() else {
            status.set_fatal(
                "The selected folder is not a local path; \
                     move only supports local directories",
            );
            return;
        };

        enqueue_file_action(FileManagementAction::Move, &paths, &status, &dest);
    });
    true
}

pub(crate) fn engine_install_root() -> Result<PathBuf, String> {
    if let Some(configured) = std::env::var_os("ENTROPY_INSTALL_ROOT") {
        let root = PathBuf::from(configured);
        if !root.is_absolute() {
            return Err("ENTROPY_INSTALL_ROOT must be an absolute path".to_string());
        }
        return Ok(root);
    }

    let mut candidates = Vec::new();
    if let Some(appdir) = std::env::var_os("APPDIR") {
        candidates.push(PathBuf::from(appdir).join("usr"));
    }
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
    {
        candidates.push(directory.to_path_buf());
        if let Some(prefix) = directory.parent() {
            candidates.push(prefix.to_path_buf());
        }
    }
    #[cfg(unix)]
    candidates.push(PathBuf::from("/usr/lib/entropy"));

    candidates
        .into_iter()
        .find(|candidate| {
            candidate
                .join("share/entropy/engine-manifest.json")
                .is_file()
        })
        .ok_or_else(|| "verified engine manifest was not found beside the application".to_string())
}

// ── Theme application ──────────────────────────────────────

pub(crate) fn apply_theme(settings: &Settings) {
    apply_appearance(
        settings.theme,
        Some(&settings.accent_color),
        Some(&settings.text_color),
    );
    if let Some(gtk_settings) = gtk::Settings::default() {
        gtk_settings.set_gtk_enable_animations(settings.animations_enabled);
    }
}

/// Apply theme mode and custom colours through one display-wide provider.
///
/// Saved settings and the live Settings preview share this provider, so a
/// preview can never be overridden by stale saved colours. The colour CSS is
/// loaded before the colour scheme changes: each switch restyles once, with
/// the final colours, instead of flashing the old colours on the new scheme.
pub(crate) fn apply_appearance(
    theme: ThemeMode,
    accent: Option<&entropy_core::config::HexColor>,
    text: Option<&entropy_core::config::HexColor>,
) {
    thread_local! {
        static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    }
    let css = appearance_css(theme, accent, text);
    PROVIDER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let provider = slot.get_or_insert_with(|| {
            let provider = gtk::CssProvider::new();
            if let Some(display) = gtk::gdk::Display::default() {
                gtk::style_context_add_provider_for_display(
                    &display,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
                );
            }
            provider
        });
        provider.load_from_string(&css);
    });
    let scheme = match theme {
        ThemeMode::Light => adw::ColorScheme::ForceLight,
        ThemeMode::Dark => adw::ColorScheme::ForceDark,
        ThemeMode::System => adw::ColorScheme::Default,
    };
    let style_manager = adw::StyleManager::default();
    if style_manager.color_scheme() != scheme {
        style_manager.set_color_scheme(scheme);
    }
}

/// Custom colour CSS for an explicit Light or Dark theme.
///
/// Each colour applies only if it stays readable on that theme's surface
/// (the same WCAG limits Settings enforces), so switching between Light and
/// Dark never shows, e.g., the dark default text colour on a dark window.
fn appearance_css(
    theme: ThemeMode,
    accent: Option<&entropy_core::config::HexColor>,
    text: Option<&entropy_core::config::HexColor>,
) -> String {
    use entropy_core::config::HexColor;
    let surface = match theme {
        ThemeMode::Light => HexColor {
            r: 0xF7,
            g: 0xF8,
            b: 0xFC,
        },
        ThemeMode::Dark => HexColor {
            r: 0x17,
            g: 0x19,
            b: 0x1F,
        },
        ThemeMode::System => return String::new(),
    };
    let mut css = String::new();
    if let Some(accent) =
        accent.filter(|c| c.contrast_ratio(&surface) >= crate::settings::MIN_CONTRAST_LARGE)
    {
        css.push_str(&format!(
            "@define-color accent_color {accent};\n@define-color accent_bg_color {accent};\n"
        ));
    }
    if let Some(text) =
        text.filter(|c| c.contrast_ratio(&surface) >= crate::settings::MIN_CONTRAST_NORMAL)
    {
        // The text colour drives every libadwaita foreground, not only windows.
        for name in [
            "window_fg_color",
            "view_fg_color",
            "card_fg_color",
            "headerbar_fg_color",
            "popover_fg_color",
            "dialog_fg_color",
            "sidebar_fg_color",
        ] {
            css.push_str(&format!("@define-color {name} {text};\n"));
        }
    }
    css
}

// ── Operation labels ───────────────────────────────────────

pub fn operation_label(op: OperationId) -> &'static str {
    match op {
        OperationId::Convert => "Convert",
        OperationId::Compress => "Compress",
        OperationId::ChangeBitrate => "Change Bitrate",
        OperationId::Resize => "Resize",
        OperationId::Crop => "Crop",
        OperationId::Rotate => "Rotate",
        OperationId::RemoveMetadata => "Remove Metadata",
        OperationId::EditMetadata => "Edit Metadata",
        OperationId::Trim => "Trim",
        OperationId::ExtractAudio => "Extract Audio",
        OperationId::ExtractFrames => "Extract Frames",
        OperationId::RemoveAudio => "Remove Audio",
        OperationId::Inspect => "Inspect",
        OperationId::Merge => "Merge",
        OperationId::Split => "Split",
        OperationId::OrganizePdf => "Organize PDF",
        OperationId::ExtractPages => "Extract Pages",
        OperationId::CreateArchive => "Create Archive",
        OperationId::ExtractArchive => "Extract Archive",
        OperationId::Rename => "Rename",
        OperationId::FindDuplicates => "Find Duplicates",
    }
}

// ── CSS loading ────────────────────────────────────────────

/// Load the application stylesheet. Called once at startup.
pub fn load_css() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn custom_colors_apply_only_when_readable_on_the_theme() {
        let dark_text = entropy_core::config::HexColor {
            r: 0x17,
            g: 0x1A,
            b: 0x23,
        };
        let light_text = entropy_core::config::HexColor {
            r: 0xC0,
            g: 0xBF,
            b: 0xBC,
        };
        let accent = entropy_core::config::HexColor {
            r: 0x31,
            g: 0x57,
            b: 0xD5,
        };
        // Default dark text: used in Light, ignored in Dark.
        let light = appearance_css(ThemeMode::Light, Some(&accent), Some(&dark_text));
        assert!(light.contains("@define-color window_fg_color #171A23;"));
        let dark = appearance_css(ThemeMode::Dark, Some(&accent), Some(&dark_text));
        assert!(!dark.contains("window_fg_color"));
        assert!(appearance_css(ThemeMode::Dark, None, Some(&light_text)).contains("view_fg_color"));
        assert!(appearance_css(ThemeMode::System, Some(&accent), Some(&light_text)).is_empty());
    }

    fn pb(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn overlay_coalescer_merges_same_category_and_deduplicates() {
        let mut coalescer = OverlayCoalescer::default();
        assert!(
            coalescer
                .push(WheelCategory::Conversion, pb(&["a", "b"]))
                .is_none()
        );
        assert!(
            coalescer
                .push(WheelCategory::Conversion, pb(&["b", "c", "a"]))
                .is_none()
        );
        assert_eq!(
            coalescer.take(),
            Some(PendingOverlay {
                category: WheelCategory::Conversion,
                paths: pb(&["a", "b", "c"]),
            })
        );
        assert_eq!(coalescer.take(), None);
    }

    #[test]
    fn overlay_coalescer_category_mismatch_flushes_previous() {
        let mut coalescer = OverlayCoalescer::default();
        coalescer.push(WheelCategory::Conversion, pb(&["a"]));
        let flushed = coalescer.push(WheelCategory::ProcessingTools, pb(&["b"]));
        assert_eq!(
            flushed,
            Some(PendingOverlay {
                category: WheelCategory::Conversion,
                paths: pb(&["a"]),
            })
        );
        assert_eq!(
            coalescer.take(),
            Some(PendingOverlay {
                category: WheelCategory::ProcessingTools,
                paths: pb(&["b"]),
            })
        );
    }

    #[test]
    fn overlay_coalescer_bounds_paths() {
        use crate::desktop_trigger::paths::MAX_DROPPED_PATHS;

        let mut coalescer = OverlayCoalescer::default();
        let first: Vec<PathBuf> = (0..MAX_DROPPED_PATHS - 1)
            .map(|i| PathBuf::from(format!("f{i}")))
            .collect();
        coalescer.push(WheelCategory::FileActions, first);
        coalescer.push(WheelCategory::FileActions, pb(&["x", "y", "z"]));
        let pending = coalescer.take().expect("pending overlay");
        assert_eq!(pending.paths.len(), MAX_DROPPED_PATHS);
        assert_eq!(pending.paths.last(), Some(&PathBuf::from("x")));
    }

    #[test]
    fn test_settings_output_spec_names_outputs_by_action() {
        let s = Settings {
            output_directory: String::new(),
            collision_policy: entropy_core::config::CollisionPolicy::Rename,
            ..Default::default()
        };
        let convert = OperationOptions::Convert(ConvertOptions {
            format: ConvertFormat::Png,
            quality: None,
        });
        let spec = settings_output_spec(&s, &convert, true);
        assert_eq!(spec.location, OutputLocation::SameDirectory);
        assert_eq!(
            spec.collision,
            entropy_core::jobs::CollisionPolicy::AutoRename
        );
        assert_eq!(spec.naming.prefix, "");
        assert_eq!(spec.naming.suffix, "_converted_png");
        assert!(spec.naming.use_new_extension);

        let s2 = Settings {
            output_directory: "/tmp/entropy-out".to_string(),
            collision_policy: entropy_core::config::CollisionPolicy::Skip,
            ..Default::default()
        };
        let spec2 = settings_output_spec(&s2, &OperationOptions::RemoveMetadata, false);
        assert_eq!(
            spec2.location,
            OutputLocation::Directory(PathBuf::from("/tmp/entropy-out"))
        );
        assert_eq!(spec2.collision, entropy_core::jobs::CollisionPolicy::Skip);
        assert_eq!(spec2.naming.suffix, "_metadata_removed");
        assert!(!spec2.naming.use_new_extension);
    }
    #[test]
    fn test_detect_files_helper_unicode_spaces() {
        let dir = tempdir().unwrap();
        let unicode_file = dir.path().join("spécial document 2026 #1.png");
        // Write standard 1x1 PNG bytes
        let png_bytes = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        std::fs::write(&unicode_file, png_bytes).unwrap();

        let detected = detect_files_helper(std::slice::from_ref(&unicode_file));
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].kind, entropy_core::detection::FileKind::Image);
        assert_eq!(detected[0].path, unicode_file);
    }
    #[test]
    fn test_execute_file_action_duplicate() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("document.txt");
        std::fs::write(&src, b"Entropy Duplicate Test").unwrap();

        perform_file_action(
            FileManagementAction::Duplicate,
            std::slice::from_ref(&src),
            "",
        )
        .unwrap();

        let dup = dir.path().join("document_duplicated.txt");
        assert!(
            dup.is_file(),
            "duplicate file must be created beside original"
        );
        assert_eq!(std::fs::read(&dup).unwrap(), b"Entropy Duplicate Test");
        assert_eq!(std::fs::read(&src).unwrap(), b"Entropy Duplicate Test");
    }

    #[test]
    fn test_execute_file_action_copy_and_move() {
        let dir = tempdir().unwrap();
        let out_dir = dir.path().join("output");
        std::fs::create_dir_all(&out_dir).unwrap();

        let src_copy = dir.path().join("to_copy.txt");
        std::fs::write(&src_copy, b"copy test").unwrap();

        let src_move = dir.path().join("to_move.txt");
        std::fs::write(&src_move, b"move test").unwrap();

        let output_directory = out_dir.display().to_string();
        perform_file_action(
            FileManagementAction::Copy,
            std::slice::from_ref(&src_copy),
            &output_directory,
        )
        .unwrap();
        assert!(src_copy.is_file(), "source must remain after copy");
        assert!(
            out_dir.join("to_copy.txt").is_file(),
            "copied file must exist in out_dir"
        );

        // Test Move
        perform_file_action(
            FileManagementAction::Move,
            std::slice::from_ref(&src_move),
            &output_directory,
        )
        .unwrap();
        assert!(!src_move.exists(), "source must not exist after move");
        assert!(
            out_dir.join("to_move.txt").is_file(),
            "moved file must exist in out_dir"
        );
    }

    #[test]
    fn file_copy_auto_renames_without_overwriting() {
        let dir = tempdir().unwrap();
        let source_dir = dir.path().join("source");
        let output_dir = dir.path().join("output");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&output_dir).unwrap();
        let source = source_dir.join("item.txt");
        let existing = output_dir.join("item.txt");
        std::fs::write(&source, b"new").unwrap();
        std::fs::write(&existing, b"original").unwrap();

        perform_file_action(
            FileManagementAction::Copy,
            std::slice::from_ref(&source),
            output_dir.display().to_string(),
        )
        .unwrap();

        assert_eq!(std::fs::read(existing).unwrap(), b"original");
        assert_eq!(
            std::fs::read(output_dir.join("item (1).txt")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(source).unwrap(), b"new");
    }
    #[test]
    fn test_parse_launch_command() {
        let cmd = parse_launch_command(&["entropy".to_string()]);
        assert_eq!(cmd, Ok(LaunchCommand::Standard { paths: vec![] }));

        let cmd2 = parse_launch_command(&[
            "entropy".to_string(),
            "/path/to/1.png".to_string(),
            "/path/to/2.pdf".to_string(),
        ]);
        assert_eq!(
            cmd2,
            Ok(LaunchCommand::Standard {
                paths: vec![
                    PathBuf::from("/path/to/1.png"),
                    PathBuf::from("/path/to/2.pdf")
                ]
            })
        );

        let cmd3 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "tools".to_string(),
            "/path/to/3.jpg".to_string(),
        ]);
        assert_eq!(
            cmd3,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::ProcessingTools,
                paths: vec![PathBuf::from("/path/to/3.jpg")]
            })
        );

        let cmd4 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel=actions".to_string(),
            "/path/to/4.txt".to_string(),
        ]);
        assert_eq!(
            cmd4,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::FileActions,
                paths: vec![PathBuf::from("/path/to/4.txt")]
            })
        );

        let cmd5 =
            parse_launch_command(&["entropy".to_string(), "--install-service-menus".to_string()]);
        assert_eq!(cmd5, Ok(LaunchCommand::InstallServiceMenus));

        let cmd6 = parse_launch_command(&["entropy".to_string(), "--settings".to_string()]);
        assert_eq!(cmd6, Ok(LaunchCommand::Settings));
    }

    #[test]
    fn test_parse_launch_command_overlay_with_dash_dash() {
        let cmd = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "conversion".to_string(),
            "--".to_string(),
            "/path/to/doc.pdf".to_string(),
        ]);
        assert_eq!(
            cmd,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::Conversion,
                paths: vec![PathBuf::from("/path/to/doc.pdf")]
            })
        );

        let cmd2 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "tools".to_string(),
            "--".to_string(),
            "/path/to/video.mp4".to_string(),
        ]);
        assert_eq!(
            cmd2,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::ProcessingTools,
                paths: vec![PathBuf::from("/path/to/video.mp4")]
            })
        );

        let cmd3 = parse_launch_command(&[
            "entropy".to_string(),
            "--overlay".to_string(),
            "--wheel".to_string(),
            "actions".to_string(),
            "--".to_string(),
            "/path/to/archive.zip".to_string(),
        ]);
        assert_eq!(
            cmd3,
            Ok(LaunchCommand::Overlay {
                category: WheelCategory::FileActions,
                paths: vec![PathBuf::from("/path/to/archive.zip")]
            })
        );
    }

    #[test]
    fn test_parse_launch_command_rejections() {
        // Empty paths with --overlay
        assert!(parse_launch_command(&["entropy".to_string(), "--overlay".to_string()]).is_err());
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
                "conversion".to_string(),
            ])
            .is_err()
        );
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
                "tools".to_string(),
                "--".to_string(),
            ])
            .is_err()
        );

        // Invalid wheel category
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
                "bogus".to_string(),
                "/path/to/file.png".to_string(),
            ])
            .is_err()
        );
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel=invalid".to_string(),
                "/path/to/file.png".to_string(),
            ])
            .is_err()
        );

        // Missing argument for --wheel
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--overlay".to_string(),
                "--wheel".to_string(),
            ])
            .is_err()
        );
        assert!(
            parse_launch_command(&[
                "entropy".to_string(),
                "--settings".to_string(),
                "/path/to/file.png".to_string(),
            ])
            .is_err()
        );
    }
}
