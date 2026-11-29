// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure placement geometry for the floating shelf.
//!
//! All values are physical screen pixels. Areas are `(left, top, right,
//! bottom)`. The rules are those of the GTK shelf
//! (`entropy-app/src/desktop_trigger/window.rs`), applied to the native
//! window frame because the Tauri shelf has no client-side shadow.

/// Physical `(left, top, right, bottom)` rectangle.
pub type Area = (i32, i32, i32, i32);

/// Screen edge the shelf can be pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
}

/// Shift `(x, y)` of a `w`x`h` rectangle so it lies inside `area`; a rectangle
/// larger than the area is aligned to the area's top-left corner.
pub fn clamp_into_area(
    (x, y, w, h): (i32, i32, u32, u32),
    (left, top, right, bottom): Area,
) -> (i32, i32) {
    let max_x = right
        .saturating_sub(w.min(i32::MAX as u32) as i32)
        .max(left);
    let max_y = bottom
        .saturating_sub(h.min(i32::MAX as u32) as i32)
        .max(top);
    (x.clamp(left, max_x), y.clamp(top, max_y))
}

/// Overlap of two areas, if they intersect.
// Only the X11 backend intersects a monitor with the window manager's work area.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn intersect_areas(
    (left_a, top_a, right_a, bottom_a): Area,
    (left_b, top_b, right_b, bottom_b): Area,
) -> Option<Area> {
    let area = (
        left_a.max(left_b),
        top_a.max(top_b),
        right_a.min(right_b),
        bottom_a.min(bottom_b),
    );
    (area.0 < area.2 && area.1 < area.3).then_some(area)
}

/// Window origin that centres a window of physical size `size` on `anchor`,
/// kept inside `area`.
pub fn centered_origin(anchor: (i32, i32), size: (u32, u32), area: Area) -> (i32, i32) {
    let w = i32::try_from(size.0).unwrap_or(i32::MAX);
    let h = i32::try_from(size.1).unwrap_or(i32::MAX);
    clamp_into_area(
        (
            anchor.0.saturating_sub(w / 2),
            anchor.1.saturating_sub(h / 2),
            size.0.max(1),
            size.1.max(1),
        ),
        area,
    )
}

/// Window origin pinning a `size` window to `edge` of `area`, vertically
/// centred; a window taller than the area is pinned to its top.
pub fn edge_pinned_origin(
    edge: Edge,
    (left, top, right, bottom): Area,
    (w, h): (u32, u32),
) -> (i32, i32) {
    let w = i32::try_from(w).unwrap_or(i32::MAX);
    let h = i32::try_from(h).unwrap_or(i32::MAX);
    let x = match edge {
        Edge::Left => left,
        Edge::Right => right.saturating_sub(w).max(left),
    };
    let y = top + (bottom.saturating_sub(top).saturating_sub(h)).max(0) / 2;
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_window_inside_work_area() {
        let area = (0, 0, 1920, 1040);
        assert_eq!(clamp_into_area((-50, -20, 300, 400), area), (0, 0));
        assert_eq!(clamp_into_area((1800, 900, 300, 400), area), (1620, 640));
        assert_eq!(clamp_into_area((100, 100, 300, 400), area), (100, 100));
        // Larger than the area: aligned to its top-left corner.
        assert_eq!(clamp_into_area((500, 500, 3000, 2000), area), (0, 0));
        // Secondary monitor with negative coordinates.
        assert_eq!(
            clamp_into_area((-1300, 10, 200, 200), (-1280, 0, 0, 1024)),
            (-1280, 10)
        );
    }

    #[test]
    fn shelf_is_centred_on_the_pointer_inside_the_work_area() {
        let area = (0, 40, 1920, 1080);
        assert_eq!(centered_origin((960, 540), (320, 200), area), (800, 440));
        // Pointer in the top-left corner: the shelf stays on screen.
        assert_eq!(centered_origin((10, 10), (320, 200), area), (0, 40));
        // Pointer in the bottom-right corner (under the panel edge).
        assert_eq!(centered_origin((1919, 1079), (320, 200), area), (1600, 880));
    }

    #[test]
    fn edge_pin_origin_centers_vertically() {
        let area = (0, 40, 1920, 1080);
        assert_eq!(edge_pinned_origin(Edge::Left, area, (320, 600)), (0, 260));
        assert_eq!(
            edge_pinned_origin(Edge::Right, area, (320, 600)),
            (1600, 260)
        );
        // Taller than the work area: pinned to its top.
        assert_eq!(edge_pinned_origin(Edge::Left, area, (320, 2000)), (0, 40));
        // Second monitor: edges are those of its own work area.
        assert_eq!(
            edge_pinned_origin(Edge::Right, (1920, 0, 3840, 1040), (320, 600)),
            (3520, 220)
        );
    }

    #[test]
    fn work_area_is_limited_to_the_pointer_monitor() {
        let monitor = (1920, 0, 3840, 1080);
        assert_eq!(
            intersect_areas(monitor, (0, 0, 3840, 1040)),
            Some((1920, 0, 3840, 1040))
        );
        assert_eq!(intersect_areas(monitor, (0, 0, 1920, 1080)), None);
    }
}
