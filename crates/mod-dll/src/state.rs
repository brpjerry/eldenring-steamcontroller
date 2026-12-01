use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use er_sc_protocol::{PadSample, PadSide, TouchpadPacket};

use crate::config::ModConfig;
use crate::spells::AttunedSpellInfo;

/// Diagnostics snapshot for the F9 in-game settings panel.
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsInfo {
    pub in_game: bool,
    pub allow_polling: bool,
    pub right_weapon_id: i32,
    pub left_weapon_id: i32,
    pub right_can_sorcery: bool,
    pub right_can_incantation: bool,
    pub left_can_sorcery: bool,
    pub left_can_incantation: bool,
    pub attack_vidx: Option<i32>,
    pub guard_vidx: Option<i32>,
    pub last_cast_summary: String,
    pub bridge_packets_rx: u64,
}

/// Read-only snapshot published each game tick for the DX12 ImGui overlay thread.
/// Keeping this completely decoupled from FromSoftware pointers prevents any
/// cross-thread memory races between `GameFlowStep` and DX12 `Present`.
#[derive(Debug, Clone, Default)]
pub struct HudSnapshot {
    pub in_game: bool,
    pub bridge_alive: bool,
    pub controller_connected: bool,
    pub current_fp: u32,
    pub max_fp: u32,
    pub unlocked_magic_slots: u32,
    /// True raw slot index (`0..14`) currently selected in `EquipMagicData`.
    pub active_raw_slot: i32,
    /// Compacted list of currently attuned spells.
    pub attuned_spells: Vec<AttunedSpellInfo>,

    pub left_sample: PadSample,
    pub right_sample: PadSample,
    pub left_hovered_zone: Option<usize>,
    pub right_hovered_zone: Option<usize>,
    pub left_hovered_spell: Option<usize>,
    pub right_hovered_spell: Option<usize>,

    /// Currently casting `(source_pad, compacted_spell_index)`, if any.
    pub active_cast: Option<(PadSide, usize)>,
    pub last_left_touch: Option<Instant>,
    pub last_right_touch: Option<Instant>,

    pub diag: DiagnosticsInfo,
}

/// Latest raw packet received from the UDP listener thread.
#[derive(Debug, Clone, Default)]
pub struct LatestUdpPacket {
    pub packet: TouchpadPacket,
    pub received_at: Option<Instant>,
    pub total_packets: u64,
}

/// Shared state coordinated across the UDP thread, game tick thread, and ImGui render thread.
pub struct SharedState {
    pub config_path: PathBuf,
    pub config: Mutex<ModConfig>,
    pub udp: Mutex<LatestUdpPacket>,
    pub hud: Mutex<HudSnapshot>,
    /// True while the user has the interactive F9 settings window open.
    pub settings_open: Mutex<bool>,
    /// Optional manual test-cast triggered from the F9 diagnostics panel (`compacted_spell_idx`).
    pub manual_test_cast: Mutex<Option<usize>>,
}

impl SharedState {
    pub fn new(config_path: PathBuf, config: ModConfig) -> Arc<Self> {
        Arc::new(Self {
            config_path,
            config: Mutex::new(config),
            udp: Mutex::new(LatestUdpPacket::default()),
            hud: Mutex::new(HudSnapshot::default()),
            settings_open: Mutex::new(false),
            manual_test_cast: Mutex::new(None),
        })
    }
}
