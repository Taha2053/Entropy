// SPDX-License-Identifier: AGPL-3.0-or-later
//! Floating shelf: a persistent utility window that collects selected file paths
//! and exposes them as GDK drag sources with Copy-only `FileList` payloads.
//!
//! ## Entry point
//!
//! Call [`show`] with one or more paths. On the first call a GTK window is
//! created; subsequent calls append to the existing shelf.
//!
//! ## Drag
//!
//! Each item row is an individual drag source producing a single-file
//! `gdk::FileList`. The header "Drag all" button produces a combined
//! `FileList` with every shelf entry.
//!
//! ## Drop
//!
//! The shelf window itself is a drop target accepting `gdk::FileList` payloads.
//! Dropped paths are validated with the same checks applied to the XDND
//! destination (absolute, no symlinks, regular files and directories only).
//!
//! ## Edge pin (X11 only)
//!
//! On X11 sessions the shelf can be pinned to the left or right screen edge.
//! Pinning uses `x11rb` to read the root window geometry and reposition the
//! GTK window via `ConfigureWindow`. On Wayland the pin button is hidden
//! because the compositor does not expose absolute window positioning to
//! clients.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use x11rb::connection::Connection as _;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

/// Maximum number of items the shelf will hold to bound memory.
const MAX_SHELF_ITEMS: usize = 500;

/// Shelf window width in logical pixels.
const SHELF_WIDTH: i32 = 320;

/// Shelf window minimum height in logical pixels.
const SHELF_MIN_HEIGHT: i32 = 200;

/// Shelf window maximum height in logical pixels.
const SHELF_MAX_HEIGHT: i32 = 800;

// ── Edge pin ───────────────────────────────────────────────

/// Which screen edge the shelf is pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinEdge {
    None,
    Left,
    Right,
}

// ── Persistent shelf state ─────────────────────────────────

struct ShelfState {
    window: gtk::Window,
    list_box: gtk::ListBox,
    paths: Vec<PathBuf>,
    pin: PinEdge,
    count_label: gtk::Label,
    drag_all_btn: gtk::Button,
}

thread_local! {
    static SHELF: RefCell<Option<ShelfState>> = const { RefCell::new(None) };
}

// ── Public entry point ─────────────────────────────────────

/// Show the floating shelf with the given paths. If the shelf already exists,
/// appends new (non-duplicate) paths and re-presents the window.
pub(crate) fn show(paths: &[PathBuf]) -> Result<(), String> {
    let paths = validated_paths(paths)?;
    SHELF.with(|cell| {
        let mut opt = cell.borrow_mut();
        if let Some(state) = opt.as_mut() {
            let additions = new_paths(&state.paths, &paths)?;
            append_paths(state, &additions);
            update_header(state);
            install_drag_all(state);
            state.window.present();
        } else {
            let state = build_shelf(&paths);
            state.window.present();
            *opt = Some(state);
        }
        Ok(())
    })
}

// ── Window construction ────────────────────────────────────

fn build_shelf(initial_paths: &[PathBuf]) -> ShelfState {
    // ── Window ──────────────────────────────────────────
    let window = gtk::Window::builder()
        .title("Entropy Shelf")
        .default_width(SHELF_WIDTH)
        .default_height(
            SHELF_MIN_HEIGHT
                .max(initial_paths.len().min(MAX_SHELF_ITEMS) as i32 * 48 + 80)
                .min(SHELF_MAX_HEIGHT),
        )
        .resizable(true)
        .deletable(true)
        .build();
    if let Some(application) = gio::Application::default().and_downcast::<gtk::Application>() {
        window.set_application(Some(&application));
    }

    // Utility type hint — stays above main windows, no taskbar entry.
    window.set_type_hint_compat();

    // ── Header bar ──────────────────────────────────────
    let header = gtk::HeaderBar::new();

    let count_label = gtk::Label::new(None);
    count_label.add_css_class("dim-label");
    header.set_title_widget(Some(&count_label));

    // Drag-all button
    let drag_all_btn = gtk::Button::builder()
        .icon_name("entropy-shelf-symbolic")
        .tooltip_text("Drag all items from this button")
        .build();
    drag_all_btn.update_property(&[gtk::accessible::Property::Label("Drag all shelf items")]);
    drag_all_btn.add_css_class("flat");
    header.pack_start(&drag_all_btn);

    // Pin button (X11 only)
    let is_x11 = is_x11_session();
    let pin_btn = gtk::Button::builder()
        .icon_name("view-pin-symbolic")
        .tooltip_text(if is_x11 {
            "Pin to screen edge"
        } else {
            "Edge pinning requires X11"
        })
        .visible(is_x11)
        .build();
    pin_btn.update_property(&[gtk::accessible::Property::Label("Pin shelf to screen edge")]);
    pin_btn.add_css_class("flat");
    header.pack_end(&pin_btn);

    // Clear button
    let clear_btn = gtk::Button::builder()
        .icon_name("entropy-trash-symbolic")
        .tooltip_text("Clear all items")
        .build();
    clear_btn.update_property(&[gtk::accessible::Property::Label("Clear shelf")]);
    clear_btn.add_css_class("flat");
    header.pack_end(&clear_btn);

    window.set_titlebar(Some(&header));

    // ── Scrollable list ─────────────────────────────────
    let list_box = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list_box.add_css_class("boxed-list");

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&list_box)
        .build();

    window.set_child(Some(&scrolled));

    // ── State ───────────────────────────────────────────
    let mut state = ShelfState {
        window: window.clone(),
        list_box: list_box.clone(),
        paths: Vec::new(),
        pin: PinEdge::None,
        count_label: count_label.clone(),
        drag_all_btn: drag_all_btn.clone(),
    };

    // Populate initial items.
    append_paths(&mut state, initial_paths);
    update_header(&state);

    // ── Drop target: accept FileList drops ──────────────
    let drop_target = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
    drop_target.connect_drop(move |_, value, _, _| {
        let Ok(file_list) = value.get::<gdk::FileList>() else {
            return false;
        };
        if file_list.files().len() > MAX_SHELF_ITEMS {
            return false;
        }
        let Some(paths) = file_list
            .files()
            .iter()
            .map(|f| f.path())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        show(&paths).is_ok()
    });
    scrolled.add_controller(drop_target);

    // ── Drag source on drag-all button ──────────────────
    install_drag_all(&state);

    // ── Clear button ────────────────────────────────────
    clear_btn.connect_clicked(move |_| {
        SHELF.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                clear_shelf(state);
            }
        });
    });

    // ── Pin button (cycles None → Left → Right → None) ─
    {
        let win = window.clone();
        pin_btn.connect_clicked(move |btn| {
            SHELF.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.pin = match state.pin {
                        PinEdge::None => PinEdge::Left,
                        PinEdge::Left => PinEdge::Right,
                        PinEdge::Right => PinEdge::None,
                    };
                    let tooltip = match state.pin {
                        PinEdge::None => "Pin to screen edge",
                        PinEdge::Left => "Pinned left — click to pin right",
                        PinEdge::Right => "Pinned right — click to unpin",
                    };
                    btn.set_tooltip_text(Some(tooltip));
                    if let Err(error) = apply_pin(state.pin, &win) {
                        state.pin = PinEdge::None;
                        btn.set_tooltip_text(Some(&format!("Could not pin shelf: {error}")));
                    }
                }
            });
        });
    }

    // ── Cleanup on destroy ──────────────────────────────
    window.connect_destroy(|_| {
        SHELF.with(|cell| {
            cell.borrow_mut().take();
        });
    });

    state
}

// ── Item row construction ──────────────────────────────────

fn build_item_row(path: &Path) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .margin_start(8)
        .margin_end(4)
        .margin_top(4)
        .margin_bottom(4)
        .build();

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let label = gtk::Label::builder()
        .label(&name)
        .tooltip_text(path.display().to_string())
        .hexpand(true)
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();

    let remove_btn = gtk::Button::builder()
        .icon_name("entropy-close-symbolic")
        .tooltip_text("Remove from shelf")
        .build();
    remove_btn.update_property(&[gtk::accessible::Property::Label(&format!(
        "Remove {name} from shelf"
    ))]);
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");

    row.append(&label);
    row.append(&remove_btn);

    // Per-item drag source: Copy-only single-file FileList.
    let drag_source = gtk::DragSource::builder()
        .actions(gdk::DragAction::COPY)
        .build();
    let drag_path = path.to_path_buf();
    drag_source.connect_prepare(move |_, _, _| {
        let files = export_files(std::slice::from_ref(&drag_path)).ok()?;
        let file_list = gdk::FileList::from_array(&files);
        Some(gdk::ContentProvider::for_value(&file_list.to_value()))
    });
    row.add_controller(drag_source);

    // Remove button: remove this path from the shelf.
    let remove_path = path.to_path_buf();
    remove_btn.connect_clicked(move |_| {
        let rp = remove_path.clone();
        SHELF.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                remove_item(state, &rp);
            }
        });
    });

    row
}

// ── Helpers ────────────────────────────────────────────────

fn append_paths(state: &mut ShelfState, paths: &[PathBuf]) {
    for path in paths {
        let row = build_item_row(path);
        state.list_box.append(&row);
        state.paths.push(path.clone());
    }
}

fn remove_item(state: &mut ShelfState, path: &Path) {
    if let Some(idx) = state.paths.iter().position(|p| p == path) {
        state.paths.remove(idx);
        // GTK ListBox rows are 0-indexed; remove the row widget.
        if let Some(row) = state.list_box.row_at_index(idx as i32) {
            state.list_box.remove(&row);
        }
        update_header(state);
        install_drag_all(state);
    }
}

fn clear_shelf(state: &mut ShelfState) {
    state.paths.clear();
    // Remove all rows.
    while let Some(row) = state.list_box.row_at_index(0) {
        state.list_box.remove(&row);
    }
    update_header(state);
    install_drag_all(state);
}

fn update_header(state: &ShelfState) {
    let n = state.paths.len();
    let text = if n == 0 {
        "Shelf (empty)".to_string()
    } else {
        format!("Shelf ({n})")
    };
    state.count_label.set_label(&text);
    state.drag_all_btn.set_sensitive(n > 0);
}

/// Installs (or replaces) the drag source on the "Drag all" button so it
/// always reflects the current shelf contents.
fn install_drag_all(state: &ShelfState) {
    // Remove any existing drag controller.
    let controllers: Vec<_> = state
        .drag_all_btn
        .observe_controllers()
        .into_iter()
        .filter_map(|c| c.ok())
        .filter_map(|c| c.downcast::<gtk::DragSource>().ok())
        .collect();
    for c in controllers {
        state.drag_all_btn.remove_controller(&c);
    }

    if state.paths.is_empty() {
        return;
    }

    let drag_source = gtk::DragSource::builder()
        .actions(gdk::DragAction::COPY)
        .build();
    drag_source.connect_prepare(move |_, _, _| {
        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref()?;
            let files = export_files(&state.paths).ok()?;
            let list = gdk::FileList::from_array(&files);
            Some(gdk::ContentProvider::for_value(&list.to_value()))
        })
    });
    state.drag_all_btn.add_controller(drag_source);
}

/// Reject the whole selection on an unsafe path or quota violation.
fn validated_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if paths.len() > MAX_SHELF_ITEMS {
        return Err(format!("The shelf holds at most {MAX_SHELF_ITEMS} items"));
    }
    crate::desktop_trigger::xdnd::validate_local_paths(paths).map_err(|e| e.to_string())
}

fn new_paths(existing: &[PathBuf], incoming: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut additions = Vec::new();
    for path in incoming {
        if !existing.contains(path) && !additions.contains(path) {
            additions.push(path.clone());
        }
    }
    if existing.len() + additions.len() > MAX_SHELF_ITEMS {
        return Err(format!(
            "The shelf holds at most {MAX_SHELF_ITEMS} items; remove items first"
        ));
    }
    Ok(additions)
}

/// Cached paths may have changed since collection. Both single-item and Drag All
/// recheck every ancestor immediately before exporting; never omit failed items.
fn export_files(paths: &[PathBuf]) -> Result<Vec<gio::File>, String> {
    Ok(validated_paths(paths)?
        .iter()
        .map(gio::File::for_path)
        .collect())
}

/// Detect whether the current session is X11 (GDK_BACKEND=x11 or
/// `GdkX11Display`).
fn is_x11_session() -> bool {
    gdk::Display::default()
        .map(|d| d.type_().name() == "GdkX11Display")
        .unwrap_or(false)
}

/// Position the shelf at an X11 screen edge, reporting unavailable placement.
fn apply_pin(pin: PinEdge, window: &gtk::Window) -> Result<(), String> {
    if pin == PinEdge::None {
        return Ok(());
    }
    if !is_x11_session() {
        return Err("Edge placement requires X11".into());
    }
    let x11 = crate::desktop_trigger::x11::X11Client::connect().map_err(|e| e.to_string())?;

    // Find the shelf window by PID + title.
    let xid = x11
        .find_window_by_pid_and_title(Some(std::process::id()), "Entropy Shelf")
        .map_err(|e| e.to_string())?
        .ok_or("Shelf window is not mapped")?;

    // Read root (screen) geometry for the screen the connection was opened on.
    let screen = x11.connection().setup().roots.get(x11.screen_num());
    let screen = screen.ok_or("X11 screen is unavailable")?;
    let screen_w = screen.width_in_pixels as i32;
    let screen_h = screen.height_in_pixels as i32;

    let win_w = window.width().max(SHELF_WIDTH) as u32;
    let win_h = window.height().max(SHELF_MIN_HEIGHT) as u32;

    let x = match pin {
        PinEdge::Left => 0,
        PinEdge::Right => (screen_w - win_w as i32).max(0),
        PinEdge::None => return Ok(()),
    };
    let y = (screen_h as u32).saturating_sub(win_h) / 2;

    x11.configure_window_position_and_size(xid, x, y as i32, win_w, win_h)
        .map_err(|e| e.to_string())
}

// ── GTK 4 compat shim ─────────────────────────────────────

/// GTK 4 does not expose `set_type_hint` directly. On X11 we set
/// `_NET_WM_WINDOW_TYPE_UTILITY` after realisation via x11rb. On Wayland the
/// window is a regular top-level; the compositor decides stacking.
trait TypeHintCompat {
    fn set_type_hint_compat(&self);
}

impl TypeHintCompat for gtk::Window {
    fn set_type_hint_compat(&self) {
        if !is_x11_session() {
            return;
        }
        // After the surface is realised, apply the X11 property.
        self.connect_realize(move |_| {
            let Ok(x11) = crate::desktop_trigger::x11::X11Client::connect() else {
                return;
            };
            let Ok(Some(xid)) =
                x11.find_window_by_pid_and_title(Some(std::process::id()), "Entropy Shelf")
            else {
                // Window not yet in client list; try after a short delay.
                let x11_retry = move || -> glib::ControlFlow {
                    let Ok(x11) = crate::desktop_trigger::x11::X11Client::connect() else {
                        return glib::ControlFlow::Break;
                    };
                    if let Ok(Some(xid)) =
                        x11.find_window_by_pid_and_title(Some(std::process::id()), "Entropy Shelf")
                    {
                        let _ = set_utility_type(&x11, xid);
                    }
                    glib::ControlFlow::Break
                };
                glib::timeout_add_local_once(std::time::Duration::from_millis(50), move || {
                    x11_retry();
                });
                return;
            };
            let _ = set_utility_type(&x11, xid);
        });
    }
}

fn set_utility_type(
    x11: &crate::desktop_trigger::x11::X11Client,
    xid: x11rb::protocol::xproto::Window,
) -> Result<(), crate::desktop_trigger::x11::X11Error> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, PropMode};

    // Set _NET_WM_WINDOW_TYPE = UTILITY.
    let type_atom = x11.atoms().net_wm_window_type;
    let utility_atom = x11.atoms().net_wm_window_type_utility;
    let data = utility_atom.to_ne_bytes();
    x11.connection()
        .change_property(
            PropMode::REPLACE,
            xid,
            type_atom,
            u32::from(AtomEnum::ATOM),
            32,
            1,
            &data,
        )?
        .check()?;

    // Set _NET_WM_STATE: above + skip_taskbar + skip_pager.
    let state_atom = x11.atoms().net_wm_state;
    let above = x11.atoms().net_wm_state_above;
    let skip_tb = x11.atoms().net_wm_state_skip_taskbar;
    let skip_pg = x11.atoms().net_wm_state_skip_pager;
    let state_data: Vec<u8> = [above, skip_tb, skip_pg]
        .iter()
        .flat_map(|a| a.to_ne_bytes())
        .collect();
    x11.connection()
        .change_property(
            PropMode::REPLACE,
            xid,
            state_atom,
            u32::from(AtomEnum::ATOM),
            32,
            3,
            &state_data,
        )?
        .check()?;

    x11.connection().flush()?;
    Ok(())
}

// ── Tests ──────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_paths() {
        // Relative
        assert!(validated_paths(&[PathBuf::from("foo/bar")]).is_err());
        // Root itself
        assert!(validated_paths(&[PathBuf::from("/")]).is_err());
        // Parent traversal
        assert!(validated_paths(&[PathBuf::from("/tmp/../etc/passwd")]).is_err());
    }

    #[test]
    fn rejects_entire_mixed_selection() {
        let directory = tempfile::tempdir().unwrap();
        let safe = directory.path().join("safe");
        std::fs::write(&safe, b"safe").unwrap();
        assert!(validated_paths(&[safe.clone(), directory.path().join("missing")]).is_err());
        assert!(export_files(&[safe, directory.path().join("missing")]).is_err());
    }

    #[test]
    fn cached_drag_rejects_symlinked_ancestor() {
        let directory = tempfile::tempdir().unwrap();
        let collected = directory.path().join("collection");
        let elsewhere = directory.path().join("elsewhere");
        std::fs::create_dir(&collected).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let cached = collected.join("report.txt");
        let safe = directory.path().join("safe.txt");
        std::fs::write(&cached, b"selected").unwrap();
        std::fs::write(elsewhere.join("report.txt"), b"private").unwrap();
        std::fs::write(&safe, b"safe").unwrap();
        assert!(export_files(std::slice::from_ref(&cached)).is_ok());
        std::fs::rename(&collected, directory.path().join("original")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &collected).unwrap();
        assert!(export_files(std::slice::from_ref(&cached)).is_err());
        assert!(export_files(&[safe, cached]).is_err());
    }

    #[test]
    fn capacity_rejection_does_not_truncate_or_mutate_selection() {
        let existing: Vec<_> = (0..MAX_SHELF_ITEMS)
            .map(|i| PathBuf::from(format!("/item-{i}")))
            .collect();
        let incoming = vec![PathBuf::from("/new-item")];
        assert!(new_paths(&existing, &incoming).is_err());
        assert_eq!(existing.len(), MAX_SHELF_ITEMS);
        assert_eq!(incoming, vec![PathBuf::from("/new-item")]);
        assert!(new_paths(&existing, &existing).unwrap().is_empty());
    }

    #[test]
    fn drag_preserves_non_utf8_path_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join(std::ffi::OsString::from_vec(b"name-\xff #".to_vec()));
        std::fs::write(&path, b"original").unwrap();
        let files = export_files(std::slice::from_ref(&path)).unwrap();
        assert_eq!(files[0].path().unwrap(), path);
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }

    /// GTK smoke test for the floating shelf.
    ///
    /// Run under Xvfb:
    /// ```sh
    /// xvfb-run -a cargo test -p entropy-app floating_shelf_smoke_gtk -- --ignored --nocapture
    /// ```
    ///
    /// Creates temporary files, opens the shelf, verifies the window is
    /// realised and lists the expected item count, then quits after a short
    /// timeout.
    #[test]
    #[ignore]
    fn floating_shelf_smoke_gtk() {
        gtk::init().expect("GTK init");

        // Create real temp files for the shelf to accept.
        let dir = tempfile::tempdir().expect("tempdir");
        let file_a = dir.path().join("alpha.txt");
        let file_b = dir.path().join("bravo.png");
        std::fs::write(&file_a, "a").unwrap();
        std::fs::write(&file_b, "b").unwrap();

        let paths = vec![file_a.clone(), file_b.clone()];
        show(&paths).unwrap();

        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().expect("shelf must be created");
            assert_eq!(state.paths.len(), 2, "shelf should have 2 items");
            assert!(
                state.window.title().as_deref() == Some("Entropy Shelf"),
                "window title"
            );
        });

        // Append the same paths again — should not duplicate.
        show(&paths).unwrap();
        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            assert_eq!(state.paths.len(), 2, "duplicates rejected");
        });

        // Append a third path.
        let file_c = dir.path().join("charlie.pdf");
        std::fs::write(&file_c, "c").unwrap();
        show(&[file_c]).unwrap();
        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            assert_eq!(state.paths.len(), 3, "third item appended");
        });
        let context = glib::MainContext::default();
        for _ in 0..20 {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let (window, drag_button) = SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            (state.window.clone(), state.drag_all_btn.clone())
        });
        assert!(window.is_mapped());
        let drag = drag_button
            .observe_controllers()
            .into_iter()
            .filter_map(Result::ok)
            .find_map(|c| c.downcast::<gtk::DragSource>().ok())
            .unwrap();
        let provider = drag
            .emit_by_name::<Option<gdk::ContentProvider>>("prepare", &[&0.0_f64, &0.0_f64])
            .unwrap();
        let list = provider
            .value(gdk::FileList::static_type())
            .unwrap()
            .get::<gdk::FileList>()
            .unwrap();
        assert_eq!(
            list.files()
                .iter()
                .filter_map(|f| f.path())
                .collect::<Vec<_>>(),
            vec![
                file_a.clone(),
                file_b.clone(),
                dir.path().join("charlie.pdf")
            ]
        );
        crate::file_actions::copy(&[file_a.clone(), file_b.clone()]).unwrap();
        let clipboard = gdk::Display::default().unwrap().clipboard();
        let copied = context
            .block_on(
                clipboard.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT),
            )
            .unwrap()
            .get::<gdk::FileList>()
            .unwrap();
        assert_eq!(
            copied
                .files()
                .iter()
                .filter_map(|f| f.path())
                .collect::<Vec<_>>(),
            vec![file_a.clone(), file_b.clone()]
        );
        fn read_clipboard_bytes(
            context: &glib::MainContext,
            clipboard: &gdk::Clipboard,
            mime: &str,
        ) -> Vec<u8> {
            context.block_on(async {
                let (stream, actual) = clipboard
                    .read_future(&[mime], glib::Priority::DEFAULT)
                    .await
                    .unwrap();
                assert_eq!(actual.as_str(), mime);
                let mut result = Vec::new();
                loop {
                    let chunk = stream
                        .read_bytes_future(4096, glib::Priority::DEFAULT)
                        .await
                        .unwrap();
                    if chunk.is_empty() {
                        break;
                    }
                    result.extend_from_slice(chunk.as_ref());
                }
                result
            })
        }
        let uris = [
            gio::File::for_path(&file_a).uri(),
            gio::File::for_path(&file_b).uri(),
        ];
        assert_eq!(
            read_clipboard_bytes(&context, &clipboard, "x-special/gnome-copied-files"),
            format!("copy\n{}\n{}", uris[0], uris[1]).as_bytes()
        );
        assert_eq!(
            read_clipboard_bytes(&context, &clipboard, "application/x-kde-cutselection"),
            b"0"
        );
        assert_eq!(
            read_clipboard_bytes(&context, &clipboard, "text/uri-list"),
            format!("{}\r\n{}\r\n", uris[0], uris[1]).as_bytes()
        );
        use std::os::unix::ffi::OsStringExt;
        let byte_path = dir
            .path()
            .join(std::ffi::OsString::from_vec(b"bytes-\xff #%.txt".to_vec()));
        std::fs::write(&byte_path, b"byte path source").unwrap();
        crate::file_actions::copy(std::slice::from_ref(&byte_path)).unwrap();
        let raw_uris = read_clipboard_bytes(&context, &clipboard, "text/uri-list");
        let raw_uris = std::str::from_utf8(&raw_uris).unwrap();
        assert_eq!(
            crate::desktop_trigger::xdnd::parse_and_validate_uri_list(raw_uris).unwrap(),
            vec![byte_path.clone()]
        );
        crate::file_actions::copy_paths(&[byte_path.clone(), file_b.clone()]).unwrap();
        use std::os::unix::ffi::OsStrExt;
        let mut expected = byte_path.as_os_str().as_bytes().to_vec();
        expected.push(b'\n');
        expected.extend_from_slice(file_b.as_os_str().as_bytes());
        assert_eq!(
            read_clipboard_bytes(&context, &clipboard, "text/plain"),
            expected
        );
        assert_eq!(std::fs::read(byte_path).unwrap(), b"byte path source");
        println!(
            "GTK smoke: shelf mapped; appended selection exported in Copy-only drag; clipboard FileList read back"
        );

        // Verify drag-all button has a DragSource controller.
        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            let has_drag = state
                .drag_all_btn
                .observe_controllers()
                .into_iter()
                .filter_map(|c| c.ok())
                .any(|c| c.downcast::<gtk::DragSource>().is_ok());
            assert!(has_drag, "drag-all button must have a DragSource");
        });

        // Remove one item.
        let remove_button = SHELF.with(|cell| {
            let state = cell.borrow();
            state
                .as_ref()
                .unwrap()
                .list_box
                .row_at_index(0)
                .unwrap()
                .child()
                .unwrap()
                .last_child()
                .unwrap()
                .downcast::<gtk::Button>()
                .unwrap()
        });
        remove_button.emit_clicked();
        assert_eq!(std::fs::read(&file_a).unwrap(), b"a");
        if is_x11_session() {
            apply_pin(PinEdge::Left, &window).expect("left pin");
            apply_pin(PinEdge::Right, &window).expect("right pin");
            println!("GTK smoke: X11 left/right shelf placement requests accepted");
        }
        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            assert_eq!(state.paths.len(), 2, "one item removed");
        });

        // Clear all.
        SHELF.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                clear_shelf(state);
            }
        });
        SHELF.with(|cell| {
            let state = cell.borrow();
            let state = state.as_ref().unwrap();
            assert_eq!(state.paths.len(), 0, "shelf cleared");
            assert_eq!(
                state.count_label.label().as_str(),
                "Shelf (empty)",
                "header shows empty"
            );
        });

        // Auto-quit after a short pump so the test does not hang.
        let main_loop = glib::MainLoop::new(None, false);
        let ml = main_loop.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(200), move || {
            ml.quit();
        });
        main_loop.run();

        // Cleanup: destroy the window to reset the thread-local.
        let window = SHELF.with(|cell| cell.borrow().as_ref().unwrap().window.clone());
        window.destroy();
    }
}
