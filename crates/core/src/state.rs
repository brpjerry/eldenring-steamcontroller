//! Touchpad samples and stateful touchpad-to-spell-cast machine.

use crate::layout::{
    DEFAULT_CENTER_DEADZONE, DEFAULT_PRIMARY_PAD_MAX_SPELLS, PadSide, PadSplitOrder, TriggerMode,
    pad_spell_slice, resolve_zone,
};
use crate::triton::HapticEvent;

/// Upper bound of normalized Triton trackpad pressure (`u16::MAX / 32768.0 ≈ 2.0`).
pub const MAX_PRESSURE: f32 = 2.0;

/// Default Stage 2 hard-press normalized pressure threshold (`0.05..=2.0`).
pub const DEFAULT_CHARGE_PRESSURE_THRESHOLD: f32 = 0.85;

/// Minimum configurable hold duration (milliseconds) for a Stage 2 latched full-charge cast.
pub const MIN_FULL_CHARGE_HOLD_MS: u32 = 300;

/// Maximum configurable hold duration (milliseconds) for a Stage 2 latched full-charge cast.
pub const MAX_FULL_CHARGE_HOLD_MS: u32 = 3500;

/// Default hold duration (milliseconds) for a Stage 2 latched full-charge cast.
pub const DEFAULT_FULL_CHARGE_HOLD_MS: u32 = 1800;

/// Minimum separation enforced between Stage 1 (`pressure_click_threshold`) and Stage 2
/// (`charge_pressure_threshold`) so Stage 2 never fires before Stage 1.
pub const MIN_STAGE2_PRESSURE_GAP: f32 = 0.05;

/// Release hysteresis on the Stage 2 pressure threshold to avoid bouncing right at the edge.
const STAGE2_PRESSURE_HYSTERESIS: f32 = 0.03;

/// Per-frame delta-time cap (ms) so brief loading hitches do not prematurely exhaust a charge hold.
const MAX_STEP_DT_MS: f32 = 100.0;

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
    /// When true, rotate all spell sectors clockwise by `(360 / N) / 2` degrees (e.g. 4 spells
    /// align to NE/SE/SW/NW corner quadrants).
    pub rotate_zones_half_step: bool,
    pub center_deadzone: f32,
    pub hysteresis_deg: f32,
    /// Optional pressure threshold (0.0 = disabled, use hardware click bit only).
    pub pressure_click_threshold: f32,
    /// When true, pressing harder past `charge_pressure_threshold` latches a full-charge cast
    /// on chargeable spells even if the thumb is lifted early.
    pub hard_press_charge_enabled: bool,
    /// Stage 2 normalized pressure threshold (`0.05..=2.0`), clamped strictly above
    /// `pressure_click_threshold` when soft-press is enabled.
    pub charge_pressure_threshold: f32,
    /// Duration (milliseconds) to hold the virtual cast button to complete a full charge.
    pub full_charge_hold_ms: u32,
    /// Minimum number of game ticks to hold the injected cast input after triggering.
    pub min_cast_pulse_frames: u8,
    /// When true, hovering over a spell zone switches the game's equipped default spell.
    pub switch_spell_on_hover: bool,
}

impl StateConfig {
    /// Returns the effective Stage 2 pressure threshold, clamped into `[0.05, MAX_PRESSURE]`
    /// and strictly above `pressure_click_threshold` (by at least `MIN_STAGE2_PRESSURE_GAP`)
    /// whenever soft-press is active.
    pub fn effective_charge_pressure_threshold(&self) -> f32 {
        let min_stage2 = if self.pressure_click_threshold > 0.0 {
            (self.pressure_click_threshold + MIN_STAGE2_PRESSURE_GAP).min(MAX_PRESSURE)
        } else {
            MIN_STAGE2_PRESSURE_GAP
        };
        self.charge_pressure_threshold
            .clamp(min_stage2, MAX_PRESSURE)
    }

    /// Returns the effective Stage 2 full-charge hold duration clamped to
    /// `[MIN_FULL_CHARGE_HOLD_MS, MAX_FULL_CHARGE_HOLD_MS]`.
    pub fn effective_full_charge_hold_ms(&self) -> u32 {
        self.full_charge_hold_ms
            .clamp(MIN_FULL_CHARGE_HOLD_MS, MAX_FULL_CHARGE_HOLD_MS)
    }
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            primary_pad_max_spells: DEFAULT_PRIMARY_PAD_MAX_SPELLS,
            secondary_pad_enabled: true,
            split_order: PadSplitOrder::RightFirst,
            trigger_mode: TriggerMode::Click,
            rotate_zones_half_step: false,
            center_deadzone: DEFAULT_CENTER_DEADZONE,
            hysteresis_deg: 6.0,
            pressure_click_threshold: 0.0,
            hard_press_charge_enabled: false,
            charge_pressure_threshold: DEFAULT_CHARGE_PRESSURE_THRESHOLD,
            full_charge_hold_ms: DEFAULT_FULL_CHARGE_HOLD_MS,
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
    /// True while Stage 2 (hard-press charge threshold) is currently exceeded on this pad.
    pub effective_charge_pressed: bool,
    /// True while this pad owns an active latched full-charge cast.
    pub is_charge_locked: bool,
    /// True only on a frame where an active touch crossed a zone or center-deadzone boundary
    /// while casting is enabled (used for optional hover-tick haptics).
    pub zone_crossed: bool,
    prev_touched: bool,
    prev_clicked: bool,
    prev_armed_spell: Option<usize>,
    /// True once a Stage 2 hard press fired during the current touch contact in `TouchRelease`
    /// mode; cleared only on lift (`!sample.touched`) so sliding across zones before lifting
    /// never triggers a duplicate release cast.
    touch_release_lift_consumed: bool,
    /// True once a Stage 2 hard press fired in the current zone in `TouchRelease` mode;
    /// cleared on lift or zone change so same-zone pressure wobble cannot re-trigger while a
    /// deliberate hard press on another zone without lifting still works.
    touch_release_stage2_zone_consumed: bool,
}

/// Inputs to [`select_frame_haptic`] for a single game tick.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameHapticInput {
    pub intent: Option<CastIntent>,
    pub cast_succeeded: bool,
    pub cast_blocked: bool,
    pub primary_pad: Option<PadSide>,
    pub left_zone_crossed: bool,
    pub right_zone_crossed: bool,
    pub haptics_enabled: bool,
    pub hover_ticks_enabled: bool,
}

/// Selects at most one `(pad, HapticEvent)` cue for a game frame so cast clicks, Stage 2
/// charge locks, blocked-cast cues, and zone-crossing ticks never double-fire or overlap.
pub fn select_frame_haptic(input: FrameHapticInput) -> Option<(PadSide, HapticEvent)> {
    if !input.haptics_enabled {
        return None;
    }

    if let Some(intent) = input.intent {
        if input.cast_succeeded {
            if intent.charge_lock_engaged {
                return Some((intent.source_pad, HapticEvent::ChargeLock));
            }
            if intent.is_new_press {
                return Some((intent.source_pad, HapticEvent::CastClick));
            }
        } else if input.cast_blocked && intent.is_new_press {
            return Some((intent.source_pad, HapticEvent::BlockedSoft));
        }
        return None;
    }

    if !input.hover_ticks_enabled {
        return None;
    }

    match input.primary_pad.unwrap_or(PadSide::Right) {
        PadSide::Right => {
            if input.right_zone_crossed {
                Some((PadSide::Right, HapticEvent::HoverTick))
            } else if input.left_zone_crossed {
                Some((PadSide::Left, HapticEvent::HoverTick))
            } else {
                None
            }
        }
        PadSide::Left => {
            if input.left_zone_crossed {
                Some((PadSide::Left, HapticEvent::HoverTick))
            } else if input.right_zone_crossed {
                Some((PadSide::Right, HapticEvent::HoverTick))
            } else {
                None
            }
        }
    }
}

/// Active cast command emitted by [`CastStateMachine::step`] on each game frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CastIntent {
    pub source_pad: PadSide,
    pub spell_index: usize,
    pub is_new_press: bool,
    /// True while this cast is latched into a Stage 2 full-charge hold.
    pub is_charge_locked: bool,
    /// True only on the single frame that Stage 2 full-charge lock engages (either on an
    /// immediate hard press or when escalating mid-cast from Stage 1 to Stage 2).
    pub charge_lock_engaged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastAction {
    None,
    Inject(CastIntent),
}

#[derive(Debug, Clone, Copy)]
struct PendingCast {
    source_pad: PadSide,
    spell_index: usize,
    hold_while_clicked: bool,
    wants_charge_lock: bool,
}

#[derive(Debug, Clone, Copy)]
struct PadUpdate {
    trigger: Option<PendingCast>,
    stage2_rising: bool,
    stage2_spell: Option<usize>,
}

#[derive(Debug, Default)]
pub struct CastStateMachine {
    pub left: PadRuntimeState,
    pub right: PadRuntimeState,
    active_cast: Option<ActiveCast>,
    pending_cast: Option<PendingCast>,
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
    elapsed_ms: f32,
    charge_locked: bool,
    charge_hold_target_ms: f32,
    emitted_charge_lock: bool,
}

impl CastStateMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_active_cast(&mut self) {
        self.active_cast = None;
        self.pending_cast = None;
        self.prev_hover_target = None;
        self.left.is_charge_locked = false;
        self.right.is_charge_locked = false;
    }

    fn apply_hover_select(&mut self, cfg: &StateConfig, hover_candidate: Option<usize>) {
        if hover_candidate != self.prev_hover_target {
            self.prev_hover_target = hover_candidate;
            if cfg.switch_spell_on_hover {
                self.hover_select_spell = hover_candidate;
            }
        }
    }

    /// Returns a compacted spell index to select as Elden Ring's active default spell on this
    /// frame when `switch_spell_on_hover` is enabled and the hovered spell just changed.
    pub fn hover_select_spell(&self) -> Option<usize> {
        self.hover_select_spell
    }

    /// Progress (`0.0..=1.0`) of an active Stage 2 full-charge hold, if one is engaged.
    pub fn active_charge_progress(&self) -> f32 {
        match self.active_cast {
            Some(a) if a.charge_locked && a.charge_hold_target_ms > 0.0 => {
                (a.elapsed_ms / a.charge_hold_target_ms).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    pub fn step(
        &mut self,
        input: &TouchpadState,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        casting_enabled: bool,
    ) -> CastAction {
        self.step_with_timing(
            input,
            cfg,
            attuned_spell_count,
            casting_enabled,
            1000.0 / 60.0,
            |_| true,
        )
    }

    /// Advances the cast state machine using real elapsed frame time (`dt_ms`) and per-spell
    /// chargeability metadata (`is_chargeable(compact_spell_index)`).
    pub fn step_with_timing<F>(
        &mut self,
        input: &TouchpadState,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        casting_enabled: bool,
        dt_ms: f32,
        is_chargeable: F,
    ) -> CastAction
    where
        F: Fn(usize) -> bool,
    {
        self.hover_select_spell = None;
        let dt_ms = if dt_ms.is_finite() {
            dt_ms.clamp(0.0, MAX_STEP_DT_MS)
        } else {
            0.0
        };
        let charge_target_ms = cfg.effective_full_charge_hold_ms() as f32;

        if !input.connected {
            self.left = PadRuntimeState::default();
            self.right = PadRuntimeState::default();
            self.cancel_active_cast();
            return CastAction::None;
        }

        let right_update = Self::update_pad(
            &mut self.right,
            PadSide::Right,
            input.right,
            cfg,
            attuned_spell_count,
            casting_enabled,
        );
        let left_update = Self::update_pad(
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
        let (hover_candidate, hover_source_pad) = if (primary_count > 0
            && primary_pad.sample.touched)
            || primary_pad.hovered_spell_index.is_some()
        {
            (
                primary_pad.hovered_spell_index,
                Some(cfg.split_order.primary_pad()),
            )
        } else if secondary_pad.hovered_spell_index.is_some() {
            (
                secondary_pad.hovered_spell_index,
                Some(cfg.split_order.secondary_pad()),
            )
        } else {
            (None, None)
        };

        if !casting_enabled {
            self.cancel_active_cast();
            // Track stationary hover while menus/F9 are open so closing a menu never triggers
            // an unexpected switch until the thumb moves to a fresh zone.
            self.prev_hover_target = hover_candidate;
            return CastAction::None;
        }

        let pending = self.pending_cast.take();
        let pad_trigger = match cfg.split_order {
            PadSplitOrder::RightFirst => right_update.trigger.or(left_update.trigger),
            PadSplitOrder::LeftFirst => left_update.trigger.or(right_update.trigger),
        };
        let new_trigger = pad_trigger.or(pending);

        if let Some(trig) = new_trigger {
            if self.active_cast.is_some() {
                self.active_cast = None;
                self.pending_cast = Some(trig);
                self.sync_pad_charge_flags();
                // The requeued cast will emit its CastClick/ChargeLock on the next frame;
                // suppress HoverTick on this release-gap frame so the two cues never double-fire.
                self.left.zone_crossed = false;
                self.right.zone_crossed = false;
                return CastAction::None;
            }
            let lock = trig.wants_charge_lock && is_chargeable(trig.spell_index);
            self.active_cast = Some(ActiveCast {
                source_pad: trig.source_pad,
                spell_index: trig.spell_index,
                remaining_min_frames: cfg.min_cast_pulse_frames.max(1),
                hold_while_clicked: trig.hold_while_clicked,
                emitted_first_frame: false,
                elapsed_ms: 0.0,
                charge_locked: lock,
                charge_hold_target_ms: charge_target_ms,
                emitted_charge_lock: false,
            });
        } else if self.active_cast.is_none() {
            // If no cast is active (e.g. thumb clicked in deadzone, slid into a zone, then
            // pressed past Stage 2, or pressed Stage 2 after a TouchImmediate pulse ended),
            // start a fresh cast on Stage 2 rising edge.
            let stage2_candidate = match cfg.split_order {
                PadSplitOrder::RightFirst => Self::stage2_start_candidate(PadSide::Right, right_update)
                    .or_else(|| Self::stage2_start_candidate(PadSide::Left, left_update)),
                PadSplitOrder::LeftFirst => Self::stage2_start_candidate(PadSide::Left, left_update)
                    .or_else(|| Self::stage2_start_candidate(PadSide::Right, right_update)),
            };
            if let Some((pad, spell_index)) = stage2_candidate {
                let lock = is_chargeable(spell_index);
                self.active_cast = Some(ActiveCast {
                    source_pad: pad,
                    spell_index,
                    remaining_min_frames: cfg.min_cast_pulse_frames.max(1),
                    hold_while_clicked: cfg.trigger_mode == TriggerMode::Click,
                    emitted_first_frame: false,
                    elapsed_ms: 0.0,
                    charge_locked: lock,
                    charge_hold_target_ms: charge_target_ms,
                    emitted_charge_lock: false,
                });
            }
        }

        let Some(mut active) = self.active_cast else {
            self.sync_pad_charge_flags();
            self.apply_hover_select(cfg, hover_candidate);
            return CastAction::None;
        };

        if active.emitted_first_frame {
            active.elapsed_ms += dt_ms;
        }

        let (pad_still_clicked, pad_stage2_rising) = match active.source_pad {
            PadSide::Left => (self.left.effective_clicked, left_update.stage2_rising),
            PadSide::Right => (self.right.effective_clicked, right_update.stage2_rising),
        };

        // Escalate an in-flight Stage 1 cast into a latched Stage 2 full charge if the player
        // squeezes past the Stage 2 threshold before full charge would already have completed.
        if pad_stage2_rising
            && !active.charge_locked
            && !active.emitted_charge_lock
            && active.elapsed_ms < charge_target_ms
            && is_chargeable(active.spell_index)
        {
            active.charge_locked = true;
            active.charge_hold_target_ms = charge_target_ms;
        }

        if active.charge_locked && active.elapsed_ms >= active.charge_hold_target_ms {
            active.charge_locked = false;
        }

        let still_holding = (active.hold_while_clicked && pad_still_clicked) || active.charge_locked;

        if active.emitted_first_frame && active.remaining_min_frames == 0 && !still_holding {
            self.active_cast = None;
            self.sync_pad_charge_flags();
            self.apply_hover_select(cfg, hover_candidate);
            return CastAction::None;
        }

        let is_new_press = !active.emitted_first_frame;
        active.emitted_first_frame = true;

        let charge_lock_engaged = active.charge_locked && !active.emitted_charge_lock;
        if charge_lock_engaged {
            active.emitted_charge_lock = true;
        }

        let intent = CastIntent {
            source_pad: active.source_pad,
            spell_index: active.spell_index,
            is_new_press,
            is_charge_locked: active.charge_locked,
            charge_lock_engaged,
        };

        active.remaining_min_frames = active.remaining_min_frames.saturating_sub(1);
        active.hold_while_clicked &= pad_still_clicked;
        self.active_cast = Some(active);
        // Record the spell owned by the active cast only when hover belongs to the casting pad
        // (or neither pad is touched); leaving `prev_hover_target` untouched when the other pad
        // owns hover prevents a stationary primary thumb from reverting a secondary-pad cast.
        if hover_source_pad.is_none() || hover_source_pad == Some(active.source_pad) {
            self.prev_hover_target = Some(intent.spell_index);
        }
        self.sync_pad_charge_flags();

        CastAction::Inject(intent)
    }

    fn stage2_start_candidate(side: PadSide, update: PadUpdate) -> Option<(PadSide, usize)> {
        if update.stage2_rising {
            update.stage2_spell.map(|idx| (side, idx))
        } else {
            None
        }
    }

    fn sync_pad_charge_flags(&mut self) {
        self.left.is_charge_locked = self
            .active_cast
            .is_some_and(|a| a.source_pad == PadSide::Left && a.charge_locked);
        self.right.is_charge_locked = self
            .active_cast
            .is_some_and(|a| a.source_pad == PadSide::Right && a.charge_locked);
    }

    fn update_pad(
        state: &mut PadRuntimeState,
        side: PadSide,
        sample: PadSample,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        casting_enabled: bool,
    ) -> PadUpdate {
        let prev_zone = state.hovered_zone;
        let prev_armed_spell = state.prev_armed_spell;
        let prev_touched = state.prev_touched;
        let prev_clicked = state.prev_clicked;
        let prev_charge_pressed = state.effective_charge_pressed;

        let stage2_threshold = cfg.effective_charge_pressure_threshold();
        let stage2_exit =
            (stage2_threshold - STAGE2_PRESSURE_HYSTERESIS.min(stage2_threshold * 0.25)).max(0.0);
        let effective_charge_pressed = cfg.hard_press_charge_enabled
            && sample.touched
            && if prev_charge_pressed {
                sample.pressure >= stage2_exit
            } else {
                sample.pressure >= stage2_threshold
            };
        let stage2_rising = effective_charge_pressed && !prev_charge_pressed;

        let effective_clicked = sample.touched
            && (sample.clicked
                || effective_charge_pressed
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
            cfg.rotate_zones_half_step,
        );

        let hovered_spell_index = hovered_zone
            .filter(|&z| z < pad_spell_count)
            .map(|z| start_spell + z);

        if !sample.touched {
            state.touch_release_lift_consumed = false;
            state.touch_release_stage2_zone_consumed = false;
        } else if hovered_zone != prev_zone {
            state.touch_release_stage2_zone_consumed = false;
        }

        state.sample = sample;
        state.hovered_zone = hovered_zone;
        state.hovered_spell_index = hovered_spell_index;
        state.effective_clicked = effective_clicked;
        state.effective_charge_pressed = effective_charge_pressed;
        state.zone_crossed = casting_enabled && sample.touched && hovered_zone != prev_zone;
        state.prev_touched = sample.touched;
        state.prev_clicked = effective_clicked;
        state.prev_armed_spell = if casting_enabled && !state.touch_release_lift_consumed {
            hovered_spell_index
        } else {
            None
        };

        if !casting_enabled {
            return PadUpdate {
                trigger: None,
                stage2_rising: false,
                stage2_spell: None,
            };
        }

        let stage2_blocked_in_zone = cfg.trigger_mode == TriggerMode::TouchRelease
            && state.touch_release_stage2_zone_consumed;

        let trigger = match cfg.trigger_mode {
            TriggerMode::Click => {
                if effective_clicked && !prev_clicked {
                    hovered_spell_index.map(|idx| PendingCast {
                        source_pad: side,
                        spell_index: idx,
                        hold_while_clicked: true,
                        wants_charge_lock: effective_charge_pressed,
                    })
                } else {
                    None
                }
            }
            TriggerMode::TouchRelease => {
                if stage2_rising
                    && !stage2_blocked_in_zone
                    && let Some(idx) = hovered_spell_index
                {
                    state.touch_release_lift_consumed = true;
                    state.touch_release_stage2_zone_consumed = true;
                    state.prev_armed_spell = None;
                    Some(PendingCast {
                        source_pad: side,
                        spell_index: idx,
                        hold_while_clicked: false,
                        wants_charge_lock: true,
                    })
                } else if prev_touched && !sample.touched {
                    prev_armed_spell.map(|idx| PendingCast {
                        source_pad: side,
                        spell_index: idx,
                        hold_while_clicked: false,
                        wants_charge_lock: false,
                    })
                } else {
                    None
                }
            }
            TriggerMode::TouchImmediate if hovered_zone != prev_zone => {
                hovered_spell_index.map(|idx| PendingCast {
                    source_pad: side,
                    spell_index: idx,
                    hold_while_clicked: false,
                    wants_charge_lock: effective_charge_pressed,
                })
            }
            TriggerMode::TouchImmediate => None,
        };

        PadUpdate {
            trigger,
            stage2_rising: stage2_rising && !stage2_blocked_in_zone,
            stage2_spell: hovered_spell_index,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_right(touched: bool, clicked: bool, x: f32, y: f32) -> TouchpadState {
        state_right_p(touched, clicked, x, y, if clicked { 1.0 } else { 0.4 })
    }

    fn state_right_p(
        touched: bool,
        clicked: bool,
        x: f32,
        y: f32,
        pressure: f32,
    ) -> TouchpadState {
        TouchpadState {
            connected: true,
            right: PadSample {
                touched,
                clicked,
                x,
                y,
                pressure,
            },
            ..Default::default()
        }
    }

    fn plain_intent(source_pad: PadSide, spell_index: usize, is_new_press: bool) -> CastIntent {
        CastIntent {
            source_pad,
            spell_index,
            is_new_press,
            is_charge_locked: false,
            charge_lock_engaged: false,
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
            CastAction::Inject(plain_intent(PadSide::Right, 0, true))
        );
        for _ in 0..5 {
            assert_eq!(
                sm.step(&s_click, &cfg, 10, true),
                CastAction::Inject(plain_intent(PadSide::Right, 0, false))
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
            CastAction::Inject(plain_intent(PadSide::Right, 2, true))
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
            CastAction::Inject(plain_intent(PadSide::Right, 3, true))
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
            CastAction::Inject(plain_intent(PadSide::Right, 0, true))
        );
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 10, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 10, true),
            CastAction::Inject(plain_intent(PadSide::Right, 2, true))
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
            CastAction::Inject(plain_intent(PadSide::Right, 0, true))
        );
        // Zone 2 (East) arrives right after final pulse frame -> 1-frame release gap, queues 2.
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 10, true),
            CastAction::None
        );
        // Zone 4 (South) arrives on next frame -> supersedes pending 2 and starts 4.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.8), &cfg, 10, true),
            CastAction::Inject(plain_intent(PadSide::Right, 4, true))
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
            CastAction::Inject(plain_intent(PadSide::Right, 0, true))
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
            CastAction::Inject(plain_intent(PadSide::Right, 3, true))
        );
        // Release Right, then click Bottom half of Left -> casts spell 5 (6th attuned spell).
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 6, true),
            CastAction::None
        );
        assert_eq!(
            sm.step(&state_left(true, true, 0.0, 0.8), &cfg, 6, true),
            CastAction::Inject(plain_intent(PadSide::Left, 5, true))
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

    // Bugs caught: 0, False positives: 1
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

        // While casting (holding click on spell 2), drifting to South (spell 4) must NOT hover-switch mid-cast.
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

        // Release click and lift off pad: cast finishes without switching away from cast spell 2.
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Hovering while menu/F9 is open (`casting_enabled == false`) does not switch, nor on resume while stationary.
        let _ = sm.step(&state_right(true, false, 0.0, 0.8), &enabled_cfg, 8, false);
        assert_eq!(sm.hover_select_spell(), None);
        let _ = sm.step(&state_right(true, false, 0.0, 0.8), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Staying on the same spell (North = 0) across cast end does not emit a redundant switch.
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &enabled_cfg, 8, true);
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &enabled_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), Some(0));
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_new_press
        ));
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &enabled_cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press
        ));
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &enabled_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_switch_during_active_cast_or_blocked_cast_is_not_swallowed() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            switch_spell_on_hover: true,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Hover and click spell 0 (North), then slide to spell 2 (East) while the pulse is active.
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), Some(0));
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_new_press
        ));
        // Mid-pulse slide to East: must stay silent while spell 0 is injecting.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.8, 0.0), &cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press
        ));
        assert_eq!(sm.hover_select_spell(), None);
        // Cast finishes while thumb is hovering East -> must switch immediately to spell 2 (not swallowed).
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(2));
        // Holding stationary on East afterward does not re-emit.
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);

        // Moving to a fresh zone (South = 4) on the exact frame a cast finishes switches immediately.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.8, 0.0), &cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 2 && i.is_new_press
        ));
        assert!(matches!(
            sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 2 && !i.is_new_press
        ));
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, 0.8), &cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(4));

        // External cancel (e.g., missing catalyst in game.rs) resets hover tracking so staying
        // hovered on that spell still equips its slot on the next tick.
        assert!(matches!(
            sm.step(&state_right(true, true, -0.8, 0.0), &cfg, 8, true),
            CastAction::Inject(i) if i.spell_index == 6 && i.is_new_press
        ));
        sm.cancel_active_cast();
        assert_eq!(
            sm.step(&state_right(true, false, -0.8, 0.0), &cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(6));

        // Dual-pad: casting from the secondary pad while the primary thumb rests stationary on
        // spell 1 must NOT revert back to spell 1 when the secondary cast finishes; moving the
        // primary thumb to spell 2 mid-cast DOES switch once the cast finishes.
        let dual_cfg = StateConfig {
            primary_pad_max_spells: 4,
            split_order: PadSplitOrder::RightFirst,
            switch_spell_on_hover: true,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };
        let mut dual_sm = CastStateMachine::new();
        let primary_east = PadSample {
            touched: true,
            clicked: false,
            x: 0.8,
            y: 0.0,
            pressure: 0.4,
        };
        let secondary_click_bottom = PadSample {
            touched: true,
            clicked: true,
            x: 0.0,
            y: 0.8,
            pressure: 1.0,
        };
        let secondary_idle_bottom = PadSample {
            clicked: false,
            pressure: 0.4,
            ..secondary_click_bottom
        };
        // Primary thumb settles on spell 1 (East).
        let _ = dual_sm.step(
            &TouchpadState {
                connected: true,
                right: primary_east,
                left: secondary_idle_bottom,
                ..Default::default()
            },
            &dual_cfg,
            6,
            true,
        );
        assert_eq!(dual_sm.hover_select_spell(), Some(1));
        // Secondary pad clicks spell 5 (bottom of 2-spell overflow pad) while primary stays still.
        assert!(matches!(
            dual_sm.step(
                &TouchpadState {
                    connected: true,
                    right: primary_east,
                    left: secondary_click_bottom,
                    ..Default::default()
                },
                &dual_cfg,
                6,
                true,
            ),
            CastAction::Inject(i) if i.source_pad == PadSide::Left && i.spell_index == 5 && i.is_new_press
        ));
        assert!(matches!(
            dual_sm.step(
                &TouchpadState {
                    connected: true,
                    right: primary_east,
                    left: secondary_idle_bottom,
                    ..Default::default()
                },
                &dual_cfg,
                6,
                true,
            ),
            CastAction::Inject(i) if i.source_pad == PadSide::Left && i.spell_index == 5 && !i.is_new_press
        ));
        // Secondary cast ends while primary thumb never moved -> must stay silent (keeps spell 5).
        assert_eq!(
            dual_sm.step(
                &TouchpadState {
                    connected: true,
                    right: primary_east,
                    left: secondary_idle_bottom,
                    ..Default::default()
                },
                &dual_cfg,
                6,
                true,
            ),
            CastAction::None
        );
        assert_eq!(dual_sm.hover_select_spell(), None);

        // If the primary thumb moves to South (spell 2) during a secondary cast, it switches on end.
        let primary_south = PadSample {
            x: 0.0,
            y: 0.8,
            ..primary_east
        };
        assert!(matches!(
            dual_sm.step(
                &TouchpadState {
                    connected: true,
                    right: primary_east,
                    left: secondary_click_bottom,
                    ..Default::default()
                },
                &dual_cfg,
                6,
                true,
            ),
            CastAction::Inject(i) if i.spell_index == 5 && i.is_new_press
        ));
        assert!(matches!(
            dual_sm.step(
                &TouchpadState {
                    connected: true,
                    right: primary_south,
                    left: secondary_idle_bottom,
                    ..Default::default()
                },
                &dual_cfg,
                6,
                true,
            ),
            CastAction::Inject(i) if i.spell_index == 5 && !i.is_new_press
        ));
        assert_eq!(
            dual_sm.step(
                &TouchpadState {
                    connected: true,
                    right: primary_south,
                    left: secondary_idle_bottom,
                    ..Default::default()
                },
                &dual_cfg,
                6,
                true,
            ),
            CastAction::None
        );
        assert_eq!(dual_sm.hover_select_spell(), Some(2));

        // Stage 2 full-charge hold: sliding to spell 1 before charge completes switches once charge ends.
        let mut charge_sm = CastStateMachine::new();
        let charge_cfg = StateConfig {
            trigger_mode: TriggerMode::Click,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.70,
            full_charge_hold_ms: 300,
            switch_spell_on_hover: true,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };
        assert!(matches!(
            charge_sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.8, 0.80),
                &charge_cfg,
                4,
                true,
                100.0,
                |_| true,
            ),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_charge_locked
        ));
        // Slide to East (spell 1) mid-charge; stays silent until the 300ms hold completes.
        for _ in 0..2 {
            assert!(matches!(
                charge_sm.step_with_timing(
                    &state_right_p(true, false, 0.8, 0.0, 0.30),
                    &charge_cfg,
                    4,
                    true,
                    100.0,
                    |_| true,
                ),
                CastAction::Inject(i) if i.spell_index == 0
            ));
            assert_eq!(charge_sm.hover_select_spell(), None);
        }
        assert_eq!(
            charge_sm.step_with_timing(
                &state_right_p(true, false, 0.8, 0.0, 0.30),
                &charge_cfg,
                4,
                true,
                100.0,
                |_| true,
            ),
            CastAction::None
        );
        assert_eq!(charge_sm.hover_select_spell(), Some(1));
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

    // Bugs caught: 0, False positives: 0
    #[test]
    fn effective_charge_pressure_threshold_stays_strictly_above_stage1() {
        let mut cfg = StateConfig {
            pressure_click_threshold: 0.60,
            charge_pressure_threshold: 0.40, // inverted below Stage 1
            ..Default::default()
        };
        assert!((cfg.effective_charge_pressure_threshold() - 0.65).abs() < 1e-6);

        // When Stage 1 is hardware-click only (0.0), Stage 2 floors at MIN_STAGE2_PRESSURE_GAP.
        cfg.pressure_click_threshold = 0.0;
        cfg.charge_pressure_threshold = 0.01;
        assert!(
            (cfg.effective_charge_pressure_threshold() - MIN_STAGE2_PRESSURE_GAP).abs() < 1e-6
        );

        // Caps safely at MAX_PRESSURE even if Stage 1 is set to MAX_PRESSURE.
        cfg.pressure_click_threshold = MAX_PRESSURE;
        cfg.charge_pressure_threshold = 3.0;
        assert!((cfg.effective_charge_pressure_threshold() - MAX_PRESSURE).abs() < 1e-6);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hard_press_immediate_locks_full_charge_across_early_lift_at_60_and_240_fps() {
        for dt_ms in [1000.0 / 60.0, 1000.0 / 240.0] {
            let mut sm = CastStateMachine::new();
            let cfg = StateConfig {
                hard_press_charge_enabled: true,
                charge_pressure_threshold: 0.90,
                full_charge_hold_ms: 1000,
                min_cast_pulse_frames: 2,
                ..Default::default()
            };

            // Immediate hard press on chargeable spell 0 (North).
            let hard = state_right_p(true, true, 0.0, -0.8, 1.05);
            let released = state_right_p(false, false, 0.0, 0.0, 0.0);

            assert_eq!(
                sm.step_with_timing(&hard, &cfg, 4, true, dt_ms, |_| true),
                CastAction::Inject(CastIntent {
                    source_pad: PadSide::Right,
                    spell_index: 0,
                    is_new_press: true,
                    is_charge_locked: true,
                    charge_lock_engaged: true,
                })
            );
            assert!(sm.right.is_charge_locked);

            // Lift thumb immediately; charge must remain latched for ~1000ms regardless of FPS.
            let mut held_ms = 0.0_f32;
            let mut hold_frames = 0usize;
            loop {
                let action = sm.step_with_timing(&released, &cfg, 4, true, dt_ms, |_| true);
                match action {
                    CastAction::Inject(intent) => {
                        assert_eq!(intent.spell_index, 0);
                        assert!(!intent.is_new_press);
                        assert!(intent.is_charge_locked);
                        assert!(!intent.charge_lock_engaged);
                        held_ms += dt_ms;
                        hold_frames += 1;
                        assert!(hold_frames < 500, "charge hold should terminate cleanly");
                    }
                    CastAction::None => break,
                }
            }
            assert!(
                (held_ms - 1000.0).abs() <= dt_ms + 1.0,
                "dt_ms={dt_ms}: expected ~1000ms hold, got {held_ms}ms"
            );
            assert!(!sm.right.is_charge_locked);
            assert_eq!(sm.active_charge_progress(), 0.0);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hard_press_escalates_mid_cast_and_subtracts_already_held_time() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            hard_press_charge_enabled: true,
            pressure_click_threshold: 0.45,
            charge_pressure_threshold: 0.90,
            full_charge_hold_ms: 1000,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        let stage1 = state_right_p(true, true, 0.0, -0.8, 0.60);
        let stage2 = state_right_p(true, true, 0.0, -0.8, 1.00);
        let released = state_right_p(false, false, 0.0, 0.0, 0.0);

        // Start normal Stage 1 cast.
        assert_eq!(
            sm.step_with_timing(&stage1, &cfg, 4, true, 50.0, |_| true),
            CastAction::Inject(plain_intent(PadSide::Right, 0, true))
        );
        // Hold Stage 1 for 400ms (8 ticks x 50ms).
        for _ in 0..8 {
            assert_eq!(
                sm.step_with_timing(&stage1, &cfg, 4, true, 50.0, |_| true),
                CastAction::Inject(plain_intent(PadSide::Right, 0, false))
            );
        }

        // Escalate into Stage 2 on tick 9 (elapsed = 450ms) -> locks in-flight cast with NO release gap.
        assert_eq!(
            sm.step_with_timing(&stage2, &cfg, 4, true, 50.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: false,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );
        assert!(sm.right.is_charge_locked);

        // Lift immediately; should only hold for the remaining ~550ms (10 ticks x 50ms -> elapsed 950ms, then ends at 1000ms).
        let mut remaining_ticks = 0usize;
        while matches!(
            sm.step_with_timing(&released, &cfg, 4, true, 50.0, |_| true),
            CastAction::Inject(i) if i.is_charge_locked && !i.charge_lock_engaged
        ) {
            remaining_ticks += 1;
            assert!(remaining_ticks < 30);
        }
        assert_eq!(remaining_ticks, 10);
        assert!(!sm.right.is_charge_locked);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hard_press_non_chargeable_spell_casts_normally_without_latching() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.85,
            full_charge_hold_ms: 1800,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        let hard = state_right_p(true, true, 0.8, 0.0, 1.20);
        let released = state_right_p(false, false, 0.0, 0.0, 0.0);

        // Spell 1 is NOT chargeable -> must NOT latch full-charge hold.
        assert_eq!(
            sm.step_with_timing(&hard, &cfg, 4, true, 16.67, |_| false),
            CastAction::Inject(plain_intent(PadSide::Right, 1, true))
        );
        assert!(!sm.right.is_charge_locked);
        assert_eq!(
            sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| false),
            CastAction::Inject(plain_intent(PadSide::Right, 1, false))
        );
        // Releases cleanly after min_cast_pulse_frames (2).
        assert_eq!(
            sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| false),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn latched_full_charge_cancels_on_spell_switch_menu_or_disconnect() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.85,
            full_charge_hold_ms: 1800,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        let hard_north = state_right_p(true, true, 0.0, -0.8, 1.10);
        let hard_east = state_right_p(true, true, 0.8, 0.0, 1.10);
        let released = state_right_p(false, false, 0.0, 0.0, 0.0);

        // Latch spell 0 and lift thumb.
        assert!(matches!(
            sm.step_with_timing(&hard_north, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_charge_locked && i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_charge_locked
        ));

        // Hard-pressing spell 1 cancels spell 0 with 1-frame release gap and preserves Stage 2 lock!
        assert_eq!(
            sm.step_with_timing(&hard_east, &cfg, 4, true, 16.67, |_| true),
            CastAction::None
        );
        assert_eq!(
            sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 1,
                is_new_press: true,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );

        // Opening menu (`casting_enabled = false`) immediately cancels the latched hold.
        assert_eq!(
            sm.step_with_timing(&released, &cfg, 4, false, 16.67, |_| true),
            CastAction::None
        );
        assert!(!sm.right.is_charge_locked);
        assert_eq!(
            sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| true),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_stage2_hard_press_locks_charge_without_duplicate_lift_cast() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.85,
            full_charge_hold_ms: 1000,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Light touch aims spell 0.
        assert_eq!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| true),
            CastAction::None
        );
        // Pressing hard past Stage 2 immediately starts a latched full-charge cast.
        assert_eq!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.95), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 0,
                is_new_press: true,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );
        // Easing pressure while still touching, dipping below Stage 2 hysteresis, and squeezing
        // past Stage 2 again must NOT interrupt or restart the latched cast.
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.95), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(false, false, 0.0, 0.0, 0.0), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked
        ));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_zone_slide_after_hard_press_does_not_fire_second_cast_on_lift() {
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.85,
            full_charge_hold_ms: 1000,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        let collect_new_presses = |frames: &[TouchpadState]| -> Vec<usize> {
            let mut sm = CastStateMachine::new();
            let mut fired = Vec::new();
            for frame in frames {
                if let CastAction::Inject(i) =
                    sm.step_with_timing(frame, &cfg, 4, true, 16.67, |_| true)
                    && i.is_new_press
                {
                    fired.push(i.spell_index);
                }
            }
            // Extra idle frame to catch any requeued cast after a 1-frame release gap.
            if let CastAction::Inject(i) = sm.step_with_timing(
                &state_right_p(false, false, 0.0, 0.0, 0.0),
                &cfg,
                4,
                true,
                16.67,
                |_| true,
            ) && i.is_new_press
            {
                fired.push(i.spell_index);
            }
            fired
        };

        // Path 1: hard-press A (North = 0) -> slide to B (East = 1) -> lift => only [0].
        assert_eq!(
            collect_new_presses(&[
                state_right_p(true, false, 0.0, -0.8, 0.95),
                state_right_p(true, false, 0.8, 0.0, 0.40),
                state_right_p(false, false, 0.0, 0.0, 0.0),
            ]),
            vec![0]
        );

        // Path 2: hard-press A -> slide to B -> back to A -> lift => only [0], and A's latched
        // full charge stays active across the lift.
        let mut sm = CastStateMachine::new();
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.95), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.8, 0.0, 0.40), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.40), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(false, false, 0.0, 0.0, 0.0), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press && i.is_charge_locked
        ));

        // Path 3: deliberate second hard press on another zone without lifting still works:
        // hard-press A -> slide to B -> ease off -> hard-press B -> lift => [0, 1] (no 3rd cast).
        assert_eq!(
            collect_new_presses(&[
                state_right_p(true, false, 0.0, -0.8, 0.95),
                state_right_p(true, false, 0.8, 0.0, 0.95),
                state_right_p(true, false, 0.8, 0.0, 0.30),
                state_right_p(true, false, 0.8, 0.0, 0.95),
                state_right_p(true, false, 0.8, 0.0, 0.30),
                state_right_p(false, false, 0.0, 0.0, 0.0),
            ]),
            vec![0, 1]
        );

        // Path 4: non-chargeable spell in TouchRelease — after the short pulse finishes,
        // same-zone pressure wobble must not bypass stage2_zone_consumed via fallback path.
        let mut sm_nc = CastStateMachine::new();
        assert!(matches!(
            sm_nc.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.95), &cfg, 4, true, 16.67, |_| false),
            CastAction::Inject(i) if i.spell_index == 0 && i.is_new_press && !i.is_charge_locked
        ));
        assert!(matches!(
            sm_nc.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| false),
            CastAction::Inject(i) if i.spell_index == 0 && !i.is_new_press
        ));
        assert_eq!(
            sm_nc.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| false),
            CastAction::None
        );
        // Same-zone re-squeeze after pulse ended must remain silent.
        assert_eq!(
            sm_nc.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.95), &cfg, 4, true, 16.67, |_| false),
            CastAction::None
        );
        // And lifting after staying or sliding must also remain silent.
        assert_eq!(
            sm_nc.step_with_timing(&state_right_p(false, false, 0.0, 0.0, 0.0), &cfg, 4, true, 16.67, |_| false),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn stage2_re_squeeze_during_click_lock_does_not_restart_and_deadzone_slide_fallback_starts_cast() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::Click,
            hard_press_charge_enabled: true,
            pressure_click_threshold: 0.45,
            charge_pressure_threshold: 0.85,
            full_charge_hold_ms: 1000,
            min_cast_pulse_frames: 2,
            ..Default::default()
        };

        // Click in the center deadzone (no spell), slide out to East (spell 1) while still clicked,
        // then squeeze past Stage 2 -> fallback path starts a latched full-charge cast cleanly.
        assert_eq!(
            sm.step_with_timing(&state_right_p(true, true, 0.0, 0.0, 0.60), &cfg, 4, true, 20.0, |_| true),
            CastAction::None
        );
        assert_eq!(
            sm.step_with_timing(&state_right_p(true, true, 0.8, 0.0, 0.60), &cfg, 4, true, 20.0, |_| true),
            CastAction::None
        );
        assert_eq!(
            sm.step_with_timing(&state_right_p(true, true, 0.8, 0.0, 0.95), &cfg, 4, true, 20.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                spell_index: 1,
                is_new_press: true,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );

        // Pressure dips below Stage 2 exit (0.82) while still clicked, then squeezes past Stage 2 again:
        // must keep holding smoothly without interrupting or re-emitting charge_lock_engaged.
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, true, 0.8, 0.0, 0.60), &cfg, 4, true, 20.0, |_| true),
            CastAction::Inject(i) if i.spell_index == 1 && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, true, 0.8, 0.0, 0.98), &cfg, 4, true, 20.0, |_| true),
            CastAction::Inject(i) if i.spell_index == 1 && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn zone_crossed_and_frame_haptic_selection_follow_event_edges_without_overlap() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig::default();

        // Resting in deadzone does not cross a zone.
        let _ = sm.step(&state_right(true, false, 0.0, 0.0), &cfg, 4, true);
        assert!(!sm.right.zone_crossed);

        // Moving into North crosses a zone once; staying stationary does not re-emit.
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 4, true);
        assert!(sm.right.zone_crossed);
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 4, true);
        assert!(!sm.right.zone_crossed);

        // Moving into center deadzone while still touching crosses; lifting off does not.
        let _ = sm.step(&state_right(true, false, 0.0, 0.0), &cfg, 4, true);
        assert!(sm.right.zone_crossed);
        let _ = sm.step(&state_right(true, false, 0.8, 0.0), &cfg, 4, true);
        assert!(sm.right.zone_crossed);
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &cfg, 4, true);
        assert!(!sm.right.zone_crossed);

        // While menus / F9 are open (`casting_enabled = false`), zone_crossed stays suppressed.
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 4, false);
        assert!(!sm.right.zone_crossed);

        // select_frame_haptic precedence: ChargeLock > CastClick > BlockedSoft > HoverTick.
        let stage1 = plain_intent(PadSide::Right, 0, true);
        let stage2_immediate = CastIntent {
            source_pad: PadSide::Right,
            spell_index: 0,
            is_new_press: true,
            is_charge_locked: true,
            charge_lock_engaged: true,
        };
        let stage2_escalate = CastIntent {
            source_pad: PadSide::Right,
            spell_index: 0,
            is_new_press: false,
            is_charge_locked: true,
            charge_lock_engaged: true,
        };
        let hold_frame = plain_intent(PadSide::Right, 0, false);

        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(stage1),
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: true,
                right_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::CastClick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(stage2_immediate),
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                right_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::ChargeLock))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(stage2_escalate),
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::ChargeLock))
        );
        // Active hold suppresses hover ticks so sliding mid-charge stays clean.
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(hold_frame),
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: true,
                right_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            None
        );
        // Missing catalyst or insufficient FP emits BlockedSoft on new press only.
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(stage1),
                cast_blocked: true,
                primary_pad: Some(PadSide::Right),
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::BlockedSoft))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(hold_frame),
                cast_blocked: true,
                primary_pad: Some(PadSide::Right),
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            None
        );
        // Hover ticks follow primary-pad precedence and honor toggles.
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: true,
                right_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::HoverTick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                primary_pad: Some(PadSide::Left),
                left_zone_crossed: true,
                right_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Left, HapticEvent::HoverTick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Left, HapticEvent::HoverTick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: true,
                right_zone_crossed: true,
                haptics_enabled: true,
                hover_ticks_enabled: false,
                ..Default::default()
            }),
            None
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(stage1),
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: true,
                right_zone_crossed: true,
                haptics_enabled: false,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            None
        );

        // TouchImmediate rapid slide during active pulse must stay silent on the 1-frame release
        // gap and emit only CastClick on the next frame (never HoverTick followed by CastClick).
        let mut imm_sm = CastStateMachine::new();
        let imm_cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            min_cast_pulse_frames: 4,
            ..Default::default()
        };
        let first = imm_sm.step(&state_right(true, false, 0.0, -0.8), &imm_cfg, 4, true);
        let first_intent = match first {
            CastAction::Inject(i) => Some(i),
            CastAction::None => None,
        };
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: first_intent,
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: imm_sm.left.zone_crossed,
                right_zone_crossed: imm_sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::CastClick))
        );
        // Slide immediately into East during active pulse -> 1-frame release gap, zero haptic.
        assert_eq!(
            imm_sm.step(&state_right(true, false, 0.8, 0.0), &imm_cfg, 4, true),
            CastAction::None
        );
        assert!(!imm_sm.right.zone_crossed);
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: imm_sm.left.zone_crossed,
                right_zone_crossed: imm_sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            None
        );
        // Next frame fires the requeued spell with a single CastClick.
        let second = imm_sm.step(&state_right(true, false, 0.8, 0.0), &imm_cfg, 4, true);
        let second_intent = match second {
            CastAction::Inject(i) => Some(i),
            CastAction::None => None,
        };
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: second_intent,
                cast_succeeded: true,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: imm_sm.left.zone_crossed,
                right_zone_crossed: imm_sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
                ..Default::default()
            }),
            Some((PadSide::Right, HapticEvent::CastClick))
        );
    }
}
