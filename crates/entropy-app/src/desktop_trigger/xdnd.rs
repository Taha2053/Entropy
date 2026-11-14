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
use crate::desktop_trigger::trigger::{CancelReason, DropPermit, Trigger, TriggerEvent};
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
/// Bounds the initial SelectionNotify and the gap between INCR chunks.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(2);
/// Bounds a complete incremental (ICCCM INCR) transfer regardless of chunk pace.
const INCR_TOTAL_TIMEOUT: Duration = Duration::from_secs(5);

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
    AcknowledgeDrop { transaction_id: u64, success: bool },
    SetActionReady { request_id: u64, ready: bool },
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
    pub incr: Atom,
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
        let incr = conn.intern_atom(false, b"INCR")?;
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
            incr: incr.reply()?.atom,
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
    pub fn set_enabled(&self, enabled: bool) {
        self.send_command(XdndCommand::SetEnabled(enabled));
    }

    pub fn acknowledge_drop(&self, transaction_id: u64, success: bool) {
        self.send_command(XdndCommand::AcknowledgeDrop {
            transaction_id,
            success,
        });
    }

    pub fn set_action_ready(&self, request_id: u64, ready: bool) {
        self.send_command(XdndCommand::SetActionReady { request_id, ready });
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
    origin: Point,
    owner_seen: Instant,
}

#[derive(Debug, Clone)]
struct PendingTransfer {
    property: Atom,
    timestamp: u32,
    source_window: Window,
    requested_at: Instant,
    /// Present once the owner answered with an ICCCM INCR announcement.
    incr: Option<IncrTransfer>,
}

impl PendingTransfer {
    fn expired(&self, now: Instant) -> bool {
        let elapsed = |since: Instant| now.saturating_duration_since(since);
        match self.incr.as_ref() {
            None => elapsed(self.requested_at) >= TRANSFER_TIMEOUT,
            Some(incr) => {
                elapsed(incr.last_chunk_at) >= TRANSFER_TIMEOUT
                    || elapsed(self.requested_at) >= INCR_TOTAL_TIMEOUT
            }
        }
    }
}

/// Bounded accumulator for an incremental selection transfer.
#[derive(Debug, Clone)]
struct IncrTransfer {
    payload: Vec<u8>,
    last_chunk_at: Instant,
}

impl IncrTransfer {
    fn new(now: Instant) -> Self {
        Self {
            payload: Vec::new(),
            last_chunk_at: now,
        }
    }

    /// Bytes still admissible before the whole-transaction payload bound.
    fn remaining(&self) -> usize {
        MAX_SELECTION_PAYLOAD_BYTES.saturating_sub(self.payload.len())
    }

    /// Append one chunk. A zero-length chunk terminates the transfer and the
    /// complete payload is validated as one transaction.
    fn append(
        &mut self,
        reply: &xproto::GetPropertyReply,
        uri_list_atom: Atom,
        now: Instant,
    ) -> Result<Option<Vec<PathBuf>>, UriListError> {
        if reply.type_ != uri_list_atom
            || reply.format != 8
            || reply.bytes_after != 0
            || reply.value.len() > self.remaining()
        {
            return Err(UriListError::InvalidUri);
        }
        if reply.value.is_empty() {
            let payload =
                std::str::from_utf8(&self.payload).map_err(|_| UriListError::InvalidUri)?;
            return parse_and_validate_uri_list(payload).map(Some);
        }
        self.payload.extend_from_slice(&reply.value);
        self.last_chunk_at = now;
        Ok(None)
    }
}

/// First reply to a `text/uri-list` conversion.
#[derive(Debug, PartialEq, Eq)]
enum SelectionStart {
    Complete(Vec<PathBuf>),
    Incremental,
}

/// Classify the first property written by the owner. INCR is accepted only
/// when its declared lower bound already fits the payload bound.
fn classify_selection_reply(
    reply: &xproto::GetPropertyReply,
    uri_list_atom: Atom,
    incr_atom: Atom,
) -> Result<SelectionStart, UriListError> {
    if reply.type_ != incr_atom {
        return decode_selection_payload(reply, uri_list_atom).map(SelectionStart::Complete);
    }
    if reply.bytes_after != 0 {
        return Err(UriListError::InvalidUri);
    }
    let mut values = reply.value32().ok_or(UriListError::InvalidUri)?;
    let lower_bound = values.next().ok_or(UriListError::InvalidUri)?;
    if values.next().is_some() || lower_bound as usize > MAX_SELECTION_PAYLOAD_BYTES {
        return Err(UriListError::InvalidUri);
    }
    Ok(SelectionStart::Incremental)
}

/// GetProperty length (in 32-bit units) that can observe one byte beyond `budget`.
fn property_read_units(budget: usize) -> u32 {
    u32::try_from(budget / 4 + 1).unwrap_or(u32::MAX)
}

/// The only action ever negotiated: XdndActionCopy for an accepted status or a
/// drop GTK executed as a real action, and no action otherwise.
fn negotiated_action(accepted: bool, copy_action: Atom) -> Atom {
    if accepted { copy_action } else { x11rb::NONE }
}

#[derive(Debug, Clone)]
struct ActiveDrag {
    source_window: Window,
    supports_uri_list: bool,
    last_position: Point,
    pending_transfer: Option<PendingTransfer>,
    prefetched_paths: Option<Vec<PathBuf>>,
    drop_received: bool,
}

/// Only the latest GTK hit-test may authorize the current position/category.
#[derive(Debug, Default)]
struct ActionReadiness {
    request_id: Option<u64>,
    ready: bool,
}

impl ActionReadiness {
    fn request(&mut self, request_id: u64) {
        self.request_id = Some(request_id);
        self.ready = false;
    }

    fn answer(&mut self, request_id: u64, ready: bool) -> bool {
        if self.request_id != Some(request_id) {
            return false;
        }
        self.ready = ready;
        true
    }
}

struct PendingDropAck {
    transaction_id: u64,
    requested_at: Instant,
    permit: DropPermit,
}

impl PendingDropAck {
    fn matches(&self, transaction_id: u64) -> bool {
        self.transaction_id == transaction_id && self.requested_at.elapsed() < TRANSFER_TIMEOUT
    }
}

fn selection_timestamp_is_fresh(timestamp: u32, previous: Option<u32>) -> bool {
    timestamp != x11rb::CURRENT_TIME
        && previous.is_none_or(|previous| (timestamp.wrapping_sub(previous) as i32) > 0)
}

fn decode_selection_payload(
    reply: &xproto::GetPropertyReply,
    uri_list_atom: Atom,
) -> Result<Vec<PathBuf>, UriListError> {
    // Every non-`text/uri-list` type (including an INCR marker, which callers
    // classify first) and every truncated read rejects the transaction.
    if reply.type_ != uri_list_atom
        || reply.format != 8
        || reply.bytes_after != 0
        || reply.value.len() > MAX_SELECTION_PAYLOAD_BYTES
    {
        return Err(UriListError::InvalidUri);
    }
    let payload = std::str::from_utf8(&reply.value).map_err(|_| UriListError::InvalidUri)?;
    parse_and_validate_uri_list(payload)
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
    action_readiness: ActionReadiness,
    pending_drop_ack: Option<PendingDropAck>,
    last_selection_time: Option<u32>,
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
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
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
            action_readiness: ActionReadiness::default(),
            pending_drop_ack: None,
            last_selection_time: None,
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
                XdndCommand::SetActionReady { request_id, ready } => {
                    if self.pending_drop_ack.is_none()
                        && self.action_readiness.answer(request_id, ready)
                        && let Some(drag) = self.active_drag.as_ref()
                    {
                        let _ = self.send_xdnd_status(
                            drag.source_window,
                            ready && drag.supports_uri_list && drag.prefetched_paths.is_some(),
                        );
                    }
                }
                XdndCommand::AcknowledgeDrop {
                    transaction_id,
                    success,
                } => {
                    if !self
                        .pending_drop_ack
                        .as_ref()
                        .is_some_and(|ack| ack.matches(transaction_id))
                    {
                        continue;
                    }
                    if let Some(ack) = self.pending_drop_ack.take() {
                        ack.permit.revoke();
                    }
                    if let Some(drag) = self.active_drag.take() {
                        let _ = self.send_xdnd_finished(drag.source_window, success);
                    }
                    self.unmap_target();
                    self.candidate = None;
                    self.identity.reset();
                    self.button_released_at = None;
                    self.action_readiness = ActionReadiness::default();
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
                if message.window == self.window && message.format == 32 {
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
            Event::PropertyNotify(event)
                if event.window == self.window
                    && event.atom == self.atoms.entropy_xdnd_target
                    && event.state == xproto::Property::NEW_VALUE =>
            {
                let incr_active = self
                    .active_drag
                    .as_ref()
                    .and_then(|drag| drag.pending_transfer.as_ref())
                    .map(|pending| pending.incr.is_some());
                match incr_active {
                    Some(true) => self.handle_incr_chunk()?,
                    // The owner writes its first reply before SelectionNotify.
                    Some(false) => {}
                    // Late writes after terminal cleanup (including an aborted
                    // INCR sender's next chunk) are deleted unread.
                    None => {
                        self.conn
                            .delete_property(self.window, event.atom)?
                            .check()?;
                        self.conn.flush()?;
                    }
                }
            }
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
            origin,
            owner_seen: Instant::now(),
        });
        self.identity.arm(owner);
        self.last_modifiers = ModifierSnapshot::NONE;
        self.button_released_at = None;
        eprintln!("[drag] owner-acquired window={owner:#x}");
        Ok(())
    }

    fn request_action_readiness(&mut self) {
        if self.pending_drop_ack.is_some() {
            return;
        }
        let Some(drag) = self.active_drag.as_ref() else {
            return;
        };
        if drag.drop_received {
            return;
        }
        let root_point = drag.last_position;
        let Some(request_id) = self.transfer_generation.checked_add(1) else {
            self.cancel_active(CancelReason::DaemonError);
            return;
        };
        self.transfer_generation = request_id;
        self.action_readiness.request(request_id);
        self.emit(TriggerEvent::CheckDropAction {
            request_id,
            root_point,
        });
    }

    fn poll_active_state(&mut self) -> Result<(), XdndError> {
        if self
            .pending_drop_ack
            .as_ref()
            .is_some_and(|ack| ack.requested_at.elapsed() >= TRANSFER_TIMEOUT)
        {
            self.cancel_active(CancelReason::Rejected);
            return Ok(());
        }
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
                self.emit(TriggerEvent::Started { anchor: point });
            }
        }

        if !self.is_mapped {
            return Ok(());
        }

        self.raise_target()?;
        let modifiers = ModifierMaskState::from_mask(mask).to_modifier_snapshot();
        if modifiers != self.last_modifiers
            && self
                .active_drag
                .as_ref()
                .is_none_or(|drag| !drag.drop_received)
        {
            self.last_modifiers = modifiers;
            self.emit(TriggerEvent::ModifiersChanged { modifiers });
            self.request_action_readiness();
            if let Some(drag) = self.active_drag.as_ref() {
                self.send_xdnd_status(drag.source_window, false)?;
            }
        }

        if self.narrow_keycodes.inspect(&keymap.keys).escape_pressed {
            self.cancel_active(CancelReason::Escape);
            return Ok(());
        }

        let transfer_expired = self
            .active_drag
            .as_ref()
            .and_then(|drag| drag.pending_transfer.as_ref())
            .is_some_and(|pending| pending.expired(Instant::now()));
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
        if self.active_drag.is_some() {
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
        if !supports_uri_list {
            // Browser text, tabs, and other non-file payloads are not ours:
            // unmap the target at once so the source re-targets the window
            // beneath on its next motion and the drop lands where intended.
            eprintln!("[drag] enter source={source_window:#x} unsupported types; releasing target");
            self.cancel_active(CancelReason::Rejected);
            return Ok(());
        }
        self.active_drag = Some(ActiveDrag {
            source_window,
            supports_uri_list,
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
                .is_some_and(|drag| drag.supports_uri_list && !drag.drop_received);

        if protocol_valid {
            if let Some(drag) = self.active_drag.as_mut() {
                drag.last_position = root_point;
            }
            self.emit(TriggerEvent::PointerMoved { root_point });
            self.request_action_readiness();
            self.send_xdnd_status(source_window, false)?;
        }

        let should_preview = protocol_valid
            && self.active_drag.as_ref().is_some_and(|drag| {
                drag.pending_transfer.is_none() && drag.prefetched_paths.is_none()
            });
        if should_preview {
            self.request_selection(source_time)?;
        }
        Ok(())
    }

    fn send_xdnd_status(&self, source_window: Window, accepted: bool) -> Result<(), XdndError> {
        // Bit 0 accepts the drop. Bit 1 requests every Position message so hover
        // is always derived from the XDND transaction, never window motion events.
        let flags = if accepted { 0b11 } else { 0b10 };
        let status = ClientMessageEvent::new(
            32,
            source_window,
            self.atoms.xdnd_status,
            [
                self.window,
                flags,
                0,
                0,
                negotiated_action(accepted, self.atoms.xdnd_action_copy),
            ],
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
        if !identity_matches {
            return Ok(());
        }
        let Some(drag) = self.active_drag.as_mut() else {
            return Ok(());
        };
        // Duplicate Drop messages must never dispatch or finish a second time.
        if drag.drop_received {
            return Ok(());
        }
        drag.drop_received = true;
        let action_ready = self.action_readiness.ready
            && drag.supports_uri_list
            && drag.prefetched_paths.is_some();
        self.action_readiness = ActionReadiness::default();
        if !action_ready {
            self.reject_drop(CancelReason::Rejected)?;
            return Ok(());
        }
        let paths = drag
            .prefetched_paths
            .take()
            .expect("validated preview required above");
        match validate_local_paths(&paths) {
            Ok(paths) => self.complete_drop(paths)?,
            Err(_) => self.reject_drop(CancelReason::Rejected)?,
        }
        Ok(())
    }

    fn request_selection(&mut self, timestamp: u32) -> Result<(), XdndError> {
        let Some(drag) = self.active_drag.as_ref() else {
            return Ok(());
        };
        if drag.pending_transfer.is_some() {
            return Ok(());
        }
        let source_window = drag.source_window;
        // A reused property is safe only with a fresh source timestamp. Reject
        // ambiguous/stale SelectionNotify replies instead of retrying a timestamp.
        if !selection_timestamp_is_fresh(timestamp, self.last_selection_time) {
            self.cancel_active(CancelReason::Rejected);
            return Ok(());
        }
        self.last_selection_time = Some(timestamp);
        let property = self.atoms.entropy_xdnd_target;
        let _ = self.conn.delete_property(self.window, property);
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
                property,
                timestamp,
                source_window,
                requested_at: Instant::now(),
                incr: None,
            });
        }
        Ok(())
    }

    fn handle_selection_notify(
        &mut self,
        notify: xproto::SelectionNotifyEvent,
    ) -> Result<(), XdndError> {
        let Some((property, timestamp, source_window, incremental)) = self
            .active_drag
            .as_ref()
            .and_then(|drag| drag.pending_transfer.as_ref())
            .map(|pending| {
                (
                    pending.property,
                    pending.timestamp,
                    pending.source_window,
                    pending.incr.is_some(),
                )
            })
        else {
            if notify.requestor == self.window && notify.property == self.atoms.entropy_xdnd_target
            {
                let _ = self.conn.delete_property(self.window, notify.property);
                self.conn.flush()?;
            }
            return Ok(());
        };
        let fields_match = notify.requestor == self.window
            && notify.selection == self.atoms.xdnd_selection
            && notify.target == self.atoms.text_uri_list
            && notify.time == timestamp
            && (notify.property == property || notify.property == x11rb::NONE);
        if !fields_match {
            return Ok(());
        }
        // A repeated notification during INCR would make a partial chunk look
        // like a complete payload.
        if incremental {
            self.cancel_active(CancelReason::Rejected);
            return Ok(());
        }
        let owner = self
            .conn
            .get_selection_owner(self.atoms.xdnd_selection)?
            .reply()?
            .owner;
        if owner != source_window {
            self.cancel_active(CancelReason::SourceCancelled);
            return Ok(());
        }
        // Keep pending tracking until the bounded read AND explicit deletion
        // finish. Deleting an INCR marker is also the owner's cue for chunk one.
        let start = if notify.property == property {
            self.read_selection_start(property)
        } else {
            Err(UriListError::InvalidUri)
        };
        self.conn.delete_property(self.window, property)?.check()?;
        self.conn.flush()?;

        match start {
            Ok(SelectionStart::Complete(paths)) => self.accept_prefetched_paths(paths),
            Ok(SelectionStart::Incremental) => {
                if let Some(pending) = self
                    .active_drag
                    .as_mut()
                    .and_then(|drag| drag.pending_transfer.as_mut())
                {
                    pending.incr = Some(IncrTransfer::new(Instant::now()));
                }
            }
            Err(_) => self.cancel_active(CancelReason::Rejected),
        }
        Ok(())
    }

    /// Consume one INCR chunk announced by PropertyNotify(NewValue).
    fn handle_incr_chunk(&mut self) -> Result<(), XdndError> {
        let property = self.atoms.entropy_xdnd_target;
        let Some(budget) = self
            .active_drag
            .as_ref()
            .and_then(|drag| drag.pending_transfer.as_ref())
            .and_then(|pending| pending.incr.as_ref())
            .map(IncrTransfer::remaining)
        else {
            return Ok(());
        };
        let reply = self
            .conn
            .get_property(
                false,
                self.window,
                property,
                AtomEnum::ANY,
                0,
                property_read_units(budget),
            )?
            .reply();
        let uri_list = self.atoms.text_uri_list;
        let incr = self
            .active_drag
            .as_mut()
            .and_then(|drag| drag.pending_transfer.as_mut())
            .and_then(|pending| pending.incr.as_mut());
        let result = match (reply, incr) {
            (Ok(reply), Some(incr)) => incr.append(&reply, uri_list, Instant::now()),
            _ => Err(UriListError::InvalidUri),
        };
        match result {
            // Deleting a consumed chunk asks the owner for the next one.
            Ok(None) => {
                self.conn.delete_property(self.window, property)?.check()?;
                self.conn.flush()?;
            }
            Ok(Some(paths)) => {
                self.conn.delete_property(self.window, property)?.check()?;
                self.conn.flush()?;
                self.accept_prefetched_paths(paths);
            }
            Err(_) => self.cancel_active(CancelReason::Rejected),
        }
        Ok(())
    }

    fn accept_prefetched_paths(&mut self, paths: Vec<PathBuf>) {
        if let Some(drag) = self.active_drag.as_mut() {
            drag.pending_transfer = None;
            drag.prefetched_paths = Some(paths.clone());
        }
        self.emit(TriggerEvent::SelectionAvailable { paths });
        self.request_action_readiness();
    }

    fn read_selection_start(&self, property: Atom) -> Result<SelectionStart, UriListError> {
        let reply = self
            .conn
            .get_property(
                false,
                self.window,
                property,
                AtomEnum::ANY,
                0,
                property_read_units(MAX_SELECTION_PAYLOAD_BYTES),
            )
            .map_err(|_| UriListError::InvalidUri)?
            .reply()
            .map_err(|_| UriListError::InvalidUri)?;
        classify_selection_reply(&reply, self.atoms.text_uri_list, self.atoms.incr)
    }

    fn complete_drop(&mut self, paths: Vec<PathBuf>) -> Result<(), XdndError> {
        self.delete_pending_transfer_property();
        let Some(drag) = self.active_drag.as_ref() else {
            return Ok(());
        };
        if self.pending_drop_ack.is_some() {
            return Ok(());
        }
        let root_point = drag.last_position;
        let Some(transaction_id) = self.transfer_generation.checked_add(1) else {
            self.cancel_active(CancelReason::DaemonError);
            return Ok(());
        };
        self.transfer_generation = transaction_id;
        let requested_at = Instant::now();
        let permit = DropPermit::new(requested_at + TRANSFER_TIMEOUT);
        self.pending_drop_ack = Some(PendingDropAck {
            transaction_id,
            requested_at,
            permit: permit.clone(),
        });
        self.emit(TriggerEvent::Commit {
            paths,
            root_point,
            transaction_id,
            permit,
        });
        Ok(())
    }

    fn reject_drop(&mut self, reason: CancelReason) -> Result<(), XdndError> {
        self.cancel_active(reason);
        Ok(())
    }

    fn send_xdnd_finished(&self, source_window: Window, success: bool) -> Result<(), XdndError> {
        // Copy is reported only for a drop GTK accepted as a real action; a
        // rejection reports no action. Move and Link are never reported, so a
        // source never deletes or relocates its original.
        let finished = ClientMessageEvent::new(
            32,
            source_window,
            self.atoms.xdnd_finished,
            [
                self.window,
                u32::from(success),
                negotiated_action(success, self.atoms.xdnd_action_copy),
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
        if let Some(ack) = self.pending_drop_ack.take() {
            ack.permit.revoke();
        }
        self.action_readiness = ActionReadiness::default();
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
            self.emit(TriggerEvent::Cancelled);
        }
    }

    fn delete_pending_transfer_property(&self) {
        // One cached property is used for the lifetime of this target. Always
        // delete it, including rejected/late replies with no pending record.
        let _ = self
            .conn
            .delete_property(self.window, self.atoms.entropy_xdnd_target);
        let _ = self.conn.flush();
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
    fn gtk_readiness_rejects_stale_positions_and_empty_categories() {
        let mut readiness = ActionReadiness::default();
        assert!(!readiness.ready);
        readiness.request(1);
        assert!(readiness.answer(1, true));
        assert!(readiness.ready);
        readiness.request(2);
        assert!(!readiness.ready);
        assert!(!readiness.answer(1, true));
        assert!(!readiness.ready);
        assert!(readiness.answer(2, false));
        assert!(!readiness.ready);
        readiness = ActionReadiness::default();
        assert!(!readiness.answer(2, true));
    }

    #[test]
    fn drop_ack_is_bound_to_transaction_and_timeout() {
        let ack = PendingDropAck {
            transaction_id: 17,
            requested_at: Instant::now(),
            permit: DropPermit::new(Instant::now() + TRANSFER_TIMEOUT),
        };
        assert!(ack.matches(17));
        assert!(!ack.matches(16));
        let expired = PendingDropAck {
            requested_at: Instant::now() - TRANSFER_TIMEOUT,
            ..ack
        };
        assert!(!expired.matches(17));
    }

    const URI_LIST: Atom = 100;
    const INCR: Atom = 200;

    fn property(
        type_: Atom,
        format: u8,
        bytes_after: u32,
        value: Vec<u8>,
    ) -> xproto::GetPropertyReply {
        let unit = usize::from(format.max(8) / 8);
        xproto::GetPropertyReply {
            format,
            type_,
            bytes_after,
            value_len: u32::try_from(value.len() / unit).unwrap(),
            value,
            ..Default::default()
        }
    }

    fn incr_marker(lower_bound: u32) -> xproto::GetPropertyReply {
        property(INCR, 32, 0, lower_bound.to_ne_bytes().to_vec())
    }

    #[test]
    fn first_selection_reply_is_complete_bounded_incr_or_rejected() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("dropped.txt");
        std::fs::write(&file, b"data").unwrap();
        let uri = format!("file://{}\r\n", file.display()).into_bytes();

        assert_eq!(
            classify_selection_reply(&property(URI_LIST, 8, 0, uri.clone()), URI_LIST, INCR),
            Ok(SelectionStart::Complete(vec![file]))
        );
        // A truncated read never parses the visible prefix.
        assert_eq!(
            classify_selection_reply(&property(URI_LIST, 8, 1, uri), URI_LIST, INCR),
            Err(UriListError::InvalidUri)
        );
        assert_eq!(
            classify_selection_reply(&property(31, 8, 0, b"file:///tmp".to_vec()), URI_LIST, INCR),
            Err(UriListError::InvalidUri)
        );
        assert_eq!(
            classify_selection_reply(&incr_marker(4096), URI_LIST, INCR),
            Ok(SelectionStart::Incremental)
        );
        let declared_too_large = u32::try_from(MAX_SELECTION_PAYLOAD_BYTES + 1).unwrap();
        assert_eq!(
            classify_selection_reply(&incr_marker(declared_too_large), URI_LIST, INCR),
            Err(UriListError::InvalidUri)
        );
        assert_eq!(
            classify_selection_reply(&property(INCR, 8, 0, vec![0; 4]), URI_LIST, INCR),
            Err(UriListError::InvalidUri)
        );
        assert_eq!(
            classify_selection_reply(&property(INCR, 32, 0, vec![0; 8]), URI_LIST, INCR),
            Err(UriListError::InvalidUri)
        );
    }

    #[test]
    fn incr_chunks_validate_only_the_complete_bounded_payload() {
        let dir = tempdir().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        std::fs::write(&first, b"1").unwrap();
        std::fs::write(&second, b"2").unwrap();
        let payload = format!(
            "file://{}\r\nfile://{}\r\n",
            first.display(),
            second.display()
        );
        let (head, tail) = payload.as_bytes().split_at(payload.len() / 2);

        let start = Instant::now();
        let mut incr = IncrTransfer::new(start);
        let later = start + Duration::from_millis(500);
        assert_eq!(
            incr.append(&property(URI_LIST, 8, 0, head.to_vec()), URI_LIST, later),
            Ok(None)
        );
        assert_eq!(incr.last_chunk_at, later);
        assert_eq!(
            incr.append(&property(URI_LIST, 8, 0, tail.to_vec()), URI_LIST, later),
            Ok(None)
        );
        assert_eq!(
            incr.append(&property(URI_LIST, 8, 0, Vec::new()), URI_LIST, later),
            Ok(Some(vec![first, second]))
        );

        // One chunk past the whole-transaction bound rejects before allocation.
        let mut full = IncrTransfer::new(start);
        full.payload = vec![b'#'; MAX_SELECTION_PAYLOAD_BYTES - 1];
        assert_eq!(full.remaining(), 1);
        assert_eq!(
            full.append(&property(URI_LIST, 8, 0, vec![b'#'; 2]), URI_LIST, later),
            Err(UriListError::InvalidUri)
        );
        assert_eq!(full.payload.len(), MAX_SELECTION_PAYLOAD_BYTES - 1);
        let mut truncated = IncrTransfer::new(start);
        assert_eq!(
            truncated.append(&property(URI_LIST, 8, 4, vec![b'#'; 4]), URI_LIST, later),
            Err(UriListError::InvalidUri)
        );
        let mut wrong_type = IncrTransfer::new(start);
        assert_eq!(
            wrong_type.append(&property(INCR, 8, 0, vec![b'#'; 4]), URI_LIST, later),
            Err(UriListError::InvalidUri)
        );
        // An empty terminating chunk with no data is an empty transaction.
        assert_eq!(
            IncrTransfer::new(start).append(&property(URI_LIST, 8, 0, Vec::new()), URI_LIST, later),
            Err(UriListError::Empty)
        );
    }

    #[test]
    fn property_reads_can_detect_one_byte_past_their_budget() {
        for budget in [0, 1, 3, 4, 5, MAX_SELECTION_PAYLOAD_BYTES] {
            assert!(property_read_units(budget) as usize * 4 > budget);
        }
    }

    #[test]
    fn transfers_expire_on_reply_chunk_and_total_incr_deadlines() {
        let start = Instant::now();
        let mut pending = PendingTransfer {
            property: 1,
            timestamp: 1,
            source_window: 1,
            requested_at: start,
            incr: None,
        };
        assert!(!pending.expired(start + TRANSFER_TIMEOUT - Duration::from_millis(1)));
        assert!(pending.expired(start + TRANSFER_TIMEOUT));

        // Steady chunks extend the transfer only up to the total INCR bound.
        let mut incr = IncrTransfer::new(start);
        incr.last_chunk_at = start + INCR_TOTAL_TIMEOUT - Duration::from_millis(10);
        pending.incr = Some(incr);
        assert!(!pending.expired(start + INCR_TOTAL_TIMEOUT - Duration::from_millis(1)));
        assert!(pending.expired(start + INCR_TOTAL_TIMEOUT));

        // A stalled sender expires on the per-chunk deadline.
        pending.incr = Some(IncrTransfer::new(start));
        assert!(pending.expired(start + TRANSFER_TIMEOUT));
    }

    #[test]
    fn only_accepted_drops_negotiate_copy() {
        assert_eq!(negotiated_action(true, 77), 77);
        assert_eq!(negotiated_action(false, 77), x11rb::NONE);
    }

    #[test]
    fn reused_transfer_property_requires_strictly_newer_timestamps() {
        assert!(selection_timestamp_is_fresh(10, None));
        assert!(!selection_timestamp_is_fresh(x11rb::CURRENT_TIME, None));
        assert!(selection_timestamp_is_fresh(11, Some(10)));
        assert!(!selection_timestamp_is_fresh(10, Some(10)));
        assert!(!selection_timestamp_is_fresh(9, Some(10)));
        // X server time wraps after ~49.7 days.
        assert!(selection_timestamp_is_fresh(5, Some(u32::MAX - 5)));
    }
}
