// SPDX-License-Identifier: AGPL-3.0-or-later

use entropy_core::wayland_input::{AppCommand, MAX_LINE_LEN, parse_app_command, socket_path};
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufReader, Read},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::PathBuf,
    sync::mpsc::SyncSender,
    thread,
};

use super::Message;

pub(super) fn bind() -> io::Result<(UnixListener, File)> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let runtime = runtime.filter(|dir| dir.is_absolute()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR must be an absolute path",
        )
    })?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let runtime_info = fs::symlink_metadata(&runtime)?;
    if !runtime_info.is_dir() || runtime_info.uid() != uid || runtime_info.mode() & 0o777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "runtime directory is not private",
        ));
    }
    let path = socket_path(&runtime);
    let dir = path.parent().expect("socket_path includes a directory");
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    let info = lock.metadata()?;
    if info.uid() != uid || info.mode() & 0o777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "input socket directory is not private",
        ));
    }
    // Decide whether to remove a stale socket under a single-instance lock.
    // SAFETY: lock is a live file descriptor owned by this process.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == -1 {
        return Err(io::Error::last_os_error());
    }
    match fs::symlink_metadata(&path) {
        Ok(info) if info.file_type().is_socket() && info.uid() == uid => {
            match UnixStream::connect(&path) {
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(&path)?
                }
                Err(error) => return Err(error),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        "input socket is already active",
                    ));
                }
            }
        }
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "input socket path is not an owned socket",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    // SAFETY: bind runs before starting threads. Apply the mode atomically
    // rather than making the socket temporarily writable before chmod.
    let mask = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(path);
    // SAFETY: restore the mask captured in this single-threaded initialization.
    unsafe { libc::umask(mask) };
    Ok((listener?, lock))
}

pub(super) fn accept(listener: UnixListener, tx: &SyncSender<Message>) -> io::Result<()> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    loop {
        let (stream, _) = match listener.accept() {
            Ok(connection) => connection,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if peer_uid(&stream) == Some(uid) && tx.send(Message::Client(stream)).is_err() {
            return Ok(());
        }
    }
}

fn peer_uid(stream: &UnixStream) -> Option<libc::uid_t> {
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
