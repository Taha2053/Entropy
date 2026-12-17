// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared application state and the processing event bridge.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use entropy_core::config::{ConfigStore, Settings};
use entropy_desktop::ProcessingService;
use tauri::{AppHandle, Emitter, Manager};

const PAUSE_NOTICE_INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
struct PauseNotices {
    last: Mutex<Option<Instant>>,
}

impl PauseNotices {
    fn due(&self, now: Instant) -> bool {
        let mut last = self.last.lock().expect("pause notice lock");
        if last.is_some_and(|at| now.saturating_duration_since(at) < PAUSE_NOTICE_INTERVAL) {
            return false;
        }
        *last = Some(now);
        true
    }
}

/// Application-wide state shared by commands and the trigger daemon.
pub struct AppState {
    /// Authoritative settings file (`~/.config/entropy/settings.toml`).
    pub config: ConfigStore,
    /// Live settings, saved atomically through [`Self::config`].
    pub settings: Mutex<Settings>,
    /// Private-engine processing service; `None` until the bundle verifies.
    pub processing: Mutex<Option<Arc<ProcessingService>>>,
    /// Why the engine bundle is unavailable, if it is.
    pub engine_error: Mutex<Option<String>>,
    /// Radial wheel session (items, pointer, placement).
    pub wheel: Mutex<super::wheel::WheelState>,
    /// Cooperative pause read by the trigger daemon thread.
    triggers_paused: AtomicBool,
    pause_notices: PauseNotices,
    /// Running trigger daemon, if any.
    pub trigger: Mutex<Option<entropy_desktop::desktop_trigger::daemon::TriggerDaemonHandle>>,
    /// Nonblocking single-flight guard for deferred main WebView creation.
    pub main_opening: AtomicBool,
    /// No settings file existed at launch: this is the first run for this user.
    pub first_run: bool,
}

impl AppState {
    pub fn load() -> (Self, Option<String>) {
        let config = ConfigStore::default_location();
        let first_run = matches!(config.path().try_exists(), Ok(false));
        let (mut settings, notice) = match config.load() {
            Ok(loaded) => (
                loaded.settings,
                loaded.recovery.map(|recovery| recovery.to_string()),
            ),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        // A fresh install launches at login, so the tray and wheel work with
        // no setup; later runs mirror the OS entry the user may have changed.
        settings.autostart_enabled = first_run || entropy_desktop::platform::autostart_is_enabled();
        let paused = settings.triggers_paused;
        let state = Self {
            config,
            settings: Mutex::new(settings),
            processing: Mutex::new(None),
            engine_error: Mutex::new(None),
            wheel: Mutex::new(super::wheel::WheelState::default()),
            triggers_paused: AtomicBool::new(paused),
            pause_notices: PauseNotices::default(),
            trigger: Mutex::new(None),
            main_opening: AtomicBool::new(false),
            first_run,
        };
        (state, notice)
    }

    pub fn settings(&self) -> Settings {
        self.settings.lock().expect("settings lock").clone()
    }

    pub fn is_paused(&self) -> bool {
        self.triggers_paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, app: &AppHandle, paused: bool) {
        if self.triggers_paused.swap(paused, Ordering::Relaxed) == paused {
            return;
        }
        if let Err(error) = crate::update_tray(app, paused) {
            eprintln!("Entropy tray update failed: {error}");
        }
        let _ = app.emit("triggers:paused", paused);
    }

    /// Called only after a native gesture has passed its activation threshold.
    /// The limit survives daemon restarts and is shared by holds and drags.
    pub fn blocks_gesture(&self, app: &AppHandle) -> bool {
        if !self.is_paused() {
            return false;
        }
        if self.pause_notices.due(Instant::now())
            && let Err(error) =
                crate::notifications::show(app, "Entropy is paused", "Resume from the tray")
        {
            eprintln!("Entropy pause notification error: {error}");
        }
        true
    }
}

#[test]
fn pause_notices_are_limited_from_the_last_delivery_not_the_last_attempt() {
    let notices = PauseNotices::default();
    let first = Instant::now();
    assert!(notices.due(first));
    assert!(!notices.due(first));
    assert!(!notices.due(first + PAUSE_NOTICE_INTERVAL - Duration::from_millis(1)));
    assert!(notices.due(first + PAUSE_NOTICE_INTERVAL));
    assert!(!notices.due(first + PAUSE_NOTICE_INTERVAL + Duration::from_secs(1)));
}

/// Open the private engine bundle and start forwarding job events to the UI.
///
/// The bundle is verified off the UI thread; until it succeeds the UI reports
/// that processing is unavailable rather than falling back to anything else.
pub fn start_processing(app: AppHandle) {
    thread::Builder::new()
        .name("entropy-tauri-engines".to_string())
        .spawn(move || {
            let root = match entropy_desktop::engine::install_root() {
                Ok(root) => root,
                Err(error) => {
                    set_engine_error(&app, error);
                    return;
                }
            };
            let settings = {
                let state = app.state::<AppState>();
                state.settings()
            };
            let service = match ProcessingService::new(
                &root,
                settings.concurrency.clamp(1, 64) as usize,
                settings.history_limit.clamp(1, 100_000) as usize,
            ) {
                Ok(service) => Arc::new(service),
                Err(error) => {
                    set_engine_error(&app, error.to_string());
                    return;
                }
            };
            {
                let state = app.state::<AppState>();
                *state.processing.lock().expect("processing lock") = Some(Arc::clone(&service));
            }
            if settings.history_enabled {
                let _ = service.request_history();
            }
            forward_events(app, service);
        })
        .ok();
}

fn set_engine_error(app: &AppHandle, message: String) {
    eprintln!("Entropy engine error: {message:?}");
    {
        let state = app.state::<AppState>();
        *state.engine_error.lock().expect("engine error lock") = Some(message.clone());
    }
    let _ = app.emit("engine:error", message);
}

/// Forward processing events; only engine initialization uses bounded polling.
fn forward_events(app: AppHandle, service: Arc<ProcessingService>) {
    let mut announced_ready = false;
    loop {
        let received = match service.try_recv() {
            Err(entropy_desktop::processing::TryRecvError::Empty)
                if !service.is_initializing() && service.is_running() =>
            {
                if !announced_ready {
                    let _ = app.emit("engine:ready", true);
                    announced_ready = true;
                }
                service
                    .blocking_recv()
                    .ok_or(entropy_desktop::processing::TryRecvError::Disconnected)
            }
            received => received,
        };
        match received {
            Ok(event) => {
                if let entropy_desktop::processing::Event::Fatal(message) = &event {
                    set_engine_error(&app, message.clone());
                    let _ = app.emit("processing:event", &event);
                    return;
                }
                if let entropy_desktop::processing::Event::Finished(result) = &event
                    && result.status == entropy_core::jobs::JobStatus::Failed
                {
                    eprintln!("Entropy job {:?} failed: {:?}", result.id, result.errors);
                }
                if let entropy_desktop::processing::Event::Finished(result) = &event {
                    let enabled = app
                        .state::<AppState>()
                        .settings
                        .lock()
                        .expect("settings lock")
                        .notifications_enabled;
                    if enabled && let Err(error) = crate::notifications::notify_result(&app, result)
                    {
                        crate::actions::status_error(&app, &error);
                    }
                }
                crate::history::publish(&app, event);
            }
            Err(entropy_desktop::processing::TryRecvError::Disconnected) => {
                if service.is_running() {
                    set_engine_error(
                        &app,
                        "Processing worker stopped before completing its jobs".into(),
                    );
                }
                return;
            }
            Err(entropy_desktop::processing::TryRecvError::Empty) => {
                // Engine verification has no readiness event.
                // Once ready, blocking_recv eliminates idle wakes.
                thread::sleep(Duration::from_millis(30));
            }
        }
    }
}
