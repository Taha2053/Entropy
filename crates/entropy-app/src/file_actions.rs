// SPDX-License-Identifier: AGPL-3.0-or-later
//! Desktop integrations; processing engines never resolve through these paths.
use adw::prelude::*;
use gtk::{gdk, gio, glib};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

struct ClipboardOwnership {
    _hold: gio::ApplicationHoldGuard,
    changed: glib::SignalHandlerId,
}

thread_local! {
    static CLIPBOARD_HOLD: std::cell::RefCell<Option<ClipboardOwnership>> = const { std::cell::RefCell::new(None) };
}

fn validate(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() || paths.len() > 500 {
        return Err("Select between 1 and 500 local items".into());
    }
    crate::desktop_trigger::paths::validate_local_paths(paths).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn copy(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let display = gdk::Display::default().ok_or("No desktop clipboard is available")?;
    let files: Vec<_> = paths.iter().map(gio::File::for_path).collect();
    let list = gdk::FileList::from_array(&files);
    let uris = files
        .iter()
        .map(|f| f.uri().to_string())
        .collect::<Vec<_>>();
    // GDK's Windows clipboard publishes the FileList and `text/uri-list` as
    // CF_HDROP, which is what Explorer pastes. Explorer treats a missing
    // "Preferred DropEffect" as Copy, so Cut can never be offered.
    #[allow(unused_mut)]
    let mut providers = vec![
        gdk::ContentProvider::for_value(&list.to_value()),
        gdk::ContentProvider::for_bytes(
            "text/uri-list",
            &glib::Bytes::from_owned(format!("{}\r\n", uris.join("\r\n")).into_bytes()),
        ),
    ];
    #[cfg(unix)]
    {
        let copied = format!("copy\n{}", uris.join("\n"));
        providers.push(gdk::ContentProvider::for_bytes(
            "x-special/gnome-copied-files",
            &glib::Bytes::from_owned(copied.into_bytes()),
        ));
        // KDE interprets "0" as Copy and "1" as Cut. Never offer Cut.
        providers.push(gdk::ContentProvider::for_bytes(
            "application/x-kde-cutselection",
            &glib::Bytes::from_static(b"0"),
        ));
    }
    display
        .clipboard()
        .set_content(Some(&gdk::ContentProvider::new_union(&providers)))
        .map_err(|e| e.to_string())?;
    hold_clipboard(&display.clipboard());
    Ok(())
}

pub(crate) fn copy_paths(paths: &[PathBuf]) -> Result<(), String> {
    validate(paths)?;
    let bytes = path_list_bytes(paths);
    let mut providers = Vec::new();
    // Do not label arbitrary Unix path bytes as UTF-8 or replace them with U+FFFD.
    if let Ok(text) = std::str::from_utf8(&bytes) {
        providers.push(gdk::ContentProvider::for_value(&text.to_value()));
    } else if cfg!(windows) {
        // The Windows clipboard carries UTF-16 text only; a path with unpaired
        // surrogates cannot be represented without substitution.
        return Err("A selected path cannot be copied as text without changing it".into());
    }
    providers.push(gdk::ContentProvider::for_bytes(
        "text/plain",
        &glib::Bytes::from_owned(bytes),
    ));
    let display = gdk::Display::default().ok_or("No desktop clipboard is available")?;
    display
        .clipboard()
        .set_content(Some(&gdk::ContentProvider::new_union(&providers)))
        .map_err(|e| e.to_string())?;
    hold_clipboard(&display.clipboard());
    Ok(())
}

/// The path's native bytes: raw Unix bytes, or Windows WTF-8 (UTF-8 unless a
/// path holds unpaired surrogates).
fn path_bytes(path: &Path) -> &[u8] {
    #[cfg(unix)]
    {
        path.as_os_str().as_bytes()
    }
    #[cfg(windows)]
    {
        path.as_os_str().as_encoded_bytes()
    }
}

fn path_list_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let capacity = paths
        .iter()
        .map(|path| path_bytes(path).len())
        .sum::<usize>()
        + paths.len().saturating_sub(1);
    let mut bytes = Vec::with_capacity(capacity);
    for (index, path) in paths.iter().enumerate() {
        if index != 0 {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(path_bytes(path));
    }
    bytes
}

fn hold_clipboard(clipboard: &gdk::Clipboard) {
    if let Some(application) = gio::Application::default() {
        CLIPBOARD_HOLD.with(|hold| {
            if hold.borrow().is_none() {
                let changed = clipboard.connect_changed(|clipboard| {
                    if !clipboard.is_local() {
                        CLIPBOARD_HOLD.with(|hold| {
                            if let Some(ownership) = hold.borrow_mut().take() {
                                clipboard.disconnect(ownership.changed);
                            }
                        });
                    }
                });
                *hold.borrow_mut() = Some(ClipboardOwnership {
                    _hold: application.hold(),
                    changed,
                });
            }
        });
    }
}

/// GTK side of native sharing: main-thread dispatch and, on Windows, the
/// owner window of the share sheet.
struct GtkShareHost;

impl entropy_desktop::share::ShareHost for GtkShareHost {
    fn run_on_ui_thread(&self, task: Box<dyn FnOnce() + Send>) {
        glib::MainContext::default().invoke(task);
    }

    fn owner_window(&self) -> Option<isize> {
        #[cfg(windows)]
        {
            share_window_handle()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

pub(crate) use entropy_desktop::share::{bluetooth_send_available, share_available};

/// Opens the platform's share surface for `paths` (UI thread). The receiver
/// reports when the Bluetooth picker finished (Linux) or the share sheet was
/// shown (Windows), or why it could not be.
pub(crate) fn share(
    paths: &[PathBuf],
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, String> {
    entropy_desktop::share::share(paths, std::sync::Arc::new(GtkShareHost))
}

#[cfg(windows)]
pub(crate) use entropy_desktop::share::BluetoothEvent;

/// Direct OBEX Object Push to a paired phone (Windows only; UI thread).
#[cfg(windows)]
pub(crate) fn send_bluetooth(
    paths: &[PathBuf],
) -> Result<std::sync::mpsc::Receiver<BluetoothEvent>, String> {
    entropy_desktop::share::send_bluetooth(paths, std::sync::Arc::new(GtkShareHost))
}

/// HWND (as an integer so it can cross threads) of the Entropy window the
/// share sheet attaches to: the active window, then any visible one, then any
/// realized one.
#[cfg(windows)]
fn share_window_handle() -> Option<isize> {
    let application = gio::Application::default()?
        .downcast::<gtk::Application>()
        .ok()?;
    let windows = application.windows();
    let ordered = application
        .active_window()
        .into_iter()
        .chain(windows.iter().filter(|window| window.is_visible()).cloned())
        .chain(windows.iter().cloned());
    ordered.into_iter().find_map(|window| {
        let surface = window
            .surface()?
            .downcast::<gdk4_win32::Win32Surface>()
            .ok()?;
        Some(surface.handle().0 as isize)
    })
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;

    #[cfg(unix)]
    #[test]
    fn copy_path_keeps_newlines_and_non_utf8_bytes_without_substitution() {
        let directory = tempfile::tempdir().unwrap();
        let paths = [
            directory
                .path()
                .join(std::ffi::OsString::from_vec(b"raw-\xff".to_vec())),
            directory.path().join("replacement-\u{fffd}"),
            directory.path().join("space # percent% newline\n.txt"),
        ];
        for path in &paths {
            std::fs::write(path, b"original").unwrap();
        }
        validate(&paths).unwrap();
        let expected = paths
            .iter()
            .map(|p| p.as_os_str().as_bytes())
            .collect::<Vec<_>>()
            .join(&b'\n');
        assert_eq!(path_list_bytes(&paths), expected);
        assert!(path_list_bytes(&paths).contains(&0xff));
        for path in paths {
            let file = gio::File::for_path(&path);
            let uri = file.uri();
            let restored = crate::desktop_trigger::paths::parse_local_file_uri(&uri).unwrap();
            assert_eq!(restored, path);
            assert_eq!(std::fs::read(path).unwrap(), b"original");
        }
    }

    #[cfg(unix)]
    #[test]
    fn desktop_actions_reject_ancestor_substitution_and_special_files() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        let target = directory.path().join("target");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        let path = source.join("document");
        std::fs::write(&path, b"original").unwrap();
        std::fs::write(target.join("document"), b"private").unwrap();
        validate(std::slice::from_ref(&path)).unwrap();
        std::fs::rename(&source, directory.path().join("saved")).unwrap();
        std::os::unix::fs::symlink(&target, &source).unwrap();
        assert!(validate(&[path]).is_err());
        let socket_path = directory.path().join("socket");
        let _socket = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        assert!(validate(&[socket_path]).is_err());
    }
}
