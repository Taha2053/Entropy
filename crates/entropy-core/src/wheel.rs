// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure radial wheel geometry shared by every frontend.
//!
//! The wheel's pointer hit-testing is identical in the GTK and web frontends,
//! so it lives here: no toolkit, no allocation, deterministic.

use std::f64::consts::TAU;

/// Wheel outer ring radius as a fraction of widget diameter.
pub const RING_DIAMETER_RATIO: f64 = 0.74;
/// Center dead-zone radius as a fraction of the outer radius. Large enough
/// for the hub to show the selected short label inside the cancel zone.
pub const DEAD_ZONE_FRACTION: f64 = 0.38;
/// Ten 36° wedges remain readable at the minimum supported size.
pub const MAX_WEDGES: usize = 10;

/// Result of polar hit-testing a point against the wheel geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitZone {
    /// Inside the center dead zone – cancels the selection.
    Center,
    /// Inside wedge at the given zero-based index.
    Wedge(usize),
    /// Outside the wheel entirely.
    Outside,
}

/// Pure, deterministic hit-test against wheel geometry.
///
/// `point` is relative to the wheel centre (positive-x right,
/// positive-y down in screen coordinates). `outer_radius` and
/// `inner_radius` define the ring boundaries. `wedge_count` is the
/// number of displayed wedges (1..=MAX_WEDGES).
///
/// Wedges are laid out starting from −π/2 (top of screen), proceeding
/// clockwise. Each wedge spans `TAU / wedge_count` radians.
pub fn hit_test(
    point: (f64, f64),
    outer_radius: f64,
    inner_radius: f64,
    wedge_count: usize,
) -> HitZone {
    if wedge_count == 0
        || wedge_count > MAX_WEDGES
        || !point.0.is_finite()
        || !point.1.is_finite()
        || !outer_radius.is_finite()
        || !inner_radius.is_finite()
        || outer_radius <= 0.0
        || inner_radius < 0.0
        || inner_radius >= outer_radius
    {
        return HitZone::Outside;
    }
    let (x, y) = point;
    let dist_sq = x * x + y * y;

    // Inner boundary: centre dead zone (inclusive).
    if dist_sq <= inner_radius * inner_radius {
        return HitZone::Center;
    }
    // Outer boundary: outside (exclusive on the boundary → inside).
    if dist_sq > outer_radius * outer_radius {
        return HitZone::Outside;
    }

    // Direct polar angle clockwise from 12 o'clock (top = -y).
    // `x.atan2(-y)` gives 0 at top, π/2 at right (+x), π at bottom (+y),
    // and -π/2 at left (-x), increasing clockwise.
    let mut angle = x.atan2(-y);
    if angle < 0.0 {
        angle += TAU;
    }
    if angle >= TAU || angle <= 0.0 {
        angle = 0.0;
    }
    let wedge_angle = TAU / wedge_count as f64;
    let mut val = angle / wedge_angle;
    // Snap to nearest integer if within floating-point error of a boundary
    // to preserve deterministic clockwise boundary assignment.
    let nearest = val.round();
    if (val - nearest).abs() < 1e-9 {
        val = nearest;
    }
    let idx = (val as usize) % wedge_count;
    HitZone::Wedge(idx)
}

/// Outer radius in logical pixels for a widget diameter.
pub fn outer_radius_for(diameter: f64) -> f64 {
    (diameter * RING_DIAMETER_RATIO) / 2.0
}

/// Dead-zone radius in logical pixels for an outer radius.
pub fn dead_zone_for(outer_radius: f64) -> f64 {
    outer_radius * DEAD_ZONE_FRACTION
}

/// Format a byte count for the wheel hub (e.g. "310 KB", "1.4 MB").
pub fn format_file_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", (bytes as f64) / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", (bytes as f64) / (1024.0 * 1024.0 * 1024.0))
    }
}
