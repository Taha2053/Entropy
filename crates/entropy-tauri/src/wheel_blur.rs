// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compositor blur behind the wheel's shapes only.
//!
//! The wheel window is a large transparent surface; blurring all of it would
//! frost the empty corners. The renderer reports its visible shapes (logical
//! px, window-relative), they are rasterised into horizontal strips, and the
//! strips become the compositor's blur region.
//!
//! * Linux X11 + KWin: `_KDE_NET_WM_BLUR_BEHIND_REGION` on the wheel window.
//!   Available when KWin's blur effect is loaded (it announces support by
//!   setting the same property on the root window) and a compositing manager
//!   owns `_NET_WM_CM_S<screen>`.
//! * Windows: unavailable. `DwmEnableBlurBehindWindow` is the only documented
//!   region-limited blur, and since Windows 8 it renders plain transparency
//!   rather than a blur; the Acrylic/Mica/`ACCENT_ENABLE_BLURBEHIND` paths
//!   (window-vibrancy, `SetWindowCompositionAttribute`) always cover the whole
//!   window rectangle, and clipping that with `SetWindowRgn` would also clip
//!   the wheel's anti-aliased edges and pop. The UI therefore uses its opaque
//!   fallback.
//! * Wayland, other X11 window managers, other platforms: unavailable.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{Emitter as _, WebviewWindow};

/// Upper bound on shapes accepted from the renderer.
const MAX_SHAPES: usize = 64;
/// Largest accepted coordinate or extent, in logical px.
const MAX_EXTENT: f64 = 16_384.0;

/// One visible shape in logical px relative to the wheel window's top-left.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    Circle {
        cx: f64,
        cy: f64,
        r: f64,
    },
    Rrect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        radius: f64,
    },
}

#[derive(Serialize, Clone, Copy)]
struct BlurAvailability {
    available: bool,
}

/// Pixel rectangle `[x, y, width, height]`.
type Rect = [i32; 4];

/// 0 = never announced, 1 = unavailable, 2 = available.
static ANNOUNCED: AtomicU8 = AtomicU8::new(0);
/// Last shapes and scale the renderer asked for, reapplied after each show.
static LAST: Mutex<Option<(Vec<Shape>, f64)>> = Mutex::new(None);

impl Shape {
    fn is_valid(&self) -> bool {
        let ok = |v: f64, min: f64| v.is_finite() && (min..=MAX_EXTENT).contains(&v);
        match *self {
            Self::Circle { cx, cy, r } => ok(cx, -MAX_EXTENT) && ok(cy, -MAX_EXTENT) && ok(r, 0.0),
            Self::Rrect {
                x,
                y,
                w,
                h,
                radius,
            } => {
                ok(x, -MAX_EXTENT)
                    && ok(y, -MAX_EXTENT)
                    && ok(w, 0.0)
                    && ok(h, 0.0)
                    && ok(radius, 0.0)
            }
        }
    }

    /// Vertical extent in physical px: `[top, bottom)`.
    fn rows(&self, scale: f64) -> (i32, i32) {
        let (top, bottom) = match *self {
            Self::Circle { cy, r, .. } => (cy - r, cy + r),
            Self::Rrect { y, h, .. } => (y, y + h),
        };
        ((top * scale).floor() as i32, (bottom * scale).ceil() as i32)
    }

    /// Covered pixel columns `[start, end)` of the row whose centre is
    /// `row_y + 0.5` (physical px), or `None` when the row misses the shape.
    fn span(&self, row_y: i32, scale: f64) -> Option<(i32, i32)> {
        let yc = (f64::from(row_y) + 0.5) / scale;
        let (left, right) = match *self {
            Self::Circle { cx, cy, r } => {
                let dy = yc - cy;
                let half_sq = r * r - dy * dy;
                if half_sq < 0.0 {
                    return None;
                }
                let half = half_sq.sqrt();
                (cx - half, cx + half)
            }
            Self::Rrect {
                x,
                y,
                w,
                h,
                radius,
            } => {
                if yc < y || yc > y + h {
                    return None;
                }
                let radius = radius.min(w / 2.0).min(h / 2.0);
                let corner_dy = if yc < y + radius {
                    y + radius - yc
                } else if yc > y + h - radius {
                    yc - (y + h - radius)
                } else {
                    0.0
                };
                let inset = if corner_dy > 0.0 {
                    radius - (radius * radius - corner_dy * corner_dy).max(0.0).sqrt()
                } else {
                    0.0
                };
                (x + inset, x + w - inset)
            }
        };
        // Pixel i is covered when its centre i + 0.5 lies in [left, right].
        let start = (left * scale - 0.5).ceil() as i32;
        let end = (right * scale - 0.5).floor() as i32 + 1;
        (end > start).then_some((start, end))
    }
}

/// Union of the shapes as the fewest horizontal-strip rectangles: one run set
/// per pixel row, equal consecutive rows merged into a single tall rectangle.
fn rasterize(shapes: &[Shape], scale: f64) -> Vec<Rect> {
    let Some(top) = shapes.iter().map(|s| s.rows(scale).0).min() else {
        return Vec::new();
    };
    let bottom = shapes.iter().map(|s| s.rows(scale).1).max().unwrap_or(top);

    let mut rects: Vec<Rect> = Vec::new();
    // Open rectangles continuing from the previous row: (start, end, rect index).
    let mut open: Vec<(i32, i32, usize)> = Vec::new();
    let mut spans: Vec<(i32, i32)> = Vec::new();
    for row in top..bottom {
        spans.clear();
        spans.extend(shapes.iter().filter_map(|s| s.span(row, scale)));
        spans.sort_unstable();
        let mut merged: Vec<(i32, i32)> = Vec::with_capacity(spans.len());
        for &(start, end) in &spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        let mut next_open = Vec::with_capacity(merged.len());
        for &(start, end) in &merged {
            if let Some(&(_, _, index)) = open.iter().find(|o| o.0 == start && o.1 == end) {
                rects[index][3] += 1;
                next_open.push((start, end, index));
            } else {
                rects.push([start, row, end - start, 1]);
                next_open.push((start, end, rects.len() - 1));
            }
        }
        open = next_open;
    }
    rects
}

/// Remember the wheel's native window handle. Call on the main thread once the
/// window is realized.
pub fn register_window(window: &WebviewWindow) {
    platform::register_window(window);
}

/// Replace the blur region with the renderer's current shapes.
#[tauri::command]
pub async fn wheel_blur_shapes(window: WebviewWindow, shapes: Vec<Shape>) -> Result<(), String> {
    if window.label() != "wheel" {
        return Err("Only the wheel window can set its blur region".into());
    }
    if shapes.len() > MAX_SHAPES || !shapes.iter().all(Shape::is_valid) {
        return Err("Invalid blur shapes".into());
    }
    let scale = window.scale_factor().unwrap_or(1.0).max(1.0);
    let rects = rasterize(&shapes, scale);
    *LAST.lock().expect("blur lock") = Some((shapes, scale));
    if platform::available() {
        platform::set_region(&rects)?;
    }
    Ok(())
}

/// Tell the renderer whether blur is available, unconditionally. Called once
/// the renderer has registered its listeners.
pub fn announce(window: &WebviewWindow) {
    let available = platform::available();
    ANNOUNCED.store(if available { 2 } else { 1 }, Ordering::Relaxed);
    let _ = window.emit("wheel:blur", BlurAvailability { available });
}

/// Re-check availability after a show, notify the renderer if it changed, and
/// reapply the stored region in case the window manager dropped it. Runs on its
/// own thread so the show path never waits on the X server.
pub fn on_show(window: &WebviewWindow) {
    let window = window.clone();
    std::thread::spawn(move || {
        let available = platform::available();
        let code = if available { 2 } else { 1 };
        if ANNOUNCED.swap(code, Ordering::Relaxed) != code {
            let _ = window.emit("wheel:blur", BlurAvailability { available });
        }
        if available && let Some((shapes, scale)) = LAST.lock().expect("blur lock").clone() {
            let _ = platform::set_region(&rasterize(&shapes, scale));
        }
    });
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::atomic::{AtomicU32, Ordering};

    use tauri::WebviewWindow;
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};
    use x11rb::wrapper::ConnectionExt as _;

    use super::Rect;

    /// X11 window id of the realized wheel; 0 until registered or on Wayland.
    static XID: AtomicU32 = AtomicU32::new(0);

    pub fn register_window(window: &WebviewWindow) {
        use gtk::glib::ObjectExt as _;
        use gtk::glib::translate::ToGlibPtr as _;
        use gtk::prelude::WidgetExt as _;
        let Ok(native) = window.gtk_window() else {
            return;
        };
        let Some(surface) = native.window() else {
            return;
        };
        if surface.display().type_().name() != "GdkX11Display" {
            return;
        }
        let pointer: *mut gtk::gdk::ffi::GdkWindow = surface.to_glib_none().0;
        // SAFETY: a realized GdkWindow on the GTK main thread whose display was
        // checked above to be the X11 backend.
        let xid = unsafe { gdk_x11_sys::gdk_x11_window_get_xid(pointer.cast()) };
        XID.store(u32::try_from(xid).unwrap_or(0), Ordering::Relaxed);
    }

    /// KWin's blur effect is loaded and a compositor is running.
    pub fn available() -> bool {
        if XID.load(Ordering::Relaxed) == 0 {
            return false;
        }
        probe().unwrap_or(false)
    }

    fn probe() -> Result<bool, Box<dyn std::error::Error>> {
        let (connection, screen) = x11rb::connect(None)?;
        let root = connection.setup().roots[screen].root;
        let blur = connection.intern_atom(false, b"_KDE_NET_WM_BLUR_BEHIND_REGION")?;
        let manager = connection.intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?;
        let blur = blur.reply()?.atom;
        let manager = manager.reply()?.atom;
        // KWin announces the loaded blur effect as a root-window property.
        let announced = connection
            .get_property(false, root, blur, AtomEnum::ANY, 0, 0)?
            .reply()?
            .type_
            != u32::from(AtomEnum::NONE);
        if !announced {
            return Ok(false);
        }
        let owner = connection.get_selection_owner(manager)?.reply()?.owner;
        Ok(owner != x11rb::NONE)
    }

    pub fn set_region(rects: &[Rect]) -> Result<(), String> {
        let xid = XID.load(Ordering::Relaxed);
        if xid == 0 {
            return Err("The wheel has no X11 window".into());
        }
        let apply = || -> Result<(), Box<dyn std::error::Error>> {
            let (connection, _) = x11rb::connect(None)?;
            let atom = connection
                .intern_atom(false, b"_KDE_NET_WM_BLUR_BEHIND_REGION")?
                .reply()?
                .atom;
            if rects.is_empty() {
                connection.delete_property(xid, atom)?;
            } else {
                let data: Vec<u32> = rects
                    .iter()
                    .flat_map(|r| r.map(|v| v.max(0) as u32))
                    .collect();
                connection.change_property32(
                    PropMode::REPLACE,
                    xid,
                    atom,
                    AtomEnum::CARDINAL,
                    &data,
                )?;
            }
            connection.flush()?;
            Ok(())
        };
        apply().map_err(|error| error.to_string())
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use tauri::WebviewWindow;

    use super::Rect;

    pub fn register_window(_window: &WebviewWindow) {}

    /// Windows has no region-limited blur that works with a transparent
    /// WebView2 surface; every other platform has no implementation.
    pub fn available() -> bool {
        false
    }

    pub fn set_region(_rects: &[Rect]) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Default geometry at size 300: ring circle, a category pill, a chip.
    fn default_shapes() -> Vec<Shape> {
        vec![
            Shape::Circle {
                cx: 200.0,
                cy: 225.0,
                r: 150.0,
            },
            Shape::Rrect {
                x: 120.0,
                y: 24.0,
                w: 160.0,
                h: 36.0,
                radius: 18.0,
            },
            Shape::Rrect {
                x: 110.0,
                y: 420.0,
                w: 180.0,
                h: 28.0,
                radius: 14.0,
            },
        ]
    }

    fn covered(rects: &[Rect], x: i32, y: i32) -> bool {
        rects
            .iter()
            .any(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
    }

    #[test]
    fn empty_input_has_no_rects() {
        assert!(rasterize(&[], 1.0).is_empty());
    }

    #[test]
    fn circle_covers_its_disc_only() {
        let rects = rasterize(
            &[Shape::Circle {
                cx: 50.0,
                cy: 50.0,
                r: 20.0,
            }],
            1.0,
        );
        assert!(covered(&rects, 50, 50));
        assert!(covered(&rects, 69, 50));
        assert!(!covered(&rects, 72, 50));
        assert!(!covered(&rects, 66, 66));
        assert!(!covered(&rects, 50, 29));
    }

    #[test]
    fn rounded_rect_cuts_its_corners_and_merges_rows() {
        let rects = rasterize(
            &[Shape::Rrect {
                x: 10.0,
                y: 10.0,
                w: 100.0,
                h: 40.0,
                radius: 20.0,
            }],
            1.0,
        );
        assert!(!covered(&rects, 10, 10));
        assert!(covered(&rects, 60, 10));
        assert!(covered(&rects, 10, 30));
        // The straight middle run is a single rectangle, not one per row.
        assert!(rects.iter().any(|r| r[0] == 10 && r[2] == 100));
    }

    #[test]
    fn overlapping_shapes_union_without_double_cover() {
        let rects = rasterize(
            &[
                Shape::Rrect {
                    x: 0.0,
                    y: 0.0,
                    w: 10.0,
                    h: 4.0,
                    radius: 0.0,
                },
                Shape::Rrect {
                    x: 5.0,
                    y: 0.0,
                    w: 10.0,
                    h: 4.0,
                    radius: 0.0,
                },
            ],
            1.0,
        );
        assert_eq!(rects, vec![[0, 0, 15, 4]]);
    }

    #[test]
    fn scale_converts_to_physical_pixels() {
        let rects = rasterize(
            &[Shape::Rrect {
                x: 1.0,
                y: 1.0,
                w: 2.0,
                h: 2.0,
                radius: 0.0,
            }],
            2.0,
        );
        assert_eq!(rects, vec![[2, 2, 4, 4]]);
    }

    #[test]
    fn default_geometry_is_cheap_and_small() {
        let shapes = default_shapes();
        let started = std::time::Instant::now();
        let rects = rasterize(&shapes, 1.0);
        let elapsed = started.elapsed();
        eprintln!("default geometry: {} strips in {elapsed:?}", rects.len());
        assert!(!rects.is_empty());
        assert!(rects.len() < 400, "{} strips", rects.len());
        assert!(elapsed.as_millis() < 5, "{elapsed:?}");
    }

    #[test]
    fn rejects_non_finite_shapes() {
        assert!(
            !Shape::Circle {
                cx: f64::NAN,
                cy: 0.0,
                r: 1.0
            }
            .is_valid()
        );
        assert!(
            !Shape::Rrect {
                x: 0.0,
                y: 0.0,
                w: -1.0,
                h: 1.0,
                radius: 0.0
            }
            .is_valid()
        );
    }
}
