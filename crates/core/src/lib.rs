pub mod catalyst;
pub mod geometry;
pub mod overlay_layout;
pub mod roles;
pub mod state;
pub mod triton;
pub mod wheels;
pub mod zones;

pub use catalyst::{
    CastButton, CatalystCapabilities, SpellSchool, WeaponStance, active_cast_buttons,
    resolve_cast_button, resolve_heavy_slot2_cast_button,
};

pub use geometry::{
    DEFAULT_TRACKPAD_CORNER_RATIO, clamp_to_rounded_square, ray_rounded_square_distance,
    rounded_square_boundary_point, rounded_square_sector_samples,
};
pub use overlay_layout::{
    BannerPlacement, MAX_ICON_HOVER_BOOST, PadIconLayout, PadOverlayActivity,
    clamp_wheel_center_to_viewport, compute_banner_placement, compute_icon_layout,
    ease_out_fade_alpha, select_shared_overlay_pad,
};
pub use roles::{
    CastHand, HardswapHand, PadAssignment, PadCategory, PadSide, PerPad, TriggerMode,
    preferred_pad_for_category,
};
pub use wheels::{
    DEFAULT_HARDSWAP_MAX_WEAPONS, DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES,
    DEFAULT_PRIMARY_PAD_MAX_SPELLS, MAX_HARDSWAP_WEAPONS, MAX_PRIMARY_PAD_CONSUMABLES,
    MAX_PRIMARY_PAD_SPELLS, PadWheel, WeaponInventoryCandidate, WheelCounts,
    pad_category_slot_slice, plan_wheels, select_recent_weapons,
};
pub use zones::{
    DEFAULT_CENTER_DEADZONE, PadZoneSpec, ZoneGeometry, dynamic_zones, resolve_zone,
    zone_rotation_offset_deg,
};
pub use state::{
    CastIntent, CastStateMachine, DEFAULT_CHARGE_PRESSURE_THRESHOLD,
    DEFAULT_FULL_CHARGE_HOLD_MS, DEFAULT_PRESSURE_CLICK_THRESHOLD, FrameHapticInput,
    HeavySlot2Action, HeavySlot2Controller, HeavySlot2Input, MAX_FULL_CHARGE_HOLD_MS, MAX_PRESSURE,
    MIN_FULL_CHARGE_HOLD_MS, MIN_STAGE2_PRESSURE_GAP, PadActionTarget, PadRuntimeState, PadSample,
    SLOT_RESTORE_GRACE_MS, Slot1LockController, Slot1LockInput, SprintDodgeAction,
    SprintDodgeController, SprintDodgeInput, SprintState, StateConfig, StepInput,
    TOGGLE_SPRINT_STOP_GRACE_MS, TouchpadState, select_frame_haptic,
};
pub use triton::{
    BackPaddle, BackPaddles, DEFAULT_HAPTIC_STRENGTH, HID_HAPTIC_COMMAND_REPORT_BYTES, HapticEvent,
    ID_OUT_REPORT_HAPTIC_COMMAND, ParsedReport, SC1_BUTTON_LEFT_GRIP, SC1_BUTTON_RIGHT_GRIP,
    STEAMDECK_HBUTTON_L4, STEAMDECK_HBUTTON_R4, STEAMDECK_LBUTTON_L5, STEAMDECK_LBUTTON_R5,
    TRITON_BUTTON_L4, TRITON_BUTTON_L5, TRITON_BUTTON_R4, TRITON_BUTTON_R5,
    TRITON_HAPTIC_CMD_CLICK, TRITON_HAPTIC_CMD_TICK, TRITON_HAPTIC_SIDE_LEFT,
    TRITON_HAPTIC_SIDE_RIGHT, VALVE_VENDOR_ID, ValveUeventInfo, encode_triton_haptic_command,
    frame_hid_output_report, haptic_strength_to_gain_db, is_supported_valve_pid, is_triton_pid,
    is_triton_puck, parse_hidraw_uevent, parse_report, report_id, triton_haptic_side,
};
