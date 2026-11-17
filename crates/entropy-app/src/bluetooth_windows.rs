// SPDX-License-Identifier: AGPL-3.0-or-later
//! Windows Bluetooth transport for the Send via Bluetooth action: the system
//! device picker (filtered to phones offering OBEX Object Push), an RFCOMM
//! `StreamSocket`, and the platform-neutral OBEX client in `crate::obex`.
//!
//! The picker is shown from the UI thread; everything that blocks (waiting for
//! the choice, zipping folders, the transfer itself) runs on a worker thread
//! that reports through a channel the UI thread polls.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::glib;
use windows::Devices::Bluetooth::Rfcomm::{RfcommDeviceService, RfcommServiceId};
use windows::Devices::Enumeration::{DeviceInformation, DevicePicker};
use windows::Foundation::Rect;
use windows::Networking::Sockets::{SocketProtectionLevel, StreamSocket};
use windows::Storage::Streams::{DataReader, DataWriter, InputStreamOptions};
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, POINT};
use windows::Win32::UI::Shell::IInitializeWithWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, SW_SHOWNOACTIVATE, SetForegroundWindow,
    ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{HSTRING, Interface as _, w};

use super::windows_share::ComApartment;
use crate::obex::{Client, ObexError};

/// One transfer at a time.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Set on application shutdown: blocked socket calls are cancelled and the
/// OBEX client aborts at the next packet boundary.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// How long the user may take to choose a device.
const PICK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Connecting an RFCOMM link to a sleeping phone.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// One socket read or write. The phone may wait for the person to tap
/// Accept before it answers the first packet.
const IO_TIMEOUT: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_millis(200);

/// What the worker tells the UI thread, in order. `Finished` or `Dismissed`
/// always ends the stream.
pub(crate) enum BluetoothEvent {
    /// The person closed the picker without choosing a device.
    Dismissed,
    Connecting {
        device: String,
    },
    Progress {
        device: String,
        file: String,
        file_index: usize,
        file_count: usize,
        percent: u8,
    },
    /// Final outcome: a summary to show, or the reason nothing (more) was sent.
    Finished(Result<String, String>),
}

/// Aborts a running transfer (application shutdown).
pub(crate) fn cancel_bluetooth_send() {
    CANCEL.store(true, Ordering::Release);
}

/// Shows the device picker next to the pointer and sends `paths` to the chosen
/// phone. Must run on the UI thread. Folders are zipped first, as for the
/// other share paths.
pub(crate) fn send_bluetooth(paths: &[PathBuf]) -> Result<mpsc::Receiver<BluetoothEvent>, String> {
    super::validate(paths)?;
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return Err("A Bluetooth send is already active".into());
    }
    CANCEL.store(false, Ordering::Release);
    let pick = match start_picker() {
        Ok(pick) => pick,
        Err(error) => {
            ACTIVE.store(false, Ordering::Release);
            return Err(error);
        }
    };
    let paths = paths.to_vec();
    let (sender, receiver) = mpsc::channel();
    let anchor = pick.anchor;
    let spawned = std::thread::Builder::new()
        .name("entropy-bluetooth-send".to_string())
        .spawn({
            let sender = sender.clone();
            move || {
                let _apartment = ComApartment::enter();
                let event = run(&paths, pick, &sender);
                // The anchor window belongs to the UI thread.
                glib::MainContext::default().invoke(move || destroy_anchor(anchor));
                ACTIVE.store(false, Ordering::Release);
                let _ = sender.send(event);
            }
        });
    if let Err(error) = spawned {
        destroy_anchor(anchor);
        ACTIVE.store(false, Ordering::Release);
        return Err(format!("Could not start the Bluetooth transfer: {error}"));
    }
    Ok(receiver)
}

/// The shown picker: how to wait for the choice and how to abandon it.
struct PendingPick {
    wait: Box<dyn FnOnce() -> windows::core::Result<DeviceInformation> + Send>,
    cancel: Box<dyn Fn() + Send>,
    /// HWND (as an integer so it can cross threads) of the pointer anchor.
    anchor: isize,
}

fn start_picker() -> Result<PendingPick, String> {
    let anchor = create_anchor()?;
    let shown = (|| {
        let picker = DevicePicker::new()?;
        picker
            .Appearance()?
            .SetTitle(&HSTRING::from("Send via Bluetooth"))?;
        let selector = RfcommDeviceService::GetDeviceSelector(&RfcommServiceId::ObexObjectPush()?)?;
        picker
            .Filter()?
            .SupportedDeviceSelectors()?
            .Append(&selector)?;
        // A desktop process must tell the picker which window owns it.
        // SAFETY: `anchor` is a live window created on this thread.
        unsafe { picker.cast::<IInitializeWithWindow>()?.Initialize(anchor) }?;
        // The anchor is a 1x1 window at the pointer, so the picker opens there.
        let operation = picker.PickSingleDeviceAsync(Rect {
            X: 0.0,
            Y: 0.0,
            Width: 1.0,
            Height: 1.0,
        })?;
        let waiting = operation.clone();
        Ok::<_, windows::core::Error>(PendingPick {
            wait: Box::new(move || waiting.join()),
            cancel: Box::new(move || {
                let _ = operation.Cancel();
            }),
            anchor: anchor.0 as isize,
        })
    })();
    shown.map_err(|error| {
        destroy_anchor(anchor.0 as isize);
        format!("Could not show the Bluetooth device picker: {error}")
    })
}

/// A 1x1 tool window under the pointer: the picker's owner and placement
/// anchor. Entropy is a windowless daemon, so there may be no window of its
/// own to attach to.
fn create_anchor() -> Result<HWND, String> {
    let mut pointer = POINT::default();
    // SAFETY: `pointer` is a valid out slot.
    unsafe { GetCursorPos(&mut pointer) }
        .map_err(|e| format!("Could not read the pointer position: {e}"))?;
    // SAFETY: the predefined STATIC class needs no registration; the window is
    // created, shown, and destroyed on the UI thread only.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            w!("STATIC"),
            w!("Entropy"),
            WS_POPUP,
            pointer.x,
            pointer.y,
            1,
            1,
            None,
            None,
            None,
            None,
        )
    }
    .map_err(|e| format!("Could not prepare the Bluetooth device picker: {e}"))?;
    // SAFETY: `hwnd` was just created on this thread. Raising it is best
    // effort; the picker still opens if Windows refuses the focus change.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(hwnd)
}

fn destroy_anchor(anchor: isize) {
    // SAFETY: the window was created by `create_anchor` on the UI thread,
    // which is where this runs; a failure leaves a harmless 1x1 window that
    // dies with the process.
    unsafe {
        let _ = DestroyWindow(HWND(anchor as *mut core::ffi::c_void));
    }
}

/// Worker body: wait for the person's choice, then send.
fn run(
    paths: &[PathBuf],
    pick: PendingPick,
    events: &mpsc::Sender<BluetoothEvent>,
) -> BluetoothEvent {
    match await_blocking(pick.wait, pick.cancel, PICK_TIMEOUT) {
        Ok(device) => BluetoothEvent::Finished(send_to_device(paths, &device, events)),
        // A dismissed picker completes with no device, which surfaces as an
        // empty (S_OK) error.
        Err(error) if error.kind() == io::ErrorKind::NotFound => BluetoothEvent::Dismissed,
        Err(error) => {
            BluetoothEvent::Finished(Err(format!("The Bluetooth device picker failed: {error}")))
        }
    }
}

fn send_to_device(
    paths: &[PathBuf],
    device: &DeviceInformation,
    events: &mpsc::Sender<BluetoothEvent>,
) -> Result<String, String> {
    let name = device.Name().map(|n| n.to_string()).unwrap_or_default();
    let name = if name.is_empty() {
        "the phone".to_string()
    } else {
        name
    };
    let id = device
        .Id()
        .map_err(|e| format!("Could not read the chosen device: {e}"))?;
    let _ = events.send(BluetoothEvent::Connecting {
        device: name.clone(),
    });

    let staging = super::private_share_directory()?;
    let files = super::prepare_share(paths, staging.path())?;
    super::validate(&files)?;

    let service = open_service(&id, &name)?;
    let count = files.len();
    for (index, path) in files.iter().enumerate() {
        send_file(&service, path, &name, index, count, events).map_err(|error| {
            if index == 0 {
                error.to_string()
            } else {
                format!("Sent {index} of {count} files, then: {error}")
            }
        })?;
    }
    let _ = service.Close();
    Ok(match files.as_slice() {
        [only] => format!(
            "Sent {} to {name}",
            only.file_name().unwrap_or_default().to_string_lossy()
        ),
        _ => format!("Sent {count} files to {name}"),
    })
}

fn open_service(id: &HSTRING, device: &str) -> Result<RfcommDeviceService, String> {
    let unreachable = |detail: String| {
        format!(
            "Could not reach {device} over Bluetooth ({detail}). Check that it is paired, in range, and accepts Bluetooth file transfers"
        )
    };
    let operation = RfcommDeviceService::FromIdAsync(id).map_err(|e| unreachable(e.message()))?;
    let waiting = operation.clone();
    let service = await_blocking(
        move || waiting.join(),
        move || {
            let _ = operation.Cancel();
        },
        CONNECT_TIMEOUT,
    );
    match service {
        Ok(service) => Ok(service),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Err(format!(
            "Windows blocked Entropy from opening the Bluetooth file-transfer service on {device}. Use Share instead"
        )),
        Err(error) => Err(unreachable(error.to_string())),
    }
}

fn send_file(
    service: &RfcommDeviceService,
    path: &std::path::Path,
    device: &str,
    index: usize,
    count: usize,
    events: &mpsc::Sender<BluetoothEvent>,
) -> Result<(), ObexError> {
    let mut file = File::open(path).map_err(ObexError::Source)?;
    let metadata = file.metadata().map_err(ObexError::Source)?;
    if !metadata.is_file() {
        return Err(ObexError::Source(io::Error::other("not a regular file")));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut client = Client::connect(connect(service)?)?;
    let mut last_percent = None;
    let result = client.put(
        &name,
        metadata.len(),
        &mut file,
        &CANCEL,
        &mut |sent, total| {
            let percent = (sent * 100).checked_div(total).map_or(100, |p| p as u8);
            if last_percent != Some(percent) {
                last_percent = Some(percent);
                let _ = events.send(BluetoothEvent::Progress {
                    device: device.to_string(),
                    file: name.clone(),
                    file_index: index,
                    file_count: count,
                    percent,
                });
            }
        },
    );
    if result.is_ok() {
        // Phones often drop the link right after the push; the file is
        // already delivered, so a failed goodbye is not an error.
        let _ = client.disconnect();
    }
    result
}

/// An RFCOMM socket as blocking `Read + Write`.
struct SocketStream {
    socket: StreamSocket,
    reader: DataReader,
    writer: DataWriter,
}

impl Drop for SocketStream {
    fn drop(&mut self) {
        let _ = self.socket.Close();
    }
}

fn connect(service: &RfcommDeviceService) -> Result<SocketStream, ObexError> {
    let socket = StreamSocket::new().map_err(to_io)?;
    let connecting = socket
        .ConnectWithProtectionLevelAsync(
            &service.ConnectionHostName().map_err(to_io)?,
            &service.ConnectionServiceName().map_err(to_io)?,
            SocketProtectionLevel::BluetoothEncryptionAllowNullAuthentication,
        )
        .map_err(to_io)?;
    let waiting = connecting.clone();
    await_blocking(
        move || waiting.join(),
        move || {
            let _ = connecting.Cancel();
        },
        CONNECT_TIMEOUT,
    )?;
    let reader =
        DataReader::CreateDataReader(&socket.InputStream().map_err(to_io)?).map_err(to_io)?;
    // Return as soon as any bytes arrive rather than waiting for a full count.
    reader
        .SetInputStreamOptions(InputStreamOptions::Partial)
        .map_err(to_io)?;
    let writer =
        DataWriter::CreateDataWriter(&socket.OutputStream().map_err(to_io)?).map_err(to_io)?;
    Ok(SocketStream {
        socket,
        reader,
        writer,
    })
}

impl Read for SocketStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let count = buf.len().min(usize::from(u16::MAX)) as u32;
        let load = self.reader.LoadAsync(count).map_err(to_io)?;
        let waiting = load.clone();
        let loaded = await_blocking(
            move || waiting.join(),
            move || {
                let _ = load.Cancel();
            },
            IO_TIMEOUT,
        )? as usize;
        if loaded == 0 {
            // The peer closed the link.
            return Ok(0);
        }
        self.reader.ReadBytes(&mut buf[..loaded]).map_err(to_io)?;
        Ok(loaded)
    }
}

impl Write for SocketStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.WriteBytes(buf).map_err(to_io)?;
        let store = self.writer.StoreAsync().map_err(to_io)?;
        let waiting = store.clone();
        await_blocking(
            move || waiting.join(),
            move || {
                let _ = store.Cancel();
            },
            IO_TIMEOUT,
        )?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        // Every write is stored to the socket before it returns.
        Ok(())
    }
}

fn to_io(error: windows::core::Error) -> io::Error {
    let kind = if error.code() == E_ACCESSDENIED {
        io::ErrorKind::PermissionDenied
    } else if error.code().is_ok() {
        // `windows` reports a null result (a dismissed picker) as an empty error.
        io::ErrorKind::NotFound
    } else {
        io::ErrorKind::Other
    };
    io::Error::new(kind, error.message().trim().to_string())
}

/// Blocks until a WinRT operation finishes, `limit` passes, or the shutdown
/// flag is raised; the latter two cancel the operation. `join` blocks on a
/// helper thread, so the caller can keep checking the flag.
fn await_blocking<R: Send + 'static>(
    join: impl FnOnce() -> windows::core::Result<R> + Send + 'static,
    cancel: impl FnOnce(),
    limit: Duration,
) -> io::Result<R> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("entropy-bluetooth-wait".to_string())
        .spawn(move || {
            let _apartment = ComApartment::enter();
            let _ = sender.send(join());
        })?;
    let started = Instant::now();
    loop {
        match receiver.recv_timeout(POLL) {
            Ok(result) => return result.map_err(to_io),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if CANCEL.load(Ordering::Acquire) {
                    cancel();
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Transfer cancelled",
                    ));
                }
                if started.elapsed() > limit {
                    cancel();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The phone did not respond in time",
                    ));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("The Bluetooth wait was interrupted"));
            }
        }
    }
}
