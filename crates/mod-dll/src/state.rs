use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use er_sc_core::{CatalystCapabilities, PadSample, PadSide, TouchpadState, WeaponStance};

use crate::config::ModConfig;
use crate::spells::AttunedSpellInfo;

/// Diagnostics snapshot for the F9 in-game settings panel.
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsInfo {
    pub in_game: bool,
    pub allow_polling: bool,
    pub stance: WeaponStance,
    pub right_weapon_id: i32,
    pub left_weapon_id: i32,
    pub right_catalyst: CatalystCapabilities,
    pub left_catalyst: CatalystCapabilities,
    pub attack_vidx: Option<i32>,
    pub strong_attack_vidx: Option<i32>,
    pub guard_vidx: Option<i32>,
    pub skill_vidx: Option<i32>,
    pub last_cast_summary: String,
    pub hid_backend: String,
    pub hid_open_devices: usize,
    pub hid_reports_rx: u64,
    pub hid_last_report_id: Option<u8>,
    pub hid_last_error: Option<String>,
}

/// Read-only snapshot published each game tick for the DX12 ImGui overlay thread.
/// Keeping this completely decoupled from FromSoftware pointers prevents any
/// cross-thread memory races between `GameFlowStep` and DX12 `Present`.
#[derive(Debug, Clone, Default)]
pub struct HudSnapshot {
    pub in_game: bool,
    pub hid_attached: bool,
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
    pub left_effective_clicked: bool,
    pub right_effective_clicked: bool,
    pub left_charge_pressed: bool,
    pub right_charge_pressed: bool,
    pub left_charge_locked: bool,
    pub right_charge_locked: bool,
    pub left_peak_pressure: f32,
    pub right_peak_pressure: f32,
    pub left_hovered_zone: Option<usize>,
    pub right_hovered_zone: Option<usize>,
    pub left_hovered_spell: Option<usize>,
    pub right_hovered_spell: Option<usize>,

    /// Currently casting `(source_pad, compacted_spell_index)`, if any.
    pub active_cast: Option<(PadSide, usize)>,
    /// True while `active_cast` is latched into a Stage 2 full-charge hold.
    pub active_cast_charge_locked: bool,
    /// Normalized `0.0..=1.0` elapsed progress of the latched Stage 2 full-charge hold.
    pub active_cast_charge_progress: f32,
    pub last_left_touch: Option<Instant>,
    pub last_right_touch: Option<Instant>,

    pub diag: DiagnosticsInfo,
}

/// Live in-process HID reader state updated by the background HID reader threads.
#[derive(Debug, Clone)]
pub struct LiveHidState {
    pub backend: String,
    pub open_device_count: usize,
    pub state: TouchpadState,
    pub last_report_at: Option<Instant>,
    pub total_reports: u64,
    pub last_report_id: Option<u8>,
    pub last_error: Option<String>,
}

impl Default for LiveHidState {
    fn default() -> Self {
        Self {
            backend: "Scanning...".to_string(),
            open_device_count: 0,
            state: TouchpadState::default(),
            last_report_at: None,
            total_reports: 0,
            last_report_id: None,
            last_error: None,
        }
    }
}

/// Shared state coordinated across the HID threads, game tick thread, and ImGui render thread.
pub struct SharedState {
    pub config_path: PathBuf,
    pub config: Mutex<ModConfig>,
    pub hid: Mutex<LiveHidState>,
    pub hud: Mutex<HudSnapshot>,
    /// True while the user has the interactive F9 settings window open.
    pub settings_open: Mutex<bool>,
    /// Optional manual test-cast triggered from the F9 diagnostics panel (`compacted_spell_idx`).
    pub manual_test_cast: Mutex<Option<usize>>,
    /// One-shot flag set from F9 to clear peak pressure calibration readouts.
    pub reset_peak_pressure: AtomicBool,
}

impl SharedState {
    pub fn new(config_path: PathBuf, config: ModConfig) -> Arc<Self> {
        Arc::new(Self {
            config_path,
            config: Mutex::new(config),
            hid: Mutex::new(LiveHidState::default()),
            hud: Mutex::new(HudSnapshot::default()),
            settings_open: Mutex::new(false),
            manual_test_cast: Mutex::new(None),
            reset_peak_pressure: AtomicBool::new(false),
        })
    }
}
