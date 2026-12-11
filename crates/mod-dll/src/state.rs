use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use er_sc_core::{
    BackPaddles, CastIntent, CastStateMachine, CatalystCapabilities, HapticEvent, PadActionTarget,
    PadCategory, PadRuntimeState, PadSide, PadWheel, ParsedReport, PerPad, SprintState,
    StateConfig, TouchpadState, WeaponStance, encode_triton_haptic_command,
    haptic_strength_to_gain_db, is_triton_pid,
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

/// Maximum ordered HID state reports buffered between two game frames (~256 ms at 250 Hz).
/// Exceeding this drops the stale backlog and forces a disconnect reset before the latest sample
/// so gesture history never carries across an extreme stall.
pub const MAX_PENDING_HID_SAMPLES: usize = 64;

/// First retry delay for a HID device path whose reader failed; doubles per consecutive failure.
pub const READER_RETRY_MIN: Duration = Duration::from_secs(2);
/// Upper bound of the reader retry delay.
pub const READER_RETRY_MAX: Duration = Duration::from_secs(60);

/// Oldest a queued hover tick may be when the haptic writer reaches it; older ones are dropped.
pub const STALE_HOVER_TICK_MAX_AGE: Duration = Duration::from_millis(40);
/// Gap between the two commands of a double-pulse cue.
pub const HAPTIC_DOUBLE_PULSE_GAP: Duration = Duration::from_millis(45);
/// How long the haptic writer keeps the write handle closed after a failed write.
pub const HAPTIC_WRITE_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// Haptic strengths up to this are treated as off: no cue is queued.
const MIN_HAPTIC_STRENGTH: f32 = 0.001;

const HAPTICS_IDLE: &str = "Idle (waiting for controller)";

/// What a name table reads as before the FMG loader has published it.
static NO_NAMES: BTreeMap<i32, String> = BTreeMap::new();

/// How a controller HID interface was discovered and is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidBackend {
    /// SetupAPI + HidD device interface. Output reports are padded to the interface's
    /// output report length.
    Win32Hid,
    /// `Z:\dev\hidrawN` under Wine / Proton, found through `Z:\sys\class\hidraw`.
    WineHidraw,
}

impl HidBackend {
    pub fn label(self) -> &'static str {
        match self {
            HidBackend::Win32Hid => "Win32-HID",
            HidBackend::WineHidraw => "Wine-hidraw",
        }
    }
}

/// One controller HID interface with a reader thread. The interface that owns the live pad
/// state (`LiveHidState::active_target`) is also the one targeted by haptic output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHapticTarget {
    pub path: String,
    pub product_id: u16,
    pub output_report_len: usize,
    pub backend: HidBackend,
}

/// Non-blocking haptic pulse request sent from the game or UI thread to the HID writer thread.
#[derive(Debug, Clone, Copy)]
pub struct HapticRequest {
    pub side: PadSide,
    pub event: HapticEvent,
    pub strength: f32,
    pub created_at: Instant,
    /// `LiveHidState::owner_generation` of the pad sample that produced the cue, which is
    /// dropped once another owner has the pad state. `None` (the settings panel's test
    /// buttons) plays on whichever controller owns it.
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub enum HapticMessage {
    /// The pad state's owner or the haptics setting changed: reconcile the write handle.
    Reconcile,
    /// Emit a discrete haptic cue on the active controller.
    Trigger(HapticRequest),
}

/// HID reader and haptic writer status for the settings panel: kept current in
/// [`LiveHidState`] and copied into each [`HudSnapshot`]. The texts are shared or static, so a
/// copy allocates nothing.
#[derive(Debug, Clone, Default)]
pub struct HidDiag {
    /// The backend(s) the last device scan found controllers on.
    pub backend: Arc<str>,
    /// Controller interfaces with a running reader thread.
    pub open_devices: usize,
    /// Reports received from all readers.
    pub reports_rx: u64,
    pub last_report_id: Option<u8>,
    /// Why the last reader stopped; cleared when a reader attaches.
    pub last_error: Option<Arc<str>>,
    /// A haptic write to the pad state's current owner succeeded.
    pub haptics_ok: bool,
    pub haptics_status: &'static str,
}

/// The virtual digital input index each button the mod presses currently resolves to in the
/// game's key bindings (`None`: no usable binding). Only resolved while the settings panel is
/// open, and until the first resolution has been logged.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputIndices {
    pub attack: Option<i32>,
    pub strong_attack: Option<i32>,
    pub guard: Option<i32>,
    pub skill: Option<i32>,
    pub use_item: Option<i32>,
    pub backstep: Option<i32>,
}

/// `FD4BaseKeyAssign::mouse_button_states_map` gives a virtual input bound to a mouse button
/// the code `MOUSE_BUTTON_CODE_BASE + n`, where `n` in `1..=MOUSE_BUTTON_STATE_COUNT` indexes
/// the pad device's mouse button states.
pub const MOUSE_BUTTON_CODE_BASE: i32 = 1000;
pub const MOUSE_BUTTON_STATE_COUNT: i32 = 80;

/// The mouse button state a `mouse_button_states_map` code stands for, if it is one the game
/// reads (`CSPad::index_digital_input` applies the same bounds).
pub fn mouse_button_index(code: i32) -> Option<usize> {
    let index = code.checked_sub(MOUSE_BUTTON_CODE_BASE)?;
    (1..=MOUSE_BUTTON_STATE_COUNT)
        .contains(&index)
        .then_some(index as usize)
}

/// Diagnostics snapshot for the Page Up in-game settings panel.
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsInfo {
    pub allow_polling: bool,
    pub stance: WeaponStance,
    pub right_weapon_id: i32,
    pub left_weapon_id: i32,
    pub right_catalyst: CatalystCapabilities,
    pub left_catalyst: CatalystCapabilities,
    pub vidx: InputIndices,
    pub back_paddles: BackPaddles,
    pub raw_buttons: u32,
    pub sprint_state: SprintState,
    pub goods_names_loaded: usize,
    pub weapon_names_loaded: usize,
    pub hardswap_ready: bool,
    pub hardswap_status: String,
    pub last_action_summary: String,
    pub hid: HidDiag,
}

/// One trackpad's part of [`HudSnapshot`].
#[derive(Debug, Clone, Default)]
pub struct PadHud {
    /// The state machine's view of the pad as of this game tick. With no player loaded, only
    /// `sample` is populated.
    pub state: PadRuntimeState,
    /// True while this pad owns the state machine's latched full-charge cast.
    pub charge_locked: bool,
    /// Highest pressure seen on the pad since the last "Reset Peak".
    pub peak_pressure: f32,
    /// When the pad was last touched in game; times the tap-to-show fade-out.
    pub last_touch: Option<Instant>,
}

/// Read-only snapshot published each game tick for the DX12 ImGui overlay thread.
/// Keeping this completely decoupled from FromSoftware pointers prevents any
/// cross-thread memory races between `GameFlowStep` and DX12 `Present`.
///
/// Not `Clone`: a copy is every list and name again, about 40 allocations for a full loadout.
/// The overlay shares the published snapshot instead ([`SharedState::hud`]).
#[derive(Debug, Default)]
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
    /// First equippable weapons in Order of Acquisition (`sort_id` ascending, up to 10) for
    /// Hardswaps.
    pub hardswap_weapons: Vec<HardswapWeaponInfo>,

    pub pads: PerPad<PadHud>,
    /// The wheels this tick's pad states were resolved against (`plan_wheels`); `None` for a
    /// Disabled pad. The overlay draws these instead of planning its own.
    pub wheels: PerPad<Option<PadWheel>>,
    /// The pad settings `wheels` were planned with and `pads` were resolved with. The overlay
    /// draws the wheels with these, which a settings edit leads by one game tick.
    pub wheel_config: StateConfig,
    /// True while `R2` casts Slot 2 (the setting is on and the active catalyst can cast it),
    /// which keeps Slot 2 off `wheels`.
    pub slot2_reserved: bool,

    /// The `(source_pad, target)` being cast, used, or pulsed after a completed Hardswap on
    /// this tick, if any.
    pub active: Option<(PadSide, PadActionTarget)>,
    /// Current vanilla menu-swap lockout reason (mid-dodge, ladder, mid-throw, etc.), if any.
    pub hardswap_lockout: Option<&'static str>,
    /// True while an `active` spell cast is latched into a Stage 2 full-charge hold.
    pub active_cast_charge_locked: bool,
    /// Normalized `0.0..=1.0` elapsed progress of the latched Stage 2 full-charge hold.
    pub active_cast_charge_progress: f32,

    pub diag: DiagnosticsInfo,
}

/// What a game tick puts in its [`HudSnapshot`] whether or not a player is loaded.
#[derive(Debug)]
pub struct TickHud {
    /// The latest pad state the tick was stepped with (`LiveHidState::drain_frame_inputs`).
    pub input: TouchpadState,
    pub hid: HidDiag,
    pub wheels: PerPad<Option<PadWheel>>,
    pub wheel_config: StateConfig,
    pub peak_pressure: PerPad<f32>,
    pub goods_names_loaded: usize,
    pub weapon_names_loaded: usize,
    pub hardswap_ready: bool,
    pub hardswap_status: String,
}

/// What a game tick puts in its [`HudSnapshot`] only while a player is loaded. Fields without a
/// comment are the snapshot's (or its `diag`'s) of the same name.
#[derive(Debug, Default)]
pub struct PlayerHud {
    pub current_fp: u32,
    pub max_fp: u32,
    pub unlocked_magic_slots: u32,
    pub active_raw_slot: i32,
    pub active_quick_raw_slot: i32,
    pub attuned_spells: Vec<AttunedSpellInfo>,
    pub equipped_consumables: Vec<EquippedConsumableInfo>,
    pub hardswap_weapons: Vec<HardswapWeaponInfo>,
    /// The state machine's pad states after the tick's step.
    pub pad_states: PerPad<PadRuntimeState>,
    /// `CastStateMachine::charge_locked_pad`.
    pub charge_locked_pad: Option<PadSide>,
    pub last_touch: PerPad<Option<Instant>>,
    pub slot2_reserved: bool,
    pub active: Option<(PadSide, PadActionTarget)>,
    pub hardswap_lockout: Option<&'static str>,
    pub active_cast_charge_locked: bool,
    /// `CastStateMachine::active_charge_progress`; shown only while `active_cast_charge_locked`.
    pub charge_progress: f32,
    pub allow_polling: bool,
    pub stance: WeaponStance,
    pub right_weapon_id: i32,
    pub left_weapon_id: i32,
    pub right_catalyst: CatalystCapabilities,
    pub left_catalyst: CatalystCapabilities,
    pub vidx: InputIndices,
    pub sprint_state: SprintState,
    pub last_action_summary: String,
}

impl HudSnapshot {
    /// Assembles the snapshot of one game tick. With no player loaded (`player` is `None`) the
    /// loadout lists are empty, the player values are at their defaults and each pad shows only
    /// its raw sample and peak pressure.
    pub fn assemble(tick: TickHud, player: Option<PlayerHud>) -> Self {
        let in_game = player.is_some();
        let p = player.unwrap_or_default();
        let pads = PerPad::from_fn(|side| {
            let mut state = p.pad_states[side];
            if !in_game {
                state.sample = tick.input.pads[side];
            }
            PadHud {
                state,
                charge_locked: p.charge_locked_pad == Some(side),
                peak_pressure: tick.peak_pressure[side],
                last_touch: p.last_touch[side],
            }
        });
        Self {
            in_game,
            hid_attached: tick.hid.open_devices > 0,
            controller_connected: tick.input.connected,
            current_fp: p.current_fp,
            max_fp: p.max_fp,
            unlocked_magic_slots: p.unlocked_magic_slots,
            active_raw_slot: p.active_raw_slot,
            attuned_spells: p.attuned_spells,
            active_quick_raw_slot: p.active_quick_raw_slot,
            equipped_consumables: p.equipped_consumables,
            hardswap_weapons: p.hardswap_weapons,
            pads,
            wheels: tick.wheels,
            wheel_config: tick.wheel_config,
            slot2_reserved: p.slot2_reserved,
            active: p.active,
            hardswap_lockout: p.hardswap_lockout,
            active_cast_charge_locked: p.active_cast_charge_locked,
            active_cast_charge_progress: if p.active_cast_charge_locked {
                p.charge_progress
            } else {
                0.0
            },
            diag: DiagnosticsInfo {
                allow_polling: p.allow_polling,
                stance: p.stance,
                right_weapon_id: p.right_weapon_id,
                left_weapon_id: p.left_weapon_id,
                right_catalyst: p.right_catalyst,
                left_catalyst: p.left_catalyst,
                vidx: p.vidx,
                back_paddles: tick.input.back_paddles,
                raw_buttons: tick.input.raw_buttons,
                sprint_state: p.sprint_state,
                goods_names_loaded: tick.goods_names_loaded,
                weapon_names_loaded: tick.weapon_names_loaded,
                hardswap_ready: tick.hardswap_ready,
                hardswap_status: tick.hardswap_status,
                last_action_summary: p.last_action_summary,
                hid: tick.hid,
            },
        }
    }

    /// The compacted slot index `side`'s wheel of `category` is acting on (casting, using or
    /// swapping), if any.
    pub fn acting_slot(&self, side: PadSide, category: PadCategory) -> Option<usize> {
        self.active
            .filter(|&(pad, target)| pad == side && target.category() == category)
            .map(|(_, target)| target.index())
    }
}

/// A test action queued from the settings panel's Diagnostics lists for the game task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualTest {
    /// Cast the attuned spell at this compacted index.
    Cast(usize),
    /// Use the Quick Item at this compacted index.
    UseItem(usize),
    /// Equip the weapon instance with this `GaitemHandle` in the given hand.
    Hardswap {
        gaitem_handle: u32,
        is_right_hand: bool,
    },
}

/// Fewest frames a Diagnostics test press is held, whatever `min_cast_pulse_frames` is.
pub const MIN_MANUAL_PULSE_FRAMES: u8 = 4;

/// A Diagnostics test cast or item use, replayed by the game task as a press held for a few
/// frames. It does not go through the state machine, whose actions are off while the settings
/// panel (where the test buttons are) is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManualPulse {
    target: PadActionTarget,
    frames_left: u8,
    first: bool,
}

impl ManualPulse {
    pub fn new(target: PadActionTarget, min_cast_pulse_frames: u8) -> Self {
        Self {
            target,
            frames_left: min_cast_pulse_frames.max(MIN_MANUAL_PULSE_FRAMES),
            first: true,
        }
    }

    /// This frame's press of `pulse` while it has frames left: attributed to the Right pad, and
    /// a new press on its first frame. A call with no frames left, or while the game is not
    /// polling the pad, clears `pulse` and returns `None`.
    pub fn next_frame(pulse: &mut Option<Self>, allow_polling: bool) -> Option<CastIntent> {
        let Some(running) = pulse
            .as_mut()
            .filter(|p| p.frames_left > 0 && allow_polling)
        else {
            *pulse = None;
            return None;
        };
        running.frames_left -= 1;
        Some(CastIntent {
            source_pad: PadSide::Right,
            target: running.target,
            is_new_press: std::mem::take(&mut running.first),
            is_charge_locked: false,
            charge_lock_engaged: false,
        })
    }
}

/// Drops the frame's action because it cannot run (no usable catalyst, an empty item, a refused
/// hardswap). An action of the state machine cancels its cast; a manual test pulse ends. Returns
/// whether it was the state machine's, which is when the "blocked" haptic cue plays.
pub fn reject_action(
    from_state_machine: bool,
    sm: &mut CastStateMachine,
    manual_pulse: &mut Option<ManualPulse>,
) -> bool {
    if from_state_machine {
        sm.cancel_active_cast();
    } else {
        *manual_pulse = None;
    }
    from_state_machine
}

/// Live in-process HID reader state updated by the background HID reader threads.
#[derive(Debug, Clone)]
pub struct LiveHidState {
    pub diag: HidDiag,
    pub state: TouchpadState,
    pub last_report_at: Option<Instant>,
    pub active_target: Option<ActiveHapticTarget>,
    /// Changes every time ownership is claimed or released, so a reader of `state` can tell
    /// one owner's samples from the next owner's (`drain_frame_inputs`).
    pub owner_generation: u64,
    /// Ordered HID state reports delivered by the active owner since the previous game frame.
    pending_samples: VecDeque<TouchpadState>,
    /// True when `pending_samples` overflowed `MAX_PENDING_HID_SAMPLES` since the previous drain.
    queue_overflowed: bool,
}

impl Default for LiveHidState {
    fn default() -> Self {
        Self {
            diag: HidDiag {
                backend: "Scanning...".into(),
                haptics_status: HAPTICS_IDLE,
                ..HidDiag::default()
            },
            state: TouchpadState::default(),
            last_report_at: None,
            active_target: None,
            owner_generation: 0,
            pending_samples: VecDeque::new(),
            queue_overflowed: false,
        }
    }
}

/// Whether a `LiveHidState` transition changed the owner the haptic writer must follow; the
/// caller passes it on with `SharedState::send_hid_effect` once it has dropped the `hid` lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum HidEffect {
    None,
    /// A new device owns the pad state.
    Probe,
    /// Ownership was released.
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
            ParsedReport::State(state) => {
                let claims = !is_owner
                    && self.active_target.as_ref().is_none_or(|owner| {
                        (is_triton_pid(src.product_id) && !is_triton_pid(owner.product_id))
                            || self
                                .last_report_at
                                .is_none_or(|at| now.duration_since(at) >= OWNER_SILENCE_TAKEOVER)
                    });
                if !is_owner && !claims {
                    return HidEffect::None;
                }
                self.state = state;
                self.last_report_at = Some(now);
                if claims {
                    self.active_target = Some(src.clone());
                    self.owner_generation += 1;
                    self.pending_samples.clear();
                    self.queue_overflowed = false;
                    self.pending_samples.push_back(state);
                    HidEffect::Probe
                } else {
                    if self.pending_samples.len() >= MAX_PENDING_HID_SAMPLES {
                        self.pending_samples.clear();
                        self.queue_overflowed = true;
                    }
                    self.pending_samples.push_back(state);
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
        self.diag.open_devices = remaining;
        if self.owns(path) {
            self.release_owner()
        } else {
            HidEffect::None
        }
    }

    /// Drains the ordered HID samples the game task should step with at `now` into `out`,
    /// returning the latest sample for HUD/diagnostics. `seen_generation` is the
    /// `owner_generation` the game task saw on its previous frame and is updated in place.
    ///
    /// The state reads as disconnected once no report has arrived for `STALE_HID_TIMEOUT`, and
    /// on the first frame after ownership was claimed or released: that frame clears queued
    /// samples and takes every controller through its disconnect reset, so no gesture or toggle
    /// carries over from one owner's samples to the next (or to the same device after a reclaim),
    /// and the new owner's samples start from a fresh first frame. If the queue overflowed
    /// `MAX_PENDING_HID_SAMPLES`, a disconnected reset sample is prepended before the latest
    /// sample so gesture history never bridges the lost interval.
    pub fn drain_frame_inputs(
        &mut self,
        now: Instant,
        seen_generation: &mut u64,
        out: &mut Vec<TouchpadState>,
    ) -> TouchpadState {
        out.clear();
        let handoff =
            std::mem::replace(seen_generation, self.owner_generation) != self.owner_generation;
        let fresh = self
            .last_report_at
            .is_some_and(|at| now.duration_since(at) <= STALE_HID_TIMEOUT);
        if !fresh || handoff {
            self.pending_samples.clear();
            self.queue_overflowed = false;
            out.push(TouchpadState::default());
            return TouchpadState::default();
        }
        if self.queue_overflowed {
            self.queue_overflowed = false;
            out.push(TouchpadState::default());
        }
        if self.pending_samples.is_empty() {
            out.push(self.state);
        } else {
            out.extend(self.pending_samples.drain(..));
        }
        self.state
    }

    fn owns(&self, path: &str) -> bool {
        self.active_target.as_ref().is_some_and(|t| t.path == path)
    }

    /// Returns to the disconnected state: no owner, nothing touched or held.
    fn release_owner(&mut self) -> HidEffect {
        self.active_target = None;
        self.owner_generation += 1;
        self.state = TouchpadState::default();
        self.pending_samples.clear();
        self.queue_overflowed = false;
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

/// The haptic writer thread's write handle and the failures that keep it closed. All of it
/// belongs to one `LiveHidState::owner_generation` and is dropped when that changes, so no
/// handle, failure or queued cue outlives the owner it was for. Generic over the handle so the
/// logic is tested without a device.
#[derive(Debug)]
pub struct HapticWriter<H> {
    /// The owner generation everything below belongs to.
    generation: u64,
    handle: Option<H>,
    /// Opening a write handle failed; not retried until the owner or the setting changes.
    open_denied: bool,
    /// A write failed; the handle is not reopened before this time.
    retry_after: Option<Instant>,
    /// A write through `handle` succeeded.
    verified: bool,
    status: &'static str,
}

impl<H> Default for HapticWriter<H> {
    fn default() -> Self {
        Self {
            generation: 0,
            handle: None,
            open_denied: false,
            retry_after: None,
            verified: false,
            status: HAPTICS_IDLE,
        }
    }
}

impl<H> HapticWriter<H> {
    /// Closes the handle and shows `status`. `forget_failures` also clears a failed open and a
    /// write backoff, so the next `ensure` opens again.
    fn reset(&mut self, status: &'static str, forget_failures: bool) {
        self.handle = None;
        self.verified = false;
        self.status = status;
        if forget_failures {
            self.open_denied = false;
            self.retry_after = None;
        }
    }

    /// Brings the handle in line with the haptics setting and the pad state's current owner,
    /// `target` at `generation`. Called on every wake, so a control message the queue dropped
    /// or delivered out of order leaves nothing stale. Opens the owner with `open` when it is a
    /// Triton without a handle, unless that already failed for this owner or a write backoff
    /// is running.
    pub fn ensure(
        &mut self,
        enabled: bool,
        generation: u64,
        target: Option<&ActiveHapticTarget>,
        now: Instant,
        open: impl FnOnce(&ActiveHapticTarget) -> Option<H>,
    ) {
        if generation != self.generation {
            self.generation = generation;
            self.reset(HAPTICS_IDLE, true);
        }
        let Some(target) = target else {
            return self.reset(HAPTICS_IDLE, true);
        };
        if !enabled {
            return self.reset("Disabled (read-only)", true);
        }
        if !is_triton_pid(target.product_id) {
            return self.reset("Read-Only (non-Triton controller)", false);
        }
        if target.backend == HidBackend::Win32Hid && target.output_report_len == 0 {
            return self.reset("Read-Only (no output report)", false);
        }
        if self.handle.is_some() || self.open_denied || self.retry_after.is_some_and(|at| now < at)
        {
            return;
        }
        match open(target) {
            Some(handle) => {
                self.handle = Some(handle);
                self.retry_after = None;
                self.status = "Read-Write (untested)";
            }
            None => {
                self.open_denied = true;
                self.status = "Read-Only (write unavailable)";
            }
        }
    }

    /// Plays `req` through the handle `ensure` left open, one `write` per Triton command,
    /// unless the cue is from an older owner or is a hover tick older than
    /// `STALE_HOVER_TICK_MAX_AGE`. A failed write closes the handle for
    /// `HAPTIC_WRITE_RETRY_BACKOFF` from when it returned, and is returned for logging. `now`
    /// is read at each of those points, since opening the handle and a failing write can
    /// each block.
    pub fn emit(
        &mut self,
        req: &HapticRequest,
        now: impl Fn() -> Instant,
        mut write: impl FnMut(&H, &[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(handle) = &self.handle else {
            return Ok(());
        };
        if req.generation.is_some_and(|g| g != self.generation)
            || (req.event == HapticEvent::HoverTick
                && now().saturating_duration_since(req.created_at) > STALE_HOVER_TICK_MAX_AGE)
        {
            return Ok(());
        }
        let result = req.event.triton_commands().iter().enumerate().try_for_each(
            |(i, &(command, offset_db))| {
                if i > 0 {
                    std::thread::sleep(HAPTIC_DOUBLE_PULSE_GAP);
                }
                let gain_db = haptic_strength_to_gain_db(req.strength, offset_db);
                write(
                    handle,
                    &encode_triton_haptic_command(req.side, command, gain_db),
                )
            },
        );
        match result {
            Ok(()) if !self.verified => {
                self.verified = true;
                self.status = "Read-Write (Haptics OK)";
            }
            Ok(()) => {}
            Err(_) => {
                self.reset("Read-Only (write failed)", false);
                self.retry_after = Some(now() + HAPTIC_WRITE_RETRY_BACKOFF);
            }
        }
        result
    }

    /// Whether a write through the current handle succeeded, and the status text shown in
    /// diagnostics.
    pub fn status(&self) -> (bool, &'static str) {
        (self.verified, self.status)
    }
}

/// Shared state coordinated across the HID threads, game tick thread, and ImGui render thread.
pub struct SharedState {
    pub config_path: PathBuf,
    pub config: Mutex<ModConfig>,
    pub hid: Mutex<LiveHidState>,
    /// The latest game tick's snapshot. Private, so the lock is only ever held to swap or copy
    /// the pointer ([`SharedState::publish_hud`], [`SharedState::hud`]).
    hud: Mutex<Arc<HudSnapshot>>,
    /// Native localized `GoodsName` FMG entries, set once by the startup loader thread. Read
    /// them through [`SharedState::goods_names`].
    pub goods_names: OnceLock<BTreeMap<i32, String>>,
    /// Native localized `WeaponName` FMG entries, set once by the startup loader thread. Read
    /// them through [`SharedState::weapon_names`].
    pub weapon_names: OnceLock<BTreeMap<i32, String>>,
    /// True while the user has the interactive Page Up settings window open.
    pub settings_open: AtomicBool,
    /// The test action last clicked in the Page Up diagnostics panel, until the game task takes
    /// it.
    pub manual_test: Mutex<Option<ManualTest>>,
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

/// Locks `mutex`, taking the data of a poisoned lock as it is. A lock is poisoned only when a
/// thread panics while holding it, and the release build aborts on panic, so the shipped mod never
/// sees one; debug builds keep running on the last written data instead of panicking.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SharedState {
    pub fn new(config_path: PathBuf, config: ModConfig) -> Arc<Self> {
        let (haptic_tx, haptic_rx) = mpsc::sync_channel(16);
        Arc::new(Self {
            config_path,
            config: Mutex::new(config),
            hid: Mutex::new(LiveHidState::default()),
            hud: Mutex::default(),
            goods_names: OnceLock::new(),
            weapon_names: OnceLock::new(),
            settings_open: AtomicBool::new(false),
            manual_test: Mutex::new(None),
            reset_peak_pressure: AtomicBool::new(false),
            sprint_dash_active: AtomicBool::new(false),
            sprint_suppress_sp_move: AtomicBool::new(false),
            haptic_tx,
            haptic_rx: Mutex::new(Some(haptic_rx)),
        })
    }

    /// The native `GoodsName` table (items and spells); empty until the loader has published it.
    pub fn goods_names(&self) -> &BTreeMap<i32, String> {
        self.goods_names.get().unwrap_or(&NO_NAMES)
    }

    /// The native `WeaponName` table; empty until the loader has published it.
    pub fn weapon_names(&self) -> &BTreeMap<i32, String> {
        self.weapon_names.get().unwrap_or(&NO_NAMES)
    }

    /// Publishes the game tick's HUD snapshot. Only the pointer is swapped under the `hud` lock:
    /// the snapshot is built before it, and the one it replaces is released after it (and freed
    /// by whichever thread drops the last reference).
    pub fn publish_hud(&self, snapshot: HudSnapshot) {
        let mut snapshot = Arc::new(snapshot);
        std::mem::swap(&mut *lock(&self.hud), &mut snapshot);
    }

    /// The latest published HUD snapshot, shared instead of copied: the `hud` lock is held for
    /// one reference count increment.
    pub fn hud(&self) -> Arc<HudSnapshot> {
        Arc::clone(&lock(&self.hud))
    }

    /// Takes the receiving end of the non-blocking haptic queue (called once by the HID module).
    pub fn take_haptic_receiver(&self) -> Option<Receiver<HapticMessage>> {
        lock(&self.haptic_rx).take()
    }

    /// Queues a non-blocking Triton haptic cue for the background HID writer thread.
    /// `generation` is `HapticRequest::generation`.
    pub fn send_haptic(
        &self,
        side: PadSide,
        event: HapticEvent,
        strength: f32,
        generation: Option<u64>,
    ) {
        if !strength.is_finite() || strength <= MIN_HAPTIC_STRENGTH {
            return;
        }
        let _ = self
            .haptic_tx
            .try_send(HapticMessage::Trigger(HapticRequest {
                side,
                event,
                strength: strength.clamp(0.0, 1.0),
                created_at: Instant::now(),
                generation,
            }));
    }

    /// Wakes the haptic writer thread to follow a change of the haptics setting or of the pad
    /// state's owner. If the queue is full the message is dropped, and the cues ahead of it
    /// reconcile instead.
    pub fn reconcile_haptics(&self) {
        let _ = self.haptic_tx.try_send(HapticMessage::Reconcile);
    }

    /// Forwards the outcome of a `LiveHidState` transition to the haptic writer thread. Call it
    /// after dropping the `hid` lock.
    pub fn send_hid_effect(&self, effect: HidEffect) {
        if effect != HidEffect::None {
            self.reconcile_haptics();
        }
    }
}

#[cfg(test)]
mod tests {
    use er_sc_core::{
        PID_STEAM_DECK, PID_TRITON_PUCK, PID_TRITON_WIRED, PadSample, StepInput, TriggerMode,
        WheelCounts, plan_wheels,
    };

    use super::*;

    fn device(path: &str, product_id: u16) -> ActiveHapticTarget {
        ActiveHapticTarget {
            path: path.to_string(),
            product_id,
            output_report_len: 64,
            backend: HidBackend::WineHidraw,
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
        ParsedReport::State(TouchpadState {
            connected: true,
            pads: PerPad {
                left: pad,
                right: pad,
            },
            back_paddles: BackPaddles {
                l4: true,
                l5: true,
                r4: true,
                r5: true,
            },
            raw_buttons,
        })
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

        assert_eq!(
            hid.apply_report(&triton, ParsedReport::Ignored, t0),
            HidEffect::None
        );
        assert_eq!(
            hid.apply_report(&triton, ParsedReport::Wireless { connected: true }, t0),
            HidEffect::None
        );
        assert_eq!(hid.active_target, None);
        assert_eq!(hid.state, TouchpadState::default());

        assert_eq!(hid.apply_report(&triton, held(1), t0), HidEffect::Probe);
        assert_eq!(hid.active_target.as_ref(), Some(&triton));
        assert!(hid.state.connected && hid.state.pads.left.clicked && hid.state.back_paddles.r5);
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
        let untouched = ParsedReport::State(TouchpadState {
            connected: true,
            ..TouchpadState::default()
        });
        let mut hid = LiveHidState::default();
        let _ = hid.apply_report(&a, held(7), t0);

        // Both stream for well over the takeover bound; `b` never gets a turn because `a`
        // is never silent.
        for ms in (4..3000).step_by(4) {
            let now = t0 + Duration::from_millis(ms);
            assert_eq!(hid.apply_report(&b, untouched, now), HidEffect::None);
            assert!(
                hid.state.pads.left.touched,
                "non-owner report leaked at {ms} ms"
            );
            assert_eq!(hid.apply_report(&a, held(7), now), HidEffect::None);
        }
        assert_eq!(owner_path(&hid), Some("a"));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn triton_preempts_legacy_owner_but_not_the_reverse() {
        let t0 = Instant::now();
        let (deck, triton) = (
            device("deck", PID_STEAM_DECK),
            device("triton", PID_TRITON_WIRED),
        );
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
        assert_eq!(hid.diag.open_devices, 4);
        assert_eq!(owner_path(&hid), Some("a"));
        assert!(hid.state.connected);

        assert_eq!(hid.reader_exited("a", 3), HidEffect::Disconnect);
        assert_eq!(hid.diag.open_devices, 3);
        assert_eq!(hid.active_target, None);
        // Everything is cleared, paddles included.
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
        let (deck, triton) = (
            device("deck", PID_STEAM_DECK),
            device("triton", PID_TRITON_WIRED),
        );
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
        ParsedReport::State(TouchpadState {
            connected: true,
            pads: PerPad {
                left: PadSample::default(),
                right,
            },
            ..TouchpadState::default()
        })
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
        // 4 spells with Slot 2 reserved for R2, no Quick Items or Hardswap weapons.
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..WheelCounts::default()
            },
            true,
        );
        let mut fired_cases = Vec::new();
        for (case, handoff) in cases {
            let mut hid = LiveHidState::default();
            let mut sm = CastStateMachine::new();
            // What the game task does each frame (`game.rs::step_game_frame`).
            let mut seen_generation = 0;
            let mut samples = Vec::new();
            let mut frame = |hid: &mut LiveHidState, now| {
                let _ = hid.drain_frame_inputs(now, &mut seen_generation, &mut samples);
                // Actions enabled, 60 fps.
                let frame = StepInput {
                    samples: &samples,
                    cfg: &cfg,
                    wheels: &wheels,
                    actions_enabled: true,
                    dt_ms: 1000.0 / 60.0,
                };
                sm.step(frame, |_| true)
            };
            let _ = hid.apply_report(&deck, hovering, t0);
            for _ in 0..2 {
                assert_eq!(frame(&mut hid, t0), None, "{case}");
            }

            handoff(&mut hid, lifted, t1);
            for _ in 0..3 {
                if frame(&mut hid, t1).is_some() {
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
    fn acting_slot_needs_the_active_target_on_that_pad_and_of_that_category() {
        let mut hud = HudSnapshot::default();
        assert_eq!(hud.acting_slot(PadSide::Right, PadCategory::Spells), None);

        hud.active = Some((PadSide::Right, PadActionTarget::Spell(3)));
        assert_eq!(
            hud.acting_slot(PadSide::Right, PadCategory::Spells),
            Some(3)
        );
        assert_eq!(hud.acting_slot(PadSide::Left, PadCategory::Spells), None);
        // A Diagnostics test cast reports the Right pad whatever that pad's role is.
        assert_eq!(
            hud.acting_slot(PadSide::Right, PadCategory::Consumables),
            None
        );

        let weapon = PadActionTarget::Hardswap {
            weapon_index: 2,
            is_right_hand: false,
        };
        hud.active = Some((PadSide::Left, weapon));
        assert_eq!(
            hud.acting_slot(PadSide::Left, PadCategory::Hardswaps),
            Some(2)
        );
        assert_eq!(hud.acting_slot(PadSide::Left, PadCategory::Spells), None);
    }

    /// A tick with a connected controller whose right pad is touched over a wheel zone.
    fn hud_tick() -> TickHud {
        let cfg = StateConfig::default();
        let touching = PadSample {
            touched: true,
            y: -0.8,
            pressure: 0.3,
            ..PadSample::default()
        };
        TickHud {
            input: TouchpadState {
                connected: true,
                pads: PerPad {
                    left: PadSample::default(),
                    right: touching,
                },
                back_paddles: BackPaddles {
                    r4: true,
                    ..BackPaddles::default()
                },
                raw_buttons: 0x40,
            },
            hid: HidDiag {
                backend: "Wine-hidraw".into(),
                open_devices: 2,
                ..HidDiag::default()
            },
            wheels: plan_wheels(
                &cfg,
                WheelCounts {
                    spells: 4,
                    ..WheelCounts::default()
                },
                false,
            ),
            wheel_config: cfg,
            peak_pressure: PerPad {
                left: 0.0,
                right: 0.7,
            },
            goods_names_loaded: 11,
            weapon_names_loaded: 22,
            hardswap_ready: true,
            hardswap_status: "Ready".to_string(),
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn snapshot_without_a_player_keeps_the_tick_data_and_only_the_raw_pad_samples() {
        let tick = hud_tick();
        let (input, wheels) = (tick.input, tick.wheels.clone());
        let snap = HudSnapshot::assemble(tick, None);

        assert!(!snap.in_game);
        assert!(snap.hid_attached && snap.controller_connected);
        assert!(snap.attuned_spells.is_empty());
        assert!(snap.equipped_consumables.is_empty() && snap.hardswap_weapons.is_empty());
        assert_eq!(snap.active, None);
        assert_eq!(snap.wheels, wheels);
        let right = &snap.pads.right;
        assert_eq!(right.state.sample, input.pads.right);
        assert_eq!((right.state.hovered_zone, right.last_touch), (None, None));
        assert_eq!((right.peak_pressure, right.charge_locked), (0.7, false));
        assert_eq!(snap.diag.back_paddles, input.back_paddles);
        assert_eq!(snap.diag.raw_buttons, 0x40);
        assert_eq!(&*snap.diag.hid.backend, "Wine-hidraw");
        assert_eq!(
            (snap.diag.goods_names_loaded, snap.diag.weapon_names_loaded),
            (11, 22)
        );
        assert!(snap.diag.hardswap_ready);
        assert_eq!(snap.diag.hardswap_status, "Ready");
        assert_eq!(snap.diag.last_action_summary, "");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn snapshot_with_a_player_shows_the_state_machine_pads_and_gates_charge_progress() {
        let tick = hud_tick();
        let mut sm = CastStateMachine::new();
        let frame = StepInput {
            samples: std::slice::from_ref(&tick.input),
            cfg: &tick.wheel_config,
            wheels: &tick.wheels,
            actions_enabled: true,
            dt_ms: 1000.0 / 60.0,
        };
        let _ = sm.step(frame, |_| false);
        let touched_at = Instant::now();
        let player = |active_cast_charge_locked| PlayerHud {
            current_fp: 80,
            max_fp: 120,
            unlocked_magic_slots: 9,
            active_raw_slot: 3,
            active_quick_raw_slot: 7,
            right_weapon_id: 33_000_000,
            left_weapon_id: 34_000_000,
            right_catalyst: CatalystCapabilities {
                can_sorcery: true,
                ..Default::default()
            },
            pad_states: sm.pads,
            charge_locked_pad: Some(PadSide::Right),
            last_touch: PerPad {
                left: None,
                right: Some(touched_at),
            },
            active: Some((PadSide::Right, PadActionTarget::Spell(0))),
            active_cast_charge_locked,
            charge_progress: 0.4,
            allow_polling: true,
            last_action_summary: "Glintstone Pebble (slot 1, R1)".to_string(),
            ..PlayerHud::default()
        };

        let snap = HudSnapshot::assemble(hud_tick(), Some(player(true)));
        assert!(snap.in_game);
        assert_eq!(
            (snap.current_fp, snap.max_fp, snap.unlocked_magic_slots),
            (80, 120, 9)
        );
        assert_eq!((snap.active_raw_slot, snap.active_quick_raw_slot), (3, 7));
        let diag = &snap.diag;
        assert_eq!(
            (diag.right_weapon_id, diag.left_weapon_id),
            (33_000_000, 34_000_000)
        );
        assert!(diag.right_catalyst.can_sorcery && !diag.left_catalyst.can_sorcery);
        assert!(snap.pads.right.state.hovered_zone.is_some());
        assert_eq!(snap.pads.right.last_touch, Some(touched_at));
        assert!(snap.pads.right.charge_locked && !snap.pads.left.charge_locked);
        assert_eq!(
            snap.acting_slot(PadSide::Right, PadCategory::Spells),
            Some(0)
        );
        assert_eq!(snap.active_cast_charge_progress, 0.4);
        assert!(snap.diag.allow_polling);
        assert_eq!(
            snap.diag.last_action_summary,
            "Glintstone Pebble (slot 1, R1)"
        );

        // Progress of a charge that is not the active cast's is not shown.
        let snap = HudSnapshot::assemble(hud_tick(), Some(player(false)));
        assert_eq!(snap.active_cast_charge_progress, 0.0);

        // No reader thread open: attached is derived from the HID status.
        let no_reader = TickHud {
            hid: HidDiag::default(),
            ..hud_tick()
        };
        assert!(!HudSnapshot::assemble(no_reader, Some(player(false))).hid_attached);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn published_snapshot_is_shared_with_readers_and_released_once_replaced() {
        let shared = SharedState::new(PathBuf::new(), ModConfig::default());
        assert!(!shared.hud().in_game);

        let player = PlayerHud {
            current_fp: 80,
            ..PlayerHud::default()
        };
        shared.publish_hud(HudSnapshot::assemble(hud_tick(), Some(player)));
        let (held, again) = (shared.hud(), shared.hud());
        assert!(held.in_game);
        assert_eq!(held.current_fp, 80);
        // A reader gets the published snapshot itself, not a copy of its lists and names.
        assert!(Arc::ptr_eq(&held, &again));
        drop(again);

        // The next tick's snapshot replaces it for new readers. One still held is unchanged,
        // and the holder's is the last reference: the publisher kept none.
        shared.publish_hud(HudSnapshot::assemble(hud_tick(), None));
        assert!(!shared.hud().in_game);
        assert!(held.in_game);
        assert_eq!(Arc::strong_count(&held), 1);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lock_keeps_using_a_poisoned_mutex() {
        let counter = Mutex::new(1);
        let poisoned = std::panic::catch_unwind(|| {
            let _guard = counter.lock().unwrap();
            panic!("poison the lock");
        });
        assert!(poisoned.is_err() && counter.is_poisoned());
        *lock(&counter) += 1;
        assert_eq!(*lock(&counter), 2);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn mouse_button_index_accepts_only_codes_of_the_button_states_the_game_reads() {
        for (code, index) in [
            (i32::MIN, None),
            // The map's "unassigned" value.
            (-1, None),
            (0, None),
            (80, None),
            (1000, None),
            (1001, Some(1)),
            (1080, Some(80)),
            (1081, None),
            (i32::MAX, None),
        ] {
            assert_eq!(mouse_button_index(code), index, "code {code}");
        }
    }

    /// Runs `pulse` with the game polling the pad until it ends; one intent per frame.
    fn pulse_frames(mut pulse: Option<ManualPulse>) -> Vec<CastIntent> {
        std::iter::from_fn(|| ManualPulse::next_frame(&mut pulse, true)).collect()
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn manual_pulse_is_one_new_press_held_for_the_configured_frames_but_at_least_the_minimum() {
        let target = PadActionTarget::Consumable(3);
        for (min_cast_pulse_frames, held) in [(0, 4), (4, 4), (9, 9)] {
            let frames = pulse_frames(Some(ManualPulse::new(target, min_cast_pulse_frames)));
            assert_eq!(
                frames.len(),
                held,
                "min_cast_pulse_frames {min_cast_pulse_frames}"
            );
            for (frame, intent) in frames.into_iter().enumerate() {
                let expected = CastIntent {
                    source_pad: PadSide::Right,
                    target,
                    is_new_press: frame == 0,
                    is_charge_locked: false,
                    charge_lock_engaged: false,
                };
                assert_eq!(intent, expected, "frame {frame}");
            }
        }
        assert!(pulse_frames(None).is_empty());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn manual_pulse_ends_for_good_once_the_game_stops_polling_the_pad() {
        let armed = Some(ManualPulse::new(PadActionTarget::Spell(0), 4));

        let mut pulse = armed;
        assert!(ManualPulse::next_frame(&mut pulse, true).is_some());
        assert_eq!(ManualPulse::next_frame(&mut pulse, false), None);
        assert_eq!(pulse, None);
        assert_eq!(ManualPulse::next_frame(&mut pulse, true), None);

        // Queued while the game is not polling: dropped without ever pressing.
        let mut pulse = armed;
        assert_eq!(ManualPulse::next_frame(&mut pulse, false), None);
        assert_eq!(pulse, None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn reject_action_stops_the_source_of_the_action_and_leaves_the_other_running() {
        let cfg = StateConfig::default();
        let wheels = plan_wheels(
            &cfg,
            WheelCounts {
                spells: 4,
                ..WheelCounts::default()
            },
            false,
        );
        let clicking = TouchpadState {
            connected: true,
            pads: PerPad {
                left: PadSample::default(),
                right: PadSample {
                    touched: true,
                    clicked: true,
                    y: -0.8,
                    pressure: 1.0,
                    x: 0.0,
                },
            },
            ..TouchpadState::default()
        };
        let step = |sm: &mut CastStateMachine| {
            let frame = StepInput {
                samples: std::slice::from_ref(&clicking),
                cfg: &cfg,
                wheels: &wheels,
                actions_enabled: true,
                dt_ms: 1000.0 / 60.0,
            };
            sm.step(frame, |_| false)
        };
        // A held click keeps its cast button held frame after frame.
        let mut sm = CastStateMachine::new();
        assert!(step(&mut sm).is_some());
        assert!(step(&mut sm).is_some());
        let armed = Some(ManualPulse::new(PadActionTarget::Spell(1), 4));

        let mut pulse = armed;
        assert!(!reject_action(false, &mut sm, &mut pulse));
        assert_eq!(pulse, None);
        assert!(
            step(&mut sm).is_some(),
            "a rejected test pulse must not cancel the pad's cast"
        );

        let mut pulse = armed;
        assert!(reject_action(true, &mut sm, &mut pulse));
        assert_eq!(
            pulse, armed,
            "a rejected pad cast must not end a queued test pulse"
        );
        assert_eq!(
            step(&mut sm),
            None,
            "the click still held must not cast again"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn owner_generation_changes_on_every_claim_and_release_only() {
        let t0 = Instant::now();
        let (deck, triton) = (
            device("deck", PID_STEAM_DECK),
            device("triton", PID_TRITON_WIRED),
        );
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
    fn drain_frame_inputs_reads_disconnected_once_per_handoff_and_when_stale() {
        let t0 = Instant::now();
        let mut hid = LiveHidState::default();
        let mut seen = 0;
        let mut out = Vec::new();
        assert_eq!(
            hid.drain_frame_inputs(t0, &mut seen, &mut out),
            TouchpadState::default()
        );
        assert_eq!(out, [TouchpadState::default()]);

        let _ = hid.apply_report(&device("a", PID_TRITON_PUCK), held(1), t0);
        // First frame of the new owner: disconnected, and the generation is now seen.
        assert_eq!(
            hid.drain_frame_inputs(t0, &mut seen, &mut out),
            TouchpadState::default()
        );
        assert_eq!(out, [TouchpadState::default()]);
        assert_eq!(seen, hid.owner_generation);
        assert_eq!(hid.drain_frame_inputs(t0, &mut seen, &mut out), hid.state);
        assert_eq!(out, [hid.state]);
        assert_eq!(
            hid.drain_frame_inputs(t0 + STALE_HID_TIMEOUT, &mut seen, &mut out),
            hid.state
        );
        assert_eq!(out, [hid.state]);
        let stale = t0 + STALE_HID_TIMEOUT + Duration::from_millis(1);
        assert_eq!(
            hid.drain_frame_inputs(stale, &mut seen, &mut out),
            TouchpadState::default()
        );
        assert_eq!(out, [TouchpadState::default()]);
        assert_eq!(seen, hid.owner_generation);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn drain_frame_inputs_preserves_report_order_and_resets_on_queue_overflow() {
        let t0 = Instant::now();
        let dev = device("a", PID_TRITON_PUCK);
        let mut hid = LiveHidState::default();
        let mut seen = 0;
        let mut out = Vec::new();

        // Establish ownership and consume the handoff reset frame.
        let _ = hid.apply_report(&dev, held(1), t0);
        let _ = hid.drain_frame_inputs(t0, &mut seen, &mut out);

        // Multiple packets between two game ticks drain in arrival order.
        let _ = hid.apply_report(&dev, held(2), t0);
        let _ = hid.apply_report(&dev, held(3), t0);
        let _ = hid.apply_report(&dev, held(4), t0);
        let latest = hid.drain_frame_inputs(t0, &mut seen, &mut out);
        assert_eq!(latest.raw_buttons, 4);
        let buttons: Vec<u32> = out.iter().map(|s| s.raw_buttons).collect();
        assert_eq!(buttons, [2, 3, 4]);

        // Next tick with no new reports reuses the latest fresh state.
        let latest = hid.drain_frame_inputs(t0, &mut seen, &mut out);
        assert_eq!(latest.raw_buttons, 4);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].raw_buttons, 4);

        // Pushing more than MAX_PENDING_HID_SAMPLES drops the stale backlog and prepends a
        // disconnected reset sample before the surviving sample(s).
        for n in 10..(10 + MAX_PENDING_HID_SAMPLES as u32 + 2) {
            let _ = hid.apply_report(&dev, held(n), t0);
        }
        let latest = hid.drain_frame_inputs(t0, &mut seen, &mut out);
        let expected_last = 10 + MAX_PENDING_HID_SAMPLES as u32 + 1;
        assert_eq!(latest.raw_buttons, expected_last);
        assert!(
            !out[0].connected,
            "overflow must prepend a disconnected reset sample"
        );
        assert_eq!(out.last().unwrap().raw_buttons, expected_last);
        assert!(out.len() <= MAX_PENDING_HID_SAMPLES + 1);
    }

    /// The haptic writer thread's loop (`hid.rs::spawn_haptic_worker`) with handles named
    /// after the path they were opened on.
    #[derive(Default)]
    struct WriterHarness {
        writer: HapticWriter<String>,
        /// Every path an open was attempted on.
        opened: Vec<String>,
        /// Paths whose open fails.
        deny: Vec<&'static str>,
        fail_writes: bool,
        /// (handle, report) per write.
        written: Vec<(String, Vec<u8>)>,
    }

    impl WriterHarness {
        fn wake(
            &mut self,
            enabled: bool,
            generation: u64,
            owner: Option<&ActiveHapticTarget>,
            now: Instant,
            cue: Option<HapticRequest>,
        ) {
            self.writer
                .ensure(enabled, generation, owner, now, |target| {
                    self.opened.push(target.path.clone());
                    (!self.deny.contains(&target.path.as_str())).then(|| target.path.clone())
                });
            if let Some(cue) = cue {
                let _ = self.writer.emit(
                    &cue,
                    || now,
                    |handle, report| {
                        if self.fail_writes {
                            return Err("device gone".to_string());
                        }
                        self.written.push((handle.clone(), report.to_vec()));
                        Ok(())
                    },
                );
            }
        }

        fn status(&self) -> &'static str {
            self.writer.status().1
        }
    }

    fn cue(event: HapticEvent, created_at: Instant, generation: Option<u64>) -> HapticRequest {
        HapticRequest {
            side: PadSide::Right,
            event,
            strength: 1.0,
            created_at,
            generation,
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn haptic_writer_failures_last_only_as_long_as_the_owner() {
        let t0 = Instant::now();
        let (a, b) = (device("a", PID_TRITON_PUCK), device("b", PID_TRITON_PUCK));
        let deck = device("deck", PID_STEAM_DECK);
        let mut h = WriterHarness {
            deny: vec!["a"],
            ..WriterHarness::default()
        };

        // A denied open is not retried while the same owner stays.
        h.wake(true, 1, Some(&a), t0, None);
        h.wake(
            true,
            1,
            Some(&a),
            t0,
            Some(cue(HapticEvent::CastClick, t0, Some(1))),
        );
        assert_eq!(h.opened, ["a"]);
        assert_eq!(h.status(), "Read-Only (write unavailable)");
        assert!(h.written.is_empty());

        // A non-Triton takes over and the denied Triton disconnects meanwhile; no `Disconnect`
        // reaches the writer for it. Back as owner with write access, it opens again.
        h.wake(true, 2, Some(&deck), t0, None);
        assert_eq!(h.status(), "Read-Only (non-Triton controller)");
        h.deny.clear();
        h.wake(true, 3, Some(&a), t0, None);
        assert_eq!(h.opened, ["a", "a"]);
        assert_eq!(h.status(), "Read-Write (untested)");

        // The open handle is reused for the same owner and replaced on a new one, even when a
        // release and a reclaim of the same path happened between two wakes.
        h.wake(true, 3, Some(&a), t0, None);
        h.wake(true, 4, Some(&b), t0, None);
        h.wake(true, 6, Some(&b), t0, None);
        assert_eq!(h.opened, ["a", "a", "b", "b"]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn haptic_writer_follows_the_setting_and_owner_whatever_woke_it() {
        let t0 = Instant::now();
        let a = device("a", PID_TRITON_PUCK);
        let mut h = WriterHarness {
            deny: vec!["a"],
            ..WriterHarness::default()
        };
        h.wake(true, 1, Some(&a), t0, None);
        assert_eq!(h.status(), "Read-Only (write unavailable)");

        // Disabling closes; enabling again retries a denied open.
        h.deny.clear();
        h.wake(
            false,
            1,
            Some(&a),
            t0,
            Some(cue(HapticEvent::CastClick, t0, None)),
        );
        assert_eq!(h.status(), "Disabled (read-only)");
        assert!(h.written.is_empty());
        h.wake(true, 1, Some(&a), t0, None);
        assert_eq!(h.opened, ["a", "a"]);
        assert_eq!(h.status(), "Read-Write (untested)");

        // A cue that arrives after the owner was released, ahead of any control message, still
        // closes the handle and is not played.
        h.wake(
            true,
            2,
            None,
            t0,
            Some(cue(HapticEvent::CastClick, t0, None)),
        );
        assert_eq!(h.status(), "Idle (waiting for controller)");
        assert!(h.written.is_empty());

        // A Win32 interface without an output report is never opened.
        let no_output = ActiveHapticTarget {
            output_report_len: 0,
            backend: HidBackend::Win32Hid,
            ..device("w", PID_TRITON_WIRED)
        };
        h.wake(true, 3, Some(&no_output), t0, None);
        assert_eq!(h.status(), "Read-Only (no output report)");
        assert_eq!(h.opened, ["a", "a"]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn haptic_writer_drops_cues_of_older_owners_and_stale_ticks_after_retargeting() {
        let t0 = Instant::now();
        let (a, b, c) = (
            device("a", PID_TRITON_PUCK),
            device("b", PID_TRITON_PUCK),
            device("c", PID_TRITON_PUCK),
        );
        let mut h = WriterHarness::default();
        let click = |generation| cue(HapticEvent::CastClick, t0, generation);

        h.wake(true, 1, Some(&a), t0, Some(click(Some(1))));
        assert_eq!(h.written.len(), 1);
        assert_eq!(h.written[0].0, "a");

        // `a`'s cue dequeued after `b` took over retargets the handle but is not played on `b`.
        h.wake(true, 2, Some(&b), t0, Some(click(Some(1))));
        assert_eq!(h.opened, ["a", "b"]);
        assert_eq!(h.written.len(), 1);
        h.wake(true, 2, Some(&b), t0, Some(click(Some(2))));
        h.wake(true, 2, Some(&b), t0, Some(click(None)));
        assert_eq!(h.written.len(), 3);
        assert!(h.written[1..].iter().all(|(handle, _)| handle == "b"));

        // An expired hover tick still retargets before it is dropped.
        let late = t0 + STALE_HOVER_TICK_MAX_AGE + Duration::from_millis(1);
        h.wake(
            true,
            3,
            Some(&c),
            late,
            Some(cue(HapticEvent::HoverTick, t0, Some(3))),
        );
        assert_eq!(h.opened, ["a", "b", "c"]);
        assert_eq!(h.written.len(), 3);
        let fresh = t0 + STALE_HOVER_TICK_MAX_AGE;
        h.wake(
            true,
            3,
            Some(&c),
            fresh,
            Some(cue(HapticEvent::HoverTick, t0, Some(3))),
        );
        assert_eq!(h.written.len(), 4);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn haptic_writer_plays_each_event_and_backs_off_after_a_failed_write() {
        let t0 = Instant::now();
        let a = device("a", PID_TRITON_PUCK);
        let mut h = WriterHarness::default();
        h.wake(true, 1, Some(&a), t0, None);
        assert_eq!(h.writer.status(), (false, "Read-Write (untested)"));

        // One `0x82` report per command: right side, tick (1) or click (2), and the gain of
        // strength 1.0 (+3 dB) plus the event's offset, capped at +6 dB.
        for (event, reports) in [
            (HapticEvent::CastClick, vec![[0x82, 0x02, 2, 3]]),
            (
                HapticEvent::ChargeLock,
                vec![[0x82, 0x02, 2, 3], [0x82, 0x02, 2, 6]],
            ),
            (HapticEvent::HoverTick, vec![[0x82, 0x02, 1, (-3i8) as u8]]),
            (
                HapticEvent::BlockedSoft,
                vec![[0x82, 0x02, 1, (-7i8) as u8]],
            ),
        ] {
            h.written.clear();
            h.wake(true, 1, Some(&a), t0, Some(cue(event, t0, Some(1))));
            let written: Vec<_> = h.written.iter().map(|(_, report)| report.clone()).collect();
            assert_eq!(written, reports, "{event:?}");
        }
        assert_eq!(h.writer.status(), (true, "Read-Write (Haptics OK)"));

        h.fail_writes = true;
        h.wake(
            true,
            1,
            Some(&a),
            t0,
            Some(cue(HapticEvent::CastClick, t0, Some(1))),
        );
        assert_eq!(h.writer.status(), (false, "Read-Only (write failed)"));
        h.wake(true, 1, Some(&a), t0 + HAPTIC_WRITE_RETRY_BACKOFF / 2, None);
        assert_eq!(h.opened, ["a"]);
        h.wake(true, 1, Some(&a), t0 + HAPTIC_WRITE_RETRY_BACKOFF, None);
        assert_eq!(h.opened, ["a", "a"]);
        assert_eq!(h.status(), "Read-Write (untested)");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn haptic_write_backoff_starts_when_a_slow_write_fails() {
        let t0 = Instant::now();
        let clock = std::cell::Cell::new(t0);
        let a = device("a", PID_TRITON_PUCK);
        let mut writer = HapticWriter::default();
        writer.ensure(true, 1, Some(&a), t0, |_| Some(()));
        let click = cue(HapticEvent::CastClick, t0, Some(1));
        let failed = writer.emit(
            &click,
            || clock.get(),
            |_, _| {
                // The write blocks for a whole backoff period before it fails.
                clock.set(t0 + HAPTIC_WRITE_RETRY_BACKOFF);
                Err("timed out".to_string())
            },
        );
        assert!(failed.is_err());

        let mut opens = 0;
        let after_write = t0 + HAPTIC_WRITE_RETRY_BACKOFF;
        writer.ensure(true, 1, Some(&a), after_write, |_| {
            opens += 1;
            Some(())
        });
        assert_eq!(opens, 0, "backoff measured from before the write");
        writer.ensure(
            true,
            1,
            Some(&a),
            after_write + HAPTIC_WRITE_RETRY_BACKOFF,
            |_| {
                opens += 1;
                Some(())
            },
        );
        assert_eq!(opens, 1);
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
            assert!(
                !retry.due(t0 + delay - Duration::from_millis(1)),
                "{secs} s"
            );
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
