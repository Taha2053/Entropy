// SPDX-License-Identifier: AGPL-3.0-or-later

mod devices;
mod socket;

use devices::{DeviceId, DeviceWatch, Identity, Input, Reader};
use entropy_core::wayland_input::{
    DragGesture, GestureEvent, HelperEvent, ModifierTracker, Modifiers, PROTOCOL_VERSION,
    encode_helper_event,
};
use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::OsStr,
    io::{self, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    sync::mpsc::{self, SyncSender},
    thread,
    time::Duration,
};

const DEFAULT_THRESHOLD: u32 = 16;
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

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
    let (listener, _socket_lock) = socket::bind()?;
    let watch = DeviceWatch::new()?;
    let (tx, rx) = mpsc::sync_channel(128);
    start_listener("input-hotplug", tx.clone(), move |tx| watch.run(tx))?;
    start_listener("input-listener", tx.clone(), move |tx| {
        socket::accept(listener, tx)
    })?;
    let mut owner = Owner::new(
        tx,
        env::var_os("ENTROPY_INPUT_DEBUG").as_deref() == Some(OsStr::new("1")),
    );
    owner.rescan();
    while let Ok(message) = rx.recv() {
        match message {
            Message::Rescan => owner.rescan(),
            Message::DeviceInput(id, event) => owner.device_input(id, event),
            Message::DeviceGone(id) => owner.device_gone(id),
            Message::Client(stream) => owner.attach(stream),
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
    }
    Ok(())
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
    // Closing this fd wakes the reader, including when an ACL is revoked
    // without the kernel device actually being unplugged.
    _stop: UnixStream,
}

struct Client {
    id: u64,
    stream: UnixStream,
}

struct Owner {
    tx: SyncSender<Message>,
    debug: bool,
    sequence: u64,
    devices: HashMap<Identity, Device>,
    capabilities: (bool, bool),
    modifiers: Modifiers,
    active_pointer: Option<DeviceId>,
    gesture: DragGesture,
    client: Option<Client>,
}

impl Owner {
    fn new(tx: SyncSender<Message>, debug: bool) -> Self {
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
        }
    }

    fn next_id(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    fn rescan(&mut self) {
        let mut present = HashSet::new();
        for (identity, file) in devices::readable_nodes() {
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
            if let Ok(stop) = reader.start(id, self.tx.clone()) {
                self.devices.insert(
                    identity,
                    Device {
                        id,
                        keyboard,
                        pointer,
                        modifiers: ModifierTracker::new(),
                        _stop: stop,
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
        self.update_capabilities();
        self.update_modifiers();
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

    fn update_capabilities(&mut self) {
        let mut next = (false, false);
        for device in self.devices.values() {
            next.0 |= device.keyboard;
            next.1 |= device.pointer;
        }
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

    fn attach(&mut self, stream: UnixStream) {
        self.detach();
        if stream.set_write_timeout(Some(WRITE_TIMEOUT)).is_err() {
            return;
        }
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        let id = self.next_id();
        if socket::read_client(reader, id, self.tx.clone()).is_err() {
            return;
        }
        self.gesture.set_threshold(DEFAULT_THRESHOLD);
        self.client = Some(Client { id, stream });
        self.send(HelperEvent::Hello {
            version: PROTOCOL_VERSION,
        });
        self.send_capabilities();
        self.send(HelperEvent::Modifiers(self.modifiers));
    }

    fn detach(&mut self) {
        if let Some(client) = self.client.take() {
            let _ = client.stream.shutdown(Shutdown::Both);
        }
        self.release_pointer();
    }

    fn send(&mut self, event: HelperEvent) {
        let Some(client) = &mut self.client else {
            return;
        };
        if client
            .stream
            .write_all(encode_helper_event(&event).as_bytes())
            .is_err()
        {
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
