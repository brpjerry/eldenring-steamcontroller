pub mod catalyst;
pub mod layout;
pub mod state;
pub mod triton;

pub use catalyst::{
    CastButton, CatalystCapabilities, SpellSchool, WeaponStance, active_cast_buttons,
    resolve_cast_button, resolve_heavy_slot2_cast_button,
};

pub use layout::{
    BannerPlacement, CastHand, DEFAULT_CENTER_DEADZONE, DEFAULT_HARDSWAP_MAX_WEAPONS,
    DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES, DEFAULT_PRIMARY_PAD_MAX_SPELLS,
    DEFAULT_TRACKPAD_CORNER_RATIO, HardswapHand, MAX_HARDSWAP_WEAPONS, MAX_ICON_HOVER_BOOST,
    MAX_PRIMARY_PAD_CONSUMABLES, MAX_PRIMARY_PAD_SPELLS, PadAssignment, PadCategory, PadIconLayout,
    PadOverlayActivity, PadSide, PadZoneSpec, QuickItemSlotRef, SpellSlotRef, TriggerMode,
    WeaponInventoryCandidate, ZoneGeometry, clamp_to_rounded_square,
    clamp_wheel_center_to_viewport, compact_attuned_spells, compact_equipped_items,
    compute_banner_placement, compute_icon_layout, dynamic_zones, ease_out_fade_alpha,
    pad_category_slot_slice, pad_consumable_indices, pad_hardswap_indices, pad_spell_indices,
    preferred_pad_for_category, ray_rounded_square_distance, resolve_zone,
    rounded_square_boundary_point, rounded_square_sector_samples, select_recent_weapons,
    select_shared_overlay_pad, zone_rotation_offset_deg,
};
pub use state::{
    CastAction, CastIntent, CastStateMachine, DEFAULT_CHARGE_PRESSURE_THRESHOLD,
    DEFAULT_FULL_CHARGE_HOLD_MS, DEFAULT_PRESSURE_CLICK_THRESHOLD, FrameHapticInput,
    HeavySlot2Action, HeavySlot2Controller, HeavySlot2Input, MAX_FULL_CHARGE_HOLD_MS, MAX_PRESSURE,
    MIN_FULL_CHARGE_HOLD_MS, MIN_STAGE2_PRESSURE_GAP, PadActionTarget, PadRuntimeState, PadSample,
    SLOT1_RESTORE_GRACE_MS, Slot1LockController, Slot1LockInput, SprintDodgeAction,
    SprintDodgeController, SprintDodgeInput, SprintState, StateConfig, TOGGLE_SPRINT_STOP_GRACE_MS,
    TouchpadState, select_frame_haptic,
};
pub use triton::{
    BackPaddle, BackPaddles, DEFAULT_HAPTIC_STRENGTH, HID_HAPTIC_COMMAND_REPORT_BYTES,
    HID_HAPTIC_PULSE_REPORT_BYTES, HapticEvent, ID_OUT_REPORT_HAPTIC_COMMAND,
    ID_OUT_REPORT_HAPTIC_PULSE, ID_OUT_REPORT_HAPTIC_RUMBLE, ParsedReport, SC1_BUTTON_LEFT_GRIP,
    SC1_BUTTON_RIGHT_GRIP, STEAMDECK_HBUTTON_L4, STEAMDECK_HBUTTON_R4, STEAMDECK_LBUTTON_L5,
    STEAMDECK_LBUTTON_R5, TRITON_BUTTON_L4, TRITON_BUTTON_L5, TRITON_BUTTON_R4, TRITON_BUTTON_R5,
    TRITON_HAPTIC_CMD_CLICK, TRITON_HAPTIC_CMD_OFF, TRITON_HAPTIC_CMD_TICK,
    TRITON_HAPTIC_SIDE_BOTH, TRITON_HAPTIC_SIDE_LEFT, TRITON_HAPTIC_SIDE_RIGHT, VALVE_VENDOR_ID,
    ValveUeventInfo, encode_triton_haptic_command, encode_triton_haptic_pulse,
    frame_hid_output_report, haptic_strength_to_gain_db, is_supported_valve_pid, is_triton_pid,
    is_triton_puck, parse_hidraw_uevent, parse_report, report_id, triton_haptic_side,
};
