// SPDX-License-Identifier: AGPL-3.0-or-later
//! Event-driven client for the local Wayland input helper.

use entropy_core::wayland_input::{
    AppCommand, HelperEvent, MAX_LINE_LEN, PROTOCOL_VERSION, encode_app_command, parse_helper_event,
};
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

const RETRY_DELAY: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub enum ClientEvent {
    Connected,
    Event(HelperEvent),
    Disconnected,
}

struct Settings {
    threshold: AtomicU32,
    stopped: AtomicBool,
}

pub struct InputClientHandle {
    settings: Arc<Settings>,
    wake: Option<UnixStream>,
}

impl InputClientHandle {
    pub fn set_threshold(&self, px: u32) {
        let px = px.clamp(1, 256);
        if self.settings.threshold.swap(px, Ordering::Relaxed) != px
            && let Some(mut wake) = self.wake.as_ref()
        {
            // If the pipe is full, a wakeup is already pending. The worker
            // reads the latest threshold rather than queuing each setting.
            loop {
                match wake.write(b"!") {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
        }
    }

    pub fn stop(&self) {
        self.settings.stopped.store(true, Ordering::Relaxed);
        if let Some(wake) = &self.wake {
            let _ = wake.shutdown(Shutdown::Write);
        }
    }
}

impl Drop for InputClientHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn spawn_client(
    socket: PathBuf,
    drag_threshold_px: u32,
) -> (InputClientHandle, Receiver<ClientEvent>) {
    let (tx, rx) = mpsc::channel();
    let settings = Arc::new(Settings {
        threshold: AtomicU32::new(drag_threshold_px.clamp(1, 256)),
        stopped: AtomicBool::new(false),
    });
    let wake = (|| -> io::Result<_> {
        let (wake, control) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let worker_settings = Arc::clone(&settings);
        thread::Builder::new()
            .name("entropy-wayland-input".into())
            .spawn(move || run(&socket, control, &worker_settings, &tx))?;
        Ok(wake)
    })();
    let wake = match wake {
        Ok(wake) => Some(wake),
        Err(error) => {
            eprintln!("entropy: could not start the Wayland input client: {error}");
            None
        }
    };
    (InputClientHandle { settings, wake }, rx)
}

fn run(socket: &Path, mut control: UnixStream, settings: &Settings, tx: &Sender<ClientEvent>) {
    let mut warned = false;
    while !settings.stopped.load(Ordering::Relaxed) {
        if let Ok(mut stream) = UnixStream::connect(socket) {
            if tx.send(ClientEvent::Connected).is_err() {
                return;
            }
            let _ = read_connection(&mut stream, &mut control, settings, tx, &mut warned);
            if tx.send(ClientEvent::Disconnected).is_err() {
                return;
            }
        }
        if !wait_to_retry(&mut control, settings) {
            return;
        }
    }
}

fn read_connection(
    stream: &mut UnixStream,
    control: &mut UnixStream,
    settings: &Settings,
    tx: &Sender<ClientEvent>,
    warned: &mut bool,
) -> io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut threshold = settings.threshold.load(Ordering::Relaxed);
    send_config(stream, threshold)?;
    let mut frame = Frame::new();
    let mut greeted = false;
    let mut bytes = [0; 512];
    while !settings.stopped.load(Ordering::Relaxed) {
        let mut fds = [readable(control), readable(stream)];
        wait_ready(&mut fds, -1)?;
        if fds[0].revents != 0 {
            if !drain_wake(control)? || settings.stopped.load(Ordering::Relaxed) {
                break;
            }
            let next = settings.threshold.load(Ordering::Relaxed);
            if next != threshold {
                send_config(stream, next)?;
                threshold = next;
            }
        }
        if fds[1].revents == 0 {
            continue;
        }
        let len = match stream.read(&mut bytes) {
            Ok(0) => break,
            Ok(len) => len,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        for &byte in &bytes[..len] {
            let Some(line) = frame.push(byte) else {
                continue;
            };
            let event = match line.and_then(|line| parse_helper_event(line).ok()) {
                Some(HelperEvent::Hello { version }) if version != PROTOCOL_VERSION => {
                    warn_once(warned, "unsupported protocol version");
                    return Ok(());
                }
                Some(event @ HelperEvent::Hello { .. }) if !greeted => {
                    greeted = true;
                    event
                }
                Some(event) if greeted && !matches!(event, HelperEvent::Hello { .. }) => event,
                _ => {
                    warn_once(warned, "invalid protocol frame");
                    continue;
                }
            };
            if tx.send(ClientEvent::Event(event)).is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn warn_once(warned: &mut bool, reason: &str) {
    if !*warned {
        eprintln!("entropy: Wayland input helper: {reason}");
        *warned = true;
    }
}

fn send_config(stream: &mut UnixStream, drag_threshold_px: u32) -> io::Result<()> {
    stream.write_all(encode_app_command(&AppCommand::Config { drag_threshold_px }).as_bytes())
}

fn wait_to_retry(control: &mut UnixStream, settings: &Settings) -> bool {
    let deadline = Instant::now() + RETRY_DELAY;
    while !settings.stopped.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        // Round up to avoid a zero-timeout poll before the deadline.
        let millis = (deadline - now).as_nanos().div_ceil(1_000_000) as i32;
        let mut fds = [readable(control)];
        match wait_ready(&mut fds, millis) {
            Ok(()) if fds[0].revents == 0 => return true,
            Ok(()) if drain_wake(control).unwrap_or(false) => (),
            _ => return false,
        }
    }
    false
}

fn drain_wake(control: &mut UnixStream) -> io::Result<bool> {
    let mut bytes = [0; 256];
    loop {
        match control.read(&mut bytes) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => return result.map(|len| len != 0),
        }
    }
}

fn readable(stream: &UnixStream) -> libc::pollfd {
    libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

fn wait_ready(fds: &mut [libc::pollfd], timeout: i32) -> io::Result<()> {
    loop {
        // SAFETY: the slice is valid for the call and both streams outlive it.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) } >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

struct Frame {
    bytes: [u8; MAX_LINE_LEN + 1], // optional CR before LF
    len: usize,
    overflow: bool,
}

impl Frame {
    fn new() -> Self {
        Self {
            bytes: [0; MAX_LINE_LEN + 1],
            len: 0,
            overflow: false,
        }
    }

    // None: frame incomplete. Some(None): discarded frame; continue at the next LF.
    fn push(&mut self, byte: u8) -> Option<Option<&str>> {
        if byte == b'\n' {
            let overflow = std::mem::take(&mut self.overflow);
            let len = std::mem::take(&mut self.len);
            let line = &self.bytes[..len];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            return Some(if overflow || line.len() > MAX_LINE_LEN {
                None
            } else {
                std::str::from_utf8(line).ok()
            });
        }
        if self.len < self.bytes.len() {
            self.bytes[self.len] = byte;
            self.len += 1;
        } else {
            self.overflow = true;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Frame, MAX_LINE_LEN};

    #[test]
    fn framing_handles_split_and_adjacent_lines() {
        let mut frame = Frame::new();
        let mut lines = Vec::new();
        for chunk in [b"HELLO 1\r".as_slice(), b"\nDRA", b"G\nRELEASE\n"] {
            for &byte in chunk {
                if let Some(line) = frame.push(byte) {
                    lines.push(line.unwrap().to_owned());
                }
            }
        }
        assert_eq!(lines, ["HELLO 1", "DRAG", "RELEASE"]);
    }

    #[test]
    fn framing_discards_overlong_and_invalid_utf8_without_losing_next_line() {
        let mut frame = Frame::new();
        for _ in 0..MAX_LINE_LEN * 4 {
            assert_eq!(frame.push(b'x'), None);
        }
        assert_eq!(frame.push(b'\n'), Some(None));
        assert_eq!(frame.push(0xff), None);
        assert_eq!(frame.push(b'\n'), Some(None));
        for &byte in b"DRAG" {
            assert_eq!(frame.push(byte), None);
        }
        assert_eq!(frame.push(b'\n'), Some(Some("DRAG")));
    }

    #[test]
    fn framing_accepts_exact_limit_with_crlf_but_not_one_extra_byte() {
        let mut frame = Frame::new();
        for _ in 0..MAX_LINE_LEN {
            frame.push(b'x');
        }
        frame.push(b'\r');
        assert_eq!(frame.push(b'\n').flatten().unwrap().len(), MAX_LINE_LEN);
        for _ in 0..=MAX_LINE_LEN {
            frame.push(b'x');
        }
        assert_eq!(frame.push(b'\n'), Some(None));
    }
}
