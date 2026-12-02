pub mod catalyst;
pub mod layout;
pub mod state;
pub mod triton;

pub use catalyst::{
    CastButton, CatalystCapabilities, SpellSchool, WeaponStance, resolve_cast_button,
};

pub use layout::{
    CastHand, DEFAULT_CENTER_DEADZONE, DEFAULT_PRIMARY_PAD_MAX_SPELLS,
    DEFAULT_TRACKPAD_CORNER_RATIO, MAX_PRIMARY_PAD_SPELLS, PadOverlayActivity, PadSide,
    PadSplitOrder, PadZoneSpec, SpellSlotRef, TriggerMode, ZoneGeometry, clamp_to_rounded_square,
    compact_attuned_spells, dynamic_zones, ease_out_fade_alpha, pad_spell_slice,
    ray_rounded_square_distance, resolve_zone, rounded_square_boundary_point,
    rounded_square_sector_samples, select_shared_overlay_pad, wedge_anchor_from_samples,
    zone_anchor_normalized,
};
pub use state::{
    CastAction, CastIntent, CastStateMachine, DEFAULT_CHARGE_PRESSURE_THRESHOLD,
    DEFAULT_FULL_CHARGE_HOLD_MS, MAX_FULL_CHARGE_HOLD_MS, MAX_PRESSURE, MIN_FULL_CHARGE_HOLD_MS,
    MIN_STAGE2_PRESSURE_GAP, PadRuntimeState, PadSample, StateConfig, TouchpadState,
};
pub use triton::{
    ParsedReport, VALVE_VENDOR_ID, ValveUeventInfo, is_supported_valve_pid, is_triton_pid,
    is_triton_puck, parse_hidraw_uevent, parse_report,
};
