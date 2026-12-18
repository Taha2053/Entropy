// SPDX-License-Identifier: AGPL-3.0-or-later

mod devices;
mod seat;
mod socket;

use devices::{DeviceId, DeviceWatch, Identity, Input, Reader, Worker};
use entropy_core::wayland_input::{
    DragGesture, GestureEvent, HelperEvent, ModifierTracker, Modifiers, PROTOCOL_VERSION,
    encode_helper_event,
};
use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::OsStr,
    fs::File,
    io,
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc::{self, RecvTimeoutError, SyncSender},
    thread,
    time::{Duration, Instant},
};

const DEFAULT_THRESHOLD: u32 = 16;
const SEAT_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

enum Message {
    Rescan,
    DeviceInput(DeviceId, Input),
    DeviceGone(DeviceId),
    Client(UnixStream),
    Config { id: u64, drag_threshold_px: u32 },
    ClientGone(u64),
    TransportFailure(io::Error),
}

pub(super) fn run() -> io::Result<()> {
    let listener = socket::activated_listener()?;
    let watch = DeviceWatch::new()?;
    let (tx, rx) = mpsc::sync_channel(128);
    start_listener("input-hotplug", tx.clone(), move |tx| watch.run(tx))?;
    start_listener("input-listener", tx.clone(), move |tx| {
        socket::accept(listener, tx)
    })?;
    let mut logind = seat::Logind::default();
    let mut owner = Owner::new(
        tx,
        env::var_os("ENTROPY_INPUT_DEBUG").as_deref() == Some(OsStr::new("1")),
        move || logind.active_uid(),
    );
    let mut deadline = Instant::now() + IDLE_TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            if owner.client.is_none() {
                return Ok(());
            }
            owner.check_seat();
            deadline = Instant::now() + owner.check_interval();
        }
        let connected = owner.client.is_some();
        let message = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(message) => message,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        match message {
            Message::Rescan => owner.rescan(),
            Message::DeviceInput(id, event) => owner.device_input(id, event),
            Message::DeviceGone(id) => owner.device_gone(id),
            Message::Client(stream) => {
                if owner.attach(stream) {
                    owner.scan_devices(devices::readable_nodes);
                    owner.capabilities = owner.device_capabilities();
                    owner.send_capabilities();
                    owner.send(HelperEvent::Modifiers(owner.modifiers));
                }
            }
            Message::Config {
                id,
                drag_threshold_px,
            } => {
                if owner.client.as_ref().is_some_and(|client| client.id == id) {
                    owner.debug("CONFIG");
                    owner.gesture.set_threshold(drag_threshold_px);
                }
            }
            Message::ClientGone(id) => {
                if owner.client.as_ref().is_some_and(|client| client.id == id) {
                    owner.detach();
                }
            }
            Message::TransportFailure(error) => return Err(error),
        }
        if connected != owner.client.is_some() {
            deadline = Instant::now() + owner.check_interval();
        }
    }
}

fn start_listener(
    name: &str,
    tx: SyncSender<Message>,
    listen: impl FnOnce(&SyncSender<Message>) -> io::Result<()> + Send + 'static,
) -> io::Result<()> {
    thread::Builder::new().name(name.into()).spawn(move || {
        if let Err(error) = listen(&tx) {
            let _ = tx.send(Message::TransportFailure(error));
        }
    })?;
    Ok(())
}

struct Device {
    id: DeviceId,
    keyboard: bool,
    pointer: bool,
    modifiers: ModifierTracker,
    _worker: Worker,
}

struct Client {
    id: u64,
    uid: libc::uid_t,
    stream: UnixStream,
}

struct Owner<Seat> {
    tx: SyncSender<Message>,
    debug: bool,
    sequence: u64,
    devices: HashMap<Identity, Device>,
    capabilities: (bool, bool),
    modifiers: Modifiers,
    active_pointer: Option<DeviceId>,
    gesture: DragGesture,
    client: Option<Client>,
    active_uid: Seat,
    seat_cache: Option<(Instant, Option<libc::uid_t>)>,
}

impl<Seat: FnMut() -> Option<libc::uid_t>> Owner<Seat> {
    fn new(tx: SyncSender<Message>, debug: bool, active_uid: Seat) -> Self {
        Self {
            tx,
            debug,
            sequence: 0,
            devices: HashMap::new(),
            capabilities: (false, false),
            modifiers: Modifiers::default(),
            active_pointer: None,
            gesture: DragGesture::new(DEFAULT_THRESHOLD),
            client: None,
            active_uid,
            seat_cache: None,
        }
    }

    fn next_id(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    fn rescan(&mut self) {
        self.scan_devices(devices::readable_nodes);
        self.update_capabilities();
        self.update_modifiers();
    }

    fn scan_devices<Nodes: Iterator<Item = (Identity, File)>>(
        &mut self,
        nodes: impl FnOnce() -> Nodes,
    ) {
        if !self.check_seat() {
            return;
        }
        let mut present = HashSet::new();
        for (identity, file) in nodes() {
            present.insert(identity);
            if self.devices.contains_key(&identity) {
                continue;
            }
            let Some(reader) = Reader::open(file) else {
                continue;
            };
            let keyboard = reader.keyboard;
            let pointer = reader.is_pointer();
            let id = DeviceId {
                identity,
                generation: self.next_id(),
            };
            if let Ok(worker) = reader.start(id, self.tx.clone()) {
                self.devices.insert(
                    identity,
                    Device {
                        id,
                        keyboard,
                        pointer,
                        modifiers: ModifierTracker::new(),
                        _worker: worker,
                    },
                );
            }
        }
        self.devices
            .retain(|identity, _| present.contains(identity));
        if let Some(id) = self.active_pointer
            && !self.is_current_device(id)
        {
            self.release_pointer();
        }
    }

    fn is_current_device(&self, id: DeviceId) -> bool {
        self.devices
            .get(&id.identity)
            .is_some_and(|device| device.id == id)
    }

    fn device_gone(&mut self, id: DeviceId) {
        if !self.is_current_device(id) {
            return;
        }
        self.devices.remove(&id.identity);
        if self.active_pointer == Some(id) {
            self.release_pointer();
        }
        self.update_capabilities();
        self.update_modifiers();
    }

    fn device_input(&mut self, id: DeviceId, input: Input) {
        let Some(device) = self
            .devices
            .get_mut(&id.identity)
            .filter(|device| device.id == id)
        else {
            return;
        };
        match input {
            Input::Modifier(key, pressed) => {
                if device.modifiers.apply(key, pressed).is_some() {
                    self.update_modifiers();
                }
            }
            Input::Reset => {
                if device.modifiers.reset().is_some() {
                    self.update_modifiers();
                }
                if self.active_pointer == Some(id) {
                    self.release_pointer();
                }
            }
            Input::Button(true) if self.active_pointer.is_none() && self.client.is_some() => {
                self.active_pointer = Some(id);
                self.gesture.button(true);
            }
            Input::Button(false) if self.active_pointer == Some(id) => self.release_pointer(),
            Input::Motion(dx, dy)
                if self.active_pointer == Some(id)
                    && self.gesture.motion(dx, dy) == Some(GestureEvent::DragStart) =>
            {
                self.send(HelperEvent::DragStart);
            }
            _ => (),
        }
    }

    fn release_pointer(&mut self) {
        self.active_pointer = None;
        if self.gesture.button(false) == Some(GestureEvent::Release) {
            self.send(HelperEvent::Release);
        }
    }

    fn device_capabilities(&self) -> (bool, bool) {
        let mut next = (false, false);
        for device in self.devices.values() {
            next.0 |= device.keyboard;
            next.1 |= device.pointer;
        }
        next
    }

    fn update_capabilities(&mut self) {
        let next = self.device_capabilities();
        if self.capabilities != next {
            self.capabilities = next;
            self.send_capabilities();
        }
    }

    fn update_modifiers(&mut self) {
        let mut next = Modifiers::default();
        for device in self.devices.values() {
            let mods = device.modifiers.state();
            next.shift |= mods.shift;
            next.control |= mods.control;
            next.alt |= mods.alt;
        }
        if self.modifiers != next {
            self.modifiers = next;
            self.send(HelperEvent::Modifiers(next));
        }
    }

    fn send_capabilities(&mut self) {
        let (keyboard, pointer) = self.capabilities;
        self.send(HelperEvent::Capabilities { keyboard, pointer });
    }

    fn attach(&mut self, stream: UnixStream) -> bool {
        if self.client.is_some() {
            return false;
        }
        let Some(uid) = socket::peer_uid(&stream) else {
            return false;
        };
        // A cached answer can only deny access, never authorize a client.
        if self
            .seat_cache
            .is_some_and(|(until, active)| Instant::now() < until && active != Some(uid))
            || self.refresh_seat() != Some(uid)
        {
            return false;
        }
        let Ok(reader) = stream.try_clone() else {
            return false;
        };
        let id = self.next_id();
        if socket::read_client(reader, id, self.tx.clone()).is_err() {
            return false;
        }
        self.gesture.set_threshold(DEFAULT_THRESHOLD);
        self.client = Some(Client { id, uid, stream });
        self.send(HelperEvent::Hello {
            version: PROTOCOL_VERSION,
        });
        self.client.is_some()
    }

    fn refresh_seat(&mut self) -> Option<libc::uid_t> {
        let active = (self.active_uid)();
        self.seat_cache = Some((Instant::now() + SEAT_CHECK_INTERVAL, active));
        active
    }

    fn check_seat(&mut self) -> bool {
        let Some(client) = &self.client else {
            return false;
        };
        let uid = client.uid;
        if !socket::peer_connected(&client.stream) || self.refresh_seat() != Some(uid) {
            self.detach();
            return false;
        }
        true
    }

    fn check_interval(&self) -> Duration {
        if self.client.is_some() {
            SEAT_CHECK_INTERVAL
        } else {
            IDLE_TIMEOUT
        }
    }

    fn detach(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = client.stream.shutdown(Shutdown::Both);
        }
        self.devices.clear();
        self.capabilities = (false, false);
        self.modifiers = Modifiers::default();
        self.active_pointer = None;
        self.gesture.button(false);
    }

    fn send(&mut self, event: HelperEvent) {
        if !self.check_seat() {
            return;
        }
        let client = self.client.as_ref().expect("seat check requires a client");
        if !socket::send_frame(&client.stream, encode_helper_event(&event).as_bytes()) {
            self.detach();
            return;
        }
        self.debug(match event {
            HelperEvent::Hello { .. } => "HELLO",
            HelperEvent::Capabilities { .. } => "CAPS",
            HelperEvent::Modifiers(_) => "MODS",
            HelperEvent::DragStart => "DRAG",
            HelperEvent::Release => "RELEASE",
        });
    }

    fn debug(&self, kind: &str) {
        if self.debug {
            eprintln!("[entropy-input] {kind}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use entropy_core::wayland_input::parse_helper_event;
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Read},
    };

    fn fake_device(owner: &mut Owner<impl FnMut() -> Option<libc::uid_t>>) -> UnixStream {
        let (observer, device_fd) = UnixStream::pair().unwrap();
        observer.set_nonblocking(true).unwrap();
        let identity = (0, 1);
        let id = DeviceId {
            identity,
            generation: owner.next_id(),
        };
        let worker = Worker::spawn(move |mut cancel| {
            assert_eq!(cancel.read(&mut [0]).unwrap(), 0);
            drop(device_fd);
        })
        .unwrap();
        owner.devices.insert(
            identity,
            Device {
                id,
                keyboard: true,
                pointer: true,
                modifiers: ModifierTracker::new(),
                _worker: worker,
            },
        );
        observer
    }

    #[test]
    fn foreign_connections_share_a_seat_lookup_but_matches_require_fresh_authorization() {
        let (tx, _rx) = mpsc::sync_channel(8);
        let (peer, _other) = UnixStream::pair().unwrap();
        let uid = socket::peer_uid(&peer).unwrap();
        let calls = Cell::new(0);
        let mut owner = Owner::new(tx, false, || {
            calls.set(calls.get() + 1);
            Some(uid ^ 1)
        });
        for _ in 0..32 {
            assert!(!owner.attach(peer.try_clone().unwrap()));
        }
        assert_eq!(calls.get(), 1);
        owner.seat_cache = Some((Instant::now() + SEAT_CHECK_INTERVAL, Some(uid)));
        assert!(!owner.attach(peer));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn wayland_peer_must_own_the_active_seat_before_devices_open() {
        let (tx, _rx) = mpsc::sync_channel(8);
        let (rejected, mut rejected_peer) = UnixStream::pair().unwrap();
        let uid = socket::peer_uid(&rejected).unwrap();
        let active = Cell::new(Some(uid ^ 1));
        let mut owner = Owner::new(tx, false, || active.get());
        let scans = Cell::new(0);
        let nodes = || {
            scans.set(scans.get() + 1);
            std::iter::empty()
        };

        owner.scan_devices(nodes);
        assert!(!owner.attach(rejected));
        assert_eq!(rejected_peer.read(&mut [0]).unwrap(), 0);
        owner.scan_devices(nodes);
        assert_eq!(scans.get(), 0);

        active.set(Some(uid));
        owner.seat_cache.as_mut().unwrap().0 = Instant::now();
        let (accepted, accepted_peer) = UnixStream::pair().unwrap();
        assert!(owner.attach(accepted));
        accepted_peer
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut hello = String::new();
        BufReader::new(&accepted_peer)
            .read_line(&mut hello)
            .unwrap();
        assert_eq!(
            parse_helper_event(&hello).unwrap(),
            HelperEvent::Hello {
                version: PROTOCOL_VERSION
            },
        );
        owner.scan_devices(nodes);
        assert_eq!(scans.get(), 1);
    }

    #[test]
    fn wayland_detach_and_seat_switch_close_readers_and_stop_forwarding() {
        let (tx, _rx) = mpsc::sync_channel(8);
        let (initial, mut initial_peer) = UnixStream::pair().unwrap();
        let uid = socket::peer_uid(&initial).unwrap();
        let active = Cell::new(Some(uid));
        let mut owner = Owner::new(tx, false, || active.get());

        assert!(owner.attach(initial));
        let mut first_device = fake_device(&mut owner);
        assert_eq!(
            first_device.read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        initial_peer.shutdown(Shutdown::Write).unwrap();
        assert!(!owner.check_seat());
        assert_eq!(first_device.read(&mut [0]).unwrap(), 0);
        let mut frames = String::new();
        initial_peer.read_to_string(&mut frames).unwrap();
        assert_eq!(
            frames,
            encode_helper_event(&HelperEvent::Hello {
                version: PROTOCOL_VERSION
            })
        );

        let (next, mut next_peer) = UnixStream::pair().unwrap();
        assert!(owner.attach(next));
        let mut second_device = fake_device(&mut owner);
        active.set(Some(uid ^ 1));
        owner.send(HelperEvent::DragStart);
        assert_eq!(second_device.read(&mut [0]).unwrap(), 0);
        frames.clear();
        next_peer.read_to_string(&mut frames).unwrap();
        assert_eq!(
            frames,
            encode_helper_event(&HelperEvent::Hello {
                version: PROTOCOL_VERSION
            })
        );
    }
}
