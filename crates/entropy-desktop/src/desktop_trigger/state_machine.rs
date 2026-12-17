use std::path::PathBuf;
use std::time::Duration;

use entropy_core::capabilities::WheelCategory;

/// Root-window coordinate (e.g., pointer position).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Snapshot of modifier keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModifierSnapshot {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl ModifierSnapshot {
    #[cfg(any(unix, test))]
    pub const NONE: Self = Self {
        shift: false,
        ctrl: false,
        alt: false,
    };

    /// Count of active modifier keys.
    pub const fn count(&self) -> u32 {
        let mut count = 0;
        if self.shift {
            count += 1;
        }
        if self.ctrl {
            count += 1;
        }
        if self.alt {
            count += 1;
        }
        count
    }

    /// Returns true if exactly one modifier is pressed.
    #[cfg(all(test, unix))]
    pub const fn is_single(&self) -> bool {
        self.count() == 1
    }

    /// Maps the modifier to its default WheelCategory if exactly one is active.
    /// Shift -> Conversion, Ctrl -> ProcessingTools, Alt -> FileActions.
    #[cfg(all(test, unix))]
    pub const fn single_category(&self) -> Option<WheelCategory> {
        self.resolve_category(&ModifierBindings::DEFAULT)
    }

    /// Resolves category using configured modifier bindings.
    /// Fails closed (returns None) if bindings contain duplicates or if modifiers are not single.
    pub const fn resolve_category(&self, bindings: &ModifierBindings) -> Option<WheelCategory> {
        if !bindings.is_valid() {
            return None;
        }
        match (self.shift, self.ctrl, self.alt) {
            (true, false, false) => bindings.shift,
            (false, true, false) => bindings.ctrl,
            (false, false, true) => bindings.alt,
            _ => None,
        }
    }
}

/// Configurable modifier key bindings mapping Shift/Ctrl/Alt to WheelCategory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModifierBindings {
    pub shift: Option<WheelCategory>,
    pub ctrl: Option<WheelCategory>,
    pub alt: Option<WheelCategory>,
}

impl ModifierBindings {
    pub const DEFAULT: Self = Self {
        shift: Some(WheelCategory::Conversion),
        ctrl: Some(WheelCategory::ProcessingTools),
        alt: Some(WheelCategory::FileActions),
    };

    /// Creates new modifier bindings.
    pub const fn new(
        shift: Option<WheelCategory>,
        ctrl: Option<WheelCategory>,
        alt: Option<WheelCategory>,
    ) -> Self {
        Self { shift, ctrl, alt }
    }

    /// Returns true if bindings are valid (no duplicate non-None categories).
    pub const fn is_valid(&self) -> bool {
        if let Some(s) = self.shift {
            if let Some(c) = self.ctrl {
                if s as u8 == c as u8 {
                    return false;
                }
            }
            if let Some(a) = self.alt {
                if s as u8 == a as u8 {
                    return false;
                }
            }
        }
        if let Some(c) = self.ctrl {
            if let Some(a) = self.alt {
                if c as u8 == a as u8 {
                    return false;
                }
            }
        }
        true
    }
}

impl Default for ModifierBindings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Snapshot of pointer buttons and cancellation keys (C, Tab, Escape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ButtonCancelSnapshot {
    /// Any pointer/mouse button is pressed.
    pub any_pointer_button: bool,
    /// 'C' key is pressed.
    pub key_c: bool,
    /// 'Tab' key is pressed.
    pub key_tab: bool,
    /// 'Escape' key is pressed.
    pub key_escape: bool,
}

impl ButtonCancelSnapshot {
    #[cfg(test)]
    pub const CLEAN: Self = Self {
        any_pointer_button: false,
        key_c: false,
        key_tab: false,
        key_escape: false,
    };

    /// Returns true if any mouse button or cancel key (C, Tab, Escape) is down.
    pub const fn has_cancel_or_button(&self) -> bool {
        self.any_pointer_button || self.key_c || self.key_tab || self.key_escape
    }
}

/// Configuration policy determining which categories are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryPolicy {
    pub conversion_enabled: bool,
    pub processing_tools_enabled: bool,
    pub file_actions_enabled: bool,
}

impl Default for CategoryPolicy {
    fn default() -> Self {
        Self {
            conversion_enabled: true,
            processing_tools_enabled: true,
            file_actions_enabled: true,
        }
    }
}

impl CategoryPolicy {
    pub const fn is_enabled(&self, category: WheelCategory) -> bool {
        match category {
            WheelCategory::Conversion => self.conversion_enabled,
            WheelCategory::ProcessingTools => self.processing_tools_enabled,
            WheelCategory::FileActions => self.file_actions_enabled,
        }
    }
}

/// Reason for cancelling an Armed or Shown state without execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelReason {
    ReleasedBeforeThreshold,
    ButtonPressed,
    CancelKeyPressed,
    ActiveWindowLost,
    ModifierChanged,
    EmptyOrStaleResolution,
}

/// Outgoing command produced by state machine transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerCommand {
    /// Request asynchronous path resolution for the active file manager view.
    /// Carries a generation counter and the pointer position at resolution request.
    RequestResolution { generation: u64, pointer: Point },
    /// Show the radial wheel at the specified root anchor position.
    Show {
        category: WheelCategory,
        anchor: Point,
        paths: Vec<PathBuf>,
    },
    /// Update category while wheel is Shown.
    ChangeCategory { category: WheelCategory },
    /// Dismiss the wheel (if shown) or cancel armed state.
    Dismiss { reason: CancelReason },
    /// Execute action for wedge/center on modifier release.
    Execute {
        category: WheelCategory,
        release_point: Point,
        paths: Vec<PathBuf>,
    },
}

/// Internal states of the trigger state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Idle,
    /// A modifier is still down after it was used for something else: a Ctrl/Shift-click
    /// selection, a modifier drag, a cancel key, a second modifier or an interrupted hold.
    /// No hold arms again until every modifier is released, so selecting files with
    /// Ctrl or Shift never pops the wheel.
    Suppressed,
    Armed {
        initial_pointer: Point,
        armed_category: WheelCategory,
        start_time: Duration,
        resolution_requested: bool,
        generation: u64,
    },
    Shown {
        anchor_pointer: Point,
        current_category: WheelCategory,
        paths: Vec<PathBuf>,
        generation: u64,
    },
}

/// Input snapshot sampled at each poll tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollInput {
    pub is_file_manager_active: bool,
    pub pointer: Point,
    pub modifiers: ModifierSnapshot,
    pub buttons_and_keys: ButtonCancelSnapshot,
}

/// Configuration parameters for the trigger state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateMachineConfig {
    /// Hold threshold required to request resolution / arm trigger (default 350ms).
    pub hold_threshold: Duration,
    /// Configurable modifier bindings.
    pub modifier_bindings: ModifierBindings,
}

impl Default for StateMachineConfig {
    fn default() -> Self {
        Self {
            hold_threshold: Duration::from_millis(350),
            modifier_bindings: ModifierBindings::DEFAULT,
        }
    }
}
///
/// Designed for a ~16 ms poll loop. Operates without UI-toolkit or X11 dependencies or system clock calls;
/// all time is injected via `Duration` elapsed/now parameters.
#[derive(Debug)]
pub struct HoldStateMachine {
    state: State,
    config: StateMachineConfig,
    policy: CategoryPolicy,
    generation_counter: u64,
}

impl HoldStateMachine {
    pub fn new(config: StateMachineConfig, policy: CategoryPolicy) -> Self {
        Self {
            state: State::Idle,
            config,
            policy,
            generation_counter: 0,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    #[cfg(test)]
    pub fn set_policy(&mut self, policy: CategoryPolicy) {
        self.policy = policy;
    }

    /// Reset state machine back to Idle without emitting commands.
    pub fn reset_to_idle(&mut self) {
        self.state = State::Idle;
    }

    /// Poll tick event. Inspects input at current monotonic time `now`.
    /// Returns an optional command to execute.
    pub fn poll(&mut self, input: PollInput, now: Duration) -> Option<TriggerCommand> {
        match &self.state {
            State::Idle => {
                // A modifier combined with a pointer button, cancel key or second modifier is
                // a selection or a shortcut, not a hold: ignore it until all modifiers are up.
                if input.modifiers.count() > 0
                    && (input.buttons_and_keys.has_cancel_or_button()
                        || input.modifiers.count() > 1)
                {
                    self.state = State::Suppressed;
                    return None;
                }

                // Rule: Arm only when active file manager, exactly one mapped+enabled bare modifier,
                // no button/cancel key.
                if !input.is_file_manager_active {
                    return None;
                }

                if input.buttons_and_keys.has_cancel_or_button() {
                    return None;
                }
                if let Some(category) = input
                    .modifiers
                    .resolve_category(&self.config.modifier_bindings)
                {
                    if self.policy.is_enabled(category) {
                        self.generation_counter = self.generation_counter.wrapping_add(1);
                        self.state = State::Armed {
                            initial_pointer: input.pointer,
                            armed_category: category,
                            start_time: now,
                            resolution_requested: false,
                            generation: self.generation_counter,
                        };
                    }
                }
                None
            }
            State::Suppressed => {
                if input.modifiers.count() == 0 {
                    self.state = State::Idle;
                }
                None
            }
            State::Armed {
                initial_pointer,
                armed_category,
                start_time,
                resolution_requested,
                generation,
            } => {
                let armed_category = *armed_category;
                let armed_generation = *generation;
                let resolution_already_requested = *resolution_requested;
                let initial_pt = *initial_pointer;
                let elapsed = now.saturating_sub(*start_time);

                // Any mouse button or cancel key cancels.
                if input.buttons_and_keys.has_cancel_or_button() {
                    let reason = if input.buttons_and_keys.any_pointer_button {
                        CancelReason::ButtonPressed
                    } else {
                        CancelReason::CancelKeyPressed
                    };
                    return self.interrupt(reason);
                }

                // Active-window loss cancels.
                if !input.is_file_manager_active {
                    return self.interrupt(CancelReason::ActiveWindowLost);
                }

                // Modifier check.
                if input.modifiers.count() > 1 {
                    return self.interrupt(CancelReason::ModifierChanged);
                }
                match input
                    .modifiers
                    .resolve_category(&self.config.modifier_bindings)
                {
                    None => {
                        // Released before or during armed state.
                        self.state = State::Idle;
                        return Some(TriggerCommand::Dismiss {
                            reason: CancelReason::ReleasedBeforeThreshold,
                        });
                    }
                    Some(cat) => {
                        if cat != armed_category || !self.policy.is_enabled(cat) {
                            return self.interrupt(CancelReason::ModifierChanged);
                        }
                    }
                }

                // Threshold reached: emit exactly one resolver request while remaining Armed.
                if !resolution_already_requested && elapsed >= self.config.hold_threshold {
                    self.state = State::Armed {
                        initial_pointer: initial_pt,
                        armed_category,
                        start_time: *start_time,
                        resolution_requested: true,
                        generation: armed_generation,
                    };

                    return Some(TriggerCommand::RequestResolution {
                        generation: armed_generation,
                        pointer: input.pointer,
                    });
                }

                None
            }

            State::Shown {
                current_category, ..
            } => {
                let current_cat = *current_category;

                // Any mouse button or cancel key cancels.
                if input.buttons_and_keys.has_cancel_or_button() {
                    let reason = if input.buttons_and_keys.any_pointer_button {
                        CancelReason::ButtonPressed
                    } else {
                        CancelReason::CancelKeyPressed
                    };
                    return self.interrupt(reason);
                }

                // Active window loss cancels.
                if !input.is_file_manager_active {
                    return self.interrupt(CancelReason::ActiveWindowLost);
                }

                // Check modifier state: multiple modifiers cancels while zero modifiers executes.
                if input.modifiers.count() > 1 {
                    return self.interrupt(CancelReason::ModifierChanged);
                }

                if input.modifiers.count() == 0 {
                    // Modifier released! Execute at current root point.
                    // Take paths from state without cloning/allocation.
                    let paths = match std::mem::replace(&mut self.state, State::Idle) {
                        State::Shown { paths, .. } => paths,
                        _ => unreachable!(),
                    };
                    return Some(TriggerCommand::Execute {
                        category: current_cat,
                        release_point: input.pointer,
                        paths,
                    });
                }

                match input
                    .modifiers
                    .resolve_category(&self.config.modifier_bindings)
                {
                    None => self.interrupt(CancelReason::ModifierChanged),
                    Some(new_cat) => {
                        if !self.policy.is_enabled(new_cat) {
                            // Switched to a disabled category: dismiss.
                            self.interrupt(CancelReason::ModifierChanged)
                        } else if new_cat != current_cat {
                            // Shown modifier switch changes enabled category without cloning paths.
                            if let State::Shown {
                                current_category: cat_ref,
                                ..
                            } = &mut self.state
                            {
                                *cat_ref = new_cat;
                            }
                            Some(TriggerCommand::ChangeCategory { category: new_cat })
                        } else {
                            None
                        }
                    }
                }
            }
        }
    }

    /// Cancel an Armed or Shown hold that was interrupted while a modifier may still be down.
    fn interrupt(&mut self, reason: CancelReason) -> Option<TriggerCommand> {
        self.state = State::Suppressed;
        Some(TriggerCommand::Dismiss { reason })
    }

    /// Callback when asynchronous resolution resolves.
    ///
    /// Must be generation-safe. If generation matches and state is Armed:
    /// - If paths are empty, dismisses and waits for the modifier to be released.
    /// - If paths are non-empty, transitions to Shown and emits Show command.
    /// Stale resolutions (mismatched generation) are discarded with no state change.
    pub fn handle_resolution(
        &mut self,
        generation: u64,
        paths: Vec<PathBuf>,
    ) -> Option<TriggerCommand> {
        match &self.state {
            State::Armed {
                initial_pointer,
                armed_category,
                generation: armed_gen,
                ..
            } => {
                if *armed_gen != generation {
                    // Stale resolution; ignore.
                    return None;
                }

                let armed_cat = *armed_category;
                let anchor = *initial_pointer;

                if paths.is_empty() {
                    // Nothing resolvable under this hold: dismiss and wait for release
                    // instead of re-arming and querying the file manager again.
                    self.interrupt(CancelReason::EmptyOrStaleResolution)
                } else {
                    // Successful current resolution enters Shown and emits Show.
                    self.state = State::Shown {
                        anchor_pointer: anchor,
                        current_category: armed_cat,
                        paths: paths.clone(),
                        generation,
                    };
                    Some(TriggerCommand::Show {
                        category: armed_cat,
                        anchor,
                        paths,
                    })
                }
            }
            State::Idle | State::Suppressed | State::Shown { .. } => {
                // Resolution returned while not in Armed state for this generation.
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> PollInput {
        PollInput {
            is_file_manager_active: true,
            pointer: Point::new(100, 200),
            modifiers: ModifierSnapshot::NONE,
            buttons_and_keys: ButtonCancelSnapshot::CLEAN,
        }
    }

    #[test]
    fn test_arm_only_with_file_manager_active() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.is_file_manager_active = false;
        input.modifiers.shift = true;

        assert_eq!(sm.poll(input, Duration::from_millis(0)), None);
        assert_eq!(*sm.state(), State::Idle);

        input.is_file_manager_active = true;
        assert_eq!(sm.poll(input, Duration::from_millis(10)), None);
        assert!(matches!(sm.state(), State::Armed { .. }));
    }

    #[test]
    fn test_arm_only_with_single_mapped_enabled_modifier() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        // Multiple modifiers down
        input.modifiers.shift = true;
        input.modifiers.ctrl = true;
        assert_eq!(sm.poll(input, Duration::from_millis(0)), None);
        assert_eq!(*sm.state(), State::Suppressed);
        assert_eq!(sm.poll(base_input(), Duration::from_millis(5)), None);
        assert_eq!(*sm.state(), State::Idle);

        // Disabled category
        let policy = CategoryPolicy {
            conversion_enabled: false,
            processing_tools_enabled: true,
            file_actions_enabled: true,
        };
        sm.set_policy(policy);
        input.modifiers.ctrl = false; // Only Shift (Conversion)
        assert_eq!(sm.poll(input, Duration::from_millis(10)), None);
        assert_eq!(*sm.state(), State::Idle);

        // Enabled category (Ctrl -> ProcessingTools)
        input.modifiers.shift = false;
        input.modifiers.ctrl = true;
        assert_eq!(sm.poll(input, Duration::from_millis(20)), None);
        if let State::Armed { armed_category, .. } = sm.state() {
            assert_eq!(*armed_category, WheelCategory::ProcessingTools);
        } else {
            panic!("Expected state to be Armed");
        }
    }

    #[test]
    fn test_arm_blocked_by_buttons_or_cancel_keys() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.modifiers.shift = true;
        for press in [
            |keys: &mut ButtonCancelSnapshot| keys.any_pointer_button = true,
            |keys: &mut ButtonCancelSnapshot| keys.key_c = true,
            |keys: &mut ButtonCancelSnapshot| keys.key_tab = true,
            |keys: &mut ButtonCancelSnapshot| keys.key_escape = true,
        ] {
            input.buttons_and_keys = ButtonCancelSnapshot::CLEAN;
            press(&mut input.buttons_and_keys);
            assert_eq!(sm.poll(input, Duration::from_millis(0)), None);
            assert_eq!(*sm.state(), State::Suppressed);
            assert_eq!(sm.poll(base_input(), Duration::from_millis(0)), None);
            assert_eq!(*sm.state(), State::Idle);
        }
    }

    #[test]
    fn test_modifier_click_selection_never_opens_the_wheel() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        // Ctrl down, then click files one after another while Ctrl stays held, pausing
        // longer than the hold threshold between clicks.
        let mut input = base_input();
        input.modifiers.ctrl = true;
        sm.poll(input, Duration::from_millis(0));
        input.buttons_and_keys.any_pointer_button = true;
        assert_eq!(
            sm.poll(input, Duration::from_millis(100)),
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::ButtonPressed
            })
        );
        for step in 1..20u64 {
            input.buttons_and_keys.any_pointer_button = step % 4 == 0;
            assert_eq!(
                sm.poll(input, Duration::from_millis(100 + step * 100)),
                None
            );
            assert_eq!(*sm.state(), State::Suppressed);
        }

        // Ctrl+Shift range selection, then Shift released while Ctrl stays down.
        input.buttons_and_keys = ButtonCancelSnapshot::CLEAN;
        input.modifiers.shift = true;
        sm.poll(input, Duration::from_millis(3_000));
        input.modifiers.shift = false;
        assert_eq!(sm.poll(input, Duration::from_millis(4_000)), None);
        assert_eq!(*sm.state(), State::Suppressed);

        // Releasing every modifier, then a fresh deliberate hold, works again.
        assert_eq!(sm.poll(base_input(), Duration::from_millis(4_100)), None);
        sm.poll(input, Duration::from_millis(4_200));
        assert!(matches!(
            sm.poll(input, Duration::from_millis(4_600)),
            Some(TriggerCommand::RequestResolution { .. })
        ));
    }

    #[test]
    fn test_modifier_drag_does_not_open_the_wheel_after_drop() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        // Drag started with the button, Ctrl pressed mid-drag to copy, button released (drop).
        let mut input = base_input();
        input.buttons_and_keys.any_pointer_button = true;
        sm.poll(input, Duration::from_millis(0));
        input.modifiers.ctrl = true;
        sm.poll(input, Duration::from_millis(100));
        input.buttons_and_keys.any_pointer_button = false;
        assert_eq!(sm.poll(input, Duration::from_millis(200)), None);
        assert_eq!(sm.poll(input, Duration::from_millis(1_000)), None);
        assert_eq!(*sm.state(), State::Suppressed);
    }
    #[test]
    fn test_release_before_threshold_cancels() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.modifiers.shift = true;
        sm.poll(input, Duration::from_millis(100));
        assert!(matches!(sm.state(), State::Armed { .. }));

        // Release modifier before 350ms threshold (at 200ms)
        input.modifiers.shift = false;
        let cmd = sm.poll(input, Duration::from_millis(200));
        assert_eq!(
            cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::ReleasedBeforeThreshold
            })
        );
        assert_eq!(*sm.state(), State::Idle);
    }

    #[test]
    fn test_cancels_during_armed_on_button_or_keys_or_window_loss() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        // Cancel on mouse button
        let mut input = base_input();
        input.modifiers.shift = true;
        sm.poll(input, Duration::from_millis(0));
        input.buttons_and_keys.any_pointer_button = true;
        let cmd = sm.poll(input, Duration::from_millis(50));
        assert_eq!(
            cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::ButtonPressed
            })
        );
        assert_eq!(*sm.state(), State::Suppressed);

        // Cancel on key_escape
        input.buttons_and_keys.any_pointer_button = false;
        sm.poll(base_input(), Duration::from_millis(90));
        sm.poll(input, Duration::from_millis(100));
        input.buttons_and_keys.key_escape = true;
        let cmd = sm.poll(input, Duration::from_millis(150));
        assert_eq!(
            cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::CancelKeyPressed
            })
        );

        // Cancel on active window lost
        input.buttons_and_keys.key_escape = false;
        sm.poll(base_input(), Duration::from_millis(190));
        sm.poll(input, Duration::from_millis(200));
        input.is_file_manager_active = false;
        let cmd = sm.poll(input, Duration::from_millis(250));
        assert_eq!(
            cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::ActiveWindowLost
            })
        );

        // Cancel on extra/switching modifier during Armed
        input.is_file_manager_active = true;
        sm.poll(base_input(), Duration::from_millis(290));
        sm.poll(input, Duration::from_millis(300));
        input.modifiers.ctrl = true; // Added Ctrl
        let cmd = sm.poll(input, Duration::from_millis(350));
        assert_eq!(
            cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::ModifierChanged
            })
        );
    }

    #[test]
    fn test_threshold_emits_exactly_one_resolver_request() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.modifiers.shift = true;
        input.pointer = Point::new(150, 250);

        sm.poll(input, Duration::from_millis(1000));
        assert_eq!(
            sm.poll(input, Duration::from_millis(1200)),
            None // Still within hold threshold (200ms < 350ms)
        );

        // Cross default threshold at 1350ms
        let cmd1 = sm.poll(input, Duration::from_millis(1350));
        let generation_id = match cmd1 {
            Some(TriggerCommand::RequestResolution {
                generation,
                pointer,
            }) => {
                assert_eq!(pointer, Point::new(150, 250));
                generation
            }
            other => panic!("Expected RequestResolution, got {:?}", other),
        };

        // Subsequent poll calls while still armed should NOT emit another RequestResolution
        let cmd2 = sm.poll(input, Duration::from_millis(1370));
        assert_eq!(cmd2, None);
        let cmd3 = sm.poll(input, Duration::from_millis(1400));
        assert_eq!(cmd3, None);

        // State remains Armed
        assert!(matches!(sm.state(), State::Armed { .. }));
        if let State::Armed { generation, .. } = sm.state() {
            assert_eq!(*generation, generation_id);
        }
    }

    #[test]
    fn test_stale_or_empty_resolution() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.modifiers.shift = true;
        sm.poll(input, Duration::from_millis(0));
        let cmd = sm.poll(input, Duration::from_millis(350));
        let generation_id = match cmd {
            Some(TriggerCommand::RequestResolution { generation, .. }) => generation,
            _ => panic!("Expected resolution request"),
        };

        // Stale generation
        let stale_cmd =
            sm.handle_resolution(generation_id - 1, vec![PathBuf::from("/tmp/test.txt")]);
        assert_eq!(stale_cmd, None);
        assert!(matches!(sm.state(), State::Armed { .. }));

        // Empty paths resolution with valid generation -> return to Idle without Show
        let empty_cmd = sm.handle_resolution(generation_id, vec![]);
        assert_eq!(
            empty_cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::EmptyOrStaleResolution
            })
        );
        assert_eq!(*sm.state(), State::Suppressed);
    }

    #[test]
    fn test_successful_resolution_and_shown_lifecycle() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.modifiers.shift = true;
        input.pointer = Point::new(111, 222);
        sm.poll(input, Duration::from_millis(0));
        let cmd = sm.poll(input, Duration::from_millis(350));
        let generation_id = match cmd {
            Some(TriggerCommand::RequestResolution { generation, .. }) => generation,
            _ => panic!("Expected resolution request"),
        };

        // Successful resolution
        let files = vec![PathBuf::from("/home/user/doc.pdf")];
        let show_cmd = sm.handle_resolution(generation_id, files.clone());
        assert_eq!(
            show_cmd,
            Some(TriggerCommand::Show {
                category: WheelCategory::Conversion,
                anchor: Point::new(111, 222),
                paths: files.clone(),
            })
        );
        assert!(matches!(sm.state(), State::Shown { .. }));

        // Unchanged poll while Shown: returns None without allocating/cloning paths
        let steady_cmd = sm.poll(input, Duration::from_millis(360));
        assert_eq!(steady_cmd, None);
        assert!(matches!(sm.state(), State::Shown { .. }));

        // Switching modifier while Shown changes enabled category
        input.modifiers.shift = false;
        input.modifiers.ctrl = true;
        let change_cmd = sm.poll(input, Duration::from_millis(370));
        assert_eq!(
            change_cmd,
            Some(TriggerCommand::ChangeCategory {
                category: WheelCategory::ProcessingTools
            })
        );

        // Release modifier executes action at current root pointer
        input.pointer = Point::new(333, 444);
        input.modifiers.ctrl = false;
        let exec_cmd = sm.poll(input, Duration::from_millis(400));
        assert_eq!(
            exec_cmd,
            Some(TriggerCommand::Execute {
                category: WheelCategory::ProcessingTools,
                release_point: Point::new(333, 444),
                paths: files,
            })
        );
        assert_eq!(*sm.state(), State::Idle);

        // Release may have opened More. Focus loss and the next click or
        // Escape belong to that page, not to the completed hold.
        input.is_file_manager_active = false;
        input.buttons_and_keys.any_pointer_button = true;
        assert_eq!(sm.poll(input, Duration::from_millis(420)), None);
        input.buttons_and_keys.any_pointer_button = false;
        input.buttons_and_keys.key_escape = true;
        assert_eq!(sm.poll(input, Duration::from_millis(440)), None);
    }

    #[test]
    fn test_shown_cancellation_by_button_or_escape() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());

        let mut input = base_input();
        input.modifiers.alt = true;
        sm.poll(input, Duration::from_millis(0));
        let cmd = sm.poll(input, Duration::from_millis(350));
        let generation_id = match cmd {
            Some(TriggerCommand::RequestResolution { generation, .. }) => generation,
            _ => panic!("Expected resolution request"),
        };
        sm.handle_resolution(generation_id, vec![PathBuf::from("/file.txt")]);
        assert!(matches!(sm.state(), State::Shown { .. }));

        // Escape cancels
        input.buttons_and_keys.key_escape = true;
        let dismiss_cmd = sm.poll(input, Duration::from_millis(380));
        assert_eq!(
            dismiss_cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::CancelKeyPressed
            })
        );
        assert_eq!(*sm.state(), State::Suppressed);
    }

    #[test]
    fn test_configurable_modifier_bindings_and_duplicate_fail_closed() {
        let config = StateMachineConfig {
            modifier_bindings: ModifierBindings::new(
                Some(WheelCategory::ProcessingTools),
                Some(WheelCategory::Conversion),
                None,
            ),
            ..Default::default()
        };
        assert!(config.modifier_bindings.is_valid());

        let mut sm = HoldStateMachine::new(config, CategoryPolicy::default());
        let mut input = base_input();
        input.modifiers.shift = true;
        sm.poll(input, Duration::from_millis(0));
        if let State::Armed { armed_category, .. } = sm.state() {
            assert_eq!(*armed_category, WheelCategory::ProcessingTools);
        } else {
            panic!("Expected state to be Armed with ProcessingTools");
        }

        // Duplicate binding fails closed
        let dup_bindings = ModifierBindings::new(
            Some(WheelCategory::Conversion),
            Some(WheelCategory::Conversion),
            Some(WheelCategory::FileActions),
        );
        assert!(!dup_bindings.is_valid());

        let dup_config = StateMachineConfig {
            modifier_bindings: dup_bindings,
            ..Default::default()
        };
        let mut dup_sm = HoldStateMachine::new(dup_config, CategoryPolicy::default());
        dup_sm.poll(input, Duration::from_millis(0));
        assert_eq!(*dup_sm.state(), State::Idle);
    }

    #[test]
    fn test_multiple_modifiers_while_shown_cancels() {
        let mut sm =
            HoldStateMachine::new(StateMachineConfig::default(), CategoryPolicy::default());
        let mut input = base_input();
        input.modifiers.shift = true;
        sm.poll(input, Duration::from_millis(0));
        let cmd = sm.poll(input, Duration::from_millis(350));
        let generation_id = match cmd {
            Some(TriggerCommand::RequestResolution { generation, .. }) => generation,
            _ => panic!("Expected resolution request"),
        };
        sm.handle_resolution(generation_id, vec![PathBuf::from("/test.txt")]);
        assert!(matches!(sm.state(), State::Shown { .. }));

        // Pressing an extra modifier while Shown (multiple modifiers active) cancels trigger
        input.modifiers.ctrl = true;
        let cancel_cmd = sm.poll(input, Duration::from_millis(370));
        assert_eq!(
            cancel_cmd,
            Some(TriggerCommand::Dismiss {
                reason: CancelReason::ModifierChanged
            })
        );
        assert_eq!(*sm.state(), State::Suppressed);
    }
}
