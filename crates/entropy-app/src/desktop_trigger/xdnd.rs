// SPDX-License-Identifier: AGPL-3.0-or-later
//! Event-driven X11 XDND destination used by the global file-drag gesture.
//!
//! XFixes wakes the worker when `XdndSelection` ownership changes. The worker
//! performs no X11 polling while idle. During an active candidate it verifies
//! button 1, applies the configured motion threshold, maps a real XdndAware v5
//! destination under the pointer, and polls only modifier/button/Escape state.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use thiserror::Error;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{self, SelectionEventMask};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _,
    CreateWindowAux, EventMask, PropMode, StackMode, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::desktop_trigger::state_machine::{ModifierSnapshot, Point};
use crate::desktop_trigger::trigger::{CancelReason, Trigger, TriggerEvent};
use crate::desktop_trigger::x11::{
    MASK_BUTTON1, ModifierMaskState, NarrowKeycodes, resolve_narrow_keycodes_from_mapping,
};

/// Maximum payload accepted from the untrusted selection owner.
pub const MAX_SELECTION_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Maximum number of paths accepted in one transaction.
pub const MAX_DROPPED_PATHS: usize = 256;
/// Maximum encoded URI line length.
pub const MAX_URI_LINE_BYTES: usize = 16 * 1024;
/// XDND protocol version advertised by the target.
pub const XDND_VERSION: u32 = 5;
const ACTIVE_POLL_MS: i32 = 16;
const BUTTON_RELEASE_GRACE: Duration = Duration::from_millis(120);
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(2);

fn is_action_ring(anchor: Point, point: Point, target_size: u32) -> bool {
    let dx = f64::from(point.x - anchor.x);
    let dy = f64::from(point.y - anchor.y);
    let distance_squared = dx * dx + dy * dy;
    let outer_radius = f64::from(target_size) / 2.0;
    let inner_radius = outer_radius * 0.24;
    distance_squared > inner_radius * inner_radius
        && distance_squared <= outer_radius * outer_radius
}

/// Runtime configuration for the drag destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XdndConfig {
    pub target_size: u32,
    pub motion_threshold_px: u32,
    pub hover_delay: Duration,
}

impl XdndConfig {
    pub const fn new(target_size: u32, motion_threshold_px: u32, hover_delay: Duration) -> Self {
        Self {
            target_size,
            motion_threshold_px,
            hover_delay,
        }
    }
}

/// Errors produced while creating or driving the XDND target.
#[derive(Debug, Error)]
pub enum XdndError {
    #[error("X11 connection error: {0}")]
    Connection(#[from] x11rb::errors::ConnectionError),
    #[error("X11 reply error: {0}")]
    Reply(#[from] x11rb::errors::ReplyError),
    #[error("X11 ID allocation error: {0}")]
    IdAllocation(#[from] x11rb::errors::ReplyOrIdError),
    #[error("X11 connect error: {0}")]
    Connect(#[from] x11rb::errors::ConnectError),
    #[error("XFixes is unavailable on this X server")]
    XfixesUnavailable,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("XDND worker channel disconnected")]
    ChannelClosed,
}

/// Whole-transaction URI validation failure.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum UriListError {
    #[error("URI payload is empty")]
    Empty,
    #[error("URI line exceeds the configured bound")]
    LineTooLong,
    #[error("URI is not an absolute local file URI")]
    InvalidUri,
    #[error("drop contains too many paths")]
    TooManyPaths,
    #[error("path is missing, ambiguous, or has an unsupported filesystem type")]
    UnsupportedPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XdndCommand {
    Cancel,
    SetEnabled(bool),
    Shutdown,
}

/// Atoms cached by the destination worker.
#[derive(Debug, Clone, Copy)]
pub struct XdndAtoms {
    pub xdnd_aware: Atom,
    pub xdnd_enter: Atom,
    pub xdnd_position: Atom,
    pub xdnd_status: Atom,
    pub xdnd_leave: Atom,
    pub xdnd_drop: Atom,
    pub xdnd_finished: Atom,
    pub xdnd_type_list: Atom,
    pub xdnd_action_copy: Atom,
    pub xdnd_selection: Atom,
    pub text_uri_list: Atom,
    pub entropy_xdnd_target: Atom,
    pub entropy_drag_target: Atom,
}

impl XdndAtoms {
    fn intern(conn: &RustConnection) -> Result<Self, XdndError> {
        let xdnd_aware = conn.intern_atom(false, b"XdndAware")?;
        let xdnd_enter = conn.intern_atom(false, b"XdndEnter")?;
        let xdnd_position = conn.intern_atom(false, b"XdndPosition")?;
        let xdnd_status = conn.intern_atom(false, b"XdndStatus")?;
        let xdnd_leave = conn.intern_atom(false, b"XdndLeave")?;
        let xdnd_drop = conn.intern_atom(false, b"XdndDrop")?;
        let xdnd_finished = conn.intern_atom(false, b"XdndFinished")?;
        let xdnd_type_list = conn.intern_atom(false, b"XdndTypeList")?;
        let xdnd_action_copy = conn.intern_atom(false, b"XdndActionCopy")?;
        let xdnd_selection = conn.intern_atom(false, b"XdndSelection")?;
        let text_uri_list = conn.intern_atom(false, b"text/uri-list")?;
        let entropy_xdnd_target = conn.intern_atom(false, b"ENTROPY_XDND_SELECTION_PAYLOAD")?;
        let entropy_drag_target = conn.intern_atom(false, b"ENTROPY_XDND_TARGET")?;

        Ok(Self {
            xdnd_aware: xdnd_aware.reply()?.atom,
            xdnd_enter: xdnd_enter.reply()?.atom,
            xdnd_position: xdnd_position.reply()?.atom,
            xdnd_status: xdnd_status.reply()?.atom,
            xdnd_leave: xdnd_leave.reply()?.atom,
            xdnd_drop: xdnd_drop.reply()?.atom,
            xdnd_finished: xdnd_finished.reply()?.atom,
            xdnd_type_list: xdnd_type_list.reply()?.atom,
            xdnd_action_copy: xdnd_action_copy.reply()?.atom,
            xdnd_selection: xdnd_selection.reply()?.atom,
            text_uri_list: text_uri_list.reply()?.atom,
            entropy_xdnd_target: entropy_xdnd_target.reply()?.atom,
            entropy_drag_target: entropy_drag_target.reply()?.atom,
        })
    }
}

/// Handle for the event-driven XDND worker.
pub struct XdndController {
    command_tx: Sender<XdndCommand>,
    wake_writer: UnixStream,
    event_rx: Receiver<TriggerEvent>,
    worker_thread: Option<JoinHandle<()>>,
}

impl XdndController {
    /// Create the destination window and subscribe to XFixes owner changes.
    pub fn spawn(config: XdndConfig) -> Result<Self, XdndError> {
        let (command_tx, command_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let (wake_reader, wake_writer) = UnixStream::pair()?;
        wake_reader.set_nonblocking(true)?;
        wake_writer.set_nonblocking(true)?;
        let (init_tx, init_rx) = mpsc::channel();

        let worker_thread = thread::Builder::new()
            .name("entropy-xdnd-target".to_string())
            .spawn(
                move || match XdndWorker::new(config, command_rx, event_tx, wake_reader) {
                    Ok(mut worker) => {
                        let _ = init_tx.send(Ok(()));
                        worker.run();
                    }
                    Err(error) => {
                        let _ = init_tx.send(Err(error));
                    }
                },
            )?;

        init_rx.recv().map_err(|_| XdndError::ChannelClosed)??;

        Ok(Self {
            command_tx,
            wake_writer,
            event_rx,
            worker_thread: Some(worker_thread),
        })
    }

    fn send_command(&self, command: XdndCommand) {
        if self.command_tx.send(command).is_ok() {
            let _ = (&self.wake_writer).write(&[1]);
        }
    }
    /// Enable or disable detection without destroying the worker.
    pub fn set_enabled(&self, enabled: bool) {
        self.send_command(XdndCommand::SetEnabled(enabled));
    }

    /// Stop the worker, unmap/destroy its target, and join its thread.
    pub fn shutdown(&mut self) {
        self.send_command(XdndCommand::Shutdown);
        if let Some(thread) = self.worker_thread.take() {
            let _ = thread.join();
        }
    }
}

impl Trigger for XdndController {
    fn try_recv_event(&self) -> Option<TriggerEvent> {
        self.event_rx.try_recv().ok()
    }

    fn cancel(&self) {
        self.send_command(XdndCommand::Cancel);
    }
}

impl Drop for XdndController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Debug, Clone)]
struct DragCandidate {
    owner: Window,
    origin: Point,
    owner_seen: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransferPurpose {
    Preview,
    Drop,
}

#[derive(Debug, Clone)]
struct PendingTransfer {
    purpose: TransferPurpose,
    property: Atom,
    timestamp: u32,
    source_window: Window,
    requested_at: Instant,
}

#[derive(Debug, Clone)]
struct ActiveDrag {
    source_window: Window,
    version: u32,
    supports_uri_list: bool,
    source_time: u32,
    last_position: Point,
    pending_transfer: Option<PendingTransfer>,
    prefetched_paths: Option<Vec<PathBuf>>,
    drop_received: bool,
}

/// Source identity guard shared by every XDND message handler.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct DragIdentity {
    candidate_owner: Option<Window>,
    entered_source: Option<Window>,
}

impl DragIdentity {
    fn arm(&mut self, owner: Window) {
        self.candidate_owner = Some(owner);
        self.entered_source = None;
    }

    fn enter(&mut self, source: Window, selection_owner: Window) -> bool {
        let accepted = self.candidate_owner == Some(source) && selection_owner == source;
        if accepted {
            self.entered_source = Some(source);
        }
        accepted
    }

    fn matches(&self, source: Window) -> bool {
        self.entered_source == Some(source)
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

struct XdndWorker {
    conn: RustConnection,
    root: Window,
    window: Window,
    atoms: XdndAtoms,
    narrow_keycodes: NarrowKeycodes,
    config: XdndConfig,
    command_rx: Receiver<XdndCommand>,
    event_tx: Sender<TriggerEvent>,
    wake_reader: UnixStream,
    candidate: Option<DragCandidate>,
    active_drag: Option<ActiveDrag>,
    identity: DragIdentity,
    is_mapped: bool,
    target_anchor: Option<Point>,
    last_modifiers: ModifierSnapshot,
    button_released_at: Option<Instant>,
    transfer_generation: u64,
    enabled: bool,
    running: bool,
}

impl XdndWorker {
    fn new(
        config: XdndConfig,
        command_rx: Receiver<XdndCommand>,
        event_tx: Sender<TriggerEvent>,
        wake_reader: UnixStream,
    ) -> Result<Self, XdndError> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or(XdndError::XfixesUnavailable)?;
        let root = screen.root;
        let atoms = XdndAtoms::intern(&conn)?;

        if conn
            .extension_information(xfixes::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Err(XdndError::XfixesUnavailable);
        }
        xfixes::query_version(&conn, 5, 0)?.reply()?;

        let min_keycode = conn.setup().min_keycode;
        let max_keycode = conn.setup().max_keycode;
        let keycode_count = max_keycode
            .checked_sub(min_keycode)
            .and_then(|delta| delta.checked_add(1))
            .ok_or(XdndError::XfixesUnavailable)?;
        let mapping = conn
            .get_keyboard_mapping(min_keycode, keycode_count)?
            .reply()?;
        let narrow_keycodes = resolve_narrow_keycodes_from_mapping(
            min_keycode,
            mapping.keysyms_per_keycode,
            &mapping.keysyms,
        );

        let window = conn.generate_id()?;
        conn.create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new()
                .override_redirect(1)
                .event_mask(EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms.xdnd_aware,
            AtomEnum::ATOM,
            &[XDND_VERSION],
        )?
        .check()?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms.entropy_drag_target,
            AtomEnum::CARDINAL,
            &[1],
        )?
        .check()?;

        xfixes::select_selection_input(
            &conn,
            root,
            atoms.xdnd_selection,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?
        .check()?;
        conn.flush()?;

        Ok(Self {
            conn,
            root,
            window,
            atoms,
            narrow_keycodes,
            config: XdndConfig {
                target_size: config.target_size.max(1),
                motion_threshold_px: config.motion_threshold_px.clamp(4, 64),
                hover_delay: config.hover_delay,
            },
            command_rx,
            event_tx,
            wake_reader,
            candidate: None,
            active_drag: None,
            identity: DragIdentity::default(),
            is_mapped: false,
            target_anchor: None,
            last_modifiers: ModifierSnapshot::NONE,
            button_released_at: None,
            enabled: true,
            transfer_generation: 0,
            running: true,
        })
    }

    fn run(&mut self) {
        if let Err(error) = self.run_loop() {
            eprintln!("[drag-error] run_loop failed: {error}");
            self.cancel_active(CancelReason::DaemonError);
            let _ = self.event_tx.send(TriggerEvent::Failed {
                message: error.to_string(),
            });
        }
        self.cleanup();
    }

    fn run_loop(&mut self) -> Result<(), XdndError> {
        let x_fd = self.conn.stream().as_raw_fd();
        let wake_fd = self.wake_reader.as_raw_fd();
        let mut poll_fds = [
            libc::pollfd {
                fd: x_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        while self.running {
            let timeout = if self.is_tracking_drag() {
                ACTIVE_POLL_MS
            } else {
                -1
            };
            for poll_fd in &mut poll_fds {
                poll_fd.revents = 0;
            }
            let result = unsafe { libc::poll(poll_fds.as_mut_ptr(), poll_fds.len() as _, timeout) };
            if result < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error.into());
            }

            if poll_fds[1].revents & libc::POLLIN != 0 {
                self.drain_wake_pipe();
                self.process_commands();
            }
            if !self.running {
                break;
            }

            if poll_fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(XdndError::ChannelClosed);
            }
            // x11rb can buffer events while waiting for a reply in
            // `poll_active_state`; the socket may then have no POLLIN edge.
            // Drain the connection queue on every active tick, not only when
            // libc::poll reports readable bytes.
            self.drain_x11_events()?;
            if self.running && self.is_tracking_drag() {
                self.poll_active_state()?;
                self.drain_x11_events()?;
            }
        }
        Ok(())
    }

    fn drain_x11_events(&mut self) -> Result<(), XdndError> {
        while let Some(event) = self.conn.poll_for_event()? {
            self.handle_x11_event(event)?;
            if !self.running {
                break;
            }
        }
        Ok(())
    }

    fn is_tracking_drag(&self) -> bool {
        self.candidate.is_some() || self.active_drag.is_some() || self.is_mapped
    }

    fn drain_wake_pipe(&mut self) {
        let mut buffer = [0_u8; 64];
        loop {
            match self.wake_reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }

    fn process_commands(&mut self) {
        while let Ok(command) = self.command_rx.try_recv() {
            match command {
                XdndCommand::Cancel => self.cancel_active(CancelReason::Requested),
                XdndCommand::SetEnabled(enabled) => {
                    self.enabled = enabled;
                    if !enabled {
                        self.cancel_active(CancelReason::Requested);
                    }
                }
                XdndCommand::Shutdown => {
                    self.cancel_active(CancelReason::Shutdown);
                    self.running = false;
                    return;
                }
            }
        }
    }

    fn handle_x11_event(&mut self, event: Event) -> Result<(), XdndError> {
        match event {
            Event::XfixesSelectionNotify(event) if event.selection == self.atoms.xdnd_selection => {
                self.handle_owner_change(event.owner)?;
            }
            Event::ClientMessage(message) => {
                if message.window == self.window {
                    if message.type_ == self.atoms.xdnd_enter {
                        self.handle_xdnd_enter(message)?;
                    } else if message.type_ == self.atoms.xdnd_position {
                        self.handle_xdnd_position(message)?;
                    } else if message.type_ == self.atoms.xdnd_leave {
                        self.handle_xdnd_leave(message);
                    } else if message.type_ == self.atoms.xdnd_drop {
                        self.handle_xdnd_drop(message)?;
                    }
                }
            }
            Event::SelectionNotify(notify) => self.handle_selection_notify(notify)?,
            Event::DestroyNotify(event) if event.window == self.window => {
                self.running = false;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_owner_change(&mut self, owner: Window) -> Result<(), XdndError> {
        if !self.enabled {
            return Ok(());
        }
        if owner == x11rb::NONE {
            if self.is_tracking_drag() {
                self.cancel_active(CancelReason::SourceCancelled);
            }
            return Ok(());
        }

        if self.is_tracking_drag() {
            self.cancel_active(CancelReason::SourceCancelled);
        }

        let pointer = self.conn.query_pointer(self.root)?.reply()?;
        let mask: u16 = pointer.mask.into();
        if mask & MASK_BUTTON1 == 0 {
            return Ok(());
        }

        let origin = Point::new(i32::from(pointer.root_x), i32::from(pointer.root_y));
        self.candidate = Some(DragCandidate {
            owner,
            origin,
            owner_seen: Instant::now(),
        });
        self.identity.arm(owner);
        self.last_modifiers = ModifierSnapshot::NONE;
        self.button_released_at = None;
        eprintln!("[drag] owner-acquired window={owner:#x}");
        Ok(())
    }

    fn poll_active_state(&mut self) -> Result<(), XdndError> {
        let pointer_cookie = self.conn.query_pointer(self.root)?;
        let keymap_cookie = self.conn.query_keymap()?;
        let pointer = pointer_cookie.reply()?;
        let keymap = keymap_cookie.reply()?;
        let mask: u16 = pointer.mask.into();
        let point = Point::new(i32::from(pointer.root_x), i32::from(pointer.root_y));
        let button1 = mask & MASK_BUTTON1 != 0;

        if self.candidate.is_some() && !self.is_mapped {
            if !button1 {
                self.cancel_active(CancelReason::ButtonReleased);
                return Ok(());
            }
            let (origin, owner_seen) = self
                .candidate
                .as_ref()
                .map(|candidate| (candidate.origin, candidate.owner_seen))
                .expect("candidate checked");
            let dx = i64::from(point.x - origin.x);
            let dy = i64::from(point.y - origin.y);
            let threshold = i64::from(self.config.motion_threshold_px);
            if dx * dx + dy * dy >= threshold * threshold
                && owner_seen.elapsed() >= self.config.hover_delay
            {
                let threshold_crossed = Instant::now();
                self.map_target(point)?;
                let owner_to_map = owner_seen.elapsed();
                let threshold_to_map = threshold_crossed.elapsed();
                eprintln!(
                    "[drag] target-mapped owner_to_map_ms={:.3} threshold_to_map_ms={:.3} anchor={},{}",
                    owner_to_map.as_secs_f64() * 1000.0,
                    threshold_to_map.as_secs_f64() * 1000.0,
                    point.x,
                    point.y
                );
                self.emit(TriggerEvent::Started {
                    anchor: point,
                    owner_to_map,
                    threshold_to_map,
                });
            }
        }

        if !self.is_mapped {
            return Ok(());
        }

        self.raise_target()?;
        let modifiers = ModifierMaskState::from_mask(mask).to_modifier_snapshot();
        if modifiers != self.last_modifiers {
            self.last_modifiers = modifiers;
            self.emit(TriggerEvent::ModifiersChanged { modifiers });
        }

        if self.narrow_keycodes.inspect(&keymap.keys).escape_pressed {
            self.cancel_active(CancelReason::Escape);
            return Ok(());
        }

        let transfer_expired = self
            .active_drag
            .as_ref()
            .and_then(|drag| drag.pending_transfer.as_ref())
            .is_some_and(|pending| pending.requested_at.elapsed() >= TRANSFER_TIMEOUT);
        if transfer_expired {
            if self
                .active_drag
                .as_ref()
                .is_some_and(|drag| drag.drop_received)
            {
                self.reject_drop(CancelReason::Rejected)?;
            } else {
                self.cancel_active(CancelReason::Rejected);
            }
            return Ok(());
        }

        let drop_received = self
            .active_drag
            .as_ref()
            .is_some_and(|drag| drag.drop_received);
        if button1 || drop_received {
            self.button_released_at = None;
        } else if let Some(released_at) = self.button_released_at {
            if released_at.elapsed() >= BUTTON_RELEASE_GRACE {
                self.cancel_active(CancelReason::ButtonReleased);
            }
        } else {
            self.button_released_at = Some(Instant::now());
        }
        Ok(())
    }

    fn map_target(&mut self, point: Point) -> Result<(), XdndError> {
        let size = self.config.target_size;
        let half = i32::try_from(size / 2).unwrap_or(i32::MAX);
        self.conn
            .configure_window(
                self.window,
                &ConfigureWindowAux::new()
                    .x(point.x.saturating_sub(half))
                    .y(point.y.saturating_sub(half))
                    .width(size)
                    .height(size)
                    .stack_mode(StackMode::ABOVE),
            )?
            .check()?;
        self.conn.map_window(self.window)?.check()?;
        self.conn.flush()?;
        self.is_mapped = true;
        self.target_anchor = Some(point);
        Ok(())
    }

    fn raise_target(&self) -> Result<(), XdndError> {
        self.conn
            .configure_window(
                self.window,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            )?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }

    fn handle_xdnd_enter(&mut self, message: ClientMessageEvent) -> Result<(), XdndError> {
        if !self.is_mapped {
            return Ok(());
        }
        let data = message.data.as_data32();
        let source_window = data[0];
        let advertised_version = (data[1] >> 24) & 0xff;
        let selection_owner = self
            .conn
            .get_selection_owner(self.atoms.xdnd_selection)?
            .reply()?
            .owner;
        if !self.identity.enter(source_window, selection_owner) {
            return Ok(());
        }

        let supports_uri_list =
            advertised_version >= 3 && self.source_offers_uri_list(source_window, data)?;
        self.active_drag = Some(ActiveDrag {
            source_window,
            version: advertised_version.min(XDND_VERSION),
            supports_uri_list,
            source_time: x11rb::CURRENT_TIME,
            last_position: self
                .candidate
                .as_ref()
                .map_or(Point::new(0, 0), |candidate| candidate.origin),
            pending_transfer: None,
            prefetched_paths: None,
            drop_received: false,
        });
        eprintln!(
            "[drag] enter source={source_window:#x} version={} uri_list={supports_uri_list}",
            advertised_version.min(XDND_VERSION)
        );
        Ok(())
    }

    fn source_offers_uri_list(
        &self,
        source_window: Window,
        data: [u32; 5],
    ) -> Result<bool, XdndError> {
        if data[1] & 1 == 0 {
            return Ok([data[2], data[3], data[4]].contains(&self.atoms.text_uri_list));
        }

        let reply = self
            .conn
            .get_property(
                false,
                source_window,
                self.atoms.xdnd_type_list,
                AtomEnum::ATOM,
                0,
                (MAX_DROPPED_PATHS + 1) as u32,
            )?
            .reply()?;
        if reply.type_ != u32::from(AtomEnum::ATOM) || reply.format != 32 || reply.bytes_after != 0
        {
            return Ok(false);
        }
        Ok(reply
            .value32()
            .is_some_and(|mut atoms| atoms.any(|atom| atom == self.atoms.text_uri_list)))
    }

    fn handle_xdnd_position(&mut self, message: ClientMessageEvent) -> Result<(), XdndError> {
        let data = message.data.as_data32();
        let source_window = data[0];
        let root_point = Point::new((data[2] >> 16) as i16 as i32, data[2] as i16 as i32);
        let source_time = data[3];
        let protocol_valid = self.identity.matches(source_window)
            && self
                .active_drag
                .as_ref()
                .is_some_and(|drag| drag.supports_uri_list);
        let accepted = protocol_valid
            && self
                .target_anchor
                .is_some_and(|anchor| is_action_ring(anchor, root_point, self.config.target_size));

        if protocol_valid {
            if let Some(drag) = self.active_drag.as_mut() {
                drag.source_time = source_time;
                drag.last_position = root_point;
            }
            self.emit(TriggerEvent::PointerMoved { root_point });
        }
        if protocol_valid {
            if let Err(error) = self.send_xdnd_status(source_window, accepted) {
                if matches!(
                    error,
                    XdndError::Reply(x11rb::errors::ReplyError::X11Error(_))
                ) {
                    self.cancel_active(CancelReason::SourceCancelled);
                    return Ok(());
                }
                return Err(error);
            }
        }

        let should_preview = protocol_valid
            && self.active_drag.as_ref().is_some_and(|drag| {
                drag.pending_transfer.is_none() && drag.prefetched_paths.is_none()
            });
        if should_preview {
            self.request_selection(TransferPurpose::Preview, source_time)?;
        }
        Ok(())
    }

    fn send_xdnd_status(&self, source_window: Window, accepted: bool) -> Result<(), XdndError> {
        // Bit 0 accepts the drop. Bit 1 requests every Position message so hover
        // is always derived from the XDND transaction, never window motion events.
        let flags = if accepted { 0b11 } else { 0 };
        let status = ClientMessageEvent::new(
            32,
            source_window,
            self.atoms.xdnd_status,
            [self.window, flags, 0, 0, self.atoms.xdnd_action_copy],
        );
        self.conn
            .send_event(false, source_window, EventMask::NO_EVENT, status)?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }

    fn handle_xdnd_leave(&mut self, message: ClientMessageEvent) {
        let source_window = message.data.as_data32()[0];
        if self.identity.matches(source_window) {
            self.cancel_active(CancelReason::LeftTarget);
        }
    }

    fn handle_xdnd_drop(&mut self, message: ClientMessageEvent) -> Result<(), XdndError> {
        let data = message.data.as_data32();
        let source_window = data[0];
        let identity_matches = self.identity.matches(source_window);
        let in_ring = self.target_anchor.is_some_and(|anchor| {
            is_action_ring(
                anchor,
                self.active_drag
                    .as_ref()
                    .map_or(anchor, |drag| drag.last_position),
                self.config.target_size,
            )
        });
        if !identity_matches {
            return Ok(());
        }
        if !in_ring {
            self.reject_drop(CancelReason::Rejected)?;
            return Ok(());
        }

        let Some(drag) = self.active_drag.as_mut() else {
            return Ok(());
        };
        drag.drop_received = true;
        let drop_time = if data[2] == x11rb::CURRENT_TIME {
            drag.source_time
        } else {
            data[2]
        };

        if let Some(paths) = drag.prefetched_paths.clone() {
            match validate_local_paths(&paths) {
                Ok(paths) => self.complete_drop(paths)?,
                Err(_) => self.reject_drop(CancelReason::Rejected)?,
            }
        } else if drag.pending_transfer.is_none() {
            self.request_selection(TransferPurpose::Drop, drop_time)?;
        }
        Ok(())
    }

    fn request_selection(
        &mut self,
        purpose: TransferPurpose,
        timestamp: u32,
    ) -> Result<(), XdndError> {
        let Some(drag) = self.active_drag.as_ref() else {
            return Ok(());
        };
        if drag.pending_transfer.is_some() {
            return Ok(());
        }
        let source_window = drag.source_window;
        self.transfer_generation = self.transfer_generation.wrapping_add(1);
        let property_name = format!("ENTROPY_XDND_SELECTION_{}", self.transfer_generation);
        let property = self
            .conn
            .intern_atom(false, property_name.as_bytes())?
            .reply()?
            .atom;
        self.conn.delete_property(self.window, property)?.check()?;
        self.conn.convert_selection(
            self.window,
            self.atoms.xdnd_selection,
            self.atoms.text_uri_list,
            property,
            timestamp,
        )?;
        self.conn.flush()?;
        if let Some(drag) = self.active_drag.as_mut() {
            drag.pending_transfer = Some(PendingTransfer {
                purpose,
                property,
                timestamp,
                source_window,
                requested_at: Instant::now(),
            });
        }
        Ok(())
    }

    fn handle_selection_notify(
        &mut self,
        notify: xproto::SelectionNotifyEvent,
    ) -> Result<(), XdndError> {
        let Some(pending) = self
            .active_drag
            .as_ref()
            .and_then(|drag| drag.pending_transfer.as_ref())
            .cloned()
        else {
            return Ok(());
        };
        let fields_match = notify.requestor == self.window
            && notify.selection == self.atoms.xdnd_selection
            && notify.target == self.atoms.text_uri_list
            && notify.time == pending.timestamp
            && (notify.property == pending.property || notify.property == x11rb::NONE);
        if !fields_match {
            return Ok(());
        }
        let owner = self
            .conn
            .get_selection_owner(self.atoms.xdnd_selection)?
            .reply()?
            .owner;
        if owner != pending.source_window {
            return Ok(());
        }
        if let Some(drag) = self.active_drag.as_mut() {
            drag.pending_transfer = None;
        }
        let paths = if notify.property == pending.property {
            self.read_selection_payload(pending.property)
        } else {
            Err(UriListError::InvalidUri)
        };
        let purpose = pending.purpose;

        match (purpose, paths) {
            (TransferPurpose::Preview, Ok(paths)) => {
                let drop_received = self
                    .active_drag
                    .as_ref()
                    .is_some_and(|drag| drag.drop_received);
                if let Some(drag) = self.active_drag.as_mut() {
                    drag.prefetched_paths = Some(paths.clone());
                }
                eprintln!(
                    "[drag] preview paths={} drop_received={}",
                    paths.len(),
                    drop_received
                );
                self.emit(TriggerEvent::SelectionAvailable {
                    paths: paths.clone(),
                });
                if drop_received {
                    self.complete_drop(paths)?;
                }
            }
            (TransferPurpose::Preview, Err(_)) => {
                let (drop_received, source_time) = self
                    .active_drag
                    .as_ref()
                    .map_or((false, x11rb::CURRENT_TIME), |drag| {
                        (drag.drop_received, drag.source_time)
                    });
                if drop_received {
                    self.request_selection(TransferPurpose::Drop, source_time)?;
                }
            }
            (TransferPurpose::Drop, Ok(paths)) => self.complete_drop(paths)?,
            (TransferPurpose::Drop, Err(_)) => self.reject_drop(CancelReason::Rejected)?,
        }
        Ok(())
    }

    fn read_selection_payload(&self, property: Atom) -> Result<Vec<PathBuf>, UriListError> {
        let reply = self
            .conn
            .get_property(
                true,
                self.window,
                property,
                AtomEnum::ANY,
                0,
                (MAX_SELECTION_PAYLOAD_BYTES / 4 + 1) as u32,
            )
            .map_err(|_| UriListError::InvalidUri)?
            .reply()
            .map_err(|_| UriListError::InvalidUri)?;
        if reply.type_ != self.atoms.text_uri_list
            || reply.format != 8
            || reply.bytes_after != 0
            || reply.value.len() > MAX_SELECTION_PAYLOAD_BYTES
        {
            return Err(UriListError::InvalidUri);
        }
        let payload = std::str::from_utf8(&reply.value).map_err(|_| UriListError::InvalidUri)?;
        parse_and_validate_uri_list(payload)
    }

    fn complete_drop(&mut self, paths: Vec<PathBuf>) -> Result<(), XdndError> {
        self.delete_pending_transfer_property();
        let Some(drag) = self.active_drag.take() else {
            return Ok(());
        };
        let root_point = drag.last_position;
        self.send_xdnd_finished(drag.source_window, true)?;
        self.unmap_target();
        self.candidate = None;
        self.identity.reset();
        self.button_released_at = None;
        eprintln!("[drag] drop accepted=true paths={}", paths.len());
        self.emit(TriggerEvent::Commit { paths, root_point });
        Ok(())
    }

    fn reject_drop(&mut self, reason: CancelReason) -> Result<(), XdndError> {
        self.delete_pending_transfer_property();
        if let Some(drag) = self.active_drag.take() {
            self.send_xdnd_finished(drag.source_window, false)?;
        }
        self.unmap_target();
        self.candidate = None;
        self.identity.reset();
        self.button_released_at = None;
        eprintln!("[drag] drop accepted=false reason={reason:?}");
        self.emit(TriggerEvent::Cancelled { reason });
        Ok(())
    }

    fn send_xdnd_finished(&self, source_window: Window, success: bool) -> Result<(), XdndError> {
        // The action is Copy even on rejection. A source must never infer Move or
        // Link and therefore must never delete or relocate its original.
        let finished = ClientMessageEvent::new(
            32,
            source_window,
            self.atoms.xdnd_finished,
            [
                self.window,
                u32::from(success),
                self.atoms.xdnd_action_copy,
                0,
                0,
            ],
        );
        match self
            .conn
            .send_event(false, source_window, EventMask::NO_EVENT, finished)?
            .check()
        {
            Ok(()) | Err(x11rb::errors::ReplyError::X11Error(_)) => {}
            Err(error) => return Err(error.into()),
        }
        self.conn.flush()?;
        Ok(())
    }

    fn cancel_active(&mut self, reason: CancelReason) {
        self.delete_pending_transfer_property();
        let had_active = self.is_tracking_drag();
        if let Some(drag) = self.active_drag.take()
            && drag.drop_received
        {
            let _ = self.send_xdnd_finished(drag.source_window, false);
        }
        self.unmap_target();
        self.candidate = None;
        self.identity.reset();
        self.last_modifiers = ModifierSnapshot::NONE;
        self.button_released_at = None;
        if had_active && reason != CancelReason::Shutdown {
            eprintln!("[drag] end reason={reason:?}");
            self.emit(TriggerEvent::Cancelled { reason });
        }
    }

    fn delete_pending_transfer_property(&self) {
        if let Some(property) = self
            .active_drag
            .as_ref()
            .and_then(|drag| drag.pending_transfer.as_ref())
            .map(|pending| pending.property)
        {
            let _ = self.conn.delete_property(self.window, property);
        }
    }

    fn unmap_target(&mut self) {
        if self.is_mapped {
            let _ = self.conn.unmap_window(self.window);
            let _ = self
                .conn
                .delete_property(self.window, self.atoms.entropy_xdnd_target);
            let _ = self.conn.flush();
            self.is_mapped = false;
        }
        self.target_anchor = None;
    }

    fn emit(&mut self, event: TriggerEvent) {
        if self.event_tx.send(event).is_err() {
            self.running = false;
        }
    }

    fn cleanup(&mut self) {
        self.unmap_target();
        let _ = xfixes::select_selection_input(
            &self.conn,
            self.root,
            self.atoms.xdnd_selection,
            SelectionEventMask::default(),
        );
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}

/// Parse and validate a complete `text/uri-list` transaction.
///
/// One invalid, missing, special, or symlinked path rejects the entire payload;
/// valid siblings are never processed as a partial transaction.
pub fn parse_and_validate_uri_list(payload: &str) -> Result<Vec<PathBuf>, UriListError> {
    if payload.len() > MAX_SELECTION_PAYLOAD_BYTES {
        return Err(UriListError::InvalidUri);
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut records = 0_usize;

    for raw_line in payload.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        records += 1;
        if records > MAX_DROPPED_PATHS {
            return Err(UriListError::TooManyPaths);
        }
        if line.len() > MAX_URI_LINE_BYTES {
            return Err(UriListError::LineTooLong);
        }
        let path = parse_local_file_uri(line).ok_or(UriListError::InvalidUri)?;
        if !seen.insert(path.clone()) {
            continue;
        }
        validate_local_path(&path)?;
        paths.push(path);
    }

    if paths.is_empty() {
        Err(UriListError::Empty)
    } else {
        Ok(paths)
    }
}

/// Revalidate paths immediately before dispatching an action.
pub fn validate_local_paths(paths: &[PathBuf]) -> Result<Vec<PathBuf>, UriListError> {
    if paths.is_empty() {
        return Err(UriListError::Empty);
    }
    if paths.len() > MAX_DROPPED_PATHS {
        return Err(UriListError::TooManyPaths);
    }
    let mut validated = Vec::with_capacity(paths.len());
    let mut seen = HashSet::with_capacity(paths.len());
    for path in paths {
        validate_local_path(path)?;
        if seen.insert(path.clone()) {
            validated.push(path.clone());
        }
    }
    Ok(validated)
}

fn validate_local_path(path: &Path) -> Result<(), UriListError> {
    if !path.is_absolute()
        || path == Path::new("/")
        || path.as_os_str().as_bytes().len() > libc::PATH_MAX as usize
    {
        return Err(UriListError::UnsupportedPath);
    }

    let mut current = PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        match component {
            Component::RootDir => current.push(Path::new("/")),
            Component::Normal(name) => current.push(name),
            Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                return Err(UriListError::UnsupportedPath);
            }
        }
        if current == Path::new("/") {
            continue;
        }
        let metadata =
            std::fs::symlink_metadata(&current).map_err(|_| UriListError::UnsupportedPath)?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            return Err(UriListError::UnsupportedPath);
        }
        if components.peek().is_some() {
            if !file_type.is_dir() {
                return Err(UriListError::UnsupportedPath);
            }
        } else if !file_type.is_file() && !file_type.is_dir() {
            return Err(UriListError::UnsupportedPath);
        }
    }
    Ok(())
}

/// Parse one absolute local `file://` URI without canonicalizing or following links.
pub fn parse_local_file_uri(uri: &str) -> Option<PathBuf> {
    let remainder = uri.strip_prefix("file://")?;
    let path_part = if remainder.starts_with('/') {
        remainder
    } else if let Some(path) = remainder.strip_prefix("localhost") {
        if !path.starts_with('/') {
            return None;
        }
        path
    } else {
        let path = remainder.strip_prefix("127.0.0.1")?;
        if !path.starts_with('/') {
            return None;
        }
        path
    };
    if path_part.contains(['?', '#']) {
        return None;
    }

    let decoded = percent_decode(path_part.as_bytes())?;
    if decoded.is_empty() || decoded.contains(&0) {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(decoded)))
}

/// Strict percent-decoder used for URI paths.
pub fn percent_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = *bytes.get(index + 1)?;
            let low = *bytes.get(index + 2)?;
            result.push((hex_digit(high)? << 4) | hex_digit(low)?);
            index += 3;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }
    Some(result)
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{FileTypeExt as _, symlink};

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn drag_identity_rejects_wrong_or_stale_sources() {
        let mut identity = DragIdentity::default();
        identity.arm(41);
        assert!(!identity.enter(42, 42));
        assert!(!identity.enter(41, 42));
        assert!(identity.enter(41, 41));
        assert!(identity.matches(41));
        assert!(!identity.matches(42));
        identity.reset();
        assert!(!identity.matches(41));
    }

    #[test]
    fn percent_decode_is_strict() {
        assert_eq!(
            percent_decode(b"hello%20world"),
            Some(b"hello world".to_vec())
        );
        assert_eq!(percent_decode(b"%2Ftmp%2Ffoo"), Some(b"/tmp/foo".to_vec()));
        assert_eq!(percent_decode(b"%2"), None);
        assert_eq!(percent_decode(b"%ZZ"), None);
        assert_eq!(percent_decode(b"foo%"), None);
    }

    #[test]
    fn local_file_uri_rejects_remote_query_and_non_file_schemes() {
        assert_eq!(
            parse_local_file_uri("file:///home/user/test.txt"),
            Some(PathBuf::from("/home/user/test.txt"))
        );
        assert_eq!(
            parse_local_file_uri("file://localhost/tmp/sample%20file.pdf"),
            Some(PathBuf::from("/tmp/sample file.pdf"))
        );
        assert_eq!(parse_local_file_uri("file://remote/share/file"), None);
        assert_eq!(parse_local_file_uri("file:/tmp/file"), None);
        assert_eq!(parse_local_file_uri("https://example.test/file"), None);
        assert_eq!(parse_local_file_uri("file:///tmp/file?query"), None);
        assert_eq!(parse_local_file_uri("file:///tmp/bad%00path"), None);
    }

    #[test]
    fn uri_list_accepts_regular_files_directories_and_deduplicates() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("sample file.txt");
        let folder = dir.path().join("folder");
        std::fs::write(&file, b"payload").unwrap();
        std::fs::create_dir(&folder).unwrap();
        let encoded_file = file.to_string_lossy().replace(' ', "%20");
        let payload = format!(
            "# comment\r\nfile://{encoded_file}\r\nfile://{}\r\nfile://{encoded_file}\r\n",
            folder.display()
        );
        assert_eq!(
            parse_and_validate_uri_list(&payload).unwrap(),
            vec![file, folder]
        );
    }

    #[test]
    fn one_invalid_entry_rejects_the_entire_uri_transaction() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("valid.txt");
        std::fs::write(&file, b"valid").unwrap();
        let payload = format!(
            "file://{}\r\nhttps://example.test/not-local\r\n",
            file.display()
        );
        assert_eq!(
            parse_and_validate_uri_list(&payload),
            Err(UriListError::InvalidUri)
        );
    }

    #[test]
    fn uri_list_rejects_missing_symlink_and_device_entries() {
        let dir = tempdir().unwrap();
        let regular = dir.path().join("regular.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&regular, b"data").unwrap();
        symlink(&regular, &link).unwrap();

        assert_eq!(
            parse_and_validate_uri_list(&format!("file://{}\r\n", link.display())),
            Err(UriListError::UnsupportedPath)
        );
        assert_eq!(
            parse_and_validate_uri_list("file:///definitely/missing/entropy\r\n"),
            Err(UriListError::UnsupportedPath)
        );
        assert!(
            std::fs::metadata("/dev/null")
                .unwrap()
                .file_type()
                .is_char_device()
        );
        assert_eq!(
            parse_and_validate_uri_list("file:///dev/null\r\n"),
            Err(UriListError::UnsupportedPath)
        );
    }

    #[test]
    fn uri_list_rejects_a_symlink_in_a_parent_component() {
        let dir = tempdir().unwrap();
        let real = dir.path().join("real");
        let alias = dir.path().join("alias");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("file.txt"), b"data").unwrap();
        symlink(&real, &alias).unwrap();
        assert_eq!(
            validate_local_paths(&[alias.join("file.txt")]),
            Err(UriListError::UnsupportedPath)
        );
    }

    #[test]
    fn uri_list_rejects_fifo_and_socket() {
        let dir = tempdir().unwrap();
        let fifo = dir.path().join("fifo.pipe");
        let socket = dir.path().join("sock");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        unsafe {
            assert_eq!(libc::mkfifo(c_fifo.as_ptr(), 0o600), 0);
        }
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert_eq!(
            validate_local_paths(&[fifo]),
            Err(UriListError::UnsupportedPath)
        );
        assert_eq!(
            validate_local_paths(&[socket]),
            Err(UriListError::UnsupportedPath)
        );
        drop(listener);
    }

    #[test]
    fn uri_list_rejects_excess_records_before_validation() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("item.txt");
        std::fs::write(&file, b"data").unwrap();
        let mut payload = String::new();
        for _ in 0..(MAX_DROPPED_PATHS + 1) {
            payload.push_str(&format!("file://{}\r\n", file.display()));
        }
        assert_eq!(
            parse_and_validate_uri_list(&payload),
            Err(UriListError::TooManyPaths)
        );
    }

    #[test]
    fn action_ring_geometry() {
        let anchor = Point::new(400, 300);
        let size = 360;
        // Center point is dead zone
        assert!(!is_action_ring(anchor, anchor, size));
        // Inside center dead zone (radius = 180 * 0.24 = 43.2px)
        assert!(!is_action_ring(anchor, Point::new(420, 300), size));
        // In the active wedge ring (e.g. radius = 100px)
        assert!(is_action_ring(anchor, Point::new(500, 300), size));
        assert!(is_action_ring(anchor, Point::new(400, 200), size));
        // Exactly on outer radius (180px away)
        assert!(is_action_ring(anchor, Point::new(580, 300), size));
        // Outside the wheel (> 180px)
        assert!(!is_action_ring(anchor, Point::new(581, 300), size));
        assert!(!is_action_ring(anchor, Point::new(700, 500), size));
    }
}
