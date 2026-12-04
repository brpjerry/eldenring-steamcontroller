use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use er_sc_core::{
    BackPaddles, CatalystCapabilities, HapticEvent, PadSample, PadSide, ParsedReport, SprintState,
    TouchpadState, WeaponStance, is_triton_pid,
};

use crate::config::ModConfig;
use crate::items::EquippedConsumableInfo;
use crate::spells::AttunedSpellInfo;
use crate::weapons::HardswapWeaponInfo;

/// How long the owning device may go without a `State` report before another streaming device
/// may take ownership from it.
pub const OWNER_SILENCE_TAKEOVER: Duration = Duration::from_secs(1);

/// How long the game task keeps using the last pad state without a new report before it reads
/// the controller as disconnected.
pub const STALE_HID_TIMEOUT: Duration = Duration::from_secs(5);

/// First retry delay for a HID device path whose reader failed; doubles per consecutive failure.
pub const READER_RETRY_MIN: Duration = Duration::from_secs(2);
/// Upper bound of the reader retry delay.
pub const READER_RETRY_MAX: Duration = Duration::from_secs(60);

/// One controller HID interface with a reader thread. The interface that owns the live pad
/// state (`LiveHidState::active_target`) is also the one targeted by haptic output.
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
    /// Changes every time ownership is claimed or released, so a reader of `state` can tell
    /// one owner's samples from the next owner's (`frame_input`).
    pub owner_generation: u64,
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
            owner_generation: 0,
            haptics_ok: false,
            haptics_status: "Idle (waiting for controller)".to_string(),
        }
    }
}

/// What the caller must tell the haptic writer after a `LiveHidState` transition, once it has
/// dropped the `hid` lock (`SharedState::send_hid_effect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum HidEffect {
    None,
    /// A new device owns the pad state: retarget the write handle.
    Probe,
    /// Ownership was released: close the write handle.
    Disconnect,
}

impl LiveHidState {
    /// Applies one parsed report read from `src` at `now`.
    ///
    /// Ownership rule: `active_target` is the owner, and only the owner's `State` reports
    /// reach `state`. A `State` report makes `src` the owner when there is no owner, when
    /// `src` is a Triton and the owner is not, or when the owner has sent no `State` report
    /// for `OWNER_SILENCE_TAKEOVER`. Ownership is released, resetting `state`, by the owner's
    /// wireless disconnect report and by its reader exiting (`reader_exited`). Every other
    /// report is ignored.
    pub fn apply_report(
        &mut self,
        src: &ActiveHapticTarget,
        parsed: ParsedReport,
        now: Instant,
    ) -> HidEffect {
        let is_owner = self.owns(&src.path);
        match parsed {
            ParsedReport::State {
                left,
                right,
                left_grip_touched,
                right_grip_touched,
                back_paddles,
                raw_buttons,
            } => {
                let claims = !is_owner
                    && self.active_target.as_ref().is_none_or(|owner| {
                        (is_triton_pid(src.product_id) && !is_triton_pid(owner.product_id))
                            || self.last_report_at.is_none_or(|at| {
                                now.duration_since(at) >= OWNER_SILENCE_TAKEOVER
                            })
                    });
                if !is_owner && !claims {
                    return HidEffect::None;
                }
                self.state = TouchpadState {
                    connected: true,
                    left_grip_touched,
                    right_grip_touched,
                    back_paddles,
                    raw_buttons,
                    left,
                    right,
                };
                self.last_report_at = Some(now);
                if claims {
                    self.active_target = Some(src.clone());
                    self.owner_generation += 1;
                    HidEffect::Probe
                } else {
                    HidEffect::None
                }
            }
            ParsedReport::Wireless { connected: false } if is_owner => self.release_owner(),
            ParsedReport::Wireless { .. } | ParsedReport::Ignored => HidEffect::None,
        }
    }

    /// Records that the reader for `path` exited, leaving `remaining` readers open, and
    /// releases ownership if that reader was the owner's.
    pub fn reader_exited(&mut self, path: &str, remaining: usize) -> HidEffect {
        self.open_device_count = remaining;
        if self.owns(path) {
            self.release_owner()
        } else {
            HidEffect::None
        }
    }

    /// The pad state the game task steps with at `now`. `seen_generation` is the
    /// `owner_generation` the game task saw on its previous frame and is updated in place.
    ///
    /// The state reads as disconnected once no report has arrived for `STALE_HID_TIMEOUT`, and
    /// on the first frame after ownership was claimed or released: that frame takes every
    /// controller through its disconnect reset, so no gesture or toggle carries over from one
    /// owner's samples to the next (or to the same device after a reclaim), and the new owner's
    /// samples start from a fresh first frame.
    pub fn frame_input(&self, now: Instant, seen_generation: &mut u64) -> TouchpadState {
        let handoff =
            std::mem::replace(seen_generation, self.owner_generation) != self.owner_generation;
        let fresh = self
            .last_report_at
            .is_some_and(|at| now.duration_since(at) <= STALE_HID_TIMEOUT);
        if fresh && !handoff {
            self.state
        } else {
            TouchpadState::default()
        }
    }

    fn owns(&self, path: &str) -> bool {
        self.active_target.as_ref().is_some_and(|t| t.path == path)
    }

    /// Returns to the disconnected state: no owner, nothing touched or held.
    fn release_owner(&mut self) -> HidEffect {
        self.active_target = None;
        self.owner_generation += 1;
        self.state = TouchpadState::default();
        HidEffect::Disconnect
    }
}

/// Retry backoff for one HID device path, kept by the HID manager across reader threads.
/// Replaced with `ReaderRetry::default()` once a reader for the path delivers a report.
#[derive(Debug, Default)]
pub struct ReaderRetry {
    /// Delay applied after the latest failure; zero until the first one.
    delay: Duration,
    retry_after: Option<Instant>,
    last_error: Option<String>,
}

impl ReaderRetry {
    /// Whether the manager may start another reader for this path at `now`.
    pub fn due(&self, now: Instant) -> bool {
        self.retry_after.is_none_or(|at| now >= at)
    }

    /// The earliest time another reader may start, when a failure is pending.
    pub fn retry_after(&self) -> Option<Instant> {
        self.retry_after
    }

    /// Records that the reader started at `started_at` failed with `error`, and schedules the
    /// next attempt `READER_RETRY_MIN` after that start, doubling per consecutive failure up to
    /// `READER_RETRY_MAX`. Returns whether `error` differs from the previous failure's text,
    /// which is when the caller should log it.
    pub fn record_failure(&mut self, error: &str, started_at: Instant) -> bool {
        self.delay = if self.delay.is_zero() {
            READER_RETRY_MIN
        } else {
            self.delay.saturating_mul(2).min(READER_RETRY_MAX)
        };
        self.retry_after = Some(started_at + self.delay);
        let changed = self.last_error.as_deref() != Some(error);
        if changed {
            self.last_error = Some(error.to_string());
        }
        changed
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

    /// Forwards the outcome of a `LiveHidState` transition to the haptic writer thread. Call it
    /// after dropping the `hid` lock.
    pub fn send_hid_effect(&self, effect: HidEffect) {
        match effect {
            HidEffect::None => {}
            HidEffect::Probe => self.probe_haptics(),
            HidEffect::Disconnect => {
                let _ = self.haptic_tx.try_send(HapticMessage::Disconnect);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use er_sc_core::triton::{PID_STEAM_DECK, PID_TRITON_PUCK, PID_TRITON_WIRED};
    use er_sc_core::{CastAction, CastStateMachine, StateConfig, TriggerMode};

    use super::*;

    fn device(path: &str, product_id: u16) -> ActiveHapticTarget {
        ActiveHapticTarget {
            path: path.to_string(),
            product_id,
            output_report_len: 64,
            is_win32_hid: false,
        }
    }

    /// A `State` report with everything held, told apart by `raw_buttons`.
    fn held(raw_buttons: u32) -> ParsedReport {
        let pad = PadSample {
            touched: true,
            clicked: true,
            x: 0.5,
            y: -0.5,
            pressure: 1.0,
        };
        ParsedReport::State {
            left: pad,
            right: pad,
            left_grip_touched: true,
            right_grip_touched: true,
            back_paddles: BackPaddles {
                l4: true,
                l5: true,
                r4: true,
                r5: true,
            },
            raw_buttons,
        }
    }

    fn owner_path(hid: &LiveHidState) -> Option<&str> {
        hid.active_target.as_ref().map(|t| t.path.as_str())
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn first_state_report_claims_ownership_and_later_ones_only_update() {
        let t0 = Instant::now();
        let triton = device("a", PID_TRITON_WIRED);
        let mut hid = LiveHidState::default();

        assert_eq!(hid.apply_report(&triton, ParsedReport::Ignored, t0), HidEffect::None);
        assert_eq!(
            hid.apply_report(&triton, ParsedReport::Wireless { connected: true }, t0),
            HidEffect::None
        );
        assert_eq!(hid.active_target, None);
        assert_eq!(hid.state, TouchpadState::default());

        assert_eq!(hid.apply_report(&triton, held(1), t0), HidEffect::Probe);
        assert_eq!(hid.active_target.as_ref(), Some(&triton));
        assert!(hid.state.connected && hid.state.left.clicked && hid.state.right_grip_touched);
        assert_eq!(hid.last_report_at, Some(t0));

        let t1 = t0 + Duration::from_millis(4);
        assert_eq!(hid.apply_report(&triton, held(2), t1), HidEffect::None);
        assert_eq!(hid.state.raw_buttons, 2);
        assert_eq!(hid.last_report_at, Some(t1));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn claim_rule_covers_every_owner_source_and_silence_combination() {
        let t0 = Instant::now();
        for owner_pid in [None, Some(PID_TRITON_WIRED), Some(PID_STEAM_DECK)] {
            for src_pid in [PID_TRITON_PUCK, PID_STEAM_DECK] {
                for owner_silent in [false, true] {
                    let mut hid = LiveHidState::default();
                    if let Some(pid) = owner_pid {
                        let _ = hid.apply_report(&device("owner", pid), held(1), t0);
                    }
                    let gap = if owner_silent {
                        OWNER_SILENCE_TAKEOVER
                    } else {
                        OWNER_SILENCE_TAKEOVER - Duration::from_millis(1)
                    };
                    let src = device("src", src_pid);
                    let effect = hid.apply_report(&src, held(2), t0 + gap);

                    let preempts = owner_pid == Some(PID_STEAM_DECK) && src_pid == PID_TRITON_PUCK;
                    let claims = owner_pid.is_none() || preempts || owner_silent;
                    let case = format!("owner {owner_pid:?}, src {src_pid:#06x}, {owner_silent}");
                    if claims {
                        assert_eq!(effect, HidEffect::Probe, "{case}");
                        assert_eq!(owner_path(&hid), Some("src"), "{case}");
                        assert_eq!(hid.state.raw_buttons, 2, "{case}");
                        assert_eq!(hid.last_report_at, Some(t0 + gap), "{case}");
                    } else {
                        assert_eq!(effect, HidEffect::None, "{case}");
                        assert_eq!(owner_path(&hid), Some("owner"), "{case}");
                        assert_eq!(hid.state.raw_buttons, 1, "{case}");
                        assert_eq!(hid.last_report_at, Some(t0), "{case}");
                    }
                }
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn interleaved_reports_from_two_devices_never_mix() {
        let t0 = Instant::now();
        let (a, b) = (device("a", PID_TRITON_PUCK), device("b", PID_TRITON_PUCK));
        let untouched = ParsedReport::State {
            left: PadSample::default(),
            right: PadSample::default(),
            left_grip_touched: false,
            right_grip_touched: false,
            back_paddles: BackPaddles::default(),
            raw_buttons: 0,
        };
        let mut hid = LiveHidState::default();
        let _ = hid.apply_report(&a, held(7), t0);

        // Both stream for well over the takeover bound; `b` never gets a turn because `a`
        // is never silent.
        for ms in (4..3000).step_by(4) {
            let now = t0 + Duration::from_millis(ms);
            assert_eq!(hid.apply_report(&b, untouched, now), HidEffect::None);
            assert!(hid.state.left.touched, "non-owner report leaked at {ms} ms");
            assert_eq!(hid.apply_report(&a, held(7), now), HidEffect::None);
        }
        assert_eq!(owner_path(&hid), Some("a"));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn triton_preempts_legacy_owner_but_not_the_reverse() {
        let t0 = Instant::now();
        let (deck, triton) = (device("deck", PID_STEAM_DECK), device("triton", PID_TRITON_WIRED));
        let mut hid = LiveHidState::default();

        assert_eq!(hid.apply_report(&deck, held(1), t0), HidEffect::Probe);
        assert_eq!(hid.apply_report(&triton, held(2), t0), HidEffect::Probe);
        assert_eq!(hid.active_target.as_ref(), Some(&triton));
        assert_eq!(hid.apply_report(&deck, held(1), t0), HidEffect::None);
        assert_eq!(hid.state.raw_buttons, 2);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn owner_reader_exit_resets_state_while_other_readers_stay_open() {
        let t0 = Instant::now();
        let (a, b) = (device("a", PID_TRITON_PUCK), device("b", PID_TRITON_PUCK));
        let mut hid = LiveHidState::default();
        let _ = hid.apply_report(&a, held(1), t0);

        assert_eq!(hid.reader_exited("b", 4), HidEffect::None);
        assert_eq!(hid.open_device_count, 4);
        assert_eq!(owner_path(&hid), Some("a"));
        assert!(hid.state.connected);

        assert_eq!(hid.reader_exited("a", 3), HidEffect::Disconnect);
        assert_eq!(hid.open_device_count, 3);
        assert_eq!(hid.active_target, None);
        // Everything is cleared, grips and paddles included.
        assert_eq!(hid.state, TouchpadState::default());

        // A remaining device takes over with its next report, without waiting out the
        // silence bound.
        assert_eq!(hid.apply_report(&b, held(2), t0), HidEffect::Probe);
        assert_eq!(owner_path(&hid), Some("b"));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn wireless_disconnect_releases_only_when_sent_by_the_owner() {
        let t0 = Instant::now();
        let (a, b) = (device("a", PID_TRITON_PUCK), device("b", PID_TRITON_PUCK));
        let gone = ParsedReport::Wireless { connected: false };
        let mut hid = LiveHidState::default();

        assert_eq!(hid.apply_report(&b, gone, t0), HidEffect::None);

        let _ = hid.apply_report(&a, held(1), t0);
        assert_eq!(hid.apply_report(&b, gone, t0), HidEffect::None);
        assert_eq!(owner_path(&hid), Some("a"));
        assert_eq!(hid.state.raw_buttons, 1);

        assert_eq!(hid.apply_report(&a, gone, t0), HidEffect::Disconnect);
        assert_eq!(hid.active_target, None);
        assert_eq!(hid.state, TouchpadState::default());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn preempted_owner_reclaims_after_the_new_owner_goes_silent() {
        let t0 = Instant::now();
        let (deck, triton) = (device("deck", PID_STEAM_DECK), device("triton", PID_TRITON_WIRED));
        let mut hid = LiveHidState::default();
        let _ = hid.apply_report(&deck, held(1), t0);
        let _ = hid.apply_report(&triton, held(2), t0);

        let early = t0 + OWNER_SILENCE_TAKEOVER / 2;
        assert_eq!(hid.apply_report(&deck, held(1), early), HidEffect::None);
        assert_eq!(hid.state.raw_buttons, 2);

        let late = t0 + OWNER_SILENCE_TAKEOVER;
        assert_eq!(hid.apply_report(&deck, held(1), late), HidEffect::Probe);
        assert_eq!(hid.active_target.as_ref(), Some(&deck));
        assert_eq!(hid.state.raw_buttons, 1);

        // The Triton preempts again as soon as it reports.
        assert_eq!(hid.apply_report(&triton, held(2), late), HidEffect::Probe);
    }

    /// A `State` report with only the right pad set.
    fn right_pad(right: PadSample) -> ParsedReport {
        ParsedReport::State {
            left: PadSample::default(),
            right,
            left_grip_touched: false,
            right_grip_touched: false,
            back_paddles: BackPaddles::default(),
            raw_buttons: 0,
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn owner_handoff_between_frames_never_completes_a_touch_release() {
        let cfg = StateConfig {
            trigger_mode: TriggerMode::TouchRelease,
            ..StateConfig::default()
        };
        let hovering = right_pad(PadSample {
            touched: true,
            y: -0.8,
            pressure: 0.1,
            ..PadSample::default()
        });
        let lifted = right_pad(PadSample::default());
        let deck = device("deck", PID_STEAM_DECK);
        let t0 = Instant::now();
        let t1 = t0 + OWNER_SILENCE_TAKEOVER;

        // Each case moves the hovering deck's pad state to a lifted pad between two frames.
        type Handoff = fn(&mut LiveHidState, ParsedReport, Instant);
        let cases: [(&str, Handoff); 5] = [
            ("same owner lifts", |hid, lifted, t1| {
                let _ = hid.apply_report(&device("deck", PID_STEAM_DECK), lifted, t1);
            }),
            ("triton preempts", |hid, lifted, t1| {
                let _ = hid.apply_report(&device("triton", PID_TRITON_WIRED), lifted, t1);
            }),
            ("silence takeover", |hid, lifted, t1| {
                let _ = hid.apply_report(&device("deck2", PID_STEAM_DECK), lifted, t1);
            }),
            ("reader exit and reclaim", |hid, lifted, t1| {
                let _ = hid.reader_exited("deck", 0);
                let _ = hid.apply_report(&device("deck", PID_STEAM_DECK), lifted, t1);
            }),
            ("wireless disconnect and reclaim", |hid, lifted, t1| {
                let deck = device("deck", PID_STEAM_DECK);
                let _ = hid.apply_report(&deck, ParsedReport::Wireless { connected: false }, t1);
                let _ = hid.apply_report(&deck, lifted, t1);
            }),
        ];
        let mut fired_cases = Vec::new();
        for (case, handoff) in cases {
            let mut hid = LiveHidState::default();
            let mut sm = CastStateMachine::new();
            // What the game task does each frame (`game.rs::step_game_frame`).
            let mut seen_generation = 0;
            let mut frame = |hid: &LiveHidState, now| {
                let input = hid.frame_input(now, &mut seen_generation);
                sm.step(&input, &cfg, 4, true)
            };
            let _ = hid.apply_report(&deck, hovering, t0);
            for _ in 0..2 {
                assert_eq!(frame(&hid, t0), CastAction::None, "{case}");
            }

            handoff(&mut hid, lifted, t1);
            for _ in 0..3 {
                if frame(&hid, t1) != CastAction::None {
                    fired_cases.push(case);
                    break;
                }
            }
        }
        // Only the owner that was touching may complete its own release.
        assert_eq!(fired_cases, ["same owner lifts"]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn owner_generation_changes_on_every_claim_and_release_only() {
        let t0 = Instant::now();
        let (deck, triton) = (device("deck", PID_STEAM_DECK), device("triton", PID_TRITON_WIRED));
        let gone = ParsedReport::Wireless { connected: false };
        let mut hid = LiveHidState::default();
        let mut last = hid.owner_generation;
        let mut changed = |hid: &LiveHidState| {
            std::mem::replace(&mut last, hid.owner_generation) != hid.owner_generation
        };

        let _ = hid.apply_report(&deck, held(1), t0);
        assert!(changed(&hid), "first claim");
        // Owner updates, non-owner reports and a non-owner reader exit leave it alone.
        let _ = hid.apply_report(&deck, held(2), t0);
        let _ = hid.apply_report(&device("other", PID_STEAM_DECK), held(3), t0);
        let _ = hid.apply_report(&triton, gone, t0);
        let _ = hid.reader_exited("other", 1);
        assert!(!changed(&hid), "no ownership change");

        let _ = hid.apply_report(&triton, held(4), t0);
        assert!(changed(&hid), "preemption");
        let _ = hid.apply_report(&triton, gone, t0);
        assert!(changed(&hid), "wireless disconnect");
        let _ = hid.apply_report(&triton, held(5), t0);
        assert!(changed(&hid), "reclaim of the same path");
        let _ = hid.reader_exited("triton", 0);
        assert!(changed(&hid), "owner reader exit");
        let _ = hid.apply_report(&triton, held(6), t0);
        assert!(changed(&hid), "reclaim after reader exit");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn frame_input_reads_disconnected_once_per_handoff_and_when_stale() {
        let t0 = Instant::now();
        let mut hid = LiveHidState::default();
        let mut seen = 0;
        assert_eq!(hid.frame_input(t0, &mut seen), TouchpadState::default());

        let _ = hid.apply_report(&device("a", PID_TRITON_PUCK), held(1), t0);
        // First frame of the new owner: disconnected, and the generation is now seen.
        assert_eq!(hid.frame_input(t0, &mut seen), TouchpadState::default());
        assert_eq!(seen, hid.owner_generation);
        assert_eq!(hid.frame_input(t0, &mut seen), hid.state);
        assert_eq!(hid.frame_input(t0 + STALE_HID_TIMEOUT, &mut seen), hid.state);
        let stale = t0 + STALE_HID_TIMEOUT + Duration::from_millis(1);
        assert_eq!(hid.frame_input(stale, &mut seen), TouchpadState::default());
        assert_eq!(seen, hid.owner_generation);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn reader_retry_doubles_from_min_to_max_and_resets() {
        let t0 = Instant::now();
        let mut retry = ReaderRetry::default();
        assert!(retry.due(t0));
        assert_eq!(retry.retry_after(), None);

        for secs in [2, 4, 8, 16, 32, 60, 60] {
            let _ = retry.record_failure("CreateFileW failed", t0);
            let delay = Duration::from_secs(secs);
            assert_eq!(retry.retry_after(), Some(t0 + delay), "{secs} s");
            assert!(!retry.due(t0 + delay - Duration::from_millis(1)), "{secs} s");
            assert!(retry.due(t0 + delay), "{secs} s");
        }

        retry = ReaderRetry::default();
        assert!(retry.due(t0));
        let _ = retry.record_failure("CreateFileW failed", t0);
        assert!(retry.due(t0 + READER_RETRY_MIN));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn reader_retry_reports_only_changed_error_text() {
        let t0 = Instant::now();
        let mut retry = ReaderRetry::default();
        assert!(retry.record_failure("CreateFileW failed", t0));
        assert!(!retry.record_failure("CreateFileW failed", t0));
        assert!(retry.record_failure("ReadFile failed", t0));
        assert!(!retry.record_failure("ReadFile failed", t0));
        assert!(retry.record_failure("CreateFileW failed", t0));

        // A reader that delivered a report starts over, so the next failure is logged again.
        retry = ReaderRetry::default();
        assert!(retry.record_failure("CreateFileW failed", t0));
    }
}
