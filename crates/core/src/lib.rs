pub mod catalyst;
pub mod layout;
pub mod state;
pub mod triton;

pub use catalyst::{
    CastButton, CatalystCapabilities, SpellSchool, WeaponStance, resolve_cast_button,
};

pub use layout::{
    CastHand, PadLayout, PadSide, PadSplitOrder, PadZoneSpec, SpellSlotRef, TriggerMode,
    ZoneGeometry, compact_attuned_spells, layout_zones, resolve_zone, spell_index_for_zone,
};
pub use state::{
    CastAction, CastIntent, CastStateMachine, PadRuntimeState, PadSample, StateConfig,
    TouchpadState,
};
pub use triton::{
    ParsedReport, VALVE_VENDOR_ID, ValveUeventInfo, is_supported_valve_pid, is_triton_pid,
    is_triton_puck, parse_hidraw_uevent, parse_report,
};
