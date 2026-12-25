//! Touchpad samples, the touchpad-to-action state machine (spell cast, Quick Item use,
//! hardswap), and the slot-lock, Heavy Slot 2 and sprint/dodge controllers.

use serde::{Deserialize, Serialize};

use crate::roles::{
    HardswapHand, PadAssignment, PadCategory, PadFallback, PadSide, PerPad, TriggerMode,
    preferred_pad_for_category, priority_pad,
};
use crate::triton::{BackPaddles, HapticEvent};
use crate::wheels::{
    DEFAULT_HARDSWAP_MAX_WEAPONS, DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
    DEFAULT_PRIMARY_PAD_MAX_HARDSWAPS, DEFAULT_PRIMARY_PAD_MAX_SPELLS, MAX_HARDSWAP_WEAPONS,
    MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, PadWheel,
};
use crate::zones::{DEFAULT_CENTER_DEADZONE, MAX_CENTER_DEADZONE, resolve_zone};

/// Upper bound of normalized Triton trackpad pressure (`u16::MAX / 32768.0 ≈ 2.0`).
pub const MAX_PRESSURE: f32 = 2.0;

/// Default Stage 1 soft-press normalized pressure threshold in Click mode (`0.0` = hardware click bit only).
pub const DEFAULT_PRESSURE_CLICK_THRESHOLD: f32 = 0.20;

/// Default Stage 2 hard-press normalized pressure threshold (`0.05..=2.0`).
pub const DEFAULT_CHARGE_PRESSURE_THRESHOLD: f32 = 0.40;

/// Minimum configurable hold duration (milliseconds) for a Stage 2 latched full-charge cast.
pub const MIN_FULL_CHARGE_HOLD_MS: u32 = 300;

/// Maximum configurable hold duration (milliseconds) for a Stage 2 latched full-charge cast.
pub const MAX_FULL_CHARGE_HOLD_MS: u32 = 3500;

/// Default hold duration (milliseconds) for a Stage 2 latched full-charge cast when live cast
/// telemetry is unavailable (also the buffer window before a cast animation starts).
pub const DEFAULT_FULL_CHARGE_HOLD_MS: u32 = 1800;

/// Safety ceiling (milliseconds) for a dynamically tracked Stage 2 full-charge hold once the cast
/// animation has started, preventing a stuck latch if an animation never consumes FP or opens a
/// recovery cancel window.
pub const DYNAMIC_CHARGE_MAX_HOLD_MS: f32 = 6000.0;

/// Minimum elapsed cast-animation time (milliseconds) before a recovery cancel window can end a
/// single-phase 0-FP charge lock.
const MIN_RECOVERY_CANCEL_ELAPSED_MS: f32 = 300.0;

/// Backward `play_time` jump (seconds) that indicates the same `anim_id` restarted from the top.
const PLAY_TIME_RESTART_EPSILON_SECS: f32 = 0.05;

/// Minimum separation enforced between Stage 1 (`pressure_click_threshold`) and Stage 2
/// (`charge_pressure_threshold`) so Stage 2 never fires before Stage 1.
pub const MIN_STAGE2_PRESSURE_GAP: f32 = 0.05;

/// Post-cast grace window (ms) before restoring the active spell or Quick Item slot: Slot 1
/// under a slot lock, or the slot that was active before an `R2` Slot 2 cast. Set to 500 ms to
/// cover Elden Ring's ~350–450 ms roll/recovery input-buffer window; pressing the physical
/// cast or use button off-pad still restores at once on the same frame.
pub const SLOT_RESTORE_GRACE_MS: f32 = 500.0;

/// Release hysteresis on Stage 1 and Stage 2 pressure thresholds to avoid bouncing right at the edge.
const PRESSURE_HYSTERESIS: f32 = 0.03;

/// Per-frame delta-time cap (ms) so brief loading hitches do not prematurely exhaust a charge hold.
const MAX_STEP_DT_MS: f32 = 100.0;

/// `dt_ms` clamped into `0.0..=MAX_STEP_DT_MS`, or `0.0` when it is not finite.
fn sanitize_dt(dt_ms: f32) -> f32 {
    if dt_ms.is_finite() {
        dt_ms.clamp(0.0, MAX_STEP_DT_MS)
    } else {
        0.0
    }
}

/// `v` clamped to `>= 0.0`, or `0.0` when not finite.
fn sanitize_non_neg(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Counts a grace window down by a sanitized `dt_ms`, flooring at zero; true once it has run out.
fn count_down_grace(grace_ms: &mut f32, dt_ms: f32) -> bool {
    *grace_ms = (*grace_ms - dt_ms).max(0.0);
    *grace_ms <= 0.0
}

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
    /// Converts a Valve HID report's signed 16-bit pad coordinates (Y-up on hardware; the same
    /// encoding on Triton, SC1 and Steam Deck) and unsigned 16-bit pressure into screen-space
    /// `[-1.0, 1.0]` coordinates (Y-down).
    pub fn from_hid_raw(
        touched: bool,
        clicked: bool,
        raw_x: i16,
        raw_y: i16,
        raw_pressure: u16,
    ) -> Self {
        let x = (raw_x as f32 / 32768.0).clamp(-1.0, 1.0);
        let y = (-(raw_y as f32) / 32768.0).clamp(-1.0, 1.0);
        let pressure = (raw_pressure as f32 / 32768.0).clamp(0.0, MAX_PRESSURE);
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

/// Complete Steam Controller touchpad and rear-paddle state sampled in-process from HID.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TouchpadState {
    pub connected: bool,
    pub back_paddles: BackPaddles,
    /// Raw 32-bit button bitmask from the last HID state packet (for Live Diagnostics; low word
    /// `buttons_lo` on legacy Steam Deck reports where L4/R4 live in `buttons_hi`).
    pub raw_buttons: u32,
    pub pads: PerPad<PadSample>,
}

/// Pad roles and trigger/charge tuning read by the state machine.
///
/// The mod embeds this in its config file with `#[serde(flatten)]`, so every field name here is
/// a top-level TOML key of a saved `er-steamcontroller.toml`: renaming one needs a migration.
/// Bounded fields hold their documented range once [`StateConfig::sanitize`] has run; the layout
/// functions and the state machine rely on that instead of clamping again.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StateConfig {
    /// Functional role assigned to the Left Steam Controller trackpad (default: SpellOverflow).
    pub left_pad_assignment: PadAssignment,
    /// Functional role assigned to the Right Steam Controller trackpad (default: Spells).
    pub right_pad_assignment: PadAssignment,
    /// Fallback gamepad emulation for the Left trackpad when its assigned wheel is unavailable.
    pub left_pad_fallback: PadFallback,
    /// Fallback gamepad emulation for the Right trackpad when its assigned wheel is unavailable.
    pub right_pad_fallback: PadFallback,
    /// Maximum number of spells assigned to the primary Spells pad when a `SpellOverflow` pad
    /// is also assigned (`1..=12`); uncapped when no `SpellOverflow` pad is assigned. Default: 4.
    pub primary_pad_max_spells: usize,
    /// Maximum number of consumables assigned to the primary Consumables pad when a
    /// `ConsumableOverflow` pad is also assigned (`1..=10`); uncapped otherwise. Default: 4.
    pub primary_pad_max_consumables: usize,
    /// Target hand swapped by Hardswaps trackpads (`RightActive`, `LeftActive`, or `MatchPad`).
    pub hardswap_hand: HardswapHand,
    /// Total Order-of-Acquisition weapons pulled into the Hardswaps pool (`1..=10`). Default: 4.
    pub hardswap_max_weapons: usize,
    /// Maximum number of weapons assigned to the primary Hardswaps pad when a
    /// `HardswapOverflow` pad is also assigned (`1..=10`); uncapped up to `hardswap_max_weapons`
    /// otherwise. Default: 4.
    pub primary_pad_max_hardswaps: usize,
    /// How touchpad contact selects and/or activates slots (default: Click to cast/use, hold
    /// click to charge spells; `HoverOnly` switches the active slot for normal buttons).
    pub trigger_mode: TriggerMode,
    /// When true, lock Elden Ring's default active spell to Slot 1 (`compact_index == 0`) for
    /// shoulder-button casts and exclude Slot 1 from the trackpad wheel.
    pub lock_slot1_default_spell: bool,
    /// When true, lock Elden Ring's default active Quick Item to Slot 1 (`compact_index == 0`)
    /// for `UseItem` (`X`/Square) and exclude Slot 1 from the consumable trackpad wheel.
    pub lock_slot1_default_consumable: bool,
    /// When true, replace pure catalyst Heavy Attack (`R2`) with casting/charging Slot 2
    /// (`compact_index == 1`) and exclude Slot 2 from the trackpad wheel.
    pub catalyst_heavy_casts_slot2: bool,
    /// When true, rotate spell sectors clockwise by `(360 / N) / 2` degrees (e.g. 4 spells
    /// align to NE/SE/SW/NW corner quadrants).
    pub rotate_spell_zones_half_step: bool,
    /// When true, rotate consumable sectors clockwise by `(360 / N) / 2` degrees.
    pub rotate_consumable_zones_half_step: bool,
    /// When true, rotate hardswap weapon sectors clockwise by `(360 / N) / 2` degrees.
    pub rotate_hardswap_zones_half_step: bool,
    /// Normalized center deadzone radius (`0.0..=0.75`, settings slider `0.0..=0.65`).
    pub center_deadzone: f32,
    /// Angular hysteresis in degrees to prevent boundary flicker near diagonals.
    pub hysteresis_deg: f32,
    /// Optional Click-mode pressure threshold (0.0 = disabled, use hardware click bit only).
    /// Ignored in non-Click trigger modes, except by Hardswaps pads in `HoverOnly` (Click fallback).
    pub pressure_click_threshold: f32,
    /// When true, pressing harder past `charge_pressure_threshold` latches a full-charge cast
    /// on chargeable spells even if the thumb is lifted early.
    pub hard_press_charge_enabled: bool,
    /// Stage 2 normalized pressure threshold (`0.05..=2.0`), clamped strictly above
    /// `pressure_click_threshold` when soft-press is enabled in Click mode.
    pub charge_pressure_threshold: f32,
    /// Fallback hold duration (milliseconds) for Stage 2 latched full-charge casts when live cast
    /// telemetry is unavailable (`MIN_FULL_CHARGE_HOLD_MS..=MAX_FULL_CHARGE_HOLD_MS`).
    pub full_charge_hold_ms: u32,
    /// Minimum number of game ticks to hold the injected cast input after triggering.
    pub min_cast_pulse_frames: u8,
}

impl StateConfig {
    /// Clamps every bounded setting into its documented range. Run it on any config that came
    /// from outside (a loaded file, a settings-panel edit) before the config is used.
    ///
    /// `charge_pressure_threshold` is left as stored: its lower bound follows `trigger_mode` and
    /// `pressure_click_threshold`, so it is applied on read by
    /// [`Self::effective_charge_pressure_threshold`].
    pub fn sanitize(&mut self) {
        self.primary_pad_max_spells = self.primary_pad_max_spells.clamp(1, MAX_PRIMARY_PAD_SPELLS);
        self.primary_pad_max_consumables = self
            .primary_pad_max_consumables
            .clamp(1, MAX_PRIMARY_PAD_CONSUMABLES);
        self.hardswap_max_weapons = self.hardswap_max_weapons.clamp(1, MAX_HARDSWAP_WEAPONS);
        self.primary_pad_max_hardswaps = self
            .primary_pad_max_hardswaps
            .clamp(1, MAX_HARDSWAP_WEAPONS);
        // `clamp` passes NaN through; NaN already behaved as no deadzone, so store that.
        self.center_deadzone = if self.center_deadzone.is_nan() {
            0.0
        } else {
            self.center_deadzone.clamp(0.0, MAX_CENTER_DEADZONE)
        };
        self.full_charge_hold_ms = self
            .full_charge_hold_ms
            .clamp(MIN_FULL_CHARGE_HOLD_MS, MAX_FULL_CHARGE_HOLD_MS);
    }

    /// The two pad roles, indexed by side.
    pub fn assignments(&self) -> PerPad<PadAssignment> {
        PerPad {
            left: self.left_pad_assignment,
            right: self.right_pad_assignment,
        }
    }

    /// `side`'s role, for the settings panel to edit in place.
    pub fn assignment_mut(&mut self, side: PadSide) -> &mut PadAssignment {
        match side {
            PadSide::Left => &mut self.left_pad_assignment,
            PadSide::Right => &mut self.right_pad_assignment,
        }
    }

    /// The two pad fallbacks, indexed by side.
    pub fn fallbacks(&self) -> PerPad<PadFallback> {
        PerPad {
            left: self.left_pad_fallback,
            right: self.right_pad_fallback,
        }
    }

    /// `side`'s fallback binding, for the settings panel to edit in place.
    pub fn fallback_mut(&mut self, side: PadSide) -> &mut PadFallback {
        match side {
            PadSide::Left => &mut self.left_pad_fallback,
            PadSide::Right => &mut self.right_pad_fallback,
        }
    }

    pub fn has_category(&self, category: PadCategory) -> bool {
        self.left_pad_assignment.category() == Some(category)
            || self.right_pad_assignment.category() == Some(category)
    }

    pub fn has_overflow_for(&self, category: PadCategory) -> bool {
        let ovf = PadAssignment::overflow_for(category);
        self.left_pad_assignment == ovf || self.right_pad_assignment == ovf
    }

    /// Pad that wins same-frame trigger and hover-tick ties: a lone primary Left pad, else Right.
    pub fn priority_pad(&self) -> PadSide {
        priority_pad(self.assignments())
    }

    pub fn primary_spell_pad(&self) -> Option<PadSide> {
        preferred_pad_for_category(self.assignments(), PadCategory::Spells)
    }

    /// Returns the lower bound for Stage 2's pressure threshold.
    ///
    /// In [`TriggerMode::Click`] with a positive `pressure_click_threshold`, Stage 2 stays
    /// strictly above Stage 1 by `MIN_STAGE2_PRESSURE_GAP`; in non-Click modes, `pressure_click_threshold`
    /// does not trigger Stage 1 and therefore does not constrain Stage 2.
    pub fn min_charge_pressure_threshold(&self) -> f32 {
        if self.trigger_mode == TriggerMode::Click && self.pressure_click_threshold > 0.0 {
            (self.pressure_click_threshold + MIN_STAGE2_PRESSURE_GAP).min(MAX_PRESSURE)
        } else {
            MIN_STAGE2_PRESSURE_GAP
        }
    }

    /// Returns the effective Stage 2 pressure threshold, clamped into
    /// `[min_charge_pressure_threshold(), MAX_PRESSURE]`.
    pub fn effective_charge_pressure_threshold(&self) -> f32 {
        self.charge_pressure_threshold
            .clamp(self.min_charge_pressure_threshold(), MAX_PRESSURE)
    }
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            left_pad_assignment: PadAssignment::SpellOverflow,
            right_pad_assignment: PadAssignment::Spells,
            left_pad_fallback: PadFallback::None,
            right_pad_fallback: PadFallback::None,
            primary_pad_max_spells: DEFAULT_PRIMARY_PAD_MAX_SPELLS,
            primary_pad_max_consumables: DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
            hardswap_hand: HardswapHand::RightActive,
            hardswap_max_weapons: DEFAULT_HARDSWAP_MAX_WEAPONS,
            primary_pad_max_hardswaps: DEFAULT_PRIMARY_PAD_MAX_HARDSWAPS,
            trigger_mode: TriggerMode::Click,
            lock_slot1_default_spell: true,
            lock_slot1_default_consumable: true,
            catalyst_heavy_casts_slot2: true,
            rotate_spell_zones_half_step: false,
            rotate_consumable_zones_half_step: false,
            rotate_hardswap_zones_half_step: false,
            center_deadzone: DEFAULT_CENTER_DEADZONE,
            hysteresis_deg: 6.0,
            pressure_click_threshold: DEFAULT_PRESSURE_CLICK_THRESHOLD,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: DEFAULT_CHARGE_PRESSURE_THRESHOLD,
            full_charge_hold_ms: DEFAULT_FULL_CHARGE_HOLD_MS,
            min_cast_pulse_frames: 4,
        }
    }
}

/// Target item activated or hovered by a trackpad zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadActionTarget {
    /// Compacted attuned spell index (`0..attuned_spell_count`).
    Spell(usize),
    /// Compacted equipped Quick Item index (`0..equipped_consumable_count`).
    Consumable(usize),
    /// Compacted Order-of-Acquisition weapon index (`0..hardswap_weapon_count`) plus target hand.
    Hardswap {
        weapon_index: usize,
        is_right_hand: bool,
    },
}

impl PadActionTarget {
    /// The compacted index into the target's own list (spells, Quick Items or hardswap weapons).
    pub fn index(self) -> usize {
        match self {
            PadActionTarget::Spell(index)
            | PadActionTarget::Consumable(index)
            | PadActionTarget::Hardswap {
                weapon_index: index,
                ..
            } => index,
        }
    }

    pub fn category(self) -> PadCategory {
        match self {
            PadActionTarget::Spell(_) => PadCategory::Spells,
            PadActionTarget::Consumable(_) => PadCategory::Consumables,
            PadActionTarget::Hardswap { .. } => PadCategory::Hardswaps,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PadRuntimeState {
    pub sample: PadSample,
    pub hovered_zone: Option<usize>,
    pub hovered_target: Option<PadActionTarget>,
    pub effective_clicked: bool,
    /// True while Stage 2 (hard-press charge threshold) is currently exceeded on this pad.
    pub effective_charge_pressed: bool,
    /// True only on a frame where an active touch crossed a zone or center-deadzone boundary
    /// while actions are enabled (used for optional hover-tick haptics).
    pub zone_crossed: bool,
    prev_armed_target: Option<PadActionTarget>,
    /// True once a Stage 2 hard press fired during the current touch contact in `TouchRelease`
    /// mode; cleared only on lift (`!sample.touched`) so sliding across zones before lifting
    /// never triggers a duplicate release cast.
    touch_release_lift_consumed: bool,
    /// True once a Stage 2 hard press fired in the current zone in `TouchRelease` mode;
    /// cleared on lift or zone change so same-zone pressure wobble cannot re-trigger while a
    /// deliberate hard press on another zone without lifting still works.
    touch_release_stage2_zone_consumed: bool,
    /// True after a pad transitions from no wheel (`None`, e.g. Disabled or fallback active)
    /// while still touched; cleared only on lift (`!sample.touched`) so availability handoff
    /// back to a wheel never triggers an accidental cast or hover.
    suppressed_until_lift: bool,
}

/// Inputs to [`select_frame_haptic`] for a single game tick.
#[derive(Debug, Clone, Copy)]
pub struct FrameHapticInput {
    pub intent: Option<CastIntent>,
    pub cast_succeeded: bool,
    pub cast_blocked: bool,
    /// Pad whose hover tick or fallback D-pad click wins when both pads fire on the same frame.
    pub primary_pad: PadSide,
    /// Per-pad flag: `true` on frames where a D-pad fallback press (or long-hold) fires.
    pub fallback_dpad_pressed: PerPad<bool>,
    pub zone_crossed: PerPad<bool>,
    pub haptics_enabled: bool,
    pub hover_ticks_enabled: bool,
}

/// Selects at most one `(pad, HapticEvent)` cue for a game frame so cast clicks, Stage 2
/// charge locks, blocked-cast cues, fallback D-pad clicks, and zone-crossing ticks never
/// double-fire or overlap.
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
    }

    if let Some(pad) = [input.primary_pad, input.primary_pad.other()]
        .into_iter()
        .find(|&pad| input.fallback_dpad_pressed[pad])
    {
        return Some((pad, HapticEvent::CastClick));
    }

    if input.intent.is_some() || !input.hover_ticks_enabled {
        return None;
    }

    [input.primary_pad, input.primary_pad.other()]
        .into_iter()
        .find(|&pad| input.zone_crossed[pad])
        .map(|pad| (pad, HapticEvent::HoverTick))
}

/// Active cast, item-use, or hardswap command emitted by [`CastStateMachine::step`] on each game
/// frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CastIntent {
    pub source_pad: PadSide,
    pub target: PadActionTarget,
    pub is_new_press: bool,
    /// True while this cast is latched into a Stage 2 full-charge hold (spells only).
    pub is_charge_locked: bool,
    /// True only on the single frame that Stage 2 full-charge lock engages (either on an
    /// immediate hard press or when escalating mid-cast from Stage 1 to Stage 2).
    pub charge_lock_engaged: bool,
}

/// Live player cast animation and FP telemetry read on each in-game frame so Stage 2 full-charge
/// holds release dynamically when each spell actually fires (handling slow spells, Dexterity cast
/// speed scaling, Cerulean Hidden Tear, and stagger interruptions).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ChargeAnimSnapshot {
    pub current_fp: u32,
    pub anim_id: i32,
    pub play_time: f32,
    pub anim_length: f32,
    pub stay_state: bool,
    pub recovery_cancel_open: bool,
}

/// What [`CastStateMachine::step`] reads on one game frame.
#[derive(Debug, Clone, Copy)]
pub struct StepInput<'a> {
    /// Ordered HID touchpad samples observed since the previous game frame. An empty slice is
    /// treated as disconnected.
    pub samples: &'a [TouchpadState],
    pub cfg: &'a StateConfig,
    /// This frame's wheels: [`plan_wheels`](crate::wheels::plan_wheels) for the same `cfg`.
    pub wheels: &'a PerPad<Option<PadWheel>>,
    /// False while a menu or the settings panel keeps the pads from acting: hover is still
    /// tracked, nothing is cast.
    pub actions_enabled: bool,
    /// Real time since the previous frame.
    pub dt_ms: f32,
    /// Optional live player animation and FP snapshot for dynamic Stage 2 charge completion.
    /// `None` falls back to `cfg.full_charge_hold_ms`.
    pub charge_telemetry: Option<ChargeAnimSnapshot>,
}

#[derive(Debug, Clone, Copy)]
struct PendingCast {
    source_pad: PadSide,
    target: PadActionTarget,
    hold_while_clicked: bool,
    wants_charge_lock: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct PadUpdate {
    trigger: Option<PendingCast>,
    stage2_rising: bool,
    stage2_target: Option<PadActionTarget>,
}

/// Aggregated gesture transitions collected while ingesting one frame's ordered HID samples.
#[derive(Debug, Default)]
struct SampledFrame {
    connected: bool,
    trigger: Option<PendingCast>,
    stage2_rising: PerPad<bool>,
    stage2_target: PerPad<Option<PadActionTarget>>,
    zone_crossed: PerPad<bool>,
    pad_released: PerPad<bool>,
}

/// Inputs for [`Slot1LockController::step`] on a single game tick, for one category: spells
/// (with the physical cast button) or Quick Items (with `UseItem`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Slot1LockInput {
    pub lock_enabled: bool,
    pub trigger_mode: TriggerMode,
    pub slot_count: usize,
    pub allow_update: bool,
    pub cast_active: bool,
    pub hovered_slot: Option<usize>,
    pub hover_edge_slot: Option<usize>,
    pub physical_button_held: bool,
    pub dt_ms: f32,
}

/// Manages one category's active-slot selection (`EquipMagicData.selected_slot` or
/// `EquipItemData.selected_quick_slot`) across `HoverOnly` edge transitions and
/// `lock_slot1_default_spell` / `lock_slot1_default_consumable` pinning with buffer-safe
/// restoration.
#[derive(Debug, Default)]
pub struct Slot1LockController {
    restore_grace_ms: f32,
    last_hovered_slot: Option<usize>,
    hold_through_lift: bool,
    post_cast_grace: bool,
    deferred_hover_slot: Option<usize>,
}

impl Slot1LockController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns `Some(compact_slot_index)` when Elden Ring's active slot
    /// (`EquipMagicData.selected_slot` for Spells or `EquipItemData.selected_quick_slot`
    /// for Quick Items) should be set to that compacted entry on this frame, or `None` to
    /// leave it untouched.
    pub fn step(&mut self, input: Slot1LockInput) -> Option<usize> {
        let dt_ms = sanitize_dt(input.dt_ms);

        if !input.allow_update || input.slot_count == 0 {
            self.reset();
            return None;
        }

        if !input.lock_enabled {
            if input.cast_active {
                if let Some(edge) = input.hover_edge_slot {
                    self.deferred_hover_slot = Some(edge);
                }
                return None;
            }
            let deferred = self.deferred_hover_slot.take();
            self.reset();
            return input.hover_edge_slot.or(deferred);
        }

        self.deferred_hover_slot = None;

        if input.cast_active {
            self.restore_grace_ms = SLOT_RESTORE_GRACE_MS;
            self.post_cast_grace = true;
            self.hold_through_lift = false;
            return None;
        }

        if input.trigger_mode == TriggerMode::HoverOnly {
            if let Some(slot_idx) = input.hovered_slot {
                let hover_changed = Some(slot_idx) != self.last_hovered_slot;
                if self.post_cast_grace && !hover_changed && !input.physical_button_held {
                    // Thumb stayed stationary on the pre-cast slot while an R2/touchpad action
                    // finished: preserve that slot across the roll/recovery buffer window.
                    if !count_down_grace(&mut self.restore_grace_ms, dt_ms) {
                        return None;
                    }
                }
                self.post_cast_grace = false;
                if hover_changed && !input.physical_button_held {
                    self.restore_grace_ms = 0.0;
                }
                self.last_hovered_slot = Some(slot_idx);
                self.hold_through_lift = input.physical_button_held;
                if input.physical_button_held {
                    self.restore_grace_ms = SLOT_RESTORE_GRACE_MS;
                } else {
                    count_down_grace(&mut self.restore_grace_ms, dt_ms);
                }
                return Some(slot_idx);
            }

            self.last_hovered_slot = None;
            self.post_cast_grace = false;
            if input.physical_button_held {
                if self.hold_through_lift {
                    // Player lifted finger off the trackpad while continuously holding the same
                    // cast/use button press from hover: keep that slot selected until release.
                    self.restore_grace_ms = SLOT_RESTORE_GRACE_MS;
                    return None;
                }
                // Fresh cast/use button press while not hovering any slot: always use Slot 1.
                self.restore_grace_ms = 0.0;
                return Some(0);
            }
            self.hold_through_lift = false;
            if !count_down_grace(&mut self.restore_grace_ms, dt_ms) {
                return None;
            }
            return Some(0);
        }

        // Touchpad cast modes (`Click`, `TouchRelease`, `TouchImmediate`) with Slot 1 locked:
        // keep Slot 1 pinned while idle, honor immediate physical cast/use presses, and otherwise
        // preserve the touchpad-triggered slot across the post-cast buffer grace window.
        self.last_hovered_slot = None;
        self.hold_through_lift = false;
        self.post_cast_grace = false;
        if input.physical_button_held {
            self.restore_grace_ms = 0.0;
            return Some(0);
        }
        if !count_down_grace(&mut self.restore_grace_ms, dt_ms) {
            return None;
        }
        Some(0)
    }
}

/// Inputs for [`HeavySlot2Controller::step`] on a single game tick.
#[derive(Debug, Clone, Copy, Default)]
pub struct HeavySlot2Input {
    pub enabled: bool,
    pub allow_update: bool,
    pub attuned_spell_count: usize,
    /// True when the active `R2`-hand weapon is a pure catalyst and a matching cast button
    /// exists for Slot 2 (`resolve_heavy_slot2_cast_button(...).is_some()`).
    pub eligible: bool,
    /// True when physical `UserInputKey::StrongAttack` (`R2`) is currently held.
    pub physical_strong_attack: bool,
    /// True when an active catalyst cast button (`R1`/`L1`) is physically held.
    pub physical_cast_held: bool,
    /// True when a touchpad cast is actively injecting this frame.
    pub touchpad_cast_active: bool,
    /// True when an external selector (e.g. `HoverOnly` edge) is taking over `selected_slot`.
    pub external_slot_override: bool,
    /// True when `lock_slot1_default_spell` is enabled (`Slot1LockController` owns restoration).
    pub lock_slot1_enabled: bool,
    /// Current `EquipMagicData.selected_slot` (raw slot index) before this tick's updates.
    pub current_raw_slot: i32,
    /// Raw slot index of Attuned Spell Slot 2 (`attuned_spells[1].raw_slot_index as i32`).
    pub slot2_raw_slot: i32,
    /// Minimum injection pulse frames for quick `R2` taps.
    pub min_pulse_frames: u8,
    pub dt_ms: f32,
}

/// Output actions emitted by [`HeavySlot2Controller::step`] for a single game tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HeavySlot2Action {
    /// Suppress `UserInputKey::StrongAttack` (`R2`) in `CSInGamePad` on this frame.
    pub suppress_strong_attack: bool,
    /// Select Slot 2 (`compact_index == 1`) and inject the resolved catalyst cast button.
    pub cast_slot2: bool,
    /// True on the rising frame of a new `R2` -> Slot 2 cast (for logging).
    pub cast_started: bool,
    /// Optional raw slot index to restore after `R2` releases when `lock_slot1_default_spell` is off.
    pub restore_raw_slot: Option<i32>,
}

/// Manages replacing pure-catalyst Heavy Attack (`R2`) with casting & charging Attuned Spell
/// Slot 2, including buffer-safe previous-slot restoration when `lock_slot1_default_spell` is off.
#[derive(Debug, Default)]
pub struct HeavySlot2Controller {
    active: bool,
    remaining_min_frames: u8,
    prev_physical_strong_attack: bool,
    suppress_until_release: bool,
    saved_raw_slot: Option<i32>,
    restore_grace_ms: f32,
}

impl HeavySlot2Controller {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn step(&mut self, input: HeavySlot2Input) -> HeavySlot2Action {
        let dt_ms = sanitize_dt(input.dt_ms);
        let prev_r2 = self.prev_physical_strong_attack;

        if !input.enabled || !input.allow_update || input.attuned_spell_count < 2 {
            self.reset();
            self.prev_physical_strong_attack = input.physical_strong_attack;
            return HeavySlot2Action::default();
        }
        self.prev_physical_strong_attack = input.physical_strong_attack;

        if !input.physical_strong_attack {
            self.suppress_until_release = false;
        }

        if !input.eligible {
            self.active = false;
            self.remaining_min_frames = 0;
            self.suppress_until_release = false;
        }

        if input.touchpad_cast_active {
            // Touchpad cast takes priority; suppress R2 until release if an R2 hold was
            // interrupted or started during the touchpad cast so the catalyst never bonks.
            if input.eligible && input.physical_strong_attack && !prev_r2 {
                self.suppress_until_release = true;
            }
            self.active = false;
            self.remaining_min_frames = 0;
            self.saved_raw_slot = None;
            self.restore_grace_ms = 0.0;
            return HeavySlot2Action {
                suppress_strong_attack: self.suppress_until_release && input.physical_strong_attack,
                ..Default::default()
            };
        }

        let r2_rising = input.physical_strong_attack && !prev_r2;

        if input.eligible && !self.active && r2_rising {
            if input.external_slot_override || input.lock_slot1_enabled {
                self.saved_raw_slot = None;
            } else if self.saved_raw_slot.is_none()
                && input.current_raw_slot != input.slot2_raw_slot
            {
                self.saved_raw_slot = Some(input.current_raw_slot);
            }
            self.active = true;
            self.suppress_until_release = true;
            self.remaining_min_frames = input.min_pulse_frames.saturating_sub(1);
            self.restore_grace_ms = SLOT_RESTORE_GRACE_MS;
            return HeavySlot2Action {
                suppress_strong_attack: true,
                cast_slot2: true,
                cast_started: true,
                restore_raw_slot: None,
            };
        }

        if self.active && input.eligible {
            if input.external_slot_override {
                self.saved_raw_slot = None;
            }
            if input.physical_strong_attack {
                if r2_rising {
                    self.remaining_min_frames = input.min_pulse_frames.saturating_sub(1);
                } else {
                    self.remaining_min_frames = self.remaining_min_frames.saturating_sub(1);
                }
                self.restore_grace_ms = SLOT_RESTORE_GRACE_MS;
                return HeavySlot2Action {
                    suppress_strong_attack: true,
                    cast_slot2: true,
                    cast_started: r2_rising,
                    restore_raw_slot: None,
                };
            }
            if self.remaining_min_frames > 0 {
                self.remaining_min_frames -= 1;
                self.restore_grace_ms = SLOT_RESTORE_GRACE_MS;
                return HeavySlot2Action {
                    suppress_strong_attack: false,
                    cast_slot2: true,
                    cast_started: false,
                    restore_raw_slot: None,
                };
            }
            self.active = false;
        }

        // Not actively casting Slot 2: restore the previous slot after buffer grace when
        // `lock_slot1_default_spell` is off (`Slot1LockController` owns restoration when on).
        let suppress = self.suppress_until_release && input.physical_strong_attack;
        if input.lock_slot1_enabled {
            self.saved_raw_slot = None;
            self.restore_grace_ms = 0.0;
            return HeavySlot2Action {
                suppress_strong_attack: suppress,
                ..Default::default()
            };
        }

        let mut restore_raw_slot = None;
        if self.saved_raw_slot.is_some() {
            if input.external_slot_override || input.current_raw_slot != input.slot2_raw_slot {
                self.saved_raw_slot = None;
                self.restore_grace_ms = 0.0;
            } else if input.physical_cast_held {
                self.restore_grace_ms = 0.0;
                restore_raw_slot = self.saved_raw_slot.take();
            } else if count_down_grace(&mut self.restore_grace_ms, dt_ms) {
                restore_raw_slot = self.saved_raw_slot.take();
            }
        }

        HeavySlot2Action {
            suppress_strong_attack: suppress,
            cast_slot2: false,
            cast_started: false,
            restore_raw_slot,
        }
    }
}

/// Hover-to-select tracking for one category's wheels (Spells or Consumables).
#[derive(Debug, Default)]
struct HoverTrack {
    /// The hovered compacted index as of the previous connected frame.
    prev: Option<usize>,
    /// The index to select this frame: `HoverOnly`, on the frame the hover changes.
    select: Option<usize>,
    /// The hovered index while actions are enabled.
    active: Option<usize>,
}

impl HoverTrack {
    /// Starts a frame with nothing hovered or selected; `prev` carries over.
    fn begin_frame(&mut self) {
        self.select = None;
        self.active = None;
    }

    /// Records this frame's hover `candidate`. `prev` follows it while actions are disabled
    /// too (menus, settings), so a thumb that stayed put is not an edge when they come back.
    fn track(&mut self, candidate: Option<usize>, actions_enabled: bool, hover_selects: bool) {
        if actions_enabled {
            self.active = candidate;
            if hover_selects && candidate != self.prev {
                self.select = candidate;
            }
        }
        self.prev = candidate;
    }
}

#[derive(Debug, Default)]
pub struct CastStateMachine {
    pub pads: PerPad<PadRuntimeState>,
    active_cast: Option<ActiveCast>,
    pending_cast: Option<PendingCast>,
    spell_hover: HoverTrack,
    consumable_hover: HoverTrack,
}

#[derive(Debug, Clone, Copy, Default)]
struct ChargeProgressTracker {
    has_telemetry: bool,
    ready_for_cast_start: bool,
    start_anim_id: i32,
    start_play_time: f32,
    start_stay_state: bool,
    cast_anim_seen: bool,
    phase_anim_id: i32,
    phase_count: u8,
    peak_fp: u32,
    seen_cancel_closed: bool,
    cast_anim_elapsed_ms: f32,
    completed: bool,
    progress: f32,
}

impl ChargeProgressTracker {
    fn new(telemetry: Option<ChargeAnimSnapshot>) -> Self {
        match telemetry {
            Some(snap) => Self {
                has_telemetry: true,
                ready_for_cast_start: snap.stay_state
                    || snap.anim_id <= 0
                    || snap.recovery_cancel_open,
                start_anim_id: snap.anim_id,
                start_play_time: sanitize_non_neg(snap.play_time),
                start_stay_state: snap.stay_state,
                peak_fp: snap.current_fp,
                ..Self::default()
            },
            None => Self::default(),
        }
    }

    fn observe(&mut self, snap: ChargeAnimSnapshot, dt_ms: f32, fallback_target_ms: f32) {
        self.has_telemetry = true;
        let play_time = sanitize_non_neg(snap.play_time);
        let anim_length = sanitize_non_neg(snap.anim_length);

        if !self.cast_anim_seen {
            if snap.stay_state || snap.anim_id <= 0 {
                // Idle (or finished a preceding buffered animation into idle): ready for the next
                // non-stay animation to be recognized as the cast.
                self.ready_for_cast_start = true;
                self.start_stay_state = true;
                self.start_anim_id = 0;
                self.start_play_time = 0.0;
                self.peak_fp = snap.current_fp;
            } else if !self.ready_for_cast_start {
                // Still inside an uncancelable phase of a preceding action (e.g. switching spells
                // mid-startup/mid-charge): follow that action across its own phase transitions and
                // FP drop until its cancel window opens so we do not mistake its firing for the
                // new spell starting.
                self.start_anim_id = snap.anim_id;
                self.start_play_time = play_time;
                self.peak_fp = snap.current_fp;
                if snap.recovery_cancel_open {
                    self.ready_for_cast_start = true;
                }
            } else if self.start_stay_state
                || snap.anim_id != self.start_anim_id
                || play_time + PLAY_TIME_RESTART_EPSILON_SECS < self.start_play_time
            {
                self.cast_anim_seen = true;
                self.phase_anim_id = snap.anim_id;
                self.phase_count = 1;
                self.peak_fp = snap.current_fp;
                self.seen_cancel_closed = !snap.recovery_cancel_open;
                self.cast_anim_elapsed_ms = 0.0;
            } else {
                // Still inside the preceding animation's recovery while this cast is buffered;
                // keep updating its play_time so a fresh restart of the same anim_id is detected.
                self.start_play_time = self.start_play_time.max(play_time);
                self.peak_fp = snap.current_fp;
            }
            if !self.cast_anim_seen {
                if fallback_target_ms > 0.0 {
                    let est = (dt_ms / fallback_target_ms).max(0.0);
                    self.progress = (self.progress + est * 0.25).min(0.25);
                }
                return;
            }
        } else {
            self.cast_anim_elapsed_ms += dt_ms;
        }

        if self.completed {
            self.progress = 1.0;
            return;
        }

        // Cast exited (finished or interrupted back to idle).
        if snap.stay_state || snap.anim_id <= 0 {
            self.completed = true;
            self.progress = 1.0;
            return;
        }

        // Entered the next animation phase (e.g. startup `...45000` -> charge+fire `...45010`).
        if snap.anim_id != self.phase_anim_id {
            self.phase_anim_id = snap.anim_id;
            self.phase_count = self.phase_count.saturating_add(1);
        }

        if !snap.recovery_cancel_open {
            self.seen_cancel_closed = true;
        }

        // Primary completion: Elden Ring deducts FP on the exact firing frame of a charged spell
        // (never during startup or charge). Tracking `peak_fp` upward ensures FP regeneration
        // (Blessed Blue Dew Talisman, Ancestral Spirit's Horn) never causes a false early release.
        if snap.current_fp < self.peak_fp {
            self.completed = true;
            self.progress = 1.0;
            return;
        }
        self.peak_fp = self.peak_fp.max(snap.current_fp);

        // Secondary completion: for 0-FP spells or Cerulean Hidden Tear (infinite FP), release as
        // soon as the post-fire recovery cancel window opens.
        if self.seen_cancel_closed
            && snap.recovery_cancel_open
            && (self.phase_count >= 2
                || self.cast_anim_elapsed_ms >= MIN_RECOVERY_CANCEL_ELAPSED_MS)
        {
            self.completed = true;
            self.progress = 1.0;
            return;
        }

        let max_hold_ms = fallback_target_ms.max(DYNAMIC_CHARGE_MAX_HOLD_MS);
        if self.cast_anim_elapsed_ms >= max_hold_ms {
            self.completed = true;
            self.progress = 1.0;
            return;
        }

        // Monotonic progress estimate for the overlay charge ring.
        let est = if self.phase_count <= 1 {
            let denom = anim_length.max(0.5);
            0.35 * (play_time / denom).clamp(0.0, 1.0)
        } else {
            let denom = (anim_length * 0.5).max(1.0);
            0.35 + 0.65 * (play_time / denom).clamp(0.0, 1.0)
        };
        self.progress = self.progress.max(est).clamp(0.0, 1.0);
    }

    fn is_expired(&self, elapsed_ms: f32, fallback_target_ms: f32) -> bool {
        if self.has_telemetry && self.cast_anim_seen {
            self.completed
                || self.cast_anim_elapsed_ms >= fallback_target_ms.max(DYNAMIC_CHARGE_MAX_HOLD_MS)
        } else {
            elapsed_ms >= fallback_target_ms
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveCast {
    source_pad: PadSide,
    target: PadActionTarget,
    remaining_min_frames: u8,
    hold_while_clicked: bool,
    emitted_first_frame: bool,
    elapsed_ms: f32,
    charge_locked: bool,
    charge_hold_target_ms: f32,
    emitted_charge_lock: bool,
    charge_tracker: ChargeProgressTracker,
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
    /// frame when [`TriggerMode::HoverOnly`] is active and the hovered spell just changed.
    pub fn hover_select_spell(&self) -> Option<usize> {
        self.spell_hover.select
    }

    /// Returns the currently hovered compacted spell index (respecting primary-pad precedence)
    /// when polling is enabled and a controller is connected, or `None` when resting in the
    /// center deadzone or lifted off the pads.
    pub fn active_hover_spell(&self) -> Option<usize> {
        self.spell_hover.active
    }

    /// Returns a compacted Quick Item index to select as Elden Ring's active Quick Item on this
    /// frame when [`TriggerMode::HoverOnly`] is active and the hovered consumable just changed.
    pub fn hover_select_consumable(&self) -> Option<usize> {
        self.consumable_hover.select
    }

    /// Returns the currently hovered compacted Quick Item index (respecting primary-pad precedence)
    /// when polling is enabled and a controller is connected.
    pub fn active_hover_consumable(&self) -> Option<usize> {
        self.consumable_hover.active
    }

    /// The pad whose cast is latched into a Stage 2 full-charge hold, if any.
    pub fn charge_locked_pad(&self) -> Option<PadSide> {
        self.active_cast
            .filter(|a| a.charge_locked)
            .map(|a| a.source_pad)
    }

    /// Progress (`0.0..=1.0`) of an active Stage 2 full-charge hold, if one is engaged.
    pub fn active_charge_progress(&self) -> f32 {
        match self.active_cast {
            Some(a) if a.charge_locked => {
                if a.charge_tracker.has_telemetry {
                    a.charge_tracker.progress
                } else if a.charge_hold_target_ms > 0.0 {
                    (a.elapsed_ms / a.charge_hold_target_ms).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
            _ => 0.0,
        }
    }

    /// Advances the unified multi-category (Spells, Consumables, and Hardswaps) state machine by
    /// one game frame. Sample ingestion runs across all ordered HID transitions in
    /// `frame.samples`, then pulse timing and active-cast advancement run once for the frame.
    /// `is_chargeable` tells whether the spell at a compacted index can be charged right now.
    /// Returns the action to inject on this frame, if any.
    pub fn step<F>(&mut self, frame: StepInput<'_>, is_chargeable: F) -> Option<CastIntent>
    where
        F: Fn(usize) -> bool,
    {
        let sampled = self.ingest_samples(
            frame.samples,
            frame.cfg,
            frame.wheels,
            frame.actions_enabled,
        );
        self.advance_frame(
            sampled,
            frame.cfg,
            frame.actions_enabled,
            frame.dt_ms,
            frame.charge_telemetry,
            is_chargeable,
        )
    }

    /// Ingests every ordered HID sample delivered since the previous game frame, updating per-pad
    /// runtime state, hover tracking, and any gesture triggers or Stage 2 rising edges.
    fn ingest_samples(
        &mut self,
        samples: &[TouchpadState],
        cfg: &StateConfig,
        wheels: &PerPad<Option<PadWheel>>,
        actions_enabled: bool,
    ) -> SampledFrame {
        self.spell_hover.begin_frame();
        self.consumable_hover.begin_frame();

        if samples.is_empty() {
            self.pads = PerPad::default();
            self.cancel_active_cast();
            return SampledFrame::default();
        }

        let hover_selects = !cfg.trigger_mode.casts_from_touchpad();
        let priority = cfg.priority_pad();
        let by_priority = [priority, priority.other()];
        let mut sampled = SampledFrame::default();

        for &input in samples {
            if !input.connected {
                self.pads = PerPad::default();
                self.cancel_active_cast();
                self.spell_hover.begin_frame();
                self.consumable_hover.begin_frame();
                sampled = SampledFrame::default();
                continue;
            }

            sampled.connected = true;
            let updates = PerPad::from_fn(|side| {
                Self::update_pad(
                    &mut self.pads[side],
                    side,
                    input.pads[side],
                    cfg,
                    wheels[side].as_ref(),
                    actions_enabled,
                )
            });

            let spell_hover = self.category_hover_candidate(cfg, PadCategory::Spells);
            self.spell_hover
                .track(spell_hover, actions_enabled, hover_selects);
            let consumable_hover = self.category_hover_candidate(cfg, PadCategory::Consumables);
            self.consumable_hover
                .track(consumable_hover, actions_enabled, hover_selects);

            if let Some(trig) = by_priority
                .into_iter()
                .find_map(|side| updates[side].trigger)
            {
                sampled.trigger = Some(trig);
            }

            for side in PadSide::BOTH {
                sampled.zone_crossed[side] |= self.pads[side].zone_crossed;
                sampled.pad_released[side] |= !self.pads[side].effective_clicked;
                if updates[side].stage2_rising {
                    sampled.stage2_rising[side] = true;
                    sampled.stage2_target[side] = updates[side].stage2_target;
                    if let Some(trig) = sampled.trigger.as_mut()
                        && trig.source_pad == side
                        && updates[side].stage2_target == Some(trig.target)
                    {
                        trig.wants_charge_lock = true;
                    }
                }
            }
        }

        for side in PadSide::BOTH {
            self.pads[side].zone_crossed = sampled.zone_crossed[side];
        }

        sampled
    }

    /// Runs the once-per-game-frame cast selection, release-gap requeuing, charge-lock timing,
    /// and minimum pulse countdown over the aggregated `sampled` transitions.
    fn advance_frame<F>(
        &mut self,
        sampled: SampledFrame,
        cfg: &StateConfig,
        actions_enabled: bool,
        dt_ms: f32,
        charge_telemetry: Option<ChargeAnimSnapshot>,
        is_chargeable: F,
    ) -> Option<CastIntent>
    where
        F: Fn(usize) -> bool,
    {
        let dt_ms = sanitize_dt(dt_ms);
        let charge_target_ms = cfg.full_charge_hold_ms as f32;

        if !sampled.connected {
            return None;
        }

        if !actions_enabled {
            self.cancel_active_cast();
            return None;
        }

        let hover_selects = !cfg.trigger_mode.casts_from_touchpad();
        if hover_selects {
            // Spells & Consumables use hover-to-select in HoverOnly mode, while Hardswaps pads
            // continue executing on Click (soft-press / hardware click) below.
            if self
                .active_cast
                .is_some_and(|a| a.target.category() != PadCategory::Hardswaps)
            {
                self.active_cast = None;
            }
            if self
                .pending_cast
                .is_some_and(|p| p.target.category() != PadCategory::Hardswaps)
            {
                self.pending_cast = None;
            }
        }

        let priority = cfg.priority_pad();
        let by_priority = [priority, priority.other()];
        let pending = self.pending_cast.take();
        // With no cast active, a Stage 2 rising edge also starts a spell cast (e.g. thumb clicked
        // in the deadzone, slid into a zone, then pressed past Stage 2, or pressed Stage 2 after a
        // TouchImmediate pulse ended).
        let stage2_start = by_priority
            .into_iter()
            .find_map(|side| {
                sampled.stage2_target[side]
                    .filter(|_| sampled.stage2_rising[side])
                    .map(|t| (side, t))
            })
            .filter(|&(_, target)| {
                self.active_cast.is_none() && matches!(target, PadActionTarget::Spell(_))
            })
            .map(|(source_pad, target)| PendingCast {
                source_pad,
                target,
                hold_while_clicked: cfg.trigger_mode == TriggerMode::Click,
                wants_charge_lock: true,
            });
        let new_trigger = sampled.trigger.or(pending).or(stage2_start);

        if let Some(trig) = new_trigger {
            if self.active_cast.is_some() {
                self.active_cast = None;
                self.pending_cast = Some(trig);
                // The requeued action will emit its CastClick/ChargeLock on the next frame;
                // suppress HoverTick on this release-gap frame so the two cues never double-fire.
                self.pads.left.zone_crossed = false;
                self.pads.right.zone_crossed = false;
                return None;
            }
            let lock = match trig.target {
                PadActionTarget::Spell(idx) => trig.wants_charge_lock && is_chargeable(idx),
                PadActionTarget::Consumable(_) | PadActionTarget::Hardswap { .. } => false,
            };
            self.active_cast = Some(ActiveCast {
                source_pad: trig.source_pad,
                target: trig.target,
                remaining_min_frames: cfg.min_cast_pulse_frames.max(1),
                hold_while_clicked: trig.hold_while_clicked,
                emitted_first_frame: false,
                elapsed_ms: 0.0,
                charge_locked: lock,
                charge_hold_target_ms: charge_target_ms,
                emitted_charge_lock: false,
                charge_tracker: ChargeProgressTracker::new(
                    matches!(trig.target, PadActionTarget::Spell(_))
                        .then_some(charge_telemetry)
                        .flatten(),
                ),
            });
        }

        let mut active = self.active_cast?;

        if active.emitted_first_frame {
            active.elapsed_ms += dt_ms;
            if matches!(active.target, PadActionTarget::Spell(_))
                && let Some(snap) = charge_telemetry
            {
                active.charge_tracker.observe(snap, dt_ms, charge_target_ms);
            }
        }

        let pad_still_clicked = if active.emitted_first_frame {
            self.pads[active.source_pad].effective_clicked
                && !sampled.pad_released[active.source_pad]
        } else {
            self.pads[active.source_pad].effective_clicked
        };
        let pad_stage2_rising = sampled.stage2_rising[active.source_pad];

        // Escalate an in-flight Stage 1 spell cast into a latched Stage 2 full charge if the player
        // squeezes past the Stage 2 threshold before full charge would already have completed.
        if pad_stage2_rising
            && !active.charge_locked
            && !active.emitted_charge_lock
            && !active
                .charge_tracker
                .is_expired(active.elapsed_ms, charge_target_ms)
            && let PadActionTarget::Spell(spell_index) = active.target
            && is_chargeable(spell_index)
        {
            active.charge_locked = true;
            active.charge_hold_target_ms = charge_target_ms;
        }

        if active.charge_locked
            && active
                .charge_tracker
                .is_expired(active.elapsed_ms, active.charge_hold_target_ms)
        {
            active.charge_locked = false;
        }

        let still_holding =
            (active.hold_while_clicked && pad_still_clicked) || active.charge_locked;

        if active.emitted_first_frame && active.remaining_min_frames == 0 && !still_holding {
            self.active_cast = None;
            return None;
        }

        let is_new_press = !active.emitted_first_frame;
        active.emitted_first_frame = true;

        let charge_lock_engaged = active.charge_locked && !active.emitted_charge_lock;
        if charge_lock_engaged {
            active.emitted_charge_lock = true;
        }

        let intent = CastIntent {
            source_pad: active.source_pad,
            target: active.target,
            is_new_press,
            is_charge_locked: active.charge_locked,
            charge_lock_engaged,
        };

        active.remaining_min_frames = active.remaining_min_frames.saturating_sub(1);
        active.hold_while_clicked &= pad_still_clicked;
        self.active_cast = Some(active);

        Some(intent)
    }

    /// The hovered compacted index of `category`: from its preferred pad while that pad is
    /// touched and actively participating in a wheel (not `None`/fallback-owned or suppressed
    /// until lift), else from the other pad. A pad of another category (or Disabled) never yields
    /// a target for `category`.
    fn category_hover_candidate(&self, cfg: &StateConfig, category: PadCategory) -> Option<usize> {
        let preferred = preferred_pad_for_category(cfg.assignments(), category)?;
        let side =
            if self.pads[preferred].sample.touched && !self.pads[preferred].suppressed_until_lift {
                preferred
            } else {
                preferred.other()
            };
        self.pads[side]
            .hovered_target
            .filter(|target| target.category() == category)
            .map(PadActionTarget::index)
    }

    fn update_pad(
        state: &mut PadRuntimeState,
        side: PadSide,
        sample: PadSample,
        cfg: &StateConfig,
        wheel: Option<&PadWheel>,
        actions_enabled: bool,
    ) -> PadUpdate {
        let prev_zone = state.hovered_zone;
        let prev_armed_target = state.prev_armed_target;
        let prev_touched = state.sample.touched;
        let prev_clicked = state.effective_clicked;
        let prev_charge_pressed = state.effective_charge_pressed;

        // A Disabled or fallback-owned pad has no wheel.
        let Some(wheel) = wheel else {
            *state = PadRuntimeState {
                sample,
                suppressed_until_lift: sample.touched,
                ..PadRuntimeState::default()
            };
            return PadUpdate::default();
        };
        if state.suppressed_until_lift {
            if sample.touched {
                *state = PadRuntimeState {
                    sample,
                    suppressed_until_lift: true,
                    ..PadRuntimeState::default()
                };
                return PadUpdate::default();
            }
            state.suppressed_until_lift = false;
        }
        let category = wheel.category;

        // Hardswaps have no dedicated Elden Ring shoulder button to "execute hovered menu weapon",
        // so in HoverOnly mode a Hardswaps pad executes on Click (soft-press / hardware click).
        let effective_trigger_mode =
            if category == PadCategory::Hardswaps && cfg.trigger_mode == TriggerMode::HoverOnly {
                TriggerMode::Click
            } else {
                cfg.trigger_mode
            };
        let supports_charge = category == PadCategory::Spells;
        let casts_from_pad = effective_trigger_mode.casts_from_touchpad();
        let stage2_threshold = cfg.effective_charge_pressure_threshold();
        let stage2_exit =
            (stage2_threshold - PRESSURE_HYSTERESIS.min(stage2_threshold * 0.25)).max(0.0);
        let effective_charge_pressed = supports_charge
            && casts_from_pad
            && cfg.hard_press_charge_enabled
            && sample.touched
            && if prev_charge_pressed {
                sample.pressure >= stage2_exit
            } else {
                sample.pressure >= stage2_threshold
            };
        let stage2_rising = effective_charge_pressed && !prev_charge_pressed;

        let stage1_threshold = cfg.pressure_click_threshold;
        let stage1_exit =
            (stage1_threshold - PRESSURE_HYSTERESIS.min(stage1_threshold * 0.25)).max(0.0);
        let effective_clicked = casts_from_pad
            && sample.touched
            && (sample.clicked
                || effective_charge_pressed
                || (effective_trigger_mode == TriggerMode::Click
                    && stage1_threshold > 0.0
                    && sample.pressure
                        >= if prev_clicked {
                            stage1_exit
                        } else {
                            stage1_threshold
                        }));

        let hovered_zone = resolve_zone(
            wheel.slots.len(),
            sample,
            cfg.center_deadzone,
            cfg.hysteresis_deg,
            prev_zone,
            wheel.rotate_half_step,
        );

        let hovered_target = hovered_zone
            .and_then(|z| wheel.slots.get(z).copied())
            .map(|idx| match category {
                PadCategory::Spells => PadActionTarget::Spell(idx),
                PadCategory::Consumables => PadActionTarget::Consumable(idx),
                PadCategory::Hardswaps => PadActionTarget::Hardswap {
                    weapon_index: idx,
                    is_right_hand: cfg.hardswap_hand.resolve_is_right_hand(side),
                },
            });

        if !sample.touched {
            state.touch_release_lift_consumed = false;
            state.touch_release_stage2_zone_consumed = false;
        } else if hovered_zone != prev_zone {
            state.touch_release_stage2_zone_consumed = false;
        }

        state.sample = sample;
        state.hovered_zone = hovered_zone;
        state.hovered_target = hovered_target;
        state.effective_clicked = effective_clicked;
        state.effective_charge_pressed = effective_charge_pressed;
        state.zone_crossed = actions_enabled && sample.touched && hovered_zone != prev_zone;
        state.prev_armed_target =
            if actions_enabled && casts_from_pad && !state.touch_release_lift_consumed {
                hovered_target
            } else {
                None
            };

        if !actions_enabled || !casts_from_pad {
            return PadUpdate::default();
        }

        let stage2_blocked_in_zone = effective_trigger_mode == TriggerMode::TouchRelease
            && state.touch_release_stage2_zone_consumed;

        let trigger = match effective_trigger_mode {
            TriggerMode::Click => {
                if effective_clicked && !prev_clicked {
                    hovered_target.map(|target| PendingCast {
                        source_pad: side,
                        target,
                        // Spells hold while clicked so chargeable spells charge naturally;
                        // consumables always emit a crisp single tap pulse (`min_cast_pulse_frames`).
                        hold_while_clicked: supports_charge,
                        wants_charge_lock: effective_charge_pressed,
                    })
                } else {
                    None
                }
            }
            TriggerMode::TouchRelease => {
                if stage2_rising
                    && !stage2_blocked_in_zone
                    && let Some(target) = hovered_target
                {
                    state.touch_release_lift_consumed = true;
                    state.touch_release_stage2_zone_consumed = true;
                    state.prev_armed_target = None;
                    Some(PendingCast {
                        source_pad: side,
                        target,
                        hold_while_clicked: false,
                        wants_charge_lock: true,
                    })
                } else if prev_touched && !sample.touched {
                    prev_armed_target.map(|target| PendingCast {
                        source_pad: side,
                        target,
                        hold_while_clicked: false,
                        wants_charge_lock: false,
                    })
                } else {
                    None
                }
            }
            TriggerMode::TouchImmediate if hovered_zone != prev_zone => {
                hovered_target.map(|target| PendingCast {
                    source_pad: side,
                    target,
                    hold_while_clicked: false,
                    wants_charge_lock: effective_charge_pressed,
                })
            }
            TriggerMode::TouchImmediate | TriggerMode::HoverOnly => None,
        };

        PadUpdate {
            trigger,
            stage2_rising: stage2_rising && !stage2_blocked_in_zone,
            stage2_target: hovered_target,
        }
    }
}

/// Neutral-movement grace period (ms) before Toggle Sprint auto-cancels when the stick stops,
/// so quick 180-degree direction reversals passing briefly through neutral never drop sprint.
pub const TOGGLE_SPRINT_STOP_GRACE_MS: f32 = 150.0;

/// Live sprint mode readout for Diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SprintState {
    #[default]
    Idle,
    HoldSprint,
    ToggledSprint,
}

impl SprintState {
    pub fn label(self) -> &'static str {
        match self {
            SprintState::Idle => "Idle",
            SprintState::HoldSprint => "Sprinting (Hold)",
            SprintState::ToggledSprint => "Sprinting (Toggled)",
        }
    }
}

/// Per-frame inputs for [`SprintDodgeController::step`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SprintDodgeInput {
    pub enabled: bool,
    /// When true (and `enabled == true`), tapping the sprint paddle latches sprint ON/OFF with
    /// automatic cancel on stopping movement, dodging, crouching, mounting or dismounting,
    /// grabbing or leaving a ladder, `allow_gameplay` going false, or disconnect.
    pub toggle_sprint: bool,
    /// True while the game polls the in-game pad and the settings panel is closed. The game's
    /// pause menu keeps polling, so the controller also steps under it.
    pub allow_gameplay: bool,
    /// Physical `UserInputKey::Backstep` (`B`/Circle) state read before mod overrides.
    pub physical_face_dodge_held: bool,
    /// Physical `UserInputKey::Crouch` (`L3`) state (cancels toggled sprint on rising edge).
    pub crouch_pressed: bool,
    /// Live state of the configured Steam Controller rear sprint paddle (e.g. `R5`).
    pub sprint_paddle_held: bool,
    /// True when movement input is active (stick deflected / WASD pressed).
    pub is_moving: bool,
    /// True when currently riding Torrent.
    pub is_mounted: bool,
    /// True when currently on a ladder.
    pub on_ladder: bool,
    /// Frame delta time in milliseconds (drives the Toggle Sprint neutral-movement grace window).
    pub dt_ms: f32,
}

/// Per-frame outputs emitted by [`SprintDodgeController::step`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SprintDodgeAction {
    /// True when sustained `UserInputKey::Backstep` hold from the face button must be cleared on
    /// `CSInGamePad` (triggers the 1-frame instant dodge release on Frame 1 and prevents hold-to-sprint).
    pub suppress_face_backstep_hold: bool,
    /// True on the single rising-edge frame of `B`/Circle during gameplay (leaves `Backstep` high
    /// for 1 frame so Frame 1's clear fires an immediate dodge/backstep without release lag).
    pub trigger_instant_dodge: bool,
    /// True while dedicated back-paddle sprint is active on foot, Torrent, or a ladder.
    pub sprint_active: bool,
    /// True while on-foot back-paddle sprint should drive the game's own dash. Off on the press
    /// and release frames of an instant dodge, because the game does not roll out of a dash that
    /// is still being requested.
    pub set_on_foot_dash: bool,
    /// True while sprinting on Torrent or a ladder where native `UserInputKey::Backstep` hold
    /// drives Torrent boost/gallop or fast ladder climb/slide.
    pub inject_backstep_for_mount_or_ladder: bool,
    /// True while back-paddle `Backstep` injection is active (or on the frame it ends due to
    /// paddle release, dismounting, or leaving a ladder) to clear `sp_move`/`backstep`/`rolling`
    /// presses and guard against accidental ladder drop-off or post-dismount rolls.
    pub suppress_sp_move: bool,
    pub sprint_state: SprintState,
}

/// Pure state machine decoupling Elden Ring's Dodge (`B`/Circle) and Sprint (Steam Controller
/// rear paddle, default `R5`), with optional Toggle Sprint + Souls-friendly auto-cancel.
///
/// - Pressing `B`/Circle during gameplay emits a 1-frame press followed by sustained hold
///   suppression so dodges fire immediately on press without waiting for release and holding `B`
///   never triggers sprinting.
/// - Holding (or toggling, when `toggle_sprint = true`) the configured back paddle drives native
///   sprinting (the game's own dash on foot; `Backstep` hold on Torrent/ladders) with zero
///   accidental roll when released early.
/// - Whenever `allow_gameplay` is false (the game not polling the pad, or the settings panel
///   open) or `enabled` is false (Steam Controller disconnected), toggled sprint cancels cleanly
///   and all inputs pass through untouched, with one exception the caller must still apply: if
///   going inactive ends a `Backstep` injected on Torrent or a ladder, the first inactive frame
///   returns `suppress_sp_move` to guard that release (unless `B` is down on either frame). A
///   `B` press still held on the first gameplay frame after `allow_gameplay` was false is
///   suppressed until release so resuming never triggers an accidental roll; a `B` held across a
///   disconnect during gameplay passes through on reconnect without a new dodge.
#[derive(Debug, Default)]
pub struct SprintDodgeController {
    prev_face_dodge_held: bool,
    face_hold_active: bool,
    was_gameplay_allowed: bool,
    prev_paddle_held: bool,
    prev_crouch_pressed: bool,
    prev_mounted: bool,
    prev_on_ladder: bool,
    sprint_toggled: bool,
    idle_elapsed_ms: f32,
    prev_injected_backstep: bool,
    /// The previous frame was the press frame of an instant dodge, so the game rolls on this one.
    prev_triggered_dodge: bool,
}

impl SprintDodgeController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn sync_inactive(
        &mut self,
        input: SprintDodgeInput,
        prev_paddle_held: bool,
        was_gameplay_allowed: bool,
    ) -> SprintDodgeAction {
        // Going inactive ends a `Backstep` injected for Torrent or a ladder. That release gets
        // the same one-frame guard as an ordinary paddle release, unless `B` is physically down
        // (then nothing is released, and the player's own press must not be swallowed).
        let suppress_sp_move = self.prev_injected_backstep
            && !self.prev_face_dodge_held
            && !input.physical_face_dodge_held;
        self.prev_face_dodge_held = input.physical_face_dodge_held;
        self.face_hold_active = false;
        self.was_gameplay_allowed = was_gameplay_allowed;
        self.prev_paddle_held = prev_paddle_held;
        self.prev_crouch_pressed = input.crouch_pressed;
        self.prev_mounted = input.is_mounted;
        self.prev_on_ladder = input.on_ladder;
        self.sprint_toggled = false;
        self.idle_elapsed_ms = 0.0;
        self.prev_injected_backstep = false;
        self.prev_triggered_dodge = false;
        SprintDodgeAction {
            suppress_sp_move,
            ..SprintDodgeAction::default()
        }
    }

    pub fn step(&mut self, input: SprintDodgeInput) -> SprintDodgeAction {
        let dt_ms = sanitize_dt(input.dt_ms);

        if !input.enabled {
            // `game.rs` reports the paddle as released while disconnected, so require a fresh
            // press after reconnecting instead of latching Toggle Sprint on a still-held paddle.
            return self.sync_inactive(input, true, input.allow_gameplay);
        }

        if !input.allow_gameplay {
            // Clearing `was_gameplay_allowed` arms the resume guard below, so a `B`/Circle still
            // held when a menu closes is never treated as a fresh dodge rising edge.
            return self.sync_inactive(input, input.sprint_paddle_held, false);
        }

        // First gameplay frame after `!allow_gameplay` with `B` already down (whether or not it
        // was reported held during the menu): suppress that residual hold until release.
        let resumed_with_face_held = !self.was_gameplay_allowed && input.physical_face_dodge_held;
        self.was_gameplay_allowed = true;

        let face_rising =
            input.physical_face_dodge_held && !self.prev_face_dodge_held && !resumed_with_face_held;
        self.prev_face_dodge_held = input.physical_face_dodge_held;

        let (trigger_instant_dodge, suppress_face_backstep_hold) = if resumed_with_face_held {
            self.face_hold_active = true;
            (false, true)
        } else if face_rising {
            self.face_hold_active = true;
            (true, false)
        } else if input.physical_face_dodge_held && self.face_hold_active {
            (false, true)
        } else {
            self.face_hold_active = false;
            (false, false)
        };

        let paddle_rising = input.sprint_paddle_held && !self.prev_paddle_held;
        self.prev_paddle_held = input.sprint_paddle_held;

        let crouch_rising = input.crouch_pressed && !self.prev_crouch_pressed;
        self.prev_crouch_pressed = input.crouch_pressed;

        let mount_changed = self.prev_mounted != input.is_mounted;
        let ladder_changed = self.prev_on_ladder != input.on_ladder;
        self.prev_mounted = input.is_mounted;
        self.prev_on_ladder = input.on_ladder;

        let on_mount_or_ladder = input.is_mounted || input.on_ladder;
        let (sprint_active, sprint_state) = if input.toggle_sprint {
            // Always clear any carried-over toggle across mount/ladder transitions first so
            // sprinting onto a ladder never triggers an accidental slide, while still honoring
            // an intentional fresh paddle tap on the same frame.
            if mount_changed || ladder_changed {
                self.sprint_toggled = false;
                self.idle_elapsed_ms = 0.0;
            }
            if trigger_instant_dodge || crouch_rising {
                self.sprint_toggled = false;
                self.idle_elapsed_ms = 0.0;
            } else if paddle_rising {
                self.sprint_toggled = !self.sprint_toggled;
                self.idle_elapsed_ms = 0.0;
            } else if self.sprint_toggled {
                if input.is_moving || input.sprint_paddle_held || input.on_ladder {
                    self.idle_elapsed_ms = 0.0;
                } else {
                    self.idle_elapsed_ms += dt_ms;
                    if self.idle_elapsed_ms >= TOGGLE_SPRINT_STOP_GRACE_MS {
                        self.sprint_toggled = false;
                        self.idle_elapsed_ms = 0.0;
                    }
                }
            }
            if self.sprint_toggled {
                (true, SprintState::ToggledSprint)
            } else {
                (false, SprintState::Idle)
            }
        } else {
            self.sprint_toggled = false;
            self.idle_elapsed_ms = 0.0;
            // On foot, engage hold-sprint only when moving (avoiding idle dash/readout while
            // stationary); on Torrent (stationary forward boost) and ladders (stationary fast
            // slide), allow without stick movement.
            if input.sprint_paddle_held && (input.is_moving || on_mount_or_ladder) {
                (true, SprintState::HoldSprint)
            } else {
                (false, SprintState::Idle)
            }
        };

        // Only drive the on-foot dash while actually moving (so a standstill Toggle tap during the
        // 150 ms grace window does not force it while stationary), and pause it for the two frames
        // of an instant dodge: the game takes a running dash for a long press and would not roll.
        let dodge_releases =
            std::mem::replace(&mut self.prev_triggered_dodge, trigger_instant_dodge);
        let set_on_foot_dash = sprint_active
            && !on_mount_or_ladder
            && input.is_moving
            && !trigger_instant_dodge
            && !dodge_releases;
        let inject_backstep_for_mount_or_ladder = sprint_active && on_mount_or_ladder;
        // Suppress accidental `sp_move` (ladder drop-off or post-dismount/ladder-exit roll) while
        // injecting `Backstep` for mount/ladder AND on the transition frame when that injection ends.
        // Note: while `inject_backstep_for_mount_or_ladder` is true in Hold mode, `Backstep`
        // injection takes precedence in `game.rs`, so dropping off a ladder with B requires
        // releasing the paddle first; in Toggle mode, pressing B cancels toggle immediately.
        let suppress_sp_move = (inject_backstep_for_mount_or_ladder || self.prev_injected_backstep)
            && !trigger_instant_dodge
            && !suppress_face_backstep_hold;
        self.prev_injected_backstep = inject_backstep_for_mount_or_ladder;

        SprintDodgeAction {
            suppress_face_backstep_hold,
            trigger_instant_dodge,
            sprint_active,
            set_on_foot_dash,
            inject_backstep_for_mount_or_ladder,
            suppress_sp_move,
            sprint_state,
        }
    }
}

/// Radial deadzone for stick fallback emulation (`0..1`).
const FALLBACK_STICK_DEADZONE: f32 = 0.12;
/// Radial deadzone for D-pad fallback emulation (`0..1`).
const FALLBACK_DPAD_DEADZONE: f32 = 0.25;
/// Initial hold delay (ms) before menu D-pad auto-repeat starts (matches Elden Ring's ~200 ms).
const FALLBACK_DPAD_REPEAT_DELAY_MS: f32 = 200.0;
/// Cadence (ms) between menu D-pad auto-repeat pulses while held (matches Elden Ring's ~67 ms).
const FALLBACK_DPAD_REPEAT_INTERVAL_MS: f32 = 67.0;
/// Continuous hold duration (ms) before D-pad Up/Down fallback triggers Elden Ring's
/// long-hold jump-to-Slot-1 input (matches Elden Ring's ~500 ms).
const FALLBACK_DPAD_LONG_HOLD_MS: f32 = 500.0;

/// Per-frame inputs for [`PadFallbackController::step`].
#[derive(Debug, Clone, Copy)]
pub struct PadFallbackInput<'a> {
    /// Ordered HID touchpad samples observed since the previous game frame. An empty slice is
    /// treated as disconnected.
    pub samples: &'a [TouchpadState],
    pub cfg: &'a StateConfig,
    /// Per-pad flag: `true` when that pad's assigned wheel is currently unavailable AND should
    /// use its configured [`PadFallback`] binding.
    pub fallback_active: PerPad<bool>,
    /// True while gameplay pad polling is active and the settings panel is closed.
    pub actions_enabled: bool,
    /// Frame delta time in milliseconds (used for menu auto-repeat and D-pad Up/Down long-hold
    /// jump-to-Slot-1).
    pub dt_ms: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DPadDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Cardinal boolean flags for one D-pad signal layer (held, 1-frame tap, menu repeat, or
/// long-hold).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DPadBits {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
}

impl DPadBits {
    fn set(&mut self, dir: DPadDirection) {
        match dir {
            DPadDirection::Up => self.up = true,
            DPadDirection::Down => self.down = true,
            DPadDirection::Left => self.left = true,
            DPadDirection::Right => self.right = true,
        }
    }
}

/// Virtual stick and D-pad outputs to inject for the current frame from fallback touchpads.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PadFallbackAction {
    /// Emulated Left Stick `(x, y)` in `-1.0..=1.0` (`+x` = Right, `+y` = Forward/Up).
    pub left_stick: [f32; 2],
    /// Emulated Right Stick `(x, y)` in `-1.0..=1.0` (`+x` = Right, `+y` = Up).
    pub right_stick: [f32; 2],
    /// Held D-pad levels (including the minimum pulse tail on fast taps).
    pub dpad_up: bool,
    pub dpad_down: bool,
    pub dpad_left: bool,
    pub dpad_right: bool,
    /// Single-frame rising-edge tap pulses for gameplay switching and menu press edges.
    pub dpad_tap: DPadBits,
    /// Single-frame menu repeat pulses (initial press plus auto-repeat while held).
    pub dpad_repeat: DPadBits,
    /// Single-frame long-hold pulses (`up` / `down` jump-to-Slot-1 at 500 ms).
    pub dpad_long_hold: DPadBits,
    /// Per-pad flag: `true` on frames where a D-pad fallback press (or long-hold) fires and
    /// should emit a click haptic on that pad.
    pub dpad_pressed: PerPad<bool>,
}

impl PadFallbackAction {
    /// Returns true when the emulated Left Stick has a non-zero movement deflection.
    pub fn left_stick_moving(self) -> bool {
        self.left_stick[0] != 0.0 || self.left_stick[1] != 0.0
    }
}

/// Pure controller translating unavailable trackpads into Left Stick, Right Stick, or D-pad
/// emulation, with mid-touch handoff suppression so availability transitions never cause
/// unintended camera/movement jerks or stray D-pad presses.
#[derive(Debug, Default)]
pub struct PadFallbackController {
    suppressed_until_lift: PerPad<bool>,
    dpad_clicked: PerPad<bool>,
    dpad_pulse: PerPad<Option<(DPadDirection, u8)>>,
    dpad_hold_dir: PerPad<Option<DPadDirection>>,
    dpad_hold_ms: PerPad<f32>,
    dpad_next_repeat_ms: PerPad<f32>,
    dpad_long_hold_fired: PerPad<bool>,
}

impl PadFallbackController {
    fn reset_dpad_hold(&mut self, side: PadSide) {
        self.dpad_hold_dir[side] = None;
        self.dpad_hold_ms[side] = 0.0;
        self.dpad_next_repeat_ms[side] = 0.0;
        self.dpad_long_hold_fired[side] = false;
    }

    fn reset_all_dpad_state(&mut self) {
        self.dpad_clicked = PerPad::default();
        self.dpad_pulse = PerPad::default();
        self.dpad_hold_dir = PerPad::default();
        self.dpad_hold_ms = PerPad::default();
        self.dpad_next_repeat_ms = PerPad::default();
        self.dpad_long_hold_fired = PerPad::default();
    }

    pub fn step(&mut self, input: PadFallbackInput<'_>) -> PadFallbackAction {
        let dt_ms = sanitize_dt(input.dt_ms);
        if input.samples.is_empty() {
            self.suppressed_until_lift = PerPad {
                left: true,
                right: true,
            };
            self.reset_all_dpad_state();
            return PadFallbackAction::default();
        }

        let fallbacks = input.cfg.fallbacks();
        let assignments = input.cfg.assignments();
        let stage1_threshold = input.cfg.pressure_click_threshold;
        let stage1_exit =
            (stage1_threshold - PRESSURE_HYSTERESIS.min(stage1_threshold * 0.25)).max(0.0);
        let min_pulse_frames = input.cfg.min_cast_pulse_frames.max(1);

        let mut latest_stick_sample: PerPad<Option<PadSample>> = PerPad::default();
        let mut frame_dpad: PerPad<Option<DPadDirection>> = PerPad::default();
        let mut dpad_rising: PerPad<bool> = PerPad::default();

        for &touchpad in input.samples {
            if !touchpad.connected {
                self.suppressed_until_lift = PerPad {
                    left: true,
                    right: true,
                };
                self.reset_all_dpad_state();
                latest_stick_sample = PerPad::default();
                frame_dpad = PerPad::default();
                dpad_rising = PerPad::default();
                continue;
            }

            for side in PadSide::BOTH {
                let sample = touchpad.pads[side];
                let mode = fallbacks[side];
                let active_mode = (input.actions_enabled
                    && input.fallback_active[side]
                    && !assignments[side].is_disabled())
                .then_some(mode)
                .filter(|&m| m != PadFallback::None);

                let Some(mode) = active_mode else {
                    self.suppressed_until_lift[side] = sample.touched;
                    self.dpad_clicked[side] = false;
                    self.dpad_pulse[side] = None;
                    self.reset_dpad_hold(side);
                    latest_stick_sample[side] = None;
                    continue;
                };

                if self.suppressed_until_lift[side] {
                    if !sample.touched {
                        self.suppressed_until_lift[side] = false;
                    }
                    self.dpad_clicked[side] = false;
                    self.dpad_pulse[side] = None;
                    self.reset_dpad_hold(side);
                    latest_stick_sample[side] = None;
                    continue;
                }

                match mode {
                    PadFallback::None => unreachable!("filtered out above"),
                    PadFallback::LeftStick | PadFallback::RightStick => {
                        latest_stick_sample[side] = Some(sample);
                        self.dpad_clicked[side] = false;
                        self.dpad_pulse[side] = None;
                        self.reset_dpad_hold(side);
                    }
                    PadFallback::DPad => {
                        latest_stick_sample[side] = None;
                        let prev_clicked = self.dpad_clicked[side];
                        let clicked = sample.touched
                            && (sample.clicked
                                || (stage1_threshold > 0.0
                                    && sample.pressure
                                        >= if prev_clicked {
                                            stage1_exit
                                        } else {
                                            stage1_threshold
                                        }));
                        self.dpad_clicked[side] = clicked;
                        if clicked && let Some(dir) = dpad_direction(sample) {
                            let prev_dir =
                                frame_dpad[side].or_else(|| self.dpad_pulse[side].map(|(d, _)| d));
                            if !prev_clicked || prev_dir != Some(dir) {
                                dpad_rising[side] = true;
                            }
                            frame_dpad[side] = Some(dir);
                        }
                    }
                }
            }
        }

        let mut action = PadFallbackAction::default();
        for side in PadSide::BOTH {
            match fallbacks[side] {
                PadFallback::LeftStick => {
                    if let Some(sample) = latest_stick_sample[side] {
                        add_stick_sample(&mut action.left_stick, sample);
                    }
                }
                PadFallback::RightStick => {
                    if let Some(sample) = latest_stick_sample[side] {
                        add_stick_sample(&mut action.right_stick, sample);
                    }
                }
                PadFallback::DPad => {
                    let emit = if let Some(dir) = frame_dpad[side] {
                        if dpad_rising[side] {
                            self.dpad_pulse[side] = Some((dir, min_pulse_frames.saturating_sub(1)));
                            action.dpad_pressed[side] = true;
                            action.dpad_tap.set(dir);
                            action.dpad_repeat.set(dir);
                            self.dpad_hold_dir[side] = self.dpad_clicked[side].then_some(dir);
                            self.dpad_hold_ms[side] = 0.0;
                            self.dpad_next_repeat_ms[side] = FALLBACK_DPAD_REPEAT_DELAY_MS;
                            self.dpad_long_hold_fired[side] = false;
                        } else {
                            if let Some((pulse_dir, rem)) = self.dpad_pulse[side].as_mut() {
                                if *pulse_dir == dir {
                                    *rem = rem.saturating_sub(1);
                                } else {
                                    *pulse_dir = dir;
                                    *rem = min_pulse_frames.saturating_sub(1);
                                }
                            }
                            if self.dpad_clicked[side] && self.dpad_hold_dir[side] == Some(dir) {
                                self.dpad_hold_ms[side] += dt_ms;
                                if self.dpad_hold_ms[side] >= self.dpad_next_repeat_ms[side] {
                                    action.dpad_repeat.set(dir);
                                    while self.dpad_next_repeat_ms[side] <= self.dpad_hold_ms[side]
                                    {
                                        self.dpad_next_repeat_ms[side] +=
                                            FALLBACK_DPAD_REPEAT_INTERVAL_MS;
                                    }
                                }
                                if !self.dpad_long_hold_fired[side]
                                    && self.dpad_hold_ms[side] >= FALLBACK_DPAD_LONG_HOLD_MS
                                {
                                    self.dpad_long_hold_fired[side] = true;
                                    if matches!(dir, DPadDirection::Up | DPadDirection::Down) {
                                        action.dpad_long_hold.set(dir);
                                        action.dpad_pressed[side] = true;
                                    }
                                }
                            } else {
                                self.reset_dpad_hold(side);
                            }
                        }
                        Some(dir)
                    } else if let Some((dir, rem)) = self.dpad_pulse[side] {
                        self.reset_dpad_hold(side);
                        if rem > 0 {
                            self.dpad_pulse[side] = Some((dir, rem - 1));
                            Some(dir)
                        } else {
                            self.dpad_pulse[side] = None;
                            None
                        }
                    } else {
                        self.reset_dpad_hold(side);
                        None
                    };
                    match emit {
                        Some(DPadDirection::Up) => action.dpad_up = true,
                        Some(DPadDirection::Down) => action.dpad_down = true,
                        Some(DPadDirection::Left) => action.dpad_left = true,
                        Some(DPadDirection::Right) => action.dpad_right = true,
                        None => {}
                    }
                }
                PadFallback::None => {}
            }
        }

        action
    }
}

fn dpad_direction(sample: PadSample) -> Option<DPadDirection> {
    let dx = sample.x;
    let dy = -sample.y;
    if dx.hypot(dy) < FALLBACK_DPAD_DEADZONE {
        return None;
    }
    if dy.abs() >= dx.abs() {
        Some(if dy >= 0.0 {
            DPadDirection::Up
        } else {
            DPadDirection::Down
        })
    } else {
        Some(if dx >= 0.0 {
            DPadDirection::Right
        } else {
            DPadDirection::Left
        })
    }
}

fn add_stick_sample(stick: &mut [f32; 2], sample: PadSample) {
    if !sample.touched {
        return;
    }
    let dx = sample.x;
    let dy = -sample.y;
    let mag = dx.hypot(dy);
    if mag <= FALLBACK_STICK_DEADZONE {
        return;
    }
    let scaled =
        ((mag - FALLBACK_STICK_DEADZONE) / (1.0 - FALLBACK_STICK_DEADZONE)).clamp(0.0, 1.0);
    let nx = stick[0] + (dx / mag) * scaled;
    let ny = stick[1] + (dy / mag) * scaled;
    let combined = nx.hypot(ny);
    if combined > 1.0 {
        stick[0] = nx / combined;
        stick[1] = ny / combined;
    } else {
        stick[0] = nx;
        stick[1] = ny;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wheels::{WheelCounts, plan_wheels};
    use PadActionTarget::{Consumable, Hardswap, Spell};
    use PadSide::{Left, Right};

    /// Pad positions as `(x, y)` in screen space (Y down), well outside any center deadzone.
    const NORTH: (f32, f32) = (0.0, -0.8);
    const EAST: (f32, f32) = (0.8, 0.0);
    const SOUTH: (f32, f32) = (0.0, 0.8);
    const WEST: (f32, f32) = (-0.8, 0.0);
    const CENTER: (f32, f32) = (0.0, 0.0);

    /// Baseline isolated config with optional slot-lock and pressure-threshold features off,
    /// used by unit tests exercising individual state-machine behaviors independently.
    fn test_base_cfg() -> StateConfig {
        StateConfig {
            left_pad_assignment: PadAssignment::SpellOverflow,
            right_pad_assignment: PadAssignment::Spells,
            primary_pad_max_spells: 8,
            primary_pad_max_consumables: 4,
            trigger_mode: TriggerMode::Click,
            lock_slot1_default_spell: false,
            lock_slot1_default_consumable: false,
            catalyst_heavy_casts_slot2: false,
            rotate_spell_zones_half_step: false,
            rotate_consumable_zones_half_step: false,
            center_deadzone: 0.35,
            hysteresis_deg: 6.0,
            pressure_click_threshold: 0.0,
            hard_press_charge_enabled: false,
            charge_pressure_threshold: 0.85,
            full_charge_hold_ms: DEFAULT_FULL_CHARGE_HOLD_MS,
            min_cast_pulse_frames: 4,
            ..StateConfig::default()
        }
    }

    /// [`test_base_cfg`] in `trigger_mode` with a `min_cast_pulse_frames`-frame cast pulse.
    fn mode_cfg(trigger_mode: TriggerMode, min_cast_pulse_frames: u8) -> StateConfig {
        StateConfig {
            trigger_mode,
            min_cast_pulse_frames,
            ..test_base_cfg()
        }
    }

    /// [`test_base_cfg`] with Stage 2 hard-press charging on and a 2-frame cast pulse.
    fn charge_cfg(charge_pressure_threshold: f32, full_charge_hold_ms: u32) -> StateConfig {
        StateConfig {
            hard_press_charge_enabled: true,
            charge_pressure_threshold,
            full_charge_hold_ms,
            min_cast_pulse_frames: 2,
            ..test_base_cfg()
        }
    }

    /// Thumb resting at `at` without clicking, at pressure 0.4. Tests whose config has a pressure
    /// threshold in play state the pressure with [`PadSample::p`].
    fn touch(at: (f32, f32)) -> PadSample {
        PadSample {
            touched: true,
            clicked: false,
            x: at.0,
            y: at.1,
            pressure: 0.4,
        }
    }

    /// Hardware click at `at`, at pressure 1.0.
    fn click(at: (f32, f32)) -> PadSample {
        PadSample {
            clicked: true,
            pressure: 1.0,
            ..touch(at)
        }
    }

    impl PadSample {
        /// The same sample at another pressure.
        fn p(self, pressure: f32) -> Self {
            Self { pressure, ..self }
        }
    }

    /// Connected controller with the given pad samples (`PadSample::default()` = thumb lifted).
    fn pads(left: PadSample, right: PadSample) -> TouchpadState {
        TouchpadState {
            connected: true,
            pads: PerPad { left, right },
            ..Default::default()
        }
    }

    fn right(sample: PadSample) -> TouchpadState {
        pads(PadSample::default(), sample)
    }

    fn left(sample: PadSample) -> TouchpadState {
        pads(sample, PadSample::default())
    }

    /// Connected controller with both thumbs off the pads.
    fn lifted() -> TouchpadState {
        pads(PadSample::default(), PadSample::default())
    }

    /// First frame of an action that is not charge-locked.
    fn press(source_pad: PadSide, target: PadActionTarget) -> CastIntent {
        CastIntent {
            source_pad,
            target,
            is_new_press: true,
            is_charge_locked: false,
            charge_lock_engaged: false,
        }
    }

    /// Any later frame of an action that is not charge-locked.
    fn hold(source_pad: PadSide, target: PadActionTarget) -> CastIntent {
        CastIntent {
            is_new_press: false,
            ..press(source_pad, target)
        }
    }

    impl CastIntent {
        /// The same frame while latched into a Stage 2 full-charge hold.
        fn locked(self) -> Self {
            Self {
                is_charge_locked: true,
                ..self
            }
        }

        /// The same frame as the one on which the Stage 2 lock engages.
        fn lock_engaged(self) -> Self {
            Self {
                is_charge_locked: true,
                charge_lock_engaged: true,
                ..self
            }
        }
    }

    /// `select_frame_haptic` input with haptics and hover ticks on and Right as the primary pad.
    fn haptics_on() -> FrameHapticInput {
        FrameHapticInput {
            intent: None,
            cast_succeeded: false,
            cast_blocked: false,
            primary_pad: Right,
            fallback_dpad_pressed: PerPad::default(),
            zone_crossed: PerPad::default(),
            haptics_enabled: true,
            hover_ticks_enabled: true,
        }
    }

    /// One `CastStateMachine` with everything its entry point takes besides the pad state. Every
    /// state-machine step in this module goes through [`Rig::step`], so a change to the
    /// entry-point signature is made there and nowhere else.
    struct Rig {
        sm: CastStateMachine,
        cfg: StateConfig,
        spells: usize,
        consumables: usize,
        weapons: usize,
        dt_ms: f32,
        is_chargeable: fn(usize) -> bool,
        r2_casts_slot2: bool,
    }

    impl Rig {
        /// Fresh machine with `spells` attuned spells (all chargeable), no Quick Items or
        /// Hardswap weapons, at 60 fps, holding a catalyst whose `R2` can cast Slot 2.
        fn new(cfg: StateConfig, spells: usize) -> Self {
            Self {
                sm: CastStateMachine::new(),
                cfg,
                spells,
                consumables: 0,
                weapons: 0,
                dt_ms: 1000.0 / 60.0,
                is_chargeable: |_| true,
                r2_casts_slot2: true,
            }
        }

        fn consumables(mut self, count: usize) -> Self {
            self.consumables = count;
            self
        }

        fn weapons(mut self, count: usize) -> Self {
            self.weapons = count;
            self
        }

        fn dt(mut self, dt_ms: f32) -> Self {
            self.dt_ms = dt_ms;
            self
        }

        fn non_chargeable(mut self) -> Self {
            self.is_chargeable = |_| false;
            self
        }

        /// A melee weapon in the `R2` hand: no catalyst there to cast Slot 2.
        fn r2_cannot_cast_slot2(mut self) -> Self {
            self.r2_casts_slot2 = false;
            self
        }

        /// One game frame with actions enabled.
        fn frame(&mut self, input: TouchpadState) -> Option<CastIntent> {
            self.step(input, true)
        }

        /// One game frame while a menu or the settings panel has actions disabled.
        fn frame_disabled(&mut self, input: TouchpadState) -> Option<CastIntent> {
            self.step(input, false)
        }

        /// This frame's wheels, with Slot 2 reserved the way the game task decides it: the
        /// setting is on and `R2` can cast Slot 2.
        fn wheels(&self) -> PerPad<Option<PadWheel>> {
            let counts = WheelCounts {
                spells: self.spells,
                consumables: self.consumables,
                weapons: self.weapons,
            };
            let slot2_reserved = self.cfg.catalyst_heavy_casts_slot2 && self.r2_casts_slot2;
            plan_wheels(&self.cfg, counts, slot2_reserved)
        }

        fn step(&mut self, input: TouchpadState, actions_enabled: bool) -> Option<CastIntent> {
            self.step_samples(std::slice::from_ref(&input), actions_enabled)
        }

        fn step_samples(
            &mut self,
            samples: &[TouchpadState],
            actions_enabled: bool,
        ) -> Option<CastIntent> {
            let frame = StepInput {
                samples,
                cfg: &self.cfg,
                wheels: &self.wheels(),
                actions_enabled,
                dt_ms: self.dt_ms,
                charge_telemetry: None,
            };
            self.sm.step(frame, self.is_chargeable)
        }

        /// [`haptics_on`] for the frame just stepped: its `intent` and this frame's zone
        /// crossings. The cast outcome flags stay false for the test to set.
        fn haptic_input(
            &self,
            intent: Option<CastIntent>,
            primary_pad: PadSide,
        ) -> FrameHapticInput {
            FrameHapticInput {
                intent,
                primary_pad,
                zone_crossed: PerPad::from_fn(|side| self.sm.pads[side].zone_crossed),
                ..haptics_on()
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hid_raw_flips_y_axis_to_screen_space() {
        let top = PadSample::from_hid_raw(true, false, 0, 32767, 16384);
        assert!(top.y < -0.99);
        assert!(top.x.abs() < 0.001);
        assert!((top.pressure - 0.5).abs() < 0.001);

        let bottom_right = PadSample::from_hid_raw(true, true, 32767, -32768, 32768);
        assert!(bottom_right.x > 0.99);
        assert!(bottom_right.y > 0.99);
        assert!(bottom_right.clicked);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn click_mode_previews_on_touch_casts_on_click_and_holds_for_charge() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::Click, 2), 10);

        assert_eq!(rig.frame(right(touch(NORTH))), None);
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(0)));

        assert_eq!(rig.frame(right(click(NORTH))), Some(press(Right, Spell(0))));
        for _ in 0..5 {
            assert_eq!(rig.frame(right(click(NORTH))), Some(hold(Right, Spell(0))));
        }

        assert_eq!(rig.frame(right(touch(NORTH))), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn quick_tap_still_emits_minimum_pulse_frames() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::Click, 3), 10);

        assert_eq!(rig.frame(right(click(EAST))), Some(press(Right, Spell(2))));
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(2))));
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(2))));
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_mode_casts_on_lift() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchRelease, 2), 10);

        assert_eq!(rig.frame(right(touch((0.6, 0.6)))), None);
        assert_eq!(rig.frame(lifted()), Some(press(Right, Spell(3))));
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(3))));
        assert_eq!(rig.frame(lifted()), None);

        // The next contact arms a release of its own.
        assert_eq!(rig.frame(right(touch(NORTH))), None);
        assert_eq!(rig.frame(lifted()), Some(press(Right, Spell(0))));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_mode_cancels_when_lifted_from_center() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchRelease, 2), 10);

        assert_eq!(rig.frame(right(touch((0.6, 0.6)))), None);
        assert_eq!(rig.frame(right(touch(CENTER))), None);
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_immediate_rapid_switch_inserts_one_silent_release_gap_frame() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchImmediate, 4), 10);
        let succeeded = |rig: &Rig, action| {
            select_frame_haptic(FrameHapticInput {
                cast_succeeded: true,
                ..rig.haptic_input(action, Right)
            })
        };

        let first = rig.frame(right(touch(NORTH)));
        assert_eq!(first, Some(press(Right, Spell(0))));
        assert_eq!(
            succeeded(&rig, first),
            Some((Right, HapticEvent::CastClick))
        );

        // Slide immediately into East during the active pulse -> 1-frame release gap with zero
        // haptic (never a HoverTick followed by the requeued spell's CastClick).
        let gap = rig.frame(right(touch(EAST)));
        assert_eq!(gap, None);
        assert!(!rig.sm.pads.right.zone_crossed);
        assert_eq!(select_frame_haptic(rig.haptic_input(gap, Right)), None);

        // Next frame fires the requeued spell with a single CastClick.
        let second = rig.frame(right(touch(EAST)));
        assert_eq!(second, Some(press(Right, Spell(2))));
        assert_eq!(
            succeeded(&rig, second),
            Some((Right, HapticEvent::CastClick))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn rapid_three_zone_sweep_does_not_replay_superseded_pending_spell() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchImmediate, 1), 10);

        // Zone 0 (North) starts immediately.
        assert_eq!(rig.frame(right(touch(NORTH))), Some(press(Right, Spell(0))));
        // Zone 2 (East) arrives right after final pulse frame -> 1-frame release gap, queues 2.
        assert_eq!(rig.frame(right(touch(EAST))), None);
        // Zone 4 (South) arrives on next frame -> supersedes pending 2 and starts 4.
        assert_eq!(rig.frame(right(touch(SOUTH))), Some(press(Right, Spell(4))));
        // Subsequent idle frames must NOT replay spell 2.
        assert_eq!(rig.frame(right(touch(SOUTH))), None);
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn suppressed_touch_release_does_not_cast_on_first_enabled_frame() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchRelease, 2), 10);

        // Touch while suppressed (e.g. menu or settings open).
        assert_eq!(rig.frame_disabled(right(touch(NORTH))), None);
        assert_eq!(rig.sm.pads.right.hovered_zone, Some(0));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(0)));

        // Lift on the very first frame after resuming casting -> must not cast.
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_immediate_stationary_preview_does_not_cast_on_resume() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchImmediate, 2), 10);

        assert_eq!(rig.frame_disabled(right(touch(NORTH))), None);
        assert_eq!(rig.sm.pads.right.hovered_zone, Some(0));

        // Keeping thumb stationary on the first enabled frame must NOT cast.
        assert_eq!(rig.frame(right(touch(NORTH))), None);

        // Moving into center deadzone and re-entering North MUST cast.
        assert_eq!(rig.frame(right(touch(CENTER))), None);
        assert_eq!(rig.frame(right(touch(NORTH))), Some(press(Right, Spell(0))));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn empty_zone_click_after_release_does_not_keep_old_spell_charging() {
        // 2 spells attuned -> center deadzone active.
        let mut rig = Rig::new(mode_cfg(TriggerMode::Click, 2), 2);

        // Click spell 0, then release during min pulse.
        assert_eq!(rig.frame(right(click(NORTH))), Some(press(Right, Spell(0))));
        assert_eq!(rig.frame(right(touch(CENTER))), Some(hold(Right, Spell(0))));

        // Click in the center deadzone (no spell) right after final pulse -> must NOT keep
        // charging spell 0.
        assert_eq!(rig.frame(right(click(CENTER))), None);
    }

    /// Spells on Right with SpellOverflow on Left and a primary cap of 4: with 6 spells attuned,
    /// Right gets 0..4 (4 quadrants) and Left gets 4..6 (2 halves).
    fn overflow_cfg() -> StateConfig {
        StateConfig {
            primary_pad_max_spells: 4,
            ..mode_cfg(TriggerMode::Click, 1)
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn primary_pad_max_spells_routes_overflow_to_the_other_pad() {
        let mut rig = Rig::new(overflow_cfg(), 6);

        assert_eq!(rig.frame(right(click(WEST))), Some(press(Right, Spell(3))));
        // Release Right, then click Bottom half of Left -> casts spell 5 (6th attuned spell).
        assert_eq!(rig.frame(lifted()), None);
        assert_eq!(rig.frame(left(click(SOUTH))), Some(press(Left, Spell(5))));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn pad_disabled_at_runtime_goes_inert_and_primary_pad_gets_every_spell() {
        let mut rig = Rig::new(overflow_cfg(), 6);
        // Left starts as the live overflow pad (hovering and casting), so disabling it below has
        // pad state to clear.
        assert_eq!(rig.frame(left(click(SOUTH))), Some(press(Left, Spell(5))));

        // When Left pad is Disabled, clicking Left never casts or hovers, AND Right gets all 6
        // spells uncapped!
        rig.cfg.left_pad_assignment = PadAssignment::Disabled;
        assert_eq!(rig.frame(lifted()), None);
        assert_eq!(rig.frame(left(click(SOUTH))), None);
        assert_eq!(rig.sm.pads.left.hovered_zone, None);
        assert!(!rig.sm.pads.left.zone_crossed);
        // Right pad with 6 spells uncapped -> South (180 deg) is spell 3 (index 3 of 6: 0, 60,
        // 120, 180, 240, 300).
        assert_eq!(rig.frame(right(click(SOUTH))), Some(press(Right, Spell(3))));
        let _ = rig.frame(lifted());
        // 300 deg (NW) is spell 5 — reachable directly on Right pad without an overflow pad!
        let rad = 300.0_f32.to_radians();
        let nw = (rad.sin() * 0.8, -rad.cos() * 0.8);
        assert_eq!(rig.frame(right(click(nw))), Some(press(Right, Spell(5))));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn default_config_protects_center_rest_reserves_slots_1_and_2_and_uses_dual_force_thresholds() {
        let cfg = StateConfig::default();
        assert_eq!(cfg.primary_pad_max_spells, 4);
        assert_eq!(cfg.trigger_mode, TriggerMode::Click);
        assert!(cfg.lock_slot1_default_spell);
        assert!(cfg.catalyst_heavy_casts_slot2);
        assert!((cfg.center_deadzone - 0.40).abs() < 1e-6);
        assert!((cfg.pressure_click_threshold - 0.20).abs() < 1e-6);
        assert!(cfg.hard_press_charge_enabled);
        assert!((cfg.charge_pressure_threshold - 0.40).abs() < 1e-6);

        let mut rig = Rig::new(cfg, 6);
        // Resting thumb at r = 0.35 stays safely inside the 0.40 center deadzone.
        assert_eq!(rig.frame(right(touch((0.0, -0.35)).p(0.10))), None);
        assert_eq!(rig.sm.pads.right.hovered_zone, None);
        assert_eq!(rig.sm.pads.right.hovered_target, None);

        // Moving outside 0.40 with light touch (p=0.10 < 0.20) previews North (Slot 3 / index 2,
        // since Slots 1 and 2 are reserved by default) without casting.
        assert_eq!(rig.frame(right(touch((0.0, -0.50)).p(0.10))), None);
        assert_eq!(rig.sm.pads.right.hovered_zone, Some(0));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(2)));

        // Soft press (p=0.25 >= 0.20, < 0.40) triggers Stage 1 cast of Slot 3 (index 2).
        assert_eq!(
            rig.frame(right(touch((0.0, -0.50)).p(0.25))),
            Some(press(Right, Spell(2)))
        );

        // Hard press (p=0.45 >= 0.40) escalates into Stage 2 full-charge latch.
        assert_eq!(
            rig.frame(right(touch((0.0, -0.50)).p(0.45))),
            Some(hold(Right, Spell(2)).lock_engaged())
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn stage1_soft_press_hysteresis_ignores_pressure_wobble_around_threshold() {
        let mut rig = Rig::new(StateConfig::default(), 6);
        let north = |pressure| right(touch(NORTH).p(pressure));

        // Press just past 0.20 -> single rising press on Slot 3 (index 2).
        assert_eq!(rig.frame(north(0.21)), Some(press(Right, Spell(2))));

        // Wobble slightly below 0.20 (0.19 >= 0.17 exit) and back to 0.21:
        // stays continuously held with no release gap and no duplicate new press.
        assert_eq!(rig.frame(north(0.19)), Some(hold(Right, Spell(2))));
        assert_eq!(rig.frame(north(0.21)), Some(hold(Right, Spell(2))));

        // Dropping clearly below the 0.17 release threshold releases cleanly after min pulse frames.
        for _ in 0..4 {
            let _ = rig.frame(north(0.14));
        }
        assert_eq!(rig.frame(north(0.14)), None);

        // Subsequent deliberate press past 0.20 emits a fresh cast press.
        assert_eq!(rig.frame(north(0.21)), Some(press(Right, Spell(2))));
    }

    /// HoverOnly with soft-press and Stage 2 thresholds configured, which HoverOnly must ignore.
    fn hover_only_cfg() -> StateConfig {
        StateConfig {
            pressure_click_threshold: 0.30,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.70,
            ..mode_cfg(TriggerMode::HoverOnly, 2)
        }
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn click_mode_previews_on_hover_without_hover_select() {
        let mut rig = Rig::new(test_base_cfg(), 8);

        assert_eq!(rig.frame(right(touch(NORTH))), None);
        assert_eq!(rig.sm.active_hover_spell(), Some(0));
        assert_eq!(rig.sm.hover_select_spell(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_selects_once_on_zone_entry_with_a_hover_tick() {
        let mut rig = Rig::new(hover_only_cfg(), 8);

        // Center deadzone rest never switches spells.
        assert_eq!(rig.frame(right(touch((0.0, -0.20)))), None);
        assert_eq!(rig.sm.hover_select_spell(), None);

        // Entering North (spell 0) emits once; holding stationary does not re-emit (won't fight
        // D-pad Up).
        let entered = rig.frame(right(touch(NORTH)));
        assert_eq!(entered, None);
        assert_eq!(rig.sm.hover_select_spell(), Some(0));
        assert!(rig.sm.pads.right.zone_crossed);
        assert_eq!(
            select_frame_haptic(rig.haptic_input(entered, Right)),
            Some((Right, HapticEvent::HoverTick))
        );
        assert_eq!(rig.frame(right(touch(NORTH))), None);
        assert_eq!(rig.sm.hover_select_spell(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_never_casts_from_click_squeeze_or_lift_and_reselects_on_re_entry() {
        let mut rig = Rig::new(hover_only_cfg(), 8);

        // Hard clicking / squeezing past Stage 2 / lifting in HoverOnly NEVER casts or sets
        // click/charge flags.
        assert_eq!(rig.frame(right(click(EAST).p(1.35))), None);
        assert_eq!(rig.sm.hover_select_spell(), Some(2));
        assert!(!rig.sm.pads.right.effective_clicked);
        assert!(!rig.sm.pads.right.effective_charge_pressed);
        assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
        assert_eq!(rig.frame(lifted()), None);
        assert_eq!(rig.sm.hover_select_spell(), None);

        // Re-entering East after lifting emits Some(2) again.
        assert_eq!(rig.frame(right(touch(EAST))), None);
        assert_eq!(rig.sm.hover_select_spell(), Some(2));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_hover_while_actions_disabled_does_not_select_then_or_on_resume() {
        let mut rig = Rig::new(hover_only_cfg(), 8);
        // East is selected on the frame before the menu opens, so the disabled frame has a
        // selection to clear.
        assert_eq!(rig.frame(right(touch(EAST))), None);
        assert_eq!(rig.sm.hover_select_spell(), Some(2));

        // Hovering while menu/settings is open does not switch, nor on resume while stationary.
        let _ = rig.frame_disabled(right(touch(SOUTH)));
        assert_eq!(rig.sm.hover_select_spell(), None);
        let _ = rig.frame(right(touch(SOUTH)));
        assert_eq!(rig.sm.hover_select_spell(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn switching_to_hover_only_mid_cast_cancels_the_cast_and_selects_the_hovered_zone() {
        // Starts in HoverOnly with a hover selected, so the Click cast below also shows a cast
        // mode taking over cleanly from HoverOnly.
        let mut rig = Rig::new(hover_only_cfg(), 8);
        let _ = rig.frame(right(touch(SOUTH)));
        assert_eq!(rig.sm.hover_select_spell(), Some(4));
        rig.cfg = test_base_cfg();
        let _ = rig.frame(lifted());
        assert_eq!(rig.frame(right(click(NORTH))), Some(press(Right, Spell(0))));

        rig.cfg = hover_only_cfg();
        assert_eq!(rig.frame(right(click(EAST))), None);
        assert_eq!(rig.sm.hover_select_spell(), Some(2));
        assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_half_step_rotation_shifts_zones_to_the_corners() {
        // Half-sector rotation wired through CastStateMachine: 4 spells -> NE = 0, NW = 3.
        let cfg = StateConfig {
            trigger_mode: TriggerMode::HoverOnly,
            rotate_spell_zones_half_step: true,
            ..test_base_cfg()
        };
        let mut rig = Rig::new(cfg, 4);

        assert_eq!(rig.frame(right(touch((0.6, -0.6)))), None);
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(0)));
        assert_eq!(rig.sm.hover_select_spell(), Some(0));
        assert_eq!(rig.frame(right(touch((-0.6, -0.6)))), None);
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(3)));
        assert_eq!(rig.sm.hover_select_spell(), Some(3));
    }

    /// HoverOnly with a primary cap of 4: with 6 spells the primary pad gets 0..4 and the
    /// overflow pad gets 4..6 (top = 4, bottom = 5).
    fn hover_only_overflow_cfg() -> StateConfig {
        StateConfig {
            primary_pad_max_spells: 4,
            ..mode_cfg(TriggerMode::HoverOnly, 4)
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_respects_primary_pad_precedence() {
        let mut rig = Rig::new(hover_only_overflow_cfg(), 6);

        // One two-thumb gesture, kept together because each step is an edge from the hover the
        // previous step left behind.
        // Both pads hovered simultaneously -> primary (Right) wins.
        let _ = rig.frame(pads(touch(SOUTH), touch(EAST)));
        assert_eq!(rig.sm.hover_select_spell(), Some(1));

        // Primary pad touched in its center deadzone suppresses secondary pad hover (matching
        // shared overlay).
        let _ = rig.frame(pads(touch(SOUTH), touch(CENTER)));
        assert_eq!(rig.sm.hover_select_spell(), None);

        // Lifting primary pad while still hovering secondary switches cleanly to secondary's
        // spell 5.
        let _ = rig.frame(left(touch(SOUTH)));
        assert_eq!(rig.sm.hover_select_spell(), Some(5));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_precedence_follows_the_primary_pad_assignment() {
        let mut rig = Rig::new(hover_only_overflow_cfg(), 6);
        // Right is the primary pad at first and Left's overflow half is hovered, so the
        // assignments swap under pads in use.
        let _ = rig.frame(left(touch(SOUTH)));
        assert_eq!(rig.sm.hover_select_spell(), Some(5));

        // Left = Spells, Right = SpellOverflow reverses precedence so Left wins when both pads
        // are hovered.
        rig.cfg.left_pad_assignment = PadAssignment::Spells;
        rig.cfg.right_pad_assignment = PadAssignment::SpellOverflow;
        let _ = rig.frame(pads(touch(SOUTH), touch(EAST)));
        // Under Left = Spells, Left gets 0..4 (South = 2) and Right gets 4..6.
        assert_eq!(rig.sm.hover_select_spell(), Some(2));
    }

    /// The rule `category_hover_candidate` was reduced from, which counts slots: a touched
    /// preferred pad with slots owns the category's hover, otherwise the first pad (preferred
    /// first) hovering a slot of the category does. Returns the hovered index and whether the
    /// preferred pad supplied it.
    fn slot_count_hover_rule(rig: &Rig, category: PadCategory) -> Option<(usize, bool)> {
        let hovered = |side: PadSide| {
            rig.sm.pads[side]
                .hovered_target
                .filter(|target| target.category() == category)
                .map(PadActionTarget::index)
        };
        let preferred = preferred_pad_for_category(rig.cfg.assignments(), category)?;
        let has_slots = rig.wheels()[preferred]
            .as_ref()
            .is_some_and(|w| !w.slots.is_empty());
        let from_preferred = hovered(preferred).map(|index| (index, true));
        if has_slots && rig.sm.pads[preferred].sample.touched {
            from_preferred
        } else {
            from_preferred.or_else(|| hovered(preferred.other()).map(|index| (index, false)))
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn category_hover_matches_the_slot_count_rule_for_every_role_pairing_and_touch() {
        // The machine picks a category's hover with a short rule: its preferred pad while that
        // pad is touched (even in its deadzone), else the other pad. It agrees with the
        // slot-counting rule it was reduced from because a preferred pad without slots means the
        // other pad has none of that category either, for any sanitized cap (>= 1), and because
        // a lifted pad hovers nothing.
        let touches = [
            PadSample::default(),
            touch(CENTER),
            touch(NORTH),
            touch(SOUTH),
        ];
        let touch_pairs = touches
            .map(|left| touches.map(|right| (left, right)))
            .concat();
        let role_pairs = PadAssignment::ALL
            .map(|left| PadAssignment::ALL.map(|right| (left, right)))
            .concat();
        // How often the preferred pad, then the other pad, supplied the hovered slot.
        let (mut from_preferred, mut from_other) = (0, 0);
        for (left_pad_assignment, right_pad_assignment) in role_pairs {
            for (cap, lock_slot1, heavy_slot2) in [
                (1, false, false),
                (4, false, false),
                (4, true, false),
                (1, true, true),
            ] {
                for (spells, consumables) in
                    [(0, 0), (1, 6), (2, 1), (3, 2), (6, 0), (0, 3), (12, 10)]
                {
                    let cfg = StateConfig {
                        left_pad_assignment,
                        right_pad_assignment,
                        primary_pad_max_spells: cap,
                        primary_pad_max_consumables: cap,
                        lock_slot1_default_spell: lock_slot1,
                        lock_slot1_default_consumable: lock_slot1,
                        catalyst_heavy_casts_slot2: heavy_slot2,
                        ..test_base_cfg()
                    };
                    // One rig across every touch combination, so each combination also starts
                    // from the hover the previous one left behind.
                    let mut rig = Rig::new(cfg, spells).consumables(consumables).weapons(6);
                    for &(left_touch, right_touch) in &touch_pairs {
                        let _ = rig.frame(pads(left_touch, right_touch));
                        let expected = [PadCategory::Spells, PadCategory::Consumables]
                            .map(|category| slot_count_hover_rule(&rig, category));
                        for (_, preferred_supplied) in expected.into_iter().flatten() {
                            from_preferred += usize::from(preferred_supplied);
                            from_other += usize::from(!preferred_supplied);
                        }
                        assert_eq!(
                            [
                                rig.sm.active_hover_spell(),
                                rig.sm.active_hover_consumable()
                            ],
                            expected.map(|hover| hover.map(|(index, _)| index)),
                            "left={left_pad_assignment:?} right={right_pad_assignment:?} \
                             cap={cap} lock_slot1={lock_slot1} heavy_slot2={heavy_slot2} \
                             spells={spells} consumables={consumables} \
                             left_touch={left_touch:?} right_touch={right_touch:?}"
                        );
                    }
                }
            }
        }
        // Both pads supplied a real hover somewhere in the sweep.
        assert!(
            from_preferred > 0 && from_other > 0,
            "{from_preferred} {from_other}"
        );
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn hover_only_external_cancel_does_not_reselect_stationary_hover() {
        // `game.rs` calls `cancel_active_cast()` when a Hardswap is blocked or already equipped.
        // A thumb resting on a Spells/Consumables zone must not re-emit its hover edge afterwards,
        // or it would override a D-pad selection made while the thumb stayed put.
        for right_pad in [PadAssignment::Spells, PadAssignment::Consumables] {
            let cfg = StateConfig {
                right_pad_assignment: right_pad,
                left_pad_assignment: PadAssignment::Hardswaps,
                hardswap_hand: HardswapHand::LeftActive,
                hardswap_max_weapons: 4,
                trigger_mode: TriggerMode::HoverOnly,
                pressure_click_threshold: 0.20,
                ..test_base_cfg()
            };
            let hover_edge = |sm: &CastStateMachine| match right_pad {
                PadAssignment::Spells => sm.hover_select_spell(),
                _ => sm.hover_select_consumable(),
            };
            // Both thumbs rest on East; only the Hardswaps (Left) pad's pressure varies.
            let rest = |left_pressure| pads(touch(EAST).p(left_pressure), touch(EAST).p(0.08));
            let mut rig = Rig::new(cfg, 4).consumables(4).weapons(6);

            // Rest on the East zone (index 1): one hover edge, then nothing while stationary.
            let _ = rig.frame(rest(0.08));
            assert_eq!(hover_edge(&rig.sm), Some(1), "{right_pad:?}");
            let _ = rig.frame(rest(0.08));
            assert_eq!(hover_edge(&rig.sm), None, "{right_pad:?}");

            // Soft-press the Hardswaps pad; `game.rs` finds the weapon already equipped and cancels.
            assert!(matches!(
                rig.frame(rest(0.25)),
                Some(i) if matches!(i.target, Hardswap { .. }) && i.is_new_press
            ));
            rig.sm.cancel_active_cast();

            // The resting thumb has not moved: no new hover edge, and the Hardswap does not refire.
            for _ in 0..3 {
                assert_eq!(rig.frame(rest(0.25)), None);
                assert_eq!(hover_edge(&rig.sm), None, "{right_pad:?}");
                assert_eq!(
                    rig.sm
                        .active_hover_spell()
                        .or(rig.sm.active_hover_consumable()),
                    Some(1)
                );
            }

            // A disconnect also cancels: reconnecting on the same zone stays quiet, while moving
            // to another zone (North, index 0) still emits an edge.
            let _ = rig.frame(TouchpadState {
                connected: false,
                ..rest(0.08)
            });
            let _ = rig.frame(rest(0.08));
            assert_eq!(hover_edge(&rig.sm), None, "{right_pad:?}");
            let _ = rig.frame(pads(touch(EAST).p(0.08), touch(NORTH).p(0.08)));
            assert_eq!(hover_edge(&rig.sm), Some(0), "{right_pad:?}");
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn config_assignments_index_the_flat_pad_role_fields_by_side() {
        let mut cfg = StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Spells,
            ..StateConfig::default()
        };
        assert_eq!(
            cfg.assignments(),
            PerPad {
                left: PadAssignment::Consumables,
                right: PadAssignment::Spells
            }
        );

        *cfg.assignment_mut(Left) = PadAssignment::Disabled;
        *cfg.assignment_mut(Right) = PadAssignment::Hardswaps;
        assert_eq!(cfg.left_pad_assignment, PadAssignment::Disabled);
        assert_eq!(cfg.right_pad_assignment, PadAssignment::Hardswaps);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn sanitize_clamps_each_bounded_setting_and_leaves_valid_configs_alone() {
        let mut low = StateConfig {
            primary_pad_max_spells: 0,
            primary_pad_max_consumables: 0,
            hardswap_max_weapons: 0,
            primary_pad_max_hardswaps: 0,
            center_deadzone: -0.5,
            full_charge_hold_ms: 0,
            ..StateConfig::default()
        };
        low.sanitize();
        let low_bounds = StateConfig {
            primary_pad_max_spells: 1,
            primary_pad_max_consumables: 1,
            hardswap_max_weapons: 1,
            primary_pad_max_hardswaps: 1,
            center_deadzone: 0.0,
            full_charge_hold_ms: 300,
            ..StateConfig::default()
        };
        assert_eq!(low, low_bounds);

        let mut high = StateConfig {
            primary_pad_max_spells: 99,
            primary_pad_max_consumables: 99,
            hardswap_max_weapons: 99,
            primary_pad_max_hardswaps: 99,
            center_deadzone: 0.9,
            full_charge_hold_ms: 60_000,
            ..StateConfig::default()
        };
        high.sanitize();
        let mut nan_deadzone = StateConfig {
            center_deadzone: f32::NAN,
            ..StateConfig::default()
        };
        nan_deadzone.sanitize();
        assert_eq!(
            nan_deadzone,
            StateConfig {
                center_deadzone: 0.0,
                ..StateConfig::default()
            }
        );
        let high_bounds = StateConfig {
            primary_pad_max_spells: 12,
            primary_pad_max_consumables: 10,
            hardswap_max_weapons: 10,
            primary_pad_max_hardswaps: 10,
            center_deadzone: 0.75,
            full_charge_hold_ms: 3500,
            ..StateConfig::default()
        };
        assert_eq!(high, high_bounds);

        // Values on a bound, the defaults, and the unbounded settings are left as they are; the
        // Stage 2 threshold keeps its stored value even below Stage 1 (bounded on read).
        let inverted_stage2 = StateConfig {
            pressure_click_threshold: 0.60,
            charge_pressure_threshold: 0.40,
            hysteresis_deg: 40.0,
            min_cast_pulse_frames: 0,
            ..StateConfig::default()
        };
        for valid in [
            low_bounds,
            high_bounds,
            StateConfig::default(),
            inverted_stage2,
        ] {
            let mut sanitized = valid;
            sanitized.sanitize();
            assert_eq!(sanitized, valid);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn effective_charge_pressure_threshold_stays_strictly_above_stage1() {
        let mut cfg = StateConfig {
            pressure_click_threshold: 0.60,
            charge_pressure_threshold: 0.40, // inverted below Stage 1
            ..test_base_cfg()
        };
        assert!((cfg.effective_charge_pressure_threshold() - 0.65).abs() < 1e-6);

        // When Stage 1 is hardware-click only (0.0), Stage 2 floors at MIN_STAGE2_PRESSURE_GAP.
        cfg.pressure_click_threshold = 0.0;
        cfg.charge_pressure_threshold = 0.01;
        assert!((cfg.effective_charge_pressure_threshold() - MIN_STAGE2_PRESSURE_GAP).abs() < 1e-6);

        // Caps safely at MAX_PRESSURE even if Stage 1 is set to MAX_PRESSURE.
        cfg.pressure_click_threshold = MAX_PRESSURE;
        cfg.charge_pressure_threshold = 3.0;
        assert!((cfg.effective_charge_pressure_threshold() - MAX_PRESSURE).abs() < 1e-6);

        // Non-Click modes ignore Click-only soft-press threshold so hidden Click settings
        // never constrain Stage 2 in TouchRelease or TouchImmediate.
        for mode in [TriggerMode::TouchRelease, TriggerMode::TouchImmediate] {
            let non_click = StateConfig {
                trigger_mode: mode,
                pressure_click_threshold: 1.0,
                charge_pressure_threshold: 0.70,
                ..test_base_cfg()
            };
            assert!(
                (non_click.min_charge_pressure_threshold() - MIN_STAGE2_PRESSURE_GAP).abs() < 1e-6
            );
            assert!((non_click.effective_charge_pressure_threshold() - 0.70).abs() < 1e-6);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hard_press_immediate_locks_full_charge_across_early_lift_at_60_and_240_fps() {
        for dt_ms in [1000.0 / 60.0, 1000.0 / 240.0] {
            let mut rig = Rig::new(charge_cfg(0.90, 1000), 4).dt(dt_ms);

            // Immediate hard press on chargeable spell 0 (North).
            assert_eq!(
                rig.frame(right(click(NORTH).p(1.05))),
                Some(press(Right, Spell(0)).lock_engaged())
            );
            assert_eq!(rig.sm.charge_locked_pad(), Some(Right));

            // Lift thumb immediately; charge must remain latched for ~1000ms regardless of FPS.
            let mut held_ms = 0.0_f32;
            let mut hold_frames = 0usize;
            while let Some(intent) = rig.frame(lifted()) {
                assert_eq!(intent, hold(Right, Spell(0)).locked());
                held_ms += dt_ms;
                hold_frames += 1;
                assert!(hold_frames < 500, "charge hold should terminate cleanly");
            }
            assert!(
                (held_ms - 1000.0).abs() <= dt_ms + 1.0,
                "dt_ms={dt_ms}: expected ~1000ms hold, got {held_ms}ms"
            );
            assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
            assert_eq!(rig.sm.active_charge_progress(), 0.0);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hard_press_escalates_mid_cast_and_subtracts_already_held_time() {
        let cfg = StateConfig {
            pressure_click_threshold: 0.45,
            ..charge_cfg(0.90, 1000)
        };
        let mut rig = Rig::new(cfg, 4).dt(50.0);
        let stage1 = right(click(NORTH).p(0.60));
        let stage2 = right(click(NORTH).p(1.00));

        // Start normal Stage 1 cast.
        assert_eq!(rig.frame(stage1), Some(press(Right, Spell(0))));
        // Hold Stage 1 for 400ms (8 ticks x 50ms).
        for _ in 0..8 {
            assert_eq!(rig.frame(stage1), Some(hold(Right, Spell(0))));
        }

        // Escalate into Stage 2 on tick 9 (elapsed = 450ms) -> locks in-flight cast with NO
        // release gap.
        assert_eq!(
            rig.frame(stage2),
            Some(hold(Right, Spell(0)).lock_engaged())
        );
        assert_eq!(rig.sm.charge_locked_pad(), Some(Right));

        // Lift immediately; should only hold for the remaining ~550ms (10 ticks x 50ms ->
        // elapsed 950ms, then ends at 1000ms).
        let mut remaining_ticks = 0usize;
        while matches!(
            rig.frame(lifted()),
            Some(i) if i.is_charge_locked && !i.charge_lock_engaged
        ) {
            remaining_ticks += 1;
            assert!(remaining_ticks < 30);
        }
        assert_eq!(remaining_ticks, 10);
        assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hard_press_non_chargeable_spell_casts_normally_without_latching() {
        let mut rig = Rig::new(charge_cfg(0.85, 1800), 4).non_chargeable();

        // Spell 1 is NOT chargeable -> must NOT latch full-charge hold.
        assert_eq!(
            rig.frame(right(click(EAST).p(1.20))),
            Some(press(Right, Spell(1)))
        );
        assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(1))));
        // Releases cleanly after min_cast_pulse_frames (2).
        assert_eq!(rig.frame(lifted()), None);
    }

    /// Rig with spell 0 (North) latched into a full charge by an immediate hard press, as seen
    /// on the frame the lock engages.
    fn rig_with_latched_north() -> Rig {
        let mut rig = Rig::new(charge_cfg(0.85, 1800), 4);
        assert_eq!(
            rig.frame(right(click(NORTH).p(1.10))),
            Some(press(Right, Spell(0)).lock_engaged())
        );
        rig
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn latched_full_charge_switches_spell_through_a_release_gap_and_relatches() {
        let mut rig = rig_with_latched_north();
        // Lift thumb: spell 0 stays latched.
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(0)).locked()));

        // Hard-pressing spell 1 cancels spell 0 with 1-frame release gap and preserves Stage 2
        // lock!
        assert_eq!(rig.frame(right(click(EAST).p(1.10))), None);
        assert_eq!(
            rig.frame(lifted()),
            Some(press(Right, Spell(1)).lock_engaged())
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn latched_full_charge_cancels_when_actions_are_disabled() {
        let mut rig = rig_with_latched_north();
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(0)).locked()));

        // Opening a menu immediately cancels the latched hold.
        assert_eq!(rig.frame_disabled(lifted()), None);
        assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
        assert_eq!(rig.frame(lifted()), None);
        // The cancel leaves nothing behind: a new hard press latches again.
        assert_eq!(
            rig.frame(right(click(NORTH).p(1.10))),
            Some(press(Right, Spell(0)).lock_engaged())
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn latched_full_charge_cancels_on_disconnect() {
        // Latch spell 0, then the controller disconnects mid-hold: the cast stops at once,
        // every charge flag clears, and reconnecting with the thumb lifted casts nothing.
        let mut rig = rig_with_latched_north();
        let hard_north = right(click(NORTH).p(1.10));
        assert_eq!(rig.sm.charge_locked_pad(), Some(Right));
        assert_eq!(rig.frame(hard_north), Some(hold(Right, Spell(0)).locked()));
        assert!(rig.sm.active_charge_progress() > 0.0);

        assert_eq!(
            rig.frame(TouchpadState {
                connected: false,
                ..hard_north
            }),
            None
        );
        assert_eq!(rig.sm.charge_locked_pad(), None);
        assert_eq!(rig.sm.active_charge_progress(), 0.0);
        for _ in 0..3 {
            assert_eq!(rig.frame(lifted()), None);
        }
    }

    /// TouchRelease with Stage 2 hard-press charging at 0.85.
    fn touch_release_charge_cfg() -> StateConfig {
        StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            ..charge_cfg(0.85, 1000)
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_stage2_hard_press_locks_charge_without_duplicate_lift_cast() {
        let mut rig = Rig::new(touch_release_charge_cfg(), 4);
        let north = |pressure| right(touch(NORTH).p(pressure));

        // Light touch aims spell 0.
        assert_eq!(rig.frame(north(0.30)), None);
        // Pressing hard past Stage 2 immediately starts a latched full-charge cast.
        assert_eq!(
            rig.frame(north(0.95)),
            Some(press(Right, Spell(0)).lock_engaged())
        );
        // Easing pressure while still touching, dipping below Stage 2 hysteresis, and squeezing
        // past Stage 2 again must NOT interrupt or restart the latched cast.
        assert_eq!(rig.frame(north(0.30)), Some(hold(Right, Spell(0)).locked()));
        assert_eq!(rig.frame(north(0.95)), Some(hold(Right, Spell(0)).locked()));
        assert_eq!(rig.frame(north(0.30)), Some(hold(Right, Spell(0)).locked()));
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(0)).locked()));
    }

    /// Spell indices of every new press a fresh TouchRelease rig emits over `frames` plus one
    /// more idle frame, which catches a cast requeued behind a 1-frame release gap.
    fn touch_release_new_presses(frames: &[TouchpadState]) -> Vec<usize> {
        let mut rig = Rig::new(touch_release_charge_cfg(), 4);
        let mut fired = Vec::new();
        for frame in frames.iter().copied().chain([lifted()]) {
            if let Some(i) = rig.frame(frame)
                && i.is_new_press
            {
                let Spell(index) = i.target else {
                    panic!("not a spell: {i:?}")
                };
                fired.push(index);
            }
        }
        fired
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_zone_slide_after_hard_press_does_not_fire_second_cast_on_lift() {
        // Hard-press A (North = 0) -> slide to B (East = 1) -> lift => only [0].
        assert_eq!(
            touch_release_new_presses(&[
                right(touch(NORTH).p(0.95)),
                right(touch(EAST).p(0.40)),
                lifted(),
            ]),
            vec![0]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_latched_charge_survives_slide_away_slide_back_and_lift() {
        // Hard-press A -> slide to B -> back to A -> lift => only A fires, and A's latched full
        // charge stays active across the lift.
        let mut rig = Rig::new(touch_release_charge_cfg(), 4);
        assert_eq!(
            rig.frame(right(touch(NORTH).p(0.95))),
            Some(press(Right, Spell(0)).lock_engaged())
        );
        assert_eq!(
            rig.frame(right(touch(EAST).p(0.40))),
            Some(hold(Right, Spell(0)).locked())
        );
        assert_eq!(
            rig.frame(right(touch(NORTH).p(0.40))),
            Some(hold(Right, Spell(0)).locked())
        );
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(0)).locked()));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_second_hard_press_on_another_zone_without_lifting_fires_once_more() {
        // Hard-press A -> slide to B -> ease off -> hard-press B -> lift => [0, 1] (no 3rd cast).
        assert_eq!(
            touch_release_new_presses(&[
                right(touch(NORTH).p(0.95)),
                right(touch(EAST).p(0.95)),
                right(touch(EAST).p(0.30)),
                right(touch(EAST).p(0.95)),
                right(touch(EAST).p(0.30)),
                lifted(),
            ]),
            vec![0, 1]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_lift_after_a_hard_press_rearms_the_next_contact() {
        // Hard-press A (fires on the squeeze, not on lift) -> lift -> light touch on B -> lift =>
        // B casts on its own lift; the hard press consumed only its own contact's release.
        assert_eq!(
            touch_release_new_presses(&[
                right(touch(NORTH).p(0.95)),
                lifted(),
                right(touch(EAST).p(0.40)),
                lifted(),
            ]),
            vec![0, 1]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_non_chargeable_same_zone_re_squeeze_stays_silent() {
        // Non-chargeable spell in TouchRelease — after the short pulse finishes, same-zone
        // pressure wobble must not bypass stage2_zone_consumed via fallback path.
        let mut rig = Rig::new(touch_release_charge_cfg(), 4).non_chargeable();
        let north = |pressure| right(touch(NORTH).p(pressure));

        assert_eq!(rig.frame(north(0.95)), Some(press(Right, Spell(0))));
        assert_eq!(rig.frame(north(0.30)), Some(hold(Right, Spell(0))));
        assert_eq!(rig.frame(north(0.30)), None);
        // Same-zone re-squeeze after pulse ended must remain silent.
        assert_eq!(rig.frame(north(0.95)), None);
        // And lifting after staying or sliding must also remain silent.
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn stage2_re_squeeze_during_click_lock_does_not_restart_and_deadzone_slide_fallback_starts_cast()
     {
        let cfg = StateConfig {
            pressure_click_threshold: 0.45,
            ..charge_cfg(0.85, 1000)
        };
        let mut rig = Rig::new(cfg, 4);

        // Click in the center deadzone (no spell), slide out to East (spell 1) while still clicked,
        // then squeeze past Stage 2 -> fallback path starts a latched full-charge cast cleanly.
        assert_eq!(rig.frame(right(click(CENTER).p(0.60))), None);
        assert_eq!(rig.frame(right(click(EAST).p(0.60))), None);
        assert_eq!(
            rig.frame(right(click(EAST).p(0.95))),
            Some(press(Right, Spell(1)).lock_engaged())
        );

        // Pressure dips below Stage 2 exit (0.82) while still clicked, then squeezes past Stage 2
        // again: must keep holding smoothly without interrupting or re-emitting
        // charge_lock_engaged.
        assert_eq!(
            rig.frame(right(click(EAST).p(0.60))),
            Some(hold(Right, Spell(1)).locked())
        );
        assert_eq!(
            rig.frame(right(click(EAST).p(0.98))),
            Some(hold(Right, Spell(1)).locked())
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn stage2_fallback_start_on_a_non_chargeable_spell_holds_while_clicked_only_in_click_mode() {
        // Click: clicked in the deadzone, slid to East, squeezed past Stage 2. The fallback cast
        // does not latch, but it holds past the 2-frame pulse for as long as the pad stays clicked.
        let cfg = StateConfig {
            pressure_click_threshold: 0.45,
            ..charge_cfg(0.85, 1000)
        };
        let mut rig = Rig::new(cfg, 4).non_chargeable();
        assert_eq!(rig.frame(right(click(CENTER).p(0.60))), None);
        assert_eq!(rig.frame(right(click(EAST).p(0.60))), None);
        assert_eq!(
            rig.frame(right(click(EAST).p(0.95))),
            Some(press(Right, Spell(1)))
        );
        for _ in 0..4 {
            assert_eq!(
                rig.frame(right(click(EAST).p(0.60))),
                Some(hold(Right, Spell(1)))
            );
        }
        assert_eq!(rig.frame(right(touch(EAST).p(0.10))), None);

        // TouchImmediate: zone entry casts its pulse, then a squeeze past Stage 2 in the same zone
        // starts a fallback cast that is again just the pulse, though the squeeze is held.
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            ..charge_cfg(0.85, 1000)
        };
        let mut rig = Rig::new(cfg, 4).non_chargeable();
        let north = |pressure| right(touch(NORTH).p(pressure));
        assert_eq!(rig.frame(north(0.40)), Some(press(Right, Spell(0))));
        assert_eq!(rig.frame(north(0.40)), Some(hold(Right, Spell(0))));
        assert_eq!(rig.frame(north(0.40)), None);
        assert_eq!(rig.frame(north(0.95)), Some(press(Right, Spell(0))));
        assert_eq!(rig.frame(north(0.95)), Some(hold(Right, Spell(0))));
        assert_eq!(rig.frame(north(0.95)), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn stage2_hysteresis_holds_a_clickless_hard_press_through_pressure_wobble() {
        // Click mode with soft-press off: a hard press without the hardware click is "clicked"
        // only through Stage 2. Non-chargeable, so the cast lasts exactly while it stays pressed.
        let mut rig = Rig::new(charge_cfg(0.85, 1000), 4).non_chargeable();
        let north = |pressure| right(touch(NORTH).p(pressure));

        assert_eq!(rig.frame(north(0.90)), Some(press(Right, Spell(0))));
        // 0.83 is below the 0.85 threshold but above the 0.82 exit: still one held cast, well
        // past the 2-frame pulse, with no release gap and no second new press.
        for pressure in [0.83, 0.90, 0.83, 0.83, 0.90, 0.83] {
            assert_eq!(rig.frame(north(pressure)), Some(hold(Right, Spell(0))));
        }
        // Dropping below the exit releases; squeezing again is a new press.
        assert_eq!(rig.frame(north(0.70)), None);
        assert_eq!(rig.frame(north(0.90)), Some(press(Right, Spell(0))));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn zone_crossed_follows_zone_and_deadzone_edges_while_touching() {
        let mut rig = Rig::new(test_base_cfg(), 4);

        // Resting in deadzone does not cross a zone.
        let _ = rig.frame(right(touch(CENTER)));
        assert!(!rig.sm.pads.right.zone_crossed);

        // Moving into North crosses a zone once; staying stationary does not re-emit.
        let _ = rig.frame(right(touch(NORTH)));
        assert!(rig.sm.pads.right.zone_crossed);
        let _ = rig.frame(right(touch(NORTH)));
        assert!(!rig.sm.pads.right.zone_crossed);

        // Moving into center deadzone while still touching crosses; lifting off does not.
        let _ = rig.frame(right(touch(CENTER)));
        assert!(rig.sm.pads.right.zone_crossed);
        let _ = rig.frame(right(touch(EAST)));
        assert!(rig.sm.pads.right.zone_crossed);
        let _ = rig.frame(lifted());
        assert!(!rig.sm.pads.right.zone_crossed);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn zone_crossed_stays_suppressed_while_actions_are_disabled() {
        let mut rig = Rig::new(test_base_cfg(), 4);

        let _ = rig.frame_disabled(right(touch(NORTH)));
        assert!(!rig.sm.pads.right.zone_crossed);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn frame_haptic_successful_cast_cues_outrank_hover_ticks() {
        // select_frame_haptic precedence: ChargeLock > CastClick > BlockedSoft > HoverTick.
        let both_crossed = FrameHapticInput {
            zone_crossed: PerPad {
                left: true,
                right: true,
            },
            ..haptics_on()
        };
        let succeeded = |intent, base| {
            select_frame_haptic(FrameHapticInput {
                intent: Some(intent),
                cast_succeeded: true,
                ..base
            })
        };

        assert_eq!(
            succeeded(press(Right, Spell(0)), both_crossed),
            Some((Right, HapticEvent::CastClick))
        );
        // Stage 2 engaging on the first frame, with the pad's own zone crossing.
        assert_eq!(
            succeeded(
                press(Right, Spell(0)).lock_engaged(),
                FrameHapticInput {
                    zone_crossed: PerPad {
                        left: false,
                        right: true
                    },
                    ..haptics_on()
                }
            ),
            Some((Right, HapticEvent::ChargeLock))
        );
        // Stage 2 engaging mid-cast.
        assert_eq!(
            succeeded(hold(Right, Spell(0)).lock_engaged(), haptics_on()),
            Some((Right, HapticEvent::ChargeLock))
        );
        // Active hold suppresses hover ticks so sliding mid-charge stays clean.
        assert_eq!(succeeded(hold(Right, Spell(0)), both_crossed), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn frame_haptic_blocked_cast_cues_only_on_new_press() {
        // Missing catalyst or insufficient FP emits BlockedSoft on new press only.
        let blocked = |intent| {
            select_frame_haptic(FrameHapticInput {
                intent: Some(intent),
                cast_blocked: true,
                ..haptics_on()
            })
        };

        assert_eq!(
            blocked(press(Right, Spell(0))),
            Some((Right, HapticEvent::BlockedSoft))
        );
        assert_eq!(blocked(hold(Right, Spell(0))), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn frame_haptic_hover_ticks_follow_primary_pad_and_honor_toggles() {
        let both_crossed = FrameHapticInput {
            zone_crossed: PerPad {
                left: true,
                right: true,
            },
            ..haptics_on()
        };

        assert_eq!(
            select_frame_haptic(both_crossed),
            Some((Right, HapticEvent::HoverTick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                primary_pad: Left,
                ..both_crossed
            }),
            Some((Left, HapticEvent::HoverTick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                zone_crossed: PerPad {
                    left: true,
                    right: false
                },
                ..haptics_on()
            }),
            Some((Left, HapticEvent::HoverTick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                hover_ticks_enabled: false,
                ..both_crossed
            }),
            None
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(press(Right, Spell(0))),
                cast_succeeded: true,
                haptics_enabled: false,
                ..both_crossed
            }),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lock_slot1_excludes_slot1_from_wheel() {
        // 5 attuned spells with lock_slot1_default_spell = true: wheel partitions slots 1..5
        // into 4 quadrants (N=1, E=2, S=3, W=4), skipping slot 0 completely.
        let cfg = StateConfig {
            lock_slot1_default_spell: true,
            ..mode_cfg(TriggerMode::Click, 2)
        };
        let mut rig = Rig::new(cfg, 5);

        assert_eq!(rig.frame(right(click(NORTH))), Some(press(Right, Spell(1))));
        assert_eq!(rig.sm.active_hover_spell(), Some(1));
        assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(1))));
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lock_slot1_with_a_single_spell_leaves_the_wheel_empty() {
        let cfg = StateConfig {
            lock_slot1_default_spell: true,
            ..mode_cfg(TriggerMode::Click, 2)
        };
        let mut rig = Rig::new(cfg, 5);
        // The thumb hovers a live 5-spell wheel first, so the count drops under a pad in use.
        assert_eq!(rig.frame(right(touch(NORTH))), None);
        assert_eq!(rig.sm.active_hover_spell(), Some(1));

        // With only 1 attuned spell and Slot 1 locked, the wheel stays cleanly empty/inert.
        rig.spells = 1;
        assert_eq!(rig.frame(right(click(NORTH))), None);
        assert_eq!(rig.sm.pads.right.hovered_target, None);
        assert_eq!(rig.sm.active_hover_spell(), None);
    }

    /// Idle `Slot1LockInput` with the lock on and 5 attuned spells, at 100 ms per frame so the
    /// 500 ms restore grace runs out on the fifth idle frame.
    fn lock_input(trigger_mode: TriggerMode) -> Slot1LockInput {
        Slot1LockInput {
            lock_enabled: true,
            trigger_mode,
            slot_count: 5,
            allow_update: true,
            dt_ms: 100.0,
            ..Default::default()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_click_mode_yields_to_touchpad_cast_and_restores_slot1_after_grace() {
        // Pins Slot 1 while idle, yields during a touchpad cast, holds for the post-cast buffer
        // grace window, then snaps back to Slot 1.
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::Click);

        assert_eq!(lock.step(idle), Some(0));
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                ..idle
            }),
            None
        );
        // 400ms elapsed (< 500ms grace): still yields so buffered casts finish on the touchpad
        // spell.
        for _ in 0..4 {
            assert_eq!(lock.step(idle), None);
        }
        // 500ms elapsed (>= 500ms grace): restores Slot 1.
        assert_eq!(lock.step(idle), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_click_mode_physical_cast_during_grace_restores_slot1_at_once() {
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::Click);

        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                ..idle
            }),
            None
        );
        assert_eq!(
            lock.step(Slot1LockInput {
                physical_button_held: true,
                ..idle
            }),
            Some(0)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_hover_only_selects_hovered_spell_and_reverts_on_lift() {
        // Idle pins Slot 1; hovering Slot 3 selects Slot 3; lifting without casting reverts
        // immediately.
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::HoverOnly);

        assert_eq!(lock.step(idle), Some(0));
        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(2),
                ..idle
            }),
            Some(2)
        );
        assert_eq!(lock.step(idle), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_hover_only_keeps_hovered_spell_through_lift_while_r1_is_held() {
        // Hovering Slot 3, holding R1 to charge, and lifting off the trackpad mid-charge keeps
        // Slot 3 selected until R1 releases + buffer grace expires, then reverts to Slot 1.
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::HoverOnly);

        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(2),
                physical_button_held: true,
                ..idle
            }),
            Some(2)
        );
        // Lifted off pad while still holding R1 -> keeps Slot 3 (returns None).
        assert_eq!(
            lock.step(Slot1LockInput {
                physical_button_held: true,
                ..idle
            }),
            None
        );
        // R1 released: 400ms elapsed -> still in 500ms buffer grace.
        for _ in 0..4 {
            assert_eq!(lock.step(idle), None);
        }
        // 500ms elapsed -> reverts cleanly to Slot 1.
        assert_eq!(lock.step(idle), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_hover_only_fresh_r1_off_pad_during_grace_restores_slot1() {
        // Releasing R1 after lifting, then pressing a FRESH R1 during the 500ms grace window
        // with no thumb on the pad immediately restores Slot 1 instead of recasting Slot 3.
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::HoverOnly);
        let r1_off_pad = Slot1LockInput {
            physical_button_held: true,
            ..idle
        };

        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(2),
                physical_button_held: true,
                ..idle
            }),
            Some(2)
        );
        // Lift thumb and release R1 -> inside 500ms grace (keeps Slot 3 for roll-buffered tap).
        assert_eq!(lock.step(idle), None);
        // Fresh R1 press off-pad before grace expires -> immediately restores Slot 1.
        assert_eq!(lock.step(r1_off_pad), Some(0));
        // Kept in this test because it continues the same press: R1 still held off-pad on the
        // next frame, with no hover and the grace cleared, stays locked on Slot 1.
        assert_eq!(lock.step(r1_off_pad), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_hover_only_fresh_hover_during_grace_clears_the_old_grace() {
        // Switching to a fresh hovered spell during grace clears the old grace so peeking +
        // lifting on the new spell reverts immediately.
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::HoverOnly);

        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(2),
                physical_button_held: true,
                ..idle
            }),
            Some(2)
        );
        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(3),
                ..idle
            }),
            Some(3)
        );
        assert_eq!(lock.step(idle), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_toggled_off_mid_grace_passes_hover_edges_and_pins_again_when_re_enabled() {
        // Toggling lock off mid-grace clears stale grace and passes HoverOnly edge transitions
        // through; toggling lock back on immediately pins Slot 1 when idle.
        let mut lock = Slot1LockController::new();
        let idle = lock_input(TriggerMode::HoverOnly);
        let unlocked = Slot1LockInput {
            lock_enabled: false,
            ..idle
        };

        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(2),
                physical_button_held: true,
                ..idle
            }),
            Some(2)
        );
        assert_eq!(
            lock.step(Slot1LockInput {
                hover_edge_slot: Some(4),
                ..unlocked
            }),
            Some(4)
        );
        assert_eq!(lock.step(unlocked), None);
        assert_eq!(lock.step(idle), Some(0));
    }

    /// HoverOnly with Slot 2 reserved for the catalyst Heavy Attack and a primary cap of 4.
    fn heavy_slot2_wheel_cfg() -> StateConfig {
        StateConfig {
            trigger_mode: TriggerMode::HoverOnly,
            primary_pad_max_spells: 4,
            lock_slot1_default_spell: false,
            catalyst_heavy_casts_slot2: true,
            ..test_base_cfg()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_excludes_slot2_from_wheel() {
        // 5 spells with Slot 2 excluded -> Right pad has 4 zones [0, 2, 3, 4] (N, E, S, W).
        let mut rig = Rig::new(heavy_slot2_wheel_cfg(), 5);

        let _ = rig.frame(right(touch(NORTH)));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(0)));
        let _ = rig.frame(right(touch(EAST)));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(2)));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_setting_alone_keeps_slot2_on_the_wheel_while_r2_cannot_cast_it() {
        // 5 spells with nothing reserved -> Right pad has the first 4 [0, 1, 2, 3] (N, E, S, W)
        // and Left the overflow [4].
        let mut rig = Rig::new(heavy_slot2_wheel_cfg(), 5).r2_cannot_cast_slot2();

        let _ = rig.frame(right(touch(EAST)));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(1)));
        assert_eq!(rig.sm.hover_select_spell(), Some(1));
        let _ = rig.frame(left(touch(NORTH)));
        assert_eq!(rig.sm.pads.left.hovered_target, Some(Spell(4)));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_and_slot1_lock_together_exclude_both_slots_from_wheel() {
        let mut rig = Rig::new(heavy_slot2_wheel_cfg(), 6);
        // Only Slot 2 is excluded at first, so the Slot 1 lock turns on under a pad in use.
        let _ = rig.frame(right(touch(NORTH)));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(0)));

        // With BOTH Slot 1 and Slot 2 excluded, 6 spells -> Right pad has [2, 3, 4, 5].
        rig.cfg.lock_slot1_default_spell = true;
        let _ = rig.frame(right(touch(NORTH)));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(2)));
        let _ = rig.frame(right(touch(EAST)));
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Spell(3)));
    }

    /// Idle `HeavySlot2Input` for an eligible catalyst with 5 attuned spells, Slot 2 at raw slot
    /// 1 and `current_raw_slot` selected, at 100 ms per frame so the 500 ms restore grace runs
    /// out on the fifth idle frame.
    fn heavy_input(current_raw_slot: i32) -> HeavySlot2Input {
        HeavySlot2Input {
            enabled: true,
            allow_update: true,
            attuned_spell_count: 5,
            eligible: true,
            current_raw_slot,
            slot2_raw_slot: 1,
            min_pulse_frames: 2,
            dt_ms: 100.0,
            ..Default::default()
        }
    }

    /// `R2` swallowed with no Slot 2 cast: what a held `R2` yields while a touchpad cast has
    /// priority, and afterwards until `R2` is released.
    fn r2_suppressed() -> HeavySlot2Action {
        HeavySlot2Action {
            suppress_strong_attack: true,
            ..Default::default()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_quick_tap_emits_min_pulse_and_restores_previous_slot_after_grace() {
        let mut heavy = HeavySlot2Controller::new();
        // Two taps on one controller, kept together because the second tap only saves and
        // restores its own slot if the first one ended cleanly.
        for previous_slot in [3, 4] {
            let idle = heavy_input(previous_slot);
            let on_slot2 = HeavySlot2Input {
                current_raw_slot: 1,
                ..idle
            };

            assert_eq!(
                heavy.step(HeavySlot2Input {
                    physical_strong_attack: true,
                    ..idle
                }),
                HeavySlot2Action {
                    suppress_strong_attack: true,
                    cast_slot2: true,
                    cast_started: true,
                    restore_raw_slot: None,
                }
            );
            // Released on frame 2: finishes remaining 1 min_pulse frame with selected_slot now on
            // Slot 2.
            assert_eq!(
                heavy.step(on_slot2),
                HeavySlot2Action {
                    cast_slot2: true,
                    ..Default::default()
                }
            );
            // 400ms elapsed (< 500ms grace): stays on Slot 2 for roll-buffered R2 cast.
            for _ in 0..4 {
                assert_eq!(heavy.step(on_slot2), HeavySlot2Action::default());
            }
            // 500ms elapsed: restores the slot selected before R2.
            assert_eq!(
                heavy.step(on_slot2),
                HeavySlot2Action {
                    restore_raw_slot: Some(previous_slot),
                    ..Default::default()
                }
            );
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_second_tap_during_grace_keeps_the_original_slot_and_r1_restores_it_at_once() {
        // Back-to-back R2 tap during grace preserves the ORIGINAL prior slot (3), NOT Slot 2 (1),
        // and pressing physical R1 during grace restores prior slot immediately.
        let mut heavy = HeavySlot2Controller::new();
        let idle = heavy_input(3);
        let on_slot2 = HeavySlot2Input {
            current_raw_slot: 1,
            ..idle
        };
        let r2_on_slot2 = HeavySlot2Input {
            physical_strong_attack: true,
            ..on_slot2
        };

        let _ = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..idle
        });
        let _ = heavy.step(on_slot2); // finish min pulse
        let _ = heavy.step(on_slot2); // 100ms into grace (slot is still 1)
        // Second R2 press while slot is still 1 -> must NOT clobber saved_raw_slot (3).
        let b1 = heavy.step(r2_on_slot2);
        assert!(b1.cast_slot2 && b1.cast_started && b1.suppress_strong_attack);
        // Hold R2 for charging -> keeps suppressing StrongAttack and injecting cast_slot2.
        let b2 = heavy.step(r2_on_slot2);
        assert!(b2.cast_slot2 && !b2.cast_started && b2.suppress_strong_attack);
        // Release R2 -> exits active on next idle frame, then physical R1 immediately restores
        // slot 3.
        let b3 = heavy.step(HeavySlot2Input {
            physical_cast_held: true,
            ..on_slot2
        });
        assert_eq!(b3.restore_raw_slot, Some(3));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_manual_slot_switch_during_grace_cancels_the_restore() {
        // Manual slot switch (D-pad Up or HoverOnly override) during grace cancels prior-slot
        // restore.
        let mut heavy = HeavySlot2Controller::new();
        let idle = heavy_input(3);
        let on_slot2 = HeavySlot2Input {
            current_raw_slot: 1,
            ..idle
        };

        let _ = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..idle
        });
        let _ = heavy.step(on_slot2); // finish min pulse
        assert_eq!(
            heavy.step(HeavySlot2Input {
                external_slot_override: true,
                ..on_slot2
            }),
            HeavySlot2Action::default()
        );
        for _ in 0..6 {
            assert_eq!(heavy.step(on_slot2), HeavySlot2Action::default());
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_touchpad_cast_interrupting_r2_hold_keeps_r2_suppressed_until_release() {
        let mut heavy = HeavySlot2Controller::new();
        let idle = heavy_input(3);
        let r2 = HeavySlot2Input {
            physical_strong_attack: true,
            ..idle
        };

        let _ = heavy.step(r2);
        assert_eq!(
            heavy.step(HeavySlot2Input {
                touchpad_cast_active: true,
                current_raw_slot: 1,
                ..r2
            }),
            r2_suppressed()
        );
        // Even after touchpad cast ends, holding the same R2 stays suppressed and does not
        // restart/bonk.
        assert_eq!(
            heavy.step(HeavySlot2Input {
                current_raw_slot: 4,
                ..r2
            }),
            r2_suppressed()
        );
        // Releasing R2 clears suppression.
        assert_eq!(heavy.step(idle), HeavySlot2Action::default());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_defers_restoration_to_slot1_lock_when_it_is_enabled() {
        // With lock_slot1_enabled = true, HeavySlot2Controller defers restoration to
        // Slot1LockController.
        let mut heavy = HeavySlot2Controller::new();
        let locked = HeavySlot2Input {
            lock_slot1_enabled: true,
            ..heavy_input(3)
        };
        let locked_on_slot2 = HeavySlot2Input {
            current_raw_slot: 1,
            ..locked
        };

        let _ = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..locked
        });
        let _ = heavy.step(locked_on_slot2);
        for _ in 0..6 {
            assert_eq!(heavy.step(locked_on_slot2), HeavySlot2Action::default());
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_ineligible_weapon_passes_r2_through() {
        // Ineligible weapon (melee sword / weapon catalyst) passes R2 through untouched.
        let mut heavy = HeavySlot2Controller::new();
        let ineligible_r2 = HeavySlot2Input {
            eligible: false,
            physical_strong_attack: true,
            ..heavy_input(3)
        };

        assert_eq!(heavy.step(ineligible_r2), HeavySlot2Action::default());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_hover_switch_while_r2_held_replays_on_release_without_stale_restore() {
        // HoverOnly + Lock Slot 1 OFF: sliding thumb from Spell A -> Spell B while holding R2
        // clears stale saved_raw_slot and replays the deferred hover switch to B on release.
        let mut heavy = HeavySlot2Controller::new();
        let mut lock = Slot1LockController::new();
        let heavy_idle = heavy_input(2); // Spell A (compact 2)
        let heavy_on_slot2 = HeavySlot2Input {
            current_raw_slot: 1,
            ..heavy_idle
        };
        let lock_idle = Slot1LockInput {
            lock_enabled: false,
            ..lock_input(TriggerMode::HoverOnly)
        };

        // Start holding R2 while Spell A (raw 2) is selected.
        let h1 = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..heavy_idle
        });
        assert!(h1.cast_slot2);
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                hovered_slot: Some(2),
                ..lock_idle
            }),
            None
        );
        // Slide thumb to Spell B (compact 3) while R2 is still held.
        let h2 = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            external_slot_override: true,
            ..heavy_on_slot2
        });
        assert!(h2.cast_slot2);
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                hovered_slot: Some(3),
                hover_edge_slot: Some(3),
                ..lock_idle
            }),
            None
        );
        // Release R2 (min_pulse already satisfied during the 2-frame hold) -> emits deferred
        // Spell B immediately and never restores stale Spell A after grace.
        let h3 = heavy.step(heavy_on_slot2);
        assert!(!h3.cast_slot2 && h3.restore_raw_slot.is_none());
        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(3),
                ..lock_idle
            }),
            Some(3)
        );
        // Keep `current_raw_slot` on Slot 2 past the 500ms grace: only the mid-hold override
        // clearing `saved_raw_slot` (not the "slot changed elsewhere" drop) can prevent a restore.
        for _ in 0..6 {
            assert_eq!(heavy.step(heavy_on_slot2), HeavySlot2Action::default());
        }
    }

    /// Locked HoverOnly `Slot1LockController` with the thumb resting on Spell X (compact 2) and
    /// an `R2` Slot 2 cast active on the latest frame, plus that resting-thumb input. The cast
    /// has just armed the 500 ms post-cast grace.
    fn slot1_lock_resting_on_spell_during_r2_cast() -> (Slot1LockController, Slot1LockInput) {
        let mut lock = Slot1LockController::new();
        let resting = Slot1LockInput {
            hovered_slot: Some(2),
            ..lock_input(TriggerMode::HoverOnly)
        };
        assert_eq!(lock.step(resting), Some(2));
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                ..resting
            }),
            None
        );
        (lock, resting)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_stationary_hover_holds_grace_after_r2_cast_then_returns_to_hovered_spell() {
        // HoverOnly + Lock Slot 1 ON: stationary thumb on Spell X (compact 2) while tapping R2
        // holds the 500ms buffer grace before returning to X.
        let (mut lock, resting) = slot1_lock_resting_on_spell_during_r2_cast();

        // R2 ends: 400ms elapsed (< 500ms grace) with stationary thumb on 2 -> keeps Slot 2 (None).
        for _ in 0..4 {
            assert_eq!(lock.step(resting), None);
        }
        // 500ms elapsed -> returns to hovered Spell X (2).
        assert_eq!(lock.step(resting), Some(2));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_r1_during_post_cast_grace_selects_the_hovered_spell_at_once() {
        let (mut lock, resting) = slot1_lock_resting_on_spell_during_r2_cast();

        assert_eq!(
            lock.step(Slot1LockInput {
                physical_button_held: true,
                ..resting
            }),
            Some(2)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_moving_to_another_spell_during_post_cast_grace_selects_it_at_once() {
        let (mut lock, resting) = slot1_lock_resting_on_spell_during_r2_cast();

        assert_eq!(
            lock.step(Slot1LockInput {
                hovered_slot: Some(3),
                ..resting
            }),
            Some(3)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_r2_pressed_during_touchpad_cast_stays_suppressed_until_release() {
        // R2 rising edge during an active touchpad cast is suppressed until R2 releases (no bonk).
        let mut heavy = HeavySlot2Controller::new();
        let idle = heavy_input(2);
        let r2 = HeavySlot2Input {
            physical_strong_attack: true,
            ..idle
        };

        assert_eq!(
            heavy.step(HeavySlot2Input {
                touchpad_cast_active: true,
                ..r2
            }),
            r2_suppressed()
        );
        // Touchpad cast finishes while R2 is still held -> stays suppressed without bonking.
        assert_eq!(heavy.step(r2), r2_suppressed());
        assert_eq!(heavy.step(idle), HeavySlot2Action::default());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_losing_eligibility_or_updates_mid_hold_clears_cast_and_suppression() {
        // Each case is a fresh R2 hold that then loses one precondition on its second frame.
        let r2 = HeavySlot2Input {
            physical_strong_attack: true,
            ..heavy_input(2)
        };
        for dropped in [
            HeavySlot2Input {
                eligible: false,
                current_raw_slot: 1,
                ..r2
            },
            HeavySlot2Input {
                allow_update: false,
                current_raw_slot: 1,
                ..r2
            },
        ] {
            let mut heavy = HeavySlot2Controller::new();
            let _ = heavy.step(r2);
            assert_eq!(
                heavy.step(dropped),
                HeavySlot2Action::default(),
                "{dropped:?}"
            );
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_leaves_slot_alone_while_blocked_and_resumes_fresh() {
        // `game.rs` clears `allow_update` while the controller is disconnected: the lock must not
        // pin Slot 1, and on reconnect must not carry a stale post-cast grace window.
        for trigger_mode in [TriggerMode::Click, TriggerMode::HoverOnly] {
            let mut lock = Slot1LockController::new();
            let base = Slot1LockInput {
                dt_ms: 16.0,
                ..lock_input(trigger_mode)
            };
            let blocked = Slot1LockInput {
                allow_update: false,
                ..base
            };

            assert_eq!(lock.step(base), Some(0));
            assert_eq!(
                lock.step(Slot1LockInput {
                    cast_active: true,
                    ..base
                }),
                None
            );
            for _ in 0..3 {
                assert_eq!(lock.step(blocked), None);
                assert_eq!(
                    lock.step(Slot1LockInput {
                        physical_button_held: true,
                        ..blocked
                    }),
                    None
                );
            }
            assert_eq!(lock.step(base), Some(0));
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_r2_held_across_block_does_not_cast_until_pressed_again() {
        // A disconnect (`allow_update` false in `game.rs`) while `R2` is held must not turn the
        // still-held `R2` into a fresh Slot 2 cast on reconnect; only a new press casts.
        let mut heavy = HeavySlot2Controller::new();
        let base = HeavySlot2Input {
            dt_ms: 16.0,
            ..heavy_input(2)
        };
        let held = HeavySlot2Input {
            physical_strong_attack: true,
            ..base
        };
        let blocked = HeavySlot2Input {
            allow_update: false,
            ..held
        };

        assert!(heavy.step(held).cast_started);
        assert_eq!(heavy.step(blocked), HeavySlot2Action::default());
        assert_eq!(heavy.step(blocked), HeavySlot2Action::default());
        assert_eq!(heavy.step(held), HeavySlot2Action::default());
        assert_eq!(heavy.step(base), HeavySlot2Action::default());
        let pressed = heavy.step(held);
        assert!(pressed.cast_started && pressed.cast_slot2);
    }

    /// Consumables on the Left pad beside Spells on the Right, with soft-press and Stage 2
    /// thresholds a hard press clears. With Slot 1 locked, 5 Quick Items map [1, 2, 3, 4] to
    /// N/E/S/W.
    fn consumables_cfg(trigger_mode: TriggerMode) -> StateConfig {
        StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Spells,
            lock_slot1_default_consumable: true,
            pressure_click_threshold: 0.20,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.40,
            ..mode_cfg(trigger_mode, 2)
        }
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn consumable_click_previews_on_touch_and_hard_press_is_one_pulse_without_charge_latch() {
        let mut rig = Rig::new(consumables_cfg(TriggerMode::Click), 6).consumables(5);

        // Light touch on North (p=0.10) previews item 1 without activating.
        assert_eq!(rig.frame(left(touch(NORTH).p(0.10))), None);
        assert_eq!(rig.sm.pads.left.hovered_target, Some(Consumable(1)));
        assert_eq!(rig.sm.active_hover_consumable(), Some(1));

        // Hard press past Stage 2 threshold (p=0.95 >= 0.40) triggers a single tap pulse
        // (2 frames), NEVER latches Stage 2 charge lock, and stops cleanly even if the thumb
        // stays held down.
        let hard = left(click(NORTH).p(0.95));
        assert_eq!(rig.frame(hard), Some(press(Left, Consumable(1))));
        assert!(!rig.sm.pads.left.effective_charge_pressed);
        assert_ne!(rig.sm.charge_locked_pad(), Some(Left));
        assert_eq!(rig.frame(hard), Some(hold(Left, Consumable(1))));
        // Frame 3 while still holding click -> pulse ends cleanly (no held repeat!).
        assert_eq!(rig.frame(hard), None);
        // Releasing the thumb in Click mode uses nothing.
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn consumable_touch_release_uses_item_on_lift_and_ignores_hard_squeeze() {
        let mut rig = Rig::new(consumables_cfg(TriggerMode::TouchRelease), 6).consumables(5);

        // Slide to East (item 2), squeeze hard (must NOT Stage-2 fire), lift -> uses item 2.
        assert_eq!(rig.frame(left(click(EAST).p(1.2))), None);
        assert_eq!(rig.frame(lifted()), Some(press(Left, Consumable(2))));
        // The use is one 2-frame pulse.
        assert_eq!(rig.frame(lifted()), Some(hold(Left, Consumable(2))));
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn consumable_touch_immediate_uses_item_on_zone_entry() {
        let mut rig = Rig::new(consumables_cfg(TriggerMode::TouchImmediate), 6).consumables(5);

        // Entering South (item 3) uses immediately.
        assert_eq!(
            rig.frame(left(touch(SOUTH).p(0.3))),
            Some(press(Left, Consumable(3)))
        );

        // Switching to HoverOnly cancels the remaining frame of the item pulse.
        rig.cfg.trigger_mode = TriggerMode::HoverOnly;
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_selects_spell_and_consumable_hover_edges_independently() {
        // Independent Spell (Right) and Consumable (Left) hover-select edges!
        let cfg = StateConfig {
            rotate_consumable_zones_half_step: true,
            ..consumables_cfg(TriggerMode::HoverOnly)
        };
        let mut rig = Rig::new(cfg, 4).consumables(5);
        // Left NW with half-step rotation -> zone 3 -> item 4.
        let both = pads(touch((-0.6, -0.6)).p(0.3), touch(NORTH).p(0.3));

        assert_eq!(rig.frame(both), None);
        assert_eq!(rig.sm.hover_select_spell(), Some(0));
        assert_eq!(rig.sm.active_hover_spell(), Some(0));
        assert_eq!(rig.sm.hover_select_consumable(), Some(4));
        assert_eq!(rig.sm.active_hover_consumable(), Some(4));
        // Stationary hold does not re-emit hover edge.
        assert_eq!(rig.frame(both), None);
        assert_eq!(rig.sm.hover_select_spell(), None);
        assert_eq!(rig.sm.hover_select_consumable(), None);
        assert_eq!(rig.sm.active_hover_spell(), Some(0));
        assert_eq!(rig.sm.active_hover_consumable(), Some(4));
    }

    /// Consumables (Slot 1 unlocked) on the Left pad beside Spells on the Right, hardware click
    /// only: 4 items and 4 spells each map 0..4 to N/E/S/W.
    fn spells_and_consumables_cfg() -> StateConfig {
        StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Spells,
            lock_slot1_default_consumable: false,
            ..mode_cfg(TriggerMode::Click, 2)
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn simultaneous_spell_and_consumable_clicks_resolve_to_the_right_pad() {
        // A rig stepped through the tie and to the end of the winner's pulse.
        let after_tie = || {
            let mut rig = Rig::new(spells_and_consumables_cfg(), 4)
                .consumables(4)
                .non_chargeable();
            // Triggering both pads on the exact same frame resolves deterministically (Right
            // wins tie).
            assert_eq!(
                rig.frame(pads(click(EAST).p(0.5), click(NORTH).p(0.5))),
                Some(press(Right, Spell(0)))
            );
            assert_eq!(rig.frame(lifted()), Some(hold(Right, Spell(0))));
            assert_eq!(rig.frame(lifted()), None);
            rig
        };

        // The losing click is dropped, not queued. Both checks run on the first frame after the
        // pulse, each on its own rig: with the pads lifted nothing fires, and a fresh Left click
        // fires at once.
        assert_eq!(after_tie().frame(lifted()), None);
        assert_eq!(
            after_tie().frame(left(click(EAST).p(0.5))),
            Some(press(Left, Consumable(1)))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn consumable_click_routes_cast_and_blocked_haptics_to_its_own_pad() {
        let mut rig = Rig::new(spells_and_consumables_cfg(), 4)
            .consumables(4)
            .non_chargeable();

        // Click Left (Consumables) -> triggers Consumable(1) and routes CastClick / BlockedSoft
        // to Left.
        let action = rig.frame(left(click(EAST).p(0.5)));
        assert_eq!(action, Some(press(Left, Consumable(1))));
        let haptic_input = rig.haptic_input(action, Right);
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                cast_succeeded: true,
                ..haptic_input
            }),
            Some((Left, HapticEvent::CastClick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                cast_blocked: true,
                ..haptic_input
            }),
            Some((Left, HapticEvent::BlockedSoft))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn consumable_hover_ticks_on_its_pad_while_a_disabled_pad_stays_silent() {
        // Hover crossing on Left consumable emits HoverTick on Left; Disabled Right stays silent.
        let cfg = StateConfig {
            right_pad_assignment: PadAssignment::Disabled,
            ..spells_and_consumables_cfg()
        };
        let mut rig = Rig::new(cfg, 4).consumables(4).non_chargeable();

        let action = rig.frame(pads(touch(NORTH).p(0.2), click(NORTH).p(0.9)));
        assert_eq!(action, None);
        assert!(rig.sm.pads.left.zone_crossed);
        assert!(!rig.sm.pads.right.zone_crossed);
        assert_eq!(rig.sm.pads.right.hovered_target, None);
        assert_eq!(
            select_frame_haptic(rig.haptic_input(action, Left)),
            Some((Left, HapticEvent::HoverTick))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn simultaneous_consumable_and_overflow_clicks_resolve_to_the_primary_left_pad() {
        // Consumables (Left) + ConsumableOverflow (Right): Left primary wins simultaneous click.
        let cfg = StateConfig {
            right_pad_assignment: PadAssignment::ConsumableOverflow,
            primary_pad_max_consumables: 4,
            ..spells_and_consumables_cfg()
        };
        let mut rig = Rig::new(cfg, 4).consumables(7).non_chargeable();

        assert_eq!(
            rig.frame(pads(click(NORTH).p(0.5), click(NORTH).p(0.5))),
            Some(press(Left, Consumable(0)))
        );
        assert_eq!(rig.sm.pads.right.hovered_target, Some(Consumable(4)));
        // The losing overflow click is dropped, not queued behind the winning pulse: nothing
        // fires on the frame the pulse ends or on the one after it.
        assert_eq!(rig.frame(lifted()), Some(hold(Left, Consumable(0))));
        assert_eq!(rig.frame(lifted()), None);
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn consumable_trigger_mid_spell_charge_cancels_the_charge_through_a_release_gap() {
        // Consumable trigger arriving mid-spell-charge inserts a 1-frame release gap,
        // cancels the spell charge lock cleanly, and emits the consumable on the next tick.
        let cfg = StateConfig {
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.40,
            ..spells_and_consumables_cfg()
        };
        let mut rig = Rig::new(cfg, 4).consumables(4);

        assert_eq!(
            rig.frame(right(click(NORTH).p(0.90))),
            Some(press(Right, Spell(0)).lock_engaged())
        );
        assert_eq!(rig.sm.charge_locked_pad(), Some(Right));

        let left_interrupt = pads(click(EAST).p(0.50), click(NORTH).p(0.90));
        // Frame 1: 1-frame release gap cancels spell charge and queues consumable.
        assert_eq!(rig.frame(left_interrupt), None);
        assert_ne!(rig.sm.charge_locked_pad(), Some(Right));
        // Frame 2: queued consumable fires cleanly.
        assert_eq!(rig.frame(left_interrupt), Some(press(Left, Consumable(1))));
    }

    /// Click-mode Hardswaps on Right with HardswapOverflow on Left under `MatchPad`: a pool of 6
    /// weapons with a primary cap of 4, soft press at 0.20 and Stage 2 at 0.40.
    fn match_pad_hardswap_cfg() -> StateConfig {
        StateConfig {
            right_pad_assignment: PadAssignment::Hardswaps,
            left_pad_assignment: PadAssignment::HardswapOverflow,
            hardswap_hand: HardswapHand::MatchPad,
            hardswap_max_weapons: 6,
            primary_pad_max_hardswaps: 4,
            trigger_mode: TriggerMode::Click,
            pressure_click_threshold: 0.20,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.40,
            min_cast_pulse_frames: 2,
            ..StateConfig::default()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_click_is_one_pulse_without_charge_latch_and_overflow_pad_targets_its_own_hand() {
        let right_hand_weapon0 = Hardswap {
            weapon_index: 0,
            is_right_hand: true,
        };
        let hard = right(click(NORTH).p(0.90));
        // A rig stepped through one Right-pad Hardswap to the end of its pulse.
        let after_pulse = || {
            let mut rig = Rig::new(match_pad_hardswap_cfg(), 4)
                .consumables(4)
                .weapons(8);
            // Light touch previews without swapping.
            assert_eq!(rig.frame(right(touch(NORTH).p(0.10))), None);
            assert_eq!(rig.sm.pads.right.hovered_target, Some(right_hand_weapon0));

            // Heavy press past Stage 2 executes a crisp single Hardswap to Right Hand with NO
            // charge lock.
            assert_eq!(rig.frame(hard), Some(press(Right, right_hand_weapon0)));
            // Frame 2 is pulse continuation (`is_new_press: false`), Frame 3 completes even if
            // still clicked.
            assert_eq!(rig.frame(hard), Some(hold(Right, right_hand_weapon0)));
            assert_eq!(rig.frame(hard), None);
            rig
        };

        // Both checks run on the first frame after the pulse, each on its own rig. Still clicked,
        // nothing fires: no swap was queued behind the pulse.
        assert_eq!(after_pulse().frame(hard), None);
        // Kept in this test because it follows the finished pulse: a soft press on the other pad
        // fires at once. Overflow Left pad targets Left Hand under MatchPad and indexes weapon 4
        // (North of 2-item overflow).
        assert_eq!(
            after_pulse().frame(left(touch(NORTH).p(0.25))),
            Some(press(
                Left,
                Hardswap {
                    weapon_index: 4,
                    is_right_hand: false
                }
            ))
        );
    }

    /// HoverOnly with Spells on Right and Hardswaps (Active Left Hand, pool of 4) on Left, soft
    /// press at 0.20.
    fn hover_only_hardswap_cfg() -> StateConfig {
        StateConfig {
            right_pad_assignment: PadAssignment::Spells,
            left_pad_assignment: PadAssignment::Hardswaps,
            hardswap_hand: HardswapHand::LeftActive,
            hardswap_max_weapons: 4,
            trigger_mode: TriggerMode::HoverOnly,
            pressure_click_threshold: 0.20,
            lock_slot1_default_spell: false,
            catalyst_heavy_casts_slot2: false,
            min_cast_pulse_frames: 2,
            ..StateConfig::default()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_hardswap_pad_executes_on_soft_press_while_spells_pad_only_hover_selects() {
        // HoverOnly mode: Spells pad hover-selects only (never casts), while Hardswaps pad
        // falls back to Click (both soft-press and hardware click) and executes cleanly!
        let mut rig = Rig::new(hover_only_hardswap_cfg(), 4)
            .consumables(4)
            .weapons(6);
        let right_click = click(EAST).p(0.80);
        let left_hand_weapon1 = Hardswap {
            weapon_index: 1,
            is_right_hand: false,
        };

        // Spells pad updates hover_select_spell(1) without casting; light touch on Hardswaps
        // previews only.
        assert_eq!(rig.frame(pads(touch(EAST).p(0.08), right_click)), None);
        assert_eq!(rig.sm.hover_select_spell(), Some(1));
        assert_eq!(rig.sm.pads.left.hovered_target, Some(left_hand_weapon1));

        // Soft-press on Left Hardswaps pad executes weapon 1 into Active Left Hand even in
        // HoverOnly!
        assert_eq!(
            rig.frame(pads(touch(EAST).p(0.25), right_click)),
            Some(press(Left, left_hand_weapon1))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_hardswap_hardware_click_requeues_through_the_release_gap() {
        // Hardware click fallback in HoverOnly with soft-press disabled
        // (`pressure_click_threshold: 0.0`) plus rapid back-to-back Hardswap requeue through
        // `pending_cast` during an active pulse.
        let cfg = StateConfig {
            pressure_click_threshold: 0.0,
            ..hover_only_hardswap_cfg()
        };
        let mut rig = Rig::new(cfg, 4).consumables(4).weapons(6);

        assert_eq!(
            rig.frame(left(click(NORTH).p(0.05))),
            Some(press(
                Left,
                Hardswap {
                    weapon_index: 0,
                    is_right_hand: false
                }
            ))
        );
        // Release click (pulse still has 1 frame remaining), then click another zone immediately
        // -> HoverOnly preserves the pending Hardswap across the 1-frame release gap!
        let _ = rig.frame(left(touch(EAST).p(0.05)));
        assert_eq!(rig.frame(left(click(EAST).p(0.05))), None);
        assert_eq!(
            rig.frame(left(click(EAST).p(0.05))),
            Some(press(
                Left,
                Hardswap {
                    weapon_index: 1,
                    is_right_hand: false
                }
            ))
        );
    }

    /// Hardswaps (Active Right Hand, pool of 4) on Right with Left disabled and a 1-frame pulse.
    fn right_hand_hardswap_cfg(trigger_mode: TriggerMode) -> StateConfig {
        StateConfig {
            trigger_mode,
            right_pad_assignment: PadAssignment::Hardswaps,
            left_pad_assignment: PadAssignment::Disabled,
            hardswap_hand: HardswapHand::RightActive,
            hardswap_max_weapons: 4,
            min_cast_pulse_frames: 1,
            ..StateConfig::default()
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_touch_release_swaps_on_lift() {
        let cfg = right_hand_hardswap_cfg(TriggerMode::TouchRelease);
        let mut rig = Rig::new(cfg, 0).weapons(4).non_chargeable();

        assert_eq!(rig.frame(right(touch(EAST).p(0.1))), None);
        assert_eq!(
            rig.frame(lifted()),
            Some(press(
                Right,
                Hardswap {
                    weapon_index: 1,
                    is_right_hand: true
                }
            ))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_touch_release_cancels_when_lifted_from_center() {
        let cfg = right_hand_hardswap_cfg(TriggerMode::TouchRelease);
        let mut rig = Rig::new(cfg, 0).weapons(4).non_chargeable();

        // Touch East, slide into center deadzone, then lift -> cleanly cancels with
        // None.
        let _ = rig.frame(right(touch(EAST).p(0.1)));
        let _ = rig.frame(right(touch(CENTER).p(0.1)));
        assert_eq!(rig.frame(lifted()), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_touch_immediate_swaps_on_zone_entry() {
        let cfg = right_hand_hardswap_cfg(TriggerMode::TouchImmediate);
        let mut rig = Rig::new(cfg, 0).weapons(4).non_chargeable();

        assert_eq!(
            rig.frame(right(touch(EAST).p(0.1))),
            Some(press(
                Right,
                Hardswap {
                    weapon_index: 1,
                    is_right_hand: true
                }
            ))
        );
    }

    /// Gameplay frame on foot with the stick deflected and nothing pressed. Hold Sprint runs at
    /// 16 ms per frame; Toggle Sprint at 50 ms, so three idle frames make up its 150 ms stop
    /// grace.
    fn sprint_input(toggle_sprint: bool) -> SprintDodgeInput {
        SprintDodgeInput {
            enabled: true,
            toggle_sprint,
            allow_gameplay: true,
            is_moving: true,
            dt_ms: if toggle_sprint { 50.0 } else { 16.0 },
            ..Default::default()
        }
    }

    /// Controller that has already seen one idle gameplay frame of `base`. A new controller has
    /// not seen gameplay yet and treats a `B` held on its first frame as a residual menu hold.
    fn sprint_ctrl_in_gameplay(base: SprintDodgeInput) -> SprintDodgeController {
        let mut ctrl = SprintDodgeController::new();
        assert_eq!(ctrl.step(base), SprintDodgeAction::default());
        ctrl
    }

    /// Toggle Sprint controller latched on by a paddle tap that has since been released, plus
    /// the idle moving input that keeps it sprinting.
    fn toggled_sprint_ctrl() -> (SprintDodgeController, SprintDodgeInput) {
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        assert!(
            ctrl.step(SprintDodgeInput {
                sprint_paddle_held: true,
                ..base
            })
            .sprint_active
        );
        assert!(ctrl.step(base).sprint_active);
        (ctrl, base)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn sprint_dodge_disabled_passes_through_and_reconnect_with_b_held_does_not_dodge() {
        let mut ctrl = SprintDodgeController::new();
        let base = sprint_input(false);
        let b_held = SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        };

        // Disabled (e.g. Steam Controller disconnected) passes everything through untouched.
        assert_eq!(
            ctrl.step(SprintDodgeInput {
                enabled: false,
                sprint_paddle_held: true,
                ..b_held
            }),
            SprintDodgeAction::default()
        );
        // Reconnecting while B/Circle is still physically held must pass through cleanly without
        // firing a spurious dodge or suppressing the ongoing hold.
        assert_eq!(ctrl.step(b_held), SprintDodgeAction::default());
        // Releasing the face button stays untouched too, and only then is a press a fresh dodge.
        assert_eq!(ctrl.step(base), SprintDodgeAction::default());
        assert!(ctrl.step(b_held).trigger_instant_dodge);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn sprint_dodge_b_press_dodges_at_once_then_suppresses_the_hold() {
        let base = sprint_input(false);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let b_held = SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        };

        // Frame 0 of pressing B/Circle: instant dodge rising edge (leave Backstep high for 1 frame).
        let f0 = ctrl.step(b_held);
        assert!(f0.trigger_instant_dodge);
        assert!(!f0.suppress_face_backstep_hold);
        assert!(!f0.sprint_active);

        // Frames 1..3 while B/Circle remains physically held: clear Backstep so Frame 1 triggers
        // the 1-frame release dodge and holding B never initiates sprinting.
        for _ in 0..3 {
            let hold = ctrl.step(b_held);
            assert!(!hold.trigger_instant_dodge);
            assert!(hold.suppress_face_backstep_hold);
            assert!(!hold.sprint_active);
        }

        // Releasing B/Circle clears suppression cleanly, and the next press dodges again.
        assert_eq!(ctrl.step(base), SprintDodgeAction::default());
        assert!(ctrl.step(b_held).trigger_instant_dodge);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hold_sprint_on_foot_needs_movement_and_never_touches_backstep() {
        let base = sprint_input(false);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let r5 = SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        };

        // Standing still on foot with R5 held does not force on-foot dash or report Sprinting.
        let idle_r5 = ctrl.step(SprintDodgeInput {
            is_moving: false,
            ..r5
        });
        assert!(!idle_r5.sprint_active);
        assert!(!idle_r5.set_on_foot_dash);
        assert_eq!(idle_r5.sprint_state, SprintState::Idle);

        // Holding back paddle (R5) while moving sprints immediately on foot via movement dash
        // WITHOUT touching Backstep, so releasing early never causes an accidental dodge roll.
        let s1 = ctrl.step(r5);
        assert!(s1.sprint_active);
        assert!(s1.set_on_foot_dash);
        assert!(!s1.inject_backstep_for_mount_or_ladder);
        assert!(!s1.suppress_face_backstep_hold);
        assert!(!s1.suppress_sp_move);
        assert_eq!(s1.sprint_state, SprintState::HoldSprint);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dodging_out_of_hold_sprint_pauses_the_dash_for_the_press_and_release_frames() {
        let base = sprint_input(false);
        let r5 = SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        };
        let r5_and_b = SprintDodgeInput {
            physical_face_dodge_held: true,
            ..r5
        };

        // The game rolls on the first frame without the dodge button after a short press, and
        // reads a running dash as a long press. So the dash stays off for both frames, whether
        // B is held on (the controller clears it) or was let go after one frame.
        for after_press in [r5_and_b, r5] {
            let mut ctrl = sprint_ctrl_in_gameplay(base);
            assert!(ctrl.step(r5).set_on_foot_dash);

            let press = ctrl.step(r5_and_b);
            assert!(press.trigger_instant_dodge);
            assert!(!press.suppress_face_backstep_hold);
            assert!(press.sprint_active);
            assert!(!press.set_on_foot_dash);

            let release = ctrl.step(after_press);
            assert!(!release.trigger_instant_dodge);
            assert!(!release.set_on_foot_dash);

            // The paddle is still held, so the sprint carries on after the roll.
            assert!(ctrl.step(after_press).set_on_foot_dash);

            // Releasing R5 cleanly returns to Idle with zero dodge trigger.
            let rel = ctrl.step(base);
            assert!(!rel.sprint_active);
            assert!(!rel.set_on_foot_dash);
            assert!(!rel.trigger_instant_dodge);
            assert_eq!(rel.sprint_state, SprintState::Idle);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn b_held_when_gameplay_resumes_is_suppressed_until_release() {
        let base = sprint_input(false);
        let mut ctrl = sprint_ctrl_in_gameplay(base);

        // Menu-open passthrough: even when physical B is reported false during `!allow_gameplay`,
        // resuming gameplay with B already held MUST suppress the residual hold rather than dodge.
        let in_menu = ctrl.step(SprintDodgeInput {
            allow_gameplay: false,
            sprint_paddle_held: true,
            ..base
        });
        assert_eq!(in_menu, SprintDodgeAction::default());
        let first_after_menu = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        });
        assert!(!first_after_menu.trigger_instant_dodge);
        assert!(first_after_menu.suppress_face_backstep_hold);

        // Releasing B ends the suppression, and the next press is a fresh dodge.
        assert_eq!(ctrl.step(base), SprintDodgeAction::default());
        let fresh_press = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        });
        assert!(fresh_press.trigger_instant_dodge);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hold_sprint_on_torrent_injects_backstep_and_guards_the_dismount_frame() {
        let base = sprint_input(false);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let r5 = SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        };

        // Stationary Torrent boost.
        let mount0 = ctrl.step(SprintDodgeInput {
            is_moving: false,
            is_mounted: true,
            ..r5
        });
        assert!(mount0.sprint_active);
        assert!(!mount0.set_on_foot_dash);
        assert!(mount0.inject_backstep_for_mount_or_ladder);
        assert!(mount0.suppress_sp_move);

        // Dismounting while R5 is still held ends Backstep injection and suppresses sp_move on
        // the transition frame so it cannot cause an accidental roll on landing.
        let dismount = ctrl.step(r5);
        assert!(dismount.sprint_active);
        assert!(dismount.set_on_foot_dash);
        assert!(!dismount.inject_backstep_for_mount_or_ladder);
        assert!(dismount.suppress_sp_move);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn sprint_interrupted_on_a_ladder_or_mount_still_guards_the_backstep_release() {
        let gameplay_blocked = |i: SprintDodgeInput| SprintDodgeInput {
            allow_gameplay: false,
            ..i
        };
        let disconnected = |i: SprintDodgeInput| SprintDodgeInput {
            enabled: false,
            ..i
        };
        let interrupts: [fn(SprintDodgeInput) -> SprintDodgeInput; 2] =
            [gameplay_blocked, disconnected];
        let base = SprintDodgeInput {
            is_moving: false,
            ..sprint_input(false)
        };
        let places = [
            SprintDodgeInput {
                on_ladder: true,
                ..base
            },
            SprintDodgeInput {
                is_mounted: true,
                ..base
            },
        ];
        for interrupt in interrupts {
            for place in places {
                let sprinting = SprintDodgeInput {
                    sprint_paddle_held: true,
                    ..place
                };
                let mut ctrl = sprint_ctrl_in_gameplay(place);
                assert!(ctrl.step(sprinting).inject_backstep_for_mount_or_ladder);

                // The interrupting frame ends the injection: its release is guarded for that one
                // frame, like an ordinary paddle release, and then everything passes through.
                let guarded = SprintDodgeAction {
                    suppress_sp_move: true,
                    ..Default::default()
                };
                assert_eq!(ctrl.step(interrupt(sprinting)), guarded);
                assert_eq!(
                    ctrl.step(interrupt(sprinting)),
                    SprintDodgeAction::default()
                );

                // With `B` physically down on the interrupting frame nothing is released, and
                // the player's own press is not swallowed.
                let mut ctrl = sprint_ctrl_in_gameplay(place);
                assert!(ctrl.step(sprinting).inject_backstep_for_mount_or_ladder);
                let b_down = SprintDodgeInput {
                    physical_face_dodge_held: true,
                    ..sprinting
                };
                assert_eq!(ctrl.step(interrupt(b_down)), SprintDodgeAction::default());
            }
        }

        // An interruption with no injection running guards nothing.
        let mut ctrl = sprint_ctrl_in_gameplay(sprint_input(false));
        let on_foot = SprintDodgeInput {
            sprint_paddle_held: true,
            ..sprint_input(false)
        };
        assert!(ctrl.step(on_foot).set_on_foot_dash);
        assert_eq!(
            ctrl.step(gameplay_blocked(on_foot)),
            SprintDodgeAction::default()
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hold_sprint_on_ladder_injects_backstep_and_guards_the_release_frame() {
        let base = sprint_input(false);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let on_ladder = SprintDodgeInput {
            on_ladder: true,
            ..base
        };

        // Ladder stationary slide / fast climb:
        let ladder = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: false,
            ..on_ladder
        });
        assert!(ladder.sprint_active);
        assert!(!ladder.set_on_foot_dash);
        assert!(ladder.inject_backstep_for_mount_or_ladder);
        assert!(ladder.suppress_sp_move);

        // Releasing a short R5 press on a ladder still suppresses sp_move on the release frame
        // so it cannot cause an accidental ladder drop-off.
        let ladder_release = ctrl.step(on_ladder);
        assert!(!ladder_release.sprint_active);
        assert!(!ladder_release.inject_backstep_for_mount_or_ladder);
        assert!(ladder_release.suppress_sp_move);

        // Next frame after release clears suppression so an explicit B tap can drop off cleanly.
        let ladder_drop = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..on_ladder
        });
        assert!(ladder_drop.trigger_instant_dodge);
        assert!(!ladder_drop.suppress_sp_move);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn toggle_sprint_is_inert_while_disabled_and_does_not_latch_on_reconnect_with_paddle_held() {
        // Toggle is completely inert while `enabled` is false (Steam Controller disconnected),
        // and reconnecting with the paddle already physically held must NOT spuriously latch.
        let mut ctrl = SprintDodgeController::new();
        let base = sprint_input(true);

        assert_eq!(
            ctrl.step(SprintDodgeInput {
                enabled: false,
                ..base
            }),
            SprintDodgeAction::default()
        );
        let paddle_held = SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        };
        let reconnect_held = ctrl.step(paddle_held);
        assert!(!reconnect_held.sprint_active);
        assert_eq!(reconnect_held.sprint_state, SprintState::Idle);

        // Releasing the paddle and pressing it again is a fresh tap, which latches.
        assert!(!ctrl.step(base).sprint_active);
        assert!(ctrl.step(paddle_held).sprint_active);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_tap_latches_on_and_second_tap_latches_off() {
        // Tap paddle ON -> stays toggled ON after release while moving -> second tap toggles OFF.
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let tap = SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        };

        let on = ctrl.step(tap);
        assert!(on.sprint_active);
        assert!(on.set_on_foot_dash);
        assert_eq!(on.sprint_state, SprintState::ToggledSprint);

        let held_after_release = ctrl.step(base);
        assert!(held_after_release.sprint_active);
        assert!(held_after_release.set_on_foot_dash);
        assert_eq!(held_after_release.sprint_state, SprintState::ToggledSprint);

        let off = ctrl.step(tap);
        assert!(!off.sprint_active);
        assert!(!off.set_on_foot_dash);
        assert_eq!(off.sprint_state, SprintState::Idle);

        // A third tap latches on again.
        let _ = ctrl.step(base);
        assert!(ctrl.step(tap).sprint_active);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_survives_a_brief_stop_and_cancels_after_the_stop_grace() {
        // Neutral stick grace window (~150 ms): brief 100 ms direction change preserves sprint;
        // staying stopped for >= 150 ms auto-cancels sprint cleanly.
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let stopped = SprintDodgeInput {
            is_moving: false,
            ..base
        };

        let _ = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        });
        // 50 ms neutral -> still sprinting.
        assert!(ctrl.step(stopped).sprint_active);
        // 100 ms neutral -> still sprinting.
        assert!(ctrl.step(stopped).sprint_active);
        // Resume moving -> resets grace counter!
        assert!(ctrl.step(base).sprint_active);
        // Now stop for 3 * 50 ms = 150 ms -> auto-cancels!
        assert!(ctrl.step(stopped).sprint_active);
        assert!(ctrl.step(stopped).sprint_active);
        let cancelled = ctrl.step(stopped);
        assert!(!cancelled.sprint_active);
        assert_eq!(cancelled.sprint_state, SprintState::Idle);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_cancels_on_dodge() {
        let (mut ctrl, base) = toggled_sprint_ctrl();

        let dodged = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        });
        assert!(dodged.trigger_instant_dodge);
        assert!(!dodged.sprint_active);

        // The cancel is not sticky: once B is released, a new tap latches again.
        let _ = ctrl.step(base);
        assert!(
            ctrl.step(SprintDodgeInput {
                sprint_paddle_held: true,
                ..base
            })
            .sprint_active
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_cancels_on_crouch() {
        let (mut ctrl, base) = toggled_sprint_ctrl();

        assert!(
            !ctrl
                .step(SprintDodgeInput {
                    crouch_pressed: true,
                    ..base
                })
                .sprint_active
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_cancels_when_gameplay_is_blocked_and_stays_off_on_resume() {
        let (mut ctrl, base) = toggled_sprint_ctrl();

        assert!(
            !ctrl
                .step(SprintDodgeInput {
                    allow_gameplay: false,
                    ..base
                })
                .sprint_active
        );
        assert!(!ctrl.step(base).sprint_active);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_cancels_on_disconnect_and_stays_off_after_reconnect() {
        let (mut ctrl, base) = toggled_sprint_ctrl();

        assert!(
            !ctrl
                .step(SprintDodgeInput {
                    enabled: false,
                    ..base
                })
                .sprint_active
        );
        assert!(!ctrl.step(base).sprint_active);
        // The paddle was released across the reconnect, so the next tap is deliberate and latches.
        assert!(
            ctrl.step(SprintDodgeInput {
                sprint_paddle_held: true,
                ..base
            })
            .sprint_active
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_gallops_on_torrent_and_cancels_on_dismount() {
        // Torrent toggle gallop + auto-cancel on dismount (with sp_move suppression on exit frame).
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let mounted = SprintDodgeInput {
            is_mounted: true,
            ..base
        };

        let mount_on = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..mounted
        });
        assert!(mount_on.sprint_active);
        assert!(!mount_on.set_on_foot_dash);
        assert!(mount_on.inject_backstep_for_mount_or_ladder);
        assert!(mount_on.suppress_sp_move);
        let mount_keep = ctrl.step(mounted);
        assert!(mount_keep.sprint_active);
        assert!(mount_keep.inject_backstep_for_mount_or_ladder);
        let dismounted = ctrl.step(base);
        assert!(!dismounted.sprint_active);
        assert!(dismounted.suppress_sp_move);

        // The dismount cancel is not sticky: a new tap on foot latches again.
        assert!(
            ctrl.step(SprintDodgeInput {
                sprint_paddle_held: true,
                ..base
            })
            .sprint_active
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_on_ladder_survives_a_stationary_slide_and_cancels_on_exit() {
        // Ladder toggle fast-climb/slide + suppress sp_move (survives stationary slide) and
        // auto-cancel on ladder exit.
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let sliding = SprintDodgeInput {
            is_moving: false,
            on_ladder: true,
            ..base
        };

        let lad_on = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..sliding
        });
        assert!(lad_on.sprint_active);
        assert!(!lad_on.set_on_foot_dash);
        assert!(lad_on.inject_backstep_for_mount_or_ladder);
        assert!(lad_on.suppress_sp_move);
        // Stationary slide on ladder does NOT auto-cancel after >= 150 ms.
        for _ in 0..4 {
            let lad_slide = ctrl.step(sliding);
            assert!(lad_slide.sprint_active);
            assert!(lad_slide.suppress_sp_move);
        }
        let lad_exit = ctrl.step(base);
        assert!(!lad_exit.sprint_active);
        assert!(lad_exit.suppress_sp_move);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_b_tap_on_ladder_cancels_and_allows_drop_off() {
        // Explicit B tap on ladder cancels toggled sprint immediately and allows drop-off.
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let on_ladder = SprintDodgeInput {
            on_ladder: true,
            ..base
        };

        let _ = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..on_ladder
        });
        let lad_b_drop = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..on_ladder
        });
        assert!(!lad_b_drop.sprint_active);
        assert!(lad_b_drop.trigger_instant_dodge);
        assert!(!lad_b_drop.suppress_sp_move);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_cancels_when_grabbing_a_ladder() {
        // Entering a ladder while toggled sprinting on foot cancels cleanly (no accidental slide).
        let (mut ctrl, base) = toggled_sprint_ctrl();

        assert!(
            !ctrl
                .step(SprintDodgeInput {
                    on_ladder: true,
                    ..base
                })
                .sprint_active
        );

        // Stepping off again, a new tap latches as usual.
        let _ = ctrl.step(base);
        assert!(
            ctrl.step(SprintDodgeInput {
                sprint_paddle_held: true,
                ..base
            })
            .sprint_active
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_standstill_tap_latches_without_dash_until_movement_starts() {
        // Standstill tap on foot latches without forcing dash while idle, engages dash on move.
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);

        let standstill = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: false,
            ..base
        });
        assert!(standstill.sprint_active);
        assert!(!standstill.set_on_foot_dash);
        let started_moving = ctrl.step(base);
        assert!(started_moving.sprint_active);
        assert!(started_moving.set_on_foot_dash);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn turning_toggle_sprint_off_while_latched_falls_back_to_hold() {
        // Turning toggle_sprint off while latched immediately falls back to hold semantics.
        let (mut ctrl, base) = toggled_sprint_ctrl();

        let switched_to_hold = ctrl.step(SprintDodgeInput {
            toggle_sprint: false,
            ..base
        });
        assert!(!switched_to_hold.sprint_active);
        assert_eq!(switched_to_hold.sprint_state, SprintState::Idle);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn toggle_sprint_paddle_held_across_gameplay_resume_does_not_latch() {
        let base = sprint_input(true);
        let mut ctrl = sprint_ctrl_in_gameplay(base);
        let paddle_held = SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        };

        let _ = ctrl.step(SprintDodgeInput {
            allow_gameplay: false,
            ..paddle_held
        });
        assert!(!ctrl.step(paddle_held).sprint_active);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn click_mode_quick_click_and_release_between_frames_still_casts() {
        let mut rig = Rig::new(test_base_cfg(), 4).non_chargeable();

        // A quick click + release that both happen between two game ticks must still fire a full
        // minimum pulse instead of being dropped.
        assert_eq!(
            rig.step_samples(&[right(touch(NORTH)), right(click(NORTH)), lifted()], true),
            Some(press(Right, Spell(0)))
        );

        // Pulse runs for the remaining min_cast_pulse_frames - 1 frames, then stops cleanly.
        for _ in 1..rig.cfg.min_cast_pulse_frames {
            assert_eq!(
                rig.step_samples(&[lifted()], true),
                Some(hold(Right, Spell(0)))
            );
        }
        assert_eq!(rig.step_samples(&[lifted()], true), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn click_mode_stage1_then_stage2_then_release_within_one_frame_latches_charge() {
        let mut rig = Rig::new(charge_cfg(0.85, 1800), 4);
        let stage1 = right(click(NORTH).p(0.30));
        let stage2 = right(click(NORTH).p(0.92));

        let intent = rig
            .step_samples(&[stage1, stage2, lifted()], true)
            .expect("stage1 -> stage2 -> release in one frame should start a charged cast");
        assert_eq!(intent.target, Spell(0));
        assert!(intent.is_new_press);
        assert!(intent.is_charge_locked);
        assert!(intent.charge_lock_engaged);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_deadzone_slide_and_lift_within_one_frame_cancels_instead_of_casting() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchRelease, 2), 4);

        // Frame 1: thumb hovers North spell.
        assert_eq!(rig.step(right(touch(NORTH)), true), None);
        // Frame 2: between ticks, thumb slides into center deadzone and lifts.
        assert_eq!(
            rig.step_samples(&[right(touch(CENTER)), lifted()], true),
            None,
            "sliding into deadzone before lifting within the same frame must cancel"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn touch_release_quick_touch_and_lift_within_one_frame_casts() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchRelease, 2), 4);

        assert_eq!(
            rig.step_samples(&[right(touch(EAST)), lifted()], true),
            Some(press(Right, Spell(1)))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn mid_batch_disconnect_reset_clears_prior_gesture_history() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::TouchRelease, 2), 4);
        let disconnected = TouchpadState::default();

        // Armed on frame 1, then queue overflow / disconnect inserts a disconnected sample before
        // the lifted report: must not fire TouchRelease.
        assert_eq!(rig.step(right(touch(NORTH)), true), None);
        assert_eq!(
            rig.step_samples(&[disconnected, lifted()], true),
            None,
            "disconnect reset sample mid-batch must clear prior TouchRelease arming"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn intermediate_zone_crossing_within_batch_preserves_hover_tick() {
        let mut rig = Rig::new(test_base_cfg(), 4);
        let east_b = right(touch((0.82, 0.02)));

        assert_eq!(rig.step(right(touch(NORTH)), true), None);
        assert_eq!(rig.step_samples(&[right(touch(EAST)), east_b], true), None);
        assert!(
            rig.sm.pads.right.zone_crossed,
            "zone crossing on an earlier sample in the frame must stay visible for haptics"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn held_click_released_and_repressed_in_deadzone_within_one_frame_ends_hold() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::Click, 1), 4).non_chargeable();

        // Frame 1: click North (starts hold, consumes the 1-frame minimum pulse).
        assert_eq!(
            rig.step(right(click(NORTH)), true),
            Some(press(Right, Spell(0)))
        );
        // Frame 2: release mid-frame and re-press in the center deadzone (no new trigger).
        // The mid-frame release must end the in-flight hold rather than keeping it alive.
        assert_eq!(
            rig.step_samples(&[lifted(), right(click(CENTER))], true),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_multi_sample_batch_tracks_final_hover_change() {
        let mut rig = Rig::new(mode_cfg(TriggerMode::HoverOnly, 2), 4);

        assert_eq!(
            rig.step_samples(&[right(touch(NORTH)), right(touch(EAST))], true),
            None
        );
        assert_eq!(rig.sm.hover_select_spell(), Some(1));
        assert_eq!(rig.sm.active_hover_spell(), Some(1));

        // Sliding to deadzone after visiting South within the same frame leaves no selection.
        assert_eq!(
            rig.step_samples(&[right(touch(SOUTH)), right(touch(CENTER))], true),
            None
        );
        assert_eq!(rig.sm.hover_select_spell(), None);
        assert_eq!(rig.sm.active_hover_spell(), None);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn fallback_stick_maps_screen_y_down_to_stick_y_up_with_deadzone() {
        let mut cfg = test_base_cfg();
        cfg.left_pad_fallback = PadFallback::LeftStick;
        cfg.right_pad_fallback = PadFallback::RightStick;
        let active = PerPad {
            left: true,
            right: true,
        };
        let mut ctrl = PadFallbackController::default();

        // Inside deadzone produces zero deflection.
        let tiny = pads(touch((0.05, -0.05)), touch((-0.05, 0.05)));
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[tiny],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Full North on left pad -> Left Stick +Y (forward); East on right pad -> Right Stick +X.
        let deflected = pads(touch((0.0, -1.0)), touch((1.0, 0.0)));
        let out = ctrl.step(PadFallbackInput {
            samples: &[deflected],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(out.left_stick_moving());
        assert!((out.left_stick[0]).abs() < 1e-5);
        assert!((out.left_stick[1] - 1.0).abs() < 1e-5);
        assert!((out.right_stick[0] - 1.0).abs() < 1e-5);
        assert!((out.right_stick[1]).abs() < 1e-5);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn fallback_dpad_fires_cardinal_directions_on_click_soft_press_and_fast_tap() {
        let mut cfg = test_base_cfg();
        cfg.left_pad_fallback = PadFallback::DPad;
        cfg.pressure_click_threshold = 0.25;
        let active = PerPad {
            left: true,
            right: false,
        };
        let mut ctrl = PadFallbackController::default();

        // Light touch below threshold does not press D-pad.
        let light = left(touch(NORTH).p(0.10));
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[light],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Soft-press above threshold presses each cardinal direction.
        for (pos, expected) in [
            (NORTH, (true, false, false, false)),
            (SOUTH, (false, true, false, false)),
            (WEST, (false, false, true, false)),
            (EAST, (false, false, false, true)),
        ] {
            let pressed = left(touch(pos).p(0.30));
            let out = ctrl.step(PadFallbackInput {
                samples: &[pressed],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            });
            assert_eq!(
                (out.dpad_up, out.dpad_down, out.dpad_left, out.dpad_right),
                expected,
                "expected direction for {pos:?}"
            );
        }

        // A fast click-and-release between two game frames fires D-pad and holds for
        // `min_cast_pulse_frames` total frames before releasing.
        cfg.min_cast_pulse_frames = 3;
        for _ in 0..4 {
            let _ = ctrl.step(PadFallbackInput {
                samples: &[lifted()],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            });
        }
        let fast = ctrl.step(PadFallbackInput {
            samples: &[left(click(NORTH)), lifted()],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(fast.dpad_up && !fast.dpad_down && !fast.dpad_left && !fast.dpad_right);
        assert!(fast.dpad_tap.up && fast.dpad_repeat.up);
        assert!(fast.dpad_pressed.left && !fast.dpad_pressed.right);
        for _ in 0..2 {
            let hold = ctrl.step(PadFallbackInput {
                samples: &[lifted()],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            });
            assert!(hold.dpad_up, "fast D-pad tap should hold for min pulse");
            assert!(!hold.dpad_tap.up, "tap pulse must fire on 1 frame only");
            assert!(
                !hold.dpad_repeat.up,
                "repeat pulse must not fire after lift"
            );
            assert!(!hold.dpad_pressed.left, "click haptic fires once per press");
        }
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[lifted()],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Holding a D-pad click across `min_cast_pulse_frames` frames releases immediately on
        // the first frame after lift (no extra tail frames).
        for _ in 0..4 {
            let held = ctrl.step(PadFallbackInput {
                samples: &[left(click(NORTH))],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            });
            assert!(held.dpad_up && !held.dpad_right);
        }
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[lifted()],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Changing D-pad direction while still clicked switches immediately on the same frame
        // and starts a fresh minimum pulse for the new direction.
        let up = ctrl.step(PadFallbackInput {
            samples: &[left(click(NORTH))],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(up.dpad_up && !up.dpad_right);
        let right_dir = ctrl.step(PadFallbackInput {
            samples: &[left(click(EAST))],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(right_dir.dpad_right && !right_dir.dpad_up);
        assert!(right_dir.dpad_pressed.left);
        for _ in 0..2 {
            let hold = ctrl.step(PadFallbackInput {
                samples: &[lifted()],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            });
            assert!(hold.dpad_right && !hold.dpad_up);
        }
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[lifted()],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Center click inside D-pad deadzone does not press any direction.
        let center = left(click(CENTER));
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[center],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn fallback_dpad_up_down_emit_single_frame_taps_long_hold_and_click_haptics() {
        let mut cfg = test_base_cfg();
        cfg.left_pad_fallback = PadFallback::DPad;
        let active = PerPad {
            left: true,
            right: false,
        };
        let mut ctrl = PadFallbackController::default();

        // Initial press of South emits held level, 1-frame tap + menu repeat, and left haptic.
        let press = ctrl.step(PadFallbackInput {
            samples: &[left(click(SOUTH))],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(
            press.dpad_down
                && press.dpad_tap.down
                && press.dpad_repeat.down
                && !press.dpad_long_hold.down
        );
        assert!(press.dpad_pressed.left && !press.dpad_pressed.right);

        // Continuing to hold stays quiet for tap, emits periodic menu repeats after 200 ms, and
        // emits a single 1-frame long-hold pulse + confirmation click haptic at 500 ms.
        let mut hold_fires = 0;
        let mut tap_fires = 0;
        let mut repeat_fires = 0;
        let mut haptic_fires = 0;
        for _ in 0..40 {
            let step = ctrl.step(PadFallbackInput {
                samples: &[left(click(SOUTH))],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 20.0,
            });
            assert!(step.dpad_down);
            if step.dpad_tap.down {
                tap_fires += 1;
            }
            if step.dpad_repeat.down {
                repeat_fires += 1;
            }
            if step.dpad_long_hold.down {
                hold_fires += 1;
            }
            if step.dpad_pressed.left {
                haptic_fires += 1;
            }
        }
        assert_eq!(tap_fires, 0, "continuous hold must not re-fire tap");
        assert!(
            (8..=10).contains(&repeat_fires),
            "800ms hold after 200ms delay at 67ms cadence should emit ~9 menu repeats, got {repeat_fires}"
        );
        assert_eq!(
            hold_fires, 1,
            "long-hold jump-to-Slot-1 fires once per hold"
        );
        assert_eq!(haptic_fires, 1, "long-hold emits one confirmation click");

        // Releasing and pressing North resets the timer and fires dpad_tap.up + dpad_long_hold.up.
        let _ = ctrl.step(PadFallbackInput {
            samples: &[lifted()],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        let up_press = ctrl.step(PadFallbackInput {
            samples: &[left(click(NORTH))],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(
            up_press.dpad_up
                && up_press.dpad_tap.up
                && up_press.dpad_repeat.up
                && !up_press.dpad_long_hold.up
        );
        assert!(up_press.dpad_pressed.left);
        let mut up_hold_fires = 0;
        for _ in 0..30 {
            let step = ctrl.step(PadFallbackInput {
                samples: &[left(click(NORTH))],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 20.0,
            });
            if step.dpad_long_hold.up {
                up_hold_fires += 1;
            }
        }
        assert_eq!(up_hold_fires, 1);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn frame_haptic_fallback_dpad_click_outranks_hover_and_yields_to_wheel_cast() {
        let left_dpad = PerPad {
            left: true,
            right: false,
        };
        // Fallback D-pad click fires CastClick on the pressed pad even when hover ticks are off.
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                fallback_dpad_pressed: left_dpad,
                hover_ticks_enabled: false,
                ..haptics_on()
            }),
            Some((Left, HapticEvent::CastClick))
        );
        // Outranks a simultaneous hover tick on the primary pad.
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                fallback_dpad_pressed: left_dpad,
                zone_crossed: PerPad {
                    left: false,
                    right: true,
                },
                ..haptics_on()
            }),
            Some((Left, HapticEvent::CastClick))
        );
        // Yields to an active wheel action on the same frame, still fires during held cast frames
        // (when the cast emits no cue of its own), and respects haptics_enabled=false.
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(press(Right, Spell(0))),
                cast_succeeded: true,
                fallback_dpad_pressed: left_dpad,
                ..haptics_on()
            }),
            Some((Right, HapticEvent::CastClick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(hold(Right, Spell(0))),
                cast_succeeded: true,
                fallback_dpad_pressed: left_dpad,
                ..haptics_on()
            }),
            Some((Left, HapticEvent::CastClick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                fallback_dpad_pressed: left_dpad,
                haptics_enabled: false,
                ..haptics_on()
            }),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_stand_down_hands_r2_slot2_restore_to_heavy_slot2_controller() {
        use crate::wheels::has_active_wheel_category;

        // Two attuned spells with Slot 1 locked and Slot 2 reserved for pure-catalyst R2 leaves
        // the Spells wheel empty, so a Spells pad with a fallback enters fallback mode.
        let mut cfg = test_base_cfg();
        cfg.right_pad_assignment = PadAssignment::Spells;
        cfg.left_pad_assignment = PadAssignment::SpellOverflow;
        cfg.right_pad_fallback = PadFallback::DPad;
        cfg.left_pad_fallback = PadFallback::DPad;
        cfg.lock_slot1_default_spell = true;
        cfg.catalyst_heavy_casts_slot2 = true;

        let planned = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 2,
                ..Default::default()
            },
            true,
        );
        let sm_wheels = PerPad::from_fn(|side| {
            let avail = crate::wheels::is_pad_wheel_available(
                planned[side].as_ref(),
                crate::catalyst::WeaponStance::OneHanded,
                crate::catalyst::CatalystCapabilities::from_weapon_param(true, false, false, 0),
                crate::catalyst::CatalystCapabilities::default(),
                true,
                |_| Some(crate::catalyst::SpellSchool::Sorcery),
            );
            if avail { planned[side].clone() } else { None }
        });
        let spell_wheel_active = has_active_wheel_category(&sm_wheels, PadCategory::Spells);
        assert!(!spell_wheel_active);

        // With Slot 1 lock standing down (`lock_enabled = false`), HeavySlot2Controller uses its
        // own save/restore path so an R2 Slot 2 cast restores the previous slot instead of leaving
        // Slot 2 selected for subsequent R1 presses.
        let mut heavy = HeavySlot2Controller::new();
        let mut slot1 = Slot1LockController::new();
        let mut selected_slot = 0i32;

        let step_r2 = |heavy: &mut HeavySlot2Controller,
                       slot1: &mut Slot1LockController,
                       r2_held: bool,
                       selected: &mut i32,
                       dt_ms: f32| {
            let act = heavy.step(HeavySlot2Input {
                enabled: cfg.catalyst_heavy_casts_slot2 && cfg.has_category(PadCategory::Spells),
                allow_update: true,
                attuned_spell_count: 2,
                eligible: true,
                physical_strong_attack: r2_held,
                physical_cast_held: false,
                touchpad_cast_active: false,
                external_slot_override: false,
                lock_slot1_enabled: cfg.lock_slot1_default_spell && spell_wheel_active,
                current_raw_slot: *selected,
                slot2_raw_slot: 1,
                min_pulse_frames: 2,
                dt_ms,
            });
            if act.cast_slot2 {
                *selected = 1;
            } else if let Some(restore) = act.restore_raw_slot {
                *selected = restore;
            }
            assert_eq!(
                slot1.step(Slot1LockInput {
                    lock_enabled: cfg.lock_slot1_default_spell && spell_wheel_active,
                    trigger_mode: cfg.trigger_mode,
                    slot_count: 2,
                    allow_update: true,
                    cast_active: act.cast_slot2,
                    hovered_slot: None,
                    hover_edge_slot: None,
                    physical_button_held: false,
                    dt_ms,
                }),
                None
            );
            act
        };

        let pressed = step_r2(&mut heavy, &mut slot1, true, &mut selected_slot, 16.0);
        assert!(pressed.cast_slot2);
        assert_eq!(selected_slot, 1);

        // Release R2 and advance past min_pulse + restore grace -> restores Slot 1 (raw slot 0).
        for _ in 0..30 {
            let _ = step_r2(&mut heavy, &mut slot1, false, &mut selected_slot, 20.0);
        }
        assert_eq!(
            selected_slot, 0,
            "HeavySlot2Controller should restore previous slot when Slot 1 lock stands down"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn fallback_suppresses_mid_touch_handoff_until_thumb_lifts_and_respects_disabled_pad() {
        let mut cfg = test_base_cfg();
        cfg.right_pad_fallback = PadFallback::RightStick;
        cfg.left_pad_assignment = PadAssignment::Disabled;
        cfg.left_pad_fallback = PadFallback::LeftStick;
        let mut ctrl = PadFallbackController::default();

        // Thumb already down while wheel is available (fallback_active = false).
        let held = pads(touch(NORTH), touch(EAST));
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[held],
                cfg: &cfg,
                fallback_active: PerPad::default(),
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Availability flips while thumb stays down -> suppressed until lift, and Disabled left
        // pad stays completely inert.
        let active = PerPad {
            left: true,
            right: true,
        };
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[held],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );

        // Lift clears suppression; next touch emits Right Stick (and Left stays Disabled).
        let _ = ctrl.step(PadFallbackInput {
            samples: &[lifted()],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        let out = ctrl.step(PadFallbackInput {
            samples: &[held],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert_eq!(out.left_stick, [0.0, 0.0]);
        assert!(out.right_stick[0] > 0.7);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn wheel_reentry_from_none_suppresses_held_touch_until_lift() {
        let mut cfg = test_base_cfg();
        cfg.trigger_mode = TriggerMode::Click;
        let wheels_some = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let wheels_none: PerPad<Option<PadWheel>> = PerPad::default();
        let mut sm = CastStateMachine::default();

        // Thumb clicks on the pad while its wheel is absent (e.g. fallback active).
        let pressed = right(click(NORTH));
        assert_eq!(
            sm.step(
                StepInput {
                    samples: &[pressed],
                    cfg: &cfg,
                    wheels: &wheels_none,
                    actions_enabled: true,
                    dt_ms: 16.0,
                    charge_telemetry: None,
                },
                |_| false
            ),
            None
        );

        // Wheel returns while the thumb is still held -> suppressed (no stray cast or hover).
        assert_eq!(
            sm.step(
                StepInput {
                    samples: &[pressed],
                    cfg: &cfg,
                    wheels: &wheels_some,
                    actions_enabled: true,
                    dt_ms: 16.0,
                    charge_telemetry: None,
                },
                |_| false
            ),
            None
        );
        assert_eq!(sm.pads.right.hovered_zone, None);

        // Lifting clears suppression; a fresh click casts normally.
        assert_eq!(
            sm.step(
                StepInput {
                    samples: &[lifted()],
                    cfg: &cfg,
                    wheels: &wheels_some,
                    actions_enabled: true,
                    dt_ms: 16.0,
                    charge_telemetry: None,
                },
                |_| false
            ),
            None
        );
        let cast = sm
            .step(
                StepInput {
                    samples: &[pressed],
                    cfg: &cfg,
                    wheels: &wheels_some,
                    actions_enabled: true,
                    dt_ms: 16.0,
                    charge_telemetry: None,
                },
                |_| false,
            )
            .expect("fresh click after lift should cast");
        assert!(cast.is_new_press);
        assert_eq!(cast.target, Spell(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn fallback_suppresses_held_touch_across_disconnect_and_actions_disabled() {
        let mut cfg = test_base_cfg();
        cfg.right_pad_fallback = PadFallback::RightStick;
        let active = PerPad {
            left: false,
            right: true,
        };
        let mut ctrl = PadFallbackController::default();

        // Held touch across a disconnect sample stays suppressed after reconnect until lift.
        let held = right(touch(EAST));
        let out = ctrl.step(PadFallbackInput {
            samples: &[held, TouchpadState::default(), held],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert_eq!(out, PadFallbackAction::default());

        // Lift clears disconnect suppression.
        let _ = ctrl.step(PadFallbackInput {
            samples: &[lifted()],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        let resumed = ctrl.step(PadFallbackInput {
            samples: &[held],
            cfg: &cfg,
            fallback_active: active,
            actions_enabled: true,
            dt_ms: 16.0,
        });
        assert!(resumed.right_stick[0] > 0.7);

        // Actions disabled (e.g. settings panel open) with thumb held suppresses until lift.
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[held],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: false,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );
        assert_eq!(
            ctrl.step(PadFallbackInput {
                samples: &[held],
                cfg: &cfg,
                fallback_active: active,
                actions_enabled: true,
                dt_ms: 16.0,
            }),
            PadFallbackAction::default()
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_overflow_pad_is_not_shadowed_when_primary_pad_is_held_by_fallback() {
        let mut cfg = test_base_cfg();
        cfg.trigger_mode = TriggerMode::HoverOnly;
        cfg.primary_pad_max_spells = 2;
        let mut wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        // Primary (right) pad is owned by fallback so the state machine sees `None` there while
        // the overflow (left) pad still holds slots [2, 3].
        wheels.right = None;
        let mut sm = CastStateMachine::default();

        // Thumb resting on the fallback-owned right pad while hovering North (slot 2) on the left
        // overflow pad must still hover-select slot 2.
        let _ = sm.step(
            StepInput {
                samples: &[pads(touch(NORTH), touch(EAST))],
                cfg: &cfg,
                wheels: &wheels,
                actions_enabled: true,
                dt_ms: 16.0,
                charge_telemetry: None,
            },
            |_| false,
        );
        assert_eq!(sm.active_hover_spell(), Some(2));
        assert_eq!(sm.hover_select_spell(), Some(2));
    }

    fn idle_telemetry(fp: u32) -> ChargeAnimSnapshot {
        ChargeAnimSnapshot {
            current_fp: fp,
            anim_id: 0,
            play_time: 0.0,
            anim_length: 0.0,
            stay_state: true,
            recovery_cancel_open: true,
        }
    }

    fn step_with_telemetry(
        sm: &mut CastStateMachine,
        cfg: &StateConfig,
        wheels: &PerPad<Option<PadWheel>>,
        sample: TouchpadState,
        dt_ms: f32,
        telemetry: ChargeAnimSnapshot,
    ) -> Option<CastIntent> {
        sm.step(
            StepInput {
                samples: &[sample],
                cfg,
                wheels,
                actions_enabled: true,
                dt_ms,
                charge_telemetry: Some(telemetry),
            },
            |_| true,
        )
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_charge_holds_slow_spell_past_fallback_until_fp_drops() {
        let cfg = charge_cfg(0.40, 1800);
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let mut sm = CastStateMachine::new();

        // Hard-press Stage 2 on North spell while idle, then lift immediately.
        let hard = right(touch(NORTH).p(0.70));
        let intent = step_with_telemetry(&mut sm, &cfg, &wheels, hard, 20.0, idle_telemetry(150))
            .expect("stage 2 press should start cast");
        assert!(intent.is_new_press && intent.is_charge_locked && intent.charge_lock_engaged);

        // 1 frame still in idle before the engine begins startup animation.
        let i = step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, idle_telemetry(150))
            .expect("should stay latched while waiting for startup");
        assert!(i.is_charge_locked);

        // Phase 1 startup (800 ms, anim 402045000).
        for step in 0..40 {
            let snap = ChargeAnimSnapshot {
                current_fp: 150,
                anim_id: 402045000,
                play_time: step as f32 * 0.02,
                anim_length: 0.9,
                stay_state: false,
                recovery_cancel_open: false,
            };
            let i = step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                .expect("should stay latched during startup");
            assert!(i.is_charge_locked);
        }

        // Phase 2 charge (2000 ms -> total 2800 ms, well past full_charge_hold_ms=1800 ms).
        // Simulate +1 FP regen tick (e.g. Blessed Blue Dew Talisman) mid-charge: must not release.
        let mut prev_progress = 0.0f32;
        for step in 0..100 {
            let fp = if step >= 50 { 151 } else { 150 };
            let snap = ChargeAnimSnapshot {
                current_fp: fp,
                anim_id: 402045010,
                play_time: step as f32 * 0.02,
                anim_length: 3.5,
                stay_state: false,
                recovery_cancel_open: false,
            };
            let i = step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                .expect("slow spell must stay latched past 1800 ms until FP drops");
            assert!(i.is_charge_locked);
            let p = sm.active_charge_progress();
            assert!(p >= prev_progress, "progress must be monotonic");
            prev_progress = p;
        }
        assert!(prev_progress > 0.5);

        // Spell fires on the next frame: FP drops from peak 151 -> 125.
        let fire_snap = ChargeAnimSnapshot {
            current_fp: 125,
            anim_id: 402045010,
            play_time: 2.02,
            anim_length: 3.5,
            stay_state: false,
            recovery_cancel_open: false,
        };
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, fire_snap),
            None,
            "charge lock must release immediately on the exact firing frame"
        );
        assert_eq!(sm.charge_locked_pad(), None);
        assert_eq!(sm.active_charge_progress(), 0.0);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_charge_releases_early_for_fast_high_dex_spell() {
        let cfg = charge_cfg(0.40, 2500);
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let mut sm = CastStateMachine::new();

        let _ = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(touch(NORTH).p(0.70)),
            20.0,
            idle_telemetry(100),
        );
        // 500 ms startup + 700 ms charge = 1200 ms total (< 2500 ms fallback).
        for step in 0..25 {
            let snap = ChargeAnimSnapshot {
                current_fp: 100,
                anim_id: 410045000,
                play_time: step as f32 * 0.02,
                anim_length: 0.7,
                stay_state: false,
                recovery_cancel_open: false,
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                    .is_some_and(|i| i.is_charge_locked)
            );
        }
        for step in 0..35 {
            let snap = ChargeAnimSnapshot {
                current_fp: 100,
                anim_id: 410045010,
                play_time: step as f32 * 0.02,
                anim_length: 2.5,
                stay_state: false,
                recovery_cancel_open: false,
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                    .is_some_and(|i| i.is_charge_locked)
            );
        }

        // Fires at 1200 ms: FP drops 100 -> 83, releasing immediately well before 2500 ms.
        let fire_snap = ChargeAnimSnapshot {
            current_fp: 83,
            anim_id: 410045010,
            play_time: 0.72,
            anim_length: 2.5,
            stay_state: false,
            recovery_cancel_open: false,
        };
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, fire_snap),
            None
        );
        assert_eq!(sm.charge_locked_pad(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_charge_releases_on_recovery_cancel_under_zero_fp_cost() {
        let cfg = charge_cfg(0.40, 1800);
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let mut sm = CastStateMachine::new();

        let _ = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(touch(NORTH).p(0.70)),
            20.0,
            idle_telemetry(150),
        );
        // Startup (phase 1) with a 1-frame stale recovery_cancel_open on frame 0 must not cancel.
        let stale_start = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045000,
            play_time: 0.0,
            anim_length: 0.8,
            stay_state: false,
            recovery_cancel_open: true,
        };
        assert!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, stale_start)
                .is_some_and(|i| i.is_charge_locked)
        );
        // Startup continues with cancels closed, then enters phase 2 with FP unchanged
        // (Cerulean Hidden Tear active).
        for step in 1..40 {
            let snap = ChargeAnimSnapshot {
                current_fp: 150,
                anim_id: 402045000,
                play_time: step as f32 * 0.02,
                anim_length: 0.8,
                stay_state: false,
                recovery_cancel_open: false,
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                    .is_some_and(|i| i.is_charge_locked)
            );
        }
        for step in 0..80 {
            let snap = ChargeAnimSnapshot {
                current_fp: 150,
                anim_id: 402045010,
                play_time: step as f32 * 0.02,
                anim_length: 2.4,
                stay_state: false,
                recovery_cancel_open: false,
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                    .is_some_and(|i| i.is_charge_locked)
            );
        }
        // Recovery cancel opens after firing (FP still 150): charge lock must release cleanly.
        let recovery = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045010,
            play_time: 1.65,
            anim_length: 2.4,
            stay_state: false,
            recovery_cancel_open: true,
        };
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, recovery),
            None
        );
        assert_eq!(sm.charge_locked_pad(), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_charge_releases_on_stagger_exit_and_handles_buffered_and_escalated_casts() {
        let cfg = charge_cfg(0.40, 1800);
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let mut sm = CastStateMachine::new();

        // 1. Buffered Stage 2 cast pressed during the recovery of a previous animation:
        //    the previous animation's recovery_cancel_open must NOT prematurely end the new cast.
        let prev_recovery = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045010,
            play_time: 1.9,
            anim_length: 2.3,
            stay_state: false,
            recovery_cancel_open: true,
        };
        let _ = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(touch(NORTH).p(0.70)),
            20.0,
            prev_recovery,
        );
        for step in 1..10 {
            let prev = ChargeAnimSnapshot {
                play_time: 1.9 + step as f32 * 0.02,
                ..prev_recovery
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, prev)
                    .is_some_and(|i| i.is_charge_locked)
            );
        }
        // New cast starts (anim 402045000), then player is interrupted back to idle (`stay_state`).
        let startup = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045000,
            play_time: 0.0,
            anim_length: 0.8,
            stay_state: false,
            recovery_cancel_open: false,
        };
        assert!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, startup)
                .is_some_and(|i| i.is_charge_locked)
        );
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, idle_telemetry(150)),
            None,
            "returning to stay_state must immediately release charge lock"
        );

        // 2. Stage 1 hold escalated to Stage 2 past 1800 ms on a slow spell still latches until
        //    FP drops, and squeezing Stage 2 AFTER FP already dropped does not re-latch.
        let stage1 = right(click(NORTH).p(0.25));
        let i = step_with_telemetry(&mut sm, &cfg, &wheels, stage1, 20.0, idle_telemetry(150))
            .expect("stage 1 click should start cast");
        assert!(!i.is_charge_locked);
        for step in 0..95 {
            // 1900 ms total (> 1800 ms fallback), still charging!
            let snap = ChargeAnimSnapshot {
                current_fp: 150,
                anim_id: if step < 40 { 402045000 } else { 402045010 },
                play_time: if step < 40 {
                    step as f32 * 0.02
                } else {
                    (step - 40) as f32 * 0.02
                },
                anim_length: 3.5,
                stay_state: false,
                recovery_cancel_open: false,
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, stage1, 20.0, snap)
                    .is_some_and(|i| !i.is_charge_locked)
            );
        }
        // Squeeze Stage 2 at 1900 ms while still charging -> must engage charge lock!
        let still_charging = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045010,
            play_time: 1.12,
            anim_length: 3.5,
            stay_state: false,
            recovery_cancel_open: false,
        };
        let escalated = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(click(NORTH).p(0.70)),
            20.0,
            still_charging,
        )
        .expect("mid-charge escalation past 1800 ms must engage charge lock");
        assert!(escalated.is_charge_locked && escalated.charge_lock_engaged);

        // Lift thumb; fires 40 ms later when FP drops.
        let fired = ChargeAnimSnapshot {
            current_fp: 126,
            play_time: 1.16,
            ..still_charging
        };
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, fired),
            None
        );

        // 3. Stage 1 held past the firing frame (FP drops), then squeezed to Stage 2 -> must NOT
        //    engage a charge lock because the spell already fired.
        let i = step_with_telemetry(&mut sm, &cfg, &wheels, stage1, 20.0, idle_telemetry(126))
            .expect("second stage 1 click should start cast");
        assert!(!i.is_charge_locked);
        let _ = step_with_telemetry(&mut sm, &cfg, &wheels, stage1, 20.0, startup);
        let fired2 = ChargeAnimSnapshot {
            current_fp: 102,
            anim_id: 402045010,
            play_time: 1.2,
            anim_length: 2.3,
            stay_state: false,
            recovery_cancel_open: false,
        };
        let still_held = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(click(NORTH).p(0.70)),
            20.0,
            fired2,
        )
        .expect("pad still clicked keeps cast active");
        assert!(
            !still_held.is_charge_locked && !still_held.charge_lock_engaged,
            "squeezing Stage 2 after FP already dropped must not re-latch"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_charge_spell_switch_mid_startup_ignores_previous_spells_phase_change_and_fp_drop() {
        let cfg = charge_cfg(0.40, 1800);
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let mut sm = CastStateMachine::new();

        // Latch Spell A (North, slot 0) from idle and enter its startup animation (402045000).
        let _ = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(touch(NORTH).p(0.70)),
            20.0,
            idle_telemetry(150),
        );
        let spell_a_startup = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045000,
            play_time: 0.2,
            anim_length: 0.8,
            stay_state: false,
            recovery_cancel_open: false,
        };
        assert!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, spell_a_startup)
                .is_some_and(|i| i.target == Spell(0) && i.is_charge_locked)
        );

        // Hard-press Spell B (East, slot 1) during Spell A's startup -> 1 release-gap frame, then
        // Spell B latches while Spell A is still in startup (`recovery_cancel_open == false`).
        assert_eq!(
            step_with_telemetry(
                &mut sm,
                &cfg,
                &wheels,
                right(touch(EAST).p(0.70)),
                20.0,
                spell_a_startup
            ),
            None
        );
        let b_start = step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, spell_a_startup)
            .expect("Spell B should latch on the frame after the release gap");
        assert_eq!(b_start.target, Spell(1));
        assert!(b_start.is_new_press && b_start.is_charge_locked && b_start.charge_lock_engaged);

        // Spell A transitions to its uncharged branch (402045011) and drops FP (150 -> 126) while
        // still uncancelable. Spell B MUST stay latched (must not mistake Spell A's firing for B).
        let spell_a_branch = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045011,
            play_time: 0.0,
            anim_length: 1.5,
            stay_state: false,
            recovery_cancel_open: false,
        };
        assert!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, spell_a_branch)
                .is_some_and(|i| i.target == Spell(1) && i.is_charge_locked)
        );
        let spell_a_fired = ChargeAnimSnapshot {
            current_fp: 126,
            play_time: 0.5,
            ..spell_a_branch
        };
        assert!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, spell_a_fired)
                .is_some_and(|i| i.target == Spell(1) && i.is_charge_locked)
        );

        // Spell A enters recovery (`recovery_cancel_open = true`), then Spell B's startup begins
        // (520045000), charges past 1800 ms, and releases on Spell B's own FP drop (126 -> 100).
        let spell_a_recovery = ChargeAnimSnapshot {
            play_time: 0.9,
            recovery_cancel_open: true,
            ..spell_a_fired
        };
        assert!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, spell_a_recovery)
                .is_some_and(|i| i.target == Spell(1) && i.is_charge_locked)
        );
        for step in 0..105 {
            let snap = ChargeAnimSnapshot {
                current_fp: 126,
                anim_id: if step < 45 { 520045000 } else { 520045010 },
                play_time: if step < 45 {
                    step as f32 * 0.02
                } else {
                    (step - 45) as f32 * 0.02
                },
                anim_length: 3.1,
                stay_state: false,
                recovery_cancel_open: false,
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, snap)
                    .is_some_and(|i| i.target == Spell(1) && i.is_charge_locked)
            );
        }
        let spell_b_fired = ChargeAnimSnapshot {
            current_fp: 100,
            anim_id: 520045010,
            play_time: 1.24,
            anim_length: 3.1,
            stay_state: false,
            recovery_cancel_open: false,
        };
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 20.0, spell_b_fired),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_charge_respects_safety_ceiling_and_unseen_cast_fallback() {
        let cfg = charge_cfg(0.40, 1000);
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..Default::default()
            },
            false,
        );
        let mut sm = CastStateMachine::new();

        // 1. Telemetry present, cast animation never starts (stays idle): expires at fallback
        //    `full_charge_hold_ms` (1000 ms) with progress capped at <= 0.25.
        let _ = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(touch(NORTH).p(0.70)),
            100.0,
            idle_telemetry(150),
        );
        for _ in 0..9 {
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 100.0, idle_telemetry(150))
                    .is_some_and(|i| i.is_charge_locked)
            );
            assert!(sm.active_charge_progress() <= 0.25 + 1e-6);
        }
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 100.0, idle_telemetry(150)),
            None
        );

        // 2. Cast animation starts, FP never drops, cancels never open: releases at the 6000 ms
        //    `DYNAMIC_CHARGE_MAX_HOLD_MS` safety ceiling.
        let _ = step_with_telemetry(
            &mut sm,
            &cfg,
            &wheels,
            right(touch(NORTH).p(0.70)),
            100.0,
            idle_telemetry(150),
        );
        let stuck_cast = ChargeAnimSnapshot {
            current_fp: 150,
            anim_id: 402045010,
            play_time: 0.1,
            anim_length: 10.0,
            stay_state: false,
            recovery_cancel_open: false,
        };
        // First observation marks `cast_anim_seen = true` (`cast_anim_elapsed_ms = 0`), then 59
        // steps of 100 ms reach 5900 ms (still locked), and step 60 hits 6000 ms (released).
        for step in 0..60 {
            let snap = ChargeAnimSnapshot {
                play_time: step as f32 * 0.1,
                ..stuck_cast
            };
            assert!(
                step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 100.0, snap)
                    .is_some_and(|i| i.is_charge_locked),
                "should remain latched before 6000 ms ceiling (step {step})"
            );
        }
        let at_ceiling = ChargeAnimSnapshot {
            play_time: 6.0,
            ..stuck_cast
        };
        assert_eq!(
            step_with_telemetry(&mut sm, &cfg, &wheels, lifted(), 100.0, at_ceiling),
            None,
            "should release at DYNAMIC_CHARGE_MAX_HOLD_MS ceiling"
        );
    }
}
