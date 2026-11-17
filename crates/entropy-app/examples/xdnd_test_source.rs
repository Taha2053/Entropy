// SPDX-License-Identifier: AGPL-3.0-or-later
//! Controlled X11 XDND v5 test source for deterministic nested-session testing.
//!
//! Emulates a real file-manager drag operation over X11 using x11rb and XTEST:
//! 1. Claims `XdndSelection` ownership.
//! 2. Synthesizes button-1 press and pointer motion past the drag threshold.
//! 3. Discovers the mapped `XdndAware` target window and measures map latency.
//! 4. Optionally taps Shift/Ctrl/Alt or Escape.
//! 5. Dispatches `XdndEnter` and `XdndPosition` at target coordinates.
//! 6. Fulfills `SelectionRequest` for `text/uri-list` with configured payload.
//! 7. Dispatches `XdndDrop` or `XdndLeave` and records `XdndStatus` and `XdndFinished`.
//! 8. Asserts source file integrity and prints machine-readable JSON on stdout.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const BUTTON_PRESS_EVENT: u8 = 4;
const BUTTON_RELEASE_EVENT: u8 = 5;
const MOTION_NOTIFY_EVENT: u8 = 6;
const KEY_PRESS_EVENT: u8 = 2;
const KEY_RELEASE_EVENT: u8 = 3;

const XK_SHIFT_L: u32 = 0xffe1;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_ALT_L: u32 = 0xffe9;
const XK_ESCAPE: u32 = 0xff1b;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActionType {
    Drop,
    Leave,
    Escape,
    Stay,
}

#[derive(Debug, Clone)]
struct SourceConfig {
    source_x: i16,
    source_y: i16,
    drag_dx: i16,
    drag_dy: i16,
    target_offset_x: i16,
    target_offset_y: i16,
    action: ActionType,
    tap_modifier: Option<String>,
    payload: String,
    source_file: Option<PathBuf>,
    timeout: Duration,
    /// Single MIME type offered in `XdndEnter` and served for `XdndSelection`.
    mime_type: String,
}

struct XdndAtoms {
    xdnd_aware: Atom,
    xdnd_selection: Atom,
    xdnd_enter: Atom,
    xdnd_position: Atom,
    xdnd_status: Atom,
    xdnd_leave: Atom,
    xdnd_drop: Atom,
    xdnd_finished: Atom,
    xdnd_action_copy: Atom,
    entropy_drag_target: Atom,
}

impl XdndAtoms {
    fn intern(conn: &RustConnection) -> Result<Self, Box<dyn std::error::Error>> {
        let xdnd_aware = conn.intern_atom(false, b"XdndAware")?;
        let xdnd_selection = conn.intern_atom(false, b"XdndSelection")?;
        let xdnd_enter = conn.intern_atom(false, b"XdndEnter")?;
        let xdnd_position = conn.intern_atom(false, b"XdndPosition")?;
        let xdnd_status = conn.intern_atom(false, b"XdndStatus")?;
        let xdnd_leave = conn.intern_atom(false, b"XdndLeave")?;
        let xdnd_drop = conn.intern_atom(false, b"XdndDrop")?;
        let xdnd_finished = conn.intern_atom(false, b"XdndFinished")?;
        let xdnd_action_copy = conn.intern_atom(false, b"XdndActionCopy")?;
        let entropy_drag_target = conn.intern_atom(false, b"ENTROPY_XDND_TARGET")?;

        Ok(Self {
            xdnd_aware: xdnd_aware.reply()?.atom,
            xdnd_selection: xdnd_selection.reply()?.atom,
            xdnd_enter: xdnd_enter.reply()?.atom,
            xdnd_position: xdnd_position.reply()?.atom,
            xdnd_status: xdnd_status.reply()?.atom,
            xdnd_leave: xdnd_leave.reply()?.atom,
            xdnd_drop: xdnd_drop.reply()?.atom,
            xdnd_finished: xdnd_finished.reply()?.atom,
            xdnd_action_copy: xdnd_action_copy.reply()?.atom,
            entropy_drag_target: entropy_drag_target.reply()?.atom,
        })
    }
}

fn compute_sha256(path: &Path) -> Option<String> {
    entropy_engine::bundle::Sha256::digest_file_hex(path).ok()
}

fn parse_args() -> Result<SourceConfig, String> {
    let mut args = std::env::args().skip(1);
    let mut config = SourceConfig {
        source_x: 400,
        source_y: 300,
        drag_dx: 30,
        drag_dy: 0,
        target_offset_x: 0,
        target_offset_y: -100, // Wedge 0 (top / 12 o'clock)
        action: ActionType::Drop,
        tap_modifier: None,
        payload: String::new(),
        source_file: None,
        timeout: Duration::from_secs(4),
        mime_type: "text/uri-list".to_string(),
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--source-x" => {
                config.source_x = args
                    .next()
                    .ok_or("missing --source-x value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--source-y" => {
                config.source_y = args
                    .next()
                    .ok_or("missing --source-y value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--drag-dx" => {
                config.drag_dx = args
                    .next()
                    .ok_or("missing --drag-dx value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--drag-dy" => {
                config.drag_dy = args
                    .next()
                    .ok_or("missing --drag-dy value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--target-offset-x" => {
                config.target_offset_x = args
                    .next()
                    .ok_or("missing --target-offset-x value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--target-offset-y" => {
                config.target_offset_y = args
                    .next()
                    .ok_or("missing --target-offset-y value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
            }
            "--action" => {
                let act = args.next().ok_or("missing --action value")?;
                config.action = match act.to_lowercase().as_str() {
                    "drop" => ActionType::Drop,
                    "leave" => ActionType::Leave,
                    "escape" => ActionType::Escape,
                    "stay" => ActionType::Stay,
                    other => return Err(format!("unknown action: {other}")),
                };
            }
            "--tap-modifier" => {
                config.tap_modifier = Some(
                    args.next()
                        .ok_or("missing --tap-modifier value")?
                        .to_lowercase(),
                );
            }
            "--payload-uris" => {
                let uris = args.next().ok_or("missing --payload-uris value")?;
                let mut lines = Vec::new();
                for uri in uris.split(',') {
                    let trimmed = uri.trim();
                    if !trimmed.is_empty() {
                        lines.push(if trimmed.starts_with("file://") {
                            trimmed.to_string()
                        } else {
                            format!("file://{trimmed}")
                        });
                    }
                }
                config.payload = lines.join("\r\n") + "\r\n";
            }
            "--raw-payload" => {
                config.payload = args.next().ok_or("missing --raw-payload value")?;
            }
            "--source-file" => {
                config.source_file = Some(PathBuf::from(
                    args.next().ok_or("missing --source-file value")?,
                ));
            }
            "--timeout-ms" => {
                let ms: u64 = args
                    .next()
                    .ok_or("missing --timeout-ms value")?
                    .parse()
                    .map_err(|e| format!("{e}"))?;
                config.timeout = Duration::from_millis(ms);
            }
            "--mime-type" => {
                config.mime_type = args.next().ok_or("missing --mime-type value")?;
            }
            _ => {}
        }
    }

    Ok(config)
}

fn resolve_keycodes(conn: &RustConnection) -> Result<HashMap<u32, u8>, Box<dyn std::error::Error>> {
    let min_kc = conn.setup().min_keycode;
    let max_kc = conn.setup().max_keycode;
    let count = max_kc
        .checked_sub(min_kc)
        .and_then(|d| d.checked_add(1))
        .unwrap_or(0);
    let mapping = conn.get_keyboard_mapping(min_kc, count)?.reply()?;
    let per_kc = mapping.keysyms_per_keycode as usize;
    let mut map = HashMap::new();

    for (idx, chunk) in mapping.keysyms.chunks(per_kc).enumerate() {
        let keycode = min_kc + idx as u8;
        for &sym in chunk {
            if sym != 0 {
                map.entry(sym).or_insert(keycode);
            }
        }
    }

    Ok(map)
}

fn find_xdnd_target(
    conn: &RustConnection,
    root: Window,
    source_window: Window,
    xdnd_aware: Atom,
    entropy_drag_target: Atom,
) -> Result<Option<Window>, Box<dyn std::error::Error>> {
    let tree = conn.query_tree(root)?.reply()?;
    for window in tree.children.into_iter().rev() {
        if window == source_window {
            continue;
        }
        let marker = conn
            .get_property(false, window, entropy_drag_target, AtomEnum::CARDINAL, 0, 1)?
            .reply()?;
        if marker.type_ != u32::from(AtomEnum::CARDINAL)
            || marker.format != 32
            || marker.value32().and_then(|mut values| values.next()) != Some(1)
        {
            continue;
        }
        let aware = conn
            .get_property(false, window, xdnd_aware, AtomEnum::ATOM, 0, 1)?
            .reply()?;
        let attrs = conn.get_window_attributes(window)?.reply()?;
        if aware.type_ == u32::from(AtomEnum::ATOM)
            && aware.format == 32
            && attrs.map_state == xproto::MapState::VIEWABLE
        {
            return Ok(Some(window));
        }
    }
    Ok(None)
}

fn window_viewable(conn: &RustConnection, window: Window) -> bool {
    conn.get_window_attributes(window)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|attrs| attrs.map_state == xproto::MapState::VIEWABLE)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config =
        parse_args().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;

    let initial_source_hash = config.source_file.as_deref().and_then(compute_sha256);

    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let atoms = XdndAtoms::intern(&conn)?;
    let offered_type = conn
        .intern_atom(false, config.mime_type.as_bytes())?
        .reply()?
        .atom;
    let keycodes = resolve_keycodes(&conn)?;

    let source_window = conn.generate_id()?;
    conn.create_window(
        screen.root_depth,
        source_window,
        root,
        config.source_x.saturating_sub(100),
        config.source_y.saturating_sub(100),
        200,
        200,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().event_mask(
            EventMask::PROPERTY_CHANGE
                | EventMask::SUBSTRUCTURE_NOTIFY
                | EventMask::STRUCTURE_NOTIFY,
        ),
    )?;
    conn.map_window(source_window)?;
    conn.flush()?;

    // Place the pointer and press button 1 before claiming XdndSelection. The
    // destination deliberately requires both facts in the XFixes owner event.
    conn.xtest_fake_input(
        MOTION_NOTIFY_EVENT,
        0,
        0,
        root,
        config.source_x,
        config.source_y,
        0,
    )?
    .check()?;
    conn.xtest_fake_input(
        BUTTON_PRESS_EVENT,
        1,
        0,
        root,
        config.source_x,
        config.source_y,
        0,
    )?
    .check()?;
    conn.flush()?;

    let drag_start_instant = Instant::now();
    conn.set_selection_owner(source_window, atoms.xdnd_selection, x11rb::CURRENT_TIME)?
        .check()?;
    conn.flush()?;
    std::thread::sleep(Duration::from_millis(5));
    // 3. Move mouse to cross motion threshold
    let moved_x = config.source_x + config.drag_dx;
    let moved_y = config.source_y + config.drag_dy;
    conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, root, moved_x, moved_y, 0)?;
    conn.flush()?;

    // 4. Discover mapped XdndAware target window and record map latency
    let deadline = Instant::now() + config.timeout;
    let mut target_window_opt = None;
    let mut target_mapped_latency_ms = 0.0;

    while Instant::now() < deadline {
        if let Some(target) = find_xdnd_target(
            &conn,
            root,
            source_window,
            atoms.xdnd_aware,
            atoms.entropy_drag_target,
        )? {
            target_window_opt = Some(target);
            target_mapped_latency_ms = drag_start_instant.elapsed().as_secs_f64() * 1000.0;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let target_window = match target_window_opt {
        Some(w) => w,
        None => {
            // Target never appeared
            let _ = conn.xtest_fake_input(BUTTON_RELEASE_EVENT, 1, 0, root, moved_x, moved_y, 0);
            let _ = conn.flush();
            let result = serde_json::json!({
                "source_window": source_window,
                "target_window": null,
                "target_mapped_latency_ms": null,
                "status_received": false,
                "status_accepted": false,
                "status_action": null,
                "selection_requested": false,
                "finished_received": false,
                "finished_success": false,
                "finished_action": null,
                "target_unmapped": false,
                "source_intact": config.source_file.as_deref().and_then(compute_sha256) == initial_source_hash,
                "error": "timed out waiting for XdndAware target window to map",
            });
            println!("{}", serde_json::to_string(&result)?);
            return Ok(());
        }
    };

    // 5. If tap modifier requested, simulate key press and release
    if let Some(mod_name) = config.tap_modifier.as_deref() {
        let keysym = match mod_name {
            "shift" => XK_SHIFT_L,
            "ctrl" | "control" => XK_CONTROL_L,
            "alt" => XK_ALT_L,
            _ => 0,
        };
        if let Some(&kc) = keycodes.get(&keysym) {
            conn.xtest_fake_input(KEY_PRESS_EVENT, kc, 0, root, moved_x, moved_y, 0)?;
            conn.flush()?;
            std::thread::sleep(Duration::from_millis(50));
            conn.xtest_fake_input(KEY_RELEASE_EVENT, kc, 0, root, moved_x, moved_y, 0)?;
            conn.flush()?;
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    // 6. Send XdndEnter
    let enter_msg = ClientMessageEvent::new(
        32,
        target_window,
        atoms.xdnd_enter,
        [
            source_window,
            (5 << 24), // Xdnd version 5, <= 3 types
            offered_type,
            0,
            0,
        ],
    );
    conn.send_event(false, target_window, EventMask::NO_EVENT, enter_msg)?
        .check()?;
    conn.flush()?;

    // 7. Calculate target coordinates: target position is moved_x + target_offset_x, moved_y + target_offset_y
    let pos_x = moved_x + config.target_offset_x;
    let pos_y = moved_y + config.target_offset_y;
    conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, root, pos_x, pos_y, 0)?;
    conn.flush()?;
    std::thread::sleep(Duration::from_millis(20));

    // Send XdndPosition
    let send_position = || -> Result<(), Box<dyn std::error::Error>> {
        let pos_msg = ClientMessageEvent::new(
            32,
            target_window,
            atoms.xdnd_position,
            [
                source_window,
                0,
                (((pos_x as u32) << 16) | ((pos_y as u32) & 0xffff)),
                // Real sources send server time; CURRENT_TIME is rejected as stale.
                std::fs::read_to_string("/proc/uptime")
                    .ok()
                    .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
                    .map_or(1, |secs| (secs * 1000.0) as u32),
                atoms.xdnd_action_copy,
            ],
        );
        conn.send_event(false, target_window, EventMask::NO_EVENT, pos_msg)?
            .check()?;
        conn.flush()?;
        Ok(())
    };
    send_position()?;
    let mut last_position_sent = Instant::now();

    // 8. Event loop: handle SelectionRequest, XdndStatus, and perform action
    let mut status_received = false;
    let mut status_accepted = false;
    let mut status_action: Option<String> = None;
    let mut selection_requested = false;
    let mut finished_received = false;
    let mut finished_success = false;
    let mut finished_action: Option<String> = None;
    let mut action_sent = false;
    let mut rejected_before_status = false;

    let loop_deadline = Instant::now() + config.timeout;

    while Instant::now() < loop_deadline {
        while let Some(event) = conn.poll_for_event()? {
            match event {
                Event::SelectionRequest(req) if req.selection == atoms.xdnd_selection => {
                    selection_requested = true;
                    // Fulfill only the offered MIME type.
                    if req.target == offered_type {
                        conn.change_property8(
                            PropMode::REPLACE,
                            req.requestor,
                            req.property,
                            offered_type,
                            config.payload.as_bytes(),
                        )?
                        .check()?;
                        let notify = xproto::SelectionNotifyEvent {
                            response_type: xproto::SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection: req.selection,
                            target: req.target,
                            property: req.property,
                        };
                        conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?
                            .check()?;
                        conn.flush()?;
                    } else {
                        // Reject unknown target
                        let notify = xproto::SelectionNotifyEvent {
                            response_type: xproto::SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection: req.selection,
                            target: req.target,
                            property: x11rb::NONE,
                        };
                        conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)?
                            .check()?;
                        conn.flush()?;
                    }
                }
                Event::ClientMessage(msg) if msg.window == source_window => {
                    if msg.type_ == atoms.xdnd_status {
                        status_received = true;
                        let data = msg.data.as_data32();
                        let flags = data[1];
                        status_accepted = (flags & 1) != 0;
                        if data[4] == atoms.xdnd_action_copy {
                            status_action = Some("XdndActionCopy".to_string());
                        } else {
                            status_action = Some(format!("Atom({})", data[4]));
                        }

                        // Real sources (Qt, GTK) drop only on an accepting status and
                        // keep re-sending Position while the target has not accepted.
                        // Leave/Escape/Stay act on the first status as before.
                        let drop_ready = config.action != ActionType::Drop || status_accepted;
                        if !action_sent && drop_ready {
                            action_sent = true;
                            match config.action {
                                ActionType::Drop => {
                                    let drop_msg = ClientMessageEvent::new(
                                        32,
                                        target_window,
                                        atoms.xdnd_drop,
                                        [source_window, 0, x11rb::CURRENT_TIME, 0, 0],
                                    );
                                    conn.send_event(
                                        false,
                                        target_window,
                                        EventMask::NO_EVENT,
                                        drop_msg,
                                    )?
                                    .check()?;
                                    conn.xtest_fake_input(
                                        BUTTON_RELEASE_EVENT,
                                        1,
                                        0,
                                        root,
                                        pos_x,
                                        pos_y,
                                        0,
                                    )?;
                                    conn.flush()?;
                                }
                                ActionType::Leave => {
                                    let leave_msg = ClientMessageEvent::new(
                                        32,
                                        target_window,
                                        atoms.xdnd_leave,
                                        [source_window, 0, 0, 0, 0],
                                    );
                                    conn.send_event(
                                        false,
                                        target_window,
                                        EventMask::NO_EVENT,
                                        leave_msg,
                                    )?
                                    .check()?;
                                    conn.xtest_fake_input(
                                        BUTTON_RELEASE_EVENT,
                                        1,
                                        0,
                                        root,
                                        pos_x,
                                        pos_y,
                                        0,
                                    )?;
                                    conn.flush()?;
                                }
                                ActionType::Escape => {
                                    if let Some(&esc_kc) = keycodes.get(&XK_ESCAPE) {
                                        conn.xtest_fake_input(
                                            KEY_PRESS_EVENT,
                                            esc_kc,
                                            0,
                                            root,
                                            pos_x,
                                            pos_y,
                                            0,
                                        )?;
                                        conn.flush()?;
                                        std::thread::sleep(Duration::from_millis(30));
                                        conn.xtest_fake_input(
                                            KEY_RELEASE_EVENT,
                                            esc_kc,
                                            0,
                                            root,
                                            pos_x,
                                            pos_y,
                                            0,
                                        )?;
                                    }
                                    conn.xtest_fake_input(
                                        BUTTON_RELEASE_EVENT,
                                        1,
                                        0,
                                        root,
                                        pos_x,
                                        pos_y,
                                        0,
                                    )?;
                                    conn.flush()?;
                                }
                                ActionType::Stay => {}
                            }
                        }
                    } else if msg.type_ == atoms.xdnd_finished {
                        finished_received = true;
                        let data = msg.data.as_data32();
                        finished_success = data[1] == 1;
                        if data[2] == atoms.xdnd_action_copy {
                            finished_action = Some("XdndActionCopy".to_string());
                        } else {
                            finished_action = Some(format!("Atom({})", data[2]));
                        }
                        break;
                    }
                }
                _ => {}
            }
        }

        if action_sent && (config.action != ActionType::Drop || finished_received) {
            break;
        }
        // A target that rejects the offered types unmaps before any status;
        // that is a completed (rejected) handoff, not a timeout.
        if !action_sent && !window_viewable(&conn, target_window) {
            rejected_before_status = true;
            break;
        }

        if !action_sent
            && config.action == ActionType::Drop
            && last_position_sent.elapsed() >= Duration::from_millis(100)
        {
            send_position()?;
            last_position_sent = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // While the button is still held and the same owner keeps XdndSelection,
    // keep moving: the target must not be recaptured for this gesture.
    let mut recaptured = false;
    if rejected_before_status {
        for step in 1..=10i16 {
            conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, root, pos_x + step * 8, pos_y, 0)?;
            conn.flush()?;
            std::thread::sleep(Duration::from_millis(30));
            recaptured |= window_viewable(&conn, target_window);
        }
    }

    // Release mouse button if not yet released
    let _ = conn.xtest_fake_input(BUTTON_RELEASE_EVENT, 1, 0, root, pos_x, pos_y, 0);
    let _ = conn.flush();

    // Check if target window unmapped
    std::thread::sleep(Duration::from_millis(100));
    let target_attrs = conn.get_window_attributes(target_window)?.reply();
    let target_unmapped = match target_attrs {
        Ok(attrs) => attrs.map_state != xproto::MapState::VIEWABLE,
        Err(_) => true, // window destroyed -> unmapped
    };

    let final_source_hash = config.source_file.as_deref().and_then(compute_sha256);
    let source_exists = config.source_file.as_deref().is_none_or(|p| p.is_file());
    let source_intact = source_exists && (initial_source_hash == final_source_hash);

    let result = serde_json::json!({
        "source_window": source_window,
        "target_window": target_window,
        "target_mapped_latency_ms": target_mapped_latency_ms,
        "status_received": status_received,
        "status_accepted": status_accepted,
        "status_action": status_action,
        "selection_requested": selection_requested,
        "finished_received": finished_received,
        "finished_success": finished_success,
        "finished_action": finished_action,
        "target_unmapped": target_unmapped,
        "mime_type": config.mime_type,
        "rejected_before_status": rejected_before_status,
        "recaptured": recaptured,
        "source_intact": source_intact,
        "source_sha256": final_source_hash,
    });

    println!("{}", serde_json::to_string_pretty(&result)?);

    Ok(())
}
