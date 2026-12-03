// SPDX-License-Identifier: AGPL-3.0-or-later

use entropy_core::wayland_input::TrackedKey;
use evdev::{
    AbsoluteAxisCode, EventSummary, KeyCode, RelativeAxisCode, SynchronizationCode,
    raw_stream::RawDevice,
};
use nix::{
    errno::Errno,
    sys::inotify::{AddWatchFlags, InitFlags, Inotify, WatchDescriptor},
};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::Path,
    sync::mpsc::SyncSender,
    thread,
};

use super::Message;

const INPUT_DIR: &str = "/dev/input";
pub(super) type Identity = (u64, u64);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DeviceId {
    pub(super) identity: Identity,
    pub(super) generation: u64,
}

pub(super) enum Input {
    Modifier(TrackedKey, bool),
    Button(bool),
    Motion(i32, i32),
    Reset,
}

pub(super) fn readable_nodes() -> impl Iterator<Item = (Identity, File)> {
    fs::read_dir(INPUT_DIR)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            if !is_event_node(&entry.file_name()) || !entry.file_type().ok()?.is_char_device() {
                return None;
            }
            // Reopen the path even for a known device: an existing fd can stay
            // readable after the session's uaccess ACL has been revoked.
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())
                .ok()?;
            let info = file.metadata().ok()?;
            info.file_type()
                .is_char_device()
                .then_some(((info.dev(), info.ino()), file))
        })
}

fn is_event_node(name: &OsStr) -> bool {
    name.as_encoded_bytes()
        .strip_prefix(b"event")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.iter().all(u8::is_ascii_digit))
}

pub(super) struct DeviceWatch {
    inotify: Inotify,
    parent: WatchDescriptor,
    input: Option<WatchDescriptor>,
}

impl DeviceWatch {
    pub(super) fn new() -> io::Result<Self> {
        let inotify = Inotify::init(InitFlags::IN_CLOEXEC)?;
        let parent = inotify.add_watch(
            Path::new("/dev"),
            AddWatchFlags::IN_CREATE
                | AddWatchFlags::IN_DELETE
                | AddWatchFlags::IN_MOVE
                | AddWatchFlags::IN_ATTRIB,
        )?;
        let input = Self::watch_input(&inotify)?;
        Ok(Self {
            inotify,
            parent,
            input,
        })
    }

    fn watch_input(inotify: &Inotify) -> io::Result<Option<WatchDescriptor>> {
        match inotify.add_watch(
            Path::new(INPUT_DIR),
            AddWatchFlags::IN_CREATE
                | AddWatchFlags::IN_DELETE
                | AddWatchFlags::IN_MOVE
                | AddWatchFlags::IN_ATTRIB
                | AddWatchFlags::IN_DELETE_SELF
                | AddWatchFlags::IN_MOVE_SELF,
        ) {
            Ok(wd) => Ok(Some(wd)),
            Err(Errno::ENOENT | Errno::EACCES) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn run(mut self, tx: &SyncSender<Message>) -> io::Result<()> {
        loop {
            let events = match self.inotify.read_events() {
                Ok(events) => events,
                Err(Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
            };
            let mut changed = false;
            let mut rewatch = false;
            for event in events {
                if event.mask.contains(AddWatchFlags::IN_Q_OVERFLOW)
                    || (event.wd == self.parent
                        && event.name.as_deref() == Some(OsStr::new("input")))
                {
                    rewatch = true;
                } else if self.input == Some(event.wd) {
                    match event.name {
                        Some(name) => changed |= is_event_node(&name),
                        None if event.mask.intersects(
                            AddWatchFlags::IN_DELETE_SELF
                                | AddWatchFlags::IN_MOVE_SELF
                                | AddWatchFlags::IN_IGNORED,
                        ) =>
                        {
                            rewatch = true
                        }
                        None => changed |= event.mask.contains(AddWatchFlags::IN_ATTRIB),
                    }
                }
            }
            if rewatch {
                let next = Self::watch_input(&self.inotify)?;
                if self.input != next
                    && let Some(old) = self.input.take()
                {
                    let _ = self.inotify.rm_watch(old);
                }
                self.input = next;
            }
            if (changed || rewatch) && tx.send(Message::Rescan).is_err() {
                return Ok(());
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Axes {
    Relative,
    Absolute,
}

pub(super) struct Reader {
    device: RawDevice,
    pub(super) keyboard: bool,
    axes: Option<Axes>,
}

impl Reader {
    pub(super) fn open(file: File) -> Option<Self> {
        // RawDevice does not cache pressed keys or resynchronize untracked keys.
        let device = RawDevice::from_fd(file.into()).ok()?;
        let keys = device.supported_keys()?;
        let keyboard =
            keys.contains(KeyCode::KEY_LEFTSHIFT) || keys.contains(KeyCode::KEY_RIGHTSHIFT);
        let mut axes = None;
        if keys.contains(KeyCode::BTN_LEFT) {
            if device.supported_relative_axes().is_some_and(|axes| {
                axes.contains(RelativeAxisCode::REL_X) && axes.contains(RelativeAxisCode::REL_Y)
            }) {
                axes = Some(Axes::Relative);
            } else if device.supported_absolute_axes().is_some_and(|axes| {
                axes.contains(AbsoluteAxisCode::ABS_X) && axes.contains(AbsoluteAxisCode::ABS_Y)
            }) {
                axes = Some(Axes::Absolute);
            }
        }
        (keyboard || axes.is_some()).then_some(Self {
            device,
            keyboard,
            axes,
        })
    }

    pub(super) fn is_pointer(&self) -> bool {
        self.axes.is_some()
    }

    pub(super) fn start(self, id: DeviceId, tx: SyncSender<Message>) -> io::Result<UnixStream> {
        let (stop, cancel) = UnixStream::pair()?;
        thread::Builder::new()
            .name("input-device".into())
            .spawn(move || {
                self.read(&cancel, id, &tx);
                let _ = tx.send(Message::DeviceGone(id));
            })?;
        Ok(stop)
    }

    fn read(mut self, cancel: &UnixStream, id: DeviceId, tx: &SyncSender<Message>) {
        let mut fds = [
            libc::pollfd {
                fd: self.device.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let mut pressed = false;
        let mut resync = false;
        let mut absolute = [None::<i32>; 2];
        let mut delta = [0i32; 2];
        loop {
            // SAFETY: both descriptors outlive the poll and fds is valid. This
            // is an indefinite readiness wait, woken immediately on removal.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
            if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if ready < 0
                || fds[1].revents != 0
                || fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
            {
                return;
            }
            let events = match self.device.fetch_events() {
                Ok(events) => events,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue;
                }
                Err(_) => return,
            };
            for event in events {
                // Filter at the read site. Unrelated key codes never enter state,
                // channels, protocol frames or logs.
                let input = match event.destructure() {
                    EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _) => {
                        pressed = false;
                        resync = true;
                        absolute = [None; 2];
                        delta = [0; 2];
                        Input::Reset
                    }
                    EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                        resync = false;
                        let [dx, dy] = std::mem::take(&mut delta);
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        Input::Motion(dx, dy)
                    }
                    _ if resync => continue,
                    EventSummary::Key(_, KeyCode::BTN_LEFT, value @ (0 | 1))
                        if self.axes.is_some() && pressed != (value == 1) =>
                    {
                        pressed = value == 1;
                        absolute = [None; 2];
                        delta = [0; 2];
                        Input::Button(pressed)
                    }
                    EventSummary::Key(_, code, value @ (0 | 1)) if self.keyboard => {
                        let key = match code {
                            KeyCode::KEY_LEFTSHIFT => TrackedKey::LeftShift,
                            KeyCode::KEY_RIGHTSHIFT => TrackedKey::RightShift,
                            KeyCode::KEY_LEFTCTRL => TrackedKey::LeftCtrl,
                            KeyCode::KEY_RIGHTCTRL => TrackedKey::RightCtrl,
                            KeyCode::KEY_LEFTALT => TrackedKey::LeftAlt,
                            KeyCode::KEY_RIGHTALT => TrackedKey::RightAlt,
                            _ => continue,
                        };
                        Input::Modifier(key, value == 1)
                    }
                    EventSummary::RelativeAxis(_, code, value)
                        if pressed && matches!(self.axes, Some(Axes::Relative)) =>
                    {
                        let axis = match code {
                            RelativeAxisCode::REL_X => 0,
                            RelativeAxisCode::REL_Y => 1,
                            _ => continue,
                        };
                        delta[axis] = delta[axis].saturating_add(value);
                        continue;
                    }
                    EventSummary::AbsoluteAxis(_, code, value)
                        if pressed && matches!(self.axes, Some(Axes::Absolute)) =>
                    {
                        let axis = match code {
                            AbsoluteAxisCode::ABS_X => 0,
                            AbsoluteAxisCode::ABS_Y => 1,
                            _ => continue,
                        };
                        if let Some(previous) = absolute[axis].replace(value) {
                            delta[axis] =
                                delta[axis].saturating_add(value.saturating_sub(previous));
                        }
                        continue;
                    }
                    _ => continue,
                };
                if tx.send(Message::DeviceInput(id, input)).is_err() {
                    return;
                }
            }
        }
    }
}
