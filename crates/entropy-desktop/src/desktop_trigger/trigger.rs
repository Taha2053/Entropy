// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small event contract shared by desktop gesture triggers.

#[cfg(unix)]
use std::path::PathBuf;
#[cfg(any(unix, test))]
use std::sync::Arc;
#[cfg(any(unix, test))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(unix, test))]
use std::time::Instant;
use std::{sync::mpsc::Sender, time::Duration};

use super::daemon::DaemonUiMessage;
#[cfg(unix)]
use super::state_machine::ModifierSnapshot;
use super::state_machine::{HoldStateMachine, Point, PollInput, TriggerCommand};

/// Keep sampling through a pause so clicks, shortcuts and short holds stay
/// silent. The detector issues just one resolution request per uninterrupted
/// hold; while paused we consume it without querying the user's selection.
pub(super) fn poll_hold(
    sm: &mut HoldStateMachine,
    input: PollInput,
    now: Duration,
    paused: bool,
    ui: &Sender<DaemonUiMessage>,
) -> Option<TriggerCommand> {
    let command = sm.poll(input, now)?;
    if !paused {
        return Some(command);
    }
    if matches!(command, TriggerCommand::RequestResolution { .. }) {
        let _ = ui.send(DaemonUiMessage::PausedGesture);
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DragDecision {
    Wait,
    NotifyPaused,
    Start,
}

/// Both native drag adapters must cross the same distance and dwell gates
/// before reporting a pause, and neither may acquire a drop while paused.
pub(super) fn drag_decision(
    origin: Point,
    pointer: Point,
    threshold_px: u32,
    elapsed: Duration,
    delay: Duration,
    paused: bool,
) -> DragDecision {
    let dx = i64::from(pointer.x) - i64::from(origin.x);
    let dy = i64::from(pointer.y) - i64::from(origin.y);
    let threshold = i64::from(threshold_px);
    if elapsed < delay || dx * dx + dy * dy < threshold * threshold {
        DragDecision::Wait
    } else if paused {
        DragDecision::NotifyPaused
    } else {
        DragDecision::Start
    }
}

#[cfg(unix)]
/// Why an active trigger ended without committing an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    LeftTarget,
    Escape,
    Requested,
    SourceCancelled,
    ButtonReleased,
    Rejected,
    DaemonError,
    Shutdown,
}

#[cfg(any(unix, test))]
/// Revocable, single-use authorization for a frontend drop dispatch.
#[derive(Debug, Clone)]
pub struct DropPermit {
    live: Arc<AtomicBool>,
    deadline: Instant,
}

#[cfg(any(unix, test))]
impl DropPermit {
    pub fn new(deadline: Instant) -> Self {
        Self {
            live: Arc::new(AtomicBool::new(true)),
            deadline,
        }
    }

    pub fn try_claim(&self) -> bool {
        Instant::now() < self.deadline
            && self
                .live
                .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }

    pub fn revoke(&self) {
        self.live.store(false, Ordering::Release);
    }
}

#[cfg(unix)]
/// Platform-neutral events consumed by the daemon coordinator.
#[derive(Debug, Clone)]
pub enum TriggerEvent {
    /// A qualifying drag was observed without mapping a destination.
    PausedGesture,
    /// A destination has been mapped under the pointer for an active gesture.
    Started { anchor: Point },
    /// The trigger obtained and validated the current selection.
    SelectionAvailable { paths: Vec<PathBuf> },
    /// Root-coordinate pointer position supplied by the active transaction.
    PointerMoved { root_point: Point },
    /// Modifier state sampled while, and only while, a gesture is active.
    ModifiersChanged { modifiers: ModifierSnapshot },
    /// The frontend must test the current padded wheel, not an approximate native radius.
    CheckDropAction { request_id: u64, root_point: Point },
    /// The source dropped validated paths at a root-coordinate point.
    Commit {
        paths: Vec<PathBuf>,
        root_point: Point,
        transaction_id: u64,
        permit: DropPermit,
    },
    /// The gesture ended without an action.
    Cancelled,
    /// The trigger failed and has already cleaned up its visible surface.
    Failed { message: String },
}

#[cfg(unix)]
/// Minimal plug-in point for gesture sources.
///
/// Implementations own their platform resources and publish bounded events. Calling
/// `cancel` must synchronously request fail-safe cleanup; dropping an implementation
/// must perform the same cleanup.
pub trait Trigger {
    fn try_recv_event(&self) -> Option<TriggerEvent>;
    fn cancel(&self);
}

/// Physical geometry `(x, y, width, height)` placing an overlay window of
/// `logical_size` so the logical point `center` inside it lands on the physical
/// root `anchor`. `scale` includes fractional WebView surface DPI.
pub fn overlay_physical_geometry(
    anchor: Point,
    logical_size: (i32, i32),
    center: (f64, f64),
    scale: f64,
) -> (i32, i32, u32, u32) {
    let s = scale.max(1.0);
    (
        anchor.x.saturating_sub((center.0 * s).round() as i32),
        anchor.y.saturating_sub((center.1 * s).round() as i32),
        (f64::from(logical_size.0.max(1)) * s).round() as i32 as u32,
        (f64::from(logical_size.1.max(1)) * s).round() as i32 as u32,
    )
}

/// Convert a physical root pointer into logical widget-local coordinates given the
/// window's actual physical root origin and the widget's logical offset inside it.
pub fn root_to_widget_local(
    point: Point,
    window_origin: Point,
    scale: f64,
    widget_offset: (f64, f64),
) -> (f64, f64) {
    let s = scale.max(1.0);
    (
        (f64::from(point.x) - f64::from(window_origin.x)) / s - widget_offset.0,
        (f64::from(point.y) - f64::from(window_origin.y)) / s - widget_offset.1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_trigger::state_machine::{
        ButtonCancelSnapshot, CategoryPolicy, ModifierSnapshot, StateMachineConfig,
    };

    #[test]
    fn paused_hold_notifies_once_at_threshold_without_resolving_selection() {
        let config = StateMachineConfig::default();
        let mut sm = HoldStateMachine::new(config, CategoryPolicy::default());
        let (ui, notices) = std::sync::mpsc::channel();
        let mut input = PollInput {
            is_file_manager_active: true,
            pointer: Point::default(),
            modifiers: ModifierSnapshot {
                shift: true,
                ..ModifierSnapshot::NONE
            },
            buttons_and_keys: ButtonCancelSnapshot::CLEAN,
        };
        let delay = config.hold_threshold;
        let mut tick = |input, now| assert!(poll_hold(&mut sm, input, now, true, &ui).is_none());
        tick(input, Duration::ZERO);
        tick(input, delay - Duration::from_millis(1));
        input.buttons_and_keys.any_pointer_button = true;
        tick(input, delay);
        input.buttons_and_keys.any_pointer_button = false;
        tick(input, delay * 2);
        tick(
            PollInput {
                modifiers: ModifierSnapshot::NONE,
                ..input
            },
            delay * 3,
        );
        tick(input, delay * 4);
        assert!(notices.try_recv().is_err());
        tick(input, delay * 5);
        assert!(matches!(
            notices.try_recv(),
            Ok(DaemonUiMessage::PausedGesture)
        ));
        tick(input, delay * 6);
        assert!(notices.try_recv().is_err());
    }

    #[test]
    fn paused_drag_waits_for_distance_and_dwell_instead_of_starting() {
        let origin = Point::new(100, 100);
        let delay = Duration::from_millis(200);
        let decide = |x, y, elapsed, paused| {
            drag_decision(origin, Point::new(x, y), 8, elapsed, delay, paused)
        };
        assert_eq!(decide(100, 100, delay, true), DragDecision::Wait);
        assert_eq!(decide(105, 105, delay, true), DragDecision::Wait);
        assert_eq!(decide(108, 100, Duration::ZERO, true), DragDecision::Wait);
        assert_eq!(decide(108, 100, delay, true), DragDecision::NotifyPaused);
        assert_eq!(decide(94, 94, delay, true), DragDecision::NotifyPaused);
        assert_eq!(decide(100, 92, delay, false), DragDecision::Start);
    }

    #[test]
    fn drop_dispatch_is_single_use_revocable_and_deadline_bound() {
        let permit = DropPermit::new(Instant::now() + Duration::from_secs(1));
        let ui_copy = permit.clone();
        assert!(ui_copy.try_claim());
        assert!(!permit.try_claim());
        let cancelled = DropPermit::new(Instant::now() + Duration::from_secs(1));
        let queued_ui_copy = cancelled.clone();
        cancelled.revoke();
        assert!(!queued_ui_copy.try_claim());
        assert!(!DropPermit::new(Instant::now()).try_claim());
    }

    #[test]
    fn root_mapping_preserves_direction_and_extreme_root_coordinates() {
        let origin = Point::new(i32::MIN, i32::MAX);
        assert_eq!(
            root_to_widget_local(Point::new(i32::MAX, i32::MIN), origin, 1.0, (0.0, 0.0)),
            (4_294_967_295.0, -4_294_967_295.0)
        );
        let (x, y, _, _) = overlay_physical_geometry(
            Point::new(i32::MIN, i32::MIN),
            (320, 420),
            (160.0, 222.0),
            2.0,
        );
        assert_eq!((x, y), (i32::MIN, i32::MIN));
    }

    #[test]
    fn scaled_overlay_places_wheel_center_under_physical_anchor() {
        let anchor = Point::new(1000, 800);
        // 320 logical wheel, 62 px top padding, GDK_SCALE=2.
        let center = (160.0, 62.0 + 160.0);
        let (x, y, w, h) = overlay_physical_geometry(anchor, (320, 420), center, 2.0);
        assert_eq!((x, y, w, h), (680, 356, 640, 840));
        let origin = Point::new(x, y);
        assert_eq!(
            root_to_widget_local(anchor, origin, 2.0, (0.0, 0.0)),
            center
        );
        // 100 physical px right is 50 logical px at scale 2.
        assert_eq!(
            root_to_widget_local(Point::new(1100, 800), origin, 2.0, (0.0, 0.0)),
            (210.0, 222.0)
        );
        // Moving up at scale 1 moves up the same logical amount.
        let (x, y, _, _) = overlay_physical_geometry(anchor, (320, 420), center, 1.0);
        assert_eq!(
            root_to_widget_local(Point::new(1000, 680), Point::new(x, y), 1.0, (0.0, 0.0)),
            (160.0, 102.0)
        );
    }

    #[test]
    fn local_mapping_follows_actual_window_origin_and_widget_offset() {
        // WM shifted the window 30,40 physical px from requested; widget sits 8,4
        // logical px inside the window (CSS/container offset) at scale 2.
        let actual_origin = Point::new(710, 396);
        let local = root_to_widget_local(Point::new(1000, 800), actual_origin, 2.0, (8.0, 4.0));
        assert_eq!(local, (137.0, 198.0));
        // Scale values below 1 are treated as 1 instead of dividing by zero.
        assert_eq!(
            root_to_widget_local(Point::new(10, 10), Point::new(0, 0), 0.0, (0.0, 0.0)),
            (10.0, 10.0)
        );
    }
}
