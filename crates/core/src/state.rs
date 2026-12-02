//! Touchpad samples and stateful touchpad-to-spell-cast machine.

use crate::layout::{
    DEFAULT_CENTER_DEADZONE, DEFAULT_PRIMARY_PAD_MAX_SPELLS, PadSide, PadSplitOrder, TriggerMode,
    pad_spell_slice, resolve_zone,
};

/// Single touchpad contact sample in screen-space normalized coordinates.
///
/// - `x`: `-1.0` (left / West) to `+1.0` (right / East)
/// - `y`: `-1.0` (top / North) to `+1.0` (bottom / South)
/// - `pressure`: `0.0` (no force) to `~1.0+` (firm press)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PadSample {
    pub touched: bool,
    pub clicked: bool,
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

impl PadSample {
    /// Converts raw Triton HID signed 16-bit pad coordinates (Y-up on hardware)
    /// and unsigned 16-bit pressure into screen-space `[-1.0, 1.0]` coordinates (Y-down).
    pub fn from_triton_raw(
        touched: bool,
        clicked: bool,
        raw_x: i16,
        raw_y: i16,
        raw_pressure: u16,
    ) -> Self {
        let x = (raw_x as f32 / 32768.0).clamp(-1.0, 1.0);
        let y = (-(raw_y as f32) / 32768.0).clamp(-1.0, 1.0);
        let pressure = (raw_pressure as f32 / 32768.0).clamp(0.0, 2.0);
        Self {
            touched,
            clicked,
            x,
            y,
            pressure,
        }
    }

    pub fn radius(&self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

/// Complete Steam Controller touchpad state sampled in-process from HID.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TouchpadState {
    pub connected: bool,
    pub left_grip_touched: bool,
    pub right_grip_touched: bool,
    pub left: PadSample,
    pub right: PadSample,
}

#[derive(Debug, Clone, Copy)]
pub struct StateConfig {
    /// Maximum number of spells assigned to the primary pad (`1..=12`); extras overflow to secondary.
    pub primary_pad_max_spells: usize,
    /// Whether overflow spells beyond `primary_pad_max_spells` activate the secondary pad.
    pub secondary_pad_enabled: bool,
    pub split_order: PadSplitOrder,
    pub trigger_mode: TriggerMode,
    pub center_deadzone: f32,
    pub hysteresis_deg: f32,
    /// Optional pressure threshold (0.0 = disabled, use hardware click bit only).
    pub pressure_click_threshold: f32,
    /// Minimum number of game ticks to hold the injected cast input after triggering.
    pub min_cast_pulse_frames: u8,
    /// When true, hovering over a spell zone switches the game's equipped default spell.
    pub switch_spell_on_hover: bool,
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            primary_pad_max_spells: DEFAULT_PRIMARY_PAD_MAX_SPELLS,
            secondary_pad_enabled: true,
            split_order: PadSplitOrder::RightFirst,
            trigger_mode: TriggerMode::Click,
            center_deadzone: DEFAULT_CENTER_DEADZONE,
            hysteresis_deg: 6.0,
            pressure_click_threshold: 0.0,
            min_cast_pulse_frames: 4,
            switch_spell_on_hover: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PadRuntimeState {
    pub sample: PadSample,
    pub hovered_zone: Option<usize>,
    pub hovered_spell_index: Option<usize>,
    pub effective_clicked: bool,
    prev_touched: bool,
    prev_clicked: bool,
    prev_armed_spell: Option<usize>,
}

/// Active cast command emitted by [`CastStateMachine::step`] on each game frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CastIntent {
    pub source_pad: PadSide,
    pub spell_index: usize,
    pub is_new_press: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastAction {
    None,
    Inject(CastIntent),
}

#[derive(Debug, Default)]
pub struct CastStateMachine {
    pub left: PadRuntimeState,
    pub right: PadRuntimeState,
    active_cast: Option<ActiveCast>,
    pending_cast: Option<(PadSide, usize, bool)>,
    prev_hover_target: Option<usize>,
    hover_select_spell: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct ActiveCast {
    source_pad: PadSide,
    spell_index: usize,
    remaining_min_frames: u8,
    hold_while_clicked: bool,
    emitted_first_frame: bool,
}

impl CastStateMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_active_cast(&mut self) {
        self.active_cast = None;
        self.pending_cast = None;
    }

    /// Returns a compacted spell index to select as Elden Ring's active default spell on this
    /// frame when `switch_spell_on_hover` is enabled and the hovered spell just changed.
    pub fn hover_select_spell(&self) -> Option<usize> {
        self.hover_select_spell
    }

    pub fn step(
        &mut self,
        input: &TouchpadState,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        casting_enabled: bool,
    ) -> CastAction {
        self.hover_select_spell = None;

        if !input.connected {
            self.left = PadRuntimeState::default();
            self.right = PadRuntimeState::default();
            self.prev_hover_target = None;
            self.cancel_active_cast();
            return CastAction::None;
        }

        let right_trigger = Self::update_pad(
            &mut self.right,
            PadSide::Right,
            input.right,
            cfg,
            attuned_spell_count,
            casting_enabled,
        );
        let left_trigger = Self::update_pad(
            &mut self.left,
            PadSide::Left,
            input.left,
            cfg,
            attuned_spell_count,
            casting_enabled,
        );

        let (_, primary_count) = pad_spell_slice(
            cfg.split_order.primary_pad(),
            attuned_spell_count,
            cfg.primary_pad_max_spells,
            cfg.split_order,
            cfg.secondary_pad_enabled,
        );
        let (primary_pad, secondary_pad) = match cfg.split_order {
            PadSplitOrder::RightFirst => (&self.right, &self.left),
            PadSplitOrder::LeftFirst => (&self.left, &self.right),
        };
        let hover_candidate = if primary_count > 0 && primary_pad.sample.touched {
            primary_pad.hovered_spell_index
        } else {
            primary_pad
                .hovered_spell_index
                .or(secondary_pad.hovered_spell_index)
        };
        let prev_hover_target = self.prev_hover_target;
        self.prev_hover_target = hover_candidate;

        if !casting_enabled {
            self.cancel_active_cast();
            return CastAction::None;
        }

        let pending = self.pending_cast.take();
        let pad_trigger = match cfg.split_order {
            PadSplitOrder::RightFirst => right_trigger.or(left_trigger),
            PadSplitOrder::LeftFirst => left_trigger.or(right_trigger),
        };
        let new_trigger = pad_trigger.or(pending);

        if let Some((pad, spell_index, hold_while_clicked)) = new_trigger {
            if self.active_cast.is_some() {
                self.active_cast = None;
                self.pending_cast = Some((pad, spell_index, hold_while_clicked));
                return CastAction::None;
            }
            self.active_cast = Some(ActiveCast {
                source_pad: pad,
                spell_index,
                remaining_min_frames: cfg.min_cast_pulse_frames.max(1),
                hold_while_clicked,
                emitted_first_frame: false,
            });
        }

        let Some(mut active) = self.active_cast else {
            if cfg.switch_spell_on_hover && hover_candidate != prev_hover_target {
                self.hover_select_spell = hover_candidate;
            }
            return CastAction::None;
        };

        let pad_still_clicked = match active.source_pad {
            PadSide::Left => self.left.effective_clicked,
            PadSide::Right => self.right.effective_clicked,
        };

        if active.emitted_first_frame
            && active.remaining_min_frames == 0
            && !(active.hold_while_clicked && pad_still_clicked)
        {
            self.active_cast = None;
            if cfg.switch_spell_on_hover
                && self.pending_cast.is_none()
                && hover_candidate != prev_hover_target
            {
                self.hover_select_spell = hover_candidate;
            }
            return CastAction::None;
        }

        let is_new_press = !active.emitted_first_frame;
        active.emitted_first_frame = true;

        let intent = CastIntent {
            source_pad: active.source_pad,
            spell_index: active.spell_index,
            is_new_press,
        };

        active.remaining_min_frames = active.remaining_min_frames.saturating_sub(1);
        active.hold_while_clicked &= pad_still_clicked;
        self.active_cast = Some(active);

        CastAction::Inject(intent)
    }

    fn update_pad(
        state: &mut PadRuntimeState,
        side: PadSide,
        sample: PadSample,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        casting_enabled: bool,
    ) -> Option<(PadSide, usize, bool)> {
        let prev_zone = state.hovered_zone;
        let prev_armed_spell = state.prev_armed_spell;
        let prev_touched = state.prev_touched;
        let prev_clicked = state.prev_clicked;

        let effective_clicked = sample.touched
            && (sample.clicked
                || (cfg.pressure_click_threshold > 0.0
                    && sample.pressure >= cfg.pressure_click_threshold));

        let (start_spell, pad_spell_count) = pad_spell_slice(
            side,
            attuned_spell_count,
            cfg.primary_pad_max_spells,
            cfg.split_order,
            cfg.secondary_pad_enabled,
        );

        let hovered_zone = resolve_zone(
            pad_spell_count,
            sample,
            cfg.center_deadzone,
            cfg.hysteresis_deg,
            prev_zone,
        );

        let hovered_spell_index = hovered_zone
            .filter(|&z| z < pad_spell_count)
            .map(|z| start_spell + z);

        state.sample = sample;
        state.hovered_zone = hovered_zone;
        state.hovered_spell_index = hovered_spell_index;
        state.effective_clicked = effective_clicked;
        state.prev_touched = sample.touched;
        state.prev_clicked = effective_clicked;
        state.prev_armed_spell = if casting_enabled {
            hovered_spell_index
        } else {
            None
        };

        if !casting_enabled {
            return None;
        }

        match cfg.trigger_mode {
            TriggerMode::Click => {
                if effective_clicked && !prev_clicked {
                    hovered_spell_index.map(|idx| (side, idx, true))
                } else {
                    None
                }
            }
            TriggerMode::TouchRelease => {
                if prev_touched && !sample.touched {
                    prev_armed_spell.map(|idx| (side, idx, false))
                } else {
                    None
                }
            }
            TriggerMode::TouchImmediate if hovered_zone != prev_zone => {
                hovered_spell_index.map(|idx| (side, idx, false))
            }
            TriggerMode::TouchImmediate => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_right(touched: bool, clicked: bool, x: f32, y: f32) -> TouchpadState {
        TouchpadState {
            connected: true,
            right: PadSample {
                touched,
                clicked,
                x,
                y,
                pressure: if clicked { 1.0 } else { 0.4 },
            },
            ..Default::default()
        }
    }

    fn state_left(touched: bool, clicked: bool, x: f32, y: f32) -> TouchpadState {
        TouchpadState {
            connected: true,
            left: PadSample {
                touched,
                clicked,
                x,
                y,
                pressure: if clicked { 1.0 } else { 0.4 },
            },
            ..Default::default()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn triton_raw_flips_y_axis_to_screen_space() {
        let top = PadSample::from_triton_raw(true, false, 0, 32767, 16384);
        assert!(top.y < -0.99);
        assert!(top.x.abs() < 0.001);
        assert!((top.pressure - 0.5).abs() < 0.001);

        let bottom_right = PadSample::from_triton_raw(true, true, 32767, -32768, 32768);
        assert!(bottom_right.x > 0.99);
        assert!(bottom_right.y > 0.99);
        assert!(bottom_right.clicked);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn click_mode_previews_on_touch_casts_on_click_and_holds_for_charge() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        let s_hover = state_right(true, false, 0.0, -0.8);
        assert_eq!(sm.step(&s_hover, &cfg, 10, true), CastAction::None);
        assert_eq!(sm.right.hovered_spell_index, Some(0));

        let s_click = state_right(true, true, 0.0, -0.8);
        assert_eq!(
            sm.step(&s_click, &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
            })
        );
        for _ in 0..5 {
            assert_eq!(
                sm.step(&s_click, &cfg, 10, true),
                CastAction::Inject(CastIntent {
                    source_pad: PadSide::Right,
                    spell_index: 0,
                    is_new_press: false,
                })
            );
        }

        assert_eq!(sm.step(&s_hover, &cfg, 10, true), CastAction::None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn quick_tap_still_emits_minimum_pulse_frames() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            min_cast_pulse_frames: 3,
            ..Default::default()
        };

        let s_click = state_right(true, true, 0.8, 0.0);
        let s_release = state_right(false, false, 0.0, 0.0);

        assert_eq!(
            sm.step(&s_click, &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 2,
                is_new_press: true,
            })
        );
        assert!(matches!(
            sm.step(&s_release, &cfg, 10, true),
            CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press
        ));
        assert!(matches!(
            sm.step(&s_release, &cfg, 10, true),
            CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press
        ));
        assert_eq!(sm.step(&s_release, &cfg, 10, true), CastAction::None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_mode_casts_on_lift_and_cancels_in_center() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        assert_eq!(
            sm.step(&state_right(true, false, 0.6, 0.6), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 3,
                is_new_press: true,
            })
        );
        assert!(matches!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::Inject(_)
        ));
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::None
        );

        assert_eq!(
            sm.step(&state_right(true, false, 0.6, 0.6), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn rapid_spell_switch_inserts_one_frame_release_gap() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            min_cast_pulse_frames: 4,
            ..Default::default()
        };

        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
            })
        );
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 2,
                is_new_press: true,
            })
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn rapid_three_zone_sweep_does_not_replay_superseded_pending_spell() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            min_cast_pulse_frames: 1,
            ..Default::default()
        };

        // Zone 0 (North) starts immediately.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
            })
        );
        // Zone 2 (East) arrives right after final pulse frame -> 1-frame release gap, queues 2.
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 10, true),
            CastAction::None
        );
        // Zone 4 (South) arrives on next frame -> supersedes pending 2 and starts 4.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.8), &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 4,
                is_new_press: true,
            })
        );
        // Subsequent idle frames must NOT replay spell 2.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.8), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn suppressed_touch_release_does_not_cast_on_first_enabled_frame() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Touch while suppressed (e.g. menu or F9 settings open).
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 10, false),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_zone, Some(0));
        assert_eq!(sm.right.hovered_spell_index, Some(0));

        // Lift on the very first frame after resuming casting -> must not cast.
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_immediate_stationary_preview_does_not_cast_on_resume() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        let s_north = state_right(true, false, 0.0, -0.8);
        assert_eq!(sm.step(&s_north, &cfg, 10, false), CastAction::None);
        assert_eq!(sm.right.hovered_zone, Some(0));

        // Keeping thumb stationary on the first enabled frame must NOT cast.
        assert_eq!(sm.step(&s_north, &cfg, 10, true), CastAction::None);

        // Moving into center deadzone and re-entering North MUST cast.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.0), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&s_north, &cfg, 10, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
            })
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn empty_zone_click_after_release_does_not_keep_old_spell_charging() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::Click,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Click spell 0 (2 spells attuned -> center deadzone active), then release during min pulse.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &cfg, 2, true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_new_press
        ));
        assert!(matches!(
            sm.step(&state_right(true, false, 0.0, 0.0), &cfg, 2, true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press
        ));

        // Click in the center deadzone (no spell) right after final pulse -> must NOT keep charging spell 0.
        assert_eq!(
            sm.step(&state_right(true, true, 0.0, 0.0), &cfg, 2, true),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn primary_pad_max_spells_routes_overflow_to_secondary_pad() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            primary_pad_max_spells: 4,
            split_order: PadSplitOrder::RightFirst,
            trigger_mode: TriggerMode::Click,
            min_cast_pulse_frames: 1,
            ..Default::default()
        };

        // 6 spells attuned with primary cap 4: Right gets 0..4 (4 quadrants), Left gets 4..6 (2 halves).
        assert_eq!(
            sm.step(&state_right(true, true, -0.8, 0.0), &cfg, 6, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 3,
                is_new_press: true,
            })
        );
        // Release Right, then click Bottom half of Left -> casts spell 5 (6th attuned spell).
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 6, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_left(true, true, 0.0, 0.8), &cfg, 6, true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                spell_index: 5,
                is_new_press: true,
            })
        );

        // When secondary_pad_enabled is false, clicking the secondary pad never casts overflow spells.
        let disabled_overflow = StateConfig {
            secondary_pad_enabled: false,
            ..cfg
        };
        assert_eq!(
            sm.step(&state_left(false, false, 0.0, 0.0), &disabled_overflow, 6, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_left(true, true, 0.0, 0.8), &disabled_overflow, 6, true),
            CastAction::None
        );
        assert_eq!(sm.left.hovered_zone, None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn default_center_deadzone_is_0_35_and_protects_center_rest() {
        let cfg = StateConfig::default();
        assert!((cfg.center_deadzone - 0.35).abs() < 1e-6);
        assert!(!cfg.switch_spell_on_hover);

        let mut sm = CastStateMachine::new();
        // Resting thumb at r = 0.30 stays safely inside the 0.35 center deadzone.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.30), &cfg, 4, true),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_zone, None);
        assert_eq!(sm.right.hovered_spell_index, None);

        // Moving outside 0.35 selects the North spell cleanly.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.40), &cfg, 4, true),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_zone, Some(0));
        assert_eq!(sm.right.hovered_spell_index, Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn switch_spell_on_hover_fires_only_on_edges_and_respects_suppression() {
        let mut sm = CastStateMachine::new();
        let disabled_cfg = StateConfig::default();
        let enabled_cfg = StateConfig {
            switch_spell_on_hover: true,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Disabled by default: hovering does not emit hover-select.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &disabled_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);
        // Lift thumb to reset before enabling.
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &enabled_cfg, 8, true);

        // Center deadzone rest never switches spells.
        let _ = sm.step(&state_right(true, false, 0.0, -0.20), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Entering North (spell 0) emits once; holding stationary does not re-emit (won't fight D-pad Up).
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), Some(0));
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Sliding to East (spell 2) emits once.
        let _ = sm.step(&state_right(true, false, 0.8, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), Some(2));
        let _ = sm.step(&state_right(true, false, 0.8, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Returning to center deadzone or lifting emits None; re-entering East later emits Some(2) again.
        let _ = sm.step(&state_right(true, false, 0.0, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);
        let _ = sm.step(&state_right(true, false, 0.8, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), Some(2));

        // While casting (holding click on spell 2), drifting to South (spell 4) must NOT hover-switch.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.8, 0.0), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 2 && i.is_new_press
        ));
        assert_eq!(sm.hover_select_spell(), None);
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, 0.8), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press
        ));
        assert_eq!(sm.hover_select_spell(), None);

        // Release click and lift.
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Hovering while menu/F9 is open (`casting_enabled == false`) does not switch, nor on resume while stationary.
        let _ = sm.step(&state_right(true, false, 0.0, 0.8), &enabled_cfg, 8, false);
        assert_eq!(sm.hover_select_spell(), None);
        let _ = sm.step(&state_right(true, false, 0.0, 0.8), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Cast ends while thumb stays on a zone drifted to mid-cast -> keeps cast spell (no surprise switch).
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &enabled_cfg, 8, true);
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), Some(0));
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_new_press
        ));
        // Final min-pulse frame: thumb drifts to East (spell 2) while still clicked.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.8, 0.0), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press
        ));
        assert_eq!(sm.hover_select_spell(), None);
        // Click released on next frame while thumb stays on East -> active cast ends without unexpected switch.
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &enabled_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);
        // Moving to a fresh zone (South, spell 4) on the exact frame a cast ends switches immediately.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.8, 0.0), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 2 && i.is_new_press
        ));
        assert!(matches!(
            sm.step(&state_right(true, false, 0.8, 0.0), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press
        ));
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.8), &enabled_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(4));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn switch_spell_on_hover_respects_primary_pad_precedence() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            primary_pad_max_spells: 4,
            split_order: PadSplitOrder::RightFirst,
            switch_spell_on_hover: true,
            ..Default::default()
        };

        // 6 spells: Right gets 0..4, Left gets 4..6 (top = 4, bottom = 5).
        // Both pads hovered simultaneously -> primary (Right) wins.
        let both_hovered = TouchpadState {
            connected: true,
            right: PadSample {
                touched: true,
                clicked: false,
                x: 0.8,
                y: 0.0,
                pressure: 0.4,
            },
            left: PadSample {
                touched: true,
                clicked: false,
                x: 0.0,
                y: 0.8,
                pressure: 0.4,
            },
            ..Default::default()
        };
        let _ = sm.step(&both_hovered, &cfg, 6, true);
        assert_eq!(sm.hover_select_spell(), Some(1));

        // Primary pad touched in its center deadzone suppresses secondary pad hover (matching shared overlay).
        let primary_deadzone_secondary_hover = TouchpadState {
            connected: true,
            right: PadSample {
                touched: true,
                clicked: false,
                x: 0.0,
                y: 0.0,
                pressure: 0.4,
            },
            left: both_hovered.left,
            ..Default::default()
        };
        let _ = sm.step(&primary_deadzone_secondary_hover, &cfg, 6, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Lifting primary pad while still hovering secondary switches cleanly to secondary's spell 5.
        let _ = sm.step(&state_left(true, false, 0.0, 0.8), &cfg, 6, true);
        assert_eq!(sm.hover_select_spell(), Some(5));

        // LeftFirst reverses precedence so Left wins when both pads are hovered.
        let left_first = StateConfig {
            split_order: PadSplitOrder::LeftFirst,
            ..cfg
        };
        let _ = sm.step(&both_hovered, &left_first, 6, true);
        // Under LeftFirst, Left gets 0..4 (South = 2) and Right gets 4..6.
        assert_eq!(sm.hover_select_spell(), Some(2));
    }
}
