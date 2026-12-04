use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use er_sc_core::{
    BackPaddles, CatalystCapabilities, HapticEvent, PadSample, PadSide, SprintState, TouchpadState,
    WeaponStance,
};

use crate::config::ModConfig;
use crate::items::EquippedConsumableInfo;
use crate::spells::AttunedSpellInfo;
use crate::weapons::HardswapWeaponInfo;

/// Active controller HID interface currently delivering live reports (targeted by haptic output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHapticTarget {
    pub path: String,
    pub product_id: u16,
    pub output_report_len: usize,
    pub is_win32_hid: bool,
}

/// Non-blocking haptic pulse request sent from the game or UI thread to the HID writer thread.
#[derive(Debug, Clone, Copy)]
pub struct HapticRequest {
    pub side: PadSide,
    pub event: HapticEvent,
    pub strength: f32,
    pub created_at: Instant,
}

#[derive(Debug, Clone, Copy)]
pub enum HapticMessage {
    /// Proactively open a write handle on the active Triton target without vibrating.
    ProbeTarget,
    /// Close any open write handle because the user disabled haptics (keeps active target).
    CloseHandle,
    /// Controller disconnected; close any cached write handle and reset failure caches.
    Disconnect,
    /// Emit a discrete haptic cue on the active controller.
    Trigger(HapticRequest),
}

/// Diagnostics snapshot for the Page Up in-game settings panel.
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
    pub use_item_vidx: Option<i32>,
    pub backstep_vidx: Option<i32>,
    pub back_paddles: BackPaddles,
    pub raw_buttons: u32,
    pub sprint_state: SprintState,
    pub goods_names_loaded: usize,
    pub weapon_names_loaded: usize,
    pub hardswap_ready: bool,
    pub hardswap_status: String,
    pub last_cast_summary: String,
    pub hid_backend: String,
    pub hid_open_devices: usize,
    pub hid_reports_rx: u64,
    pub hid_last_report_id: Option<u8>,
    pub hid_last_error: Option<String>,
    pub hid_haptics_ok: bool,
    pub hid_haptics_status: String,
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
    /// True raw slot index (`0..10`) currently selected in `EquipItemData`.
    pub active_quick_raw_slot: i32,
    /// Compacted list of currently equipped Quick Items (belt slots).
    pub equipped_consumables: Vec<EquippedConsumableInfo>,
    /// Top recent-acquisition equippable weapons (`sort_id` descending, up to 10) for Hardswaps.
    pub recent_weapons: Vec<HardswapWeaponInfo>,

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
    pub left_hovered_consumable: Option<usize>,
    pub right_hovered_consumable: Option<usize>,
    pub left_hovered_hardswap: Option<usize>,
    pub right_hovered_hardswap: Option<usize>,

    /// Currently casting `(source_pad, compacted_spell_index)`, if any.
    pub active_cast: Option<(PadSide, usize)>,
    /// Currently activating `(source_pad, compacted_consumable_index)`, if any.
    pub active_item: Option<(PadSide, usize)>,
    /// Currently pulsing a completed Hardswap `(source_pad, compacted_weapon_index)`, if any.
    pub active_hardswap: Option<(PadSide, usize)>,
    /// Current vanilla menu-swap lockout reason (mid-dodge, ladder, mid-throw, etc.), if any.
    pub hardswap_lockout: Option<&'static str>,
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
    pub active_target: Option<ActiveHapticTarget>,
    pub haptics_ok: bool,
    pub haptics_status: String,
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
            active_target: None,
            haptics_ok: false,
            haptics_status: "Idle (waiting for controller)".to_string(),
        }
    }
}

/// Shared state coordinated across the HID threads, game tick thread, and ImGui render thread.
pub struct SharedState {
    pub config_path: PathBuf,
    pub config: Mutex<ModConfig>,
    pub hid: Mutex<LiveHidState>,
    pub hud: Mutex<HudSnapshot>,
    /// Native localized `GoodsName` FMG entries loaded asynchronously on startup.
    pub goods_names: RwLock<BTreeMap<i32, String>>,
    /// Native localized `WeaponName` FMG entries loaded asynchronously on startup.
    pub weapon_names: RwLock<BTreeMap<i32, String>>,
    /// True while the user has the interactive Page Up settings window open.
    pub settings_open: AtomicBool,
    /// Optional manual test-cast triggered from the Page Up diagnostics panel (`compacted_spell_idx`).
    pub manual_test_cast: Mutex<Option<usize>>,
    /// Optional manual test Quick Item use triggered from the Page Up diagnostics panel (`compacted_item_idx`).
    pub manual_test_item: Mutex<Option<usize>>,
    /// Optional manual test Hardswap triggered from Diagnostics (`(gaitem_handle, is_right_hand)`).
    pub manual_test_hardswap: Mutex<Option<(u32, bool)>>,
    /// One-shot flag set from Page Up settings to clear peak pressure calibration readouts.
    pub reset_peak_pressure: AtomicBool,
    /// Set by `GameFlowStep` and consumed by `ChrIns_PreBehaviorSafe` to drive native sprinting
    /// (`movement_request_flags.dash`) without holding `UserInputKey::Backstep` on foot.
    pub sprint_dash_active: AtomicBool,
    /// Set by `GameFlowStep` and consumed by `ChrIns_PreBehaviorSafe` while injecting `Backstep`
    /// for Torrent/ladders (and on the transition frame it ends) so releasing the back paddle,
    /// dismounting, or leaving a ladder never triggers an accidental drop-off or dodge roll.
    pub sprint_suppress_sp_move: AtomicBool,
    haptic_tx: SyncSender<HapticMessage>,
    haptic_rx: Mutex<Option<Receiver<HapticMessage>>>,
}

impl SharedState {
    pub fn new(config_path: PathBuf, config: ModConfig) -> Arc<Self> {
        let (haptic_tx, haptic_rx) = mpsc::sync_channel(16);
        Arc::new(Self {
            config_path,
            config: Mutex::new(config),
            hid: Mutex::new(LiveHidState::default()),
            hud: Mutex::new(HudSnapshot::default()),
            goods_names: RwLock::new(BTreeMap::new()),
            weapon_names: RwLock::new(BTreeMap::new()),
            settings_open: AtomicBool::new(false),
            manual_test_cast: Mutex::new(None),
            manual_test_item: Mutex::new(None),
            manual_test_hardswap: Mutex::new(None),
            reset_peak_pressure: AtomicBool::new(false),
            sprint_dash_active: AtomicBool::new(false),
            sprint_suppress_sp_move: AtomicBool::new(false),
            haptic_tx,
            haptic_rx: Mutex::new(Some(haptic_rx)),
        })
    }

    /// Takes the receiving end of the non-blocking haptic queue (called once by the HID module).
    pub fn take_haptic_receiver(&self) -> Option<Receiver<HapticMessage>> {
        self.haptic_rx.lock().ok()?.take()
    }

    /// Queues a non-blocking Triton haptic cue for the background HID writer thread.
    pub fn send_haptic(&self, side: PadSide, event: HapticEvent, strength: f32) {
        if !strength.is_finite() || strength <= 0.001 {
            return;
        }
        let _ = self.haptic_tx.try_send(HapticMessage::Trigger(HapticRequest {
            side,
            event,
            strength: strength.clamp(0.0, 1.0),
            created_at: Instant::now(),
        }));
    }

    /// Asks the haptic writer thread to open a write handle on the newly active controller
    /// target when aligned haptics are enabled (stays read-only when disabled).
    pub fn probe_haptics(&self) {
        if self.config.lock().is_ok_and(|c| c.haptics_enabled) {
            let _ = self.haptic_tx.try_send(HapticMessage::ProbeTarget);
        } else {
            let _ = self.haptic_tx.try_send(HapticMessage::CloseHandle);
        }
    }

    /// Closes any cached HID write handle when the user disables aligned haptics.
    pub fn disable_haptics_handle(&self) {
        let _ = self.haptic_tx.try_send(HapticMessage::CloseHandle);
    }

    /// Notifies the haptic writer thread to close any cached handle after controller disconnect.
    pub fn notify_haptics_disconnect(&self) {
        let _ = self.haptic_tx.try_send(HapticMessage::Disconnect);
    }
}
