// SPDX-License-Identifier: AGPL-3.0-or-later
//! GTK adapter for the toolkit-free desktop trigger daemon.
//!
//! Trigger detection, selection resolution, and state transitions live in
//! `entropy-desktop`. This module only pumps the daemon's message channel on
//! the GLib main loop and forwards each command to [`OverlaySession`].

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use entropy_core::config::Settings;
use gtk::glib;
#[cfg(unix)]
use gtk::prelude::*;

use crate::overlay::OverlaySession;

#[cfg(unix)]
pub use entropy_desktop::desktop_trigger::daemon::DaemonUiResponse;
pub use entropy_desktop::desktop_trigger::daemon::{DaemonUiMessage, TriggerDaemonHandle};

/// Start the native desktop trigger daemon.
///
/// Global triggers run only in an X11 session. On Wayland (reported by the tray)
/// or an unidentifiable session they stay disabled and this returns None.
pub fn start_trigger_daemon(
    overlay_session: std::rc::Rc<OverlaySession>,
    settings: std::rc::Rc<RefCell<Settings>>,
) -> Option<TriggerDaemonHandle> {
    let initial_settings = settings.borrow().clone();
    #[cfg(unix)]
    let xdnd_target_size = initial_settings
        .wheel_size
        .saturating_mul(display_scale_factor());

    let (handle, receiver) = entropy_desktop::desktop_trigger::daemon::start_trigger_daemon(
        initial_settings,
        #[cfg(unix)]
        xdnd_target_size,
        Arc::new(crate::tray::triggers_paused),
    )?;
    install_pump(overlay_session, receiver);
    Some(handle)
}

#[cfg(unix)]
/// Integer GDK surface scale (`GDK_SCALE`); X11 applies one scale to all monitors.
fn display_scale_factor() -> u32 {
    gtk::gdk::Display::default()
        .and_then(|display| display.monitors().item(0))
        .and_then(|monitor| monitor.downcast::<gtk::gdk::Monitor>().ok())
        .map_or(1, |monitor| monitor.scale_factor().max(1) as u32)
}

/// Forward every daemon command to the overlay on the GLib main loop.
fn install_pump(overlay: std::rc::Rc<OverlaySession>, receiver: Receiver<DaemonUiMessage>) {
    let rx = RefCell::new(receiver);
    glib::timeout_add_local(Duration::from_millis(16), move || {
        loop {
            let message = match rx.borrow_mut().try_recv() {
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
                    overlay.set_drag_paths(paths, detected);
                }
                DaemonUiMessage::UpdatePointer { root_x, root_y } => {
                    overlay.update_root_pointer(root_x, root_y);
                }
                DaemonUiMessage::ChangeCategory { category } => overlay.switch_category(category),
                DaemonUiMessage::ReleaseModifier { root_x, root_y } => {
                    let _ = overlay.release(root_x, root_y);
                }
                DaemonUiMessage::CancelOverlay => overlay.cancel(),
                #[cfg(unix)]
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
                #[cfg(unix)]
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
                #[cfg(windows)]
                DaemonUiMessage::CancelPendingDrag => overlay.cancel_pending_drag(),
            }
        }
        glib::ControlFlow::Continue
    });
}
