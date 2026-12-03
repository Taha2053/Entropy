// SPDX-License-Identifier: AGPL-3.0-or-later
//! Safe X11 state client for KDE Plasma/X11 select-hold and XDND triggers.
//!
//! Provides root pointer coordinates, modifier and button state sampling via `QueryPointer`,
//! separate active-window filtering via EWMH properties, XDND selection owner detection,
//! and narrow, privacy-preserving `QueryKeymap` checks for C, Tab, and Escape cancellation.
//! Keycodes are resolved once via `GetKeyboardMapping` and only booleans are exposed.
//! No global input grabs or key-event subscriptions are used.

use thiserror::Error;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask,
    PropMode, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::desktop_trigger::state_machine::{ButtonCancelSnapshot, ModifierSnapshot, Point};

/// Maximum allowed bytes for `WM_CLASS` property payload to prevent unbounded allocations.
pub const MAX_WM_CLASS_BYTES: usize = 1024;

/// Maximum allowed bytes for window title strings.
pub const MAX_WINDOW_TITLE_BYTES: usize = 256;

/// Standard X11 keysym values for narrow cancellation monitoring.
pub const KEYSYM_XK_C_LOWER: u32 = 0x0063;
pub const KEYSYM_XK_C_UPPER: u32 = 0x0043;
pub const KEYSYM_XK_TAB: u32 = 0xFF09;
pub const KEYSYM_XK_ESCAPE: u32 = 0xFF1B;

/// Standard X11 protocol key and button mask bits.
pub const MASK_SHIFT: u16 = 1 << 0;
pub const MASK_CONTROL: u16 = 1 << 2;
pub const MASK_MOD1: u16 = 1 << 3;
pub const MASK_BUTTON1: u16 = 1 << 8;
pub const MASK_BUTTON2: u16 = 1 << 9;
pub const MASK_BUTTON3: u16 = 1 << 10;

/// Typed errors for X11 state client operations.
#[derive(Debug, Error)]
pub enum X11Error {
    #[error("X11 connection error: {0}")]
    Connection(#[from] x11rb::errors::ConnectionError),
    #[error("X11 reply error: {0}")]
    Reply(#[from] x11rb::errors::ReplyError),
    #[error("X11 connect error: {0}")]
    Connect(#[from] x11rb::errors::ConnectError),
    #[error("No active window reported on root")]
    NoActiveWindow,
    #[error("Missing or malformed WM_CLASS property")]
    InvalidWmClass,
    #[error("Malformed property response")]
    MalformedProperty,
    #[error("Keyboard mapping error: {0}")]
    KeyboardMapping(String),
}

/// Modifier key state sampled from X11 pointer mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModifierMaskState {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl ModifierMaskState {
    /// Extracts Shift, Control, and Mod1 (Alt) from an X11 key-button mask.
    pub const fn from_mask(mask: u16) -> Self {
        Self {
            shift: (mask & MASK_SHIFT) != 0,
            ctrl: (mask & MASK_CONTROL) != 0,
            alt: (mask & MASK_MOD1) != 0,
        }
    }

    /// Converts into state machine modifier snapshot.
    pub const fn to_modifier_snapshot(&self) -> ModifierSnapshot {
        ModifierSnapshot {
            shift: self.shift,
            ctrl: self.ctrl,
            alt: self.alt,
        }
    }
}

/// Pointer/mouse button state (buttons 1-3) sampled from X11 pointer mask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ButtonMaskState {
    pub button1: bool,
    pub button2: bool,
    pub button3: bool,
}

impl ButtonMaskState {
    /// Extracts buttons 1 to 3 from an X11 key-button mask.
    pub const fn from_mask(mask: u16) -> Self {
        Self {
            button1: (mask & MASK_BUTTON1) != 0,
            button2: (mask & MASK_BUTTON2) != 0,
            button3: (mask & MASK_BUTTON3) != 0,
        }
    }

    /// Returns true if any of buttons 1, 2, or 3 are pressed.
    pub const fn any_pressed(&self) -> bool {
        self.button1 || self.button2 || self.button3
    }
}

/// Narrow, privacy-preserving cancellation keys sampled from `QueryKeymap`.
/// Only C, Tab, and Escape states are evaluated and exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NarrowKeyCancelState {
    pub c_pressed: bool,
    pub tab_pressed: bool,
    pub escape_pressed: bool,
}

impl NarrowKeyCancelState {
    /// Returns true if any monitored cancellation key is currently down.
    #[cfg(test)]
    pub const fn any_pressed(&self) -> bool {
        self.c_pressed || self.tab_pressed || self.escape_pressed
    }
}

/// Combined fast input sample returned by `poll_snapshot()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputSnapshot {
    pub root_x: i16,
    pub root_y: i16,
    pub modifiers: ModifierMaskState,
    pub buttons: ButtonMaskState,
    pub cancel_keys: NarrowKeyCancelState,
}

impl InputSnapshot {
    /// Returns root pointer position as a `state_machine::Point`.
    pub const fn point(&self) -> Point {
        Point::new(self.root_x as i32, self.root_y as i32)
    }

    /// Converts modifier state into state machine snapshot.
    pub const fn modifier_snapshot(&self) -> ModifierSnapshot {
        self.modifiers.to_modifier_snapshot()
    }

    /// Converts buttons and narrow cancel keys into state machine snapshot.
    pub const fn button_cancel_snapshot(&self) -> ButtonCancelSnapshot {
        ButtonCancelSnapshot {
            any_pointer_button: self.buttons.any_pressed(),
            key_c: self.cancel_keys.c_pressed,
            key_tab: self.cancel_keys.tab_pressed,
            key_escape: self.cancel_keys.escape_pressed,
        }
    }
}

/// Metadata describing the currently active top-level window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveWindowInfo {
    pub window: Window,
    pub class_instance: String,
    pub class_name: String,
    pub pid: Option<u32>,
    pub is_dolphin: bool,
}

/// Interned X11 atoms required for EWMH and XDND interaction.
#[derive(Debug, Clone, Copy)]
pub struct X11Atoms {
    pub net_active_window: Atom,
    pub net_wm_pid: Atom,
    pub net_wm_name: Atom,
    pub net_client_list: Atom,
    pub net_wm_state: Atom,
    pub net_wm_state_above: Atom,
    pub net_wm_state_skip_taskbar: Atom,
    pub net_wm_state_skip_pager: Atom,
    pub net_wm_state_sticky: Atom,
    pub net_wm_desktop: Atom,
    pub net_workarea: Atom,
    pub net_current_desktop: Atom,
    pub net_wm_window_type: Atom,
    pub net_wm_window_type_popup_menu: Atom,
    pub net_wm_window_type_utility: Atom,
    pub utf8_string: Atom,
}

impl X11Atoms {
    /// Interns all required atoms using pipelined requests.
    pub fn intern<C: xproto::ConnectionExt + ?Sized>(conn: &C) -> Result<Self, X11Error> {
        let net_active_window = conn.intern_atom(false, b"_NET_ACTIVE_WINDOW")?;
        let net_wm_pid = conn.intern_atom(false, b"_NET_WM_PID")?;
        let net_wm_name = conn.intern_atom(false, b"_NET_WM_NAME")?;
        let net_client_list = conn.intern_atom(false, b"_NET_CLIENT_LIST")?;
        let net_wm_state = conn.intern_atom(false, b"_NET_WM_STATE")?;
        let net_wm_state_above = conn.intern_atom(false, b"_NET_WM_STATE_ABOVE")?;
        let net_wm_state_skip_taskbar = conn.intern_atom(false, b"_NET_WM_STATE_SKIP_TASKBAR")?;
        let net_wm_state_skip_pager = conn.intern_atom(false, b"_NET_WM_STATE_SKIP_PAGER")?;
        let net_wm_state_sticky = conn.intern_atom(false, b"_NET_WM_STATE_STICKY")?;
        let net_wm_desktop = conn.intern_atom(false, b"_NET_WM_DESKTOP")?;
        let net_workarea = conn.intern_atom(false, b"_NET_WORKAREA")?;
        let net_current_desktop = conn.intern_atom(false, b"_NET_CURRENT_DESKTOP")?;
        let net_wm_window_type = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE")?;
        let net_wm_window_type_popup_menu =
            conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE_POPUP_MENU")?;
        let net_wm_window_type_utility = conn.intern_atom(false, b"_NET_WM_WINDOW_TYPE_UTILITY")?;
        let utf8_string = conn.intern_atom(false, b"UTF8_STRING")?;

        Ok(Self {
            net_active_window: net_active_window.reply()?.atom,
            net_wm_pid: net_wm_pid.reply()?.atom,
            net_wm_name: net_wm_name.reply()?.atom,
            net_client_list: net_client_list.reply()?.atom,
            net_wm_state: net_wm_state.reply()?.atom,
            net_wm_state_above: net_wm_state_above.reply()?.atom,
            net_wm_state_skip_taskbar: net_wm_state_skip_taskbar.reply()?.atom,
            net_wm_state_skip_pager: net_wm_state_skip_pager.reply()?.atom,
            net_wm_state_sticky: net_wm_state_sticky.reply()?.atom,
            net_wm_desktop: net_wm_desktop.reply()?.atom,
            net_workarea: net_workarea.reply()?.atom,
            net_current_desktop: net_current_desktop.reply()?.atom,
            net_wm_window_type: net_wm_window_type.reply()?.atom,
            net_wm_window_type_popup_menu: net_wm_window_type_popup_menu.reply()?.atom,
            net_wm_window_type_utility: net_wm_window_type_utility.reply()?.atom,
            utf8_string: utf8_string.reply()?.atom,
        })
    }
}

/// Resolved narrow keycodes for C, Tab, and Escape keys.
/// No other keycodes, mappings, or key state are retained.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NarrowKeycodes {
    c_keycodes: Vec<u8>,
    tab_keycodes: Vec<u8>,
    escape_keycodes: Vec<u8>,
}

impl NarrowKeycodes {
    /// Creates narrow keycodes storage from filtered keycode vectors.
    pub fn new(c_keycodes: Vec<u8>, tab_keycodes: Vec<u8>, escape_keycodes: Vec<u8>) -> Self {
        Self {
            c_keycodes,
            tab_keycodes,
            escape_keycodes,
        }
    }

    /// Inspects only the bits for C, Tab, and Escape in the 32-byte `QueryKeymap` reply.
    pub fn inspect(&self, keymap: &[u8; 32]) -> NarrowKeyCancelState {
        NarrowKeyCancelState {
            c_pressed: self.c_keycodes.iter().any(|&kc| is_key_bit_set(keymap, kc)),
            tab_pressed: self
                .tab_keycodes
                .iter()
                .any(|&kc| is_key_bit_set(keymap, kc)),
            escape_pressed: self
                .escape_keycodes
                .iter()
                .any(|&kc| is_key_bit_set(keymap, kc)),
        }
    }
}

/// Checks whether bit `keycode` is set in the X11 32-byte keyboard bit-vector.
pub const fn is_key_bit_set(keymap: &[u8; 32], keycode: u8) -> bool {
    let byte_idx = (keycode as usize) / 8;
    let bit_idx = (keycode as usize) % 8;
    (keymap[byte_idx] & (1 << bit_idx)) != 0
}

/// Resolves narrow keycodes once from `GetKeyboardMapping` keysym array.
pub fn resolve_narrow_keycodes_from_mapping(
    min_keycode: u8,
    keysyms_per_keycode: u8,
    keysyms: &[u32],
) -> NarrowKeycodes {
    let mut c_keycodes = Vec::new();
    let mut tab_keycodes = Vec::new();
    let mut escape_keycodes = Vec::new();

    if keysyms_per_keycode == 0 {
        return NarrowKeycodes::default();
    }

    let per_kc = keysyms_per_keycode as usize;
    for (i, chunk) in keysyms.chunks(per_kc).enumerate() {
        let keycode = match min_keycode.checked_add(i as u8) {
            Some(kc) => kc,
            None => break,
        };

        for &sym in chunk {
            match sym {
                KEYSYM_XK_C_LOWER | KEYSYM_XK_C_UPPER => {
                    if !c_keycodes.contains(&keycode) {
                        c_keycodes.push(keycode);
                    }
                }
                KEYSYM_XK_TAB => {
                    if !tab_keycodes.contains(&keycode) {
                        tab_keycodes.push(keycode);
                    }
                }
                KEYSYM_XK_ESCAPE => {
                    if !escape_keycodes.contains(&keycode) {
                        escape_keycodes.push(keycode);
                    }
                }
                _ => {}
            }
        }
    }

    NarrowKeycodes::new(c_keycodes, tab_keycodes, escape_keycodes)
}

/// Parses raw `WM_CLASS` bytes into `(instance, class)` strings.
///
/// Fails closed (returns `None`) on:
/// - Empty input
/// - Payloads exceeding `MAX_WM_CLASS_BYTES`
/// - Missing null separator
/// - Non-UTF-8 bytes
/// - Completely empty instance and class
pub fn parse_wm_class(raw: &[u8]) -> Option<(String, String)> {
    if raw.is_empty() || raw.len() > MAX_WM_CLASS_BYTES {
        return None;
    }

    let null_pos = raw.iter().position(|&b| b == 0)?;
    let instance_bytes = &raw[..null_pos];
    let remainder = &raw[null_pos + 1..];

    let class_bytes = match remainder.iter().position(|&b| b == 0) {
        Some(second_null) => &remainder[..second_null],
        None => remainder,
    };

    if instance_bytes.is_empty() && class_bytes.is_empty() {
        return None;
    }

    let instance = std::str::from_utf8(instance_bytes).ok()?.to_string();
    let class = std::str::from_utf8(class_bytes).ok()?.to_string();

    Some((instance, class))
}

/// Determines whether a given window instance/class corresponds to KDE Dolphin.
pub fn is_dolphin_class(instance: &str, class: &str) -> bool {
    instance.eq_ignore_ascii_case("dolphin")
        || class.eq_ignore_ascii_case("dolphin")
        || class.eq_ignore_ascii_case("org.kde.dolphin")
        || instance.eq_ignore_ascii_case("org.kde.dolphin")
}

/// Desktop session type detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopSessionType {
    X11,
    Wayland,
    Unknown,
}

/// Detects whether current desktop session is X11 or Wayland based on environment variables.
pub fn detect_session_type() -> DesktopSessionType {
    detect_session_type_from_env(
        std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
        std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        std::env::var("DISPLAY").ok().as_deref(),
    )
}

/// Pure helper for session type detection from explicit environment values.
pub fn detect_session_type_from_env(
    xdg_session_type: Option<&str>,
    wayland_display: Option<&str>,
    display: Option<&str>,
) -> DesktopSessionType {
    if let Some(session) = xdg_session_type {
        if session.eq_ignore_ascii_case("wayland") {
            return DesktopSessionType::Wayland;
        }
        if session.eq_ignore_ascii_case("x11") {
            return DesktopSessionType::X11;
        }
    }
    if let Some(w) = wayland_display {
        if !w.is_empty() {
            return DesktopSessionType::Wayland;
        }
    }
    if let Some(d) = display {
        if !d.is_empty() {
            return DesktopSessionType::X11;
        }
    }
    DesktopSessionType::Unknown
}

/// Safe X11 client providing fast non-grabbing input sampling and window helpers.
pub struct X11Client {
    conn: RustConnection,
    screen_num: usize,
    root: Window,
    atoms: X11Atoms,
    narrow_keycodes: NarrowKeycodes,
}

impl X11Client {
    /// Connects to the default X11 server, interns atoms, and resolves narrow keycodes.
    pub fn connect() -> Result<Self, X11Error> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| X11Error::KeyboardMapping("Invalid screen index".to_string()))?;
        let root = screen.root;
        let atoms = X11Atoms::intern(&conn)?;

        let min_kc = conn.setup().min_keycode;
        let max_kc = conn.setup().max_keycode;
        let count = match max_kc.checked_sub(min_kc).and_then(|d| d.checked_add(1)) {
            Some(c) => c,
            None => {
                return Err(X11Error::KeyboardMapping(
                    "Invalid keycode range in X setup".to_string(),
                ));
            }
        };

        let mapping = conn.get_keyboard_mapping(min_kc, count)?.reply()?;
        let narrow_keycodes = resolve_narrow_keycodes_from_mapping(
            min_kc,
            mapping.keysyms_per_keycode,
            &mapping.keysyms,
        );

        Ok(Self {
            conn,
            screen_num,
            root,
            atoms,
            narrow_keycodes,
        })
    }

    /// Borrow the underlying RustConnection.
    pub fn connection(&self) -> &RustConnection {
        &self.conn
    }

    /// Screen index.
    pub fn screen_num(&self) -> usize {
        self.screen_num
    }

    /// Fast round-trip snapshot of root pointer coordinates, modifiers, buttons,
    /// and narrow C/Tab/Escape cancellation flags.
    ///
    /// Pipelined over one X11 round-trip; active window is deliberately queried separately.
    pub fn poll_snapshot(&self) -> Result<InputSnapshot, X11Error> {
        let pointer_cookie = self.conn.query_pointer(self.root)?;
        let keymap_cookie = self.conn.query_keymap()?;

        let pointer = pointer_cookie.reply()?;
        let keymap = keymap_cookie.reply()?;

        let mask: u16 = pointer.mask.into();
        let modifiers = ModifierMaskState::from_mask(mask);
        let buttons = ButtonMaskState::from_mask(mask);
        let cancel_keys = self.narrow_keycodes.inspect(&keymap.keys);

        Ok(InputSnapshot {
            root_x: pointer.root_x,
            root_y: pointer.root_y,
            modifiers,
            buttons,
            cancel_keys,
        })
    }

    /// Queries `_NET_ACTIVE_WINDOW` on the root, reads its `WM_CLASS` and `_NET_WM_PID`,
    /// and determines if Dolphin is focused.
    ///
    /// Fails closed if property is absent, empty, or malformed.
    pub fn query_active_window(&self) -> Result<ActiveWindowInfo, X11Error> {
        let mut target_win = None;

        if let Ok(cookie) = self.conn.get_property(
            false,
            self.root,
            self.atoms.net_active_window,
            AtomEnum::WINDOW,
            0,
            1,
        ) {
            if let Ok(reply) = cookie.reply() {
                if reply.type_ == u32::from(AtomEnum::WINDOW)
                    && reply.format == 32
                    && reply.value.len() >= 4
                {
                    let w = u32::from_ne_bytes(reply.value[0..4].try_into().unwrap_or([0; 4]));
                    if w != 0 && w != x11rb::NONE {
                        target_win = Some(w);
                    }
                }
            }
        }

        if target_win.is_none() {
            if let Ok(cookie) = self.conn.get_input_focus() {
                if let Ok(reply) = cookie.reply() {
                    let focus = reply.focus;
                    if focus != 0 && focus != x11rb::NONE && focus != self.root {
                        target_win = Some(focus);
                    }
                }
            }
        }

        let Some(initial_win) = target_win else {
            return Err(X11Error::NoActiveWindow);
        };

        let mut curr = initial_win;
        let mut found_class = None;
        for _ in 0..10 {
            if let Ok(class_pair) = self.read_wm_class(curr) {
                found_class = Some((curr, class_pair));
                break;
            }
            if let Ok(cookie) = self.conn.query_tree(curr) {
                if let Ok(tree) = cookie.reply() {
                    if tree.parent == 0 || tree.parent == self.root {
                        break;
                    }
                    curr = tree.parent;
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        let (win, (instance, class)) = found_class.ok_or(X11Error::InvalidWmClass)?;
        let pid = self.read_wm_pid(win).ok().flatten();
        let is_dolphin = is_dolphin_class(&instance, &class);

        Ok(ActiveWindowInfo {
            window: win,
            class_instance: instance,
            class_name: class,
            pid,
            is_dolphin,
        })
    }

    /// Reads and parses the bounded `WM_CLASS` property of a window.
    pub fn read_wm_class(&self, window: Window) -> Result<(String, String), X11Error> {
        let reply = self
            .conn
            .get_property(
                false,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                0,
                (MAX_WM_CLASS_BYTES / 4) as u32,
            )?
            .reply()?;

        if reply.type_ != u32::from(AtomEnum::STRING) || reply.format != 8 {
            return Err(X11Error::InvalidWmClass);
        }

        parse_wm_class(&reply.value).ok_or(X11Error::InvalidWmClass)
    }

    /// Reads the `_NET_WM_PID` cardinal property of a window.
    pub fn read_wm_pid(&self, window: Window) -> Result<Option<u32>, X11Error> {
        let reply = self
            .conn
            .get_property(
                false,
                window,
                self.atoms.net_wm_pid,
                AtomEnum::CARDINAL,
                0,
                1,
            )?
            .reply()?;

        if reply.type_ != u32::from(AtomEnum::CARDINAL)
            || reply.format != 32
            || reply.value.len() < 4
        {
            return Ok(None);
        }

        let pid = u32::from_ne_bytes(
            reply.value[0..4]
                .try_into()
                .map_err(|_| X11Error::MalformedProperty)?,
        );
        if pid == 0 { Ok(None) } else { Ok(Some(pid)) }
    }

    /// Reads window title from `_NET_WM_NAME` (UTF8) falling back to `WM_NAME`.
    pub fn read_window_title(&self, window: Window) -> Result<Option<String>, X11Error> {
        // 1. Try _NET_WM_NAME (UTF8_STRING)
        let reply = self
            .conn
            .get_property(
                false,
                window,
                self.atoms.net_wm_name,
                self.atoms.utf8_string,
                0,
                (MAX_WINDOW_TITLE_BYTES / 4) as u32,
            )?
            .reply()?;

        if reply.type_ == self.atoms.utf8_string && reply.format == 8 && !reply.value.is_empty() {
            let len = reply.value.len().min(MAX_WINDOW_TITLE_BYTES);
            let bytes = &reply.value[..len];
            let trimmed = if bytes.last() == Some(&0) {
                &bytes[..bytes.len() - 1]
            } else {
                bytes
            };
            if let Ok(title) = std::str::from_utf8(trimmed) {
                return Ok(Some(title.to_string()));
            }
        }

        // 2. Fallback to WM_NAME (STRING)
        let reply = self
            .conn
            .get_property(
                false,
                window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                0,
                (MAX_WINDOW_TITLE_BYTES / 4) as u32,
            )?
            .reply()?;

        if reply.type_ == u32::from(AtomEnum::STRING)
            && reply.format == 8
            && !reply.value.is_empty()
        {
            let len = reply.value.len().min(MAX_WINDOW_TITLE_BYTES);
            let bytes = &reply.value[..len];
            let trimmed = if bytes.last() == Some(&0) {
                &bytes[..bytes.len() - 1]
            } else {
                bytes
            };
            if let Ok(title) = std::str::from_utf8(trimmed) {
                return Ok(Some(title.to_string()));
            }
        }

        Ok(None)
    }

    /// Finds an Entropy top-level window by exact window title and optional PID.
    pub fn find_window_by_pid_and_title(
        &self,
        expected_pid: Option<u32>,
        exact_title: &str,
    ) -> Result<Option<Window>, X11Error> {
        let windows = self.collect_candidate_windows()?;

        for win in windows {
            if let Some(exp_pid) = expected_pid {
                match self.read_wm_pid(win) {
                    Ok(Some(pid)) if pid == exp_pid => {}
                    _ => continue,
                }
            }

            match self.read_window_title(win) {
                Ok(Some(title)) if title == exact_title => {
                    return Ok(Some(win));
                }
                _ => continue,
            }
        }

        Ok(None)
    }

    /// Lists every top-level window owned by `pid` with exactly `exact_title`.
    pub fn find_windows_by_pid_and_title(
        &self,
        pid: u32,
        exact_title: &str,
    ) -> Result<Vec<Window>, X11Error> {
        Ok(self
            .collect_candidate_windows()?
            .into_iter()
            .filter(|&win| matches!(self.read_wm_pid(win), Ok(Some(found)) if found == pid))
            .filter(|&win| {
                matches!(self.read_window_title(win), Ok(Some(title)) if title == exact_title)
            })
            .collect())
    }

    /// Collects candidate client windows from `_NET_CLIENT_LIST` or root `query_tree`.
    fn collect_candidate_windows(&self) -> Result<Vec<Window>, X11Error> {
        let mut result = Vec::new();
        if let Ok(cookie) = self.conn.get_property(
            false,
            self.root,
            self.atoms.net_client_list,
            AtomEnum::WINDOW,
            0,
            1024,
        ) {
            if let Ok(reply) = cookie.reply() {
                if reply.type_ == u32::from(AtomEnum::WINDOW)
                    && reply.format == 32
                    && reply.value.len() >= 4
                {
                    for chunk in reply.value.chunks_exact(4) {
                        let win = u32::from_ne_bytes(chunk.try_into().unwrap());
                        if win != 0 && win != x11rb::NONE {
                            result.push(win);
                        }
                    }
                }
            }
        }

        if let Ok(tree) = self.conn.query_tree(self.root) {
            if let Ok(reply) = tree.reply() {
                for child in reply.children {
                    if !result.contains(&child) {
                        result.push(child);
                    }
                }
            }
        }
        Ok(result)
    }
    /// Sets overlay window properties:
    /// - `WM_HINTS` input hint = false (no-focus)
    /// - `_NET_WM_WINDOW_TYPE` = popup menu / utility
    /// - `_NET_WM_STATE` = above, skip taskbar, skip pager
    pub fn configure_overlay_window_properties(&self, window: Window) -> Result<(), X11Error> {
        // 1. WmHints: input = false (no focus)
        let hints = x11rb::properties::WmHints {
            input: Some(false),
            ..Default::default()
        };
        hints.set(&self.conn, window)?.check()?;

        // 2. _NET_WM_WINDOW_TYPE -> popup_menu, utility
        change_property_u32(
            &self.conn,
            PropMode::REPLACE,
            window,
            self.atoms.net_wm_window_type,
            u32::from(AtomEnum::ATOM),
            &[
                self.atoms.net_wm_window_type_popup_menu,
                self.atoms.net_wm_window_type_utility,
            ],
        )?;

        // 3. _NET_WM_STATE -> above, skip_taskbar, skip_pager
        change_property_u32(
            &self.conn,
            PropMode::REPLACE,
            window,
            self.atoms.net_wm_state,
            u32::from(AtomEnum::ATOM),
            &[
                self.atoms.net_wm_state_above,
                self.atoms.net_wm_state_skip_taskbar,
                self.atoms.net_wm_state_skip_pager,
            ],
        )?;

        // Send EWMH ClientMessage to root window to notify active window manager (action 1: ADD)
        self.send_net_wm_state_message(
            window,
            1,
            self.atoms.net_wm_state_above,
            self.atoms.net_wm_state_skip_taskbar,
        )?;
        self.send_net_wm_state_message(window, 1, self.atoms.net_wm_state_skip_pager, 0)?;

        self.conn.flush()?;
        Ok(())
    }

    /// Positions and sizes a window relative to the root window.
    pub fn configure_window_position_and_size(
        &self,
        window: Window,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<(), X11Error> {
        let aux = ConfigureWindowAux::new()
            .x(x)
            .y(y)
            .width(width)
            .height(height);
        self.conn.configure_window(window, &aux)?.check()?;
        self.conn.flush()?;
        Ok(())
    }

    /// Returns the window's actual top-left corner in physical root coordinates,
    /// including any window-manager reparenting or placement adjustment.
    pub fn window_root_origin(&self, window: Window) -> Result<Point, X11Error> {
        let reply = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)?
            .reply()?;
        Ok(Point::new(i32::from(reply.dst_x), i32::from(reply.dst_y)))
    }

    /// Moves a window without resizing it.
    pub fn move_window(&self, window: Window, x: i32, y: i32) -> Result<(), X11Error> {
        self.conn
            .configure_window(window, &ConfigureWindowAux::new().x(x).y(y))?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }

    /// Work area `(left, top, right, bottom)` of the current virtual desktop
    /// (EWMH `_NET_WORKAREA`: the screen minus panels), if the window manager
    /// publishes it.
    pub fn work_area(&self) -> Option<(i32, i32, i32, i32)> {
        let read_cardinals = |atom: Atom, length: u32| -> Option<Vec<u32>> {
            let reply = self
                .conn
                .get_property(false, self.root, atom, AtomEnum::CARDINAL, 0, length)
                .ok()?
                .reply()
                .ok()?;
            if reply.format != 32 {
                return None;
            }
            Some(reply.value32()?.collect())
        };
        let desktop = read_cardinals(self.atoms.net_current_desktop, 1)
            .and_then(|values| values.first().copied())
            .unwrap_or(0) as usize;
        let areas = read_cardinals(self.atoms.net_workarea, 4096)?;
        let area = areas.chunks_exact(4).nth(desktop)?;
        let (x, y) = (area[0] as i32, area[1] as i32);
        let right = x.checked_add(i32::try_from(area[2]).ok()?)?;
        let bottom = y.checked_add(i32::try_from(area[3]).ok()?)?;
        (right > x && bottom > y).then_some((x, y, right, bottom))
    }

    /// Keeps a utility window (the floating shelf) visible: above every other
    /// window, on every virtual desktop, without taskbar or pager entries, and
    /// raised. Mapped windows only honour EWMH ClientMessages (not state
    /// properties), and the window is never activated so the file manager
    /// keeps keyboard focus.
    pub fn pin_utility_window(&self, window: Window) -> Result<(), X11Error> {
        change_property_u32(
            &self.conn,
            PropMode::REPLACE,
            window,
            self.atoms.net_wm_window_type,
            u32::from(AtomEnum::ATOM),
            &[self.atoms.net_wm_window_type_utility],
        )?;
        self.send_net_wm_state_message(
            window,
            1,
            self.atoms.net_wm_state_above,
            self.atoms.net_wm_state_sticky,
        )?;
        self.send_net_wm_state_message(
            window,
            1,
            self.atoms.net_wm_state_skip_taskbar,
            self.atoms.net_wm_state_skip_pager,
        )?;
        // `_NET_WM_DESKTOP` 0xFFFFFFFF: all desktops.
        let on_all_desktops = ClientMessageEvent::new(
            32,
            window,
            self.atoms.net_wm_desktop,
            [0xFFFF_FFFF, 1, 0, 0, 0],
        );
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                on_all_desktops,
            )?
            .check()?;
        self.conn
            .configure_window(
                window,
                &ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE),
            )?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }

    /// Helper to send `_NET_WM_STATE` ClientMessage to root.
    fn send_net_wm_state_message(
        &self,
        window: Window,
        action: u32,
        first: Atom,
        second: Atom,
    ) -> Result<(), X11Error> {
        let data: [u32; 5] = [action, first, second, 1, 0];
        let event = ClientMessageEvent::new(32, window, self.atoms.net_wm_state, data);
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )?
            .check()?;
        Ok(())
    }
}

/// Helper to serialize and change a 32-bit format X11 property.
fn change_property_u32<C: xproto::ConnectionExt + ?Sized>(
    conn: &C,
    mode: PropMode,
    window: Window,
    property: Atom,
    type_: Atom,
    data: &[u32],
) -> Result<(), X11Error> {
    let mut bytes = Vec::with_capacity(data.len() * 4);
    for val in data {
        bytes.extend_from_slice(&val.to_ne_bytes());
    }
    conn.change_property(mode, window, property, type_, 32, data.len() as u32, &bytes)?
        .check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_wm_class_valid_standard() {
        let raw = b"dolphin\0org.kde.dolphin\0";
        let parsed = parse_wm_class(raw).expect("standard WM_CLASS should parse");
        assert_eq!(parsed.0, "dolphin");
        assert_eq!(parsed.1, "org.kde.dolphin");
    }

    #[test]
    fn test_parse_wm_class_no_trailing_null() {
        let raw = b"dolphin\0dolphin";
        let parsed = parse_wm_class(raw).expect("WM_CLASS without trailing null should parse");
        assert_eq!(parsed.0, "dolphin");
        assert_eq!(parsed.1, "dolphin");
    }

    #[test]
    fn test_parse_wm_class_multiple_trailing_nulls() {
        let raw = b"instance_name\0ClassName\0\0\0";
        let parsed = parse_wm_class(raw).expect("WM_CLASS with extra trailing nulls should parse");
        assert_eq!(parsed.0, "instance_name");
        assert_eq!(parsed.1, "ClassName");
    }

    #[test]
    fn test_parse_wm_class_missing_null_fails() {
        let raw = b"dolphin";
        assert!(parse_wm_class(raw).is_none());
    }

    #[test]
    fn test_parse_wm_class_empty_fails() {
        assert!(parse_wm_class(b"").is_none());
    }

    #[test]
    fn test_parse_wm_class_only_null_fails() {
        assert!(parse_wm_class(b"\0").is_none());
    }

    #[test]
    fn test_parse_wm_class_invalid_utf8_fails() {
        let invalid = b"dol\xffphin\0dolphin\0";
        assert!(parse_wm_class(invalid).is_none());

        let invalid_class = b"dolphin\0dol\xffphin\0";
        assert!(parse_wm_class(invalid_class).is_none());
    }

    #[test]
    fn test_parse_wm_class_exceeds_bound_fails() {
        let mut big = vec![b'a'; MAX_WM_CLASS_BYTES + 10];
        big[10] = 0;
        assert!(parse_wm_class(&big).is_none());
    }

    #[test]
    fn test_is_dolphin_class() {
        assert!(is_dolphin_class("dolphin", "dolphin"));
        assert!(is_dolphin_class("dolphin", "org.kde.dolphin"));
        assert!(is_dolphin_class("Dolphin", "org.kde.Dolphin"));
        assert!(is_dolphin_class("org.kde.dolphin", "other"));
        assert!(!is_dolphin_class("kwrite", "kwrite"));
        assert!(!is_dolphin_class("dolphin-emu", "dolphin-emu"));
        assert!(!is_dolphin_class("", ""));
    }

    #[test]
    fn test_modifier_mask_parsing() {
        // Empty
        let empty = ModifierMaskState::from_mask(0);
        assert!(!empty.shift);
        assert!(!empty.ctrl);
        assert!(!empty.alt);

        // Shift only (bit 0)
        let shift = ModifierMaskState::from_mask(1 << 0);
        assert!(shift.shift);
        assert!(!shift.ctrl);
        assert!(!shift.alt);
        assert!(shift.to_modifier_snapshot().is_single());
        assert_eq!(
            shift.to_modifier_snapshot().single_category(),
            Some(entropy_core::capabilities::WheelCategory::Conversion)
        );

        // Control only (bit 2)
        let ctrl = ModifierMaskState::from_mask(1 << 2);
        assert!(!ctrl.shift);
        assert!(ctrl.ctrl);
        assert!(!ctrl.alt);
        assert!(ctrl.to_modifier_snapshot().is_single());
        assert_eq!(
            ctrl.to_modifier_snapshot().single_category(),
            Some(entropy_core::capabilities::WheelCategory::ProcessingTools)
        );

        // Alt only (Mod1, bit 3)
        let alt = ModifierMaskState::from_mask(1 << 3);
        assert!(!alt.shift);
        assert!(!alt.ctrl);
        assert!(alt.alt);
        assert!(alt.to_modifier_snapshot().is_single());
        assert_eq!(
            alt.to_modifier_snapshot().single_category(),
            Some(entropy_core::capabilities::WheelCategory::FileActions)
        );

        // CapsLock (bit 1) and NumLock (bit 4) do not affect Shift/Ctrl/Alt
        let locks = ModifierMaskState::from_mask((1 << 1) | (1 << 4));
        assert!(!locks.shift);
        assert!(!locks.ctrl);
        assert!(!locks.alt);

        // Shift + Alt
        let shift_alt = ModifierMaskState::from_mask((1 << 0) | (1 << 3));
        assert!(shift_alt.shift);
        assert!(!shift_alt.ctrl);
        assert!(shift_alt.alt);
        assert!(!shift_alt.to_modifier_snapshot().is_single());
    }

    #[test]
    fn test_button_mask_parsing() {
        assert!(!ButtonMaskState::from_mask(0).any_pressed());

        let b1 = ButtonMaskState::from_mask(1 << 8);
        assert!(b1.button1);
        assert!(!b1.button2);
        assert!(!b1.button3);
        assert!(b1.any_pressed());

        let b2 = ButtonMaskState::from_mask(1 << 9);
        assert!(!b2.button1);
        assert!(b2.button2);
        assert!(!b2.button3);
        assert!(b2.any_pressed());

        let b3 = ButtonMaskState::from_mask(1 << 10);
        assert!(!b3.button1);
        assert!(!b3.button2);
        assert!(b3.button3);
        assert!(b3.any_pressed());

        // Buttons 4 and 5 (scroll wheel) are not buttons 1-3
        let scroll = ButtonMaskState::from_mask((1 << 11) | (1 << 12));
        assert!(!scroll.button1);
        assert!(!scroll.button2);
        assert!(!scroll.button3);
        assert!(!scroll.any_pressed());

        let multi = ButtonMaskState::from_mask((1 << 8) | (1 << 10));
        assert!(multi.button1);
        assert!(!multi.button2);
        assert!(multi.button3);
        assert!(multi.any_pressed());
    }

    #[test]
    fn test_is_key_bit_set() {
        let mut keymap = [0u8; 32];

        // Set keycode 0: byte 0, bit 0
        keymap[0] |= 1 << 0;
        assert!(is_key_bit_set(&keymap, 0));
        assert!(!is_key_bit_set(&keymap, 1));

        // Set keycode 7: byte 0, bit 7
        keymap[0] |= 1 << 7;
        assert!(is_key_bit_set(&keymap, 7));

        // Set keycode 8: byte 1, bit 0
        keymap[1] |= 1 << 0;
        assert!(is_key_bit_set(&keymap, 8));

        // Set keycode 54: byte 6, bit 6 (54 = 6*8 + 6)
        keymap[6] |= 1 << 6;
        assert!(is_key_bit_set(&keymap, 54));

        // Set keycode 255: byte 31, bit 7
        keymap[31] |= 1 << 7;
        assert!(is_key_bit_set(&keymap, 255));
        assert!(!is_key_bit_set(&keymap, 254));
    }

    #[test]
    fn test_resolve_narrow_keycodes_and_inspect() {
        let min_kc = 8u8;
        let keysyms_per_kc = 2u8;

        // Mock keysym table:
        // Keycode 8: Space (0x0020), Space (0x0020)
        // Keycode 9: Escape (0xFF1B), None (0)
        // Keycode 10: Tab (0xFF09), None (0)
        // Keycode 11: 'c' (0x0063), 'C' (0x0043)
        // Keycode 12: 'd' (0x0064), 'D' (0x0044)
        let keysyms = vec![
            0x0020, 0x0020, // 8
            0xFF1B, 0x0000, // 9 (Escape)
            0xFF09, 0x0000, // 10 (Tab)
            0x0063, 0x0043, // 11 (C)
            0x0064, 0x0044, // 12 (D)
        ];

        let narrow = resolve_narrow_keycodes_from_mapping(min_kc, keysyms_per_kc, &keysyms);
        assert_eq!(narrow.escape_keycodes, vec![9]);
        assert_eq!(narrow.tab_keycodes, vec![10]);
        assert_eq!(narrow.c_keycodes, vec![11]);

        let mut keymap = [0u8; 32];
        let initial = narrow.inspect(&keymap);
        assert!(!initial.any_pressed());
        assert!(!initial.c_pressed);
        assert!(!initial.tab_pressed);
        assert!(!initial.escape_pressed);

        // Press 'd' (keycode 12) -> should NOT trigger any cancel key
        keymap[1] |= 1 << (12 % 8); // 12 / 8 = 1, 12 % 8 = 4
        let after_d = narrow.inspect(&keymap);
        assert!(!after_d.any_pressed());

        // Press 'c' (keycode 11) -> byte 1, bit 3
        keymap[1] |= 1 << (11 % 8);
        let after_c = narrow.inspect(&keymap);
        assert!(after_c.c_pressed);
        assert!(!after_c.tab_pressed);
        assert!(!after_c.escape_pressed);
        assert!(after_c.any_pressed());

        // Press Escape (keycode 9) -> byte 1, bit 1
        keymap[1] |= 1 << (9 % 8);
        let after_esc = narrow.inspect(&keymap);
        assert!(after_esc.c_pressed);
        assert!(after_esc.escape_pressed);
        assert!(!after_esc.tab_pressed);
    }

    #[test]
    fn test_detect_session_type_from_env() {
        assert_eq!(
            detect_session_type_from_env(Some("wayland"), None, None),
            DesktopSessionType::Wayland
        );
        assert_eq!(
            detect_session_type_from_env(Some("Wayland"), None, None),
            DesktopSessionType::Wayland
        );
        assert_eq!(
            detect_session_type_from_env(Some("x11"), None, None),
            DesktopSessionType::X11
        );
        assert_eq!(
            detect_session_type_from_env(Some("X11"), None, None),
            DesktopSessionType::X11
        );
        assert_eq!(
            detect_session_type_from_env(None, Some("wayland-0"), None),
            DesktopSessionType::Wayland
        );
        assert_eq!(
            detect_session_type_from_env(None, None, Some(":0")),
            DesktopSessionType::X11
        );
        assert_eq!(
            detect_session_type_from_env(None, None, None),
            DesktopSessionType::Unknown
        );
        assert_eq!(
            detect_session_type_from_env(Some("tty"), None, None),
            DesktopSessionType::Unknown
        );
        assert_eq!(
            detect_session_type_from_env(Some("tty"), Some("wayland-0"), None),
            DesktopSessionType::Wayland
        );
    }

    #[test]
    fn test_input_snapshot_conversions() {
        let snapshot = InputSnapshot {
            root_x: 250,
            root_y: 400,
            modifiers: ModifierMaskState {
                shift: true,
                ctrl: false,
                alt: false,
            },
            buttons: ButtonMaskState {
                button1: false,
                button2: false,
                button3: false,
            },
            cancel_keys: NarrowKeyCancelState {
                c_pressed: false,
                tab_pressed: false,
                escape_pressed: false,
            },
        };

        assert_eq!(snapshot.point(), Point::new(250, 400));

        let mod_snap = snapshot.modifier_snapshot();
        assert!(mod_snap.shift);
        assert!(!mod_snap.ctrl);
        assert!(!mod_snap.alt);

        let btn_cancel = snapshot.button_cancel_snapshot();
        assert!(!btn_cancel.any_pointer_button);
        assert!(!btn_cancel.key_c);
        assert!(!btn_cancel.key_tab);
        assert!(!btn_cancel.key_escape);
        assert!(!btn_cancel.has_cancel_or_button());
    }
}
