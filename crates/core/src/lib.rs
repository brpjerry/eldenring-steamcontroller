//! Platform-independent core of the mod: controller report parsing, the touchpad state machine
//! and the wheel layout. The modules are private and this list is the crate's whole public API,
//! so rustc reports any item the mod does not use as dead code.

mod catalyst;
mod geometry;
mod overlay_layout;
mod roles;
mod state;
mod triton;
mod wheels;
mod zones;

pub use catalyst::{
    CastButton, CatalystCapabilities, SpellSchool, WeaponStance, active_cast_buttons,
    resolve_cast_button, resolve_heavy_slot2_cast_button,
};
pub use geometry::{
    DEFAULT_TRACKPAD_CORNER_RATIO, clamp_to_rounded_square, rounded_square_boundary_point,
    rounded_square_sector_samples,
};
pub use overlay_layout::{
    PadIconLayout, PadOverlayActivity, acting_icon_boost, clamp_wheel_center_to_viewport,
    compute_banner_placement, compute_icon_layout, ease_out_fade_alpha, select_shared_overlay_pad,
};
pub use roles::{
    CastHand, HardswapHand, PadAssignment, PadCategory, PadFallback, PadSide, PerPad, TriggerMode,
    preferred_pad_for_category,
};
pub use state::{
    CastIntent, CastStateMachine, ChargeAnimSnapshot, DPadBits, FrameHapticInput,
    HeavySlot2Controller, HeavySlot2Input, MAX_FULL_CHARGE_HOLD_MS, MAX_PRESSURE,
    MIN_FULL_CHARGE_HOLD_MS, PadActionTarget, PadFallbackAction, PadFallbackController,
    PadFallbackInput, PadRuntimeState, PadSample, Slot1LockController, Slot1LockInput,
    SprintDodgeAction, SprintDodgeController, SprintDodgeInput, SprintState, StateConfig,
    StepInput, TouchpadState, select_frame_haptic,
};
pub use triton::{
    BackPaddle, BackPaddles, DEFAULT_HAPTIC_STRENGTH, HapticEvent, PID_STEAM_DECK, PID_TRITON_PUCK,
    PID_TRITON_WIRED, ParsedReport, VALVE_VENDOR_ID, encode_triton_haptic_command,
    frame_hid_output_report, haptic_strength_to_gain_db, is_supported_valve_pid, is_triton_pid,
    is_triton_puck, parse_hidraw_uevent, parse_report, report_id,
};
pub use wheels::{
    DEFAULT_HARDSWAP_MAX_WEAPONS, DEFAULT_PRIMARY_PAD_MAX_HARDSWAPS, MAX_HARDSWAP_WEAPONS,
    MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, PadWheel, WeaponInventoryCandidate,
    WheelCounts, has_active_wheel_category, is_pad_wheel_available, plan_wheels,
    select_hardswap_weapons,
};
pub use zones::{ZoneGeometry, dynamic_zones};
