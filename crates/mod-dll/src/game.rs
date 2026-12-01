//! Game-thread integration with Elden Ring via `fromsoftware-rs`.
//!
//! Runs once per frame at `CSTaskGroupIndex::GameFlowStep` (immediately after `PadStep`
//! and before `InGameStep` / `ChrIns_PreBehavior`), so spell-slot changes and injected
//! virtual cast button presses are processed natively by the engine on the same frame.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eldenring::cs::{
    CSInGamePad, CSTaskGroupIndex, CSTaskImp, ChrAsmHand, EquipParamWeapon, GameDataMan, Magic,
    SoloParamRepository, UserInputKey, WorldChrMan,
};
use eldenring::fd4::{FD4PadManager, FD4TaskData, InputType};
use er_sc_protocol::{
    CastAction, CastHand, CastStateMachine, PadSide, TouchpadPacket, compact_attuned_spells,
};
use fromsoftware_shared::{FromStatic, SharedTaskImpExt};
use tracing::{debug, info};

use crate::config::ModConfig;
use crate::spells::{AttunedSpellInfo, SpellSchool, lookup_spell_name};
use crate::state::{DiagnosticsInfo, SharedState};

const BRIDGE_TIMEOUT: Duration = Duration::from_millis(1500);

struct GameTickState {
    sm: CastStateMachine,
    last_left_touch: Option<Instant>,
    last_right_touch: Option<Instant>,
    manual_pulse_remaining: u8,
    manual_pulse_spell: Option<usize>,
    last_cast_summary: String,
    logged_vidx: bool,
}

impl Default for GameTickState {
    fn default() -> Self {
        Self {
            sm: CastStateMachine::new(),
            last_left_touch: None,
            last_right_touch: None,
            manual_pulse_remaining: 0,
            manual_pulse_spell: None,
            last_cast_summary: "None yet".to_string(),
            logged_vidx: false,
        }
    }
}

/// Registers the recurring game-thread spell-casting & HUD-snapshot task.
pub fn register_game_task(cs_task: &CSTaskImp, shared: Arc<SharedState>) {
    let tick_state = Mutex::new(GameTickState::default());

    cs_task.run_recurring(
        move |_: &FD4TaskData| {
            let Ok(mut local) = tick_state.lock() else {
                return;
            };
            step_game_frame(&shared, &mut local);
        },
        CSTaskGroupIndex::GameFlowStep,
    );

    info!("Registered Steam Controller spell task on CSTaskGroupIndex::GameFlowStep");
}

fn step_game_frame(shared: &SharedState, local: &mut GameTickState) {
    let cfg: ModConfig = shared
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let (packet, bridge_alive, total_packets) = match shared.udp.lock() {
        Ok(u) => {
            let alive = u
                .received_at
                .is_some_and(|t| t.elapsed() <= BRIDGE_TIMEOUT);
            let pkt = if alive {
                u.packet
            } else {
                TouchpadPacket::default()
            };
            (pkt, alive, u.total_packets)
        }
        Err(_) => (TouchpadPacket::default(), false, 0),
    };

    let now = Instant::now();
    if packet.connected && packet.left.touched {
        local.last_left_touch = Some(now);
    }
    if packet.connected && packet.right.touched {
        local.last_right_touch = Some(now);
    }

    let settings_open = shared.settings_open.lock().map(|g| *g).unwrap_or(false);

    // Check if the player is loaded into the world.
    let in_game = unsafe { WorldChrMan::instance() }
        .ok()
        .is_some_and(|w| w.main_player.is_some());

    if !in_game {
        local.sm.cancel_active_cast();
        local.manual_pulse_remaining = 0;
        local.manual_pulse_spell = None;
        if let Ok(mut hud) = shared.hud.lock() {
            hud.in_game = false;
            hud.bridge_alive = bridge_alive;
            hud.controller_connected = packet.connected;
            hud.left_sample = packet.left;
            hud.right_sample = packet.right;
            hud.active_cast = None;
            hud.diag.in_game = false;
            hud.diag.bridge_packets_rx = total_packets;
        }
        return;
    }

    let Ok(game_data_man) = (unsafe { GameDataMan::instance_mut() }) else {
        return;
    };
    let player_data = &mut *game_data_man.main_player_game_data;
    let current_fp = player_data.current_fp;
    let max_fp = player_data.current_max_fp;
    let unlocked_slots = player_data.effective_unlocked_magic_slots;

    let solo_param = unsafe { SoloParamRepository::instance() }.ok();

    // Read active right & left weapons to determine catalyst capabilities.
    let chr_asm = &player_data.equipment.chr_asm;
    let right_slot = chr_asm.equipment.active_weapon_slot(ChrAsmHand::Right);
    let left_slot = chr_asm.equipment.active_weapon_slot(ChrAsmHand::Left);
    let right_weapon_id = chr_asm.equipment_param_ids[right_slot as usize];
    let left_weapon_id = chr_asm.equipment_param_ids[left_slot as usize];

    let (right_can_sorcery, right_can_incantation) =
        inspect_catalyst(solo_param, right_weapon_id);
    let (left_can_sorcery, left_can_incantation) =
        inspect_catalyst(solo_param, left_weapon_id);

    // Read and compact attuned spells from EquipMagicData.
    let equip_magic = &mut *player_data.equipment.equip_magic_data;
    let raw_ids: [i32; 14] = std::array::from_fn(|i| equip_magic.entries[i].param_id);
    let compacted = compact_attuned_spells(&raw_ids);

    let attuned_spells: Vec<AttunedSpellInfo> = compacted
        .iter()
        .map(|slot_ref| {
            let param = solo_param.and_then(|sp| sp.get::<Magic>(slot_ref.param_id as u32));
            let fp_cost = param.map(|p| p.mp()).unwrap_or(0);
            let chargeable = param.is_some_and(|p| p.mp_charge() > 0);
            let slot_length = param.map(|p| p.slot_length().max(1)).unwrap_or(1);
            let school = param
                .map(|p| SpellSchool::from_ez_state_behavior_type(p.ez_state_behavior_type()))
                .unwrap_or(SpellSchool::Other);
            let name = lookup_spell_name(slot_ref.param_id, &cfg.custom_spell_names);

            AttunedSpellInfo {
                compact_index: slot_ref.compact_index,
                raw_slot_index: slot_ref.raw_slot_index,
                param_id: slot_ref.param_id,
                name,
                school,
                fp_cost,
                chargeable,
                slot_length,
                has_enough_fp: fp_cost <= 0 || current_fp >= fp_cost as u32,
            }
        })
        .collect();

    // Inspect FD4PadManager / CSInGamePad for polling state and virtual input indices.
    let pad_man = unsafe { FD4PadManager::instance_mut() }.ok();
    let (allow_polling, attack_vidx, guard_vidx) = match pad_man.as_deref() {
        Some(pm) if !pm.is_back_ground_window => match pm.get_in_game_pad() {
            Some(pad) => (
                pad.allow_polling,
                resolve_digital_vidx(pad, UserInputKey::Attack),
                resolve_digital_vidx(pad, UserInputKey::Guard),
            ),
            None => (false, None, None),
        },
        _ => (false, None, None),
    };

    if !local.logged_vidx && (attack_vidx.is_some() || guard_vidx.is_some()) {
        info!(
            ?attack_vidx,
            ?guard_vidx,
            "Resolved CSInGamePad virtual digital input indices"
        );
        local.logged_vidx = true;
    }

    // Check for manual test cast button click from the F9 diagnostics panel.
    if let Ok(mut manual) = shared.manual_test_cast.lock()
        && let Some(idx) = manual.take()
    {
        local.manual_pulse_spell = Some(idx);
        local.manual_pulse_remaining = cfg.min_cast_pulse_frames.max(4);
    }

    let state_cfg = cfg.to_state_config();
    let cast_action = if allow_polling && !settings_open {
        local.sm.step(&packet, &state_cfg, attuned_spells.len())
    } else {
        // Still update hover state for previewing in settings, but never cast while in menus.
        local.sm.cancel_active_cast();
        let _ = local.sm.step(&packet, &state_cfg, attuned_spells.len());
        local.sm.cancel_active_cast();
        CastAction::None
    };

    // Determine effective cast request (touchpad cast OR manual test cast from F9 panel).
    let effective_cast: Option<(PadSide, usize, bool)> = match cast_action {
        CastAction::Inject(intent) => Some((intent.source_pad, intent.spell_index, intent.is_new_press)),
        CastAction::None => {
            if local.manual_pulse_remaining > 0 && allow_polling {
                local.manual_pulse_remaining -= 1;
                local.manual_pulse_spell.map(|idx| (PadSide::Right, idx, false))
            } else {
                local.manual_pulse_spell = None;
                None
            }
        }
    };

    let mut active_cast_for_hud = None;

    if let Some((source_pad, compact_idx, is_new_press)) = effective_cast
        && let Some(spell) = attuned_spells.get(compact_idx)
    {
        // 1. Switch active spell slot directly in EquipMagicData.
        equip_magic.selected_slot = spell.raw_slot_index as i32;

        // 2. Resolve cast hand (Right default, Left, Auto catalyst detection, or PerPad).
        let input_key = resolve_cast_key(
            cfg.cast_hand,
            source_pad,
            spell.school,
            right_can_sorcery,
            right_can_incantation,
            left_can_sorcery,
            left_can_incantation,
        );

        // 3. Inject digital button press into CSInGamePad's VirtualMultiDevice.
        if let Some(pm) = pad_man
            && let Some(in_game_pad) = pm.get_in_game_pad_mut()
            && inject_digital_key(in_game_pad, input_key)
        {
            active_cast_for_hud = Some((source_pad, compact_idx));
            if is_new_press {
                let hand_str = if input_key == UserInputKey::Attack {
                    "R1"
                } else {
                    "L1"
                };
                local.last_cast_summary = format!(
                    "{} (slot {}, {})",
                    spell.name,
                    spell.raw_slot_index + 1,
                    hand_str
                );
                debug!(
                    spell = %spell.name,
                    raw_slot = spell.raw_slot_index,
                    hand = hand_str,
                    "Triggered immediate spell cast"
                );
            }
        }
    }

    let active_raw_slot = equip_magic.selected_slot;

    // Publish clean snapshot to the DX12 overlay thread.
    if let Ok(mut hud) = shared.hud.lock() {
        hud.in_game = true;
        hud.bridge_alive = bridge_alive;
        hud.controller_connected = packet.connected;
        hud.current_fp = current_fp;
        hud.max_fp = max_fp;
        hud.unlocked_magic_slots = unlocked_slots;
        hud.active_raw_slot = active_raw_slot;
        hud.attuned_spells = attuned_spells;

        hud.left_sample = local.sm.left.sample;
        hud.right_sample = local.sm.right.sample;
        hud.left_hovered_zone = local.sm.left.hovered_zone;
        hud.right_hovered_zone = local.sm.right.hovered_zone;
        hud.left_hovered_spell = local.sm.left.hovered_spell_index;
        hud.right_hovered_spell = local.sm.right.hovered_spell_index;
        hud.active_cast = active_cast_for_hud;
        hud.last_left_touch = local.last_left_touch;
        hud.last_right_touch = local.last_right_touch;

        hud.diag = DiagnosticsInfo {
            in_game: true,
            allow_polling,
            right_weapon_id,
            left_weapon_id,
            right_can_sorcery,
            right_can_incantation,
            left_can_sorcery,
            left_can_incantation,
            attack_vidx,
            guard_vidx,
            last_cast_summary: local.last_cast_summary.clone(),
            bridge_packets_rx: total_packets,
        };
    }
}

fn inspect_catalyst(solo_param: Option<&SoloParamRepository>, raw_weapon_id: i32) -> (bool, bool) {
    if raw_weapon_id <= 0 {
        return (false, false);
    }
    let Some(sp) = solo_param else {
        return (false, false);
    };
    // Upgraded weapons add +1..+25 to the base param ID; round down to base 100.
    let base_id = ((raw_weapon_id as u32) / 100) * 100;
    let Some(wep) = sp.get::<EquipParamWeapon>(base_id) else {
        return (false, false);
    };
    // In FromSoftware param naming: enable_magic = Sorceries, enable_miracle = Incantations.
    (wep.enable_magic(), wep.enable_miracle())
}

fn resolve_cast_key(
    hand: CastHand,
    source_pad: PadSide,
    school: SpellSchool,
    right_sorcery: bool,
    right_incant: bool,
    left_sorcery: bool,
    left_incant: bool,
) -> UserInputKey {
    match hand {
        CastHand::Right => UserInputKey::Attack,
        CastHand::Left => UserInputKey::Guard,
        CastHand::PerPad => match source_pad {
            PadSide::Right => UserInputKey::Attack,
            PadSide::Left => UserInputKey::Guard,
        },
        CastHand::Auto => {
            let right_ok = match school {
                SpellSchool::Sorcery => right_sorcery,
                SpellSchool::Incantation => right_incant,
                SpellSchool::Other => right_sorcery || right_incant,
            };
            let left_ok = match school {
                SpellSchool::Sorcery => left_sorcery,
                SpellSchool::Incantation => left_incant,
                SpellSchool::Other => left_sorcery || left_incant,
            };
            if right_ok {
                UserInputKey::Attack
            } else if left_ok {
                UserInputKey::Guard
            } else {
                // Default fallback is Right hand (R1).
                UserInputKey::Attack
            }
        }
    }
}

/// Finds a valid in-bounds `DLVirtualInputData` digital bit index for `key` on `CSInGamePad`.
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
        // Prefer non-mouse virtual digital indices (gamepad / keyboard bindings).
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

/// Sets the digital bit for `key` on `CSInGamePad`'s `VirtualMultiDevice` for the current frame.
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
