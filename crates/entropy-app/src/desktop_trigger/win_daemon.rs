// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background desktop trigger daemon for Windows.
//!
//! A 16 ms poll loop samples the cursor, the Shift/Ctrl/Alt state and the mouse
//! buttons with `GetAsyncKeyState` / `GetCursorPos`. There are no keyboard or mouse
//! hooks and no key logging: the bound modifiers are always read, while the
//! cancel keys (C, Tab, Escape) are read only when a modifier is held in File
//! Explorer, and Escape additionally while a drag wheel is armed.
//!
//! Selection resolution and the drag press probe run on a dedicated COM thread
//! (see `win_explorer.rs`); the daemon waits with a deadline and shows nothing
//! on failure. Overlay commands reach the GTK main loop through a channel.

#[path = "win_explorer.rs"]
mod explorer;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use entropy_core::capabilities::WheelCategory;
use entropy_core::config::{ModifierKey, Settings};
use gtk::glib;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_C, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_MENU,
    VK_RBUTTON, VK_SHIFT, VK_TAB, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_SWAPBUTTON};

use crate::desktop_trigger::state_machine::{
    ButtonCancelSnapshot, CategoryPolicy, HoldStateMachine, ModifierBindings, ModifierSnapshot,
    Point, PollInput, State, StateMachineConfig, TriggerCommand,
};
use crate::overlay::OverlaySession;
use explorer::{ExplorerWorker, PressOutcome, PressProbe, ShellSurface};

/// Selection resolution budget for the hold trigger.
const RESOLVE_TIMEOUT: Duration = Duration::from_millis(150);
/// Total budget for confirming a press on a selected item and reading the selection.
const PRESS_PROBE_TIMEOUT: Duration = Duration::from_millis(600);
/// Explorer updates the selection on mouse-down; ask UI Automation once more after this.
const PRESS_PROBE_RETRY: Duration = Duration::from_millis(80);
/// The OLE drop is delivered to GTK on release; only cancel a leftover wheel after this.
const RELEASE_GRACE: Duration = Duration::from_millis(250);
const MIN_DRAG_THRESHOLD_PX: u32 = 4;
const MAX_DRAG_THRESHOLD_PX: u32 = 64;

/// Messages sent from the background trigger thread to the GTK main loop.
#[derive(Debug, Clone)]
enum DaemonUiMessage {
    ShowOverlay {
        root_x: i32,
        root_y: i32,
        category: WheelCategory,
        paths: Vec<PathBuf>,
        detected: Vec<entropy_core::detection::DetectedFile>,
    },
    BeginDrag {
        root_x: i32,
        root_y: i32,
        category: WheelCategory,
    },
    SetDragPaths {
        paths: Vec<PathBuf>,
        detected: Vec<entropy_core::detection::DetectedFile>,
    },
    UpdatePointer {
        root_x: i32,
        root_y: i32,
    },
    ChangeCategory {
        category: WheelCategory,
    },
    ReleaseModifier {
        root_x: i32,
        root_y: i32,
    },
    CancelOverlay,
    /// Hide a drag wheel that never received its drop; no-op after a drop.
    CancelPendingDrag,
}

/// Handle to the running desktop trigger daemon background thread.
pub struct TriggerDaemonHandle {
    stop_flag: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TriggerDaemonHandle {
    /// Stop the background daemon and join its thread.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for TriggerDaemonHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the desktop trigger daemon.
///
/// Returns None when both the selection-hold and the drag trigger are disabled,
/// or when the COM worker for File Explorer could not be started.
pub fn start_trigger_daemon(
    overlay_session: Rc<OverlaySession>,
    settings: Rc<RefCell<Settings>>,
) -> Option<TriggerDaemonHandle> {
    let initial_settings = settings.borrow().clone();
    if !initial_settings.select_hold_enabled && !initial_settings.drag_trigger_enabled {
        return None;
    }
    let worker = match ExplorerWorker::spawn() {
        Some(worker) => worker,
        None => {
            eprintln!("[daemon] File Explorer integration unavailable (COM init failed)");
            return None;
        }
    };

    let (sender, receiver) = mpsc::channel();
    let receiver = Rc::new(RefCell::new(receiver));
    let overlay = overlay_session.clone();

    glib::timeout_add_local(Duration::from_millis(16), move || {
        loop {
            let message = match receiver.borrow_mut().try_recv() {
                Ok(message) => message,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    overlay.cancel();
                    return glib::ControlFlow::Break;
                }
            };
            match message {
                DaemonUiMessage::ShowOverlay {
                    root_x,
                    root_y,
                    category,
                    paths,
                    detected,
                } => overlay.show_at(root_x, root_y, category, &paths, &detected),
                DaemonUiMessage::BeginDrag {
                    root_x,
                    root_y,
                    category,
                } => overlay.begin_drag_at(root_x, root_y, category),
                DaemonUiMessage::SetDragPaths { paths, detected } => {
                    overlay.set_drag_paths(paths, detected)
                }
                DaemonUiMessage::UpdatePointer { root_x, root_y } => {
                    overlay.update_root_pointer(root_x, root_y)
                }
                DaemonUiMessage::ChangeCategory { category } => overlay.switch_category(category),
                DaemonUiMessage::ReleaseModifier { root_x, root_y } => {
                    let _ = overlay.release(root_x, root_y);
                }
                DaemonUiMessage::CancelOverlay => overlay.cancel(),
                DaemonUiMessage::CancelPendingDrag => overlay.cancel_pending_drag(),
            }
        }
        glib::ControlFlow::Continue
    });

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let thread = thread::Builder::new()
        .name("entropy-desktop-trigger".to_string())
        .spawn(move || run_daemon_loop(sender, stop_clone, initial_settings, worker))
        .ok()?;

    Some(TriggerDaemonHandle {
        stop_flag,
        thread: Some(thread),
    })
}

fn build_modifier_bindings(settings: &Settings) -> ModifierBindings {
    let mut shift = None;
    let mut ctrl = None;
    let mut alt = None;
    for (modifier, category) in [
        (settings.conversion_modifier, WheelCategory::Conversion),
        (settings.tools_modifier, WheelCategory::ProcessingTools),
        (settings.actions_modifier, WheelCategory::FileActions),
    ] {
        match modifier {
            ModifierKey::Shift => shift = Some(category),
            ModifierKey::Control => ctrl = Some(category),
            ModifierKey::Alt => alt = Some(category),
        }
    }
    let bindings = ModifierBindings::new(shift, ctrl, alt);
    if bindings.is_valid() {
        bindings
    } else {
        ModifierBindings::DEFAULT
    }
}

fn first_enabled_category(policy: &CategoryPolicy) -> Option<WheelCategory> {
    [
        WheelCategory::Conversion,
        WheelCategory::ProcessingTools,
        WheelCategory::FileActions,
    ]
    .into_iter()
    .find(|category| policy.is_enabled(*category))
}

fn key_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: GetAsyncKeyState only reads the asynchronous key state table.
    let state = unsafe { GetAsyncKeyState(i32::from(key.0)) };
    (state as u16) & 0x8000 != 0
}

fn sample_modifiers() -> ModifierSnapshot {
    ModifierSnapshot {
        shift: key_down(VK_SHIFT),
        ctrl: key_down(VK_CONTROL),
        alt: key_down(VK_MENU),
    }
}

fn any_pointer_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(key_down)
}

/// The button that starts a file drag: left, or right when the buttons are swapped.
/// `GetAsyncKeyState` reports physical buttons.
fn primary_button_down() -> bool {
    // SAFETY: no preconditions.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    key_down(if swapped { VK_RBUTTON } else { VK_LBUTTON })
}

fn cursor_position() -> Option<Point> {
    let mut point = POINT::default();
    // SAFETY: `point` is a valid out pointer for the duration of the call.
    unsafe { GetCursorPos(&mut point) }.ok()?;
    Some(Point::new(point.x, point.y))
}

/// True once the pointer has moved at least `threshold_px` from `origin`.
fn threshold_crossed(origin: Point, current: Point, threshold_px: u32) -> bool {
    let dx = i64::from(current.x) - i64::from(origin.x);
    let dy = i64::from(current.y) - i64::from(origin.y);
    let threshold = i64::from(threshold_px);
    dx * dx + dy * dy >= threshold * threshold
}

enum DragPhase {
    Idle,
    /// Button held for a gesture that must not start a drag; wait for release.
    Ignored,
    /// Button went down on an Explorer/desktop window; confirming a selected item.
    Pressed {
        origin: Point,
        since: Duration,
        window: isize,
        surface: ShellSurface,
        probe: Option<PressProbe>,
        attempts: u8,
        retry_at: Option<Duration>,
        paths: Option<Vec<PathBuf>>,
    },
    /// Wheel armed; the payload arrives as an OLE drop on the overlay window.
    Active {
        category: WheelCategory,
    },
    /// Button released; waiting for the drop before cleaning up.
    Releasing {
        since: Duration,
    },
}

/// What a drag tick changed for the caller.
#[derive(Clone, Copy, Default)]
struct DragTick {
    /// A drag wheel was armed this tick; the hold trigger must stand down.
    began: bool,
    /// A drag owns the overlay; the hold trigger must not run.
    engaged: bool,
}

struct DragTracker {
    phase: DragPhase,
    previous_primary: bool,
    threshold_px: u32,
    hover_delay: Duration,
    bindings: ModifierBindings,
    policy: CategoryPolicy,
}

impl DragTracker {
    fn reset(&mut self, ui: &Sender<DaemonUiMessage>) {
        if matches!(
            self.phase,
            DragPhase::Active { .. } | DragPhase::Releasing { .. }
        ) {
            let _ = ui.send(DaemonUiMessage::CancelOverlay);
        }
        self.phase = DragPhase::Idle;
        self.previous_primary = false;
    }

    fn tick(
        &mut self,
        now: Duration,
        pointer: Point,
        primary_down: bool,
        worker: &ExplorerWorker,
        ui: &Sender<DaemonUiMessage>,
    ) -> DragTick {
        let edge = primary_down && !self.previous_primary;
        self.previous_primary = primary_down;
        let mut tick = DragTick::default();

        match &mut self.phase {
            DragPhase::Idle => {
                if edge {
                    self.phase = begin_press(worker, pointer, now);
                } else if primary_down {
                    self.phase = DragPhase::Ignored;
                }
            }
            DragPhase::Ignored => {
                if !primary_down {
                    self.phase = DragPhase::Idle;
                }
            }
            DragPhase::Pressed {
                origin,
                since,
                window,
                surface,
                probe,
                attempts,
                retry_at,
                paths,
            } => {
                if !primary_down {
                    self.phase = DragPhase::Idle;
                    return tick;
                }
                if paths.is_none() {
                    if now.saturating_sub(*since) > PRESS_PROBE_TIMEOUT {
                        self.phase = DragPhase::Ignored;
                        return tick;
                    }
                    match probe.as_ref().map(PressProbe::poll) {
                        Some(Some(PressOutcome::Selection(selected))) => {
                            *probe = None;
                            *paths = Some(selected);
                        }
                        Some(Some(PressOutcome::NotSelectedItem)) if *attempts < 2 => {
                            *probe = None;
                            *retry_at = Some(now + PRESS_PROBE_RETRY);
                        }
                        Some(Some(_)) => {
                            self.phase = DragPhase::Ignored;
                            return tick;
                        }
                        Some(None) => {}
                        None => {
                            if retry_at.is_some_and(|at| now >= at) {
                                *retry_at = None;
                                *attempts += 1;
                                *probe = worker.begin_press_probe(
                                    *window,
                                    *surface,
                                    (origin.x, origin.y),
                                    PRESS_PROBE_TIMEOUT,
                                );
                                if probe.is_none() {
                                    self.phase = DragPhase::Ignored;
                                    return tick;
                                }
                            }
                        }
                    }
                }
                let ready = paths.is_some()
                    && threshold_crossed(*origin, pointer, self.threshold_px)
                    && now.saturating_sub(*since) >= self.hover_delay;
                if !ready {
                    return tick;
                }
                let modifiers = sample_modifiers();
                let category = modifiers
                    .resolve_category(&self.bindings)
                    .filter(|category| self.policy.is_enabled(*category))
                    .or_else(|| first_enabled_category(&self.policy));
                let (Some(category), Some(selected)) = (category, paths.take()) else {
                    self.phase = DragPhase::Ignored;
                    return tick;
                };
                let detected = crate::app::detect_files_helper(&selected);
                let _ = ui.send(DaemonUiMessage::BeginDrag {
                    root_x: pointer.x,
                    root_y: pointer.y,
                    category,
                });
                let _ = ui.send(DaemonUiMessage::SetDragPaths {
                    paths: selected,
                    detected,
                });
                self.phase = DragPhase::Active { category };
                tick.began = true;
                tick.engaged = true;
            }
            DragPhase::Active { category } => {
                tick.engaged = true;
                if !primary_down {
                    self.phase = DragPhase::Releasing { since: now };
                    return tick;
                }
                // Escape is read only while the drag wheel is armed.
                if key_down(VK_ESCAPE) {
                    let _ = ui.send(DaemonUiMessage::CancelOverlay);
                    self.phase = DragPhase::Ignored;
                    tick.engaged = false;
                    return tick;
                }
                if let Some(next) = sample_modifiers()
                    .resolve_category(&self.bindings)
                    .filter(|next| self.policy.is_enabled(*next))
                    && next != *category
                {
                    *category = next;
                    let _ = ui.send(DaemonUiMessage::ChangeCategory { category: next });
                }
                let _ = ui.send(DaemonUiMessage::UpdatePointer {
                    root_x: pointer.x,
                    root_y: pointer.y,
                });
            }
            DragPhase::Releasing { since } => {
                tick.engaged = true;
                if primary_down || now.saturating_sub(*since) >= RELEASE_GRACE {
                    let _ = ui.send(DaemonUiMessage::CancelPendingDrag);
                    self.phase = DragPhase::Idle;
                    tick.engaged = false;
                }
            }
        }
        tick
    }
}

/// Start tracking a new press: only on Explorer / desktop windows.
fn begin_press(worker: &ExplorerWorker, pointer: Point, now: Duration) -> DragPhase {
    let Some((window, surface)) = explorer::surface_at_point(pointer.x, pointer.y) else {
        return DragPhase::Ignored;
    };
    match worker.begin_press_probe(window, surface, (pointer.x, pointer.y), PRESS_PROBE_TIMEOUT) {
        Some(probe) => DragPhase::Pressed {
            origin: pointer,
            since: now,
            window,
            surface,
            probe: Some(probe),
            attempts: 1,
            retry_at: None,
            paths: None,
        },
        None => DragPhase::Ignored,
    }
}

fn run_daemon_loop(
    ui: Sender<DaemonUiMessage>,
    stop_flag: Arc<AtomicBool>,
    settings: Settings,
    worker: ExplorerWorker,
) {
    let policy = CategoryPolicy {
        conversion_enabled: settings.conversion_enabled,
        processing_tools_enabled: settings.tools_enabled,
        file_actions_enabled: settings.actions_enabled,
    };
    let bindings = build_modifier_bindings(&settings);
    let config = StateMachineConfig {
        hold_threshold: Duration::from_millis(u64::from(settings.hold_delay_ms)),
        modifier_bindings: bindings,
    };
    let mut sm = HoldStateMachine::new(config, policy);
    let mut drag = DragTracker {
        phase: DragPhase::Idle,
        previous_primary: false,
        threshold_px: settings
            .drag_distance_threshold_px
            .clamp(MIN_DRAG_THRESHOLD_PX, MAX_DRAG_THRESHOLD_PX),
        hover_delay: Duration::from_millis(u64::from(settings.drag_hover_delay_ms)),
        bindings,
        policy,
    };
    let start = Instant::now();
    let mut was_shown = false;

    while !stop_flag.load(Ordering::Relaxed) {
        let now = start.elapsed();

        // A global pause disables every trigger.
        if crate::tray::triggers_paused() {
            if was_shown {
                let _ = ui.send(DaemonUiMessage::CancelOverlay);
                was_shown = false;
            }
            drag.reset(&ui);
            sm.reset_to_idle();
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        let Some(pointer) = cursor_position() else {
            thread::sleep(Duration::from_millis(16));
            continue;
        };

        if settings.drag_trigger_enabled {
            let tick = drag.tick(now, pointer, primary_button_down(), &worker, &ui);
            if tick.began {
                if was_shown {
                    let _ = ui.send(DaemonUiMessage::CancelOverlay);
                    was_shown = false;
                }
                sm.reset_to_idle();
            }
            // A drag owns the overlay; never resolve a hold selection meanwhile.
            if tick.engaged {
                thread::sleep(Duration::from_millis(16));
                continue;
            }
        }

        if !settings.select_hold_enabled {
            if was_shown {
                let _ = ui.send(DaemonUiMessage::CancelOverlay);
                was_shown = false;
            }
            sm.reset_to_idle();
            thread::sleep(Duration::from_millis(16));
            continue;
        }

        // Arm only while File Explorer or the desktop is the foreground window.
        let Some((foreground, surface)) = explorer::foreground_surface() else {
            if was_shown {
                let _ = ui.send(DaemonUiMessage::CancelOverlay);
                was_shown = false;
            }
            sm.reset_to_idle();
            thread::sleep(Duration::from_millis(25));
            continue;
        };

        let modifiers = sample_modifiers();
        // Cancel keys are read only while a modifier is held.
        let (key_c, key_tab, key_escape) = if modifiers.count() > 0 {
            (key_down(VK_C), key_down(VK_TAB), key_down(VK_ESCAPE))
        } else {
            (false, false, false)
        };
        let input = PollInput {
            is_file_manager_active: true,
            pointer,
            modifiers,
            buttons_and_keys: ButtonCancelSnapshot {
                any_pointer_button: any_pointer_button_down(),
                key_c,
                key_tab,
                key_escape,
            },
        };

        if let Some(command) = sm.poll(input, now) {
            match command {
                TriggerCommand::RequestResolution { generation, .. } => {
                    let mut resolved = worker
                        .resolve_selection(foreground, surface, RESOLVE_TIMEOUT)
                        .unwrap_or_default();
                    // Resolution is only valid while the original gesture is still current.
                    let gesture_is_current = sample_modifiers() == modifiers
                        && explorer::foreground_surface()
                            .is_some_and(|(current, _)| current == foreground);
                    if !gesture_is_current {
                        resolved.clear();
                    }
                    if let Some(TriggerCommand::Show {
                        category,
                        anchor,
                        paths,
                    }) = sm.handle_resolution(generation, resolved)
                    {
                        was_shown = true;
                        send_show(&ui, category, anchor, paths);
                    }
                }
                TriggerCommand::Show {
                    category,
                    anchor,
                    paths,
                } => {
                    was_shown = true;
                    send_show(&ui, category, anchor, paths);
                }
                TriggerCommand::ChangeCategory { category } => {
                    let _ = ui.send(DaemonUiMessage::ChangeCategory { category });
                }
                TriggerCommand::Dismiss { .. } => {
                    if was_shown {
                        let _ = ui.send(DaemonUiMessage::CancelOverlay);
                        was_shown = false;
                    }
                }
                TriggerCommand::Execute { release_point, .. } => {
                    let _ = ui.send(DaemonUiMessage::ReleaseModifier {
                        root_x: release_point.x,
                        root_y: release_point.y,
                    });
                    was_shown = false;
                }
            }
        }

        // Stream the pointer while shown for live wedge highlighting.
        if matches!(sm.state(), State::Shown { .. }) {
            let _ = ui.send(DaemonUiMessage::UpdatePointer {
                root_x: pointer.x,
                root_y: pointer.y,
            });
        }

        thread::sleep(Duration::from_millis(16));
    }

    // Never leave a wheel behind when the daemon stops.
    if was_shown {
        let _ = ui.send(DaemonUiMessage::CancelOverlay);
    }
    drag.reset(&ui);
}

fn send_show(
    ui: &Sender<DaemonUiMessage>,
    category: WheelCategory,
    anchor: Point,
    paths: Vec<PathBuf>,
) {
    let detected = crate::app::detect_files_helper(&paths);
    let _ = ui.send(DaemonUiMessage::ShowOverlay {
        root_x: anchor.x,
        root_y: anchor.y,
        category,
        paths,
        detected,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_threshold_is_euclidean_and_inclusive() {
        let origin = Point::new(100, 100);
        assert!(!threshold_crossed(origin, Point::new(100, 100), 8));
        assert!(!threshold_crossed(origin, Point::new(105, 105), 8));
        assert!(threshold_crossed(origin, Point::new(108, 100), 8));
        assert!(threshold_crossed(origin, Point::new(94, 94), 8));
        assert!(threshold_crossed(origin, Point::new(100, 92), 8));
    }

    #[test]
    fn modifier_bindings_follow_settings_and_fail_closed() {
        let mut settings = Settings::default();
        settings.conversion_modifier = ModifierKey::Control;
        settings.tools_modifier = ModifierKey::Shift;
        settings.actions_modifier = ModifierKey::Alt;
        let bindings = build_modifier_bindings(&settings);
        assert_eq!(bindings.ctrl, Some(WheelCategory::Conversion));
        assert_eq!(bindings.shift, Some(WheelCategory::ProcessingTools));
        assert_eq!(bindings.alt, Some(WheelCategory::FileActions));

        // Two categories on one key: the later one owns it; the other key stays unbound.
        settings.tools_modifier = ModifierKey::Control;
        let bindings = build_modifier_bindings(&settings);
        assert_eq!(bindings.ctrl, Some(WheelCategory::ProcessingTools));
        assert_eq!(bindings.shift, None);
    }
}
