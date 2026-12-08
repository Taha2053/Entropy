// SPDX-License-Identifier: AGPL-3.0-or-later

use entropy_core::wayland_input::{AppCommand, MAX_LINE_LEN, parse_app_command};
use std::{
    env,
    io::{self, BufReader, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::{UnixListener, UnixStream},
    },
    sync::mpsc::SyncSender,
    thread,
};

use super::Message;

pub(super) fn activated_listener() -> io::Result<UnixListener> {
    const LISTEN_FD: libc::c_int = 3;
    let pid = env::var("LISTEN_PID").ok().and_then(|pid| pid.parse().ok());
    if pid != Some(std::process::id()) || env::var("LISTEN_FDS").as_deref() != Ok("1") {
        return Err(io::Error::other(
            "entropy-input requires systemd socket activation",
        ));
    }
    // SAFETY: fcntl verifies that the activation descriptor is open and
    // marks it close-on-exec before handing its ownership to UnixListener.
    if unsafe { libc::fcntl(LISTEN_FD, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: systemd transfers ownership of its sole listening descriptor.
    Ok(unsafe { UnixListener::from_raw_fd(LISTEN_FD) })
}

pub(super) fn accept(listener: UnixListener, tx: &SyncSender<Message>) -> io::Result<()> {
    loop {
        let (stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if tx.send(Message::Client(stream)).is_err() {
            return Ok(());
        }
    }
}

pub(super) fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: stream is open, and peer and len are writable and the expected size.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut len,
        )
    };
    (result == 0 && len as usize == size_of::<libc::ucred>()).then_some(peer.uid)
}

pub(super) fn peer_connected(stream: &UnixStream) -> bool {
    let mut peer = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: peer is writable and stream is open.
    unsafe { libc::poll(&raw mut peer, 1, 0) == 0 }
}

pub(super) fn send_frame(stream: &UnixStream, frame: &[u8]) -> bool {
    // SAFETY: stream and frame are live for the duration of the call.
    let written = unsafe {
        libc::send(
            stream.as_raw_fd(),
            frame.as_ptr().cast(),
            frame.len(),
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    // Frames are small; drop a slow client instead of blocking seat checks.
    written == frame.len() as isize
}

pub(super) fn read_client(stream: UnixStream, id: u64, tx: SyncSender<Message>) -> io::Result<()> {
    thread::Builder::new()
        .name("input-config".into())
        .spawn(move || {
            let mut reader = BufReader::with_capacity(256, stream);
            let mut line = [0; MAX_LINE_LEN + 2];
            let mut len = 0;
            while reader.read_exact(&mut line[len..len + 1]).is_ok() {
                len += 1;
                if line[len - 1] == b'\n' {
                    let command = std::str::from_utf8(&line[..len])
                        .ok()
                        .and_then(|line| parse_app_command(line).ok());
                    let Some(AppCommand::Config { drag_threshold_px }) = command else {
                        break;
                    };
                    if tx
                        .send(Message::Config {
                            id,
                            drag_threshold_px,
                        })
                        .is_err()
                    {
                        return;
                    }
                    len = 0;
                } else if len == line.len() {
                    break;
                }
            }
            let _ = tx.send(Message::ClientGone(id));
        })?;
    Ok(())
}
