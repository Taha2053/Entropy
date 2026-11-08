// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small event contract shared by desktop gesture triggers.

use std::path::PathBuf;
use std::time::Duration;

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

/// Platform-neutral events consumed by the daemon coordinator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerEvent {
    /// A destination has been mapped under the pointer for an active gesture.
    Started {
        anchor: Point,
        owner_to_map: Duration,
        threshold_to_map: Duration,
    },
    /// The trigger obtained and validated the current selection.
    SelectionAvailable { paths: Vec<PathBuf> },
    /// Root-coordinate pointer position supplied by the active transaction.
    PointerMoved { root_point: Point },
    /// Modifier state sampled while, and only while, a gesture is active.
    ModifiersChanged { modifiers: ModifierSnapshot },
    /// The source dropped validated paths at a root-coordinate point.
    Commit {
        paths: Vec<PathBuf>,
        root_point: Point,
    },
    /// The gesture ended without an action.
    Cancelled { reason: CancelReason },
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
/// centered on `anchor`.
pub fn wheel_local_point(anchor: Point, point: Point, wheel_size: u32) -> (f64, f64) {
    let half = f64::from(wheel_size) / 2.0;
    (
        half + f64::from(point.x - anchor.x),
        half + f64::from(point.y - anchor.y),
    )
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
        half + f64::from(point.x - anchor.x),
        half + top_offset + f64::from(point.y - anchor.y),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_local_point_preserves_center_and_direction() {
        let anchor = Point::new(500, 300);
        assert_eq!(wheel_local_point(anchor, anchor, 360), (180.0, 180.0));
        assert_eq!(
            wheel_local_point(anchor, Point::new(500, 180), 360),
            (180.0, 60.0)
        );
        assert_eq!(
            wheel_local_point(anchor, Point::new(700, 300), 360),
            (380.0, 180.0)
        );
    }
}
