//! Game-thread integration with Elden Ring via `fromsoftware-rs`.
//!
//! Runs once per frame at `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep`
//! and before `InGameStep` / `ChrIns_PreBehavior`), so slot changes and injected virtual
//! button presses are processed natively by the engine on the same frame.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use eldenring::cs::{
    CSInGamePad, CSTaskGroupIndex, CSTaskImp, ChrAsmArmStyle, ChrAsmSlot, EquipGameData,
    EquipParamGoods, GaitemHandle, GameDataMan, ItemCategory, LadderState, Magic, PlayerGameData,
    PlayerIns, SoloParamRepository, UserInputKey, WorldChrMan,
};
use eldenring::fd4::{FD4PadManager, FD4TaskData};
use er_sc_core::{
    CastButton, CastIntent, CastStateMachine, CatalystCapabilities, ChargeAnimSnapshot,
    FrameHapticInput, HeavySlot2Controller, HeavySlot2Input, PadActionTarget, PadCategory,
    PadFallback, PadFallbackAction, PadFallbackController, PadFallbackInput, PadSide, PadWheel,
    PerPad, Slot1LockController, Slot1LockInput, SprintDodgeAction, SprintDodgeController,
    SprintDodgeInput, SprintState, StepInput, TouchpadState, WeaponInventoryCandidate,
    WeaponStance, WheelCounts, active_cast_buttons, has_active_wheel_category,
    is_pad_wheel_available, plan_wheels, resolve_cast_button, resolve_heavy_slot2_cast_button,
    select_frame_haptic, select_hardswap_weapons,
};
use fromsoftware_shared::program::Program;
use fromsoftware_shared::{FromStatic, SharedTaskImpExt, vftable_classname};
use tracing::{debug, info, warn};

use crate::config::ModConfig;
use crate::hardswap::HardswapOutcome;
use crate::hardswap::runtime::{
    ARMAMENT_SLOTS, EquipGearFn, execute_hardswap, hardswap_lockout_reason, resolve_equip_gear_fn,
};
use crate::items::{EquippedConsumableInfo, classify_goods_state, has_enough_fp, lookup_item_name};
use crate::pad::{
    DPAD_DOWN_KEYS, DPAD_LEFT_KEYS, DPAD_RIGHT_KEYS, DPAD_UP_KEYS, DPadRawKeys, SettingsCursor,
    clear_digital_key, inject_analog_key, inject_digital_key, inject_raw_digital_key,
    poll_raw_digital_key, resolve_digital_vidx,
};
use crate::spells::{AttunedSpellInfo, SpellSchool, lookup_spell_name};
use crate::state::{
    HidDiag, HudSnapshot, InputIndices, ManualPulse, ManualTest, PlayerHud, SharedState, TickHud,
    lock, reject_action,
};
use crate::weapons::{
    HardswapWeaponInfo, UNARMED_WEAPON_PARAM_ID, lookup_weapon_name, unupgraded_id, weapon_row,
    weapon_upgrade_level,
};

/// Frame time assumed on the first frame, which has no previous frame to measure from.
const FIRST_FRAME_DT_MS: f32 = 1000.0 / 60.0;

/// Stack limit assumed for a Quick Item without an `EquipParamGoods` row, which makes it count
/// as a plain stackable consumable.
const UNKNOWN_GOODS_MAX_NUM: i16 = 99;

/// `CSRideNode::ride_state` value while actively riding Torrent (`0 = none`, `3 = getting on`,
/// `5 = riding`, `7 = dismounting`); checked alongside `ride.is_mounted` during transitions.
const RIDE_STATE_RIDING: u32 = 5;

/// `CS::PadManipulator`: how long the dodge button has been held, in seconds (`f32`). Every frame
/// the game first clears `movement_request_flags`, then sets `dash` if this is above 0.4, then
/// picks the movement speed from `dash`, all in one call. A `dash` written from a task is
/// therefore always cleared unread, and this timer is what a sprint has to go through.
const PAD_MANIPULATOR_DODGE_HELD_SECS: usize = 0x120;

/// Written to that timer to sprint: anything above the game's 0.4 s limit.
const SPRINT_DODGE_HELD_SECS: f32 = 1.0;

/// Per-frame state of the game task, owned by its closure.
#[derive(Default)]
struct GameTickState {
    sm: CastStateMachine,
    slot1_lock: Slot1LockController,
    quick_slot1_lock: Slot1LockController,
    heavy_slot2: HeavySlot2Controller,
    sprint_dodge: SprintDodgeController,
    fallback: PadFallbackController,
    /// The sprint state last logged (`log_sprint_state`).
    sprint_state: SprintState,
    /// The vftable of the player's manipulator as last seen, and whether it is a
    /// `CS::PadManipulator` (`drive_on_foot_dash`).
    manipulator_type: (usize, bool),
    /// `LiveHidState::owner_generation` as of the previous frame (`LiveHidState::drain_frame_inputs`).
    hid_generation: u64,
    /// Ordered HID samples drained for the current game frame (reused across frames).
    hid_samples: Vec<TouchpadState>,
    last_frame_at: Option<Instant>,
    last_touch: PerPad<Option<Instant>>,
    peak_pressure: PerPad<f32>,
    manual_pulse: Option<ManualPulse>,
    last_action_summary: String,
    logged_vidx: bool,
    equip_gear_fn: Option<EquipGearFn>,
    hardswap_status: String,
    settings_cursor: SettingsCursor,
}

/// What every step of one game frame reads: the config and HID view it started with, and its
/// timing.
struct Frame<'a> {
    shared: &'a SharedState,
    /// The native name tables as of the start of the frame: the display lists and the
    /// Diagnostics counts of one frame come from the same tables.
    goods_names: &'a BTreeMap<i32, String>,
    weapon_names: &'a BTreeMap<i32, String>,
    cfg: ModConfig,
    /// The latest pad state of this frame (`LiveHidState::drain_frame_inputs`).
    input: TouchpadState,
    hid: HidDiag,
    /// Real time since the previous frame.
    dt_ms: f32,
    settings_open: bool,
}

/// The game objects an in-game frame reads and writes; built for one frame and dropped with it.
struct Game {
    player: &'static PlayerIns,
    data: &'static mut PlayerGameData,
    params: Option<&'static SoloParamRepository>,
    pad_man: Option<&'static mut FD4PadManager>,
}

impl Game {
    /// `None` while no player, or no `GameDataMan` yet, is loaded.
    ///
    /// # Safety
    /// Call on the game thread, from a task of the frame. The references are only valid for
    /// that task run and are exclusive only while no other `Game` (or other reference to the
    /// player data or the pad manager) is alive, so hold at most one and drop it before
    /// returning.
    unsafe fn acquire() -> Option<Self> {
        let player = unsafe { WorldChrMan::instance() }
            .ok()?
            .main_player
            .as_deref()?;
        let game_data_man = unsafe { GameDataMan::instance_mut() }.ok()?;
        Some(Self {
            player,
            data: &mut *game_data_man.main_player_game_data,
            params: unsafe { SoloParamRepository::instance() }.ok(),
            pad_man: unsafe { FD4PadManager::instance_mut() }.ok(),
        })
    }

    /// The in-game pad to poll, unless the game window is in the background.
    fn pad(&self) -> Option<&CSInGamePad> {
        let pad_man = self
            .pad_man
            .as_deref()
            .filter(|pm| !pm.is_back_ground_window)?;
        pad_man.get_in_game_pad()
    }

    /// Whether `CSMenuViewerPad` is currently polling inputs (game window in foreground).
    fn menu_allow_polling(&self) -> bool {
        self.pad_man
            .as_deref()
            .filter(|pm| !pm.is_back_ground_window)
            .and_then(|pm| pm.get_menu_viewer_pad())
            .is_some_and(|pad| pad.allow_polling)
    }

    fn pad_mut(&mut self) -> Option<&mut CSInGamePad> {
        self.pad_man.as_deref_mut()?.get_in_game_pad_mut()
    }

    /// Presses `key` on the in-game pad for this frame. False when there is no pad or the key
    /// has no usable binding.
    fn inject(&mut self, key: UserInputKey) -> bool {
        self.pad_mut()
            .is_some_and(|pad| inject_digital_key(pad, key))
    }

    /// Presses raw key `raw_key` on whichever of `CSInGamePad` and `CSMenuViewerPad` are
    /// currently polling, resolving each pad's own virtual bit in `virtual_multi_device`.
    fn inject_raw_dpad(&mut self, raw_key: i32) {
        let Some(pad_man) = self.pad_man.as_deref_mut() else {
            return;
        };
        if pad_man.is_back_ground_window {
            return;
        }
        if let Some(pad) = pad_man.get_in_game_pad_mut()
            && pad.allow_polling
        {
            let _ = inject_raw_digital_key(pad, raw_key);
        }
        if let Some(pad) = pad_man.get_menu_viewer_pad_mut()
            && pad.allow_polling
        {
            let _ = inject_raw_digital_key(pad, raw_key);
        }
    }

    /// Deflects `key`'s analog stick binding on the in-game pad for this frame.
    fn inject_analog(&mut self, key: UserInputKey, value: f32) -> bool {
        self.pad_mut()
            .is_some_and(|pad| inject_analog_key(pad, key, value))
    }

    /// Releases `key` on the in-game pad (`clear_digital_key`).
    fn clear(&mut self, key: UserInputKey) {
        if let Some(pad) = self.pad_mut() {
            clear_digital_key(pad, key);
        }
    }
}

/// The player's FP and loadout as read from game memory at the start of the frame.
struct Loadout {
    current_fp: u32,
    max_fp: u32,
    unlocked_magic_slots: u32,
    stance: WeaponStance,
    /// The active armament slot of each hand.
    right_slot: ChrAsmSlot,
    left_slot: ChrAsmSlot,
    arms: Armaments,
    consumables: Vec<EquippedConsumableInfo>,
    spells: Vec<AttunedSpellInfo>,
}

/// The part of the loadout a weapon swap changes; read again after one (`read_armaments`).
struct Armaments {
    right_weapon_id: i32,
    left_weapon_id: i32,
    right_catalyst: CatalystCapabilities,
    left_catalyst: CatalystCapabilities,
    /// The Hardswaps pool. Empty on frames where nothing shows or uses it.
    weapons: Vec<HardswapWeaponInfo>,
}

/// What the frame's action did, for the controllers that run after it, the haptic cue and the
/// HUD.
#[derive(Default)]
struct Acted {
    /// The `(source_pad, target)` the HUD shows as acting.
    active: Option<(PadSide, PadActionTarget)>,
    /// The cast is latched into a Stage 2 full-charge hold.
    charge_locked: bool,
    cast_injected: bool,
    item_injected: bool,
    /// The state machine's action went through.
    sm_succeeded: bool,
    /// The state machine's action was refused, or the game will refuse it (not enough FP).
    sm_blocked: bool,
}

fn hand_label(is_right_hand: bool) -> &'static str {
    if is_right_hand { "RH" } else { "LH" }
}

impl GameTickState {
    /// Resolves `EquipGear` by scanning the executable's code sections, so this is called on the
    /// init thread instead of a game frame.
    fn new() -> Self {
        let (equip_gear_fn, hardswap_status) = match resolve_equip_gear_fn() {
            Ok(func) => (Some(func), "Ready (EquipGear resolved)".to_string()),
            Err(err) => {
                warn!(error = %err, "Failed to resolve EquipGear AOB; Hardswaps disabled");
                (None, format!("Disabled ({err})"))
            }
        };
        Self {
            last_action_summary: "None yet".to_string(),
            equip_gear_fn,
            hardswap_status,
            ..Self::default()
        }
    }

    /// Starts a frame: copies the config and the HID view, measures the frame time, and tracks
    /// each pad's last touch and peak pressure.
    fn begin_frame<'a>(&mut self, shared: &'a SharedState) -> Frame<'a> {
        let cfg = lock(&shared.config).clone();
        let now = Instant::now();
        // A frame after an ownership change reads as disconnected, so every controller's
        // disconnect handling resets it before the new owner's samples are stepped.
        let (input, hid) = {
            let mut h = lock(&shared.hid);
            let latest = h.drain_frame_inputs(now, &mut self.hid_generation, &mut self.hid_samples);
            (latest, h.diag.clone())
        };
        let dt_ms = self.last_frame_at.map_or(FIRST_FRAME_DT_MS, |t| {
            now.duration_since(t).as_secs_f32() * 1000.0
        });
        self.last_frame_at = Some(now);

        if shared.reset_peak_pressure.swap(false, Ordering::AcqRel) {
            self.peak_pressure = PerPad::default();
        }
        for sample_state in &self.hid_samples {
            if !sample_state.connected {
                continue;
            }
            for side in PadSide::BOTH {
                let sample = sample_state.pads[side];
                if sample.touched {
                    self.last_touch[side] = Some(now);
                    self.peak_pressure[side] = self.peak_pressure[side].max(sample.pressure);
                }
            }
        }
        let settings_open = shared.settings_open.load(Ordering::Acquire);
        Frame {
            shared,
            goods_names: shared.goods_names(),
            weapon_names: shared.weapon_names(),
            cfg,
            input,
            hid,
            dt_ms,
            settings_open,
        }
    }

    /// A frame with no player (or no `GameDataMan` yet): takes every controller out of action,
    /// clears the sprint flag read by the `ChrIns_PreBehaviorSafe` task, drops pending test
    /// actions and publishes a snapshot without player data, so nothing keeps stale in-game
    /// values.
    fn idle_frame(&mut self, frame: Frame<'_>) {
        // Nothing to put on the wheels, but each assigned pad still has one for the settings
        // preview to draw.
        let wheels = plan_wheels(&frame.cfg.state, WheelCounts::default(), false);
        let step = StepInput {
            samples: &self.hid_samples,
            cfg: &frame.cfg.state,
            wheels: &wheels,
            actions_enabled: false,
            dt_ms: frame.dt_ms,
            charge_telemetry: None,
        };
        let _ = self.sm.step(step, |_| false);
        self.slot1_lock.reset();
        self.quick_slot1_lock.reset();
        self.heavy_slot2.reset();
        let _ = self.fallback.step(PadFallbackInput {
            samples: &self.hid_samples,
            cfg: &frame.cfg.state,
            fallback_active: PerPad::default(),
            actions_enabled: false,
            dt_ms: frame.dt_ms,
        });
        // Stepped as inactive instead of reset, so that a paddle held across a load is not a
        // new tap on the first frame with a player.
        let _ = self.sprint_dodge.step(SprintDodgeInput {
            enabled: frame.input.connected,
            sprint_paddle_held: frame.input.connected
                && frame
                    .cfg
                    .sprint_back_paddle
                    .is_pressed(frame.input.back_paddles),
            ..SprintDodgeInput::default()
        });
        self.log_sprint_state(SprintState::Idle);
        let shared = frame.shared;
        shared
            .sprint_suppress_sp_move
            .store(false, Ordering::Release);
        self.last_touch = PerPad::default();
        self.manual_pulse = None;
        self.last_action_summary = "None yet".to_string();
        *lock(&shared.manual_test) = None;
        self.publish_hud(frame, wheels, None);
    }

    /// Logs a change of the sprint state, from the frames with a player and without one.
    fn log_sprint_state(&mut self, state: SprintState) {
        if state != self.sprint_state {
            debug!(
                from = self.sprint_state.label(),
                to = state.label(),
                "Sprint state changed"
            );
            self.sprint_state = state;
        }
    }

    /// Logs the Diagnostics input indices the first time any of them resolves.
    fn log_vidx_once(&mut self, vidx: InputIndices) {
        if self.logged_vidx || vidx == InputIndices::default() {
            return;
        }
        info!(
            attack_vidx = ?vidx.attack,
            strong_attack_vidx = ?vidx.strong_attack,
            guard_vidx = ?vidx.guard,
            skill_vidx = ?vidx.skill,
            use_item_vidx = ?vidx.use_item,
            backstep_vidx = ?vidx.backstep,
            "Resolved CSInGamePad virtual digital input indices"
        );
        self.logged_vidx = true;
    }

    /// The one hardswap path: swaps `wep` into the active slot of the given hand through
    /// `EquipGear` and records the outcome as the last action. After a swap the armaments are
    /// read again, so the rest of the frame and the HUD see the new weapons.
    fn hardswap(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        loadout: &mut Loadout,
        wep: &HardswapWeaponInfo,
        is_right_hand: bool,
    ) -> HardswapOutcome {
        let target_slot = if is_right_hand {
            loadout.right_slot
        } else {
            loadout.left_slot
        };
        let outcome = execute_hardswap(
            self.equip_gear_fn,
            game.player,
            &mut game.data.equipment,
            target_slot,
            wep.inventory_slot,
            GaitemHandle(wep.gaitem_handle),
        );
        self.last_action_summary = outcome.summary(hand_label(is_right_hand), &wep.name);
        if outcome == HardswapOutcome::Swapped {
            loadout.arms = read_armaments(frame, game, loadout.right_slot, loadout.left_slot, true);
        }
        outcome
    }

    /// The Diagnostics panel's "Equip RH / LH": swaps the pooled weapon instance with
    /// `gaitem_handle`, if the game is polling the pad.
    fn manual_hardswap(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        loadout: &mut Loadout,
        gaitem_handle: u32,
        is_right_hand: bool,
    ) {
        let polling = game.pad().is_some_and(|pad| pad.allow_polling);
        let pooled = loadout
            .arms
            .weapons
            .iter()
            .find(|w| w.gaitem_handle == gaitem_handle);
        let Some(wep) = pooled.filter(|_| polling).cloned() else {
            self.last_action_summary =
                "Hardswap ignored (input blocked or weapon unavailable)".to_string();
            return;
        };
        if self.hardswap(frame, game, loadout, &wep, is_right_hand) == HardswapOutcome::Swapped {
            info!(
                weapon = %wep.name,
                hand = hand_label(is_right_hand),
                inv_slot = wep.inventory_slot,
                "Executed manual Diagnostics hardswap"
            );
        }
    }

    /// The frame's action cannot run: see `reject_action`.
    fn rejected(&mut self, from_state_machine: bool) -> Acted {
        Acted {
            sm_blocked: reject_action(from_state_machine, &mut self.sm, &mut self.manual_pulse),
            ..Acted::default()
        }
    }

    /// Carries out the frame's action, if there is one. `action` is the intent and whether it
    /// is the state machine's (true) or a manual test pulse's (false).
    fn dispatch(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        loadout: &mut Loadout,
        action: Option<(CastIntent, bool)>,
    ) -> Acted {
        let Some((intent, from_state_machine)) = action else {
            return Acted::default();
        };
        match intent.target {
            PadActionTarget::Spell(idx) => {
                self.cast_spell(frame, game, loadout, intent, from_state_machine, idx)
            }
            PadActionTarget::Consumable(idx) => {
                self.use_item(game, loadout, intent, from_state_machine, idx)
            }
            PadActionTarget::Hardswap {
                weapon_index,
                is_right_hand,
            } => {
                let active = Some((intent.source_pad, intent.target));
                if !intent.is_new_press {
                    // The swap ran on the press; the pad still held keeps showing it.
                    return Acted {
                        active,
                        ..Acted::default()
                    };
                }
                let Some(wep) = loadout.arms.weapons.get(weapon_index).cloned() else {
                    return self.rejected(from_state_machine);
                };
                if self.hardswap(frame, game, loadout, &wep, is_right_hand)
                    != HardswapOutcome::Swapped
                {
                    return self.rejected(from_state_machine);
                }
                debug!(
                    weapon = %wep.name,
                    hand = hand_label(is_right_hand),
                    inv_slot = wep.inventory_slot,
                    "Executed trackpad weapon hardswap"
                );
                Acted {
                    active,
                    sm_succeeded: from_state_machine,
                    ..Acted::default()
                }
            }
        }
    }

    /// Casts the attuned spell at `idx`: presses the cast button of a catalyst that can cast it
    /// and, on the same frame, selects its slot. Rejected when no active catalyst can.
    fn cast_spell(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        loadout: &Loadout,
        intent: CastIntent,
        from_state_machine: bool,
        idx: usize,
    ) -> Acted {
        let Some(spell) = loadout.spells.get(idx) else {
            return Acted::default();
        };
        let Some(button) = resolve_cast_button(
            frame.cfg.cast_hand,
            intent.source_pad,
            spell.school,
            loadout.stance,
            loadout.arms.right_catalyst,
            loadout.arms.left_catalyst,
        ) else {
            if intent.is_new_press {
                self.last_action_summary = format!("No matching catalyst for {}", spell.name);
                debug!(
                    spell = %spell.name,
                    school = ?spell.school,
                    stance = loadout.stance.label(),
                    "Skipped cast: no active catalyst can cast spell"
                );
            }
            return self.rejected(from_state_machine);
        };
        if !game.inject(cast_button_to_user_input_key(button)) {
            return Acted::default();
        }
        game.data.equipment.equip_magic_data.selected_slot = spell.raw_slot_index as i32;
        if intent.is_new_press || intent.charge_lock_engaged {
            let btn = button.label();
            let suffix = if intent.is_charge_locked {
                " [FULL CHARGE]"
            } else {
                ""
            };
            self.last_action_summary = format!(
                "{} (slot {}, {btn}){suffix}",
                spell.name,
                spell.raw_slot_index + 1
            );
            if intent.charge_lock_engaged {
                debug!(
                    spell = %spell.name,
                    raw_slot = spell.raw_slot_index,
                    button = btn,
                    fallback_hold_ms = frame.cfg.state.full_charge_hold_ms,
                    "Engaged Stage 2 full-charge cast lock"
                );
            } else {
                debug!(
                    spell = %spell.name,
                    raw_slot = spell.raw_slot_index,
                    button = btn,
                    stance = loadout.stance.label(),
                    "Triggered immediate spell cast"
                );
            }
        }
        Acted {
            active: Some((intent.source_pad, intent.target)),
            charge_locked: intent.is_charge_locked,
            cast_injected: true,
            // A cast the player has no FP for is still pressed, for the game to refuse.
            sm_succeeded: from_state_machine && spell.has_enough_fp,
            sm_blocked: from_state_machine && !spell.has_enough_fp,
            ..Acted::default()
        }
    }

    /// Uses the Quick Item at `idx`: presses Use Item and, on the same frame, selects its quick
    /// slot. Rejected when the item is empty or the player has no FP for it.
    fn use_item(
        &mut self,
        game: &mut Game,
        loadout: &Loadout,
        intent: CastIntent,
        from_state_machine: bool,
        idx: usize,
    ) -> Acted {
        let Some(item) = loadout.consumables.get(idx) else {
            return Acted::default();
        };
        if !item.can_use {
            if intent.is_new_press {
                self.last_action_summary = if item.is_consumable && item.quantity == 0 {
                    format!("Empty: {}", item.name)
                } else {
                    format!("Not enough FP: {}", item.name)
                };
                debug!(
                    item = %item.name,
                    raw_slot = item.raw_slot_index,
                    quantity = item.quantity,
                    fp_cost = item.fp_cost,
                    "Skipped consumable use: item empty or insufficient FP"
                );
            }
            return self.rejected(from_state_machine);
        }
        if !game.inject(UserInputKey::UseItem) {
            return Acted::default();
        }
        game.data.equipment.equip_item_data.selected_quick_slot = item.raw_slot_index as i32;
        if intent.is_new_press {
            self.last_action_summary =
                format!("{} (quick slot {}, X)", item.name, item.raw_slot_index + 1);
            debug!(
                item = %item.name,
                raw_slot = item.raw_slot_index,
                quantity = item.quantity,
                "Triggered immediate Quick Item use"
            );
        }
        Acted {
            active: Some((intent.source_pad, intent.target)),
            item_injected: true,
            sm_succeeded: from_state_machine,
            ..Acted::default()
        }
    }

    /// The R2 -> Slot 2 intercept: while R2 is held with a catalyst that can cast Slot 2
    /// (`button`), swallows the heavy attack, presses that cast button with Slot 2 selected,
    /// and afterwards restores the slot selected before. `touchpad_cast_active` makes it stand
    /// down for a trackpad cast of this frame. `spell_wheel_active` matches `step_slot_locks` so
    /// the intercept saves and restores the previous slot itself while the Slot 1 lock stands
    /// down in fallback. Returns whether it pressed the cast button.
    #[allow(clippy::too_many_arguments)]
    fn step_heavy_slot2(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        loadout: &Loadout,
        pad: &PadReadout,
        button: Option<CastButton>,
        touchpad_cast_active: bool,
        spell_wheel_active: bool,
    ) -> bool {
        let cfg = &frame.cfg.state;
        let spells_assigned = cfg.has_category(PadCategory::Spells);
        let slot2 = loadout.spells.get(1);
        let action = self.heavy_slot2.step(HeavySlot2Input {
            enabled: cfg.catalyst_heavy_casts_slot2 && spells_assigned,
            allow_update: pad.slot_control,
            attuned_spell_count: loadout.spells.len(),
            eligible: button.is_some(),
            physical_strong_attack: pad.strong_attack,
            physical_cast_held: pad.cast_held,
            touchpad_cast_active,
            external_slot_override: self.sm.hover_select_spell().is_some(),
            lock_slot1_enabled: cfg.lock_slot1_default_spell && spell_wheel_active,
            current_raw_slot: game.data.equipment.equip_magic_data.selected_slot,
            slot2_raw_slot: slot2.map_or(-1, |s| s.raw_slot_index as i32),
            min_pulse_frames: cfg.min_cast_pulse_frames,
            dt_ms: frame.dt_ms,
        });

        if action.suppress_strong_attack {
            game.clear(UserInputKey::StrongAttack);
        }
        if action.cast_slot2
            && let Some(slot2) = slot2
            && let Some(button) = button
            && game.inject(cast_button_to_user_input_key(button))
        {
            game.data.equipment.equip_magic_data.selected_slot = slot2.raw_slot_index as i32;
            if action.cast_started {
                let btn = button.label();
                self.last_action_summary = format!(
                    "{} (slot {}, R2 -> {btn})",
                    slot2.name,
                    slot2.raw_slot_index + 1
                );
                debug!(
                    spell = %slot2.name,
                    raw_slot = slot2.raw_slot_index,
                    button = btn,
                    stance = loadout.stance.label(),
                    "Intercepted catalyst R2 heavy attack to cast Slot 2"
                );
            }
            return true;
        }

        let selected = &mut game.data.equipment.equip_magic_data.selected_slot;
        if let Some(restore_raw) = action.restore_raw_slot
            && *selected != restore_raw
            && loadout
                .spells
                .iter()
                .any(|s| s.raw_slot_index as i32 == restore_raw)
        {
            debug!(
                prev_raw_slot = *selected,
                raw_slot = restore_raw,
                "Restored previous spell slot after catalyst R2 Slot 2 cast"
            );
            *selected = restore_raw;
        }
        false
    }

    /// The Slot 1 locks of the spell and Quick Item wheels. `cast_active` / `item_active` tell
    /// each that a controller before it pressed its button this frame, so it leaves the slot
    /// that press was written with alone. `spell_wheel_active` / `consumable_wheel_active`
    /// stand each lock down while every pad assigned to that category is currently in fallback.
    #[allow(clippy::too_many_arguments)]
    fn step_slot_locks(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        loadout: &Loadout,
        pad: &PadReadout,
        cast_active: bool,
        item_active: bool,
        spell_wheel_active: bool,
        consumable_wheel_active: bool,
    ) {
        let cfg = &frame.cfg.state;
        let equipment = &mut game.data.equipment;
        apply_slot_lock(
            &mut self.slot1_lock,
            Slot1LockInput {
                lock_enabled: cfg.lock_slot1_default_spell && spell_wheel_active,
                trigger_mode: cfg.trigger_mode,
                slot_count: loadout.spells.len(),
                allow_update: pad.slot_control,
                cast_active,
                hovered_slot: self.sm.active_hover_spell(),
                hover_edge_slot: self.sm.hover_select_spell(),
                physical_button_held: pad.cast_held,
                dt_ms: frame.dt_ms,
            },
            loadout
                .spells
                .iter()
                .map(|s| (s.raw_slot_index, s.name.as_str())),
            &mut equipment.equip_magic_data.selected_slot,
            "spell",
        );
        apply_slot_lock(
            &mut self.quick_slot1_lock,
            Slot1LockInput {
                lock_enabled: cfg.lock_slot1_default_consumable && consumable_wheel_active,
                trigger_mode: cfg.trigger_mode,
                slot_count: loadout.consumables.len(),
                allow_update: pad.slot_control,
                cast_active: item_active,
                hovered_slot: self.sm.active_hover_consumable(),
                hover_edge_slot: self.sm.hover_select_consumable(),
                physical_button_held: pad.use_item_held,
                dt_ms: frame.dt_ms,
            },
            loadout
                .consumables
                .iter()
                .map(|i| (i.raw_slot_index, i.name.as_str())),
            &mut equipment.equip_item_data.selected_quick_slot,
            "Quick Item",
        );
    }

    /// Makes the game sprint this frame: puts its dodge button timer past the point where a hold
    /// becomes a dash, just before it reads that timer. The button itself stays up, so the game
    /// resets the timer in the same frame and never rolls when the sprint ends.
    fn drive_on_foot_dash(&mut self, player: &PlayerIns) {
        let manipulator = player.chr_ins.chr_ctrl.manipulator;
        if manipulator == 0 {
            return;
        }
        // SAFETY: a live manipulator of the player; every manipulator starts with its vftable.
        let vftable = unsafe { *(manipulator as *const usize) };
        if self.manipulator_type.0 != vftable {
            let class = vftable_classname(&Program::current(), vftable);
            let is_pad = class.as_deref() == Some("CS::PadManipulator");
            if !is_pad {
                warn!(
                    ?class,
                    "The player is not controlled by the pad; cannot sprint"
                );
            }
            self.manipulator_type = (vftable, is_pad);
        }
        if self.manipulator_type.1 {
            // SAFETY: a `CS::PadManipulator` (checked above), written on the game thread before
            // the character update that reads it.
            unsafe {
                *((manipulator + PAD_MANIPULATOR_DODGE_HELD_SECS) as *mut f32) =
                    SPRINT_DODGE_HELD_SECS;
            }
        }
    }

    /// Split Sprint / Dodge: steps the sprint controller, drives the on-foot dash, hands the
    /// roll-suppression flag to the `ChrIns_PreBehaviorSafe` task, and presses or releases
    /// Backstep on the pad.
    /// Returns the sprint state for Diagnostics.
    fn step_sprint(
        &mut self,
        frame: &Frame<'_>,
        game: &mut Game,
        pad: &PadReadout,
        fallback_moving: bool,
    ) -> SprintState {
        let (cfg, input) = (&frame.cfg, &frame.input);
        let action = if cfg.split_sprint_dodge {
            let modules = &*game.player.chr_ins.modules;
            self.sprint_dodge.step(SprintDodgeInput {
                enabled: input.connected,
                toggle_sprint: cfg.toggle_sprint,
                // `CSMenuManImp::popup_menu` is no test for an open menu: that object exists for
                // the whole session. The game's pause menu keeps polling the in-game pad, so the
                // controller also steps under it.
                allow_gameplay: pad.actions_enabled,
                physical_face_dodge_held: pad.face_dodge_held,
                crouch_pressed: pad.crouch_pressed,
                sprint_paddle_held: input.connected
                    && cfg.sprint_back_paddle.is_pressed(input.back_paddles),
                is_moving: pad.moving
                    || fallback_moving
                    || modules.action_request.movement_request_flags.raw_input(),
                is_mounted: modules.ride.is_mounted
                    || modules.ride.ride_node.ride_state == RIDE_STATE_RIDING,
                on_ladder: modules.ladder.state != LadderState::None,
                dt_ms: frame.dt_ms,
            })
        } else {
            self.sprint_dodge.reset();
            SprintDodgeAction::default()
        };
        if action.trigger_instant_dodge {
            debug!("Requested an instant dodge on the dodge button press");
        }
        self.log_sprint_state(action.sprint_state);
        if action.set_on_foot_dash {
            self.drive_on_foot_dash(game.player);
        }
        frame
            .shared
            .sprint_suppress_sp_move
            .store(action.suppress_sp_move, Ordering::Release);
        if action.inject_backstep_for_mount_or_ladder {
            let _ = game.inject(UserInputKey::Backstep);
        } else if action.suppress_face_backstep_hold {
            game.clear(UserInputKey::Backstep);
        }
        action.sprint_state
    }

    /// Publishes this frame's HUD snapshot; `player` is `None` with no player loaded.
    fn publish_hud(
        &self,
        frame: Frame<'_>,
        wheels: PerPad<Option<PadWheel>>,
        player: Option<PlayerHud>,
    ) {
        let shared = frame.shared;
        let tick = TickHud {
            input: frame.input,
            hid: frame.hid,
            wheels,
            wheel_config: frame.cfg.state,
            peak_pressure: self.peak_pressure,
            goods_names_loaded: frame.goods_names.len(),
            weapon_names_loaded: frame.weapon_names.len(),
            hardswap_ready: self.equip_gear_fn.is_some(),
            hardswap_status: self.hardswap_status.clone(),
        };
        // Assembled here, outside the `hud` lock.
        shared.publish_hud(HudSnapshot::assemble(tick, player));
    }
}

/// Steps one Slot 1 lock and, when it asks for another entry than the selected one, writes that
/// entry's raw slot to `selected`. `entries` yields each compacted entry's raw slot and name.
fn apply_slot_lock<'a>(
    lock: &mut Slot1LockController,
    input: Slot1LockInput,
    mut entries: impl Iterator<Item = (usize, &'a str)>,
    selected: &mut i32,
    kind: &str,
) {
    let lock_slot1 = input.lock_enabled;
    let Some((raw_slot, name)) = lock.step(input).and_then(|idx| entries.nth(idx)) else {
        return;
    };
    let raw_slot = raw_slot as i32;
    if *selected != raw_slot {
        debug!(
            name,
            prev_raw_slot = *selected,
            raw_slot,
            lock_slot1,
            "Updated active {kind} slot"
        );
        *selected = raw_slot;
    }
}

/// Registers the recurring game-thread wheel-action, sprint/dodge & HUD-snapshot tasks. Call it
/// on the init thread: it resolves `EquipGear` first.
pub fn register_game_task(cs_task: &CSTaskImp, shared: Arc<SharedState>) {
    let mut local = GameTickState::new();
    let shared_main = shared.clone();

    // Dropping a `RecurringTaskHandle` cancels its task, so both handles are leaked: the tasks
    // must run for the life of the process.
    std::mem::forget(cs_task.run_recurring(
        move |_: &FD4TaskData| step_game_frame(&shared_main, &mut local),
        CSTaskGroupIndex::GameFlowStep,
    ));

    std::mem::forget(cs_task.run_recurring(
        move |_: &FD4TaskData| {
            if !shared.sprint_suppress_sp_move.load(Ordering::Acquire) {
                return;
            }
            if let Ok(world_chr) = unsafe { WorldChrMan::instance_mut() }
                && let Some(player) = world_chr.main_player.as_deref_mut()
            {
                let req = &mut *player.chr_ins.modules.action_request;
                req.new_action_presses.set_sp_move(false);
                req.new_action_presses.set_backstep(false);
                req.new_action_presses.set_rolling(false);
            }
        },
        CSTaskGroupIndex::ChrIns_PreBehaviorSafe,
    ));

    info!(
        "Registered Steam Controller tasks on CSTaskGroupIndex::GameFlowStep and ChrIns_PreBehaviorSafe"
    );
}

/// One `GameFlowStep` frame, as its sequence of steps. Their order is what makes the frame
/// correct:
///
/// - Reads come before the mod's writes. The loadout is read, then every pad poll happens in
///   `read_pad`, then the state machine decides; no button is pressed or released and no slot
///   is selected before that. Two things write earlier: the settings panel's mouse block
///   (`SettingsCursor::sync`), and the Diagnostics test hardswap, whose changes to the
///   armaments are read again before the pad is polled.
/// - An action's button press and its slot write land on the same frame (`cast_spell`,
///   `use_item`, `step_heavy_slot2`), so the game acts on the slot the press was meant for.
/// - Each later controller is told what the earlier ones did on this frame and stands down:
///   the R2 -> Slot 2 intercept for a trackpad cast, the slot locks for either cast or an item
///   use.
fn step_game_frame(shared: &SharedState, local: &mut GameTickState) {
    let frame = local.begin_frame(shared);
    local.settings_cursor.sync(frame.settings_open);
    // SAFETY: the frame's only `Game`, dropped when this `GameFlowStep` task run returns. The
    // cursor sync above has released the pad manager, and only owned data leaves the frame.
    let Some(mut game) = (unsafe { Game::acquire() }) else {
        return local.idle_frame(frame);
    };
    let cfg = &frame.cfg;

    // The loadout, and the Diagnostics panel's queued test action on top of it.
    let manual_test = lock(&shared.manual_test).take();
    let hardswaps_assigned = cfg.state.has_category(PadCategory::Hardswaps);
    let want_weapons = frame.settings_open
        || hardswaps_assigned
        || matches!(manual_test, Some(ManualTest::Hardswap { .. }));
    let mut loadout = read_loadout(&frame, &game, want_weapons);
    let pulse = |target| Some(ManualPulse::new(target, cfg.state.min_cast_pulse_frames));
    match manual_test {
        Some(ManualTest::Hardswap {
            gaitem_handle,
            is_right_hand,
        }) => {
            local.manual_hardswap(
                &frame,
                &mut game,
                &mut loadout,
                gaitem_handle,
                is_right_hand,
            );
        }
        Some(ManualTest::Cast(idx)) => local.manual_pulse = pulse(PadActionTarget::Spell(idx)),
        Some(ManualTest::UseItem(idx)) => {
            local.manual_pulse = pulse(PadActionTarget::Consumable(idx));
        }
        None => {}
    }

    // Every pad poll of the frame.
    let arms = &loadout.arms;
    let cast_buttons = active_cast_buttons(loadout.stance, arms.right_catalyst, arms.left_catalyst);
    let resolve_vidx = frame.settings_open || !local.logged_vidx;
    let pad = read_pad(&frame, game.pad(), cast_buttons, resolve_vidx);
    local.log_vidx_once(pad.vidx);

    // The decision: this frame's wheels, and the state machine's action on them.
    let heavy_button = loadout.spells.get(1).and_then(|slot2| {
        let (right, left) = (arms.right_catalyst, arms.left_catalyst);
        resolve_heavy_slot2_cast_button(loadout.stance, right, left, slot2.school)
    });
    // Reserve Slot 2 off the trackpad wheel only while R2 can actually cast it with the
    // currently active pure catalyst; otherwise keep Slot 2 reachable on the wheel.
    let slot2_reserved = cfg.state.catalyst_heavy_casts_slot2 && heavy_button.is_some();
    // The one wheel plan of this tick: the state machine resolves the pads against it and the
    // overlay draws it from the HUD snapshot.
    let counts = WheelCounts {
        spells: loadout.spells.len(),
        consumables: loadout.consumables.len(),
        weapons: arms.weapons.len(),
    };
    let wheels = plan_wheels(&cfg.state, counts, slot2_reserved);
    let fallback_active = PerPad::from_fn(|side| {
        !cfg.state.assignments()[side].is_disabled()
            && cfg.state.fallbacks()[side] != PadFallback::None
            && !is_pad_wheel_available(
                wheels[side].as_ref(),
                loadout.stance,
                loadout.arms.right_catalyst,
                loadout.arms.left_catalyst,
                local.equip_gear_fn.is_some(),
                |idx| loadout.spells.get(idx).map(|s| s.school),
            )
    });
    for side in PadSide::BOTH {
        if fallback_active[side] {
            local.last_touch[side] = None;
        }
    }
    let sm_wheels = PerPad::from_fn(|side| {
        if fallback_active[side] {
            None
        } else {
            wheels[side].clone()
        }
    });
    let charge_telemetry = read_charge_telemetry(game.player, loadout.current_fp);
    let step = StepInput {
        samples: &local.hid_samples,
        cfg: &cfg.state,
        wheels: &sm_wheels,
        actions_enabled: pad.actions_enabled,
        dt_ms: frame.dt_ms,
        charge_telemetry: Some(charge_telemetry),
    };
    let sm_intent = local.sm.step(step, |idx| {
        loadout
            .spells
            .get(idx)
            .is_some_and(|s| s.chargeable && s.has_enough_fp)
    });
    let fallback_enabled = (pad.allow_polling || game.menu_allow_polling()) && !frame.settings_open;
    let fallback_action = local.fallback.step(PadFallbackInput {
        samples: &local.hid_samples,
        cfg: &cfg.state,
        fallback_active,
        actions_enabled: fallback_enabled,
        dt_ms: frame.dt_ms,
    });
    // The state machine's action, else a running manual test pulse; the flag tells which.
    let action = sm_intent.map(|intent| (intent, true)).or_else(|| {
        ManualPulse::next_frame(&mut local.manual_pulse, pad.allow_polling)
            .map(|intent| (intent, false))
    });

    // The writes: the action first, then each controller knowing what ran before it.
    let spell_wheel_active = has_active_wheel_category(&sm_wheels, PadCategory::Spells);
    let consumable_wheel_active = has_active_wheel_category(&sm_wheels, PadCategory::Consumables);
    let acted = local.dispatch(&frame, &mut game, &mut loadout, action);
    let pad_cast = acted.cast_injected;
    let r2_cast = local.step_heavy_slot2(
        &frame,
        &mut game,
        &loadout,
        &pad,
        heavy_button,
        pad_cast,
        spell_wheel_active,
    );
    let cast_active = pad_cast || r2_cast;
    local.step_slot_locks(
        &frame,
        &mut game,
        &loadout,
        &pad,
        cast_active,
        acted.item_injected,
        spell_wheel_active,
        consumable_wheel_active,
    );
    if let Some((side, event)) = select_frame_haptic(FrameHapticInput {
        intent: sm_intent,
        cast_succeeded: acted.sm_succeeded,
        cast_blocked: acted.sm_blocked,
        primary_pad: cfg.state.priority_pad(),
        fallback_dpad_pressed: fallback_action.dpad_pressed,
        zone_crossed: PerPad::from_fn(|side| local.sm.pads[side].zone_crossed),
        haptics_enabled: cfg.haptics_enabled,
        hover_ticks_enabled: cfg.haptic_hover_ticks,
    }) {
        shared.send_haptic(side, event, cfg.haptic_strength, Some(local.hid_generation));
    }
    inject_fallback(&mut game, fallback_action, pad.allow_polling);
    let sprint_state =
        local.step_sprint(&frame, &mut game, &pad, fallback_action.left_stick_moving());

    // The HUD: the slots as the writes above left them.
    let equipment = &game.data.equipment;
    let player = PlayerHud {
        current_fp: loadout.current_fp,
        max_fp: loadout.max_fp,
        unlocked_magic_slots: loadout.unlocked_magic_slots,
        active_raw_slot: equipment.equip_magic_data.selected_slot,
        active_quick_raw_slot: equipment.equip_item_data.selected_quick_slot,
        attuned_spells: loadout.spells,
        equipped_consumables: loadout.consumables,
        hardswap_weapons: loadout.arms.weapons,
        pad_states: local.sm.pads,
        charge_locked_pad: local.sm.charge_locked_pad(),
        last_touch: local.last_touch,
        fallback_active,
        slot2_reserved,
        active: acted.active,
        hardswap_lockout: hardswaps_assigned
            .then(|| hardswap_lockout_reason(game.player))
            .flatten(),
        active_cast_charge_locked: acted.charge_locked,
        charge_progress: local.sm.active_charge_progress(),
        allow_polling: pad.allow_polling,
        stance: loadout.stance,
        right_weapon_id: loadout.arms.right_weapon_id,
        left_weapon_id: loadout.arms.left_weapon_id,
        right_catalyst: loadout.arms.right_catalyst,
        left_catalyst: loadout.arms.left_catalyst,
        vidx: pad.vidx,
        sprint_state,
        last_action_summary: local.last_action_summary.clone(),
    };
    local.publish_hud(frame, wheels, Some(player));
}

/// Reads live cast animation and FP telemetry for dynamic Stage 2 charge completion.
fn read_charge_telemetry(player: &PlayerIns, current_fp: u32) -> ChargeAnimSnapshot {
    let modules = &*player.chr_ins.modules;
    let tae_mod = &*modules.time_act;
    let idx = (tae_mod.read_idx as usize) % tae_mod.anim_queue.len();
    let cur_anim = &tae_mod.anim_queue[idx];
    let cancels = modules.action_request.tae_cancels;
    ChargeAnimSnapshot {
        current_fp,
        anim_id: cur_anim.anim_id,
        play_time: cur_anim.play_time,
        anim_length: cur_anim.anim_length,
        stay_state: modules.action_flag.animation_action_flags.stay_state(),
        recovery_cancel_open: cancels.action_general()
            || cancels.rh_attack()
            || cancels.slot_switch()
            || cancels.movement_cancel(),
    }
}

/// Reads the player's FP and loadout: stance and armaments, Quick Items and attuned spells. The
/// Hardswaps pool is only read when `want_weapons`.
fn read_loadout(frame: &Frame<'_>, game: &Game, want_weapons: bool) -> Loadout {
    let data = &*game.data;
    let hands = &data.equipment.chr_asm.equipment;
    let right_slot = hands.active_right_weapon_slot();
    let left_slot = hands.active_left_weapon_slot();
    let goods_names = frame.goods_names;
    Loadout {
        current_fp: data.current_fp,
        max_fp: data.current_max_fp,
        unlocked_magic_slots: data.effective_unlocked_magic_slots,
        stance: match hands.arm_style {
            ChrAsmArmStyle::RightBothHands => WeaponStance::TwoHandRight,
            ChrAsmArmStyle::LeftBothHands => WeaponStance::TwoHandLeft,
            ChrAsmArmStyle::OneHanded | ChrAsmArmStyle::EmptyHanded => WeaponStance::OneHanded,
        },
        right_slot,
        left_slot,
        arms: read_armaments(frame, game, right_slot, left_slot, want_weapons),
        consumables: extract_equipped_consumables(
            &data.equipment,
            game.params,
            data.current_fp,
            goods_names,
            &frame.cfg.custom_item_names,
        ),
        spells: extract_attuned_spells(
            &data.equipment,
            game.params,
            data.current_fp,
            goods_names,
            &frame.cfg.custom_spell_names,
        ),
    }
}

/// Reads the weapon in each hand's active slot, what it can cast and, when `want_weapons`, the
/// Hardswaps pool.
fn read_armaments(
    frame: &Frame<'_>,
    game: &Game,
    right_slot: ChrAsmSlot,
    left_slot: ChrAsmSlot,
    want_weapons: bool,
) -> Armaments {
    let equipment = &game.data.equipment;
    let right_weapon_id = equipment.chr_asm.equipment_param_ids[right_slot as usize];
    let left_weapon_id = equipment.chr_asm.equipment_param_ids[left_slot as usize];
    Armaments {
        right_weapon_id,
        left_weapon_id,
        right_catalyst: inspect_catalyst(game.params, right_weapon_id),
        left_catalyst: inspect_catalyst(game.params, left_weapon_id),
        weapons: if want_weapons {
            extract_hardswap_weapons(
                equipment,
                game.params,
                right_slot,
                left_slot,
                frame.weapon_names,
                &frame.cfg.custom_weapon_names,
            )
        } else {
            Vec::new()
        },
    }
}

fn extract_attuned_spells(
    equipment: &EquipGameData,
    solo_param: Option<&SoloParamRepository>,
    current_fp: u32,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> Vec<AttunedSpellInfo> {
    let raw_ids: [i32; 14] =
        std::array::from_fn(|i| equipment.equip_magic_data.entries[i].param_id);
    // Skip `-1` empty and multi-slot continuation holes so every zone maps to a real spell.
    raw_ids
        .into_iter()
        .enumerate()
        .filter(|&(_, param_id)| param_id > 0)
        .enumerate()
        .map(|(compact_index, (raw_slot_index, param_id))| {
            let param = solo_param.and_then(|sp| sp.get::<Magic>(param_id as u32));
            // Elden Ring stores active spell menu icon IDs (`06000..`) on the matching
            // `EquipParamGoods` row (same row ID as `Magic`); `Magic::icon_id` holds legacy data.
            let icon_id = solo_param
                .and_then(|sp| sp.get::<EquipParamGoods>(param_id as u32))
                .map(|g| g.icon_id())
                .filter(|&id| id != u16::MAX)
                .or_else(|| {
                    param
                        .map(|p| p.icon_id())
                        .filter(|&id| id >= 0)
                        .map(|id| id as u16)
                });
            let fp_cost = param.map(|p| p.mp()).unwrap_or(0);
            let chargeable = param.is_some_and(|p| p.mp_charge() > 0);
            let school = param
                .map(|p| SpellSchool::from_ez_state_behavior_type(p.ez_state_behavior_type()))
                .unwrap_or(SpellSchool::Other);
            let name = lookup_spell_name(param_id, fmg_names, custom_names);

            AttunedSpellInfo {
                compact_index,
                raw_slot_index,
                icon_id,
                name,
                school,
                fp_cost,
                chargeable,
                has_enough_fp: has_enough_fp(fp_cost, current_fp),
            }
        })
        .collect()
}

fn extract_equipped_consumables(
    equipment: &EquipGameData,
    solo_param: Option<&SoloParamRepository>,
    current_fp: u32,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> Vec<EquippedConsumableInfo> {
    let raw_quick_ids: [Option<u32>; 10] = std::array::from_fn(|i| {
        equipment.equipment_entries.quick_tems[i]
            .as_valid()
            .filter(|id| id.category() == ItemCategory::Goods)
            .map(|id| id.param_id())
    });
    let items_data = &equipment.equip_inventory_data.items_data;

    // Skip empty belt slots but keep equipped items at `0` quantity, so trackpad muscle memory
    // never shifts mid-combat.
    raw_quick_ids
        .into_iter()
        .enumerate()
        .filter_map(|(raw_slot_index, id)| Some((raw_slot_index, id.filter(|&id| id > 0)?)))
        .enumerate()
        .map(|(compact_index, (raw_slot_index, param_id))| {
            let quick_slot = &equipment.equip_item_data.quick_slots[raw_slot_index];
            let matches_goods = |entry: &eldenring::cs::EquipInventoryDataListEntry| {
                entry.item_id.category() == ItemCategory::Goods
                    && entry.item_id.param_id() == param_id
            };
            // Prefer O(1) direct inventory slot lookup; fall back to bounded slice scans rather
            // than `InventoryItemsData::get_entry` (whose hash-chain walker has no cycle guard).
            let raw_quantity = u32::try_from(quick_slot.index)
                .ok()
                .and_then(|inv_slot| items_data.entry_at_slot(inv_slot))
                .and_then(|entry| entry.as_option())
                .filter(|entry| matches_goods(entry))
                .map(|entry| entry.quantity)
                .or_else(|| {
                    items_data
                        .normal_entries()
                        .iter()
                        .chain(items_data.current_key_entries().iter())
                        .filter_map(|e| e.as_option())
                        .find(|entry| matches_goods(entry))
                        .map(|entry| entry.quantity)
                })
                .unwrap_or(0);

            let param = solo_param.and_then(|sp| sp.get::<EquipParamGoods>(param_id));
            let icon_id = param.map(|p| p.icon_id()).filter(|&id| id != u16::MAX);
            let fp_cost = param.map(|p| p.consume_mp()).unwrap_or(0);
            let usage = match param {
                Some(p) => classify_goods_state(
                    p.is_consume(),
                    p.is_supple_item(),
                    p.is_full_supple_item(),
                    p.supple_type(),
                    p.max_num(),
                    raw_quantity,
                    fp_cost,
                    current_fp,
                ),
                None => classify_goods_state(
                    true,
                    false,
                    false,
                    0,
                    UNKNOWN_GOODS_MAX_NUM,
                    raw_quantity,
                    0,
                    current_fp,
                ),
            };
            let name = lookup_item_name(param_id, fmg_names, custom_names);

            EquippedConsumableInfo {
                compact_index,
                raw_slot_index,
                param_id,
                icon_id,
                name,
                quantity: usage.effective_quantity,
                fp_cost,
                is_consumable: usage.is_consumable,
                has_enough_fp: usage.has_enough_fp,
                can_use: usage.can_use,
            }
        })
        .collect()
}

fn extract_hardswap_weapons(
    equipment: &EquipGameData,
    solo_param: Option<&SoloParamRepository>,
    active_right_slot: ChrAsmSlot,
    active_left_slot: ChrAsmSlot,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> Vec<HardswapWeaponInfo> {
    let items_data = &equipment.equip_inventory_data.items_data;
    let key_cap = items_data.key_items_capacity;
    let mut candidates = Vec::new();

    for (idx, raw_entry) in items_data.normal_entries().iter().enumerate() {
        let Some(entry) = raw_entry.as_option() else {
            continue;
        };
        if entry.item_id.category() != ItemCategory::Weapon {
            continue;
        }
        let param_id = entry.item_id.param_id();
        if param_id == 0 || unupgraded_id(param_id) == UNARMED_WEAPON_PARAM_ID {
            continue;
        }

        // Filter strictly to hand-equippable Armaments (melee, staves, seals, shields, bows,
        // crossbows, torches), excluding arrows and bolts which share `ItemCategory::Weapon`.
        if let Some(sp) = solo_param {
            let Some(wep) = weapon_row(sp, param_id) else {
                continue;
            };
            if (!wep.right_hand_equipable() && !wep.left_hand_equipable())
                || wep.arrow_slot_equipable()
                || wep.bolt_slot_equipable()
            {
                continue;
            }
        }

        candidates.push(WeaponInventoryCandidate {
            inventory_slot: key_cap.saturating_add(idx as u32),
            gaitem_handle: entry.gaitem_handle.0,
            item_id: entry.item_id.into_inner(),
            sort_id: entry.sort_id,
        });
    }

    let selected = select_hardswap_weapons(candidates);
    let active_rh_handle = equipment.chr_asm.gaitem_handles[active_right_slot].0;
    let active_lh_handle = equipment.chr_asm.gaitem_handles[active_left_slot].0;

    selected
        .into_iter()
        .enumerate()
        .map(|(compact_index, cand)| {
            let param_id = cand.param_id();
            let icon_id = solo_param
                .and_then(|sp| weapon_row(sp, param_id))
                .map(|w| w.icon_id())
                .filter(|&id| id != u16::MAX);
            let name = lookup_weapon_name(param_id, fmg_names, custom_names);
            let equipped_slot = ARMAMENT_SLOTS
                .into_iter()
                .find(|&s| equipment.chr_asm.gaitem_handles[s].0 == cand.gaitem_handle)
                .map(|s| s as u32);

            HardswapWeaponInfo {
                compact_index,
                inventory_slot: cand.inventory_slot,
                gaitem_handle: cand.gaitem_handle,
                sort_id: cand.sort_id,
                icon_id,
                name,
                upgrade_level: weapon_upgrade_level(param_id),
                equipped_right_active: cand.gaitem_handle != 0
                    && cand.gaitem_handle == active_rh_handle,
                equipped_left_active: cand.gaitem_handle != 0
                    && cand.gaitem_handle == active_lh_handle,
                equipped_slot,
            }
        })
        .collect()
}

fn inspect_catalyst(
    solo_param: Option<&SoloParamRepository>,
    raw_weapon_id: i32,
) -> CatalystCapabilities {
    if raw_weapon_id <= 0 {
        return CatalystCapabilities::default();
    }
    let Some(sp) = solo_param else {
        return CatalystCapabilities::default();
    };
    let Some(wep) = weapon_row(sp, raw_weapon_id as u32) else {
        return CatalystCapabilities::default();
    };
    CatalystCapabilities::from_weapon_param(
        wep.enable_magic(),
        wep.enable_miracle(),
        wep.is_weapon_catalyst(),
        wep.wep_type(),
    )
}

fn cast_button_to_user_input_key(button: CastButton) -> UserInputKey {
    match button {
        CastButton::RightLight => UserInputKey::Attack,
        CastButton::RightHeavy => UserInputKey::StrongAttack,
        CastButton::LeftLight => UserInputKey::Guard,
        CastButton::LeftSkill => UserInputKey::Skill,
    }
}

/// Injects fallback Left Stick, Right Stick, and D-pad outputs onto the active game pads for this
/// frame (sticks on `CSInGamePad` while gameplay is polling; D-pad on both `CSInGamePad` and
/// `CSMenuViewerPad` so weapon switching, HUD spell/item cycling, pouch, and menus all work).
fn inject_fallback(game: &mut Game, action: PadFallbackAction, in_game_polling: bool) {
    if in_game_polling {
        let [lx, ly] = action.left_stick;
        if ly > 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveForwards, ly);
        } else if ly < 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveBackwards, -ly);
        }
        if lx > 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveRight, lx);
        } else if lx < 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveLeft, -lx);
        }

        let [rx, ry] = action.right_stick;
        if ry > 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveCameraUp, ry);
        } else if ry < 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveCameraDown, -ry);
        }
        if rx > 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveCameraRight, rx);
        } else if rx < 0.0 {
            let _ = game.inject_analog(UserInputKey::MoveCameraLeft, -rx);
        }
    }

    let mut inject_dpad =
        |keys: DPadRawKeys, held: bool, tap: bool, repeat: bool, long_hold: bool| {
            if held {
                game.inject_raw_dpad(keys.held);
            }
            if tap {
                game.inject_raw_dpad(keys.tap);
                game.inject_raw_dpad(keys.menu_edge);
            }
            if repeat {
                game.inject_raw_dpad(keys.menu_repeat);
            }
            if long_hold && let Some(hold_key) = keys.long_hold {
                game.inject_raw_dpad(hold_key);
            }
        };
    inject_dpad(
        DPAD_UP_KEYS,
        action.dpad_up,
        action.dpad_tap.up,
        action.dpad_repeat.up,
        action.dpad_long_hold.up,
    );
    inject_dpad(
        DPAD_DOWN_KEYS,
        action.dpad_down,
        action.dpad_tap.down,
        action.dpad_repeat.down,
        action.dpad_long_hold.down,
    );
    inject_dpad(
        DPAD_LEFT_KEYS,
        action.dpad_left,
        action.dpad_tap.left,
        action.dpad_repeat.left,
        action.dpad_long_hold.left,
    );
    inject_dpad(
        DPAD_RIGHT_KEYS,
        action.dpad_right,
        action.dpad_tap.right,
        action.dpad_repeat.right,
        action.dpad_long_hold.right,
    );
}

/// What the in-game pad reported at the start of the frame's input handling, before the mod
/// presses or clears anything. `Default` is "no pad": the window is in the background or the
/// game has no in-game pad.
#[derive(Default)]
struct PadReadout {
    /// The game is polling the pad (false in cutscenes and loading screens; the pause menu does
    /// not stop it).
    allow_polling: bool,
    /// `allow_polling` with the settings panel closed: the state machine and sprint may act.
    actions_enabled: bool,
    /// `actions_enabled` with a Steam Controller connected: the slot locks and the R2 -> Slot 2
    /// intercept may act. Without one the mod is inert: they reset and leave `selected_slot`,
    /// `selected_quick_slot` and `R2` to the game (the same passthrough rule as sprint).
    /// Injection is per frame, so nothing stays held.
    slot_control: bool,
    /// A button that casts with a currently active catalyst is held.
    cast_held: bool,
    strong_attack: bool,
    use_item_held: bool,
    /// Split Sprint / Dodge only: the dodge button is physically held, even in a menu.
    face_dodge_held: bool,
    /// Toggle Sprint only.
    crouch_pressed: bool,
    /// Split Sprint / Dodge only: a movement input is held.
    moving: bool,
    vidx: InputIndices,
}

/// Polls everything the frame needs from the in-game pad. `cast_buttons` are the buttons that
/// cast with the active catalysts; `resolve_vidx` asks for the Diagnostics indices.
fn read_pad(
    frame: &Frame<'_>,
    pad: Option<&CSInGamePad>,
    cast_buttons: [Option<CastButton>; 2],
    resolve_vidx: bool,
) -> PadReadout {
    let Some(pad) = pad else {
        return PadReadout::default();
    };
    let cfg = &frame.cfg;
    let held = |key| pad.poll_digital_input(key);
    let vidx = |key| {
        resolve_vidx
            .then(|| resolve_digital_vidx(pad, key))
            .flatten()
    };
    let actions_enabled = pad.allow_polling && !frame.settings_open;
    PadReadout {
        allow_polling: pad.allow_polling,
        actions_enabled,
        slot_control: frame.input.connected && actions_enabled,
        cast_held: cast_buttons
            .into_iter()
            .flatten()
            .any(|btn| held(cast_button_to_user_input_key(btn))),
        strong_attack: held(UserInputKey::StrongAttack),
        use_item_held: held(UserInputKey::UseItem),
        face_dodge_held: cfg.split_sprint_dodge
            && poll_raw_digital_key(pad, UserInputKey::Backstep),
        crouch_pressed: cfg.split_sprint_dodge && cfg.toggle_sprint && held(UserInputKey::Crouch),
        moving: cfg.split_sprint_dodge
            && (held(UserInputKey::MoveForwards)
                || held(UserInputKey::MoveBackwards)
                || held(UserInputKey::MoveLeft)
                || held(UserInputKey::MoveRight)),
        vidx: InputIndices {
            attack: vidx(UserInputKey::Attack),
            strong_attack: vidx(UserInputKey::StrongAttack),
            guard: vidx(UserInputKey::Guard),
            skill: vidx(UserInputKey::Skill),
            use_item: vidx(UserInputKey::UseItem),
            backstep: vidx(UserInputKey::Backstep),
        },
    }
}
