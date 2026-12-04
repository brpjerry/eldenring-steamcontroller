//! Touchpad samples and stateful touchpad-to-action (spell cast / Quick Item use) machine.

use serde::{Deserialize, Serialize};

use crate::layout::{
    DEFAULT_CENTER_DEADZONE, DEFAULT_HARDSWAP_MAX_WEAPONS, DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
    DEFAULT_PRIMARY_PAD_MAX_SPELLS, HardswapHand, MAX_CENTER_DEADZONE, MAX_HARDSWAP_WEAPONS,
    MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, PadAssignment, PadCategory, PadSide,
    TriggerMode, pad_consumable_indices, pad_hardswap_indices, pad_spell_indices,
    preferred_pad_for_category, resolve_zone,
};
use crate::triton::{BackPaddles, HapticEvent};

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

/// Default hold duration (milliseconds) for a Stage 2 latched full-charge cast.
pub const DEFAULT_FULL_CHARGE_HOLD_MS: u32 = 1800;

/// Minimum separation enforced between Stage 1 (`pressure_click_threshold`) and Stage 2
/// (`charge_pressure_threshold`) so Stage 2 never fires before Stage 1.
pub const MIN_STAGE2_PRESSURE_GAP: f32 = 0.05;

/// Post-cast grace window (ms) before restoring `selected_slot` to Slot 1 when
/// `lock_slot1_default_spell` is enabled. Set to 500 ms to cover Elden Ring's ~350–450 ms
/// roll/recovery input-buffer window; pressing a physical shoulder cast button off-pad still
/// restores Slot 1 immediately on the same frame.
pub const SLOT1_RESTORE_GRACE_MS: f32 = 500.0;

/// Release hysteresis on Stage 1 and Stage 2 pressure thresholds to avoid bouncing right at the edge.
const PRESSURE_HYSTERESIS: f32 = 0.03;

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

/// Complete Steam Controller touchpad and rear-paddle state sampled in-process from HID.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TouchpadState {
    pub connected: bool,
    pub left_grip_touched: bool,
    pub right_grip_touched: bool,
    pub back_paddles: BackPaddles,
    /// Raw 32-bit button bitmask from the last HID state packet (for Live Diagnostics; low word
    /// `buttons_lo` on legacy Steam Deck reports where L4/R4 live in `buttons_hi`).
    pub raw_buttons: u32,
    pub left: PadSample,
    pub right: PadSample,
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
    /// Maximum number of spells assigned to the primary Spells pad when a `SpellOverflow` pad
    /// is also assigned (`1..=12`); uncapped when no `SpellOverflow` pad is assigned. Default: 4.
    pub primary_pad_max_spells: usize,
    /// Maximum number of consumables assigned to the primary Consumables pad when a
    /// `ConsumableOverflow` pad is also assigned (`1..=10`); uncapped otherwise. Default: 4.
    pub primary_pad_max_consumables: usize,
    /// Target hand swapped by Hardswaps trackpads (`RightActive`, `LeftActive`, or `MatchPad`).
    pub hardswap_hand: HardswapHand,
    /// Total top recent-acquisition weapons pulled into the Hardswaps pool (`1..=10`). Default: 4.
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
    /// Duration (milliseconds) to hold the virtual cast button to complete a full charge
    /// (`MIN_FULL_CHARGE_HOLD_MS..=MAX_FULL_CHARGE_HOLD_MS`).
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
        self.primary_pad_max_hardswaps =
            self.primary_pad_max_hardswaps.clamp(1, MAX_HARDSWAP_WEAPONS);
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

    pub fn pad_assignment(&self, side: PadSide) -> PadAssignment {
        match side {
            PadSide::Left => self.left_pad_assignment,
            PadSide::Right => self.right_pad_assignment,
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
        if self.left_pad_assignment.is_primary() && !self.right_pad_assignment.is_primary() {
            PadSide::Left
        } else {
            PadSide::Right
        }
    }

    pub fn primary_spell_pad(&self) -> Option<PadSide> {
        preferred_pad_for_category(
            self.left_pad_assignment,
            self.right_pad_assignment,
            PadCategory::Spells,
        )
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
            primary_pad_max_spells: DEFAULT_PRIMARY_PAD_MAX_SPELLS,
            primary_pad_max_consumables: DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
            hardswap_hand: HardswapHand::RightActive,
            hardswap_max_weapons: DEFAULT_HARDSWAP_MAX_WEAPONS,
            primary_pad_max_hardswaps: DEFAULT_HARDSWAP_MAX_WEAPONS,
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
    /// Compacted recent-acquisition weapon index (`0..recent_weapon_count`) plus target hand.
    Hardswap {
        weapon_index: usize,
        is_right_hand: bool,
    },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PadRuntimeState {
    pub sample: PadSample,
    pub hovered_zone: Option<usize>,
    pub hovered_target: Option<PadActionTarget>,
    pub effective_clicked: bool,
    /// True while Stage 2 (hard-press charge threshold) is currently exceeded on this pad.
    pub effective_charge_pressed: bool,
    /// True while this pad owns an active latched full-charge cast.
    pub is_charge_locked: bool,
    /// True only on a frame where an active touch crossed a zone or center-deadzone boundary
    /// while actions are enabled (used for optional hover-tick haptics).
    pub zone_crossed: bool,
    prev_touched: bool,
    prev_clicked: bool,
    prev_armed_target: Option<PadActionTarget>,
    /// True once a Stage 2 hard press fired during the current touch contact in `TouchRelease`
    /// mode; cleared only on lift (`!sample.touched`) so sliding across zones before lifting
    /// never triggers a duplicate release cast.
    touch_release_lift_consumed: bool,
    /// True once a Stage 2 hard press fired in the current zone in `TouchRelease` mode;
    /// cleared on lift or zone change so same-zone pressure wobble cannot re-trigger while a
    /// deliberate hard press on another zone without lifting still works.
    touch_release_stage2_zone_consumed: bool,
}

impl PadRuntimeState {
    pub fn hovered_spell_index(&self) -> Option<usize> {
        match self.hovered_target {
            Some(PadActionTarget::Spell(idx)) => Some(idx),
            _ => None,
        }
    }

    pub fn hovered_consumable_index(&self) -> Option<usize> {
        match self.hovered_target {
            Some(PadActionTarget::Consumable(idx)) => Some(idx),
            _ => None,
        }
    }

    pub fn hovered_hardswap_index(&self) -> Option<usize> {
        match self.hovered_target {
            Some(PadActionTarget::Hardswap { weapon_index, .. }) => Some(weapon_index),
            _ => None,
        }
    }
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

/// Active cast, item-use, or hardswap command emitted by [`CastStateMachine::step_all_categories`]
/// on each game frame.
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

impl CastIntent {
    pub fn spell_index(self) -> Option<usize> {
        match self.target {
            PadActionTarget::Spell(idx) => Some(idx),
            _ => None,
        }
    }

    pub fn consumable_index(self) -> Option<usize> {
        match self.target {
            PadActionTarget::Consumable(idx) => Some(idx),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastAction {
    None,
    Inject(CastIntent),
}

#[derive(Debug, Clone, Copy)]
struct PendingCast {
    source_pad: PadSide,
    target: PadActionTarget,
    hold_while_clicked: bool,
    wants_charge_lock: bool,
}

#[derive(Debug, Clone, Copy)]
struct PadUpdate {
    trigger: Option<PendingCast>,
    stage2_rising: bool,
    stage2_target: Option<PadActionTarget>,
}

/// Inputs for [`Slot1LockController::step`] on a single game tick.
#[derive(Debug, Clone, Copy, Default)]
pub struct Slot1LockInput {
    pub lock_enabled: bool,
    pub trigger_mode: TriggerMode,
    pub attuned_spell_count: usize,
    pub allow_update: bool,
    pub cast_active: bool,
    pub hovered_spell: Option<usize>,
    pub hover_edge_spell: Option<usize>,
    pub physical_cast_held: bool,
    pub dt_ms: f32,
}

/// Manages active spell-slot selection (`EquipMagicData.selected_slot`) across `HoverOnly`
/// edge transitions and global `lock_slot1_default_spell` pinning with buffer-safe restoration.
#[derive(Debug, Default)]
pub struct Slot1LockController {
    restore_grace_ms: f32,
    last_hovered_spell: Option<usize>,
    hold_through_lift: bool,
    post_cast_grace: bool,
    deferred_hover_spell: Option<usize>,
}

impl Slot1LockController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.restore_grace_ms = 0.0;
        self.last_hovered_spell = None;
        self.hold_through_lift = false;
        self.post_cast_grace = false;
        self.deferred_hover_spell = None;
    }

    /// Returns `Some(compact_slot_index)` when Elden Ring's active slot
    /// (`EquipMagicData.selected_slot` for Spells or `EquipItemData.selected_quick_slot`
    /// for Quick Items) should be set to that compacted entry on this frame, or `None` to
    /// leave it untouched.
    pub fn step(&mut self, input: Slot1LockInput) -> Option<usize> {
        let dt_ms = if input.dt_ms.is_finite() {
            input.dt_ms.clamp(0.0, MAX_STEP_DT_MS)
        } else {
            0.0
        };

        if !input.allow_update || input.attuned_spell_count == 0 {
            self.reset();
            return None;
        }

        if !input.lock_enabled {
            if input.cast_active {
                if let Some(edge) = input.hover_edge_spell {
                    self.deferred_hover_spell = Some(edge);
                }
                return None;
            }
            let deferred = self.deferred_hover_spell.take();
            self.reset();
            return input.hover_edge_spell.or(deferred);
        }

        self.deferred_hover_spell = None;

        if input.cast_active {
            self.restore_grace_ms = SLOT1_RESTORE_GRACE_MS;
            self.post_cast_grace = true;
            self.hold_through_lift = false;
            return None;
        }

        if input.trigger_mode == TriggerMode::HoverOnly {
            if let Some(spell_idx) = input.hovered_spell {
                let hover_changed = Some(spell_idx) != self.last_hovered_spell;
                if self.post_cast_grace && !hover_changed && !input.physical_cast_held {
                    // Thumb stayed stationary on the pre-cast spell while an R2/touchpad cast
                    // finished: preserve the cast spell across the roll/recovery buffer window.
                    self.restore_grace_ms = (self.restore_grace_ms - dt_ms).max(0.0);
                    if self.restore_grace_ms > 0.0 {
                        return None;
                    }
                }
                self.post_cast_grace = false;
                if hover_changed && !input.physical_cast_held {
                    self.restore_grace_ms = 0.0;
                }
                self.last_hovered_spell = Some(spell_idx);
                self.hold_through_lift = input.physical_cast_held;
                if input.physical_cast_held {
                    self.restore_grace_ms = SLOT1_RESTORE_GRACE_MS;
                } else if self.restore_grace_ms > 0.0 {
                    self.restore_grace_ms = (self.restore_grace_ms - dt_ms).max(0.0);
                }
                return Some(spell_idx);
            }

            self.last_hovered_spell = None;
            self.post_cast_grace = false;
            if input.physical_cast_held {
                if self.hold_through_lift {
                    // Player lifted finger off the trackpad while continuously holding the same
                    // shoulder-button cast from hover: keep that spell selected until release.
                    self.restore_grace_ms = SLOT1_RESTORE_GRACE_MS;
                    return None;
                }
                // Fresh shoulder-button press while not hovering any spell: always cast Slot 1.
                self.restore_grace_ms = 0.0;
                return Some(0);
            }
            self.hold_through_lift = false;
            if self.restore_grace_ms > 0.0 {
                self.restore_grace_ms = (self.restore_grace_ms - dt_ms).max(0.0);
                if self.restore_grace_ms > 0.0 {
                    return None;
                }
            }
            return Some(0);
        }

        // Touchpad cast modes (`Click`, `TouchRelease`, `TouchImmediate`) with Slot 1 locked:
        // keep Slot 1 pinned while idle, honor immediate physical shoulder casts, and otherwise
        // preserve the touchpad-cast slot across the post-cast buffer grace window.
        self.last_hovered_spell = None;
        self.hold_through_lift = false;
        self.post_cast_grace = false;
        if input.physical_cast_held {
            self.restore_grace_ms = 0.0;
            return Some(0);
        }
        if self.restore_grace_ms > 0.0 {
            self.restore_grace_ms = (self.restore_grace_ms - dt_ms).max(0.0);
            if self.restore_grace_ms > 0.0 {
                return None;
            }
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
        self.active = false;
        self.remaining_min_frames = 0;
        self.prev_physical_strong_attack = false;
        self.suppress_until_release = false;
        self.saved_raw_slot = None;
        self.restore_grace_ms = 0.0;
    }

    pub fn step(&mut self, input: HeavySlot2Input) -> HeavySlot2Action {
        let dt_ms = if input.dt_ms.is_finite() {
            input.dt_ms.clamp(0.0, MAX_STEP_DT_MS)
        } else {
            0.0
        };
        let prev_r2 = self.prev_physical_strong_attack;
        self.prev_physical_strong_attack = input.physical_strong_attack;

        if !input.enabled || !input.allow_update || input.attuned_spell_count < 2 {
            self.active = false;
            self.remaining_min_frames = 0;
            self.suppress_until_release = false;
            self.saved_raw_slot = None;
            self.restore_grace_ms = 0.0;
            return HeavySlot2Action::default();
        }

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
            self.remaining_min_frames = input.min_pulse_frames.max(1).saturating_sub(1);
            self.restore_grace_ms = SLOT1_RESTORE_GRACE_MS;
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
                    self.remaining_min_frames = input.min_pulse_frames.max(1).saturating_sub(1);
                } else {
                    self.remaining_min_frames = self.remaining_min_frames.saturating_sub(1);
                }
                self.restore_grace_ms = SLOT1_RESTORE_GRACE_MS;
                return HeavySlot2Action {
                    suppress_strong_attack: true,
                    cast_slot2: true,
                    cast_started: r2_rising,
                    restore_raw_slot: None,
                };
            }
            if self.remaining_min_frames > 0 {
                self.remaining_min_frames -= 1;
                self.restore_grace_ms = SLOT1_RESTORE_GRACE_MS;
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
            } else if self.restore_grace_ms > 0.0 {
                self.restore_grace_ms = (self.restore_grace_ms - dt_ms).max(0.0);
                if self.restore_grace_ms <= 0.0 {
                    restore_raw_slot = self.saved_raw_slot.take();
                }
            } else {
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

#[derive(Debug, Default)]
pub struct CastStateMachine {
    pub left: PadRuntimeState,
    pub right: PadRuntimeState,
    active_cast: Option<ActiveCast>,
    pending_cast: Option<PendingCast>,
    prev_hover_spell: Option<usize>,
    hover_select_spell: Option<usize>,
    active_hover_spell: Option<usize>,
    prev_hover_consumable: Option<usize>,
    hover_select_consumable: Option<usize>,
    active_hover_consumable: Option<usize>,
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
}

impl CastStateMachine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel_active_cast(&mut self) {
        self.active_cast = None;
        self.pending_cast = None;
        self.left.is_charge_locked = false;
        self.right.is_charge_locked = false;
    }

    /// Returns a compacted spell index to select as Elden Ring's active default spell on this
    /// frame when [`TriggerMode::HoverOnly`] is active and the hovered spell just changed.
    pub fn hover_select_spell(&self) -> Option<usize> {
        self.hover_select_spell
    }

    /// Returns the currently hovered compacted spell index (respecting primary-pad precedence)
    /// when polling is enabled and a controller is connected, or `None` when resting in the
    /// center deadzone or lifted off the pads.
    pub fn active_hover_spell(&self) -> Option<usize> {
        self.active_hover_spell
    }

    /// Returns a compacted Quick Item index to select as Elden Ring's active Quick Item on this
    /// frame when [`TriggerMode::HoverOnly`] is active and the hovered consumable just changed.
    pub fn hover_select_consumable(&self) -> Option<usize> {
        self.hover_select_consumable
    }

    /// Returns the currently hovered compacted Quick Item index (respecting primary-pad precedence)
    /// when polling is enabled and a controller is connected.
    pub fn active_hover_consumable(&self) -> Option<usize> {
        self.active_hover_consumable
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
        self.step_with_slots(
            input,
            cfg,
            attuned_spell_count,
            0,
            casting_enabled,
            1000.0 / 60.0,
            |_| true,
        )
    }

    /// Advances the state machine for spells using real elapsed frame time (`dt_ms`) and
    /// per-spell chargeability metadata (`is_chargeable(compact_spell_index)`).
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
        self.step_with_slots(
            input,
            cfg,
            attuned_spell_count,
            0,
            casting_enabled,
            dt_ms,
            is_chargeable,
        )
    }

    /// Advances the dual-category (Spells + Consumables) state machine using real elapsed
    /// frame time (`dt_ms`) and per-spell chargeability metadata.
    #[allow(clippy::too_many_arguments)]
    pub fn step_with_slots<F>(
        &mut self,
        input: &TouchpadState,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        equipped_consumable_count: usize,
        actions_enabled: bool,
        dt_ms: f32,
        is_chargeable: F,
    ) -> CastAction
    where
        F: Fn(usize) -> bool,
    {
        self.step_all_categories(
            input,
            cfg,
            attuned_spell_count,
            equipped_consumable_count,
            0,
            actions_enabled,
            dt_ms,
            is_chargeable,
        )
    }

    /// Advances the unified multi-category (Spells, Consumables, and Hardswaps) state machine
    /// using real elapsed frame time (`dt_ms`) and per-spell chargeability metadata.
    #[allow(clippy::too_many_arguments)]
    pub fn step_all_categories<F>(
        &mut self,
        input: &TouchpadState,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        equipped_consumable_count: usize,
        recent_weapon_count: usize,
        actions_enabled: bool,
        dt_ms: f32,
        is_chargeable: F,
    ) -> CastAction
    where
        F: Fn(usize) -> bool,
    {
        self.hover_select_spell = None;
        self.active_hover_spell = None;
        self.hover_select_consumable = None;
        self.active_hover_consumable = None;
        let dt_ms = if dt_ms.is_finite() {
            dt_ms.clamp(0.0, MAX_STEP_DT_MS)
        } else {
            0.0
        };
        let charge_target_ms = cfg.full_charge_hold_ms as f32;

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
            equipped_consumable_count,
            recent_weapon_count,
            actions_enabled,
        );
        let left_update = Self::update_pad(
            &mut self.left,
            PadSide::Left,
            input.left,
            cfg,
            attuned_spell_count,
            equipped_consumable_count,
            recent_weapon_count,
            actions_enabled,
        );

        let spell_hover = Self::category_hover_candidate(
            &self.left,
            &self.right,
            cfg,
            PadCategory::Spells,
            attuned_spell_count,
            equipped_consumable_count,
        );
        let consumable_hover = Self::category_hover_candidate(
            &self.left,
            &self.right,
            cfg,
            PadCategory::Consumables,
            attuned_spell_count,
            equipped_consumable_count,
        );

        if !actions_enabled {
            self.cancel_active_cast();
            // Track stationary hover while menus/settings are open so closing a menu never triggers
            // an unexpected switch until the thumb moves to a fresh zone.
            self.prev_hover_spell = spell_hover;
            self.prev_hover_consumable = consumable_hover;
            return CastAction::None;
        }

        self.active_hover_spell = spell_hover;
        self.active_hover_consumable = consumable_hover;

        if !cfg.trigger_mode.casts_from_touchpad() {
            // Spells & Consumables use hover-to-select in HoverOnly mode, while Hardswaps pads
            // continue executing on Click (soft-press / hardware click) below.
            if self
                .active_cast
                .is_some_and(|a| !matches!(a.target, PadActionTarget::Hardswap { .. }))
            {
                self.active_cast = None;
                self.left.is_charge_locked = false;
                self.right.is_charge_locked = false;
            }
            if self
                .pending_cast
                .is_some_and(|p| !matches!(p.target, PadActionTarget::Hardswap { .. }))
            {
                self.pending_cast = None;
            }
            if spell_hover != self.prev_hover_spell {
                self.prev_hover_spell = spell_hover;
                self.hover_select_spell = spell_hover;
            }
            if consumable_hover != self.prev_hover_consumable {
                self.prev_hover_consumable = consumable_hover;
                self.hover_select_consumable = consumable_hover;
            }
        } else {
            self.prev_hover_spell = spell_hover;
            self.prev_hover_consumable = consumable_hover;
        }

        let left_priority = cfg.priority_pad() == PadSide::Left;
        let pending = self.pending_cast.take();
        let pad_trigger = if left_priority {
            left_update.trigger.or(right_update.trigger)
        } else {
            right_update.trigger.or(left_update.trigger)
        };
        let new_trigger = pad_trigger.or(pending);

        if let Some(trig) = new_trigger {
            if self.active_cast.is_some() {
                self.active_cast = None;
                self.pending_cast = Some(trig);
                self.sync_pad_charge_flags();
                // The requeued action will emit its CastClick/ChargeLock on the next frame;
                // suppress HoverTick on this release-gap frame so the two cues never double-fire.
                self.left.zone_crossed = false;
                self.right.zone_crossed = false;
                return CastAction::None;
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
            });
        } else if self.active_cast.is_none() {
            // If no cast is active (e.g. thumb clicked in deadzone, slid into a zone, then
            // pressed past Stage 2, or pressed Stage 2 after a TouchImmediate pulse ended),
            // start a fresh spell cast on Stage 2 rising edge.
            let stage2_candidate = if left_priority {
                Self::stage2_start_candidate(PadSide::Left, left_update)
                    .or_else(|| Self::stage2_start_candidate(PadSide::Right, right_update))
            } else {
                Self::stage2_start_candidate(PadSide::Right, right_update)
                    .or_else(|| Self::stage2_start_candidate(PadSide::Left, left_update))
            };
            if let Some((pad, PadActionTarget::Spell(spell_index))) = stage2_candidate {
                let lock = is_chargeable(spell_index);
                self.active_cast = Some(ActiveCast {
                    source_pad: pad,
                    target: PadActionTarget::Spell(spell_index),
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
            return CastAction::None;
        };

        if active.emitted_first_frame {
            active.elapsed_ms += dt_ms;
        }

        let (pad_still_clicked, pad_stage2_rising) = match active.source_pad {
            PadSide::Left => (self.left.effective_clicked, left_update.stage2_rising),
            PadSide::Right => (self.right.effective_clicked, right_update.stage2_rising),
        };

        // Escalate an in-flight Stage 1 spell cast into a latched Stage 2 full charge if the player
        // squeezes past the Stage 2 threshold before full charge would already have completed.
        if pad_stage2_rising
            && !active.charge_locked
            && !active.emitted_charge_lock
            && active.elapsed_ms < charge_target_ms
            && let PadActionTarget::Spell(spell_index) = active.target
            && is_chargeable(spell_index)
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
            target: active.target,
            is_new_press,
            is_charge_locked: active.charge_locked,
            charge_lock_engaged,
        };

        active.remaining_min_frames = active.remaining_min_frames.saturating_sub(1);
        active.hold_while_clicked &= pad_still_clicked;
        self.active_cast = Some(active);
        self.sync_pad_charge_flags();

        CastAction::Inject(intent)
    }

    fn category_hover_candidate(
        left: &PadRuntimeState,
        right: &PadRuntimeState,
        cfg: &StateConfig,
        category: PadCategory,
        spell_count: usize,
        consumable_count: usize,
    ) -> Option<usize> {
        let primary_side =
            preferred_pad_for_category(cfg.left_pad_assignment, cfg.right_pad_assignment, category)?;
        let (primary_pad, secondary_pad) = match primary_side {
            PadSide::Left => (left, right),
            PadSide::Right => (right, left),
        };
        let extract = |pad: &PadRuntimeState| match category {
            PadCategory::Spells => pad.hovered_spell_index(),
            PadCategory::Consumables => pad.hovered_consumable_index(),
            PadCategory::Hardswaps => pad.hovered_hardswap_index(),
        };
        let primary_count = match category {
            PadCategory::Spells => pad_spell_indices(
                primary_side,
                cfg.left_pad_assignment,
                cfg.right_pad_assignment,
                spell_count,
                cfg.primary_pad_max_spells,
                cfg.lock_slot1_default_spell,
                cfg.catalyst_heavy_casts_slot2,
            )
            .len(),
            PadCategory::Consumables => pad_consumable_indices(
                primary_side,
                cfg.left_pad_assignment,
                cfg.right_pad_assignment,
                consumable_count,
                cfg.primary_pad_max_consumables,
                cfg.lock_slot1_default_consumable,
            )
            .len(),
            // Exhaustiveness arm: `category_hover_candidate` is only queried for Spells & Consumables.
            PadCategory::Hardswaps => 0,
        };
        if primary_count > 0 && primary_pad.sample.touched {
            extract(primary_pad)
        } else {
            // A pad of another category (or Disabled) never yields a target for `category`.
            extract(primary_pad).or_else(|| extract(secondary_pad))
        }
    }

    fn stage2_start_candidate(
        side: PadSide,
        update: PadUpdate,
    ) -> Option<(PadSide, PadActionTarget)> {
        if update.stage2_rising {
            update.stage2_target.map(|t| (side, t))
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

    #[allow(clippy::too_many_arguments)]
    fn update_pad(
        state: &mut PadRuntimeState,
        side: PadSide,
        sample: PadSample,
        cfg: &StateConfig,
        attuned_spell_count: usize,
        equipped_consumable_count: usize,
        recent_weapon_count: usize,
        actions_enabled: bool,
    ) -> PadUpdate {
        let prev_zone = state.hovered_zone;
        let prev_armed_target = state.prev_armed_target;
        let prev_touched = state.prev_touched;
        let prev_clicked = state.prev_clicked;
        let prev_charge_pressed = state.effective_charge_pressed;

        let assignment = cfg.pad_assignment(side);
        let Some(category) = assignment.category() else {
            *state = PadRuntimeState {
                sample,
                prev_touched: sample.touched,
                ..PadRuntimeState::default()
            };
            return PadUpdate {
                trigger: None,
                stage2_rising: false,
                stage2_target: None,
            };
        };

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

        let (pad_slots, rotate_half_step) = match category {
            PadCategory::Spells => (
                pad_spell_indices(
                    side,
                    cfg.left_pad_assignment,
                    cfg.right_pad_assignment,
                    attuned_spell_count,
                    cfg.primary_pad_max_spells,
                    cfg.lock_slot1_default_spell,
                    cfg.catalyst_heavy_casts_slot2,
                ),
                cfg.rotate_spell_zones_half_step,
            ),
            PadCategory::Consumables => (
                pad_consumable_indices(
                    side,
                    cfg.left_pad_assignment,
                    cfg.right_pad_assignment,
                    equipped_consumable_count,
                    cfg.primary_pad_max_consumables,
                    cfg.lock_slot1_default_consumable,
                ),
                cfg.rotate_consumable_zones_half_step,
            ),
            PadCategory::Hardswaps => (
                pad_hardswap_indices(
                    side,
                    cfg.left_pad_assignment,
                    cfg.right_pad_assignment,
                    recent_weapon_count,
                    cfg.hardswap_max_weapons,
                    cfg.primary_pad_max_hardswaps,
                ),
                cfg.rotate_hardswap_zones_half_step,
            ),
        };
        let pad_slot_count = pad_slots.len();

        let hovered_zone = resolve_zone(
            pad_slot_count,
            sample,
            cfg.center_deadzone,
            cfg.hysteresis_deg,
            prev_zone,
            rotate_half_step,
        );

        let hovered_target = hovered_zone
            .and_then(|z| pad_slots.get(z).copied())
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
        state.prev_touched = sample.touched;
        state.prev_clicked = effective_clicked;
        state.prev_armed_target =
            if actions_enabled && casts_from_pad && !state.touch_release_lift_consumed {
                hovered_target
            } else {
                None
            };

        if !actions_enabled || !casts_from_pad {
            return PadUpdate {
                trigger: None,
                stage2_rising: false,
                stage2_target: None,
            };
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
    /// automatic cancel on stopping movement, dodging, crouching, dismounting, ladder exit,
    /// menu open, or disconnect.
    pub toggle_sprint: bool,
    /// True only during active gameplay (in-game, polling enabled, settings closed, no Elden Ring
    /// menu/dialog open) so `B`/Circle continues backing out of menus normally.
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
    /// True while on-foot back-paddle sprint is active (`movement_request_flags.dash = true` on
    /// `ChrIns_PreBehaviorSafe` with zero accidental dodge roll on early release).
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
///   sprinting (`movement_request_flags.dash` on foot; `Backstep` hold on Torrent/ladders) with
///   zero accidental roll when released early.
/// - Whenever `allow_gameplay` is false (menus, dialogs, settings) or `enabled` is false
///   (Steam Controller disconnected), toggled sprint cancels cleanly and all inputs pass through
///   untouched. A `B` press still held on the first gameplay frame after `allow_gameplay` was
///   false is suppressed until release so closing a menu never triggers an accidental roll; a `B`
///   held across a disconnect during gameplay passes through on reconnect without a new dodge.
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
        SprintDodgeAction::default()
    }

    pub fn step(&mut self, input: SprintDodgeInput) -> SprintDodgeAction {
        let dt_ms = if input.dt_ms.is_finite() {
            input.dt_ms.clamp(0.0, MAX_STEP_DT_MS)
        } else {
            0.0
        };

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

        // Only set on-foot `movement_request_flags.dash` while actually moving (so a standstill
        // Toggle tap during the 150 ms grace window does not force `dash` while stationary).
        let set_on_foot_dash = sprint_active && !on_mount_or_ladder && input.is_moving;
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

#[cfg(test)]
mod tests {
    use super::*;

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
            target: PadActionTarget::Spell(spell_index),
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
            ..test_base_cfg()
        };

        let s_hover = state_right(true, false, 0.0, -0.8);
        assert_eq!(sm.step(&s_hover, &cfg, 10, true), CastAction::None);
        assert_eq!(sm.right.hovered_spell_index(), Some(0));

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
            ..test_base_cfg()
        };

        let s_click = state_right(true, true, 0.8, 0.0);
        let s_release = state_right(false, false, 0.0, 0.0);

        assert_eq!(
            sm.step(&s_click, &cfg, 10, true),
            CastAction::Inject(plain_intent(PadSide::Right, 2, true))
        );
        assert!(matches!(
            sm.step(&s_release, &cfg, 10, true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(2) && !i.is_new_press
        ));
        assert!(matches!(
            sm.step(&s_release, &cfg, 10, true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(2) && !i.is_new_press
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
            ..test_base_cfg()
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
            ..test_base_cfg()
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
            ..test_base_cfg()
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
            ..test_base_cfg()
        };

        // Touch while suppressed (e.g. menu or settings open).
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 10, false),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_zone, Some(0));
        assert_eq!(sm.right.hovered_spell_index(), Some(0));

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
            ..test_base_cfg()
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
            ..test_base_cfg()
        };

        // Click spell 0 (2 spells attuned -> center deadzone active), then release during min pulse.
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &cfg, 2, true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_new_press
        ));
        assert!(matches!(
            sm.step(&state_right(true, false, 0.0, 0.0), &cfg, 2, true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press
        ));

        // Click in the center deadzone (no spell) right after final pulse -> must NOT keep charging spell 0.
        assert_eq!(
            sm.step(&state_right(true, true, 0.0, 0.0), &cfg, 2, true),
            CastAction::None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn primary_pad_max_spells_routes_overflow_and_disabled_pad_stays_inert() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            left_pad_assignment: PadAssignment::SpellOverflow,
            right_pad_assignment: PadAssignment::Spells,
            primary_pad_max_spells: 4,
            trigger_mode: TriggerMode::Click,
            min_cast_pulse_frames: 1,
            ..test_base_cfg()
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

        // When Left pad is Disabled, clicking Left never casts or hovers, AND Right gets all 6 spells uncapped!
        let disabled_overflow = StateConfig {
            left_pad_assignment: PadAssignment::Disabled,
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
        assert!(!sm.left.zone_crossed);
        // Right pad with 6 spells uncapped -> South (180 deg) is spell 3 (index 3 of 6: 0, 60, 120, 180, 240, 300).
        assert_eq!(
            sm.step(&state_right(true, true, 0.0, 0.8), &disabled_overflow, 6, true),
            CastAction::Inject(plain_intent(PadSide::Right, 3, true))
        );
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &disabled_overflow, 6, true);
        // 300 deg (NW) is spell 5 — reachable directly on Right pad without an overflow pad!
        let nw = {
            let rad = 300.0_f32.to_radians();
            state_right(true, true, rad.sin() * 0.8, -rad.cos() * 0.8)
        };
        assert_eq!(
            sm.step(&nw, &disabled_overflow, 6, true),
            CastAction::Inject(plain_intent(PadSide::Right, 5, true))
        );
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

        let mut sm = CastStateMachine::new();
        // Resting thumb at r = 0.35 stays safely inside the 0.40 center deadzone.
        assert_eq!(
            sm.step(&state_right_p(true, false, 0.0, -0.35, 0.10), &cfg, 6, true),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_zone, None);
        assert_eq!(sm.right.hovered_spell_index(), None);

        // Moving outside 0.40 with light touch (p=0.10 < 0.20) previews North (Slot 3 / index 2,
        // since Slots 1 and 2 are reserved by default) without casting.
        assert_eq!(
            sm.step(&state_right_p(true, false, 0.0, -0.50, 0.10), &cfg, 6, true),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_zone, Some(0));
        assert_eq!(sm.right.hovered_spell_index(), Some(2));

        // Soft press (p=0.25 >= 0.20, < 0.40) triggers Stage 1 cast of Slot 3 (index 2).
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.50, 0.25),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::Inject(plain_intent(PadSide::Right, 2, true))
        );

        // Hard press (p=0.45 >= 0.40) escalates into Stage 2 full-charge latch.
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.50, 0.45),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                target: PadActionTarget::Spell(2),
                is_new_press: false,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn stage1_soft_press_hysteresis_ignores_pressure_wobble_around_threshold() {
        let cfg = StateConfig::default();
        let mut sm = CastStateMachine::new();

        // Press just past 0.20 -> single rising press on Slot 3 (index 2).
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.80, 0.21),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::Inject(plain_intent(PadSide::Right, 2, true))
        );

        // Wobble slightly below 0.20 (0.19 >= 0.17 exit) and back to 0.21:
        // stays continuously held with no release gap and no duplicate new press.
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.80, 0.19),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::Inject(plain_intent(PadSide::Right, 2, false))
        );
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.80, 0.21),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::Inject(plain_intent(PadSide::Right, 2, false))
        );

        // Dropping clearly below the 0.17 release threshold releases cleanly after min pulse frames.
        for _ in 0..4 {
            let _ = sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.80, 0.14),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            );
        }
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.80, 0.14),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::None
        );

        // Subsequent deliberate press past 0.20 emits a fresh cast press.
        assert_eq!(
            sm.step_with_timing(
                &state_right_p(true, false, 0.0, -0.80, 0.21),
                &cfg,
                6,
                true,
                16.0,
                |_| true,
            ),
            CastAction::Inject(plain_intent(PadSide::Right, 2, true))
        );
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn hover_only_mode_selects_on_edges_disables_touchpad_casts_and_supports_rotation() {
        let mut sm = CastStateMachine::new();
        let click_cfg = test_base_cfg();
        let hover_cfg = StateConfig {
            trigger_mode: TriggerMode::HoverOnly,
            pressure_click_threshold: 0.30,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.70,
            min_cast_pulse_frames: 2,
            ..test_base_cfg()
        };

        // Cast modes preview on hover without emitting hover-select.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &click_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);
        // Lift thumb to reset before entering HoverOnly.
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &hover_cfg, 8, true);

        // Center deadzone rest never switches spells.
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.20), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);

        // Entering North (spell 0) emits once; holding stationary does not re-emit (won't fight D-pad Up).
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(0));
        assert!(sm.right.zone_crossed);
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: None,
                cast_succeeded: false,
                cast_blocked: false,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: sm.left.zone_crossed,
                right_zone_crossed: sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
            }),
            Some((PadSide::Right, HapticEvent::HoverTick))
        );
        assert_eq!(
            sm.step(&state_right(true, false, 0.0, -0.8), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);

        // Hard clicking / squeezing past Stage 2 / lifting in HoverOnly NEVER casts or sets click/charge flags.
        assert_eq!(
            sm.step(&state_right_p(true, true, 0.8, 0.0, 1.35), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(2));
        assert!(!sm.right.effective_clicked);
        assert!(!sm.right.effective_charge_pressed);
        assert!(!sm.right.is_charge_locked);
        assert_eq!(
            sm.step(&state_right_p(false, false, 0.0, 0.0, 0.0), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);

        // Re-entering East after lifting emits Some(2) again.
        assert_eq!(
            sm.step(&state_right(true, false, 0.8, 0.0), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(2));

        // Hovering while menu/settings is open (`casting_enabled == false`) does not switch, nor on resume while stationary.
        let _ = sm.step(&state_right(true, false, 0.0, 0.8), &hover_cfg, 8, false);
        assert_eq!(sm.hover_select_spell(), None);
        let _ = sm.step(&state_right(true, false, 0.0, 0.8), &hover_cfg, 8, true);
        assert_eq!(sm.hover_select_spell(), None);

        // Switching from an in-flight Click cast directly into HoverOnly cancels the cast and selects the hovered zone.
        let _ = sm.step(&state_right(false, false, 0.0, 0.0), &click_cfg, 8, true);
        assert!(matches!(
            sm.step(&state_right(true, true, 0.0, -0.8), &click_cfg, 8, true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_new_press
        ));
        assert_eq!(
            sm.step(&state_right(true, true, 0.8, 0.0), &hover_cfg, 8, true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(2));
        assert!(!sm.right.is_charge_locked);

        // Half-sector rotation wired through CastStateMachine: 4 spells -> NE = 0, NW = 3.
        let mut rot_sm = CastStateMachine::new();
        let rot_cfg = StateConfig {
            trigger_mode: TriggerMode::HoverOnly,
            rotate_spell_zones_half_step: true,
            ..test_base_cfg()
        };
        assert_eq!(
            rot_sm.step(&state_right(true, false, 0.6, -0.6), &rot_cfg, 4, true),
            CastAction::None
        );
        assert_eq!(rot_sm.right.hovered_spell_index(), Some(0));
        assert_eq!(rot_sm.hover_select_spell(), Some(0));
        assert_eq!(
            rot_sm.step(&state_right(true, false, -0.6, -0.6), &rot_cfg, 4, true),
            CastAction::None
        );
        assert_eq!(rot_sm.right.hovered_spell_index(), Some(3));
        assert_eq!(rot_sm.hover_select_spell(), Some(3));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hover_only_respects_primary_pad_precedence() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            left_pad_assignment: PadAssignment::SpellOverflow,
            right_pad_assignment: PadAssignment::Spells,
            primary_pad_max_spells: 4,
            trigger_mode: TriggerMode::HoverOnly,
            ..test_base_cfg()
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

        // Left = Spells, Right = SpellOverflow reverses precedence so Left wins when both pads are hovered.
        let left_first = StateConfig {
            left_pad_assignment: PadAssignment::Spells,
            right_pad_assignment: PadAssignment::SpellOverflow,
            ..cfg
        };
        let _ = sm.step(&both_hovered, &left_first, 6, true);
        // Under Left = Spells, Left gets 0..4 (South = 2) and Right gets 4..6.
        assert_eq!(sm.hover_select_spell(), Some(2));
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
            let frame = |left_pressure: f32| TouchpadState {
                connected: true,
                right: PadSample { touched: true, clicked: false, x: 0.8, y: 0.0, pressure: 0.08 },
                left: PadSample { touched: true, clicked: false, x: 0.8, y: 0.0, pressure: left_pressure },
                ..Default::default()
            };
            let mut sm = CastStateMachine::new();

            // Rest on the East zone (index 1): one hover edge, then nothing while stationary.
            let _ = sm.step_all_categories(&frame(0.08), &cfg, 4, 4, 6, true, 16.0, |_| true);
            assert_eq!(hover_edge(&sm), Some(1), "{right_pad:?}");
            let _ = sm.step_all_categories(&frame(0.08), &cfg, 4, 4, 6, true, 16.0, |_| true);
            assert_eq!(hover_edge(&sm), None, "{right_pad:?}");

            // Soft-press the Hardswaps pad; `game.rs` finds the weapon already equipped and cancels.
            assert!(matches!(
                sm.step_all_categories(&frame(0.25), &cfg, 4, 4, 6, true, 16.0, |_| true),
                CastAction::Inject(i) if matches!(i.target, PadActionTarget::Hardswap { .. }) && i.is_new_press
            ));
            sm.cancel_active_cast();

            // The resting thumb has not moved: no new hover edge, and the Hardswap does not refire.
            for _ in 0..3 {
                assert_eq!(
                    sm.step_all_categories(&frame(0.25), &cfg, 4, 4, 6, true, 16.0, |_| true),
                    CastAction::None
                );
                assert_eq!(hover_edge(&sm), None, "{right_pad:?}");
                assert_eq!(sm.active_hover_spell().or(sm.active_hover_consumable()), Some(1));
            }

            // A disconnect also cancels: reconnecting on the same zone stays quiet, while moving
            // to another zone (North, index 0) still emits an edge.
            let disconnected = TouchpadState { connected: false, ..frame(0.08) };
            let _ = sm.step_all_categories(&disconnected, &cfg, 4, 4, 6, true, 16.0, |_| true);
            let _ = sm.step_all_categories(&frame(0.08), &cfg, 4, 4, 6, true, 16.0, |_| true);
            assert_eq!(hover_edge(&sm), None, "{right_pad:?}");
            let north = TouchpadState {
                right: PadSample { x: 0.0, y: -0.8, ..frame(0.08).right },
                ..frame(0.08)
            };
            let _ = sm.step_all_categories(&north, &cfg, 4, 4, 6, true, 16.0, |_| true);
            assert_eq!(hover_edge(&sm), Some(0), "{right_pad:?}");
        }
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
        let mut nan_deadzone = StateConfig { center_deadzone: f32::NAN, ..StateConfig::default() };
        nan_deadzone.sanitize();
        assert_eq!(nan_deadzone, StateConfig { center_deadzone: 0.0, ..StateConfig::default() });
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
        for valid in [low_bounds, high_bounds, StateConfig::default(), inverted_stage2] {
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
        assert!(
            (cfg.effective_charge_pressure_threshold() - MIN_STAGE2_PRESSURE_GAP).abs() < 1e-6
        );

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
            assert!((non_click.min_charge_pressure_threshold() - MIN_STAGE2_PRESSURE_GAP).abs() < 1e-6);
            assert!((non_click.effective_charge_pressure_threshold() - 0.70).abs() < 1e-6);
        }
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
                ..test_base_cfg()
            };

            // Immediate hard press on chargeable spell 0 (North).
            let hard = state_right_p(true, true, 0.0, -0.8, 1.05);
            let released = state_right_p(false, false, 0.0, 0.0, 0.0);

            assert_eq!(
                sm.step_with_timing(&hard, &cfg, 4, true, dt_ms, |_| true),
                CastAction::Inject(CastIntent {
                    source_pad: PadSide::Right,
                    target: PadActionTarget::Spell(0),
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
                        assert_eq!(intent.spell_index(), Some(0));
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
            ..test_base_cfg()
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
                target: PadActionTarget::Spell(0),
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
            ..test_base_cfg()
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
            ..test_base_cfg()
        };

        let hard_north = state_right_p(true, true, 0.0, -0.8, 1.10);
        let hard_east = state_right_p(true, true, 0.8, 0.0, 1.10);
        let released = state_right_p(false, false, 0.0, 0.0, 0.0);

        // Latch spell 0 and lift thumb.
        assert!(matches!(
            sm.step_with_timing(&hard_north, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_charge_locked && i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_charge_locked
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
                target: PadActionTarget::Spell(1),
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

        // Latch spell 0 again, then the controller disconnects mid-hold: the cast stops at once,
        // every charge flag clears, and reconnecting with the thumb lifted casts nothing.
        assert!(matches!(
            sm.step_with_timing(&hard_north, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_charge_locked && i.charge_lock_engaged
        ));
        assert!(sm.right.is_charge_locked);
        assert!(matches!(
            sm.step_with_timing(&hard_north, &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked
        ));
        assert!(sm.active_charge_progress() > 0.0);
        let disconnected = TouchpadState {
            connected: false,
            ..hard_north
        };
        assert_eq!(
            sm.step_with_timing(&disconnected, &cfg, 4, true, 16.67, |_| true),
            CastAction::None
        );
        assert!(!sm.left.is_charge_locked && !sm.right.is_charge_locked);
        assert_eq!(sm.active_charge_progress(), 0.0);
        for _ in 0..3 {
            assert_eq!(
                sm.step_with_timing(&released, &cfg, 4, true, 16.67, |_| true),
                CastAction::None
            );
        }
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
            ..test_base_cfg()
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
                target: PadActionTarget::Spell(0),
                is_new_press: true,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );
        // Easing pressure while still touching, dipping below Stage 2 hysteresis, and squeezing
        // past Stage 2 again must NOT interrupt or restart the latched cast.
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.95), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(false, false, 0.0, 0.0, 0.0), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked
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
            ..test_base_cfg()
        };

        let collect_new_presses = |frames: &[TouchpadState]| -> Vec<usize> {
            let mut sm = CastStateMachine::new();
            let mut fired = Vec::new();
            for frame in frames {
                if let CastAction::Inject(i) =
                    sm.step_with_timing(frame, &cfg, 4, true, 16.67, |_| true)
                    && i.is_new_press
                {
                    fired.push(i.spell_index().unwrap());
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
                fired.push(i.spell_index().unwrap());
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
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.8, 0.0, 0.40), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.40), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(false, false, 0.0, 0.0, 0.0), &cfg, 4, true, 16.67, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press && i.is_charge_locked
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
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && i.is_new_press && !i.is_charge_locked
        ));
        assert!(matches!(
            sm_nc.step_with_timing(&state_right_p(true, false, 0.0, -0.8, 0.30), &cfg, 4, true, 16.67, |_| false),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(0) && !i.is_new_press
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
            ..test_base_cfg()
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
                target: PadActionTarget::Spell(1),
                is_new_press: true,
                is_charge_locked: true,
                charge_lock_engaged: true,
            })
        );

        // Pressure dips below Stage 2 exit (0.82) while still clicked, then squeezes past Stage 2 again:
        // must keep holding smoothly without interrupting or re-emitting charge_lock_engaged.
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, true, 0.8, 0.0, 0.60), &cfg, 4, true, 20.0, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(1) && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
        assert!(matches!(
            sm.step_with_timing(&state_right_p(true, true, 0.8, 0.0, 0.98), &cfg, 4, true, 20.0, |_| true),
            CastAction::Inject(i) if i.target == PadActionTarget::Spell(1) && !i.is_new_press && i.is_charge_locked && !i.charge_lock_engaged
        ));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn zone_crossed_and_frame_haptic_selection_follow_event_edges_without_overlap() {
        let mut sm = CastStateMachine::new();
        let cfg = test_base_cfg();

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

        // While menus / settings are open (`casting_enabled = false`), zone_crossed stays suppressed.
        let _ = sm.step(&state_right(true, false, 0.0, -0.8), &cfg, 4, false);
        assert!(!sm.right.zone_crossed);

        // select_frame_haptic precedence: ChargeLock > CastClick > BlockedSoft > HoverTick.
        let stage1 = plain_intent(PadSide::Right, 0, true);
        let stage2_immediate = CastIntent {
            source_pad: PadSide::Right,
            target: PadActionTarget::Spell(0),
            is_new_press: true,
            is_charge_locked: true,
            charge_lock_engaged: true,
        };
        let stage2_escalate = CastIntent {
            source_pad: PadSide::Right,
            target: PadActionTarget::Spell(0),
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
            ..test_base_cfg()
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

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lock_slot1_excludes_slot1_from_wheel_and_locks_across_cast_and_hover_modes() {
        // 5 attuned spells with lock_slot1_default_spell = true: wheel partitions slots 1..5
        // into 4 quadrants (N=1, E=2, S=3, W=4), skipping slot 0 completely.
        let mut sm = CastStateMachine::new();
        let click_cfg = StateConfig {
            trigger_mode: TriggerMode::Click,
            lock_slot1_default_spell: true,
            min_cast_pulse_frames: 2,
            ..test_base_cfg()
        };
        assert_eq!(
            sm.step(&state_right(true, true, 0.0, -0.8), &click_cfg, 5, true),
            CastAction::Inject(plain_intent(PadSide::Right, 1, true))
        );
        assert_eq!(sm.active_hover_spell(), Some(1));
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &click_cfg, 5, true),
            CastAction::Inject(plain_intent(PadSide::Right, 1, false))
        );
        assert_eq!(
            sm.step(&state_right(false, false, 0.0, 0.0), &click_cfg, 5, true),
            CastAction::None
        );

        // With only 1 attuned spell and Slot 1 locked, the wheel stays cleanly empty/inert.
        assert_eq!(
            sm.step(&state_right(true, true, 0.0, -0.8), &click_cfg, 1, true),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_spell_index(), None);
        assert_eq!(sm.active_hover_spell(), None);

        // Slot1LockController in Click mode: pins Slot 1 while idle, yields during a touchpad cast,
        // holds for the post-cast buffer grace window, then snaps back to Slot 1.
        let mut lock = Slot1LockController::new();
        let base_click = Slot1LockInput {
            lock_enabled: true,
            trigger_mode: TriggerMode::Click,
            attuned_spell_count: 5,
            allow_update: true,
            dt_ms: 100.0,
            ..Default::default()
        };
        assert_eq!(lock.step(base_click), Some(0));
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                ..base_click
            }),
            None
        );
        // 400ms elapsed (< 500ms grace): still yields so buffered casts finish on the touchpad spell.
        for _ in 0..4 {
            assert_eq!(lock.step(base_click), None);
        }
        // 500ms elapsed (>= 500ms grace): restores Slot 1.
        assert_eq!(lock.step(base_click), Some(0));

        // Pressing a physical cast button during post-cast grace in Click mode immediately restores Slot 1.
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                ..base_click
            }),
            None
        );
        assert_eq!(
            lock.step(Slot1LockInput {
                physical_cast_held: true,
                ..base_click
            }),
            Some(0)
        );

        // Slot1LockController in HoverOnly mode:
        // 1) Idle pins Slot 1; hovering Slot 3 selects Slot 3; lifting without casting reverts immediately.
        let mut hover_lock = Slot1LockController::new();
        let base_hover = Slot1LockInput {
            lock_enabled: true,
            trigger_mode: TriggerMode::HoverOnly,
            attuned_spell_count: 5,
            allow_update: true,
            dt_ms: 100.0,
            ..Default::default()
        };
        assert_eq!(hover_lock.step(base_hover), Some(0));
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: Some(2),
                ..base_hover
            }),
            Some(2)
        );
        assert_eq!(hover_lock.step(base_hover), Some(0));

        // 2) Hovering Slot 3, holding R1 to charge, and lifting off the trackpad mid-charge keeps
        //    Slot 3 selected until R1 releases + buffer grace expires, then reverts to Slot 1.
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: Some(2),
                physical_cast_held: true,
                ..base_hover
            }),
            Some(2)
        );
        // Lifted off pad while still holding R1 -> keeps Slot 3 (returns None).
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: None,
                physical_cast_held: true,
                ..base_hover
            }),
            None
        );
        // R1 released: 400ms elapsed -> still in 500ms buffer grace.
        for _ in 0..4 {
            assert_eq!(hover_lock.step(base_hover), None);
        }
        // 500ms elapsed -> reverts cleanly to Slot 1.
        assert_eq!(hover_lock.step(base_hover), Some(0));

        // 3) Releasing R1 after lifting, then pressing a FRESH R1 during the 500ms grace window
        //    with no thumb on the pad immediately restores Slot 1 instead of recasting Slot 3.
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: Some(2),
                physical_cast_held: true,
                ..base_hover
            }),
            Some(2)
        );
        // Lift thumb and release R1 -> inside 500ms grace (keeps Slot 3 for roll-buffered tap).
        assert_eq!(hover_lock.step(base_hover), None);
        // Fresh R1 press off-pad before grace expires -> immediately restores Slot 1.
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                physical_cast_held: true,
                ..base_hover
            }),
            Some(0)
        );

        // 4) Idle (no hover, grace expired) + pressing physical R1 stays locked on Slot 1.
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                physical_cast_held: true,
                ..base_hover
            }),
            Some(0)
        );

        // 5) Switching to a fresh hovered spell during grace clears the old grace so peeking +
        //    lifting on the new spell reverts immediately.
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: Some(2),
                physical_cast_held: true,
                ..base_hover
            }),
            Some(2)
        );
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: Some(3),
                physical_cast_held: false,
                ..base_hover
            }),
            Some(3)
        );
        assert_eq!(hover_lock.step(base_hover), Some(0));

        // 6) Toggling lock off mid-grace clears stale grace and passes HoverOnly edge transitions
        //    through; toggling lock back on immediately pins Slot 1 when idle.
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                hovered_spell: Some(2),
                physical_cast_held: true,
                ..base_hover
            }),
            Some(2)
        );
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                lock_enabled: false,
                hover_edge_spell: Some(4),
                ..base_hover
            }),
            Some(4)
        );
        assert_eq!(
            hover_lock.step(Slot1LockInput {
                lock_enabled: false,
                hover_edge_spell: None,
                ..base_hover
            }),
            None
        );
        assert_eq!(hover_lock.step(base_hover), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_excludes_slot2_from_wheel_casts_and_restores_previous_slot() {
        // 1) CastStateMachine excludes Slot 2 (index 1) from trackpad wheel when enabled.
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            trigger_mode: TriggerMode::HoverOnly,
            primary_pad_max_spells: 4,
            lock_slot1_default_spell: false,
            catalyst_heavy_casts_slot2: true,
            ..test_base_cfg()
        };
        // 5 spells with Slot 2 excluded -> Right pad has 4 zones [0, 2, 3, 4] (N, E, S, W).
        let north = state_right(true, false, 0.0, -0.8);
        let _ = sm.step(&north, &cfg, 5, true);
        assert_eq!(sm.right.hovered_spell_index(), Some(0));

        let east = state_right(true, false, 0.8, 0.0);
        let _ = sm.step(&east, &cfg, 5, true);
        assert_eq!(sm.right.hovered_spell_index(), Some(2));

        // With BOTH Slot 1 and Slot 2 excluded, 6 spells -> Right pad has [2, 3, 4, 5].
        let cfg_both = StateConfig {
            lock_slot1_default_spell: true,
            ..cfg
        };
        let _ = sm.step(&north, &cfg_both, 6, true);
        assert_eq!(sm.right.hovered_spell_index(), Some(2));
        let _ = sm.step(&east, &cfg_both, 6, true);
        assert_eq!(sm.right.hovered_spell_index(), Some(3));

        // 2) HeavySlot2Controller quick tap emits min_pulse_frames and restores prior slot after grace.
        let mut ctrl = HeavySlot2Controller::new();
        let base = HeavySlot2Input {
            enabled: true,
            allow_update: true,
            attuned_spell_count: 5,
            eligible: true,
            current_raw_slot: 3, // Slot 4 selected before R2
            slot2_raw_slot: 1,
            min_pulse_frames: 2,
            dt_ms: 100.0,
            ..Default::default()
        };
        let a1 = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..base
        });
        assert_eq!(
            a1,
            HeavySlot2Action {
                suppress_strong_attack: true,
                cast_slot2: true,
                cast_started: true,
                restore_raw_slot: None,
            }
        );
        // Released on frame 2: finishes remaining 1 min_pulse frame with selected_slot now on Slot 2.
        let a2 = ctrl.step(HeavySlot2Input {
            physical_strong_attack: false,
            current_raw_slot: 1,
            ..base
        });
        assert_eq!(
            a2,
            HeavySlot2Action {
                suppress_strong_attack: false,
                cast_slot2: true,
                cast_started: false,
                restore_raw_slot: None,
            }
        );
        // 400ms elapsed (< 500ms grace): stays on Slot 2 for roll-buffered R2 cast.
        let post_slot2 = HeavySlot2Input {
            current_raw_slot: 1,
            ..base
        };
        for _ in 0..4 {
            assert_eq!(ctrl.step(post_slot2), HeavySlot2Action::default());
        }
        // 500ms elapsed: restores original raw slot 3.
        assert_eq!(
            ctrl.step(post_slot2),
            HeavySlot2Action {
                restore_raw_slot: Some(3),
                ..Default::default()
            }
        );

        // 3) Back-to-back R2 tap during grace preserves the ORIGINAL prior slot (3), NOT Slot 2 (1),
        //    and pressing physical R1 during grace restores prior slot immediately.
        let _ = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            current_raw_slot: 3,
            ..base
        });
        let _ = ctrl.step(post_slot2); // finish min pulse
        let _ = ctrl.step(post_slot2); // 100ms into grace (slot is still 1)
        // Second R2 press while slot is still 1 -> must NOT clobber saved_raw_slot (3).
        let b1 = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            current_raw_slot: 1,
            ..base
        });
        assert!(b1.cast_slot2 && b1.cast_started && b1.suppress_strong_attack);
        // Hold R2 for charging -> keeps suppressing StrongAttack and injecting cast_slot2.
        let b2 = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            current_raw_slot: 1,
            ..base
        });
        assert!(b2.cast_slot2 && !b2.cast_started && b2.suppress_strong_attack);
        // Release R2 -> exits active on next idle frame, then physical R1 immediately restores slot 3.
        let b3 = ctrl.step(HeavySlot2Input {
            physical_cast_held: true,
            current_raw_slot: 1,
            ..base
        });
        assert_eq!(b3.restore_raw_slot, Some(3));

        // 4) Manual slot switch (D-pad Up or HoverOnly override) during grace cancels prior-slot restore.
        let _ = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            current_raw_slot: 3,
            ..base
        });
        let _ = ctrl.step(post_slot2); // finish min pulse
        assert_eq!(
            ctrl.step(HeavySlot2Input {
                external_slot_override: true,
                current_raw_slot: 1,
                ..base
            }),
            HeavySlot2Action::default()
        );
        for _ in 0..6 {
            assert_eq!(ctrl.step(post_slot2), HeavySlot2Action::default());
        }

        // 5) Touchpad cast interrupting an active R2 hold keeps StrongAttack suppressed until R2 releases.
        let _ = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            current_raw_slot: 3,
            ..base
        });
        let interrupted = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            touchpad_cast_active: true,
            current_raw_slot: 1,
            ..base
        });
        assert_eq!(
            interrupted,
            HeavySlot2Action {
                suppress_strong_attack: true,
                cast_slot2: false,
                cast_started: false,
                restore_raw_slot: None,
            }
        );
        // Even after touchpad cast ends, holding the same R2 stays suppressed and does not restart/bonk.
        let still_held = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            touchpad_cast_active: false,
            current_raw_slot: 4,
            ..base
        });
        assert_eq!(
            still_held,
            HeavySlot2Action {
                suppress_strong_attack: true,
                cast_slot2: false,
                cast_started: false,
                restore_raw_slot: None,
            }
        );
        // Releasing R2 clears suppression.
        assert_eq!(ctrl.step(base), HeavySlot2Action::default());

        // 6) With lock_slot1_enabled = true, HeavySlot2Controller defers restoration to Slot1LockController.
        let locked_base = HeavySlot2Input {
            lock_slot1_enabled: true,
            ..base
        };
        let _ = ctrl.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..locked_base
        });
        let _ = ctrl.step(HeavySlot2Input {
            current_raw_slot: 1,
            ..locked_base
        });
        for _ in 0..6 {
            assert_eq!(
                ctrl.step(HeavySlot2Input {
                    current_raw_slot: 1,
                    ..locked_base
                }),
                HeavySlot2Action::default()
            );
        }

        // 7) Ineligible weapon (melee sword / weapon catalyst) passes R2 through untouched.
        assert_eq!(
            ctrl.step(HeavySlot2Input {
                eligible: false,
                physical_strong_attack: true,
                ..base
            }),
            HeavySlot2Action::default()
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_hover_only_and_touchpad_edge_interactions() {
        let base_heavy = HeavySlot2Input {
            enabled: true,
            allow_update: true,
            attuned_spell_count: 5,
            eligible: true,
            current_raw_slot: 2, // Spell A (compact 2)
            slot2_raw_slot: 1,
            min_pulse_frames: 2,
            dt_ms: 100.0,
            ..Default::default()
        };

        // 1) HoverOnly + Lock Slot 1 OFF: sliding thumb from Spell A -> Spell B while holding R2
        //    clears stale saved_raw_slot and replays the deferred hover switch to B on release.
        let mut heavy = HeavySlot2Controller::new();
        let mut lock = Slot1LockController::new();
        let base_lock = Slot1LockInput {
            lock_enabled: false,
            trigger_mode: TriggerMode::HoverOnly,
            attuned_spell_count: 5,
            allow_update: true,
            dt_ms: 100.0,
            ..Default::default()
        };
        // Start holding R2 while Spell A (raw 2) is selected.
        let h1 = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..base_heavy
        });
        assert!(h1.cast_slot2);
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                hovered_spell: Some(2),
                ..base_lock
            }),
            None
        );
        // Slide thumb to Spell B (compact 3) while R2 is still held.
        let h2 = heavy.step(HeavySlot2Input {
            physical_strong_attack: true,
            external_slot_override: true,
            current_raw_slot: 1,
            ..base_heavy
        });
        assert!(h2.cast_slot2);
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: true,
                hovered_spell: Some(3),
                hover_edge_spell: Some(3),
                ..base_lock
            }),
            None
        );
        // Release R2 (min_pulse already satisfied during the 2-frame hold) -> emits deferred Spell B
        // immediately and never restores stale Spell A after grace.
        let h3 = heavy.step(HeavySlot2Input {
            physical_strong_attack: false,
            current_raw_slot: 1,
            ..base_heavy
        });
        assert!(!h3.cast_slot2 && h3.restore_raw_slot.is_none());
        assert_eq!(
            lock.step(Slot1LockInput {
                cast_active: false,
                hovered_spell: Some(3),
                hover_edge_spell: None,
                ..base_lock
            }),
            Some(3)
        );
        // Keep `current_raw_slot` on Slot 2 past the 500ms grace: only the mid-hold override
        // clearing `saved_raw_slot` (not the "slot changed elsewhere" drop) can prevent a restore.
        for _ in 0..6 {
            assert_eq!(
                heavy.step(HeavySlot2Input {
                    current_raw_slot: 1,
                    ..base_heavy
                }),
                HeavySlot2Action::default()
            );
        }

        // 2) HoverOnly + Lock Slot 1 ON: stationary thumb on Spell X (compact 2) while tapping R2
        //    holds the 500ms buffer grace before returning to X, unless R1 is pressed or thumb moves.
        let mut locked = Slot1LockController::new();
        let locked_hover = Slot1LockInput {
            lock_enabled: true,
            trigger_mode: TriggerMode::HoverOnly,
            attuned_spell_count: 5,
            allow_update: true,
            dt_ms: 100.0,
            ..Default::default()
        };
        assert_eq!(
            locked.step(Slot1LockInput {
                hovered_spell: Some(2),
                ..locked_hover
            }),
            Some(2)
        );
        // R2 cast active while thumb rests stationary on Spell X (2).
        assert_eq!(
            locked.step(Slot1LockInput {
                cast_active: true,
                hovered_spell: Some(2),
                ..locked_hover
            }),
            None
        );
        // R2 ends: 400ms elapsed (< 500ms grace) with stationary thumb on 2 -> keeps Slot 2 (None).
        for _ in 0..4 {
            assert_eq!(
                locked.step(Slot1LockInput {
                    hovered_spell: Some(2),
                    ..locked_hover
                }),
                None
            );
        }
        // 500ms elapsed -> returns to hovered Spell X (2).
        assert_eq!(
            locked.step(Slot1LockInput {
                hovered_spell: Some(2),
                ..locked_hover
            }),
            Some(2)
        );
        // Pressing physical R1 during post-cast grace immediately selects hovered Spell X (2).
        assert_eq!(
            locked.step(Slot1LockInput {
                cast_active: true,
                hovered_spell: Some(2),
                ..locked_hover
            }),
            None
        );
        assert_eq!(
            locked.step(Slot1LockInput {
                hovered_spell: Some(2),
                physical_cast_held: true,
                ..locked_hover
            }),
            Some(2)
        );
        // Moving thumb to a different spell Y (3) during post-cast grace selects Y immediately.
        assert_eq!(
            locked.step(Slot1LockInput {
                cast_active: true,
                hovered_spell: Some(2),
                ..locked_hover
            }),
            None
        );
        assert_eq!(
            locked.step(Slot1LockInput {
                hovered_spell: Some(3),
                ..locked_hover
            }),
            Some(3)
        );

        // 3) R2 rising edge during an active touchpad cast is suppressed until R2 releases (no bonk).
        let mut r2_during_pad = HeavySlot2Controller::new();
        let a_during = r2_during_pad.step(HeavySlot2Input {
            physical_strong_attack: true,
            touchpad_cast_active: true,
            ..base_heavy
        });
        assert_eq!(
            a_during,
            HeavySlot2Action {
                suppress_strong_attack: true,
                cast_slot2: false,
                cast_started: false,
                restore_raw_slot: None,
            }
        );
        // Touchpad cast finishes while R2 is still held -> stays suppressed without bonking.
        let a_after = r2_during_pad.step(HeavySlot2Input {
            physical_strong_attack: true,
            touchpad_cast_active: false,
            ..base_heavy
        });
        assert_eq!(
            a_after,
            HeavySlot2Action {
                suppress_strong_attack: true,
                cast_slot2: false,
                cast_started: false,
                restore_raw_slot: None,
            }
        );
        assert_eq!(r2_during_pad.step(base_heavy), HeavySlot2Action::default());

        // 4) Dropping eligible or allow_update mid-hold clears active cast and suppression cleanly.
        let _ = r2_during_pad.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..base_heavy
        });
        assert_eq!(
            r2_during_pad.step(HeavySlot2Input {
                physical_strong_attack: true,
                eligible: false,
                current_raw_slot: 1,
                ..base_heavy
            }),
            HeavySlot2Action::default()
        );
        let _ = r2_during_pad.step(base_heavy);
        let _ = r2_during_pad.step(HeavySlot2Input {
            physical_strong_attack: true,
            ..base_heavy
        });
        assert_eq!(
            r2_during_pad.step(HeavySlot2Input {
                physical_strong_attack: true,
                allow_update: false,
                current_raw_slot: 1,
                ..base_heavy
            }),
            HeavySlot2Action::default()
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn slot1_lock_leaves_slot_alone_while_blocked_and_resumes_fresh() {
        // `game.rs` clears `allow_update` while the controller is disconnected: the lock must not
        // pin Slot 1, and on reconnect must not carry a stale post-cast grace window.
        for trigger_mode in [TriggerMode::Click, TriggerMode::HoverOnly] {
            let mut lock = Slot1LockController::new();
            let base = Slot1LockInput {
                lock_enabled: true,
                trigger_mode,
                attuned_spell_count: 5,
                allow_update: true,
                dt_ms: 16.0,
                ..Default::default()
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
                        physical_cast_held: true,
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
            enabled: true,
            allow_update: true,
            attuned_spell_count: 5,
            eligible: true,
            current_raw_slot: 2,
            slot2_raw_slot: 1,
            min_pulse_frames: 2,
            dt_ms: 16.0,
            ..Default::default()
        };
        let held = HeavySlot2Input {
            physical_strong_attack: true,
            ..base
        };
        assert!(heavy.step(held).cast_started);
        let blocked = HeavySlot2Input {
            allow_update: false,
            ..held
        };
        assert_eq!(heavy.step(blocked), HeavySlot2Action::default());
        assert_eq!(heavy.step(blocked), HeavySlot2Action::default());
        assert_eq!(heavy.step(held), HeavySlot2Action::default());
        assert_eq!(heavy.step(base), HeavySlot2Action::default());
        let pressed = heavy.step(held);
        assert!(pressed.cast_started && pressed.cast_slot2);
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn consumables_activate_across_all_trigger_modes_without_stage2_charge_latch() {
        let mut sm = CastStateMachine::new();
        let base_cfg = StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Spells,
            lock_slot1_default_consumable: true,
            pressure_click_threshold: 0.20,
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.40,
            min_cast_pulse_frames: 2,
            ..test_base_cfg()
        };

        // 5 quick items with Slot 1 locked -> Left pad maps items [1, 2, 3, 4] to N/E/S/W.
        // Light touch on North (p=0.10) previews item 1 without activating.
        let left_touch = |touched: bool, clicked: bool, x: f32, y: f32, pressure: f32| TouchpadState {
            connected: true,
            left: PadSample {
                touched,
                clicked,
                x,
                y,
                pressure,
            },
            ..Default::default()
        };
        assert_eq!(
            sm.step_with_slots(&left_touch(true, false, 0.0, -0.8, 0.10), &base_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(sm.left.hovered_consumable_index(), Some(1));
        assert_eq!(sm.left.hovered_spell_index(), None);
        assert_eq!(sm.active_hover_consumable(), Some(1));

        // Hard press past Stage 2 threshold (p=0.95 >= 0.40) triggers a single tap pulse (2 frames),
        // NEVER latches Stage 2 charge lock, and stops cleanly even if the thumb stays held down.
        assert_eq!(
            sm.step_with_slots(&left_touch(true, true, 0.0, -0.8, 0.95), &base_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Consumable(1),
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        assert!(!sm.left.effective_charge_pressed);
        assert!(!sm.left.is_charge_locked);
        assert_eq!(
            sm.step_with_slots(&left_touch(true, true, 0.0, -0.8, 0.95), &base_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Consumable(1),
                is_new_press: false,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        // Frame 3 while still holding click -> pulse ends cleanly (no held repeat!).
        assert_eq!(
            sm.step_with_slots(&left_touch(true, true, 0.0, -0.8, 0.95), &base_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::None
        );

        // Release thumb under Click mode before switching to TouchRelease so the liftoff
        // itself doesn't trigger a TouchRelease use of item 1.
        assert_eq!(
            sm.step_with_slots(&left_touch(false, false, 0.0, 0.0, 0.0), &base_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::None
        );

        // TouchRelease mode: slide to East (item 2), squeeze hard (must NOT Stage-2 fire), lift -> uses item 2.
        let release_cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            ..base_cfg
        };
        assert_eq!(
            sm.step_with_slots(&left_touch(true, true, 0.8, 0.0, 1.2), &release_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(
            sm.step_with_slots(&left_touch(false, false, 0.0, 0.0, 0.0), &release_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Consumable(2),
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );

        // TouchImmediate mode: entering South (item 3) uses immediately.
        let imm_cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            ..base_cfg
        };
        let _ = sm.step_with_slots(&left_touch(false, false, 0.0, 0.0, 0.0), &imm_cfg, 6, 5, true, 16.0, |_| true);
        let _ = sm.step_with_slots(&left_touch(false, false, 0.0, 0.0, 0.0), &imm_cfg, 6, 5, true, 16.0, |_| true);
        assert_eq!(
            sm.step_with_slots(&left_touch(true, false, 0.0, 0.8, 0.3), &imm_cfg, 6, 5, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Consumable(3),
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );

        // HoverOnly mode: independent Spell (Right) and Consumable (Left) hover-select edges!
        let hover_cfg = StateConfig {
            trigger_mode: TriggerMode::HoverOnly,
            rotate_consumable_zones_half_step: true,
            ..base_cfg
        };
        let _ = sm.step_with_slots(&TouchpadState { connected: true, ..Default::default() }, &hover_cfg, 4, 5, true, 16.0, |_| true);
        let both = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: false, x: 0.0, y: -0.8, pressure: 0.3 },
            left: PadSample { touched: true, clicked: false, x: -0.6, y: -0.6, pressure: 0.3 }, // NW with half-step rot -> zone 3 -> item 4
            ..Default::default()
        };
        assert_eq!(
            sm.step_with_slots(&both, &hover_cfg, 4, 5, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), Some(0));
        assert_eq!(sm.active_hover_spell(), Some(0));
        assert_eq!(sm.hover_select_consumable(), Some(4));
        assert_eq!(sm.active_hover_consumable(), Some(4));
        // Stationary hold does not re-emit hover edge.
        assert_eq!(
            sm.step_with_slots(&both, &hover_cfg, 4, 5, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(sm.hover_select_spell(), None);
        assert_eq!(sm.hover_select_consumable(), None);
        assert_eq!(sm.active_hover_spell(), Some(0));
        assert_eq!(sm.active_hover_consumable(), Some(4));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn mixed_spells_and_consumables_arbitrate_triggers_and_route_haptics() {
        let mut sm = CastStateMachine::new();
        let cfg = StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Spells,
            lock_slot1_default_consumable: false,
            min_cast_pulse_frames: 2,
            ..test_base_cfg()
        };

        // Triggering both pads on the exact same frame resolves deterministically (Right wins tie).
        let both_click = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.5 },
            left: PadSample { touched: true, clicked: true, x: 0.8, y: 0.0, pressure: 0.5 },
            ..Default::default()
        };
        let first = sm.step_with_slots(&both_click, &cfg, 4, 4, true, 16.0, |_| false);
        assert_eq!(
            first,
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                target: PadActionTarget::Spell(0),
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );

        // Release both, then click Left (Consumables) -> triggers Consumable(1) and routes CastClick / BlockedSoft to Left.
        let _ = sm.step_with_slots(&TouchpadState { connected: true, ..Default::default() }, &cfg, 4, 4, true, 16.0, |_| false);
        let _ = sm.step_with_slots(&TouchpadState { connected: true, ..Default::default() }, &cfg, 4, 4, true, 16.0, |_| false);
        let left_click = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: true, x: 0.8, y: 0.0, pressure: 0.5 },
            ..Default::default()
        };
        let act = sm.step_with_slots(&left_click, &cfg, 4, 4, true, 16.0, |_| false);
        let CastAction::Inject(intent) = act else {
            panic!("expected consumable intent");
        };
        assert_eq!(intent.source_pad, PadSide::Left);
        assert_eq!(intent.target, PadActionTarget::Consumable(1));
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(intent),
                cast_succeeded: true,
                cast_blocked: false,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: sm.left.zone_crossed,
                right_zone_crossed: sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
            }),
            Some((PadSide::Left, HapticEvent::CastClick))
        );
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: Some(intent),
                cast_succeeded: false,
                cast_blocked: true,
                primary_pad: Some(PadSide::Right),
                left_zone_crossed: sm.left.zone_crossed,
                right_zone_crossed: sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
            }),
            Some((PadSide::Left, HapticEvent::BlockedSoft))
        );

        // Hover crossing on Left consumable emits HoverTick on Left; Disabled Right stays silent.
        let disabled_right_cfg = StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Disabled,
            ..cfg
        };
        let _ = sm.step_with_slots(&TouchpadState { connected: true, ..Default::default() }, &disabled_right_cfg, 4, 4, true, 16.0, |_| false);
        let _ = sm.step_with_slots(&TouchpadState { connected: true, ..Default::default() }, &disabled_right_cfg, 4, 4, true, 16.0, |_| false);
        let slide = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: false, x: 0.0, y: -0.8, pressure: 0.2 },
            right: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.9 },
            ..Default::default()
        };
        assert_eq!(
            sm.step_with_slots(&slide, &disabled_right_cfg, 4, 4, true, 16.0, |_| false),
            CastAction::None
        );
        assert!(sm.left.zone_crossed);
        assert!(!sm.right.zone_crossed);
        assert_eq!(sm.right.hovered_target, None);
        assert_eq!(
            select_frame_haptic(FrameHapticInput {
                intent: None,
                cast_succeeded: false,
                cast_blocked: false,
                primary_pad: Some(PadSide::Left),
                left_zone_crossed: sm.left.zone_crossed,
                right_zone_crossed: sm.right.zone_crossed,
                haptics_enabled: true,
                hover_ticks_enabled: true,
            }),
            Some((PadSide::Left, HapticEvent::HoverTick))
        );

        // Consumables (Left) + ConsumableOverflow (Right): Left primary wins simultaneous click.
        let overflow_cfg = StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::ConsumableOverflow,
            primary_pad_max_consumables: 4,
            lock_slot1_default_consumable: false,
            ..cfg
        };
        let mut sm2 = CastStateMachine::new();
        let both = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.5 },
            right: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.5 },
            ..Default::default()
        };
        assert_eq!(
            sm2.step_with_slots(&both, &overflow_cfg, 4, 7, true, 16.0, |_| false),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Consumable(0),
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        assert_eq!(sm2.right.hovered_consumable_index(), Some(4));

        // Consumable trigger arriving mid-spell-charge inserts a 1-frame release gap,
        // cancels the spell charge lock cleanly, and emits the consumable on the next tick.
        let mut sm3 = CastStateMachine::new();
        let charge_cfg = StateConfig {
            hard_press_charge_enabled: true,
            charge_pressure_threshold: 0.40,
            ..cfg
        };
        let right_charge = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.90 },
            ..Default::default()
        };
        let spell_act = sm3.step_with_slots(&right_charge, &charge_cfg, 4, 4, true, 16.0, |_| true);
        assert!(matches!(
            spell_act,
            CastAction::Inject(CastIntent {
                target: PadActionTarget::Spell(0),
                is_charge_locked: true,
                ..
            })
        ));
        assert!(sm3.right.is_charge_locked);

        let left_interrupt = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.90 },
            left: PadSample { touched: true, clicked: true, x: 0.8, y: 0.0, pressure: 0.50 },
            ..Default::default()
        };
        // Frame 1: 1-frame release gap cancels spell charge and queues consumable.
        assert_eq!(
            sm3.step_with_slots(&left_interrupt, &charge_cfg, 4, 4, true, 16.0, |_| true),
            CastAction::None
        );
        assert!(!sm3.right.is_charge_locked);
        // Frame 2: queued consumable fires cleanly.
        assert_eq!(
            sm3.step_with_slots(&left_interrupt, &charge_cfg, 4, 4, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Consumable(1),
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswaps_execute_across_all_trigger_modes_and_click_fallback_in_hover_only() {
        // 1. Click mode (soft-press + hardware click, no Stage 2 charge latch) with MatchPad hand.
        let click_cfg = StateConfig {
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
        };
        let mut sm = CastStateMachine::new();
        // Light touch previews without swapping.
        let hover = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: false, x: 0.0, y: -0.8, pressure: 0.10 },
            ..Default::default()
        };
        assert_eq!(
            sm.step_all_categories(&hover, &click_cfg, 4, 4, 8, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(sm.right.hovered_hardswap_index(), Some(0));

        // Heavy press past Stage 2 executes a crisp single Hardswap to Right Hand with NO charge lock.
        let press_r = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.90 },
            ..Default::default()
        };
        assert_eq!(
            sm.step_all_categories(&press_r, &click_cfg, 4, 4, 8, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                target: PadActionTarget::Hardswap {
                    weapon_index: 0,
                    is_right_hand: true,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        // Frame 2 is pulse continuation (`is_new_press: false`), Frame 3 completes even if still clicked.
        assert_eq!(
            sm.step_all_categories(&press_r, &click_cfg, 4, 4, 8, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                target: PadActionTarget::Hardswap {
                    weapon_index: 0,
                    is_right_hand: true,
                },
                is_new_press: false,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        assert_eq!(
            sm.step_all_categories(&press_r, &click_cfg, 4, 4, 8, true, 16.0, |_| true),
            CastAction::None
        );

        // Overflow Left pad targets Left Hand under MatchPad and indexes weapon 4 (North of 2-item overflow).
        let press_l = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: false, x: 0.0, y: -0.8, pressure: 0.25 },
            ..Default::default()
        };
        assert_eq!(
            sm.step_all_categories(&press_l, &click_cfg, 4, 4, 8, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Hardswap {
                    weapon_index: 4,
                    is_right_hand: false,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );

        // 2. HoverOnly mode: Spells pad hover-selects only (never casts), while Hardswaps pad
        // falls back to Click (both soft-press and hardware click) and executes cleanly!
        let hover_cfg = StateConfig {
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
        };
        let mut sm_hover = CastStateMachine::new();
        let right_click_left_hover = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: true, x: 0.8, y: 0.0, pressure: 0.80 },
            left: PadSample { touched: true, clicked: false, x: 0.8, y: 0.0, pressure: 0.08 },
            ..Default::default()
        };
        // Spells pad updates hover_select_spell(1) without casting; light touch on Hardswaps previews only.
        assert_eq!(
            sm_hover.step_all_categories(&right_click_left_hover, &hover_cfg, 4, 4, 6, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(sm_hover.hover_select_spell(), Some(1));
        assert_eq!(sm_hover.left.hovered_hardswap_index(), Some(1));

        // Soft-press on Left Hardswaps pad executes weapon 1 into Active Left Hand even in HoverOnly!
        let left_soft_press = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: true, x: 0.8, y: 0.0, pressure: 0.80 },
            left: PadSample { touched: true, clicked: false, x: 0.8, y: 0.0, pressure: 0.25 },
            ..Default::default()
        };
        assert_eq!(
            sm_hover.step_all_categories(&left_soft_press, &hover_cfg, 4, 4, 6, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Hardswap {
                    weapon_index: 1,
                    is_right_hand: false,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );

        // Hardware click fallback in HoverOnly with soft-press disabled (`pressure_click_threshold: 0.0`)
        // plus rapid back-to-back Hardswap requeue through `pending_cast` during an active pulse.
        let hw_hover_cfg = StateConfig {
            pressure_click_threshold: 0.0,
            ..hover_cfg
        };
        let mut sm_hw = CastStateMachine::new();
        let hw_click_0 = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: true, x: 0.0, y: -0.8, pressure: 0.05 },
            ..Default::default()
        };
        assert_eq!(
            sm_hw.step_all_categories(&hw_click_0, &hw_hover_cfg, 4, 4, 6, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Hardswap {
                    weapon_index: 0,
                    is_right_hand: false,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        // Release click (pulse still has 1 frame remaining), then click another zone immediately ->
        // HoverOnly preserves the pending Hardswap across the 1-frame release gap!
        let hw_rel = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: false, x: 0.8, y: 0.0, pressure: 0.05 },
            ..Default::default()
        };
        let _ = sm_hw.step_all_categories(&hw_rel, &hw_hover_cfg, 4, 4, 6, true, 16.0, |_| true);
        let hw_click_1 = TouchpadState {
            connected: true,
            left: PadSample { touched: true, clicked: true, x: 0.8, y: 0.0, pressure: 0.05 },
            ..Default::default()
        };
        assert_eq!(
            sm_hw.step_all_categories(&hw_click_1, &hw_hover_cfg, 4, 4, 6, true, 16.0, |_| true),
            CastAction::None
        );
        assert_eq!(
            sm_hw.step_all_categories(&hw_click_1, &hw_hover_cfg, 4, 4, 6, true, 16.0, |_| true),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Left,
                target: PadActionTarget::Hardswap {
                    weapon_index: 1,
                    is_right_hand: false,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );

        // 3. TouchRelease mode: lift swaps; returning to deadzone cancels.
        let release_cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            right_pad_assignment: PadAssignment::Hardswaps,
            left_pad_assignment: PadAssignment::Disabled,
            hardswap_hand: HardswapHand::RightActive,
            hardswap_max_weapons: 4,
            min_cast_pulse_frames: 1,
            ..StateConfig::default()
        };
        let mut sm_rel = CastStateMachine::new();
        let touch_e = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: false, x: 0.8, y: 0.0, pressure: 0.1 },
            ..Default::default()
        };
        assert_eq!(
            sm_rel.step_all_categories(&touch_e, &release_cfg, 0, 0, 4, true, 16.0, |_| false),
            CastAction::None
        );
        let lift = TouchpadState { connected: true, ..Default::default() };
        assert_eq!(
            sm_rel.step_all_categories(&lift, &release_cfg, 0, 0, 4, true, 16.0, |_| false),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                target: PadActionTarget::Hardswap {
                    weapon_index: 1,
                    is_right_hand: true,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
        // Touch East, slide into center deadzone, then lift -> cleanly cancels with CastAction::None.
        let _ = sm_rel.step_all_categories(&lift, &release_cfg, 0, 0, 4, true, 16.0, |_| false);
        let _ = sm_rel.step_all_categories(&touch_e, &release_cfg, 0, 0, 4, true, 16.0, |_| false);
        let center = TouchpadState {
            connected: true,
            right: PadSample { touched: true, clicked: false, x: 0.0, y: 0.0, pressure: 0.1 },
            ..Default::default()
        };
        let _ = sm_rel.step_all_categories(&center, &release_cfg, 0, 0, 4, true, 16.0, |_| false);
        assert_eq!(
            sm_rel.step_all_categories(&lift, &release_cfg, 0, 0, 4, true, 16.0, |_| false),
            CastAction::None
        );

        // 4. TouchImmediate mode: entering zone fires immediately.
        let imm_cfg = StateConfig {
            trigger_mode: TriggerMode::TouchImmediate,
            ..release_cfg
        };
        let mut sm_imm = CastStateMachine::new();
        assert_eq!(
            sm_imm.step_all_categories(&touch_e, &imm_cfg, 0, 0, 4, true, 16.0, |_| false),
            CastAction::Inject(CastIntent {
                source_pad: PadSide::Right,
                target: PadActionTarget::Hardswap {
                    weapon_index: 1,
                    is_right_hand: true,
                },
                is_new_press: true,
                is_charge_locked: false,
                charge_lock_engaged: false,
            })
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn sprint_dodge_instant_dodge_suppresses_hold_and_splits_back_paddle_sprint() {
        let mut ctrl = SprintDodgeController::new();
        let base = SprintDodgeInput {
            enabled: true,
            toggle_sprint: false,
            allow_gameplay: true,
            physical_face_dodge_held: false,
            crouch_pressed: false,
            sprint_paddle_held: false,
            is_moving: true,
            is_mounted: false,
            on_ladder: false,
            dt_ms: 16.0,
        };

        // Disabled (e.g. Steam Controller disconnected) passes everything through untouched.
        assert_eq!(
            ctrl.step(SprintDodgeInput {
                enabled: false,
                physical_face_dodge_held: true,
                sprint_paddle_held: true,
                ..base
            }),
            SprintDodgeAction::default()
        );
        // Reconnecting while B/Circle is still physically held must pass through cleanly without
        // firing a spurious dodge or suppressing the ongoing hold.
        assert_eq!(
            ctrl.step(SprintDodgeInput {
                enabled: true,
                physical_face_dodge_held: true,
                ..base
            }),
            SprintDodgeAction::default()
        );
        // Release face button before fresh press.
        assert_eq!(ctrl.step(base), SprintDodgeAction::default());

        // Frame 0 of pressing B/Circle: instant dodge rising edge (leave Backstep high for 1 frame).
        let f0 = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        });
        assert!(f0.trigger_instant_dodge);
        assert!(!f0.suppress_face_backstep_hold);
        assert!(!f0.sprint_active);

        // Frames 1..3 while B/Circle remains physically held: clear Backstep so Frame 1 triggers
        // the 1-frame release dodge and holding B never initiates sprinting.
        for _ in 0..3 {
            let hold = ctrl.step(SprintDodgeInput {
                physical_face_dodge_held: true,
                ..base
            });
            assert!(!hold.trigger_instant_dodge);
            assert!(hold.suppress_face_backstep_hold);
            assert!(!hold.sprint_active);
        }

        // Releasing B/Circle clears suppression cleanly.
        assert_eq!(ctrl.step(base), SprintDodgeAction::default());

        // Standing still on foot with R5 held does not force on-foot dash or report Sprinting.
        let idle_r5 = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: false,
            ..base
        });
        assert!(!idle_r5.sprint_active);
        assert!(!idle_r5.set_on_foot_dash);
        assert_eq!(idle_r5.sprint_state, SprintState::Idle);

        // Holding back paddle (R5) while moving sprints immediately on foot via movement dash
        // WITHOUT touching Backstep, so releasing early never causes an accidental dodge roll.
        let s1 = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        });
        assert!(s1.sprint_active);
        assert!(s1.set_on_foot_dash);
        assert!(!s1.inject_backstep_for_mount_or_ladder);
        assert!(!s1.suppress_face_backstep_hold);
        assert!(!s1.suppress_sp_move);
        assert_eq!(s1.sprint_state, SprintState::HoldSprint);

        // Rolling out of sprint: pressing B while holding R5 fires instant dodge cleanly!
        let roll_out = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            sprint_paddle_held: true,
            ..base
        });
        assert!(roll_out.trigger_instant_dodge);
        assert!(!roll_out.suppress_face_backstep_hold);
        assert!(roll_out.sprint_active);
        assert!(roll_out.set_on_foot_dash);

        // Releasing R5 cleanly returns to Idle with zero dodge trigger.
        let rel = ctrl.step(base);
        assert!(!rel.sprint_active);
        assert!(!rel.set_on_foot_dash);
        assert!(!rel.trigger_instant_dodge);
        assert_eq!(rel.sprint_state, SprintState::Idle);

        // Menu-open passthrough: even when physical B is reported false during `!allow_gameplay`,
        // resuming gameplay with B already held MUST suppress the residual hold rather than dodge.
        let in_menu = ctrl.step(SprintDodgeInput {
            allow_gameplay: false,
            physical_face_dodge_held: false,
            sprint_paddle_held: true,
            ..base
        });
        assert_eq!(in_menu, SprintDodgeAction::default());
        let first_after_menu = ctrl.step(SprintDodgeInput {
            allow_gameplay: true,
            physical_face_dodge_held: true,
            ..base
        });
        assert!(!first_after_menu.trigger_instant_dodge);
        assert!(first_after_menu.suppress_face_backstep_hold);

        // Release B, then test stationary Torrent boost + dismount guard and Ladder fast climb/slide!
        let _ = ctrl.step(base);
        let mount0 = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: false,
            is_mounted: true,
            ..base
        });
        assert!(mount0.sprint_active);
        assert!(!mount0.set_on_foot_dash);
        assert!(mount0.inject_backstep_for_mount_or_ladder);
        assert!(mount0.suppress_sp_move);

        // Dismounting while R5 is still held ends Backstep injection and suppresses sp_move on
        // the transition frame so it cannot cause an accidental roll on landing.
        let dismount = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: true,
            is_mounted: false,
            ..base
        });
        assert!(dismount.sprint_active);
        assert!(dismount.set_on_foot_dash);
        assert!(!dismount.inject_backstep_for_mount_or_ladder);
        assert!(dismount.suppress_sp_move);

        // Ladder stationary slide / fast climb:
        let _ = ctrl.step(base);
        let ladder = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: false,
            on_ladder: true,
            ..base
        });
        assert!(ladder.sprint_active);
        assert!(!ladder.set_on_foot_dash);
        assert!(ladder.inject_backstep_for_mount_or_ladder);
        assert!(ladder.suppress_sp_move);

        // Releasing a short R5 press on a ladder still suppresses sp_move on the release frame
        // so it cannot cause an accidental ladder drop-off.
        let ladder_release = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: false,
            on_ladder: true,
            ..base
        });
        assert!(!ladder_release.sprint_active);
        assert!(!ladder_release.inject_backstep_for_mount_or_ladder);
        assert!(ladder_release.suppress_sp_move);

        // Next frame after release clears suppression so an explicit B tap can drop off cleanly.
        let ladder_drop = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            on_ladder: true,
            ..base
        });
        assert!(ladder_drop.trigger_instant_dodge);
        assert!(!ladder_drop.suppress_sp_move);
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn toggle_sprint_latches_and_auto_cancels_on_stop_dodge_crouch_mount_ladder_menu_and_disconnect() {
        let mut ctrl = SprintDodgeController::new();
        let base = SprintDodgeInput {
            enabled: true,
            toggle_sprint: true,
            allow_gameplay: true,
            physical_face_dodge_held: false,
            crouch_pressed: false,
            sprint_paddle_held: false,
            is_moving: true,
            is_mounted: false,
            on_ladder: false,
            dt_ms: 50.0,
        };

        // 1. Toggle is completely inert while `enabled` is false (Steam Controller disconnected),
        // and reconnecting with the paddle already physically held must NOT spuriously latch.
        assert_eq!(
            ctrl.step(SprintDodgeInput {
                enabled: false,
                sprint_paddle_held: false,
                ..base
            }),
            SprintDodgeAction::default()
        );
        let reconnect_held = ctrl.step(SprintDodgeInput {
            enabled: true,
            sprint_paddle_held: true,
            ..base
        });
        assert!(!reconnect_held.sprint_active);
        assert_eq!(reconnect_held.sprint_state, SprintState::Idle);
        let _ = ctrl.step(base);

        // 2. Tap paddle ON -> stays toggled ON after release while moving -> second tap toggles OFF.
        let on = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        });
        assert!(on.sprint_active);
        assert!(on.set_on_foot_dash);
        assert_eq!(on.sprint_state, SprintState::ToggledSprint);

        let held_after_release = ctrl.step(base);
        assert!(held_after_release.sprint_active);
        assert!(held_after_release.set_on_foot_dash);
        assert_eq!(held_after_release.sprint_state, SprintState::ToggledSprint);

        let off = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        });
        assert!(!off.sprint_active);
        assert!(!off.set_on_foot_dash);
        assert_eq!(off.sprint_state, SprintState::Idle);
        let _ = ctrl.step(base);

        // 3. Neutral stick grace window (~150 ms): brief 100 ms direction change preserves sprint;
        // staying stopped for >= 150 ms auto-cancels sprint cleanly.
        let _ = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            ..base
        });
        // 50 ms neutral -> still sprinting.
        let g1 = ctrl.step(SprintDodgeInput { is_moving: false, ..base });
        assert!(g1.sprint_active);
        // 100 ms neutral -> still sprinting.
        let g2 = ctrl.step(SprintDodgeInput { is_moving: false, ..base });
        assert!(g2.sprint_active);
        // Resume moving -> resets grace counter!
        let resume = ctrl.step(base);
        assert!(resume.sprint_active);
        // Now stop for 3 * 50 ms = 150 ms -> auto-cancels!
        assert!(ctrl.step(SprintDodgeInput { is_moving: false, ..base }).sprint_active);
        assert!(ctrl.step(SprintDodgeInput { is_moving: false, ..base }).sprint_active);
        let stopped = ctrl.step(SprintDodgeInput { is_moving: false, ..base });
        assert!(!stopped.sprint_active);
        assert_eq!(stopped.sprint_state, SprintState::Idle);

        // 4. Auto-cancel on Dodge (B/Circle).
        let _ = ctrl.step(SprintDodgeInput { sprint_paddle_held: true, ..base });
        let _ = ctrl.step(base);
        let dodged = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            ..base
        });
        assert!(dodged.trigger_instant_dodge);
        assert!(!dodged.sprint_active);
        let _ = ctrl.step(base);

        // 5. Auto-cancel on Crouch (L3).
        let _ = ctrl.step(SprintDodgeInput { sprint_paddle_held: true, ..base });
        let _ = ctrl.step(base);
        let crouched = ctrl.step(SprintDodgeInput {
            crouch_pressed: true,
            ..base
        });
        assert!(!crouched.sprint_active);
        let _ = ctrl.step(base);

        // 6. Auto-cancel on menu open (!allow_gameplay) and controller disconnect (enabled=false).
        let _ = ctrl.step(SprintDodgeInput { sprint_paddle_held: true, ..base });
        let _ = ctrl.step(base);
        assert!(!ctrl.step(SprintDodgeInput { allow_gameplay: false, ..base }).sprint_active);
        assert!(!ctrl.step(base).sprint_active);

        let _ = ctrl.step(SprintDodgeInput { sprint_paddle_held: true, ..base });
        let _ = ctrl.step(base);
        assert!(!ctrl.step(SprintDodgeInput { enabled: false, ..base }).sprint_active);
        assert!(!ctrl.step(base).sprint_active);

        // 7. Torrent toggle gallop + auto-cancel on dismount (with sp_move suppression on exit frame).
        let mount_on = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_mounted: true,
            ..base
        });
        assert!(mount_on.sprint_active);
        assert!(!mount_on.set_on_foot_dash);
        assert!(mount_on.inject_backstep_for_mount_or_ladder);
        assert!(mount_on.suppress_sp_move);
        let mount_keep = ctrl.step(SprintDodgeInput {
            is_mounted: true,
            ..base
        });
        assert!(mount_keep.sprint_active);
        assert!(mount_keep.inject_backstep_for_mount_or_ladder);
        let dismounted = ctrl.step(base);
        assert!(!dismounted.sprint_active);
        assert!(dismounted.suppress_sp_move);

        // 8. Ladder toggle fast-climb/slide + suppress sp_move (survives stationary slide),
        // auto-cancel on ladder exit, and explicit B tap cancels toggle cleanly for ladder drop-off.
        let lad_on = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            is_moving: false,
            on_ladder: true,
            ..base
        });
        assert!(lad_on.sprint_active);
        assert!(!lad_on.set_on_foot_dash);
        assert!(lad_on.inject_backstep_for_mount_or_ladder);
        assert!(lad_on.suppress_sp_move);
        // Stationary slide on ladder does NOT auto-cancel after >= 150 ms.
        for _ in 0..4 {
            let lad_slide = ctrl.step(SprintDodgeInput {
                is_moving: false,
                on_ladder: true,
                ..base
            });
            assert!(lad_slide.sprint_active);
            assert!(lad_slide.suppress_sp_move);
        }
        let lad_exit = ctrl.step(base);
        assert!(!lad_exit.sprint_active);
        assert!(lad_exit.suppress_sp_move);

        // Explicit B tap on ladder cancels toggled sprint immediately and allows drop-off.
        let _ = ctrl.step(SprintDodgeInput {
            sprint_paddle_held: true,
            on_ladder: true,
            ..base
        });
        let lad_b_drop = ctrl.step(SprintDodgeInput {
            physical_face_dodge_held: true,
            on_ladder: true,
            ..base
        });
        assert!(!lad_b_drop.sprint_active);
        assert!(lad_b_drop.trigger_instant_dodge);
        assert!(!lad_b_drop.suppress_sp_move);

        // 9. Entering a ladder while toggled sprinting on foot cancels cleanly (no accidental slide).
        let _ = ctrl.step(base);
        assert!(ctrl.step(SprintDodgeInput { sprint_paddle_held: true, ..base }).sprint_active);
        assert!(ctrl.step(base).sprint_active);
        let grabbed_ladder = ctrl.step(SprintDodgeInput { on_ladder: true, ..base });
        assert!(!grabbed_ladder.sprint_active);
        let _ = ctrl.step(base);

        // 10. Standstill tap on foot latches without forcing dash while idle, engages dash on move,
        // and holding paddle across menu close does NOT latch Toggle Sprint; turning toggle_sprint
        // off while latched immediately falls back to hold semantics.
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
        let switched_to_hold = ctrl.step(SprintDodgeInput {
            toggle_sprint: false,
            sprint_paddle_held: false,
            ..base
        });
        assert!(!switched_to_hold.sprint_active);
        assert_eq!(switched_to_hold.sprint_state, SprintState::Idle);
        let _ = ctrl.step(SprintDodgeInput {
            allow_gameplay: false,
            sprint_paddle_held: true,
            ..base
        });
        let closed_menu_held = ctrl.step(SprintDodgeInput {
            allow_gameplay: true,
            sprint_paddle_held: true,
            ..base
        });
        assert!(!closed_menu_held.sprint_active);
    }
}
