// SPDX-License-Identifier: AGPL-3.0-or-later
//! Application shell: window, workspace, drag-and-drop, file picker,
//! radial wheel composition, status surface, theme, settings, and actions.

use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::io::{self, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use entropy_core::capabilities::{
    FileManagementAction, LossClass, OperationId, WheelAction, WheelCategory, common_capabilities,
    wheel_items_for_category,
};
use entropy_core::config::{ConfigStore, ModifierKey, Settings, ThemeMode, WheelMode};
use entropy_core::jobs::{
    ArchiveFormat, CollisionPolicy, CompressOptions, CompressionMode, ConvertFormat,
    ConvertOptions, CreateArchiveOptions, ExtractArchiveOptions, JobError, JobId, JobProgress,
    JobRequest, JobResult, JobStatus, MediaCompressOptions, MediaConvertOptions, MediaPreset,
    OperationOptions, OutputLocation, OutputNaming, OutputSpec, RotateAngle, RotateOptions,
};
use gtk::gio;
use gtk::glib;

use crate::platform::NotificationController;
use crate::processing::{Event as ProcessingEvent, ProcessingService};
use crate::selection::{SelectionModel, build_selection_strip};
use crate::wheel::RadialWheel;

// ── Job status surface state ───────────────────────────────

#[derive(Debug, Clone)]
pub struct JobView {
    pub id: JobId,
    pub operation: OperationId,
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
    pub info_message: Option<String>,
}

type StatusListener = Box<dyn Fn(&StatusState)>;

#[derive(Clone)]
pub struct StatusModel {
    state: Rc<RefCell<StatusState>>,
    listeners: Rc<RefCell<Vec<StatusListener>>>,
}

#[derive(Clone)]
struct ProcessingUi {
    service: Option<Rc<ProcessingService>>,
    poll_active: Rc<Cell<bool>>,
    notifications: NotificationController,
}

impl StatusModel {
    pub fn new() -> Self {
        Self {
            state: Rc::new(RefCell::new(StatusState::default())),
            listeners: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn enqueue(&self, request: &JobRequest) {
        self.state.borrow_mut().jobs.push(JobView {
            id: request.id,
            operation: request.operation,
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
            ProcessingEvent::Fatal(message) => state.fatal_error = Some(message),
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
        self.state.borrow_mut().fatal_error = Some(message.into());
        self.notify();
    }
    pub fn set_info(&self, message: impl Into<String>) {
        self.state.borrow_mut().info_message = Some(message.into());
        self.notify();
    }

    pub fn clear_history(&self) {
        self.state.borrow_mut().jobs.clear();
        self.notify();
    }

    pub fn snapshot(&self) -> StatusState {
        self.state.borrow().clone()
    }

    pub fn connect_changed<F: Fn(&StatusState) + 'static>(&self, callback: F) {
        callback(&self.state.borrow());
        self.listeners.borrow_mut().push(Box::new(callback));
    }

    fn notify(&self) {
        let state = self.state.borrow();
        for callback in self.listeners.borrow().iter() {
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

pub fn parse_launch_command(args: &[String]) -> Result<LaunchCommand, String> {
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
            category = Some(parse_wheel_category(cat_str)?);
        } else if let Some(cat_str) = arg.strip_prefix("--wheel=") {
            is_overlay = true;
            category = Some(parse_wheel_category(cat_str)?);
        } else if !arg.starts_with('-') {
            paths.push(PathBuf::from(arg));
        } else {
            return Err(format!("unknown option '{arg}'"));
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
        crate::wheel::register_icon_resources();
        load_css();
    });

    app.connect_activate(on_activate);
    app.connect_open(on_open);
    app.connect_command_line(on_command_line);

    app
}

// ── Activate (no files) ────────────────────────────────────

fn on_activate(app: &adw::Application) {
    open_main_ui(app);
}

// ── Open (desktop actions / command-line paths) ────────────

fn on_open(app: &adw::Application, files: &[gio::File], _hint: &str) {
    let paths: Vec<PathBuf> = files.iter().filter_map(|f| f.path()).collect();
    build_window(app, &paths);
}

// ── Command line handler (D-Bus / CLI / ServiceMenus) ─────

fn on_command_line(
    app: &adw::Application,
    cmdline: &gio::ApplicationCommandLine,
) -> glib::ExitCode {
    let raw_args = cmdline.arguments();
    let cwd = cmdline.cwd();
    let args: Vec<String> = raw_args
        .into_iter()
        .map(|s| s.to_string_lossy().to_string())
        .collect();

    let mut cmd = match parse_launch_command(&args) {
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
                    println!("Installed Dolphin ServiceMenu at: {}", path.display());
                    glib::ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("Failed to install Dolphin ServiceMenu: {err}");
                    glib::ExitCode::FAILURE
                }
            }
        }
        LaunchCommand::Overlay { category, paths } => {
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

thread_local! {
    static DAEMON_HOLDER: RefCell<Option<DaemonHolder>> = const { RefCell::new(None) };
}

struct DaemonHolder {
    _hold_guard: gio::ApplicationHoldGuard,
    handle: Option<crate::desktop_trigger::daemon::TriggerDaemonHandle>,
    overlay: Rc<crate::overlay::OverlaySession>,
    settings: Rc<RefCell<Settings>>,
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
        if let Err(error) = crate::tray::install(app) {
            eprintln!("StatusNotifier unavailable: {error}");
        }
        let processing = engine_install_root()
            .and_then(|root| {
                ProcessingService::new(
                    root,
                    settings.borrow().concurrency as usize,
                    settings.borrow().history_limit as usize,
                )
                .map_err(|error| error.to_string())
            })
            .ok()
            .map(Rc::new);

        let processing_poll_active = Rc::new(Cell::new(false));
        let notifications =
            NotificationController::new(app, settings.borrow().notifications_enabled);

        let overlay_session = crate::overlay::OverlaySession::new(
            app,
            settings.clone(),
            processing,
            processing_poll_active,
            notifications,
        );

        let handle = crate::desktop_trigger::daemon::start_trigger_daemon(
            overlay_session.clone(),
            settings.clone(),
        );

        *holder = Some(DaemonHolder {
            _hold_guard: hold_guard,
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
    DAEMON_HOLDER.with(|cell| {
        let holder = cell.borrow();
        if let Some(holder) = holder.as_ref() {
            let parent = adw::ApplicationWindow::builder()
                .application(app)
                .title("Entropy History")
                .default_width(620)
                .default_height(520)
                .build();
            let parent_c = parent.clone();
            present_history(
                &parent,
                &holder.overlay.status(),
                holder.overlay.processing().as_ref(),
            );
            parent_c.present();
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
        Rc::new(move || {
            if completed.replace(true) {
                return;
            }
            settings.borrow_mut().onboarding_completed = true;
            if let Err(error) = store.save(&settings.borrow()) {
                status.set_fatal(format!("Could not save onboarding state: {error}"));
            }
        })
    };
    {
        let finish = finish.clone();
        let window = window.clone();
        done.connect_clicked(move |_| {
            finish();
            window.close();
        });
    }
    {
        let finish = finish.clone();
        window.connect_close_request(move |_| {
            finish();
            glib::Propagation::Proceed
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
        apply_theme(&new_settings);
        if let Err(error) = crate::platform::set_autostart_enabled(new_settings.autostart_enabled) {
            eprintln!("Could not update autostart: {error}");
        }
        let _ = store.save(&new_settings);
        update_daemon_settings(&new_settings);
        dummy_clone.close();
    });
}
// ── Window construction ────────────────────────────────────

fn build_window(app: &adw::Application, initial_paths: &[PathBuf]) {
    // If a window already exists, feed paths into the existing selection.
    if let Some(existing) = app.active_window() {
        if !initial_paths.is_empty() {
            let variant = initial_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let _ = existing.activate_action("win.add-files", Some(&variant.to_variant()));
        }
        existing.present();
        return;
    }

    // ── Load settings ──────────────────────────────────────
    let config_store = Rc::new(ConfigStore::default_location());
    let mut initial_settings = config_store.load().unwrap_or_default();
    initial_settings.autostart_enabled = crate::platform::autostart_is_enabled();
    let settings = Rc::new(RefCell::new(initial_settings));

    // ── Apply theme ────────────────────────────────────────
    apply_theme(&settings.borrow());

    // ── Shared models ──────────────────────────────────────
    let selection = SelectionModel::new();
    let status = StatusModel::new();
    let wheel = Rc::new(RadialWheel::new());
    {
        let current = settings.borrow();
        wheel.set_visual_options(
            current.wheel_size,
            current.wheel_opacity,
            current.animations_enabled,
            &current.accent_color,
        );
    }
    let processing = match engine_install_root().and_then(|root| {
        ProcessingService::new(
            root,
            settings.borrow().concurrency as usize,
            settings.borrow().history_limit as usize,
        )
        .map_err(|error| error.to_string())
    }) {
        Ok(service) => Some(Rc::new(service)),
        Err(message) => {
            status.set_fatal(format!("Processing engines unavailable: {message}"));
            None
        }
    };
    let processing_poll_active = Rc::new(Cell::new(false));
    let notifications = NotificationController::new(app, settings.borrow().notifications_enabled);

    // ── Main window ────────────────────────────────────────
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Entropy")
        .default_width(960)
        .default_height(680)
        .css_classes(["entropy-window"])
        .build();

    // ── Header bar ─────────────────────────────────────────
    let header = adw::HeaderBar::builder().build();

    let settings_button = gtk::Button::builder()
        .icon_name("entropy-settings-symbolic")
        .tooltip_text("Settings")
        .action_name("win.open-settings")
        .build();

    let history_button = gtk::Button::builder()
        .icon_name("entropy-history-symbolic")
        .tooltip_text("History")
        .action_name("win.open-history")
        .build();
    header.pack_end(&settings_button);
    header.pack_end(&history_button);

    // ── Workspace layout ───────────────────────────────────
    let workspace = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .css_classes(["workspace"])
        .vexpand(true)
        .build();

    // ── Empty state / drop target ──────────────────────────
    let empty_state = build_empty_state();
    let drop_area = build_drop_target(&selection, &empty_state);
    workspace.append(&drop_area);

    // ── Wheel area & secondary controls ────────────────────
    let wheel_container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .css_classes(["wheel-area"])
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .vexpand(true)
        .build();
    wheel_container.append(wheel.widget());

    // Secondary operation controls container
    let secondary_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .halign(gtk::Align::Center)
        .spacing(4)
        .css_classes(["secondary-controls"])
        .build();

    let secondary_actions_row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::Center)
        .build();
    secondary_box.append(&secondary_actions_row);
    wheel_container.append(&secondary_box);

    workspace.append(&wheel_container);

    // ── Selection strip (scrolled) ─────────────────────────
    let strip = build_selection_strip(&selection);
    let scrolled_strip = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .max_content_height(180)
        .propagate_natural_height(true)
        .child(&strip)
        .build();
    workspace.append(&scrolled_strip);

    // ── Status / jobs surface ──────────────────────────────
    let status_bar = build_status_bar(&status, processing.as_ref());
    workspace.append(&status_bar);

    // ── Assemble toolbar view ──────────────────────────────
    let toolbar_view = adw::ToolbarView::builder().build();
    toolbar_view.add_top_bar(&header);
    toolbar_view.set_content(Some(&workspace));

    window.set_content(Some(&toolbar_view));

    // ── Wire selection → wheel & secondary controls ────────
    {
        let wheel_c = wheel.clone();
        let drop_area_c = drop_area.clone();
        let wheel_cont = wheel_container.clone();
        let secondary_row_c = secondary_actions_row.clone();
        let window_c = window.clone();
        let status_c = status.clone();
        let processing_c = processing.clone();
        let poll_active_c = processing_poll_active.clone();
        let notifications_c = notifications.clone();

        selection.connect_changed(move |state| {
            let first_name = state
                .files
                .first()
                .and_then(|file| file.path.file_name())
                .and_then(|name| name.to_str());
            let total_bytes: u64 = state.files.iter().map(|f| f.size).sum();
            let size_str = if total_bytes > 0 {
                Some(crate::wheel::format_file_size(total_bytes))
            } else {
                None
            };
            wheel_c.set_selection_context(first_name, state.files.len(), size_str.as_deref());
            if state.files.is_empty() {
                drop_area_c.set_visible(true);
                wheel_cont.set_visible(false);
                wheel_c.set_actions(Vec::new());

                while let Some(child) = secondary_row_c.first_child() {
                    secondary_row_c.remove(&child);
                }
            } else {
                drop_area_c.set_visible(false);
                wheel_cont.set_visible(true);

                let caps = common_capabilities(&state.files);
                wheel_c.set_actions(caps.clone());

                // Rebuild secondary controls for current capabilities
                while let Some(child) = secondary_row_c.first_child() {
                    secondary_row_c.remove(&child);
                }

                for cap in &caps {
                    let btn_content = gtk::Box::builder()
                        .orientation(gtk::Orientation::Horizontal)
                        .spacing(6)
                        .build();

                    let icon = gtk::Image::from_icon_name(cap.icon);
                    btn_content.append(&icon);

                    let label = gtk::Label::new(Some(cap.label));
                    btn_content.append(&label);

                    let (loss_text, loss_class) = match cap.loss {
                        LossClass::Lossless => ("Lossless", "loss-badge-lossless"),
                        LossClass::Lossy => ("Lossy", "loss-badge-lossy"),
                        LossClass::Configurable => ("Configurable", "loss-badge-configurable"),
                    };
                    let loss_badge = gtk::Label::builder()
                        .label(loss_text)
                        .css_classes(["loss-badge", loss_class])
                        .build();
                    btn_content.append(&loss_badge);

                    let btn = gtk::Button::builder()
                        .child(&btn_content)
                        .tooltip_text(format!("{} ({})", cap.label, loss_text))
                        .css_classes(["secondary-action-button"])
                        .build();

                    let op_id = cap.operation;
                    let win_for_act = window_c.clone();
                    let status_for_act = status_c.clone();
                    let processing_for_act = processing_c.clone();
                    let poll_for_act = poll_active_c.clone();
                    let notifications_for_act = notifications_c.clone();
                    let files_snapshot = state.files.clone();

                    btn.connect_clicked(move |_| {
                        dispatch_operation(
                            op_id,
                            &files_snapshot,
                            Some(&win_for_act),
                            &status_for_act,
                            processing_for_act.as_ref(),
                            &poll_for_act,
                            &notifications_for_act,
                        );
                    });

                    secondary_row_c.append(&btn);
                }

                // Append Clear Selection button
                let clear_btn = gtk::Button::builder()
                    .label("Clear")
                    .tooltip_text("Clear current selection")
                    .action_name("win.clear-selection")
                    .css_classes(["flat"])
                    .build();
                secondary_row_c.append(&clear_btn);
            }
        });
    }

    let held_modifiers = Rc::new(Cell::new(gtk::gdk::ModifierType::empty()));

    // ── Wire wheel activation → queued request / action ────
    {
        let status_c = status.clone();
        let selection_c = selection.clone();
        let window_c = window.clone();
        let processing_c = processing.clone();
        let poll_active_c = processing_poll_active.clone();
        let notifications_c = notifications.clone();
        let settings_c = settings.clone();

        wheel.connect_action_activate(move |action| {
            let snap = selection_c.snapshot();
            let paths: Vec<PathBuf> = snap.files.iter().map(|f| f.path.clone()).collect();
            execute_wheel_action(
                action,
                &paths,
                Some(&snap.files),
                Some(&window_c),
                &status_c,
                &selection_c,
                processing_c.as_ref(),
                &poll_active_c,
                &notifications_c,
                &settings_c,
            );
        });
    }

    // ── Window actions ─────────────────────────────────────
    install_actions(
        &window,
        &selection,
        &status,
        &wheel,
        &settings,
        &config_store,
        ProcessingUi {
            service: processing.clone(),
            poll_active: processing_poll_active.clone(),
            notifications: notifications.clone(),
        },
    );

    // ── Keyboard shortcuts ─────────────────────────────────
    install_shortcuts(&window, &settings.borrow());

    // ── Key controller for hold/toggle wheel activation ───
    install_key_controller(&window, &wheel, &settings, &selection, &held_modifiers);

    // ── Drag-and-drop for files ────────────────────────────
    install_dnd(
        &window,
        &selection,
        &wheel,
        &wheel_container,
        &drop_area,
        &status,
        processing.clone(),
        &processing_poll_active,
        &notifications,
        &settings,
        &held_modifiers,
    );

    // ── Feed initial paths ─────────────────────────────────
    if !initial_paths.is_empty() {
        selection.set_paths(initial_paths.to_vec());
    }

    // Initial visibility state
    if selection.is_empty() {
        wheel_container.set_visible(false);
    } else {
        drop_area.set_visible(false);
    }

    window.present();
    if !settings.borrow().onboarding_completed {
        present_onboarding(
            &window,
            settings.clone(),
            config_store.clone(),
            status.clone(),
        );
    }
    if let Some(service) = processing {
        start_processing_poll(service, status, processing_poll_active, notifications);
    }
}

// ── Operation dispatcher ───────────────────────────────────

fn dispatch_operation(
    op: OperationId,
    files: &[entropy_core::detection::DetectedFile],
    window: Option<&adw::ApplicationWindow>,
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
    poll_active: &Rc<Cell<bool>>,
    notifications: &NotificationController,
) {
    if files.is_empty() {
        return;
    }

    let overlay_parent =
        window.is_some_and(|window| window.title().as_deref() == Some("Entropy Radial Overlay"));

    let Some(processing) = processing.cloned() else {
        status.set_fatal(
            "Processing engines are unavailable; reinstall the complete Entropy package",
        );
        if overlay_parent && let Some(window) = window {
            window.set_focusable(false);
            window.set_visible(false);
        }
        return;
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
        crate::operation_dialog::present_operation_dialog(
            window,
            op,
            files,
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
        while let Some(event) = processing.poll_event() {
            if let ProcessingEvent::Finished(result) = &event {
                notifications.notify_result(result);
            }
            status.apply_event(event);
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

// ── Empty state widget ─────────────────────────────────────

fn build_empty_state() -> gtk::Box {
    let container = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .css_classes(["empty-state"])
        .vexpand(true)
        .build();
    container.append(
        &gtk::Image::builder()
            .icon_name("io.entropy.Entropy")
            .pixel_size(64)
            .css_classes(["empty-state-icon"])
            .build(),
    );
    container.append(
        &gtk::Label::builder()
            .label("Drop files to open the action wheel")
            .css_classes(["empty-state-title"])
            .build(),
    );
    container.append(
        &gtk::Label::builder()
            .label("Choose files, or drag them here and hold a modifier while dropping")
            .wrap(true)
            .max_width_chars(48)
            .justify(gtk::Justification::Center)
            .css_classes(["empty-state-subtitle"])
            .build(),
    );
    let gestures = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::Center)
        .build();
    for (key, label) in [("Shift", "Convert"), ("Ctrl", "Tools"), ("Alt", "Actions")] {
        let item = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(5)
            .build();
        item.append(
            &gtk::Label::builder()
                .label(key)
                .css_classes(["wheel-keycap", "active"])
                .build(),
        );
        item.append(&gtk::Label::new(Some(label)));
        gestures.append(&item);
    }
    container.append(&gestures);
    container.append(
        &gtk::Button::builder()
            .label("Choose files…")
            .action_name("win.open-files")
            .css_classes(["suggested-action", "pill"])
            .build(),
    );
    container
}

fn present_onboarding(
    parent: &adw::ApplicationWindow,
    settings: Rc<RefCell<Settings>>,
    store: Rc<ConfigStore>,
    status: StatusModel,
) {
    let window = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Welcome to Entropy")
        .default_width(540)
        .default_height(470)
        .build();
    let (content, done, keycaps) = build_onboarding_content_box(
        "Drop files into Entropy. Hold a category key while dropping, move toward an action, then release.",
        "Dolphin right-click actions remain available when dragging is not convenient.",
    );
    window.set_content(Some(&content));

    let completed = Rc::new(Cell::new(false));
    let finish = {
        let settings = settings.clone();
        let store = store.clone();
        let status = status.clone();
        let completed = completed.clone();
        Rc::new(move || {
            if completed.replace(true) {
                return;
            }
            settings.borrow_mut().onboarding_completed = true;
            if let Err(error) = store.save(&settings.borrow()) {
                status.set_fatal(format!("Could not save onboarding state: {error}"));
            }
        })
    };
    {
        let finish = finish.clone();
        let window = window.clone();
        done.connect_clicked(move |_| {
            finish();
            window.close();
        });
    }
    {
        let finish = finish.clone();
        window.connect_close_request(move |_| {
            finish();
            glib::Propagation::Proceed
        });
    }

    let animate = settings.borrow().animations_enabled
        && gtk::Settings::default().is_none_or(|value| value.is_gtk_enable_animations());
    if animate {
        let weak_window = window.downgrade();
        let keycaps = keycaps.clone();
        let index = Cell::new(0usize);
        glib::timeout_add_local(Duration::from_millis(650), move || {
            let Some(window) = weak_window.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !window.is_visible() {
                return glib::ControlFlow::Break;
            }
            for (position, keycap) in keycaps.iter().enumerate() {
                if position == index.get() {
                    keycap.add_css_class("active");
                } else {
                    keycap.remove_css_class("active");
                }
            }
            index.set((index.get() + 1) % keycaps.len());
            glib::ControlFlow::Continue
        });
    }
    window.present();
}

// ── Drop target overlay ────────────────────────────────────

fn build_drop_target(_selection: &SelectionModel, empty_state: &gtk::Box) -> gtk::Box {
    let drop_area = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["drop-target"])
        .build();
    drop_area.append(empty_state);
    drop_area
}

// ── Status bar ─────────────────────────────────────────────

fn build_status_bar(status: &StatusModel, processing: Option<&Rc<ProcessingService>>) -> gtk::Box {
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
        cancel_all.connect_clicked(move |_| {
            let _ = service.cancel_all();
        });
        summary_row.append(&cancel_all);
    }
    container.append(&summary_row);

    let jobs_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .build();
    container.append(&jobs_box);
    let label_c = label.clone();
    let jobs_c = jobs_box.clone();
    let service = processing.cloned();
    status.connect_changed(move |state| {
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
        for job in state.jobs.iter().rev().take(8) {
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
                cancel.connect_clicked(move |_| {
                    let _ = service.cancel(id);
                });
                row.append(&cancel);
            } else if let Some(output) = job.outputs.first() {
                let file = gio::File::for_path(output);
                let open = gtk::Button::builder()
                    .icon_name("entropy-output-symbolic")
                    .tooltip_text("Open output")
                    .css_classes(["flat"])
                    .build();
                open.connect_clicked(move |_| {
                    let _ = gio::AppInfo::launch_default_for_uri(
                        &file.uri(),
                        None::<&gio::AppLaunchContext>,
                    );
                });
                row.append(&open);
            }
            jobs_c.append(&row);
        }
    });
    container
}

fn present_history(
    parent: &adw::ApplicationWindow,
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
) {
    let dialog = adw::Dialog::builder()
        .title("Processing History")
        .content_width(620)
        .content_height(520)
        .build();
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    if let Some(service) = processing.cloned() {
        let clear = gtk::Button::with_label("Clear");
        let status = status.clone();
        clear.connect_clicked(move |_| {
            if service.clear_history().is_ok() {
                status.clear_history();
            }
        });
        header.pack_end(&clear);
    }
    toolbar.add_top_bar(&header);
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let snapshot = status.snapshot();
    if snapshot.jobs.is_empty() {
        list.append(
            &gtk::Label::builder()
                .label("No processing history yet")
                .margin_top(24)
                .margin_bottom(24)
                .build(),
        );
    } else {
        for job in snapshot.jobs.iter().rev() {
            let size = job
                .size_delta
                .map(|delta| format!(" · {delta:+} bytes"))
                .unwrap_or_default();
            let detail = job
                .errors
                .first()
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "{} output{}",
                        job.outputs.len(),
                        if job.outputs.len() == 1 { "" } else { "s" }
                    )
                });
            let row = adw::ActionRow::builder()
                .title(format!("{} — {:?}", job.label, job.status))
                .subtitle(format!("{detail} · {} ms{size}", job.duration_ms))
                .build();
            list.append(&row);
        }
    }
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .build();
    toolbar.set_content(Some(&scroller));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

// ── Window actions ─────────────────────────────────────────

fn install_actions(
    window: &adw::ApplicationWindow,
    selection: &SelectionModel,
    status: &StatusModel,
    wheel: &Rc<RadialWheel>,
    settings: &Rc<RefCell<Settings>>,
    config_store: &Rc<ConfigStore>,
    processing: ProcessingUi,
) {
    let action_group = gio::SimpleActionGroup::new();

    // win.open-files — file picker
    {
        let sel = selection.clone();
        let win = window.clone();
        let action = gio::SimpleAction::new("open-files", None);
        action.connect_activate(move |_, _| {
            open_file_dialog(&win, &sel);
        });
        action_group.add_action(&action);
    }

    // win.add-files — programmatic add (from open/dnd)
    {
        let sel = selection.clone();
        let action = gio::SimpleAction::new("add-files", Some(glib::VariantTy::STRING));
        action.connect_activate(move |_, param| {
            if let Some(v) = param.and_then(|p| p.get::<String>()) {
                let paths: Vec<PathBuf> = v.lines().map(PathBuf::from).collect();
                sel.add_paths(paths);
            }
        });
        action_group.add_action(&action);
    }

    // win.clear-selection
    {
        let sel = selection.clone();
        let action = gio::SimpleAction::new("clear-selection", None);
        action.connect_activate(move |_, _| {
            sel.clear();
        });
        action_group.add_action(&action);
    }

    // win.open-settings — present settings dialog
    {
        let win = window.clone();
        let settings_c = settings.clone();
        let store = config_store.clone();
        let notifications_c = processing.notifications.clone();
        let wheel_c = wheel.clone();
        let status_c = status.clone();
        let action = gio::SimpleAction::new("open-settings", None);
        action.connect_activate(move |_, _| {
            let current = settings_c.borrow().clone();
            let settings_c2 = settings_c.clone();
            let store_c = store.clone();
            let win_c = win.clone();
            let notifications_c2 = notifications_c.clone();
            let wheel_c2 = wheel_c.clone();
            let status_c2 = status_c.clone();
            crate::settings::present_settings(&win, current, move |mut new_settings| {
                apply_theme(&new_settings);
                notifications_c2.set_enabled(new_settings.notifications_enabled);
                if let Err(error) =
                    crate::platform::set_autostart_enabled(new_settings.autostart_enabled)
                {
                    new_settings.autostart_enabled = false;
                    status_c2.set_fatal(format!("Could not update autostart: {error}"));
                }
                wheel_c2.set_visual_options(
                    new_settings.wheel_size,
                    new_settings.wheel_opacity,
                    new_settings.animations_enabled,
                    &new_settings.accent_color,
                );
                if let Err(error) = store_c.save(&new_settings) {
                    status_c2.set_fatal(format!("Could not save settings: {error}"));
                    return;
                }
                *settings_c2.borrow_mut() = new_settings;
                install_shortcuts_on_window(&win_c, &settings_c2.borrow());
            });
        });
        action_group.add_action(&action);
    }

    // win.open-history — open history dialog
    {
        let win = window.clone();
        let status_c = status.clone();
        let processing_c = processing.service.clone();
        let poll_active_c = processing.poll_active.clone();
        let notifications_c = processing.notifications.clone();
        let action = gio::SimpleAction::new("open-history", None);
        action.connect_activate(move |_, _| {
            if let Some(service) = &processing_c {
                let _ = service.request_history();
                start_processing_poll(
                    service.clone(),
                    status_c.clone(),
                    poll_active_c.clone(),
                    notifications_c.clone(),
                );
            }
            present_history(&win, &status_c, processing_c.as_ref());
        });
        action_group.add_action(&action);
    }

    // win.toggle-wheel — toggle or open wheel based on configured mode
    {
        let wh = wheel.clone();
        let settings_c = settings.clone();
        let sel = selection.clone();
        let action = gio::SimpleAction::new("toggle-wheel", None);
        action.connect_activate(move |_, _| {
            if sel.is_empty() {
                return;
            }
            if wh.is_open() {
                wh.close();
            } else {
                let settings = settings_c.borrow();
                let mode = if settings.sticky_keys_mode {
                    WheelMode::Toggle
                } else {
                    settings.wheel_mode
                };
                wh.open(mode);
                wh.widget().grab_focus();
            }
        });
        action_group.add_action(&action);
    }

    // win.open-wheel — explicit open
    {
        let wh = wheel.clone();
        let settings_c = settings.clone();
        let sel = selection.clone();
        let action = gio::SimpleAction::new("open-wheel", None);
        action.connect_activate(move |_, _| {
            if sel.is_empty() {
                return;
            }
            let settings = settings_c.borrow();
            let mode = if settings.sticky_keys_mode {
                WheelMode::Toggle
            } else {
                settings.wheel_mode
            };
            wh.open(mode);
            wh.widget().grab_focus();
        });
        action_group.add_action(&action);
    }

    // win.close-wheel — explicit close / cancel
    {
        let wh = wheel.clone();
        let action = gio::SimpleAction::new("close-wheel", None);
        action.connect_activate(move |_, _| {
            wh.close();
        });
        action_group.add_action(&action);
    }

    // win.cancel — cancels the wheel first, otherwise active jobs
    {
        let wh = wheel.clone();
        let processing_c = processing.service.clone();
        let action = gio::SimpleAction::new("cancel", None);
        action.connect_activate(move |_, _| {
            if wh.is_open() {
                wh.close();
            } else if let Some(service) = &processing_c {
                let _ = service.cancel_all();
            }
        });
        action_group.add_action(&action);
    }

    // win.organize-pdf — open the dedicated structural page workspace.
    {
        let win = window.clone();
        let action = gio::SimpleAction::new("organize-pdf", Some(glib::VariantTy::STRING));
        action.connect_activate(move |_, parameter| {
            let paths = parameter
                .and_then(|value| value.get::<String>())
                .map(|value| {
                    value
                        .lines()
                        .filter(|line| !line.is_empty())
                        .map(PathBuf::from)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !paths.is_empty() {
                crate::pdf_organizer::present_pdf_organizer(&win, paths);
            }
        });
        action_group.add_action(&action);
    }

    // win.repeat-last — repeat the last dispatched operation
    {
        let status_c = status.clone();
        let sel = selection.clone();
        let win = window.clone();
        let processing_c = processing.service.clone();
        let poll_active_c = processing.poll_active.clone();
        let notifications_c = processing.notifications.clone();
        let action = gio::SimpleAction::new("repeat-last", None);
        action.connect_activate(move |_, _| {
            let snap = status_c.snapshot();
            if let Some(last_job) = snap.jobs.last() {
                let files = sel.snapshot().files;
                if !files.is_empty() {
                    dispatch_operation(
                        last_job.operation,
                        &files,
                        Some(&win),
                        &status_c,
                        processing_c.as_ref(),
                        &poll_active_c,
                        &notifications_c,
                    );
                }
            }
        });
        action_group.add_action(&action);
    }

    window.insert_action_group("win", Some(&action_group));
}

// ── Keyboard shortcut installation ─────────────────────────

fn install_shortcuts(window: &adw::ApplicationWindow, settings: &Settings) {
    install_shortcuts_on_window(window, settings);
}

fn install_shortcuts_on_window(window: &adw::ApplicationWindow, settings: &Settings) {
    let app = window
        .application()
        .expect("window must belong to an application");

    let open_accel = settings
        .shortcuts
        .get("open_files")
        .map(|s| s.as_str())
        .unwrap_or("<Control>o");
    let settings_accel = settings
        .shortcuts
        .get("settings")
        .map(|s| s.as_str())
        .unwrap_or("<Control>comma");
    let wheel_accel = settings
        .shortcuts
        .get("wheel_toggle")
        .map(|s| s.as_str())
        .unwrap_or("space");
    let history_accel = settings
        .shortcuts
        .get("history")
        .map(|s| s.as_str())
        .unwrap_or("<Control>h");
    let repeat_accel = settings
        .shortcuts
        .get("repeat")
        .map(|s| s.as_str())
        .unwrap_or("<Control>r");
    let cancel_accel = settings
        .shortcuts
        .get("cancel")
        .map(|s| s.as_str())
        .unwrap_or("Escape");

    app.set_accels_for_action("win.open-files", &[open_accel]);
    app.set_accels_for_action("win.open-settings", &[settings_accel]);
    app.set_accels_for_action("win.toggle-wheel", &[wheel_accel]);
    app.set_accels_for_action("win.open-history", &[history_accel]);
    app.set_accels_for_action("win.repeat-last", &[repeat_accel]);
    app.set_accels_for_action("win.cancel", &[cancel_accel]);
    app.set_accels_for_action(
        "win.clear-selection",
        &["<Control>Delete", "<Control>BackSpace"],
    );
}

// ── Key controller for hold/toggle wheel activation ────────

fn wheel_accelerator_matches(
    settings: &Settings,
    keyval: gtk::gdk::Key,
    modifiers: gtk::gdk::ModifierType,
) -> bool {
    let accelerator = settings
        .shortcuts
        .get("wheel")
        .map(String::as_str)
        .unwrap_or("space");
    let Some((configured_key, configured_modifiers)) = gtk::accelerator_parse(accelerator) else {
        return false;
    };
    let relevant = gtk::gdk::ModifierType::SHIFT_MASK
        | gtk::gdk::ModifierType::CONTROL_MASK
        | gtk::gdk::ModifierType::ALT_MASK
        | gtk::gdk::ModifierType::SUPER_MASK;
    keyval == configured_key && (modifiers & relevant) == (configured_modifiers & relevant)
}

fn install_key_controller(
    window: &adw::ApplicationWindow,
    wheel: &Rc<RadialWheel>,
    settings: &Rc<RefCell<Settings>>,
    selection: &SelectionModel,
    held_modifiers: &Rc<Cell<gtk::gdk::ModifierType>>,
) {
    let key_ctrl = gtk::EventControllerKey::new();
    let wh = wheel.clone();
    let settings_c = settings.clone();
    let sel = selection.clone();
    let held_c1 = held_modifiers.clone();

    key_ctrl.connect_key_pressed(move |_ctrl, keyval, _code, modifiers| {
        held_c1.set(modifiers);
        if wheel_accelerator_matches(&settings_c.borrow(), keyval, modifiers) {
            if sel.is_empty() {
                return glib::Propagation::Proceed;
            }
            let settings = settings_c.borrow();
            let mode = if settings.sticky_keys_mode {
                WheelMode::Toggle
            } else {
                settings.wheel_mode
            };
            match mode {
                WheelMode::Hold => {
                    if !wh.is_open() {
                        wh.open(WheelMode::Hold);
                        wh.widget().grab_focus();
                    }
                    glib::Propagation::Stop
                }
                WheelMode::Toggle => {
                    if wh.is_open() {
                        wh.close();
                    } else {
                        wh.open(WheelMode::Toggle);
                        wh.widget().grab_focus();
                    }
                    glib::Propagation::Stop
                }
            }
        } else if keyval == gtk::gdk::Key::Escape {
            if wh.is_open() {
                wh.close();
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        } else {
            glib::Propagation::Proceed
        }
    });

    let wh2 = wheel.clone();
    let settings_c2 = settings.clone();
    let held_c2 = held_modifiers.clone();
    key_ctrl.connect_key_released(move |_ctrl, keyval, _code, modifiers| {
        held_c2.set(modifiers);
        if wheel_accelerator_matches(&settings_c2.borrow(), keyval, modifiers) {
            let settings = settings_c2.borrow();
            let mode = if settings.sticky_keys_mode {
                WheelMode::Toggle
            } else {
                settings.wheel_mode
            };
            if mode == WheelMode::Hold && wh2.is_open() {
                wh2.release_hold();
            }
        }
    });

    let held_c3 = held_modifiers.clone();
    key_ctrl.connect_modifiers(move |_ctrl, modifiers| {
        held_c3.set(modifiers);
        glib::Propagation::Proceed
    });

    window.add_controller(key_ctrl);
}

// ── File dialog ────────────────────────────────────────────

fn open_file_dialog(window: &adw::ApplicationWindow, selection: &SelectionModel) {
    let dialog = gtk::FileDialog::builder()
        .title("Choose Files")
        .modal(true)
        .build();

    let sel = selection.clone();
    dialog.open_multiple(Some(window), None::<&gio::Cancellable>, move |result| {
        if let Ok(list_model) = result {
            let mut paths = Vec::new();
            for i in 0..list_model.n_items() {
                if let Some(file) = list_model
                    .item(i)
                    .and_then(|o| o.downcast::<gio::File>().ok())
                    && let Some(p) = file.path()
                {
                    paths.push(p);
                }
            }
            if !paths.is_empty() {
                sel.add_paths(paths);
            }
        }
    });
}

// ── Drag-and-drop ──────────────────────────────────────────

fn modifier_mask(modifier: ModifierKey) -> gtk::gdk::ModifierType {
    match modifier {
        ModifierKey::Shift => gtk::gdk::ModifierType::SHIFT_MASK,
        ModifierKey::Control => gtk::gdk::ModifierType::CONTROL_MASK,
        ModifierKey::Alt => gtk::gdk::ModifierType::ALT_MASK,
    }
}

fn determine_wheel_category_with_settings(
    drop_modifiers: gtk::gdk::ModifierType,
    key_modifiers: gtk::gdk::ModifierType,
    drop_actions: gtk::gdk::DragAction,
    settings: &Settings,
) -> WheelCategory {
    let modifiers = drop_modifiers | key_modifiers;
    let mappings = [
        (
            settings.conversion_modifier,
            settings.conversion_enabled,
            WheelCategory::Conversion,
        ),
        (
            settings.tools_modifier,
            settings.tools_enabled,
            WheelCategory::ProcessingTools,
        ),
        (
            settings.actions_modifier,
            settings.actions_enabled,
            WheelCategory::FileActions,
        ),
    ];
    for (modifier, enabled, category) in mappings {
        if enabled && modifiers.contains(modifier_mask(modifier)) {
            return category;
        }
    }
    if drop_actions.contains(gtk::gdk::DragAction::MOVE) && settings.conversion_enabled {
        WheelCategory::Conversion
    } else if drop_actions.contains(gtk::gdk::DragAction::ASK) && settings.actions_enabled {
        WheelCategory::FileActions
    } else if settings.tools_enabled {
        WheelCategory::ProcessingTools
    } else if settings.conversion_enabled {
        WheelCategory::Conversion
    } else {
        WheelCategory::FileActions
    }
}

#[cfg(test)]
fn determine_wheel_category(
    drop_modifiers: gtk::gdk::ModifierType,
    key_modifiers: gtk::gdk::ModifierType,
    drop_actions: gtk::gdk::DragAction,
) -> WheelCategory {
    determine_wheel_category_with_settings(
        drop_modifiers,
        key_modifiers,
        drop_actions,
        &Settings::default(),
    )
}
pub(crate) fn detect_files_helper(paths: &[PathBuf]) -> Vec<entropy_core::detection::DetectedFile> {
    paths
        .iter()
        .filter_map(|p| entropy_core::detection::detect_file(p).ok())
        .collect()
}

fn settings_output_spec(settings: &Settings, use_new_ext: bool) -> OutputSpec {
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
    let (prefix, suffix) = settings
        .naming_template
        .split_once("{name}")
        .unwrap_or(("", ""));
    OutputSpec {
        location,
        collision,
        naming: OutputNaming {
            prefix: prefix.to_owned(),
            suffix: suffix.to_owned(),
            use_new_extension: use_new_ext,
        },
    }
}
#[allow(deprecated)]
fn translate_point_to_widget(
    window: &adw::ApplicationWindow,
    widget: &gtk::Widget,
    x: f64,
    y: f64,
) -> (f64, f64) {
    window.translate_coordinates(widget, x, y).unwrap_or((x, y))
}
fn submit_direct_request(
    request: JobRequest,
    status: &StatusModel,
    processing: Option<&Rc<ProcessingService>>,
    poll_active: &Rc<Cell<bool>>,
    notifications: &NotificationController,
) {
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
            }
            Err(error) => {
                status.set_fatal(error.to_string());
            }
        }
    } else {
        status.set_fatal(
            "Processing engines are unavailable; reinstall the complete Entropy package",
        );
    }
}

pub(crate) fn wheel_action_requires_dialog(action: &WheelAction) -> bool {
    match action {
        WheelAction::Tool(operation) => !matches!(
            operation,
            OperationId::Compress
                | OperationId::Rotate
                | OperationId::RemoveMetadata
                | OperationId::ExtractAudio
                | OperationId::RemoveAudio
                | OperationId::ExtractArchive
                | OperationId::CreateArchive
                | OperationId::Merge
        ),
        WheelAction::FileAction(FileManagementAction::Rename) => true,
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
    selection: &SelectionModel,
    processing: Option<&Rc<ProcessingService>>,
    poll_active: &Rc<Cell<bool>>,
    notifications: &NotificationController,
    settings: &Rc<RefCell<Settings>>,
) {
    if paths.is_empty() {
        return;
    }

    let detected_storage;
    let detected = match pre_detected {
        Some(d) => d,
        None => {
            detected_storage = detect_files_helper(paths);
            &detected_storage
        }
    };
    selection.set_paths(paths.to_vec());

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
            let out_spec = settings_output_spec(&settings.borrow(), true);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Convert,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!(
                "Converting {} file(s) to {:?}",
                paths.len(),
                format
            ));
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
            let options = if is_media {
                OperationOptions::MediaCompress(MediaCompressOptions {
                    preset: MediaPreset::Balanced,
                    custom: None,
                })
            } else {
                OperationOptions::Compress(CompressOptions {
                    mode: CompressionMode::Lossless,
                })
            };
            let out_spec = settings_output_spec(&settings.borrow(), false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Compress,
                inputs: paths.to_vec(),
                output: out_spec,
                options,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Compressing {} file(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::OrganizePdf) => {
            dispatch_operation(
                OperationId::OrganizePdf,
                detected,
                window,
                status,
                processing,
                poll_active,
                notifications,
            );
        }
        WheelAction::Tool(OperationId::Rotate) => {
            let out_spec = settings_output_spec(&settings.borrow(), false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Rotate,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::Rotate(RotateOptions {
                    angle: RotateAngle::Cw90,
                }),
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Rotating {} file(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::RemoveMetadata) => {
            let out_spec = settings_output_spec(&settings.borrow(), false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::RemoveMetadata,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::RemoveMetadata,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Stripping metadata from {} file(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::ExtractAudio) => {
            let mut out_spec = settings_output_spec(&settings.borrow(), true);
            out_spec.naming.suffix.push_str("_audio");
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractAudio,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::ExtractAudio,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Extracting audio from {} file(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::RemoveAudio) => {
            let mut out_spec = settings_output_spec(&settings.borrow(), false);
            out_spec.naming.suffix.push_str("_muted");
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::RemoveAudio,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::RemoveAudio,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Removing audio from {} file(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::ExtractArchive) => {
            let out_spec = settings_output_spec(&settings.borrow(), false);
            let dest_dir = paths
                .first()
                .and_then(|p| p.parent())
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::ExtractArchive,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::ExtractArchive(ExtractArchiveOptions {
                    destination: dest_dir,
                }),
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Extracting {} archive(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::CreateArchive) => {
            let out_spec = settings_output_spec(&settings.borrow(), false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::CreateArchive,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::CreateArchive(CreateArchiveOptions {
                    format: ArchiveFormat::Zip,
                    compression_level: Some(6),
                }),
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Creating archive for {} item(s)", paths.len()));
        }
        WheelAction::Tool(OperationId::Merge) => {
            let out_spec = settings_output_spec(&settings.borrow(), false);
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Merge,
                inputs: paths.to_vec(),
                output: out_spec,
                options: OperationOptions::Merge,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Merging {} file(s)", paths.len()));
        }
        WheelAction::Tool(op) => {
            dispatch_operation(
                op,
                detected,
                window,
                status,
                processing,
                poll_active,
                notifications,
            );
        }
        WheelAction::FileAction(FileManagementAction::Inspect) => {
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::Inspect,
                inputs: paths.to_vec(),
                output: OutputSpec {
                    location: OutputLocation::SameDirectory,
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::Inspect,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Inspecting {} item(s)", paths.len()));
        }
        WheelAction::FileAction(FileManagementAction::FindDuplicates) => {
            let request = JobRequest {
                id: JobId::new(),
                operation: OperationId::FindDuplicates,
                inputs: paths.to_vec(),
                output: OutputSpec {
                    location: OutputLocation::SameDirectory,
                    collision: CollisionPolicy::Fail,
                    naming: OutputNaming::default(),
                },
                options: OperationOptions::FindDuplicates,
            };
            submit_direct_request(request, status, processing, poll_active, notifications);
            status.set_info(format!("Finding duplicates among {} item(s)", paths.len()));
        }
        WheelAction::FileAction(FileManagementAction::Rename) => {
            dispatch_operation(
                OperationId::Rename,
                detected,
                window,
                status,
                processing,
                poll_active,
                notifications,
            );
        }
        WheelAction::FileAction(action) => {
            execute_file_action(action, paths, status, &settings.borrow());
        }
        WheelAction::More => {}
    }
}
struct FileActionTask {
    action: FileManagementAction,
    paths: Vec<PathBuf>,
    output_directory: String,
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
) {
    if action == FileManagementAction::CopyPath {
        let paths = paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(display) = gtk::gdk::Display::default() {
            display.clipboard().set_text(&paths);
        }
        status.set_info(format!(
            "Copied {} path(s) to clipboard",
            paths.lines().count()
        ));
        return;
    }

    if !matches!(
        action,
        FileManagementAction::Duplicate | FileManagementAction::Copy | FileManagementAction::Move
    ) {
        return;
    }

    let paths = paths.to_vec();
    let output_directory = settings.output_directory.trim().to_owned();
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
        return;
    }

    glib::timeout_add_local(Duration::from_millis(16), move || {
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
}

fn perform_file_action(
    action: FileManagementAction,
    paths: &[PathBuf],
    output_directory: &str,
) -> Result<String, String> {
    if paths.is_empty() {
        return Err("No files were supplied".to_owned());
    }
    for path in paths {
        validate_file_action_source(path)?;
    }

    let output = if output_directory.is_empty() {
        None
    } else {
        let output = PathBuf::from(output_directory);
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
        if index == 0 {
            name.push(" (copy)");
        } else {
            name.push(format!(" (copy {index})"));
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
        let mut input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(source)?;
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
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)
        {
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
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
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

fn rename_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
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

#[allow(clippy::too_many_arguments)]
fn install_dnd(
    window: &adw::ApplicationWindow,
    selection: &SelectionModel,
    wheel: &Rc<RadialWheel>,
    wheel_container: &gtk::Box,
    drop_area: &gtk::Box,
    status: &StatusModel,
    processing: Option<Rc<ProcessingService>>,
    poll_active: &Rc<Cell<bool>>,
    notifications: &NotificationController,
    settings: &Rc<RefCell<Settings>>,
    held_modifiers: &Rc<Cell<gtk::gdk::ModifierType>>,
) {
    let drop_target = gtk::DropTarget::builder()
        .actions(
            gtk::gdk::DragAction::COPY | gtk::gdk::DragAction::MOVE | gtk::gdk::DragAction::ASK,
        )
        .build();
    drop_target.set_types(&[gtk::gdk::FileList::static_type()]);
    drop_target.set_preload(true);

    let active_drag_category = Rc::new(Cell::new(WheelCategory::ProcessingTools));

    // Connect enter
    {
        let window = window.clone();
        let wheel = wheel.clone();
        let wheel_container = wheel_container.clone();
        let drop_area = drop_area.clone();
        let selection = selection.clone();
        let held_modifiers = held_modifiers.clone();
        let active_drag_category = active_drag_category.clone();
        let settings = settings.clone();

        drop_target.connect_enter(move |target, x, y| {
            drop_area.add_css_class("drop-active");
            if crate::tray::triggers_paused() {
                drop_area.remove_css_class("drop-active");
                return gtk::gdk::DragAction::empty();
            }

            let drop_mods = target
                .current_drop()
                .map(|d| d.device().modifier_state())
                .unwrap_or_else(gtk::gdk::ModifierType::empty);
            let key_mods = held_modifiers.get();
            let actions = target
                .current_drop()
                .map(|d| d.actions())
                .unwrap_or_else(gtk::gdk::DragAction::empty);

            let category = determine_wheel_category_with_settings(
                drop_mods,
                key_mods,
                actions,
                &settings.borrow(),
            );
            active_drag_category.set(category);

            let paths = if let Some(val) = target.value() {
                if let Ok(file_list) = val.get::<gtk::gdk::FileList>() {
                    file_list
                        .files()
                        .iter()
                        .filter_map(|f| f.path())
                        .collect::<Vec<_>>()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };

            let detected = if !paths.is_empty() {
                detect_files_helper(&paths)
            } else {
                selection.snapshot().files
            };

            let items = wheel_items_for_category(category, &detected);
            wheel.set_wheel_items(category, items);

            drop_area.set_visible(false);
            wheel_container.set_visible(true);

            if !wheel.is_open() {
                let settings = settings.borrow();
                let mode = if settings.sticky_keys_mode {
                    WheelMode::Toggle
                } else {
                    WheelMode::Hold
                };
                wheel.open(mode);
            }

            let (wx, wy) = translate_point_to_widget(&window, wheel.widget().upcast_ref(), x, y);
            wheel.update_drag_hover(wx, wy);

            gtk::gdk::DragAction::COPY
        });
    }

    // Connect motion
    {
        let window = window.clone();
        let wheel = wheel.clone();
        let selection = selection.clone();
        let held_modifiers = held_modifiers.clone();
        let active_drag_category = active_drag_category.clone();
        let settings = settings.clone();

        drop_target.connect_motion(move |target, x, y| {
            let drop_mods = target
                .current_drop()
                .map(|d| d.device().modifier_state())
                .unwrap_or_else(gtk::gdk::ModifierType::empty);
            let key_mods = held_modifiers.get();
            let actions = target
                .current_drop()
                .map(|d| d.actions())
                .unwrap_or_else(gtk::gdk::DragAction::empty);

            let category = determine_wheel_category_with_settings(
                drop_mods,
                key_mods,
                actions,
                &settings.borrow(),
            );
            if category != active_drag_category.get() {
                active_drag_category.set(category);
                let paths = if let Some(val) = target.value() {
                    if let Ok(file_list) = val.get::<gtk::gdk::FileList>() {
                        file_list
                            .files()
                            .iter()
                            .filter_map(|f| f.path())
                            .collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                let detected = if !paths.is_empty() {
                    detect_files_helper(&paths)
                } else {
                    selection.snapshot().files
                };
                let items = wheel_items_for_category(category, &detected);
                wheel.set_wheel_items(category, items);
            }

            let (wx, wy) = translate_point_to_widget(&window, wheel.widget().upcast_ref(), x, y);
            let hover_idx = wheel.update_drag_hover(wx, wy);
            if hover_idx.is_some() {
                gtk::gdk::DragAction::COPY
            } else {
                gtk::gdk::DragAction::empty()
            }
        });
    }

    // Connect leave
    {
        let wheel = wheel.clone();
        let drop_area = drop_area.clone();
        let wheel_container = wheel_container.clone();
        let selection = selection.clone();

        drop_target.connect_leave(move |_| {
            drop_area.remove_css_class("drop-active");
            wheel.close();
            if selection.is_empty() {
                drop_area.set_visible(true);
                wheel_container.set_visible(false);
            }
        });
    }

    // Connect drop
    {
        let window = window.clone();
        let wheel = wheel.clone();
        let drop_area = drop_area.clone();
        let wheel_container = wheel_container.clone();
        let selection = selection.clone();
        let status = status.clone();
        let processing = processing.clone();
        let poll_active = poll_active.clone();
        let notifications = notifications.clone();
        let settings = settings.clone();

        drop_target.connect_drop(move |_, value, x, y| {
            drop_area.remove_css_class("drop-active");

            let (wx, wy) = translate_point_to_widget(&window, wheel.widget().upcast_ref(), x, y);
            let action = wheel.get_action_at(wx, wy);

            // Close the wheel on drop
            wheel.close();

            let Some(chosen_action) = action else {
                // Drop was outside valid wedge (or in dead zone) -> cancelled
                if selection.is_empty() {
                    drop_area.set_visible(true);
                    wheel_container.set_visible(false);
                }
                return false;
            };

            let paths: Vec<PathBuf> = if let Ok(file_list) = value.get::<gtk::gdk::FileList>() {
                file_list.files().iter().filter_map(|f| f.path()).collect()
            } else {
                Vec::new()
            };

            if paths.is_empty() {
                if selection.is_empty() {
                    drop_area.set_visible(true);
                    wheel_container.set_visible(false);
                }
                return false;
            }

            // Execute the selected action immediately!
            execute_wheel_action(
                chosen_action,
                &paths,
                None,
                Some(&window),
                &status,
                &selection,
                processing.as_ref(),
                &poll_active,
                &notifications,
                &settings,
            );

            true
        });
    }

    window.add_controller(drop_target);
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
    let style_manager = adw::StyleManager::default();
    match settings.theme {
        ThemeMode::Light => style_manager.set_color_scheme(adw::ColorScheme::ForceLight),
        ThemeMode::Dark => style_manager.set_color_scheme(adw::ColorScheme::ForceDark),
        ThemeMode::System => style_manager.set_color_scheme(adw::ColorScheme::Default),
    }

    thread_local! {
        static DYNAMIC_PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    }

    DYNAMIC_PROVIDER.with(|cell| {
        let mut opt = cell.borrow_mut();
        match settings.theme {
            ThemeMode::Light | ThemeMode::Dark => {
                let accent_hex = format!(
                    "#{:02x}{:02x}{:02x}",
                    settings.accent_color.r, settings.accent_color.g, settings.accent_color.b
                );
                let text_hex = format!(
                    "#{:02x}{:02x}{:02x}",
                    settings.text_color.r, settings.text_color.g, settings.text_color.b
                );
                let css = format!(
                    "@define-color accent_color {accent_hex};\n\
                     @define-color accent_bg_color {accent_hex};\n\
                     @define-color window_fg_color {text_hex};\n"
                );
                let provider = opt.get_or_insert_with(gtk::CssProvider::new);
                provider.load_from_string(&css);

                if let Some(display) = gtk::gdk::Display::default() {
                    gtk::style_context_add_provider_for_display(
                        &display,
                        provider,
                        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
                    );
                }
            }
            ThemeMode::System => {
                if let Some(provider) = opt.as_ref() {
                    provider.load_from_string("");
                }
            }
        }
    });
    if let Some(gtk_settings) = gtk::Settings::default() {
        gtk_settings.set_gtk_enable_animations(settings.animations_enabled);
    }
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
    fn test_determine_wheel_category_modifiers() {
        // Shift modifier
        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::SHIFT_MASK,
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::DragAction::empty()
            ),
            WheelCategory::Conversion
        );

        // Control modifier
        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::CONTROL_MASK,
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::DragAction::empty()
            ),
            WheelCategory::ProcessingTools
        );

        // Alt modifier
        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::ALT_MASK,
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::DragAction::empty()
            ),
            WheelCategory::FileActions
        );

        // Key controller modifier takes precedence if device modifier empty
        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::ModifierType::SHIFT_MASK,
                gtk::gdk::DragAction::empty()
            ),
            WheelCategory::Conversion
        );

        // DND action fallbacks
        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::DragAction::MOVE
            ),
            WheelCategory::Conversion
        );

        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::DragAction::ASK
            ),
            WheelCategory::FileActions
        );

        // Default when no modifier
        assert_eq!(
            determine_wheel_category(
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::ModifierType::empty(),
                gtk::gdk::DragAction::COPY
            ),
            WheelCategory::ProcessingTools
        );
    }

    #[test]
    fn test_settings_output_spec_conversion() {
        let s = Settings {
            output_directory: String::new(),
            collision_policy: entropy_core::config::CollisionPolicy::Rename,
            ..Default::default()
        };

        let spec = settings_output_spec(&s, true);
        assert_eq!(spec.location, OutputLocation::SameDirectory);
        assert_eq!(
            spec.collision,
            entropy_core::jobs::CollisionPolicy::AutoRename
        );
        assert!(spec.naming.use_new_extension);

        let s2 = Settings {
            output_directory: "/tmp/entropy-out".to_string(),
            naming_template: "processed-{name}-final".to_string(),
            collision_policy: entropy_core::config::CollisionPolicy::Skip,
            ..Default::default()
        };
        let spec2 = settings_output_spec(&s2, false);
        assert_eq!(
            spec2.location,
            OutputLocation::Directory(PathBuf::from("/tmp/entropy-out"))
        );
        assert_eq!(spec2.collision, entropy_core::jobs::CollisionPolicy::Skip);
        assert_eq!(spec2.naming.prefix, "processed-");
        assert_eq!(spec2.naming.suffix, "-final");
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

        let dup = dir.path().join("document (copy).txt");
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
            &output_dir.display().to_string(),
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
