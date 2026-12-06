// SPDX-License-Identifier: AGPL-3.0-or-later
//! Active, Copy-only GTK drag destinations covering the Wayland outputs.

use std::cell::RefCell;
use std::rc::Rc;

use entropy_core::wayland_input::{MonitorLayout, surface_to_layout};
use gtk::{gdk, prelude::*};
use tauri::AppHandle;

use super::layer_shell;

const URI_LIST: &str = "text/uri-list";
const MAX_URI_BYTES: i32 = 64 * 1024;

pub(crate) struct Monitor {
    pub layout: MonitorLayout,
    screen: gdk::Screen,
    monitor: gdk::Monitor,
    index: i32,
}

impl Monitor {
    fn new(display: &gdk::Display, index: i32) -> Option<Self> {
        let monitor = display.monitor(index)?;
        let geometry = monitor.geometry();
        Some(Self {
            layout: MonitorLayout {
                x: f64::from(geometry.x()),
                y: f64::from(geometry.y()),
                width: f64::from(geometry.width()),
                height: f64::from(geometry.height()),
                scale: f64::from(monitor.scale_factor()),
            },
            screen: display.default_screen(),
            monitor,
            index,
        })
    }

    fn point(&self, x: i32, y: i32) -> (i32, i32) {
        let (x, y) = surface_to_layout(&self.layout, f64::from(x), f64::from(y));
        (x as i32, y as i32)
    }

    pub(super) fn position(&self, window: &gtk::Window, layer: bool) {
        if layer {
            layer_shell::set_monitor(window, &self.monitor);
        } else {
            window.fullscreen_on_monitor(&self.screen, self.index);
        }
    }
}

struct Offer {
    context: gdk::DragContext,
    drag: u64,
    point: Option<(i32, i32)>,
    request: Request,
    /// The next motion is the enter event; its coordinates are not trusted.
    entering: bool,
}

#[derive(Clone, Copy)]
enum Request {
    Idle,
    Preview,
    Previewed,
    Drop { point: (i32, i32), time: u32 },
}

impl Offer {
    fn fail_pending_drop(&self) {
        if let Request::Drop { time, .. } = self.request {
            self.context.drag_finish(false, false, time);
        }
    }
}

pub(super) struct Overlay {
    window: gtk::Window,
    offer: Rc<RefCell<Option<Offer>>>,
}

impl Overlay {
    pub(super) fn create_all(app: &AppHandle, display: &gdk::Display) -> Vec<Self> {
        (0..display.n_monitors())
            .filter_map(|index| Monitor::new(display, index))
            .map(|monitor| Self::new(app, Rc::new(monitor)))
            .collect()
    }

    fn new(app: &AppHandle, monitor: Rc<Monitor>) -> Self {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_screen(&monitor.screen);
        configure_passive(&window);
        window.set_app_paintable(true);
        window.set_decorated(false);
        if let Some(visual) = monitor.screen.rgba_visual() {
            window.set_visual(Some(&visual));
        }
        window.connect_draw(|_, cairo| {
            cairo.set_operator(gtk::cairo::Operator::Source);
            cairo.set_source_rgba(0.0, 0.0, 0.0, 0.0);
            let _ = cairo.paint();
            gtk::glib::Propagation::Stop
        });

        let layer = layer_shell::initialize(&window, c"entropy-drop");
        if !layer {
            window.set_type_hint(gdk::WindowTypeHint::Utility);
        }
        monitor.position(&window, layer);

        window.drag_dest_set(
            gtk::DestDefaults::empty(),
            &[gtk::TargetEntry::new(
                URI_LIST,
                gtk::TargetFlags::empty(),
                0,
            )],
            gdk::DragAction::COPY,
        );
        let target = gdk::Atom::intern(URI_LIST);
        let offer = Rc::new(RefCell::new(None::<Offer>));
        window.connect_drag_motion({
            let app = app.clone();
            let monitor = Rc::clone(&monitor);
            let offer = Rc::clone(&offer);
            move |window, context, x, y, time| {
                let Some(drag) = super::active_drag(&app) else {
                    return false;
                };
                let copy = context.actions().contains(gdk::DragAction::COPY)
                    && window.drag_dest_find_target(context, None).as_ref() == Some(&target)
                    && context.drag_get_source_widget().is_none();
                if !copy {
                    context.drag_status(gdk::DragAction::empty(), time);
                    super::cancel_drag(drag, "unsupported drag offer");
                    return true;
                }
                context.drag_status(gdk::DragAction::COPY, time);
                let point = monitor.point(x, y);
                let preview = {
                    let mut offer = offer.borrow_mut();
                    // The motion GTK reports for wl_data_device.enter carries the enter
                    // coordinates, which Hyprland sets to the surface centre rather than the
                    // pointer. Anchor and hit-test only from real motion events.
                    match offer.as_mut().filter(|offer| offer.context == *context) {
                        Some(offer) if offer.entering => {
                            offer.entering = false;
                            return true;
                        }
                        Some(offer) => {
                            offer.point = Some(point);
                            let preview = matches!(offer.request, Request::Idle);
                            if preview {
                                offer.request = Request::Preview;
                            }
                            preview
                        }
                        None => {
                            *offer = Some(Offer {
                                context: context.clone(),
                                drag,
                                point: None,
                                request: Request::Idle,
                                entering: false,
                            });
                            return true;
                        }
                    }
                };
                super::motion(&app, drag, point);
                if preview {
                    super::debug(format_args!("drag-enter"));
                    window.drag_get_data(context, &target, time);
                }
                true
            }
        });
        window.connect_drag_leave({
            let app = app.clone();
            let offer = Rc::clone(&offer);
            move |_, context, _| {
                let mut offer = offer.borrow_mut();
                if let Some(offer) = offer.as_mut().filter(|offer| offer.context == *context) {
                    offer.point = None;
                    offer.entering = true;
                    super::leave(&app, offer.drag);
                }
            }
        });
        window.connect_drag_drop({
            let app = app.clone();
            let monitor = Rc::clone(&monitor);
            let offer = Rc::clone(&offer);
            move |window, context, x, y, time| {
                let drag = super::active_drag(&app).filter(|id| super::ready_to_drop(&app, *id));
                let ready = {
                    let mut offer = offer.borrow_mut();
                    offer.as_mut().is_some_and(|offer| {
                        if offer.context != *context
                            || !matches!(offer.request, Request::Previewed)
                            || drag != Some(offer.drag)
                            || !context.actions().contains(gdk::DragAction::COPY)
                        {
                            return false;
                        }
                        offer.request = Request::Drop {
                            point: monitor.point(x, y),
                            time,
                        };
                        true
                    })
                };
                if ready {
                    // Read again at drop; never execute from a stale preview.
                    window.drag_get_data(context, &target, time);
                } else {
                    context.drag_finish(false, false, time);
                    if let Some(drag) = drag.or_else(|| super::active_drag(&app)) {
                        super::cancel_drag(drag, "drop rejected");
                    }
                }
                true
            }
        });
        window.connect_drag_data_received({
            let app = app.clone();
            let offer = Rc::clone(&offer);
            move |_, context, _, _, data, _, _| {
                let (drag, point, request) = {
                    let mut offer = offer.borrow_mut();
                    let Some(offer) = offer.as_mut().filter(|offer| offer.context == *context)
                    else {
                        return;
                    };
                    let request = offer.request;
                    offer.request = if matches!(request, Request::Preview) && offer.point.is_none()
                    {
                        Request::Idle
                    } else {
                        Request::Previewed
                    };
                    (offer.drag, offer.point, request)
                };
                if matches!(request, Request::Idle | Request::Previewed) {
                    return;
                }
                let bytes = (data.target() == target
                    && data.format() == 8
                    && (1..=MAX_URI_BYTES).contains(&data.length()))
                .then(|| data.data());
                match request {
                    Request::Preview => {
                        if let Some(point) = point {
                            super::preview(&app, drag, &monitor, point, bytes.as_deref());
                        }
                    }
                    Request::Drop { point, time } => {
                        let ran = super::drop_files(&app, drag, point, bytes.as_deref());
                        // GTK3 cannot restrict the actions it advertises on wl_data_offer, and
                        // Mutter lets held modifiers (Shift/Alt, which Entropy uses to switch
                        // wheels) force MOVE/ASK. The job runs regardless, but only a COPY
                        // drop reports success; finishing with failure and del=false for any
                        // other action guarantees the source never deletes the original.
                        let success = ran && context.selected_action() == gdk::DragAction::COPY;
                        context.drag_finish(success, false, time);
                        super::cancel_drag(
                            drag,
                            if success {
                                "drop accepted"
                            } else {
                                "drop rejected"
                            },
                        );
                    }
                    Request::Idle | Request::Previewed => unreachable!(),
                }
            }
        });
        window.realize();
        Self { window, offer }
    }

    pub(super) fn show(&self) {
        self.window.show();
    }

    pub(super) fn hide(&self) {
        if let Some(offer) = self.offer.borrow_mut().take() {
            offer.fail_pending_drop();
        }
        self.window.hide();
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.hide();
        // SAFETY: No caller retains this top-level; Drop runs on the GTK thread.
        unsafe { self.window.destroy() };
    }
}

pub(super) fn configure_passive(window: &gtk::Window) {
    window.set_accept_focus(false);
    window.set_focus_on_map(false);
    window.set_can_focus(false);
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    window.set_keep_above(true);
}
