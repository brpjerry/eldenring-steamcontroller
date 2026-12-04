//! Game-thread integration with Elden Ring via `fromsoftware-rs`.
//!
//! Runs once per frame at `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep`
//! and before `InGameStep` / `ChrIns_PreBehavior`), so spell-slot changes and injected
//! virtual cast button presses are processed natively by the engine on the same frame.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eldenring::cs::{
    CSInGamePad, CSMenuManImp, CSMouseMan, CSPad, CSTaskGroupIndex, CSTaskImp, ChrAsmArmStyle,
    ChrAsmSlot, EquipGameData, EquipParamGoods, EquipParamWeapon, GaitemHandle, GameDataMan,
    ItemCategory, LadderState, Magic, SoloParamRepository, UserInputKey, WorldChrMan,
};
use eldenring::fd4::{FD4PadManager, FD4TaskData, InputType};
use er_sc_core::{
    CastAction, CastButton, CastStateMachine, CatalystCapabilities, FrameHapticInput,
    HeavySlot2Controller, HeavySlot2Input, MAX_HARDSWAP_WEAPONS, PadActionTarget, PadCategory,
    PadSide, Slot1LockController, Slot1LockInput, SprintDodgeAction, SprintDodgeController,
    SprintDodgeInput, SprintState, TouchpadState, WeaponInventoryCandidate, WeaponStance, active_cast_buttons,
    resolve_cast_button, resolve_heavy_slot2_cast_button, select_frame_haptic, select_recent_weapons,
};
use fromsoftware_shared::{FromStatic, SharedTaskImpExt};
use tracing::{debug, info, warn};

use crate::config::ModConfig;
use crate::items::{EquippedConsumableInfo, classify_goods_state, lookup_item_name};
use crate::spells::{AttunedSpellInfo, SpellSchool, lookup_spell_name};
use crate::state::{DiagnosticsInfo, SharedState};
use crate::weapons::runtime::{
    ARMAMENT_SLOTS, EquipGearFn, HardswapOutcome, execute_hardswap, hardswap_lockout_reason,
    resolve_equip_gear_fn,
};
use crate::weapons::{
    HardswapWeaponInfo, UNARMED_WEAPON_PARAM_ID, lookup_weapon_name, weapon_upgrade_level,
};

/// `CSRideNode::ride_state` value while actively riding Torrent (`0 = none`, `3 = getting on`,
/// `5 = riding`, `7 = dismounting`); checked alongside `ride.is_mounted` during transitions.
const RIDE_STATE_RIDING: u32 = 5;

struct GameTickState {
    sm: CastStateMachine,
    slot1_lock: Slot1LockController,
    quick_slot1_lock: Slot1LockController,
    heavy_slot2: HeavySlot2Controller,
    sprint_dodge: SprintDodgeController,
    /// `LiveHidState::owner_generation` as of the previous frame (`LiveHidState::frame_input`).
    hid_generation: u64,
    last_frame_at: Option<Instant>,
    last_left_touch: Option<Instant>,
    last_right_touch: Option<Instant>,
    left_peak_pressure: f32,
    right_peak_pressure: f32,
    manual_pulse_remaining: u8,
    manual_pulse_target: Option<PadActionTarget>,
    manual_pulse_first: bool,
    last_cast_summary: String,
    logged_vidx: bool,
    equip_gear_resolved: bool,
    equip_gear_fn: Option<EquipGearFn>,
    hardswap_status: String,
    saved_show_cursor: Option<bool>,
    saved_disable_mouse_cursor: Option<bool>,
}

impl Default for GameTickState {
    fn default() -> Self {
        Self {
            sm: CastStateMachine::new(),
            slot1_lock: Slot1LockController::new(),
            quick_slot1_lock: Slot1LockController::new(),
            heavy_slot2: HeavySlot2Controller::new(),
            sprint_dodge: SprintDodgeController::new(),
            hid_generation: 0,
            last_frame_at: None,
            last_left_touch: None,
            last_right_touch: None,
            left_peak_pressure: 0.0,
            right_peak_pressure: 0.0,
            manual_pulse_remaining: 0,
            manual_pulse_target: None,
            manual_pulse_first: false,
            last_cast_summary: "None yet".to_string(),
            logged_vidx: false,
            equip_gear_resolved: false,
            equip_gear_fn: None,
            hardswap_status: "Pending AOB scan...".to_string(),
            saved_show_cursor: None,
            saved_disable_mouse_cursor: None,
        }
    }
}

/// Registers the recurring game-thread spell-casting, sprint/dodge & HUD-snapshot tasks.
pub fn register_game_task(cs_task: &CSTaskImp, shared: Arc<SharedState>) {
    let tick_state = Mutex::new(GameTickState::default());
    let shared_main = shared.clone();

    // Dropping a `RecurringTaskHandle` cancels its task, so both handles are leaked: the tasks
    // must run for the life of the process.
    std::mem::forget(cs_task.run_recurring(
        move |_: &FD4TaskData| {
            let Ok(mut local) = tick_state.lock() else {
                return;
            };
            step_game_frame(&shared_main, &mut local);
        },
        CSTaskGroupIndex::GameFlowStep,
    ));

    std::mem::forget(cs_task.run_recurring(
        move |_: &FD4TaskData| {
            let dash = shared.sprint_dash_active.load(Ordering::Acquire);
            let suppress_sp = shared.sprint_suppress_sp_move.load(Ordering::Acquire);
            if !dash && !suppress_sp {
                return;
            }
            if let Ok(world_chr) = unsafe { WorldChrMan::instance_mut() }
                && let Some(player) = world_chr.main_player.as_deref_mut()
            {
                let req = &mut *player.chr_ins.modules.action_request;
                if dash {
                    req.movement_request_flags.set_dash(true);
                }
                if suppress_sp {
                    req.new_action_presses.set_sp_move(false);
                    req.new_action_presses.set_backstep(false);
                    req.new_action_presses.set_rolling(false);
                }
            }
        },
        CSTaskGroupIndex::ChrIns_PreBehaviorSafe,
    ));

    info!(
        "Registered Steam Controller tasks on CSTaskGroupIndex::GameFlowStep and ChrIns_PreBehaviorSafe"
    );
}

fn step_game_frame(shared: &SharedState, local: &mut GameTickState) {
    let cfg: ModConfig = shared
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let now = Instant::now();
    // A frame after an ownership change reads as disconnected, so the disconnect handling
    // below resets every controller before the new owner's samples are stepped.
    let (
        input,
        hid_attached,
        hid_backend,
        hid_open_devices,
        hid_reports_rx,
        hid_last_report_id,
        hid_last_error,
        hid_haptics_ok,
        hid_haptics_status,
    ) = match shared.hid.lock() {
        Ok(h) => (
            h.frame_input(now, &mut local.hid_generation),
            h.open_device_count > 0,
            h.backend.clone(),
            h.open_device_count,
            h.total_reports,
            h.last_report_id,
            h.last_error.clone(),
            h.haptics_ok,
            h.haptics_status.clone(),
        ),
        Err(_) => (
            TouchpadState::default(),
            false,
            "Lock error".to_string(),
            0,
            0,
            None,
            None,
            false,
            "Lock error".to_string(),
        ),
    };

    let dt_ms = local
        .last_frame_at
        .map_or(1000.0 / 60.0, |t| now.duration_since(t).as_secs_f32() * 1000.0);
    local.last_frame_at = Some(now);

    if shared.reset_peak_pressure.swap(false, Ordering::AcqRel) {
        local.left_peak_pressure = 0.0;
        local.right_peak_pressure = 0.0;
    }

    if input.connected {
        if input.left.touched {
            local.last_left_touch = Some(now);
            local.left_peak_pressure = local.left_peak_pressure.max(input.left.pressure);
        }
        if input.right.touched {
            local.last_right_touch = Some(now);
            local.right_peak_pressure = local.right_peak_pressure.max(input.right.pressure);
        }
    }

    if !local.equip_gear_resolved {
        local.equip_gear_resolved = true;
        match resolve_equip_gear_fn() {
            Ok(func) => {
                local.equip_gear_fn = Some(func);
                local.hardswap_status = "Ready (EquipGear resolved)".to_string();
            }
            Err(err) => {
                warn!(error = %err, "Failed to resolve EquipGear AOB; Hardswaps disabled");
                local.equip_gear_fn = None;
                local.hardswap_status = format!("Disabled ({err})");
            }
        }
    }

    let settings_open = shared.settings_open.load(Ordering::Acquire);
    sync_settings_cursor_and_mouse_block(settings_open, local);

    let main_player = unsafe { WorldChrMan::instance() }
        .ok()
        .and_then(|w| w.main_player.as_deref());

    // No player, or no `GameDataMan` yet: both take the same idle reset so the sprint flags read
    // by the `ChrIns_PreBehaviorSafe` task and the HUD snapshot never keep stale in-game values.
    let game_data_man = unsafe { GameDataMan::instance_mut() }.ok();
    let (Some(player_ins), Some(game_data_man)) = (main_player, game_data_man) else {
        let _ = local
            .sm
            .step_with_timing(&input, &cfg.state, 0, false, dt_ms, |_| false);
        local.slot1_lock.reset();
        local.quick_slot1_lock.reset();
        local.heavy_slot2.reset();
        local.sprint_dodge.reset();
        shared.sprint_dash_active.store(false, Ordering::Release);
        shared
            .sprint_suppress_sp_move
            .store(false, Ordering::Release);
        local.last_left_touch = None;
        local.last_right_touch = None;
        local.manual_pulse_remaining = 0;
        local.manual_pulse_target = None;
        local.manual_pulse_first = false;
        local.last_cast_summary = "None yet".to_string();
        if let Ok(mut manual) = shared.manual_test_cast.lock() {
            *manual = None;
        }
        if let Ok(mut manual_item) = shared.manual_test_item.lock() {
            *manual_item = None;
        }
        if let Ok(mut manual_hs) = shared.manual_test_hardswap.lock() {
            *manual_hs = None;
        }
        if let Ok(mut hud) = shared.hud.lock() {
            *hud = Default::default();
            hud.hid_attached = hid_attached;
            hud.controller_connected = input.connected;
            hud.left_sample = input.left;
            hud.right_sample = input.right;
            hud.left_peak_pressure = local.left_peak_pressure;
            hud.right_peak_pressure = local.right_peak_pressure;
            hud.diag.hid_backend = hid_backend;
            hud.diag.hid_open_devices = hid_open_devices;
            hud.diag.hid_reports_rx = hid_reports_rx;
            hud.diag.hid_last_report_id = hid_last_report_id;
            hud.diag.hid_last_error = hid_last_error;
            hud.diag.hid_haptics_ok = hid_haptics_ok;
            hud.diag.hid_haptics_status = hid_haptics_status;
            hud.diag.goods_names_loaded = shared
                .goods_names
                .try_read()
                .map(|g| g.len())
                .unwrap_or(0);
            hud.diag.weapon_names_loaded = shared
                .weapon_names
                .try_read()
                .map(|w| w.len())
                .unwrap_or(0);
            hud.diag.hardswap_ready = local.equip_gear_fn.is_some();
            hud.diag.hardswap_status = local.hardswap_status.clone();
            hud.diag.back_paddles = input.back_paddles;
            hud.diag.raw_buttons = input.raw_buttons;
            hud.diag.sprint_state = SprintState::Idle;
        }
        return;
    };
    let player_data = &mut *game_data_man.main_player_game_data;
    let current_fp = player_data.current_fp;
    let max_fp = player_data.current_max_fp;
    let unlocked_slots = player_data.effective_unlocked_magic_slots;

    let solo_param = unsafe { SoloParamRepository::instance() }.ok();

    let chr_asm = &player_data.equipment.chr_asm;
    let stance = match chr_asm.equipment.arm_style {
        ChrAsmArmStyle::RightBothHands => WeaponStance::TwoHandRight,
        ChrAsmArmStyle::LeftBothHands => WeaponStance::TwoHandLeft,
        ChrAsmArmStyle::OneHanded | ChrAsmArmStyle::EmptyHanded => WeaponStance::OneHanded,
    };
    let right_slot = chr_asm.equipment.active_right_weapon_slot();
    let left_slot = chr_asm.equipment.active_left_weapon_slot();
    let mut right_weapon_id = chr_asm.equipment_param_ids[right_slot as usize];
    let mut left_weapon_id = chr_asm.equipment_param_ids[left_slot as usize];

    let mut right_catalyst = inspect_catalyst(solo_param, right_weapon_id);
    let mut left_catalyst = inspect_catalyst(solo_param, left_weapon_id);

    let (equipped_consumables, goods_names_loaded) = {
        let goods_guard = shared.goods_names.try_read().ok();
        let empty_names = BTreeMap::new();
        let goods_names = goods_guard.as_deref().unwrap_or(&empty_names);
        let items = extract_equipped_consumables(
            &player_data.equipment,
            solo_param,
            current_fp,
            goods_names,
            &cfg.custom_item_names,
        );
        (items, goods_names.len())
    };

    let pending_manual_hs = shared
        .manual_test_hardswap
        .lock()
        .ok()
        .and_then(|mut m| m.take());

    let hardswaps_assigned = cfg.state.has_category(PadCategory::Hardswaps);
    let (mut recent_weapons, weapon_names_loaded) = {
        let weapon_guard = shared.weapon_names.try_read().ok();
        let empty_names = BTreeMap::new();
        let weapon_names = weapon_guard.as_deref().unwrap_or(&empty_names);
        let weapons = if settings_open || hardswaps_assigned || pending_manual_hs.is_some() {
            extract_recent_weapons(
                &player_data.equipment,
                solo_param,
                right_slot,
                left_slot,
                weapon_names,
                &cfg.custom_weapon_names,
            )
        } else {
            Vec::new()
        };
        (weapons, weapon_names.len())
    };

    if let Some((target_handle, is_right_hand)) = pending_manual_hs {
        let pad_polling = unsafe { FD4PadManager::instance() }
            .ok()
            .filter(|pm| !pm.is_back_ground_window)
            .and_then(|pm| pm.get_in_game_pad())
            .is_some_and(|pad| pad.allow_polling);
        if pad_polling
            && let Some(wep) = recent_weapons
                .iter()
                .find(|w| w.gaitem_handle == target_handle)
                .cloned()
        {
            let target_slot = if is_right_hand { right_slot } else { left_slot };
            let hand_label = if is_right_hand { "RH" } else { "LH" };
            match execute_hardswap(
                local.equip_gear_fn,
                player_ins,
                &mut player_data.equipment,
                target_slot,
                wep.inventory_slot,
                GaitemHandle(wep.gaitem_handle),
            ) {
                HardswapOutcome::Swapped => {
                    local.last_cast_summary = format!("Hardswap {hand_label}: {}", wep.name);
                    info!(
                        weapon = %wep.name,
                        hand = hand_label,
                        inv_slot = wep.inventory_slot,
                        "Executed manual Diagnostics hardswap"
                    );
                    let refreshed_asm = &player_data.equipment.chr_asm;
                    right_weapon_id = refreshed_asm.equipment_param_ids[right_slot as usize];
                    left_weapon_id = refreshed_asm.equipment_param_ids[left_slot as usize];
                    right_catalyst = inspect_catalyst(solo_param, right_weapon_id);
                    left_catalyst = inspect_catalyst(solo_param, left_weapon_id);
                    let w_guard = shared.weapon_names.try_read().ok();
                    let empty_names = BTreeMap::new();
                    let w_names = w_guard.as_deref().unwrap_or(&empty_names);
                    recent_weapons = extract_recent_weapons(
                        &player_data.equipment,
                        solo_param,
                        right_slot,
                        left_slot,
                        w_names,
                        &cfg.custom_weapon_names,
                    );
                }
                HardswapOutcome::AlreadyEquipped => {
                    local.last_cast_summary = format!("Already in {hand_label}: {}", wep.name);
                }
                HardswapOutcome::LockedOut(reason) => {
                    local.last_cast_summary = format!("Hardswap blocked ({reason}): {}", wep.name);
                }
                HardswapOutcome::Unavailable => {
                    local.last_cast_summary =
                        "Hardswap unavailable (EquipGear not resolved)".to_string();
                }
                HardswapOutcome::InvalidSlot => {
                    local.last_cast_summary = format!("Hardswap stale slot: {}", wep.name);
                }
            }
        } else {
            local.last_cast_summary =
                "Hardswap ignored (input blocked or weapon unavailable)".to_string();
        }
    }

    let raw_ids: [i32; 14] =
        std::array::from_fn(|i| player_data.equipment.equip_magic_data.entries[i].param_id);
    // Skip `-1` empty and multi-slot continuation holes so every zone maps to a real spell.
    let attuned_spells: Vec<AttunedSpellInfo> = raw_ids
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
            let slot_length = param.map(|p| p.slot_length().max(1)).unwrap_or(1);
            let school = param
                .map(|p| SpellSchool::from_ez_state_behavior_type(p.ez_state_behavior_type()))
                .unwrap_or(SpellSchool::Other);
            let name = lookup_spell_name(param_id, &cfg.custom_spell_names);

            AttunedSpellInfo {
                compact_index,
                raw_slot_index,
                param_id,
                icon_id,
                name,
                school,
                fp_cost,
                chargeable,
                slot_length,
                has_enough_fp: fp_cost <= 0 || current_fp >= fp_cost as u32,
            }
        })
        .collect();

    let cast_buttons = active_cast_buttons(stance, right_catalyst, left_catalyst);
    let mut pad_man = unsafe { FD4PadManager::instance_mut() }.ok();
    let (
        allow_polling,
        physical_cast_held,
        physical_strong_attack,
        physical_use_item_held,
        physical_face_dodge_held,
        physical_crouch_pressed,
        pad_moving,
        attack_vidx,
        strong_attack_vidx,
        guard_vidx,
        skill_vidx,
        use_item_vidx,
        backstep_vidx,
    ) = match pad_man.as_deref() {
        Some(pm) if !pm.is_back_ground_window => match pm.get_in_game_pad() {
            Some(pad) => (
                pad.allow_polling,
                cast_buttons
                    .into_iter()
                    .flatten()
                    .any(|btn| pad.poll_digital_input(cast_button_to_user_input_key(btn))),
                pad.poll_digital_input(UserInputKey::StrongAttack),
                pad.poll_digital_input(UserInputKey::UseItem),
                cfg.split_sprint_dodge && poll_raw_digital_key(pad, UserInputKey::Backstep),
                cfg.split_sprint_dodge
                    && cfg.toggle_sprint
                    && pad.poll_digital_input(UserInputKey::Crouch),
                cfg.split_sprint_dodge
                    && (pad.poll_digital_input(UserInputKey::MoveForwards)
                        || pad.poll_digital_input(UserInputKey::MoveBackwards)
                        || pad.poll_digital_input(UserInputKey::MoveLeft)
                        || pad.poll_digital_input(UserInputKey::MoveRight)),
                resolve_digital_vidx(pad, UserInputKey::Attack),
                resolve_digital_vidx(pad, UserInputKey::StrongAttack),
                resolve_digital_vidx(pad, UserInputKey::Guard),
                resolve_digital_vidx(pad, UserInputKey::Skill),
                resolve_digital_vidx(pad, UserInputKey::UseItem),
                resolve_digital_vidx(pad, UserInputKey::Backstep),
            ),
            None => (
                false, false, false, false, false, false, false, None, None, None, None, None, None,
            ),
        },
        _ => (
            false, false, false, false, false, false, false, None, None, None, None, None, None,
        ),
    };

    if !local.logged_vidx
        && (attack_vidx.is_some()
            || strong_attack_vidx.is_some()
            || guard_vidx.is_some()
            || skill_vidx.is_some()
            || use_item_vidx.is_some()
            || backstep_vidx.is_some())
    {
        info!(
            ?attack_vidx,
            ?strong_attack_vidx,
            ?guard_vidx,
            ?skill_vidx,
            ?use_item_vidx,
            ?backstep_vidx,
            "Resolved CSInGamePad virtual digital input indices"
        );
        local.logged_vidx = true;
    }

    if let Ok(mut manual) = shared.manual_test_cast.lock()
        && let Some(idx) = manual.take()
    {
        local.manual_pulse_target = Some(PadActionTarget::Spell(idx));
        local.manual_pulse_remaining = cfg.state.min_cast_pulse_frames.max(4);
        local.manual_pulse_first = true;
    }
    if let Ok(mut manual_item) = shared.manual_test_item.lock()
        && let Some(idx) = manual_item.take()
    {
        local.manual_pulse_target = Some(PadActionTarget::Consumable(idx));
        local.manual_pulse_remaining = cfg.state.min_cast_pulse_frames.max(4);
        local.manual_pulse_first = true;
    }

    let heavy_slot2_button = attuned_spells.get(1).and_then(|slot2| {
        resolve_heavy_slot2_cast_button(stance, right_catalyst, left_catalyst, slot2.school)
    });
    let mut state_cfg = cfg.state;
    // Reserve Slot 2 off the trackpad wheel only while R2 can actually cast it with the
    // currently active pure catalyst; otherwise keep Slot 2 reachable on the wheel.
    state_cfg.catalyst_heavy_casts_slot2 &= heavy_slot2_button.is_some();
    let cast_action = local.sm.step_all_categories(
        &input,
        &state_cfg,
        attuned_spells.len(),
        equipped_consumables.len(),
        recent_weapons.len(),
        allow_polling && !settings_open,
        dt_ms,
        |idx| {
            attuned_spells
                .get(idx)
                .is_some_and(|s| s.chargeable && s.has_enough_fp)
        },
    );

    struct EffectiveAction {
        source_pad: PadSide,
        target: PadActionTarget,
        is_new_press: bool,
        is_charge_locked: bool,
        charge_lock_engaged: bool,
        from_state_machine: bool,
    }

    let sm_intent = match cast_action {
        CastAction::Inject(intent) => Some(intent),
        CastAction::None => None,
    };

    let effective_action = match cast_action {
        CastAction::Inject(intent) => Some(EffectiveAction {
            source_pad: intent.source_pad,
            target: intent.target,
            is_new_press: intent.is_new_press,
            is_charge_locked: intent.is_charge_locked,
            charge_lock_engaged: intent.charge_lock_engaged,
            from_state_machine: true,
        }),
        CastAction::None => {
            if local.manual_pulse_remaining > 0 && allow_polling {
                local.manual_pulse_remaining -= 1;
                let is_first = local.manual_pulse_first;
                local.manual_pulse_first = false;
                local.manual_pulse_target.map(|target| EffectiveAction {
                    source_pad: PadSide::Right,
                    target,
                    is_new_press: is_first,
                    is_charge_locked: false,
                    charge_lock_engaged: false,
                    from_state_machine: false,
                })
            } else {
                local.manual_pulse_target = None;
                local.manual_pulse_first = false;
                None
            }
        }
    };

    let mut active_cast_for_hud = None;
    let mut active_item_for_hud = None;
    let mut active_hardswap_for_hud = None;
    let mut active_cast_charge_locked = false;
    let mut cast_injected = false;
    let mut item_injected = false;
    let mut sm_action_succeeded = false;
    let mut sm_action_blocked = false;

    if let Some(ref action) = effective_action {
        match action.target {
            PadActionTarget::Spell(compact_idx) => {
                if let Some(spell) = attuned_spells.get(compact_idx) {
                    match resolve_cast_button(
                        cfg.cast_hand,
                        action.source_pad,
                        spell.school,
                        stance,
                        right_catalyst,
                        left_catalyst,
                    ) {
                        Some(button) => {
                            let input_key = cast_button_to_user_input_key(button);
                            if let Some(pm) = pad_man.as_deref_mut()
                                && let Some(in_game_pad) = pm.get_in_game_pad_mut()
                                && inject_digital_key(in_game_pad, input_key)
                            {
                                cast_injected = true;
                                player_data.equipment.equip_magic_data.selected_slot =
                                    spell.raw_slot_index as i32;
                                active_cast_for_hud = Some((action.source_pad, compact_idx));
                                active_cast_charge_locked = action.is_charge_locked;
                                if action.from_state_machine {
                                    if spell.has_enough_fp {
                                        sm_action_succeeded = true;
                                    } else {
                                        sm_action_blocked = true;
                                    }
                                }
                                if action.is_new_press || action.charge_lock_engaged {
                                    let btn = button.label();
                                    let suffix = if action.is_charge_locked {
                                        " [FULL CHARGE]"
                                    } else {
                                        ""
                                    };
                                    local.last_cast_summary = format!(
                                        "{} (slot {}, {}){}",
                                        spell.name,
                                        spell.raw_slot_index + 1,
                                        btn,
                                        suffix
                                    );
                                    if action.charge_lock_engaged {
                                        debug!(
                                            spell = %spell.name,
                                            raw_slot = spell.raw_slot_index,
                                            button = btn,
                                            hold_ms = state_cfg.full_charge_hold_ms,
                                            "Engaged Stage 2 full-charge cast lock"
                                        );
                                    } else {
                                        debug!(
                                            spell = %spell.name,
                                            raw_slot = spell.raw_slot_index,
                                            button = btn,
                                            stance = stance.label(),
                                            "Triggered immediate spell cast"
                                        );
                                    }
                                }
                            }
                        }
                        None => {
                            if action.from_state_machine {
                                local.sm.cancel_active_cast();
                                sm_action_blocked = true;
                            } else {
                                local.manual_pulse_remaining = 0;
                                local.manual_pulse_target = None;
                            }
                            if action.is_new_press {
                                local.last_cast_summary =
                                    format!("No matching catalyst for {}", spell.name);
                                debug!(
                                    spell = %spell.name,
                                    school = ?spell.school,
                                    stance = stance.label(),
                                    "Skipped cast: no active catalyst can cast spell"
                                );
                            }
                        }
                    }
                }
            }
            PadActionTarget::Consumable(compact_idx) => {
                if let Some(item) = equipped_consumables.get(compact_idx) {
                    if !item.can_use {
                        if action.from_state_machine {
                            local.sm.cancel_active_cast();
                            sm_action_blocked = true;
                        } else {
                            local.manual_pulse_remaining = 0;
                            local.manual_pulse_target = None;
                        }
                        if action.is_new_press {
                            local.last_cast_summary = if item.is_consumable && item.quantity == 0 {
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
                    } else if let Some(pm) = pad_man.as_deref_mut()
                        && let Some(in_game_pad) = pm.get_in_game_pad_mut()
                        && inject_digital_key(in_game_pad, UserInputKey::UseItem)
                    {
                        item_injected = true;
                        player_data.equipment.equip_item_data.selected_quick_slot =
                            item.raw_slot_index as i32;
                        active_item_for_hud = Some((action.source_pad, compact_idx));
                        if action.from_state_machine {
                            sm_action_succeeded = true;
                        }
                        if action.is_new_press {
                            local.last_cast_summary = format!(
                                "{} (quick slot {}, X)",
                                item.name,
                                item.raw_slot_index + 1
                            );
                            debug!(
                                item = %item.name,
                                raw_slot = item.raw_slot_index,
                                quantity = item.quantity,
                                "Triggered immediate Quick Item use"
                            );
                        }
                    }
                }
            }
            PadActionTarget::Hardswap {
                weapon_index,
                is_right_hand,
            } => {
                if action.is_new_press {
                    if let Some(wep) = recent_weapons.get(weapon_index).cloned() {
                        let target_slot = if is_right_hand { right_slot } else { left_slot };
                        let hand_label = if is_right_hand { "RH" } else { "LH" };
                        match execute_hardswap(
                            local.equip_gear_fn,
                            player_ins,
                            &mut player_data.equipment,
                            target_slot,
                            wep.inventory_slot,
                            GaitemHandle(wep.gaitem_handle),
                        ) {
                            HardswapOutcome::Swapped => {
                                active_hardswap_for_hud = Some((action.source_pad, weapon_index));
                                if action.from_state_machine {
                                    sm_action_succeeded = true;
                                }
                                local.last_cast_summary =
                                    format!("Hardswap {hand_label}: {}", wep.name);
                                debug!(
                                    weapon = %wep.name,
                                    hand = hand_label,
                                    inv_slot = wep.inventory_slot,
                                    "Executed trackpad weapon hardswap"
                                );
                                let refreshed_asm = &player_data.equipment.chr_asm;
                                right_weapon_id =
                                    refreshed_asm.equipment_param_ids[right_slot as usize];
                                left_weapon_id =
                                    refreshed_asm.equipment_param_ids[left_slot as usize];
                                right_catalyst = inspect_catalyst(solo_param, right_weapon_id);
                                left_catalyst = inspect_catalyst(solo_param, left_weapon_id);
                                let w_guard = shared.weapon_names.try_read().ok();
                                let empty_names = BTreeMap::new();
                                let w_names = w_guard.as_deref().unwrap_or(&empty_names);
                                recent_weapons = extract_recent_weapons(
                                    &player_data.equipment,
                                    solo_param,
                                    right_slot,
                                    left_slot,
                                    w_names,
                                    &cfg.custom_weapon_names,
                                );
                            }
                            other => {
                                if action.from_state_machine {
                                    local.sm.cancel_active_cast();
                                    sm_action_blocked = true;
                                }
                                local.last_cast_summary = match other {
                                    HardswapOutcome::AlreadyEquipped => {
                                        format!("Already in {hand_label}: {}", wep.name)
                                    }
                                    HardswapOutcome::LockedOut(reason) => {
                                        format!("Hardswap blocked ({reason}): {}", wep.name)
                                    }
                                    HardswapOutcome::Unavailable => {
                                        "Hardswap unavailable (EquipGear not resolved)".to_string()
                                    }
                                    HardswapOutcome::InvalidSlot => {
                                        format!("Hardswap stale slot: {}", wep.name)
                                    }
                                    HardswapOutcome::Swapped => unreachable!(),
                                };
                            }
                        }
                    } else if action.from_state_machine {
                        local.sm.cancel_active_cast();
                        sm_action_blocked = true;
                    }
                } else {
                    active_hardswap_for_hud = Some((action.source_pad, weapon_index));
                }
            }
        }
    }

    let spells_assigned = cfg.state.has_category(PadCategory::Spells);
    // With no Steam Controller connected the mod is inert: the slot locks and the R2 -> Slot 2
    // intercept reset and leave `selected_slot`, `selected_quick_slot` and `R2` to the game
    // (same passthrough rule as sprint). Injection is per frame, so nothing stays held.
    let slot_control_allowed = input.connected && allow_polling && !settings_open;
    let slot2_raw_slot = attuned_spells
        .get(1)
        .map(|s| s.raw_slot_index as i32)
        .unwrap_or(-1);
    let heavy_action = local.heavy_slot2.step(HeavySlot2Input {
        enabled: cfg.state.catalyst_heavy_casts_slot2 && spells_assigned,
        allow_update: slot_control_allowed,
        attuned_spell_count: attuned_spells.len(),
        eligible: heavy_slot2_button.is_some(),
        physical_strong_attack,
        physical_cast_held,
        touchpad_cast_active: cast_injected,
        external_slot_override: local.sm.hover_select_spell().is_some(),
        lock_slot1_enabled: cfg.state.lock_slot1_default_spell && spells_assigned,
        current_raw_slot: player_data.equipment.equip_magic_data.selected_slot,
        slot2_raw_slot,
        min_pulse_frames: cfg.state.min_cast_pulse_frames,
        dt_ms,
    });

    let mut heavy_cast_injected = false;
    if (heavy_action.suppress_strong_attack || heavy_action.cast_slot2)
        && let Some(pm) = pad_man.as_deref_mut()
        && let Some(in_game_pad) = pm.get_in_game_pad_mut()
    {
        if heavy_action.suppress_strong_attack {
            clear_digital_key(in_game_pad, UserInputKey::StrongAttack);
        }
        if heavy_action.cast_slot2
            && let Some(slot2) = attuned_spells.get(1)
            && let Some(button) = heavy_slot2_button
            && inject_digital_key(in_game_pad, cast_button_to_user_input_key(button))
        {
            heavy_cast_injected = true;
            player_data.equipment.equip_magic_data.selected_slot = slot2.raw_slot_index as i32;
            if heavy_action.cast_started {
                let btn = button.label();
                local.last_cast_summary = format!(
                    "{} (slot {}, R2 -> {})",
                    slot2.name,
                    slot2.raw_slot_index + 1,
                    btn
                );
                debug!(
                    spell = %slot2.name,
                    raw_slot = slot2.raw_slot_index,
                    button = btn,
                    stance = stance.label(),
                    "Intercepted catalyst R2 heavy attack to cast Slot 2"
                );
            }
        }
    }
    if !heavy_cast_injected
        && let Some(restore_raw) = heavy_action.restore_raw_slot
        && attuned_spells
            .iter()
            .any(|s| s.raw_slot_index as i32 == restore_raw)
        && player_data.equipment.equip_magic_data.selected_slot != restore_raw
    {
        let prev_raw_slot = player_data.equipment.equip_magic_data.selected_slot;
        player_data.equipment.equip_magic_data.selected_slot = restore_raw;
        debug!(
            prev_raw_slot,
            raw_slot = restore_raw,
            "Restored previous spell slot after catalyst R2 Slot 2 cast"
        );
    }

    if let Some(compact_idx) = local.slot1_lock.step(Slot1LockInput {
        lock_enabled: cfg.state.lock_slot1_default_spell && spells_assigned,
        trigger_mode: cfg.state.trigger_mode,
        attuned_spell_count: attuned_spells.len(),
        allow_update: slot_control_allowed,
        cast_active: cast_injected || heavy_cast_injected,
        hovered_spell: local.sm.active_hover_spell(),
        hover_edge_spell: local.sm.hover_select_spell(),
        physical_cast_held,
        dt_ms,
    }) && let Some(spell) = attuned_spells.get(compact_idx)
    {
        let raw_slot = spell.raw_slot_index as i32;
        let prev_raw_slot = player_data.equipment.equip_magic_data.selected_slot;
        if prev_raw_slot != raw_slot {
            player_data.equipment.equip_magic_data.selected_slot = raw_slot;
            debug!(
                spell = %spell.name,
                prev_raw_slot,
                raw_slot = spell.raw_slot_index,
                lock_slot1 = cfg.state.lock_slot1_default_spell,
                "Updated active spell slot"
            );
        }
    }

    let consumables_assigned = cfg.state.has_category(PadCategory::Consumables);
    if let Some(compact_idx) = local.quick_slot1_lock.step(Slot1LockInput {
        lock_enabled: cfg.state.lock_slot1_default_consumable && consumables_assigned,
        trigger_mode: cfg.state.trigger_mode,
        attuned_spell_count: equipped_consumables.len(),
        allow_update: slot_control_allowed,
        cast_active: item_injected,
        hovered_spell: local.sm.active_hover_consumable(),
        hover_edge_spell: local.sm.hover_select_consumable(),
        physical_cast_held: physical_use_item_held,
        dt_ms,
    }) && let Some(item) = equipped_consumables.get(compact_idx)
    {
        let raw_slot = item.raw_slot_index as i32;
        let prev_raw_slot = player_data.equipment.equip_item_data.selected_quick_slot;
        if prev_raw_slot != raw_slot {
            player_data.equipment.equip_item_data.selected_quick_slot = raw_slot;
            debug!(
                item = %item.name,
                prev_raw_slot,
                raw_slot = item.raw_slot_index,
                lock_slot1 = cfg.state.lock_slot1_default_consumable,
                "Updated active Quick Item slot"
            );
        }
    }

    let primary_haptic_pad = Some(state_cfg.priority_pad());
    if let Some((pad, event)) = select_frame_haptic(FrameHapticInput {
        intent: sm_intent,
        cast_succeeded: sm_action_succeeded,
        cast_blocked: sm_action_blocked,
        primary_pad: primary_haptic_pad,
        left_zone_crossed: local.sm.left.zone_crossed,
        right_zone_crossed: local.sm.right.zone_crossed,
        haptics_enabled: cfg.haptics_enabled,
        hover_ticks_enabled: cfg.haptic_hover_ticks,
    }) {
        shared.send_haptic(pad, event, cfg.haptic_strength, Some(local.hid_generation));
    }

    let sprint_action = if cfg.split_sprint_dodge {
        let menu_popup_open = unsafe { CSMenuManImp::instance() }
            .ok()
            .is_some_and(|m| m.popup_menu.is_some());
        let player_modules = &*player_ins.chr_ins.modules;
        let is_moving = pad_moving
            || player_modules
                .action_request
                .movement_request_flags
                .raw_input();
        let is_mounted = player_modules.ride.is_mounted
            || player_modules.ride.ride_node.ride_state == RIDE_STATE_RIDING;
        let on_ladder = player_modules.ladder.state != LadderState::None;
        let sprint_paddle_held =
            input.connected && cfg.sprint_back_paddle.is_pressed(input.back_paddles);
        local.sprint_dodge.step(SprintDodgeInput {
            enabled: input.connected,
            toggle_sprint: cfg.toggle_sprint,
            allow_gameplay: allow_polling && !settings_open && !menu_popup_open,
            physical_face_dodge_held,
            crouch_pressed: physical_crouch_pressed,
            sprint_paddle_held,
            is_moving,
            is_mounted,
            on_ladder,
            dt_ms,
        })
    } else {
        local.sprint_dodge.reset();
        SprintDodgeAction::default()
    };
    shared
        .sprint_dash_active
        .store(sprint_action.set_on_foot_dash, Ordering::Release);
    shared
        .sprint_suppress_sp_move
        .store(sprint_action.suppress_sp_move, Ordering::Release);
    if (sprint_action.suppress_face_backstep_hold
        || sprint_action.inject_backstep_for_mount_or_ladder)
        && let Some(pm) = pad_man
        && let Some(in_game_pad) = pm.get_in_game_pad_mut()
    {
        if sprint_action.inject_backstep_for_mount_or_ladder {
            let _ = inject_digital_key(in_game_pad, UserInputKey::Backstep);
        } else if sprint_action.suppress_face_backstep_hold {
            clear_digital_key(in_game_pad, UserInputKey::Backstep);
        }
    }

    let active_raw_slot = player_data.equipment.equip_magic_data.selected_slot;
    let active_quick_raw_slot = player_data.equipment.equip_item_data.selected_quick_slot;
    let hardswap_lockout = hardswaps_assigned
        .then(|| hardswap_lockout_reason(player_ins))
        .flatten();
    let active_charge_progress = if active_cast_charge_locked {
        local.sm.active_charge_progress()
    } else {
        0.0
    };

    if let Ok(mut hud) = shared.hud.lock() {
        hud.in_game = true;
        hud.hid_attached = hid_attached;
        hud.controller_connected = input.connected;
        hud.current_fp = current_fp;
        hud.max_fp = max_fp;
        hud.unlocked_magic_slots = unlocked_slots;
        hud.active_raw_slot = active_raw_slot;
        hud.attuned_spells = attuned_spells;
        hud.active_quick_raw_slot = active_quick_raw_slot;
        hud.equipped_consumables = equipped_consumables;
        hud.recent_weapons = recent_weapons;

        hud.left_sample = local.sm.left.sample;
        hud.right_sample = local.sm.right.sample;
        hud.left_effective_clicked = local.sm.left.effective_clicked;
        hud.right_effective_clicked = local.sm.right.effective_clicked;
        hud.left_charge_pressed = local.sm.left.effective_charge_pressed;
        hud.right_charge_pressed = local.sm.right.effective_charge_pressed;
        hud.left_charge_locked = local.sm.left.is_charge_locked;
        hud.right_charge_locked = local.sm.right.is_charge_locked;
        hud.left_peak_pressure = local.left_peak_pressure;
        hud.right_peak_pressure = local.right_peak_pressure;
        hud.left_hovered_zone = local.sm.left.hovered_zone;
        hud.right_hovered_zone = local.sm.right.hovered_zone;
        hud.left_hovered_spell = local.sm.left.hovered_spell_index();
        hud.right_hovered_spell = local.sm.right.hovered_spell_index();
        hud.left_hovered_consumable = local.sm.left.hovered_consumable_index();
        hud.right_hovered_consumable = local.sm.right.hovered_consumable_index();
        hud.left_hovered_hardswap = local.sm.left.hovered_hardswap_index();
        hud.right_hovered_hardswap = local.sm.right.hovered_hardswap_index();
        hud.active_cast = active_cast_for_hud;
        hud.active_item = active_item_for_hud;
        hud.active_hardswap = active_hardswap_for_hud;
        hud.hardswap_lockout = hardswap_lockout;
        hud.active_cast_charge_locked = active_cast_charge_locked;
        hud.active_cast_charge_progress = active_charge_progress;
        hud.last_left_touch = local.last_left_touch;
        hud.last_right_touch = local.last_right_touch;

        hud.diag = DiagnosticsInfo {
            in_game: true,
            allow_polling,
            stance,
            right_weapon_id,
            left_weapon_id,
            right_catalyst,
            left_catalyst,
            attack_vidx,
            strong_attack_vidx,
            guard_vidx,
            skill_vidx,
            use_item_vidx,
            backstep_vidx,
            back_paddles: input.back_paddles,
            raw_buttons: input.raw_buttons,
            sprint_state: sprint_action.sprint_state,
            goods_names_loaded,
            weapon_names_loaded,
            hardswap_ready: local.equip_gear_fn.is_some(),
            hardswap_status: local.hardswap_status.clone(),
            last_cast_summary: local.last_cast_summary.clone(),
            hid_backend,
            hid_open_devices,
            hid_reports_rx,
            hid_last_report_id,
            hid_last_error,
            hid_haptics_ok,
            hid_haptics_status,
        };
    }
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
                None => classify_goods_state(true, false, false, 0, 99, raw_quantity, 0, current_fp),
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

fn extract_recent_weapons(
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
        let unupgraded_id = (param_id / 100) * 100;
        if unupgraded_id == UNARMED_WEAPON_PARAM_ID {
            continue;
        }

        // Filter strictly to hand-equippable Armaments (melee, staves, seals, shields, bows,
        // crossbows, torches), excluding arrows and bolts which share `ItemCategory::Weapon`.
        if let Some(sp) = solo_param {
            let base_id = (param_id / 10_000) * 10_000;
            let wep = sp
                .get::<EquipParamWeapon>(unupgraded_id)
                .or_else(|| sp.get::<EquipParamWeapon>(base_id));
            let Some(wep) = wep else {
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

    let selected = select_recent_weapons(&candidates, MAX_HARDSWAP_WEAPONS);
    let active_rh_handle = equipment.chr_asm.gaitem_handles[active_right_slot].0;
    let active_lh_handle = equipment.chr_asm.gaitem_handles[active_left_slot].0;

    selected
        .into_iter()
        .enumerate()
        .map(|(compact_index, cand)| {
            let param_id = cand.param_id();
            let unupgraded_id = (param_id / 100) * 100;
            let base_id = (param_id / 10_000) * 10_000;
            let icon_id = solo_param
                .and_then(|sp| {
                    sp.get::<EquipParamWeapon>(unupgraded_id)
                        .or_else(|| sp.get::<EquipParamWeapon>(base_id))
                })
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
                item_id: cand.item_id,
                param_id,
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
    let base_id = ((raw_weapon_id as u32) / 100) * 100;
    let Some(wep) = sp.get::<EquipParamWeapon>(base_id) else {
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

fn resolve_digital_vidx(pad: &CSInGamePad, key: UserInputKey) -> Option<i32> {
    let group_map = unsafe { pad.input_type_group.as_ref() };
    let group = group_map.find(&key)?;
    let check_map = unsafe { pad.input_code_check.as_ref() };
    let key_assign = unsafe { pad.key_assign.as_ref() };
    let multi_device = unsafe { pad.pad_device.as_ref().virtual_multi_device.as_ref() };
    let bit_cap = multi_device.virtual_input_data.dynamic_bitset.integer_count * 32;

    let mut fallback_vidx = None;
    for (mapped_input, input_type) in group.iter() {
        if input_type != InputType::AreKeysDown {
            continue;
        }
        let Some(check) = check_map.find(&mapped_input) else {
            continue;
        };
        if !(check.state_1 && !check.state_2) {
            continue;
        }
        let Some(vidx) = key_assign.get_virtual_input_index(mapped_input) else {
            continue;
        };
        if vidx < 0 || (vidx as usize) >= bit_cap {
            continue;
        }
        let is_mouse_mapped = key_assign
            .mouse_button_states_map
            .find(&vidx)
            .is_some_and(|&m| m > 1000);
        if !is_mouse_mapped {
            return Some(vidx);
        }
        if fallback_vidx.is_none() {
            fallback_vidx = Some(vidx);
        }
    }

    fallback_vidx
}

/// Reads the live physical digital state of `key` directly from `virtual_multi_device`,
/// ignoring `pad.allow_polling` so held buttons remain observable while menus are open.
fn poll_raw_digital_key(pad: &CSInGamePad, key: UserInputKey) -> bool {
    let group_map = unsafe { pad.input_type_group.as_ref() };
    let Some(group) = group_map.find(&key) else {
        return false;
    };
    let check_map = unsafe { pad.input_code_check.as_ref() };
    let key_assign = unsafe { pad.key_assign.as_ref() };
    let pad_device = unsafe { pad.pad_device.as_ref() };
    let multi_device = unsafe { pad_device.virtual_multi_device.as_ref() };
    let bit_cap = multi_device.virtual_input_data.dynamic_bitset.integer_count * 32;

    group.iter().any(|(mapped_input, input_type)| {
        let Some(check) = check_map.find(&mapped_input) else {
            return false;
        };
        if !(check.state_1 && !check.state_2) {
            return false;
        }
        let Some(vidx) = key_assign.get_virtual_input_index(mapped_input) else {
            return false;
        };
        if vidx < 0 || (vidx as usize) >= bit_cap {
            return false;
        }
        match input_type {
            InputType::AreKeysDown => {
                if multi_device.get_virtual_digital_state(vidx as usize) {
                    return true;
                }
                key_assign
                    .mouse_button_states_map
                    .find(&vidx)
                    .copied()
                    .filter(|&m| m != -1)
                    .map(|m| m - 1000)
                    .filter(|&m| m > 0 && m <= 80)
                    .is_some_and(|m| pad_device.unk78.mouse_button_states[m as usize])
            }
            InputType::AreKeysUp => !multi_device.get_virtual_digital_state(vidx as usize),
            InputType::IsStickMoving => multi_device.get_virtual_analog_state(vidx as usize) != 0.0,
        }
    })
}

fn inject_digital_key(pad: &mut CSInGamePad, key: UserInputKey) -> bool {
    let Some(vidx) = resolve_digital_vidx(pad, key) else {
        return false;
    };
    let pad_device = unsafe { pad.pad_device.as_mut() };
    let multi_device = unsafe { pad_device.virtual_multi_device.as_mut() };
    let bit_cap = multi_device.virtual_input_data.dynamic_bitset.integer_count * 32;
    if vidx >= 0 && (vidx as usize) < bit_cap {
        multi_device.set_virtual_digital_state(vidx as usize, true);
        true
    } else {
        false
    }
}

fn clear_digital_key(pad: &mut CSPad, key: UserInputKey) {
    let mut targets: [Option<(usize, InputType, Option<usize>)>; 4] = [None; 4];
    let mut target_count = 0usize;
    {
        let group_map = unsafe { pad.input_type_group.as_ref() };
        let Some(group) = group_map.find(&key) else {
            return;
        };
        let check_map = unsafe { pad.input_code_check.as_ref() };
        let key_assign = unsafe { pad.key_assign.as_ref() };
        for (mapped_input, input_type) in group.iter() {
            if !matches!(input_type, InputType::AreKeysDown | InputType::IsStickMoving) {
                continue;
            }
            let Some(check) = check_map.find(&mapped_input) else {
                continue;
            };
            if !(check.state_1 && !check.state_2) {
                continue;
            }
            let Some(vidx) = key_assign.get_virtual_input_index(mapped_input) else {
                continue;
            };
            if vidx < 0 {
                continue;
            }
            let mouse_idx = if input_type == InputType::AreKeysDown {
                key_assign
                    .mouse_button_states_map
                    .find(&vidx)
                    .copied()
                    .filter(|&m| m != -1)
                    .map(|m| m - 1000)
                    .filter(|&m| m > 0 && m <= 80)
                    .map(|m| m as usize)
            } else {
                None
            };
            if target_count < targets.len() {
                targets[target_count] = Some((vidx as usize, input_type, mouse_idx));
                target_count += 1;
            }
        }
    }

    let pad_device = unsafe { pad.pad_device.as_mut() };
    let multi_device = unsafe { pad_device.virtual_multi_device.as_mut() };
    let bit_cap = multi_device.virtual_input_data.dynamic_bitset.integer_count * 32;
    for (vidx, input_type, mouse_idx) in targets.into_iter().take(target_count).flatten() {
        match input_type {
            InputType::AreKeysDown => {
                if vidx < bit_cap {
                    multi_device.set_virtual_digital_state(vidx, false);
                }
                if let Some(m) = mouse_idx
                    && m < pad_device.unk78.mouse_button_states.len()
                {
                    pad_device.unk78.mouse_button_states[m] = false;
                }
            }
            InputType::IsStickMoving => {
                multi_device.set_virtual_analog_state(vidx, 0.0);
            }
            InputType::AreKeysUp => {}
        }
    }
}

/// Reveals Elden Ring's cursor and suppresses DirectInput / pad mouse inputs while the
/// interactive settings panel is open, then restores prior cursor state on close.
fn sync_settings_cursor_and_mouse_block(settings_open: bool, local: &mut GameTickState) {
    if settings_open {
        if local.saved_show_cursor.is_none() {
            local.saved_show_cursor = unsafe { CSMouseMan::instance() }
                .ok()
                .map(|m| m.show_cursor);
        }
        if local.saved_disable_mouse_cursor.is_none() {
            local.saved_disable_mouse_cursor = unsafe { CSMenuManImp::instance() }
                .ok()
                .map(|m| m.disable_mouse_cursor);
        }
        if let Ok(mouse_man) = unsafe { CSMouseMan::instance_mut() } {
            mouse_man.show_cursor = true;
        }
        if let Ok(menu_man) = unsafe { CSMenuManImp::instance_mut() } {
            menu_man.disable_mouse_cursor = false;
        }
        if let Ok(pad_man) = unsafe { FD4PadManager::instance_mut() } {
            block_game_mouse_inputs(pad_man);
        }
    } else {
        if let Some(prev) = local.saved_show_cursor.take()
            && let Ok(mouse_man) = unsafe { CSMouseMan::instance_mut() }
        {
            mouse_man.show_cursor = prev;
        }
        if let Some(prev) = local.saved_disable_mouse_cursor.take()
            && let Ok(menu_man) = unsafe { CSMenuManImp::instance_mut() }
        {
            menu_man.disable_mouse_cursor = prev;
        }
    }
}

fn block_game_mouse_inputs(pad_man: &mut FD4PadManager) {
    for pad_device_ptr in pad_man.pad_device_list.iter_mut() {
        let pad_device = unsafe { pad_device_ptr.as_mut() };
        pad_device.unk78.mouse_button_states.fill(false);

        let mouse_device = unsafe { pad_device.mouse_device.as_mut() };
        mouse_device.di_mouse_state.lx = 0;
        mouse_device.di_mouse_state.ly = 0;
        mouse_device.di_mouse_state.lz = 0;
        mouse_device.di_mouse_state.buttons.fill(0);
        mouse_device.normalized_lx = 0.0;
        mouse_device.normalized_ly = 0.0;
        mouse_device.normalized_lz = 0.0;

        let multi_device = unsafe { pad_device.virtual_multi_device.as_mut() };
        let mouse_bits = mouse_device
            .virtual_input_data
            .dynamic_bitset
            .as_slice_mut();
        let multi_bits = multi_device
            .virtual_input_data
            .dynamic_bitset
            .as_slice_mut();
        if mouse_bits.len() == multi_bits.len() {
            for (m_word, v_word) in mouse_bits.iter_mut().zip(multi_bits.iter_mut()) {
                *v_word &= !*m_word;
                *m_word = 0;
            }
        } else {
            mouse_bits.fill(0);
        }

        let mouse_analog = &mut mouse_device.virtual_input_data.analog_key_info.vector;
        let multi_analog = &mut multi_device.virtual_input_data.analog_key_info.vector;
        if mouse_analog.len() == multi_analog.len() {
            for i in 0..mouse_analog.len() {
                if let Some(m_val) = mouse_analog.get_mut(i)
                    && *m_val != 0.0
                {
                    if let Some(v_val) = multi_analog.get_mut(i) {
                        *v_val = 0.0;
                    }
                    *m_val = 0.0;
                }
            }
        } else {
            for i in 0..mouse_analog.len() {
                if let Some(m_val) = mouse_analog.get_mut(i) {
                    *m_val = 0.0;
                }
            }
        }
    }

    if let Some(in_game_pad) = pad_man.get_in_game_pad_mut() {
        clear_pad_mouse_bindings(in_game_pad);
    }
    if let Some(menu_pad) = pad_man.get_menu_viewer_pad_mut() {
        clear_pad_mouse_bindings(menu_pad);
    }
}

fn clear_pad_mouse_bindings(pad: &mut CSPad) {
    clear_digital_key(pad, UserInputKey::MouseMovementX);
    clear_digital_key(pad, UserInputKey::MouseMovementY);
    let key_assign = unsafe { pad.key_assign.as_ref() };
    let pad_device = unsafe { pad.pad_device.as_mut() };
    let multi_device = unsafe { pad_device.virtual_multi_device.as_mut() };
    let bit_cap = multi_device.virtual_input_data.dynamic_bitset.integer_count * 32;
    for pair in key_assign.mouse_button_states_map.iter() {
        if pair.second > 1000
            && pair.second <= 1080
            && pair.first >= 0
            && (pair.first as usize) < bit_cap
        {
            multi_device.set_virtual_digital_state(pair.first as usize, false);
        }
    }
}
