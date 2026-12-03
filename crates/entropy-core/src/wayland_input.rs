// SPDX-License-Identifier: AGPL-3.0-or-later
//! State and wire types shared by the Wayland input helper and its client.
//!
//! Only Shift, Ctrl, Alt, the primary button, and relative pointer motion are
//! represented. The protocol transmits combined modifier state and gesture
//! boundaries, never other keys, raw motion deltas, or drag contents.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Version advertised by the helper on every connection.
pub const PROTOCOL_VERSION: u32 = 1;
/// Maximum line body length in bytes, excluding the LF or CRLF terminator.
pub const MAX_LINE_LEN: usize = 128;

/// Location of the local helper socket within a session's runtime directory.
pub fn socket_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("entropy").join("input.sock")
}

/// Combined state of the three tracked modifiers, regardless of side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

/// Physical keys that can affect the wheel category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackedKey {
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
}

/// Tracks each side independently so releasing one side cannot clear the other.
#[derive(Default)]
pub struct ModifierTracker {
    pressed: u8,
}

impl ModifierTracker {
    /// Start with all modifiers released.
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a physical key change; report only changes to the combined state.
    pub fn apply(&mut self, key: TrackedKey, pressed: bool) -> Option<Modifiers> {
        let before = self.state();
        let bit = 1 << key as u8;
        if pressed {
            self.pressed |= bit;
        } else {
            self.pressed &= !bit;
        }
        let after = self.state();
        (after != before).then_some(after)
    }

    /// Release all tracked keys and report the change, if any.
    pub fn reset(&mut self) -> Option<Modifiers> {
        (std::mem::take(&mut self.pressed) != 0).then_some(Modifiers::default())
    }

    /// Current combined modifier state.
    pub fn state(&self) -> Modifiers {
        let is_pressed = |left: u8, right: u8| self.pressed & ((1u8 << left) | (1u8 << right)) != 0;
        Modifiers {
            shift: is_pressed(TrackedKey::LeftShift as u8, TrackedKey::RightShift as u8),
            control: is_pressed(TrackedKey::LeftCtrl as u8, TrackedKey::RightCtrl as u8),
            alt: is_pressed(TrackedKey::LeftAlt as u8, TrackedKey::RightAlt as u8),
        }
    }
}

/// Significant boundary of a primary-button drag gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureEvent {
    DragStart,
    Release,
}

#[derive(Default)]
enum DragState {
    #[default]
    Released,
    Armed {
        dx: i64,
        dy: i64,
    },
    Dragging,
}

/// Detects one drag start per primary-button press from net motion.
pub struct DragGesture {
    threshold_squared: u64,
    state: DragState,
}

impl DragGesture {
    /// Start idle with the given displacement threshold in pixels.
    pub fn new(threshold_px: u32) -> Self {
        Self {
            threshold_squared: u64::from(threshold_px).pow(2),
            state: DragState::Released,
        }
    }

    /// Set the displacement threshold for subsequent motion samples.
    pub fn set_threshold(&mut self, threshold_px: u32) {
        self.threshold_squared = u64::from(threshold_px).pow(2);
    }

    /// Arm on press. Release only emits an event if the drag started.
    pub fn button(&mut self, pressed: bool) -> Option<GestureEvent> {
        if pressed {
            self.state = DragState::Armed { dx: 0, dy: 0 };
            None
        } else {
            matches!(std::mem::take(&mut self.state), DragState::Dragging)
                .then_some(GestureEvent::Release)
        }
    }

    /// Accumulate motion while armed; emit once when the threshold is reached.
    pub fn motion(&mut self, dx: i32, dy: i32) -> Option<GestureEvent> {
        let DragState::Armed {
            dx: accumulated_x,
            dy: accumulated_y,
        } = &mut self.state
        else {
            return None;
        };
        *accumulated_x = accumulated_x.saturating_add(i64::from(dx));
        *accumulated_y = accumulated_y.saturating_add(i64::from(dy));
        let distance_squared = accumulated_x
            .unsigned_abs()
            .saturating_pow(2)
            .saturating_add(accumulated_y.unsigned_abs().saturating_pow(2));
        if distance_squared < self.threshold_squared {
            return None;
        }
        self.state = DragState::Dragging;
        Some(GestureEvent::DragStart)
    }
}

/// A line sent from the input helper to the application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperEvent {
    Hello { version: u32 },
    Capabilities { keyboard: bool, pointer: bool },
    Modifiers(Modifiers),
    DragStart,
    Release,
}

/// A line sent from the application to the input helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppCommand {
    Config { drag_threshold_px: u32 },
}

/// A malformed or unsupported line. Errors never include the input text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    LineTooLong,
    UnknownMessage,
    InvalidFields,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LineTooLong => "input protocol line is too long",
            Self::UnknownMessage => "unknown input protocol message",
            Self::InvalidFields => "invalid input protocol fields",
        })
    }
}

impl std::error::Error for ProtocolError {}

/// Encode a helper event as one LF-terminated line.
pub fn encode_helper_event(event: &HelperEvent) -> String {
    match *event {
        HelperEvent::Hello { version } => format!("HELLO {version}\n"),
        HelperEvent::Capabilities { keyboard, pointer } => {
            format!("CAPS k={} p={}\n", u8::from(keyboard), u8::from(pointer))
        }
        HelperEvent::Modifiers(Modifiers {
            shift,
            control,
            alt,
        }) => format!(
            "MODS s={} c={} a={}\n",
            u8::from(shift),
            u8::from(control),
            u8::from(alt),
        ),
        HelperEvent::DragStart => "DRAG\n".into(),
        HelperEvent::Release => "RELEASE\n".into(),
    }
}

/// Parse a helper event, accepting no terminator, LF, or CRLF.
/// The client can compare a parsed `Hello` version to [`PROTOCOL_VERSION`].
pub fn parse_helper_event(line: &str) -> Result<HelperEvent, ProtocolError> {
    let mut fields = line_body(line)?.split(' ');
    let event = match fields.next() {
        Some("HELLO") => HelperEvent::Hello {
            version: parse_number(fields.next().ok_or(ProtocolError::InvalidFields)?)?,
        },
        Some("CAPS") => HelperEvent::Capabilities {
            keyboard: parse_flag(fields.next(), "k=")?,
            pointer: parse_flag(fields.next(), "p=")?,
        },
        Some("MODS") => HelperEvent::Modifiers(Modifiers {
            shift: parse_flag(fields.next(), "s=")?,
            control: parse_flag(fields.next(), "c=")?,
            alt: parse_flag(fields.next(), "a=")?,
        }),
        Some("DRAG") => HelperEvent::DragStart,
        Some("RELEASE") => HelperEvent::Release,
        _ => return Err(ProtocolError::UnknownMessage),
    };
    if fields.next().is_some() {
        return Err(ProtocolError::InvalidFields);
    }
    Ok(event)
}

/// Encode an app command as one LF-terminated line with a bounded threshold.
pub fn encode_app_command(command: &AppCommand) -> String {
    match *command {
        AppCommand::Config { drag_threshold_px } => {
            format!("CONFIG threshold={}\n", drag_threshold_px.clamp(1, 256))
        }
    }
}

/// Parse an app command, accepting no terminator, LF, or CRLF.
/// Thresholds are clamped to the supported range of 1–256 pixels.
pub fn parse_app_command(line: &str) -> Result<AppCommand, ProtocolError> {
    let line = line_body(line)?;
    let (kind, field) = line.split_once(' ').unwrap_or((line, ""));
    if kind != "CONFIG" {
        return Err(ProtocolError::UnknownMessage);
    }
    let value = field
        .strip_prefix("threshold=")
        .ok_or(ProtocolError::InvalidFields)?;
    Ok(AppCommand::Config {
        drag_threshold_px: parse_number(value)?.clamp(1, 256),
    })
}

fn line_body(line: &str) -> Result<&str, ProtocolError> {
    let body = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line);
    if body.len() > MAX_LINE_LEN {
        return Err(ProtocolError::LineTooLong);
    }
    Ok(body)
}

fn parse_number(value: &str) -> Result<u32, ProtocolError> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ProtocolError::InvalidFields);
    }
    value.parse().map_err(|_| ProtocolError::InvalidFields)
}

fn parse_flag(field: Option<&str>, prefix: &str) -> Result<bool, ProtocolError> {
    match field.and_then(|field| field.strip_prefix(prefix)) {
        Some("0") => Ok(false),
        Some("1") => Ok(true),
        _ => Err(ProtocolError::InvalidFields),
    }
}

struct Deadlines {
    idle: Instant,
    lifetime: Instant,
}

/// Tracks overlay idle and absolute lifetime deadlines without polling.
#[derive(Default)]
pub struct OverlayWatchdog {
    deadlines: Option<Deadlines>,
}

impl OverlayWatchdog {
    /// Maximum time without activity while an overlay is armed.
    pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
    /// Maximum duration of an overlay, even with continued activity.
    pub const MAX_LIFETIME: Duration = Duration::from_secs(15);

    /// Create a disarmed watchdog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Start both timers for a new overlay.
    pub fn arm(&mut self, now: Instant) {
        self.deadlines = Some(Deadlines {
            idle: now + Self::IDLE_TIMEOUT,
            lifetime: now + Self::MAX_LIFETIME,
        });
    }

    /// Update the idle timer without extending the absolute lifetime.
    pub fn touch(&mut self, now: Instant) {
        if let Some(deadlines) = &mut self.deadlines {
            deadlines.idle = now + Self::IDLE_TIMEOUT;
        }
    }

    /// Clear both timers.
    pub fn disarm(&mut self) {
        self.deadlines = None;
    }

    /// Whether an overlay's deadlines are being tracked.
    pub fn is_armed(&self) -> bool {
        self.deadlines.is_some()
    }

    /// Whether an armed watchdog has reached either deadline.
    pub fn expired(&self, now: Instant) -> bool {
        self.next_deadline().is_some_and(|deadline| now >= deadline)
    }

    /// Earliest idle or lifetime deadline, if armed.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.as_ref().map(|d| d.idle.min(d.lifetime))
    }
}

/// Monitor rectangle in logical layout coordinates and its device pixel scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorLayout {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
}

/// Convert surface-local logical pixels to global logical layout coordinates.
pub fn surface_to_layout(m: &MonitorLayout, sx: f64, sy: f64) -> (f64, f64) {
    (m.x + sx, m.y + sy)
}

/// Convert global logical layout coordinates to surface-local logical pixels.
pub fn layout_to_surface(m: &MonitorLayout, gx: f64, gy: f64) -> (f64, f64) {
    (gx - m.x, gy - m.y)
}

/// Find the first monitor containing the point, including only top/left edges.
pub fn monitor_index_at(monitors: &[MonitorLayout], gx: f64, gy: f64) -> Option<usize> {
    monitors
        .iter()
        .position(|m| gx >= m.x && gx < m.x + m.width && gy >= m.y && gy < m.y + m.height)
}

/// Convert surface-local logical pixels to surface-local device pixels.
pub fn surface_to_physical(m: &MonitorLayout, sx: f64, sy: f64) -> (f64, f64) {
    (sx * m.scale, sy * m.scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_sides_overlap_and_repeats_do_not_emit() {
        for (left, right, expected) in [
            (
                TrackedKey::LeftShift,
                TrackedKey::RightShift,
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            ),
            (
                TrackedKey::LeftCtrl,
                TrackedKey::RightCtrl,
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                },
            ),
            (
                TrackedKey::LeftAlt,
                TrackedKey::RightAlt,
                Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
            ),
        ] {
            let mut tracker = ModifierTracker::new();
            assert_eq!(tracker.apply(left, true), Some(expected));
            assert_eq!(tracker.apply(left, true), None);
            assert_eq!(tracker.apply(right, true), None);
            assert_eq!(tracker.apply(left, false), None);
            assert_eq!(tracker.state(), expected);
            assert_eq!(tracker.apply(right, false), Some(Modifiers::default()));
            assert_eq!(tracker.apply(right, false), None);
        }
    }

    #[test]
    fn modifier_reset_clears_all_pressed_sides() {
        let mut tracker = ModifierTracker::new();
        tracker.apply(TrackedKey::LeftShift, true);
        tracker.apply(TrackedKey::RightShift, true);
        tracker.apply(TrackedKey::RightCtrl, true);
        tracker.apply(TrackedKey::LeftAlt, true);
        assert_eq!(
            tracker.state(),
            Modifiers {
                shift: true,
                control: true,
                alt: true,
            }
        );
        assert_eq!(tracker.reset(), Some(Modifiers::default()));
        assert_eq!(tracker.state(), Modifiers::default());
        assert_eq!(tracker.reset(), None);
    }

    #[test]
    fn drag_ignores_unpressed_motion_and_emits_one_start_and_release_per_press() {
        let mut gesture = DragGesture::new(10);
        assert_eq!(gesture.motion(100, 100), None);
        assert_eq!(gesture.button(true), None);
        assert_eq!(gesture.motion(9, 0), None);
        assert_eq!(gesture.button(false), None);

        assert_eq!(gesture.button(true), None);
        assert_eq!(gesture.motion(9, 0), None);
        assert_eq!(gesture.motion(1, 0), Some(GestureEvent::DragStart));
        assert_eq!(gesture.motion(1, 0), None);
        assert_eq!(gesture.button(false), Some(GestureEvent::Release));
        assert_eq!(gesture.button(false), None);
        assert_eq!(gesture.motion(100, 100), None);
    }

    #[test]
    fn drag_measures_net_displacement_including_negative_diagonal_motion() {
        let mut gesture = DragGesture::new(10);
        gesture.button(true);
        assert_eq!(gesture.motion(6, 0), None);
        assert_eq!(gesture.motion(-12, -7), None);
        assert_eq!(gesture.motion(0, -1), Some(GestureEvent::DragStart));
        assert_eq!(gesture.button(false), Some(GestureEvent::Release));

        gesture.set_threshold(1);
        gesture.button(true);
        assert_eq!(gesture.motion(-1, 0), Some(GestureEvent::DragStart));
    }

    #[test]
    fn drag_accepts_extreme_deltas_without_wrapping() {
        let mut gesture = DragGesture::new(u32::MAX);
        gesture.button(true);
        assert_eq!(gesture.motion(i32::MIN, i32::MIN), None);
        assert_eq!(
            gesture.motion(i32::MIN, i32::MIN),
            Some(GestureEvent::DragStart)
        );
    }

    #[test]
    fn helper_lines_round_trip_with_or_without_terminator() {
        for (event, body) in [
            (
                HelperEvent::Hello {
                    version: PROTOCOL_VERSION,
                },
                "HELLO 1",
            ),
            (
                HelperEvent::Capabilities {
                    keyboard: true,
                    pointer: false,
                },
                "CAPS k=1 p=0",
            ),
            (
                HelperEvent::Modifiers(Modifiers {
                    shift: true,
                    control: false,
                    alt: true,
                }),
                "MODS s=1 c=0 a=1",
            ),
            (HelperEvent::DragStart, "DRAG"),
            (HelperEvent::Release, "RELEASE"),
        ] {
            let encoded = encode_helper_event(&event);
            assert_eq!(encoded, format!("{body}\n"));
            assert_eq!(parse_helper_event(&encoded), Ok(event.clone()));
            assert_eq!(parse_helper_event(body), Ok(event.clone()));
            assert_eq!(parse_helper_event(&format!("{body}\r\n")), Ok(event));
        }
    }

    #[test]
    fn config_round_trips_and_clamps_thresholds() {
        let config = |drag_threshold_px| AppCommand::Config { drag_threshold_px };
        assert_eq!(encode_app_command(&config(16)), "CONFIG threshold=16\n");
        assert_eq!(parse_app_command("CONFIG threshold=16\r\n"), Ok(config(16)));
        for (requested, bounded) in [(0, 1), (1, 1), (256, 256), (u32::MAX, 256)] {
            assert_eq!(
                parse_app_command(&format!("CONFIG threshold={requested}")),
                Ok(config(bounded))
            );
            assert_eq!(
                parse_app_command(&encode_app_command(&config(requested))),
                Ok(config(bounded))
            );
        }
    }

    #[test]
    fn protocol_rejects_oversized_unknown_or_malformed_messages() {
        let overlong = "x".repeat(MAX_LINE_LEN + 1);
        assert_eq!(
            parse_helper_event(&overlong),
            Err(ProtocolError::LineTooLong)
        );
        assert_eq!(
            parse_app_command(&overlong),
            Err(ProtocolError::LineTooLong)
        );
        for line in ["", "KEY a", "CONFIG threshold=16", "DRAG\nRELEASE"] {
            assert_eq!(parse_helper_event(line), Err(ProtocolError::UnknownMessage));
        }
        for line in [
            "HELLO",
            "HELLO +1",
            "HELLO 4294967296",
            "CAPS k=2 p=0",
            "CAPS p=0 k=1",
            "MODS s=1 c=1",
            "MODS s=0 c=0 a=0 extra",
            "RELEASE ",
        ] {
            assert_eq!(parse_helper_event(line), Err(ProtocolError::InvalidFields));
        }
        assert_eq!(
            parse_app_command("DRAG"),
            Err(ProtocolError::UnknownMessage)
        );
        for line in [
            "CONFIG",
            "CONFIG threshold=",
            "CONFIG threshold=-1",
            "CONFIG threshold=16 threshold=17",
            "CONFIG threshold=16\n\n",
        ] {
            assert_eq!(parse_app_command(line), Err(ProtocolError::InvalidFields));
        }
    }

    #[test]
    fn watchdog_expires_at_idle_deadline_and_disarming_clears_it() {
        let now = Instant::now();
        let mut watchdog = OverlayWatchdog::new();
        watchdog.touch(now);
        assert!(!watchdog.is_armed());
        assert_eq!(watchdog.next_deadline(), None);

        watchdog.arm(now);
        assert!(watchdog.is_armed());
        let deadline = now + Duration::from_secs(5);
        assert_eq!(watchdog.next_deadline(), Some(deadline));
        assert!(!watchdog.expired(deadline - Duration::from_millis(1)));
        assert!(watchdog.expired(deadline));
        watchdog.disarm();
        assert!(!watchdog.is_armed());
        assert_eq!(watchdog.next_deadline(), None);
        assert!(!watchdog.expired(deadline));
    }

    #[test]
    fn watchdog_activity_extends_idle_but_not_max_lifetime() {
        let now = Instant::now();
        let mut watchdog = OverlayWatchdog::new();
        watchdog.arm(now);
        watchdog.touch(now + Duration::from_secs(4));
        assert!(!watchdog.expired(now + Duration::from_secs(5)));
        assert_eq!(watchdog.next_deadline(), Some(now + Duration::from_secs(9)));
        watchdog.touch(now + Duration::from_secs(8));
        watchdog.touch(now + Duration::from_secs(12));
        let deadline = now + Duration::from_secs(15);
        assert_eq!(watchdog.next_deadline(), Some(deadline));
        assert!(!watchdog.expired(deadline - Duration::from_millis(1)));
        assert!(watchdog.expired(deadline));
    }

    #[test]
    fn monitor_geometry_keeps_layout_logical_and_scales_surface_pixels() {
        let monitors = [
            MonitorLayout {
                x: -1200.0,
                y: -40.0,
                width: 1200.0,
                height: 840.0,
                scale: 1.25,
            },
            MonitorLayout {
                x: 0.0,
                y: 0.0,
                width: 960.0,
                height: 540.0,
                scale: 2.0,
            },
        ];
        for (monitor, global, physical) in [
            (&monitors[0], (-1180.0, -28.0), (25.0, 15.0)),
            (&monitors[1], (20.0, 12.0), (40.0, 24.0)),
        ] {
            assert_eq!(surface_to_layout(monitor, 20.0, 12.0), global);
            assert_eq!(layout_to_surface(monitor, global.0, global.1), (20.0, 12.0));
            assert_eq!(surface_to_physical(monitor, 20.0, 12.0), physical);
        }
        assert_eq!(monitor_index_at(&monitors, -1200.0, -40.0), Some(0));
        assert_eq!(monitor_index_at(&monitors, -0.25, 0.0), Some(0));
        assert_eq!(monitor_index_at(&monitors, 0.0, 0.0), Some(1));
        assert_eq!(monitor_index_at(&monitors, 0.0, -0.25), None);
        assert_eq!(monitor_index_at(&monitors, -1200.0, 800.0), None);
        assert_eq!(monitor_index_at(&monitors, 0.0, 540.0), None);
        assert_eq!(monitor_index_at(&monitors, 960.0, 0.0), None);
    }
}
