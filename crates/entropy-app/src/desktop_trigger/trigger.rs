// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small event contract shared by desktop gesture triggers.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::desktop_trigger::state_machine::{ModifierSnapshot, Point};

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

/// Revocable, single-use authorization for a GTK drop dispatch.
#[derive(Debug, Clone)]
pub struct DropPermit {
    live: Arc<AtomicBool>,
    deadline: Instant,
}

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

/// Platform-neutral events consumed by the daemon coordinator.
#[derive(Debug, Clone)]
pub enum TriggerEvent {
    /// A destination has been mapped under the pointer for an active gesture.
    Started { anchor: Point },
    /// The trigger obtained and validated the current selection.
    SelectionAvailable { paths: Vec<PathBuf> },
    /// Root-coordinate pointer position supplied by the active transaction.
    PointerMoved { root_point: Point },
    /// Modifier state sampled while, and only while, a gesture is active.
    ModifiersChanged { modifiers: ModifierSnapshot },
    /// GTK must test the current padded wheel, not an approximate native radius.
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

/// Minimal plug-in point for gesture sources.
///
/// Implementations own their platform resources and publish bounded events. Calling
/// `cancel` must synchronously request fail-safe cleanup; dropping an implementation
/// must perform the same cleanup.
pub trait Trigger {
    fn try_recv_event(&self) -> Option<TriggerEvent>;
    fn cancel(&self);
}

/// Convert a root-coordinate pointer into wheel-local coordinates for an overlay
/// centered on `anchor` with a custom top padding offset.
pub fn wheel_local_point_with_offset(
    anchor: Point,
    point: Point,
    wheel_size: u32,
    top_offset: f64,
) -> (f64, f64) {
    let half = f64::from(wheel_size) / 2.0;
    (
        half + f64::from(point.x) - f64::from(anchor.x),
        half + top_offset + f64::from(point.y) - f64::from(anchor.y),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
    fn padded_coordinates_preserve_cancel_center_and_large_root_coordinates() {
        let anchor = Point::new(i32::MIN, i32::MAX);
        assert_eq!(
            wheel_local_point_with_offset(anchor, anchor, 360, 62.0),
            (180.0, 242.0)
        );
        assert_eq!(
            wheel_local_point_with_offset(anchor, Point::new(i32::MAX, i32::MIN), 360, 0.0),
            (4_294_967_475.0, -4_294_967_115.0)
        );
    }

    #[test]
    fn wheel_local_point_preserves_center_and_direction() {
        let anchor = Point::new(500, 300);
        assert_eq!(
            wheel_local_point_with_offset(anchor, anchor, 360, 0.0),
            (180.0, 180.0)
        );
        assert_eq!(
            wheel_local_point_with_offset(anchor, Point::new(500, 180), 360, 0.0),
            (180.0, 60.0)
        );
        assert_eq!(
            wheel_local_point_with_offset(anchor, Point::new(700, 300), 360, 0.0),
            (380.0, 180.0)
        );
    }
}
