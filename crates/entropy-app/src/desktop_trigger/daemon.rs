// SPDX-License-Identifier: AGPL-3.0-or-later
//! Background desktop trigger daemon.
//!
//! Coordinates non-intrusive X11 pointer/modifier polling, Dolphin AT-SPI selection resolution,
//! XDND drag-and-drop targeting, and non-focus-stealing overlay presentation.
//! Runs exclusively without root, without /dev/input, and without keystroke logging.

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
use gtk::prelude::*;

use crate::desktop_trigger::atspi::DolphinResolver;
use crate::desktop_trigger::state_machine::{
    CategoryPolicy, HoldStateMachine, ModifierBindings, PollInput, State, StateMachineConfig,
    TriggerCommand,
};
use crate::desktop_trigger::trigger::{DropPermit, Trigger, TriggerEvent};
use crate::desktop_trigger::x11::{DesktopSessionType, X11Client, detect_session_type};
use crate::desktop_trigger::xdnd::{XdndConfig, XdndController};
use crate::overlay::OverlaySession;

/// Replies never block either the GTK main loop or the desktop coordinator.
#[derive(Debug, Clone, Copy)]
pub enum DaemonUiResponse {
    ActionReady { request_id: u64, ready: bool },
    DropAccepted { transaction_id: u64, success: bool },
}
/// Messages sent from the background desktop trigger thread to the GTK main loop.
#[derive(Debug, Clone)]
pub enum DaemonUiMessage {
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
    CheckDropAction {
        root_x: i32,
        root_y: i32,
        request_id: u64,
        response_tx: Sender<DaemonUiResponse>,
    },
    CancelOverlay,
    DroppedPaths {
        paths: Vec<PathBuf>,
        root_x: i32,
        root_y: i32,
        transaction_id: u64,
        permit: DropPermit,
        response_tx: Sender<DaemonUiResponse>,
    },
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
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for TriggerDaemonHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the native desktop trigger daemon.
///
/// Global triggers run only in an X11 session. On Wayland (reported by the tray)
/// or an unidentifiable session they stay disabled and this returns None.
/// On X11, spawns a lightweight background thread (~16 ms polling when Dolphin is focused)
/// that forwards UI commands to `OverlaySession` via a GLib channel.
pub fn start_trigger_daemon(
    overlay_session: Rc<OverlaySession>,
    settings: Rc<RefCell<Settings>>,
) -> Option<TriggerDaemonHandle> {
    if detect_session_type() != DesktopSessionType::X11 {
        return None;
    }

    let (sender, receiver) = mpsc::channel();
    let rx = Rc::new(RefCell::new(receiver));
    let overlay = overlay_session.clone();

    glib::timeout_add_local(Duration::from_millis(16), move || {
        loop {
            let msg = match rx.borrow_mut().try_recv() {
                Ok(msg) => msg,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    overlay.cancel();
                    return glib::ControlFlow::Break;
                }
            };
            match msg {
                DaemonUiMessage::ShowOverlay {
                    root_x,
                    root_y,
                    category,
                    paths,
                    detected,
                } => {
                    overlay.show_at(root_x, root_y, category, &paths, &detected);
                }
                DaemonUiMessage::BeginDrag {
                    root_x,
                    root_y,
                    category,
                } => {
                    overlay.begin_drag_at(root_x, root_y, category);
                }
                DaemonUiMessage::SetDragPaths { paths, detected } => {
                    overlay.set_drag_paths(paths, detected);
                }
                DaemonUiMessage::UpdatePointer { root_x, root_y } => {
                    overlay.update_root_pointer(root_x, root_y);
                }
                DaemonUiMessage::ChangeCategory { category } => {
                    overlay.switch_category(category);
                }
                DaemonUiMessage::ReleaseModifier { root_x, root_y } => {
                    let _ = overlay.release(root_x, root_y);
                }
                DaemonUiMessage::CancelOverlay => {
                    overlay.cancel();
                }
                DaemonUiMessage::CheckDropAction {
                    root_x,
                    root_y,
                    request_id,
                    response_tx,
                } => {
                    overlay.update_root_pointer(root_x, root_y);
                    let _ = response_tx.send(DaemonUiResponse::ActionReady {
                        request_id,
                        ready: overlay.drag_action_ready(),
                    });
                }
                DaemonUiMessage::DroppedPaths {
                    paths,
                    root_x,
                    root_y,
                    transaction_id,
                    permit,
                    response_tx,
                } => {
                    let success = permit.try_claim() && overlay.drop_paths(root_x, root_y, paths);
                    let _ = response_tx.send(DaemonUiResponse::DropAccepted {
                        transaction_id,
                        success,
                    });
                }
            }
        }
        glib::ControlFlow::Continue
    });
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let initial_settings = settings.borrow().clone();
    // The raw XDND target lives in physical root pixels; match the GTK wheel's
    // scaled diameter so the whole visible disc accepts drops.
    let target_size = initial_settings
        .wheel_size
        .saturating_mul(display_scale_factor());

    let thread = thread::Builder::new()
        .name("entropy-desktop-trigger".to_string())
        .spawn(move || {
            run_daemon_loop(sender, stop_clone, initial_settings, target_size);
        })
        .ok()?;

    Some(TriggerDaemonHandle {
        stop_flag,
        thread: Some(thread),
    })
}

/// Integer GDK surface scale (`GDK_SCALE`); X11 applies one scale to all monitors.
fn display_scale_factor() -> u32 {
    gtk::gdk::Display::default()
        .and_then(|display| display.monitors().item(0))
        .and_then(|monitor| monitor.downcast::<gtk::gdk::Monitor>().ok())
        .map_or(1, |monitor| monitor.scale_factor().max(1) as u32)
}

fn build_modifier_bindings(settings: &Settings) -> ModifierBindings {
    let map_mod = |modifier: ModifierKey, category: WheelCategory| match modifier {
        ModifierKey::Shift => Some(category),
        ModifierKey::Control => Some(category),
        ModifierKey::Alt => Some(category),
    };

    let mut shift_cat = None;
    let mut ctrl_cat = None;
    let mut alt_cat = None;

    for (mod_key, cat) in [
        (settings.conversion_modifier, WheelCategory::Conversion),
        (settings.tools_modifier, WheelCategory::ProcessingTools),
        (settings.actions_modifier, WheelCategory::FileActions),
    ] {
        match mod_key {
            ModifierKey::Shift => shift_cat = map_mod(mod_key, cat),
            ModifierKey::Control => ctrl_cat = map_mod(mod_key, cat),
            ModifierKey::Alt => alt_cat = map_mod(mod_key, cat),
        }
    }

    let bindings = ModifierBindings::new(shift_cat, ctrl_cat, alt_cat);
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
fn run_daemon_loop(
    ui_sender: Sender<DaemonUiMessage>,
    stop_flag: Arc<AtomicBool>,
    settings: Settings,
    xdnd_target_size: u32,
) {
    let client = match X11Client::connect() {
        Ok(c) => c,
        Err(_) => return,
    };

    let resolver = DolphinResolver::connect().ok();

    let xdnd_controller = if settings.drag_trigger_enabled {
        match XdndController::spawn(XdndConfig::new(
            xdnd_target_size,
            settings.drag_distance_threshold_px,
            Duration::from_millis(u64::from(settings.drag_hover_delay_ms)),
        )) {
            Ok(controller) => Some(controller),
            Err(error) => {
                eprintln!("[drag] trigger unavailable: {error}");
                None
            }
        }
    } else {
        None
    };

    let policy = CategoryPolicy {
        conversion_enabled: settings.conversion_enabled,
        processing_tools_enabled: settings.tools_enabled,
        file_actions_enabled: settings.actions_enabled,
    };

    let config = StateMachineConfig {
        hold_threshold: Duration::from_millis(settings.hold_delay_ms as u64),
        modifier_bindings: build_modifier_bindings(&settings),
    };

    let mut sm = HoldStateMachine::new(config, policy);
    let start_instant = Instant::now();
    let mut was_shown = false;
    let mut drag_active = false;
    let mut previous_pause = None;
    let (response_tx, response_rx) = mpsc::channel();
    let mut pending_drop_id = None;

    while !stop_flag.load(Ordering::Relaxed) {
        let now = start_instant.elapsed();
        let paused = crate::tray::triggers_paused();
        if previous_pause != Some(paused) {
            if let Some(xdnd) = xdnd_controller.as_ref() {
                xdnd.set_enabled(!paused);
            }
            previous_pause = Some(paused);
        }

        // A global pause disables every trigger, including owner-change detection.
        if paused {
            if was_shown || drag_active {
                let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                was_shown = false;
                drag_active = false;
                pending_drop_id = None;
            }
            sm.reset_to_idle();
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        if let Some(xdnd) = xdnd_controller.as_ref() {
            while let Ok(response) = response_rx.try_recv() {
                match response {
                    DaemonUiResponse::ActionReady { request_id, ready } => {
                        xdnd.set_action_ready(request_id, ready);
                    }
                    DaemonUiResponse::DropAccepted {
                        transaction_id,
                        success,
                    } => {
                        xdnd.acknowledge_drop(transaction_id, success);
                        if pending_drop_id == Some(transaction_id) {
                            pending_drop_id = None;
                            drag_active = false;
                        }
                    }
                }
            }
            while let Some(event) = xdnd.try_recv_event() {
                match event {
                    TriggerEvent::Started { anchor, .. } => {
                        pending_drop_id = None;
                        if was_shown {
                            let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                        }
                        sm.reset_to_idle();
                        was_shown = false;
                        if let Some(category) = first_enabled_category(&policy) {
                            drag_active = true;
                            eprintln!("[drag] category={category:?}");
                            let _ = ui_sender.send(DaemonUiMessage::BeginDrag {
                                root_x: anchor.x,
                                root_y: anchor.y,
                                category,
                            });
                        } else {
                            xdnd.cancel();
                        }
                    }
                    TriggerEvent::SelectionAvailable { paths } => {
                        if drag_active {
                            let detected = crate::app::detect_files_helper(&paths);
                            let _ =
                                ui_sender.send(DaemonUiMessage::SetDragPaths { paths, detected });
                        }
                    }
                    TriggerEvent::PointerMoved { root_point } => {
                        if drag_active {
                            let _ = ui_sender.send(DaemonUiMessage::UpdatePointer {
                                root_x: root_point.x,
                                root_y: root_point.y,
                            });
                        }
                    }
                    TriggerEvent::ModifiersChanged { modifiers } => {
                        if drag_active
                            && let Some(category) =
                                modifiers.resolve_category(&config.modifier_bindings)
                            && policy.is_enabled(category)
                        {
                            eprintln!("[drag] category={category:?}");
                            let _ = ui_sender.send(DaemonUiMessage::ChangeCategory { category });
                        }
                    }
                    TriggerEvent::CheckDropAction {
                        request_id,
                        root_point,
                    } => {
                        if drag_active {
                            if ui_sender
                                .send(DaemonUiMessage::CheckDropAction {
                                    root_x: root_point.x,
                                    root_y: root_point.y,
                                    request_id,
                                    response_tx: response_tx.clone(),
                                })
                                .is_err()
                            {
                                xdnd.cancel();
                            }
                        } else {
                            xdnd.set_action_ready(request_id, false);
                        }
                    }
                    TriggerEvent::Commit {
                        paths,
                        root_point,
                        transaction_id,
                        permit,
                    } => {
                        if drag_active {
                            pending_drop_id = Some(transaction_id);
                            let sent = ui_sender.send(DaemonUiMessage::DroppedPaths {
                                paths,
                                root_x: root_point.x,
                                root_y: root_point.y,
                                transaction_id,
                                permit: permit.clone(),
                                response_tx: response_tx.clone(),
                            });
                            if sent.is_err() {
                                // No UI can accept the drop: finish it as rejected now.
                                permit.revoke();
                                xdnd.acknowledge_drop(transaction_id, false);
                                pending_drop_id = None;
                                drag_active = false;
                            }
                        } else {
                            permit.revoke();
                            xdnd.acknowledge_drop(transaction_id, false);
                        }
                    }
                    TriggerEvent::Cancelled => {
                        if drag_active {
                            let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                        }
                        drag_active = false;
                        pending_drop_id = None;
                    }
                    TriggerEvent::Failed { message } => {
                        eprintln!("[drag] trigger failed: {message}");
                        if drag_active {
                            let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                        }
                        drag_active = false;
                        pending_drop_id = None;
                    }
                }
            }
        }

        // Selection-hold is a distinct fallback. Never resolve Dolphin state
        // while an XDND transaction owns the overlay.
        if drag_active {
            thread::sleep(Duration::from_millis(16));
            continue;
        }

        if !settings.select_hold_enabled {
            if was_shown {
                let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                was_shown = false;
            }
            sm.reset_to_idle();
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        // Active window inspection: run select-hold resolution ONLY when Dolphin is active
        let active_info = client.query_active_window().ok();
        let is_dolphin = active_info.as_ref().is_some_and(|info| info.is_dolphin);

        if !is_dolphin {
            if was_shown {
                let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                was_shown = false;
            }
            sm.reset_to_idle();
            thread::sleep(Duration::from_millis(25));
            continue;
        }

        // Sample X11 state
        let snapshot = match client.poll_snapshot() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[daemon] poll_snapshot error: {e}");
                thread::sleep(Duration::from_millis(16));
                continue;
            }
        };

        let poll_input = PollInput {
            is_file_manager_active: is_dolphin,
            pointer: snapshot.point(),
            modifiers: snapshot.modifier_snapshot(),
            buttons_and_keys: snapshot.button_cancel_snapshot(),
        };

        let cmd = sm.poll(poll_input, now);

        if let Some(command) = cmd {
            match command {
                TriggerCommand::RequestResolution {
                    generation,
                    pointer,
                } => {
                    let active_pid = active_info.as_ref().and_then(|info| info.pid);
                    let mut resolved_paths = if let Some(res) = resolver.as_ref() {
                        match res.resolve(pointer, active_pid) {
                            Ok(Some(sel)) => sel.paths,
                            Ok(None) => Vec::new(),
                            Err(error) => {
                                eprintln!("[daemon] selection resolution failed: {error}");
                                Vec::new()
                            }
                        }
                    } else {
                        eprintln!("[daemon] resolver is None");
                        Vec::new()
                    };

                    // Resolution crosses an untrusted IPC boundary. Accept its
                    // result only while the original gesture and Dolphin process
                    // are still current.
                    let gesture_is_current = client
                        .poll_snapshot()
                        .is_ok_and(|fresh| fresh.modifiers == snapshot.modifiers)
                        && client
                            .query_active_window()
                            .is_ok_and(|fresh| fresh.is_dolphin && fresh.pid == active_pid);
                    if !gesture_is_current {
                        resolved_paths.clear();
                    }

                    let show_cmd = sm.handle_resolution(generation, resolved_paths);
                    if let Some(TriggerCommand::Show {
                        category,
                        anchor,
                        paths,
                    }) = show_cmd
                    {
                        was_shown = true;
                        let detected = crate::app::detect_files_helper(&paths);
                        let _ = ui_sender.send(DaemonUiMessage::ShowOverlay {
                            root_x: anchor.x,
                            root_y: anchor.y,
                            category,
                            paths,
                            detected,
                        });
                    }
                }
                TriggerCommand::Show {
                    category,
                    anchor,
                    paths,
                } => {
                    was_shown = true;
                    let detected = crate::app::detect_files_helper(&paths);
                    let _ = ui_sender.send(DaemonUiMessage::ShowOverlay {
                        root_x: anchor.x,
                        root_y: anchor.y,
                        category,
                        paths,
                        detected,
                    });
                }
                TriggerCommand::ChangeCategory { category } => {
                    let _ = ui_sender.send(DaemonUiMessage::ChangeCategory { category });
                }
                TriggerCommand::Dismiss { .. } => {
                    if was_shown {
                        let _ = ui_sender.send(DaemonUiMessage::CancelOverlay);
                        was_shown = false;
                    }
                }
                TriggerCommand::Execute { release_point, .. } => {
                    let _ = ui_sender.send(DaemonUiMessage::ReleaseModifier {
                        root_x: release_point.x,
                        root_y: release_point.y,
                    });
                    was_shown = false;
                }
            }
        }

        // When overlay is Shown, continually stream root pointer position for live wedge highlighting
        if matches!(sm.state(), State::Shown { .. }) {
            let _ = ui_sender.send(DaemonUiMessage::UpdatePointer {
                root_x: snapshot.root_x as i32,
                root_y: snapshot.root_y as i32,
            });
        }

        thread::sleep(Duration::from_millis(16));
    }

    if let Some(mut xdnd) = xdnd_controller {
        xdnd.shutdown();
    }
}
