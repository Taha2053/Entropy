// SPDX-License-Identifier: AGPL-3.0-or-later
//! Small visual editor for single-image Crop, Resize and Rotate.
//!
//! Shows the picture (with EXIF orientation applied, matching what the engine
//! processes) and offers only the one edit requested: a draggable crop box,
//! width/height with an aspect lock, or quarter-turn rotation. Every visual
//! control is mirrored by numeric fields. Applying produces the same typed
//! [`OperationOptions`] the engine already validates; nothing is written here.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use entropy_core::capabilities::OperationId;
use entropy_core::jobs::{
    CropOptions, OperationOptions, ResizeOptions, RotateAngle, RotateOptions,
};
use gtk::cairo;

/// Longest preview edge; the full image is never kept in the UI.
const PREVIEW_MAX: u32 = 1400;
const HANDLE: f64 = 10.0;
const MARGIN: f64 = 16.0;

/// Decoded preview plus the true (oriented) image dimensions.
pub struct Preview {
    surface: cairo::ImageSurface,
    width: u32,
    height: u32,
}

/// Decode `path` for preview. Fails for formats needing external engines
/// (HEIC/AVIF); callers then fall back to the numeric dialog.
pub fn load_preview(path: &Path) -> Result<Preview, String> {
    let image = entropy_engine::image_backend::load_image_with_limits(
        path,
        None,
        &tokio_util::sync::CancellationToken::new(),
    )
    .map_err(|e| e.to_string())?;
    let (width, height) = (image.width(), image.height());
    let thumb = if width.max(height) > PREVIEW_MAX {
        image.thumbnail(PREVIEW_MAX, PREVIEW_MAX)
    } else {
        image
    }
    .to_rgba8();
    let (tw, th) = thumb.dimensions();
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, tw as i32, th as i32)
        .map_err(|e| e.to_string())?;
    let stride = surface.stride() as usize;
    {
        let mut data = surface.data().map_err(|e| e.to_string())?;
        for (y, row) in thumb.rows().enumerate() {
            for (x, px) in row.enumerate() {
                let [r, g, b, a] = px.0;
                let pm = |c: u8| ((u16::from(c) * u16::from(a)) / 255) as u8;
                let o = y * stride + x * 4;
                // Cairo ARGB32 is native-endian premultiplied (BGRA in memory).
                data[o..o + 4].copy_from_slice(&[pm(b), pm(g), pm(r), a]);
            }
        }
    }
    Ok(Preview {
        surface,
        width,
        height,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    New(f64, f64),
    Move(f64, f64, f64, f64),
    /// Edges being dragged: left, top, right, bottom.
    Resize(bool, bool, bool, bool),
}

struct State {
    preview: Preview,
    /// Crop rectangle in image pixels.
    crop: Cell<(f64, f64, f64, f64)>,
    aspect: Cell<Option<f64>>,
    drag: Cell<Drag>,
    /// Quarter turns clockwise (0–3).
    turns: Cell<u8>,
    syncing: Cell<bool>,
}

impl State {
    /// Displayed (possibly rotated) image size and the image→widget transform.
    fn layout(&self, aw: f64, ah: f64) -> (f64, f64, f64) {
        let (w, h) = if self.turns.get() % 2 == 1 {
            (self.preview.height as f64, self.preview.width as f64)
        } else {
            (self.preview.width as f64, self.preview.height as f64)
        };
        let scale = ((aw - 2.0 * MARGIN) / w)
            .min((ah - 2.0 * MARGIN) / h)
            .max(0.01);
        ((aw - w * scale) / 2.0, (ah - h * scale) / 2.0, scale)
    }

    fn clamp_crop(&self, (x, y, w, h): (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let (iw, ih) = (self.preview.width as f64, self.preview.height as f64);
        let w = w.clamp(1.0, iw);
        let h = h.clamp(1.0, ih);
        (x.clamp(0.0, iw - w), y.clamp(0.0, ih - h), w, h)
    }
}

fn spin(max: f64) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(0.0, max, 1.0);
    spin.set_digits(0);
    spin.set_width_chars(6);
    spin
}

fn labeled(label: &str, widget: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.append(
        &gtk::Label::builder()
            .label(label)
            .css_classes(["dim-label"])
            .build(),
    );
    row.append(widget);
    row
}

/// Present the editor for `op` on one image. `on_apply` receives the options
/// to run; `on_close` runs exactly once when the editor closes either way.
pub fn present_image_editor(
    parent: &adw::ApplicationWindow,
    op: OperationId,
    preview: Preview,
    on_apply: impl FnOnce(OperationOptions) + 'static,
    on_close: impl FnOnce() + 'static,
) {
    let (iw, ih) = (preview.width as f64, preview.height as f64);
    let state = Rc::new(State {
        preview,
        crop: Cell::new((0.0, 0.0, iw, ih)),
        aspect: Cell::new(None),
        drag: Cell::new(Drag::None),
        turns: Cell::new(0),
        syncing: Cell::new(false),
    });

    let title = match op {
        OperationId::Crop => "Crop",
        OperationId::Resize => "Resize",
        _ => "Rotate",
    };
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(760)
        .content_height(620)
        .build();
    let on_close = Rc::new(RefCell::new(Some(on_close)));
    {
        let on_close = on_close.clone();
        dialog.connect_closed(move |_| {
            if let Some(callback) = on_close.borrow_mut().take() {
                callback();
            }
        });
    }
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let cancel = gtk::Button::with_label("Cancel");
    let apply = gtk::Button::builder()
        .label("Apply")
        .css_classes(["suggested-action"])
        .build();
    header.pack_start(&cancel);
    header.pack_end(&apply);
    toolbar.add_top_bar(&header);

    let area = gtk::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .content_height(420)
        .build();
    let controls = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(14)
        .halign(gtk::Align::Center)
        .margin_top(10)
        .margin_bottom(14)
        .build();
    let info = gtk::Label::builder()
        .css_classes(["dim-label", "caption"])
        .margin_top(6)
        .build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(&area);
    body.append(&info);
    body.append(&controls);
    toolbar.set_content(Some(&body));
    dialog.set_child(Some(&toolbar));

    // ── Drawing ─────────────────────────────────────────────────────
    {
        let state = state.clone();
        area.set_draw_func(move |_, cr, aw, ah| {
            let (ox, oy, s) = state.layout(f64::from(aw), f64::from(ah));
            let p = &state.preview;
            let (pw, ph) = (p.surface.width() as f64, p.surface.height() as f64);
            let k = s * p.width as f64 / pw; // preview px → widget px
            let (dw, dh) = if state.turns.get() % 2 == 1 {
                (p.height as f64 * s, p.width as f64 * s)
            } else {
                (p.width as f64 * s, p.height as f64 * s)
            };
            let _ = cr.save();
            cr.translate(ox + dw / 2.0, oy + dh / 2.0);
            cr.rotate(f64::from(state.turns.get()) * std::f64::consts::FRAC_PI_2);
            cr.scale(k, k);
            let _ = cr.set_source_surface(&p.surface, -pw / 2.0, -ph / 2.0);
            cr.source().set_filter(cairo::Filter::Good);
            let _ = cr.paint();
            let _ = cr.restore();

            if op == OperationId::Crop {
                let (x, y, w, h) = state.crop.get();
                let (rx, ry, rw, rh) = (ox + x * s, oy + y * s, w * s, h * s);
                // Dim everything outside the crop box.
                cr.set_fill_rule(cairo::FillRule::EvenOdd);
                cr.rectangle(ox, oy, dw, dh);
                cr.rectangle(rx, ry, rw, rh);
                cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
                let _ = cr.fill();
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                cr.set_line_width(1.5);
                cr.rectangle(rx, ry, rw, rh);
                let _ = cr.stroke();
                // Rule-of-thirds guides.
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.35);
                cr.set_line_width(1.0);
                for t in [1.0 / 3.0, 2.0 / 3.0] {
                    cr.move_to(rx + rw * t, ry);
                    cr.line_to(rx + rw * t, ry + rh);
                    cr.move_to(rx, ry + rh * t);
                    cr.line_to(rx + rw, ry + rh * t);
                }
                let _ = cr.stroke();
                cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                for (hx, hy) in [
                    (rx, ry),
                    (rx + rw, ry),
                    (rx, ry + rh),
                    (rx + rw, ry + rh),
                    (rx + rw / 2.0, ry),
                    (rx + rw / 2.0, ry + rh),
                    (rx, ry + rh / 2.0),
                    (rx + rw, ry + rh / 2.0),
                ] {
                    cr.rectangle(hx - 4.0, hy - 4.0, 8.0, 8.0);
                }
                let _ = cr.fill();
            }
        });
    }

    let result: Rc<dyn Fn() -> Option<OperationOptions>> = match op {
        OperationId::Crop => build_crop(&state, &area, &controls, &info),
        OperationId::Resize => build_resize(&state, &controls, &info),
        _ => build_rotate(&state, &area, &controls, &info, &apply),
    };

    let on_apply = Rc::new(RefCell::new(Some(on_apply)));
    {
        let dialog = dialog.clone();
        cancel.connect_clicked(move |_| {
            dialog.close();
        });
    }
    {
        let dialog = dialog.clone();
        apply.connect_clicked(move |_| {
            if let Some(options) = result()
                && let Some(callback) = on_apply.borrow_mut().take()
            {
                callback(options);
                dialog.close();
            }
        });
    }
    dialog.present(Some(parent));
}

fn build_crop(
    state: &Rc<State>,
    area: &gtk::DrawingArea,
    controls: &gtk::Box,
    info: &gtk::Label,
) -> Rc<dyn Fn() -> Option<OperationOptions>> {
    let (iw, ih) = (state.preview.width as f64, state.preview.height as f64);
    info.set_label(&format!(
        "Drag to draw or move the box, drag edges to resize · original {}×{}",
        state.preview.width, state.preview.height
    ));
    let (sx, sy, sw, sh) = (spin(iw - 1.0), spin(ih - 1.0), spin(iw), spin(ih));
    let ratio = gtk::DropDown::from_strings(&["Free", "Square", "4:3", "3:2", "16:9", "Original"]);
    controls.append(&labeled("X", &sx));
    controls.append(&labeled("Y", &sy));
    controls.append(&labeled("Width", &sw));
    controls.append(&labeled("Height", &sh));
    controls.append(&ratio);

    let push = {
        let state = state.clone();
        let (sx, sy, sw, sh) = (sx.clone(), sy.clone(), sw.clone(), sh.clone());
        let area = area.clone();
        Rc::new(move || {
            state.syncing.set(true);
            let (x, y, w, h) = state.crop.get();
            sx.set_value(x.round());
            sy.set_value(y.round());
            sw.set_value(w.round());
            sh.set_value(h.round());
            state.syncing.set(false);
            area.queue_draw();
        })
    };
    push();

    // Numbers → box.
    for s in [&sx, &sy, &sw, &sh] {
        let state = state.clone();
        let (sx, sy, sw, sh) = (sx.clone(), sy.clone(), sw.clone(), sh.clone());
        let push = push.clone();
        s.connect_value_changed(move |_| {
            if state.syncing.get() {
                return;
            }
            let crop = state.clamp_crop((
                sx.value(),
                sy.value(),
                sw.value().max(1.0),
                sh.value().max(1.0),
            ));
            state.crop.set(crop);
            push();
        });
    }

    {
        let state = state.clone();
        let push = push.clone();
        ratio.connect_selected_notify(move |dd| {
            let aspect = match dd.selected() {
                1 => Some(1.0),
                2 => Some(4.0 / 3.0),
                3 => Some(3.0 / 2.0),
                4 => Some(16.0 / 9.0),
                5 => Some(iw / ih),
                _ => None,
            };
            state.aspect.set(aspect);
            if let Some(a) = aspect {
                // Largest centered box of that ratio inside the current one.
                let (x, y, w, h) = state.crop.get();
                let (nw, nh) = if w / h > a { (h * a, h) } else { (w, w / a) };
                state
                    .crop
                    .set(state.clamp_crop((x + (w - nw) / 2.0, y + (h - nh) / 2.0, nw, nh)));
            }
            push();
        });
    }

    let drag = gtk::GestureDrag::new();
    {
        let state = state.clone();
        let area_c = area.clone();
        drag.connect_drag_begin(move |_, wx, wy| {
            let (ox, oy, s) = state.layout(area_c.width() as f64, area_c.height() as f64);
            let (x, y, w, h) = state.crop.get();
            let (rx, ry, rw, rh) = (ox + x * s, oy + y * s, w * s, h * s);
            let near = |a: f64, b: f64| (a - b).abs() <= HANDLE;
            let inside_y = wy >= ry - HANDLE && wy <= ry + rh + HANDLE;
            let inside_x = wx >= rx - HANDLE && wx <= rx + rw + HANDLE;
            let (l, t, r, b) = (
                near(wx, rx) && inside_y,
                near(wy, ry) && inside_x,
                near(wx, rx + rw) && inside_y,
                near(wy, ry + rh) && inside_x,
            );
            let mode = if l || t || r || b {
                Drag::Resize(l, t, r, b)
            } else if wx > rx && wx < rx + rw && wy > ry && wy < ry + rh {
                Drag::Move(x, y, w, h)
            } else {
                Drag::New((wx - ox) / s, (wy - oy) / s)
            };
            state.drag.set(mode);
        });
    }
    {
        let state = state.clone();
        let area_c = area.clone();
        let push = push.clone();
        drag.connect_drag_update(move |g, dx, dy| {
            let Some((sx0, sy0)) = g.start_point() else {
                return;
            };
            let (ox, oy, s) = state.layout(area_c.width() as f64, area_c.height() as f64);
            let px = ((sx0 + dx - ox) / s).clamp(0.0, iw);
            let py = ((sy0 + dy - oy) / s).clamp(0.0, ih);
            let (x, y, w, h) = state.crop.get();
            let mut next = match state.drag.get() {
                Drag::None => return,
                Drag::New(ax, ay) => (ax.min(px), ay.min(py), (px - ax).abs(), (py - ay).abs()),
                Drag::Move(mx, my, mw, mh) => (mx + dx / s, my + dy / s, mw, mh),
                Drag::Resize(l, t, r, b) => {
                    let (mut x0, mut y0, mut x1, mut y1) = (x, y, x + w, y + h);
                    if l {
                        x0 = px.min(x1 - 1.0);
                    }
                    if r {
                        x1 = px.max(x0 + 1.0);
                    }
                    if t {
                        y0 = py.min(y1 - 1.0);
                    }
                    if b {
                        y1 = py.max(y0 + 1.0);
                    }
                    (x0, y0, x1 - x0, y1 - y0)
                }
            };
            if let Some(a) = state.aspect.get()
                && !matches!(state.drag.get(), Drag::Move(..))
            {
                next.3 = next.2 / a;
            }
            state.crop.set(state.clamp_crop(next));
            push();
        });
    }
    area.add_controller(drag);

    let state = state.clone();
    Rc::new(move || {
        let (x, y, w, h) = state.crop.get();
        let (x, y) = (x.round() as u32, y.round() as u32);
        let w = (w.round() as u32).min(state.preview.width - x).max(1);
        let h = (h.round() as u32).min(state.preview.height - y).max(1);
        (w < state.preview.width || h < state.preview.height).then_some(OperationOptions::Crop(
            CropOptions {
                x,
                y,
                width: w,
                height: h,
            },
        ))
    })
}

fn build_resize(
    state: &Rc<State>,
    controls: &gtk::Box,
    info: &gtk::Label,
) -> Rc<dyn Fn() -> Option<OperationOptions>> {
    let (iw, ih) = (state.preview.width as f64, state.preview.height as f64);
    let (sw, sh) = (spin(iw * 4.0), spin(ih * 4.0));
    sw.set_range(1.0, iw * 4.0);
    sh.set_range(1.0, ih * 4.0);
    sw.set_value(iw);
    sh.set_value(ih);
    let lock = gtk::ToggleButton::builder()
        .icon_name("entropy-link-symbolic")
        .tooltip_text("Keep aspect ratio")
        .active(true)
        .build();
    controls.append(&labeled("Width", &sw));
    controls.append(&lock);
    controls.append(&labeled("Height", &sh));
    for pct in [25.0, 50.0, 75.0] {
        let button = gtk::Button::builder()
            .label(format!("{pct:.0}%"))
            .css_classes(["flat"])
            .build();
        let (sw, sh) = (sw.clone(), sh.clone());
        button.connect_clicked(move |_| {
            // Setting both keeps exact proportions; handlers refresh the info.
            sw.set_value((iw * pct / 100.0).round().max(1.0));
            sh.set_value((ih * pct / 100.0).round().max(1.0));
        });
        controls.append(&button);
    }
    let update_info = {
        let (sw, sh, info) = (sw.clone(), sh.clone(), info.clone());
        Rc::new(move || {
            info.set_label(&format!(
                "{}×{}  →  {}×{}",
                iw as u32,
                ih as u32,
                sw.value() as u32,
                sh.value() as u32
            ));
        })
    };
    update_info();
    for (a, b, ratio) in [(&sw, &sh, ih / iw), (&sh, &sw, iw / ih)] {
        let other = b.clone();
        let lock = lock.clone();
        let state = state.clone();
        let update_info = update_info.clone();
        a.connect_value_changed(move |me| {
            if !state.syncing.get() && lock.is_active() {
                state.syncing.set(true);
                other.set_value((me.value() * ratio).round().max(1.0));
                state.syncing.set(false);
            }
            update_info();
        });
    }
    Rc::new(move || {
        let (w, h) = (sw.value() as u32, sh.value() as u32);
        (w != iw as u32 || h != ih as u32).then_some(OperationOptions::Resize(ResizeOptions {
            width: Some(w),
            height: Some(h),
            maintain_aspect: false,
        }))
    })
}

fn build_rotate(
    state: &Rc<State>,
    area: &gtk::DrawingArea,
    controls: &gtk::Box,
    info: &gtk::Label,
    apply: &gtk::Button,
) -> Rc<dyn Fn() -> Option<OperationOptions>> {
    let refresh = {
        let state = state.clone();
        let (area, info, apply) = (area.clone(), info.clone(), apply.clone());
        Rc::new(move || {
            let degrees = u32::from(state.turns.get()) * 90;
            info.set_label(&format!("Rotation: {degrees}°"));
            apply.set_sensitive(degrees != 0);
            area.queue_draw();
        })
    };
    for (icon, tip, delta) in [
        ("entropy-rotate-left-symbolic", "Rotate left", 3u8),
        ("entropy-rotate-symbolic", "Rotate right", 1u8),
    ] {
        let button = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(tip)
            .css_classes(["circular"])
            .build();
        let (state, refresh) = (state.clone(), refresh.clone());
        button.connect_clicked(move |_| {
            state.turns.set((state.turns.get() + delta) % 4);
            refresh();
        });
        controls.append(&button);
    }
    // Default to one clockwise turn, the common intent.
    state.turns.set(1);
    refresh();
    let state = state.clone();
    Rc::new(move || {
        let angle = match state.turns.get() {
            1 => RotateAngle::Cw90,
            2 => RotateAngle::Rotate180,
            3 => RotateAngle::Ccw90,
            _ => return None,
        };
        Some(OperationOptions::Rotate(RotateOptions { angle }))
    })
}
