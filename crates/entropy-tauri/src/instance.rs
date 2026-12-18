// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local single-instance transport. Native path bytes never pass through UTF-8.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use interprocess::ConnectWaitMode;
use interprocess::local_socket::{ConnectOptions, Name, prelude::*};
#[cfg(target_os = "linux")]
use interprocess::local_socket::{GenericFilePath, ListenerOptions};

const MAGIC: &[u8; 8] = b"ENTRCLI1";
const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_ARGS: usize = 131_072;
const MAX_ERROR: usize = 4096;
const IO_BUDGET: Duration = Duration::from_secs(3);

pub struct Invocation {
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
}

pub enum Instance {
    Primary(Primary),
    Forwarded,
}

enum Claim {
    Listen(LocalSocketListener),
    Forward(LocalSocketStream),
}

pub struct Primary {
    listener: LocalSocketListener,
    name: Name<'static>,
    identity: Identity,
}

pub struct Server {
    name: Name<'static>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

pub fn claim_or_forward(invocation: &Invocation) -> Result<Instance, String> {
    let identity = Identity::current().map_err(|error| error.to_string())?;
    let name = identity.name().map_err(|error| error.to_string())?;
    #[cfg(target_os = "linux")]
    let outcome = identity
        .claim(&name)
        .map_err(|error| format!("Cannot open the Entropy instance: {error}"))?;
    #[cfg(windows)]
    let outcome = match identity.listener_options(name.clone())?.create_sync() {
        Ok(listener) => Claim::Listen(listener),
        Err(bind_error) => Claim::Forward(connect(name.clone()).map_err(|error| {
            format!("Cannot open the Entropy instance: {error} (bind: {bind_error})")
        })?),
    };
    match outcome {
        Claim::Listen(listener) => Ok(Instance::Primary(Primary {
            listener,
            name,
            identity,
        })),
        Claim::Forward(mut stream) => {
            identity
                .check_server(&stream)
                .map_err(|error| error.to_string())?;
            let payload = encode(invocation).map_err(|error| error.to_string())?;
            let deadline = Instant::now() + IO_BUDGET;
            write_until(&mut stream, MAGIC, deadline).map_err(|error| error.to_string())?;
            write_until(&mut stream, &(payload.len() as u32).to_le_bytes(), deadline)
                .map_err(|error| error.to_string())?;
            write_until(&mut stream, &payload, deadline).map_err(|error| error.to_string())?;
            let mut header = [0; 5];
            read_until(&mut stream, &mut header, deadline).map_err(|error| error.to_string())?;
            let length = u32::from_le_bytes(header[1..].try_into().expect("reply length")) as usize;
            if length > MAX_ERROR {
                return Err("Invalid instance reply".into());
            }
            let mut message = vec![0; length];
            read_until(&mut stream, &mut message, deadline).map_err(|error| error.to_string())?;
            match header[0] {
                0 if length == 0 => Ok(Instance::Forwarded),
                1 => Err(String::from_utf8(message).map_err(|_| "Invalid instance error encoding")?),
                _ => Err("Invalid instance reply".into()),
            }
        }
    }
}

impl Primary {
    pub fn serve(
        self,
        mut dispatch: impl FnMut(Invocation) -> Result<(), String> + Send + 'static,
    ) -> Result<Server, String> {
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let name = self.name.clone();
        let thread = thread::Builder::new()
            .name("entropy-cli".into())
            .spawn(move || {
                loop {
                    let mut stream = match self.listener.accept() {
                        Ok(stream) => stream,
                        Err(error) => {
                            eprintln!("Entropy CLI accept: {error}");
                            break;
                        }
                    };
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let deadline = Instant::now() + IO_BUDGET;
                    let result = self
                        .identity
                        .check_client(&stream)
                        .and_then(|()| receive(&mut stream, deadline))
                        .map_err(|error| error.to_string())
                        .and_then(&mut dispatch);
                    let message = result.as_ref().err().map(String::as_str).unwrap_or("");
                    let mut length = message.len().min(MAX_ERROR);
                    while !message.is_char_boundary(length) {
                        length -= 1;
                    }
                    let mut header = [0; 5];
                    header[0] = u8::from(result.is_err());
                    header[1..].copy_from_slice(&(length as u32).to_le_bytes());
                    if let Err(error) = write_until(&mut stream, &header, deadline).and_then(|()| {
                        write_until(&mut stream, &message.as_bytes()[..length], deadline)
                    }) {
                        eprintln!("Entropy CLI reply: {error}");
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Server {
            name,
            stopping,
            thread: Some(thread),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake blocking accept; the stop flag is checked before reading a frame.
        let _ = connect(self.name.clone());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn connect(name: Name<'_>) -> io::Result<LocalSocketStream> {
    ConnectOptions::new()
        .name(name)
        .wait_mode(ConnectWaitMode::Timeout(IO_BUDGET))
        .connect_sync()
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "instance request deadline"))
}

fn read_until(
    stream: &mut LocalSocketStream,
    mut buffer: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buffer.is_empty() {
        stream.set_recv_timeout(Some(remaining(deadline)?.max(Duration::from_millis(1))))?;
        match stream.read(buffer) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => buffer = &mut buffer[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn write_until(
    stream: &mut LocalSocketStream,
    mut buffer: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !buffer.is_empty() {
        stream.set_send_timeout(Some(remaining(deadline)?.max(Duration::from_millis(1))))?;
        match stream.write(buffer) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => buffer = &buffer[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid CLI frame")
}

fn encode(invocation: &Invocation) -> io::Result<Vec<u8>> {
    if invocation.args.is_empty()
        || invocation.args.len() > MAX_ARGS
        || !invocation.cwd.is_absolute()
    {
        return Err(invalid());
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&(invocation.args.len() as u32).to_le_bytes());
    append_os(&mut payload, invocation.cwd.as_os_str())?;
    for arg in &invocation.args {
        append_os(&mut payload, arg)?;
    }
    Ok(payload)
}

fn append_os(payload: &mut Vec<u8>, value: &OsStr) -> io::Result<()> {
    let start = payload.len();
    payload.extend_from_slice(&[0; 4]);
    if payload.len() > MAX_FRAME {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if payload.len().saturating_add(value.as_bytes().len()) > MAX_FRAME {
            return Err(invalid());
        }
        payload.extend_from_slice(value.as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        for unit in value.encode_wide() {
            if payload.len() + 2 > MAX_FRAME {
                return Err(invalid());
            }
            payload.extend_from_slice(&unit.to_le_bytes());
        }
    }
    let length = (payload.len() - start - 4) as u32;
    payload[start..start + 4].copy_from_slice(&length.to_le_bytes());
    Ok(())
}

fn receive(stream: &mut LocalSocketStream, deadline: Instant) -> io::Result<Invocation> {
    let mut header = [0; 12];
    read_until(stream, &mut header, deadline)?;
    if &header[..8] != MAGIC {
        return Err(invalid());
    }
    let length = u32::from_le_bytes(header[8..].try_into().expect("frame length")) as usize;
    if !(8..=MAX_FRAME).contains(&length) {
        return Err(invalid());
    }
    let mut payload = vec![0; length];
    read_until(stream, &mut payload, deadline)?;
    let mut cursor = payload.as_slice();
    let count = take_length(&mut cursor)?;
    if count == 0 || count > MAX_ARGS || count > cursor.len() / 4 {
        return Err(invalid());
    }
    let cwd = PathBuf::from(take_os(&mut cursor)?);
    if !cwd.is_absolute() {
        return Err(invalid());
    }
    let mut args = Vec::with_capacity(count);
    for _ in 0..count {
        args.push(take_os(&mut cursor)?);
    }
    if !cursor.is_empty() {
        return Err(invalid());
    }
    Ok(Invocation { args, cwd })
}

fn take_length(cursor: &mut &[u8]) -> io::Result<usize> {
    let bytes = cursor.get(..4).ok_or_else(invalid)?;
    let length = u32::from_le_bytes(bytes.try_into().expect("field length")) as usize;
    *cursor = &cursor[4..];
    Ok(length)
}

fn take_os(cursor: &mut &[u8]) -> io::Result<OsString> {
    let length = take_length(cursor)?;
    let bytes = cursor.get(..length).ok_or_else(invalid)?;
    *cursor = &cursor[length..];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        if bytes.contains(&0) {
            return Err(invalid());
        }
        Ok(OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        if bytes.len() % 2 != 0 {
            return Err(invalid());
        }
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        if units.contains(&0) {
            return Err(invalid());
        }
        Ok(OsString::from_wide(&units))
    }
}

#[cfg(target_os = "linux")]
struct Identity {
    uid: u32,
    path: PathBuf,
}

#[cfg(target_os = "linux")]
impl Identity {
    fn current() -> io::Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or(io::ErrorKind::NotFound)?;
        let scope = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
        // SAFETY: geteuid has no preconditions and does not change credentials.
        Self::prepare(
            unsafe { libc::geteuid() },
            runtime.as_ref(),
            scope.as_deref().unwrap_or(&runtime),
        )
    }

    fn prepare(uid: u32, runtime: &std::path::Path, scope: &OsStr) -> io::Result<Self> {
        use std::os::unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt},
        };
        let check = |dir: &std::path::Path| -> io::Result<()> {
            let meta = dir.symlink_metadata()?;
            if !dir.is_absolute()
                || !meta.is_dir()
                || meta.uid() != uid
                || meta.mode() & 0o7777 != 0o700
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        };
        let runtime = runtime.components().collect::<PathBuf>();
        check(&runtime)?;
        let dir = runtime.join("entropy");
        if let Err(error) = std::fs::DirBuilder::new().mode(0o700).create(&dir)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error);
        }
        check(&dir)?;
        let mut hash = 0xcbf29ce484222325_u64;
        for byte in scope.as_bytes() {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
        Ok(Self {
            uid,
            path: dir.join(format!("instance-{hash:x}.sock")),
        })
    }

    fn name(&self) -> io::Result<Name<'static>> {
        self.path
            .as_path()
            .to_fs_name::<GenericFilePath>()
            .map(Name::into_owned)
    }

    fn claim(&self, name: &Name<'static>) -> io::Result<Claim> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        // Serialize stale recovery with bind/listen across concurrent launches.
        let directory = std::fs::File::open(self.path.parent().unwrap())?;
        directory.lock()?;
        let bind = || ListenerOptions::new().name(name.clone()).create_sync();
        match bind() {
            Ok(listener) => return Ok(Claim::Listen(listener)),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => (),
            Err(error) => return Err(error),
        }
        match connect(name.clone()) {
            Ok(stream) => return Ok(Claim::Forward(stream)),
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                let meta = self.path.symlink_metadata()?;
                if !meta.file_type().is_socket() || meta.uid() != self.uid {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                std::fs::remove_file(&self.path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        bind().map(Claim::Listen)
    }

    fn check_client(&self, stream: &LocalSocketStream) -> io::Result<()> {
        if stream.peer_creds()?.euid() == Some(self.uid) {
            Ok(())
        } else {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
    fn check_server(&self, stream: &LocalSocketStream) -> io::Result<()> {
        self.check_client(stream)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        net::UnixListener,
    };

    fn runtime() -> (tempfile::TempDir, u32) {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let uid = dir.path().metadata().unwrap().uid();
        (dir, uid)
    }

    #[test]
    fn instance_path_is_private_and_session_scoped() {
        let (dir, uid) = runtime();
        let path = |scope: &str| {
            Identity::prepare(uid, dir.path(), scope.as_ref())
                .unwrap()
                .path
        };
        let first = path("bus/a");
        let parent = first.parent().unwrap();
        assert_eq!(parent, dir.path().join("entropy"));
        assert_eq!(parent.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(first, path("bus/a"));
        assert_ne!(first, path("bus/b"));
    }

    #[test]
    fn refuses_foreign_shared_and_redirected_runtime_directories() {
        let (dir, uid) = runtime();
        let scope = OsStr::new("session");
        assert!(Identity::prepare(uid ^ 1, dir.path(), scope).is_err());
        let link = dir.path().join("redirect");
        symlink(dir.path(), &link).unwrap();
        assert!(Identity::prepare(uid, &link, scope).is_err());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
        assert!(Identity::prepare(uid, dir.path(), scope).is_err());
        assert!(!dir.path().join("entropy").exists());
    }

    #[test]
    fn only_stale_sockets_are_replaced() {
        let (dir, uid) = runtime();
        let id = Identity::prepare(uid, dir.path(), OsStr::new("session")).unwrap();
        let name = id.name().unwrap();
        fs::write(&id.path, b"keep").unwrap();
        assert!(id.claim(&name).is_err());
        assert_eq!(fs::read(&id.path).unwrap(), b"keep");
        fs::remove_file(&id.path).unwrap();
        drop(UnixListener::bind(&id.path).unwrap());
        let Claim::Listen(_listener) = id.claim(&name).unwrap() else {
            panic!("expected primary")
        };
        assert!(matches!(id.claim(&name).unwrap(), Claim::Forward(_)));
    }
}

#[cfg(windows)]
#[path = "instance_windows.rs"]
mod platform;
#[cfg(windows)]
use platform::Identity;
