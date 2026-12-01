pub mod layout;
pub mod packet;
pub mod state;

pub use layout::{
    CastHand, PadLayout, PadSide, PadSplitOrder, PadZoneSpec, SpellSlotRef, TriggerMode,
    ZoneGeometry, compact_attuned_spells, resolve_zone, spell_index_for_zone,
};
pub use packet::{DEFAULT_UDP_PORT, PACKET_MAGIC, PACKET_SIZE, PACKET_VERSION, PadSample, TouchpadPacket};
pub use state::{CastAction, CastIntent, CastStateMachine, PadRuntimeState, StateConfig};
