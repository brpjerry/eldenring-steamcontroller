//! Hardswaps (menu-swap) weapon metadata, native `WeaponName` FMG resolution, upgrade/affinity
//! formatting, and safe engine-native `EquipGear` AOB resolution & execution.

use std::collections::BTreeMap;

/// Bare-fist / unarmed placeholder weapon param ID (excluded from the Hardswaps pool).
pub const UNARMED_WEAPON_PARAM_ID: u32 = 110_000;

/// Relative offset from the `EquipGear` AOB pattern match back to the function prologue.
pub const EQUIP_GEAR_AOB_BACK_OFFSET: usize = 0x17;

/// Live metadata for one recent-acquisition weapon in the Hardswaps pool.
#[derive(Debug, Clone)]
pub struct HardswapWeaponInfo {
    /// Index in the top-N recent-acquisition Hardswaps pool (`0..N`).
    pub compact_index: usize,
    /// Full inventory slot index (`key_items_capacity + normal_entry_index`).
    pub inventory_slot: u32,
    /// Unique `GaitemHandle` preserving upgrade level, affinity, and Ash of War.
    pub gaitem_handle: u32,
    /// Raw `ItemId` value.
    pub item_id: u32,
    /// Weapon parameter ID (`item_id & 0x0FFF_FFFF`, including affinity & upgrade offset).
    pub param_id: u32,
    /// Acquisition order sort ID (`EquipInventoryDataListEntry.sort_id`; higher = more recent).
    pub sort_id: u32,
    /// Native `00_solo` icon ID (`EQUIP_PARAM_WEAPON_ST::icon_id`).
    pub icon_id: Option<u16>,
    /// Formatted display name including upgrade suffix (e.g. `"Claymore +25"`).
    pub name: String,
    /// Reinforcement level (`0..=25` for normal weapons, `0..=10` for somber weapons).
    pub upgrade_level: u8,
    /// True if this exact weapon instance is currently equipped in the active Right-Hand slot.
    pub equipped_right_active: bool,
    /// True if this exact weapon instance is currently equipped in the active Left-Hand slot.
    pub equipped_left_active: bool,
    /// If equipped in any of the 6 armament slots (`0..=5`: LH1, RH1, LH2, RH2, LH3, RH3),
    /// stores that `ChrAsmSlot` index.
    pub equipped_slot: Option<u32>,
}

/// Extracts reinforcement level (`+N`) from an Elden Ring weapon `param_id`.
pub fn weapon_upgrade_level(param_id: u32) -> u8 {
    (param_id % 100) as u8
}

/// Maps standard Elden Ring affinity ID offsets (`100..=1200`) to their English prefix.
pub fn weapon_affinity_prefix(param_id: u32) -> Option<&'static str> {
    match ((param_id / 100) * 100) % 10_000 {
        100 => Some("Heavy"),
        200 => Some("Keen"),
        300 => Some("Quality"),
        400 => Some("Fire"),
        500 => Some("Flame Art"),
        600 => Some("Lightning"),
        700 => Some("Sacred"),
        800 => Some("Magic"),
        900 => Some("Cold"),
        1000 => Some("Poison"),
        1100 => Some("Blood"),
        1200 => Some("Occult"),
        _ => None,
    }
}

/// Resolves a human-readable weapon display name (with affinity prefix & `+N` upgrade level).
///
/// Priority:
/// 1. `[custom_weapon_names]` exact `param_id` -> unupgraded `(param_id/100)*100` -> base `(param_id/10000)*10000`.
/// 2. Loaded native `WeaponName` FMG exact -> unupgraded -> base (with affinity prefix when infused).
/// 3. Fallback `"Weapon #<unupgraded>"`.
///
/// Upgrade suffix ` +{level}` is appended when `upgrade_level > 0` unless an exact `param_id`
/// entry was matched in `[custom_weapon_names]` or the loaded native `WeaponName` FMG.
pub fn lookup_weapon_name(
    param_id: u32,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> String {
    let upgrade = weapon_upgrade_level(param_id);
    let unupgraded = (param_id / 100) * 100;
    let base = (param_id / 10_000) * 10_000;

    let format_with_upgrade = |base_name: &str, lvl: u8| -> String {
        if lvl > 0 {
            format!("{base_name} +{lvl}")
        } else {
            base_name.to_string()
        }
    };

    if let Ok(exact_id) = i32::try_from(param_id)
        && let Some(custom) = custom_names.get(&exact_id)
    {
        return custom.clone();
    }
    if let Ok(unup_id) = i32::try_from(unupgraded)
        && let Some(custom) = custom_names.get(&unup_id)
    {
        return format_with_upgrade(custom, upgrade);
    }
    if let Ok(base_id) = i32::try_from(base)
        && let Some(custom) = custom_names.get(&base_id)
    {
        return format_with_upgrade(custom, upgrade);
    }

    if let Ok(exact_id) = i32::try_from(param_id)
        && let Some(native) = fmg_names.get(&exact_id)
    {
        return native.clone();
    }
    if let Ok(unup_id) = i32::try_from(unupgraded)
        && let Some(native) = fmg_names.get(&unup_id)
    {
        return format_with_upgrade(native, upgrade);
    }
    if let Ok(base_id) = i32::try_from(base)
        && let Some(native) = fmg_names.get(&base_id)
    {
        let titled = if unupgraded != base
            && let Some(prefix) = weapon_affinity_prefix(param_id)
        {
            format!("{prefix} {native}")
        } else {
            native.clone()
        };
        return format_with_upgrade(&titled, upgrade);
    }

    format_with_upgrade(&format!("Weapon #{unupgraded}"), upgrade)
}

/// Expected MSVC x64 function prologue prefix at `EquipGameData::EquipGear` (`0x140249160`:
/// `rex push rbx; push rbp; push rsi; push rdi`).
pub const EQUIP_GEAR_PROLOGUE_PREFIX: [u8; 5] = [0x40, 0x53, 0x55, 0x56, 0x57];

/// Explicit error categories returned by [`find_equip_gear_offset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquipGearScanError {
    SectionTooSmall,
    NotFound,
    Ambiguous,
    InvalidPrologue,
}

impl std::fmt::Display for EquipGearScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SectionTooSmall => {
                write!(f, "executable section too small for EquipGear AOB scan")
            }
            Self::NotFound => write!(f, "EquipGear AOB pattern not found"),
            Self::Ambiguous => write!(f, "EquipGear AOB pattern matched multiple locations"),
            Self::InvalidPrologue => {
                write!(f, "EquipGear AOB match is not at a valid 16-byte-aligned prologue")
            }
        }
    }
}

/// Scans an executable `.text` byte slice for Elden Ring's unique `EquipGameData::EquipGear`
/// AOB pattern (`?? 8b f1 ?? 8b d8 ?? 63 ea ?? 8b f9`, prologue at `match - 0x17`).
///
/// Requires a strictly unique match (exactly 1 hit) whose computed entry point is 16-byte
/// aligned and begins with [`EQUIP_GEAR_PROLOGUE_PREFIX`] so an unexpected patch layout
/// disables hardswaps gracefully instead of jumping into the middle of an instruction.
pub fn find_equip_gear_offset(text: &[u8]) -> Result<usize, EquipGearScanError> {
    const PAT_LEN: usize = 12;
    if text.len() < EQUIP_GEAR_AOB_BACK_OFFSET + PAT_LEN {
        return Err(EquipGearScanError::SectionTooSmall);
    }

    let mut found: Option<usize> = None;
    let limit = text.len() - PAT_LEN;
    for i in 0..=limit {
        if text[i + 1] == 0x8B
            && text[i + 2] == 0xF1
            && text[i + 4] == 0x8B
            && text[i + 5] == 0xD8
            && text[i + 7] == 0x63
            && text[i + 8] == 0xEA
            && text[i + 10] == 0x8B
            && text[i + 11] == 0xF9
        {
            if found.is_some() {
                return Err(EquipGearScanError::Ambiguous);
            }
            found = Some(i);
        }
    }

    let match_pos = found.ok_or(EquipGearScanError::NotFound)?;
    let func_off = match_pos
        .checked_sub(EQUIP_GEAR_AOB_BACK_OFFSET)
        .ok_or(EquipGearScanError::InvalidPrologue)?;
    if !func_off.is_multiple_of(16)
        || text.get(func_off..func_off + EQUIP_GEAR_PROLOGUE_PREFIX.len())
            != Some(EQUIP_GEAR_PROLOGUE_PREFIX.as_slice())
    {
        return Err(EquipGearScanError::InvalidPrologue);
    }
    Ok(func_off)
}

#[cfg(windows)]
pub mod runtime {
    use std::slice;

    use eldenring::cs::{
        CSMenuManImp, ChrAsmSlot, EquipGameData, GaitemHandle, LadderState, PlayerIns,
        ThrowNodeState,
    };
    use fromsoftware_shared::FromStatic;
    use tracing::{debug, info, warn};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    use super::{EquipGearScanError, find_equip_gear_offset};

    /// All six hand armament slots (`LH1, RH1, LH2, RH2, LH3, RH3`) in `ChrAsm`.
    pub const ARMAMENT_SLOTS: [ChrAsmSlot; 6] = [
        ChrAsmSlot::WeaponLeft1,
        ChrAsmSlot::WeaponRight1,
        ChrAsmSlot::WeaponLeft2,
        ChrAsmSlot::WeaponRight2,
        ChrAsmSlot::WeaponLeft3,
        ChrAsmSlot::WeaponRight3,
    ];

    /// Native `eldenring.exe` signature for `EquipGameData::EquipGear` (verified via disassembly
    /// at RVA `0x249160` on App Ver 1.17.2):
    /// - `rcx`: `*mut EquipGameData`
    /// - `edx`: `ChrAsmSlot as u32` (`0..=21`)
    /// - `r8`: `*const u32` pointing to `GaitemHandle.0`
    /// - `r9d`: full inventory slot index (`key_items_capacity + normal_entry_index`)
    /// - `arg5`: `force_equip` (`1`)
    /// - `arg6`: `update_entries` (`1`)
    /// - `arg7`: `0`
    pub type EquipGearFn = unsafe extern "C" fn(*mut EquipGameData, u32, *const u32, u32, u8, u8, u8);

    const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;

    /// Outcome of attempting a safe weapon hardswap into an armament slot.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HardswapOutcome {
        Swapped,
        AlreadyEquipped,
        LockedOut(&'static str),
        Unavailable,
        InvalidSlot,
    }

    /// Scans the loaded `eldenring.exe` PE64 executable sections in-process to resolve
    /// `EquipGameData::EquipGear`. Returns `Err(reason)` cleanly if the signature cannot be
    /// uniquely resolved on a future patch.
    pub fn resolve_equip_gear_fn() -> Result<EquipGearFn, String> {
        let module = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW(None) failed: {e}"))?;
        let base = module.0 as *const u8;
        if base.is_null() {
            return Err("eldenring.exe module handle was null".to_string());
        }

        // Read DOS header ("MZ") and PE64 header ("PE\0\0").
        let dos = unsafe { slice::from_raw_parts(base, 0x40) };
        if &dos[0..2] != b"MZ" {
            return Err("invalid DOS header on main module".to_string());
        }
        let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as usize;
        if e_lfanew == 0 || e_lfanew > 0x1000 {
            return Err(format!("unexpected PE e_lfanew offset 0x{e_lfanew:x}"));
        }

        let pe = unsafe { slice::from_raw_parts(base.add(e_lfanew), 24) };
        if &pe[0..4] != b"PE\0\0" {
            return Err("invalid PE signature on main module".to_string());
        }
        let num_sections = u16::from_le_bytes([pe[6], pe[7]]) as usize;
        let opt_header_size = u16::from_le_bytes([pe[20], pe[21]]) as usize;
        let sec_table_off = e_lfanew + 24 + opt_header_size;
        if num_sections == 0 || num_sections > 64 {
            return Err(format!("unexpected PE section count {num_sections}"));
        }

        let sec_table = unsafe { slice::from_raw_parts(base.add(sec_table_off), num_sections * 40) };
        let mut resolved_va: Option<usize> = None;

        for i in 0..num_sections {
            let hdr = &sec_table[i * 40..(i + 1) * 40];
            let virtual_size = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
            let virtual_addr = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
            let characteristics = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);

            if (characteristics & IMAGE_SCN_MEM_EXECUTE) == 0 || virtual_size < 0x100 {
                continue;
            }
            let text_slice = unsafe { slice::from_raw_parts(base.add(virtual_addr), virtual_size) };
            match find_equip_gear_offset(text_slice) {
                Ok(func_off) => {
                    if resolved_va.is_some() {
                        return Err(
                            "EquipGear AOB matched across multiple executable sections".to_string(),
                        );
                    }
                    let va = base as usize + virtual_addr + func_off;
                    let rva = virtual_addr + func_off;
                    info!(
                        rva = format!("0x{rva:x}"),
                        "Resolved native Elden Ring EquipGear function for Hardswaps"
                    );
                    resolved_va = Some(va);
                }
                Err(err @ (EquipGearScanError::Ambiguous | EquipGearScanError::InvalidPrologue)) => {
                    return Err(err.to_string());
                }
                Err(EquipGearScanError::NotFound | EquipGearScanError::SectionTooSmall) => {}
            }
        }

        let va = resolved_va
            .ok_or_else(|| "EquipGear AOB pattern not found in executable sections".to_string())?;
        let func: EquipGearFn = unsafe { std::mem::transmute(va) };
        Ok(func)
    }

    /// Checks Elden Ring's vanilla menu-swap lockout states (mid-roll, mid-throw/riposte,
    /// ladder, or TAE global cancel/menu disable) so hardswaps never force-mutate equipment
    /// during animations where the native Equipment menu would disallow swapping.
    pub fn hardswap_lockout_reason(player_ins: &PlayerIns) -> Option<&'static str> {
        let modules = &*player_ins.chr_ins.modules;
        if modules.action_flag.action_modifiers_flags.dodging() {
            return Some("mid-dodge");
        }
        if modules.ladder.state != LadderState::None {
            return Some("on ladder");
        }
        if matches!(
            modules.throw.throw_node.throw_state,
            ThrowNodeState::InThrowAttacker
                | ThrowNodeState::InThrowTarget
                | ThrowNodeState::DeathAttacker
                | ThrowNodeState::DeathTarget
        ) {
            return Some("mid-throw");
        }
        if modules.action_request.tae_cancels.cancel_disable() {
            return Some("action lockout");
        }
        // `pause_menu_state()` is `true` when the player is allowed to open the pause/equipment
        // menu and `false` while TAE Event 0 action 54 (`DISABLE_START_INPUTS`) locks it out.
        if let Ok(menu_man) = unsafe { CSMenuManImp::instance() }
            && !menu_man
                .player_menu_ctrl
                .chr_menu_flags
                .flags
                .pause_menu_state()
        {
            return Some("menu lockout");
        }
        None
    }

    /// Safely equips the weapon at `inventory_slot` (matching `target_handle`) into `target_slot`
    /// (`ChrAsmSlot::WeaponLeft1..=WeaponRight3`), respecting vanilla lockout states and swapping
    /// cleanly if the weapon is already equipped in another armament slot.
    pub fn execute_hardswap(
        equip_fn: Option<EquipGearFn>,
        player_ins: &PlayerIns,
        equip_data: &mut EquipGameData,
        target_slot: ChrAsmSlot,
        inventory_slot: u32,
        target_handle: GaitemHandle,
    ) -> HardswapOutcome {
        let Some(equip_gear) = equip_fn else {
            return HardswapOutcome::Unavailable;
        };

        let slot_idx = target_slot as u32;
        if slot_idx > ChrAsmSlot::WeaponRight3 as u32 {
            return HardswapOutcome::InvalidSlot;
        }

        if let Some(reason) = hardswap_lockout_reason(player_ins) {
            debug!(reason, slot = slot_idx, "Blocked hardswap during vanilla lockout");
            return HardswapOutcome::LockedOut(reason);
        }

        // Verify the live inventory slot still holds this exact weapon instance (`GaitemHandle`).
        let valid_entry = equip_data
            .equip_inventory_data
            .items_data
            .entry_at_slot(inventory_slot)
            .and_then(|e| e.as_option())
            .is_some_and(|e| e.gaitem_handle == target_handle);
        if !valid_entry {
            warn!(
                inventory_slot,
                handle = %target_handle,
                "Skipped hardswap: inventory entry no longer matches GaitemHandle"
            );
            return HardswapOutcome::InvalidSlot;
        }

        // Clean no-op if already equipped in the target armament slot.
        if equip_data.chr_asm.gaitem_handles[target_slot] == target_handle
            && equip_data.equipment_item_idx_list[target_slot] == inventory_slot
        {
            return HardswapOutcome::AlreadyEquipped;
        }

        // Check if this exact weapon instance is already equipped in another armament slot (0..=5).
        let existing_other_slot = ARMAMENT_SLOTS.into_iter().find(|&s| {
            s != target_slot && equip_data.chr_asm.gaitem_handles[s] == target_handle
        });
        let prev_target_handle = equip_data.chr_asm.gaitem_handles[target_slot];
        let prev_target_inv_slot = equip_data.equipment_item_idx_list[target_slot];

        let raw_handle = target_handle.0;
        unsafe {
            equip_gear(
                equip_data as *mut EquipGameData,
                slot_idx,
                &raw_handle as *const u32,
                inventory_slot,
                1,
                1,
                0,
            );
        }

        // Mirror Elden Ring's Equipment menu swap behavior when moving a weapon from another
        // armament slot so the same `GaitemHandle` is never duplicated across two hand slots:
        // - If the target slot held another inventory weapon, swap it into `other_slot`.
        // - If the target slot was empty/unarmed (`u32::MAX`), unequip `other_slot` to bare fists.
        if let Some(other_slot) = existing_other_slot {
            let prev_is_unarmed = prev_target_inv_slot == u32::MAX;
            let prev_is_valid_weapon = !prev_is_unarmed
                && equip_data
                    .equip_inventory_data
                    .items_data
                    .entry_at_slot(prev_target_inv_slot)
                    .and_then(|e| e.as_option())
                    .is_some_and(|e| e.gaitem_handle == prev_target_handle);
            if prev_is_unarmed || prev_is_valid_weapon {
                let raw_prev = prev_target_handle.0;
                unsafe {
                    equip_gear(
                        equip_data as *mut EquipGameData,
                        other_slot as u32,
                        &raw_prev as *const u32,
                        prev_target_inv_slot,
                        1,
                        1,
                        0,
                    );
                }
            }
        }

        HardswapOutcome::Swapped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lookup_weapon_name_resolves_base_affinity_upgrade_and_custom_overrides() {
        let mut fmg = BTreeMap::new();
        fmg.insert(3_000_000, "Claymore".to_string());
        fmg.insert(33_090_000, "Carian Regal Scepter".to_string());
        // Unique weapon whose own FMG row sits at a +100 offset (should NOT get "Heavy " prefix!).
        fmg.insert(1_000_100, "Special Blade".to_string());

        let mut custom = BTreeMap::new();
        custom.insert(3_000_000, "Custom Greatsword".to_string());
        custom.insert(33_090_010, "My Exact Scepter".to_string());

        // Base weapon +0 and +25 (standard FMG, no custom override).
        assert_eq!(
            lookup_weapon_name(33_090_000, &fmg, &BTreeMap::new()),
            "Carian Regal Scepter"
        );
        assert_eq!(
            lookup_weapon_name(33_090_010, &fmg, &BTreeMap::new()),
            "Carian Regal Scepter +10"
        );

        // Infused weapon (+100 Heavy, +800 Magic, +900 Cold, +1200 Occult) + upgrade suffix.
        assert_eq!(
            lookup_weapon_name(3_000_125, &fmg, &BTreeMap::new()),
            "Heavy Claymore +25"
        );
        assert_eq!(
            lookup_weapon_name(3_000_825, &fmg, &BTreeMap::new()),
            "Magic Claymore +25"
        );
        assert_eq!(
            lookup_weapon_name(3_000_900, &fmg, &BTreeMap::new()),
            "Cold Claymore"
        );
        assert_eq!(
            lookup_weapon_name(3_001_218, &fmg, &BTreeMap::new()),
            "Occult Claymore +18"
        );

        // Direct unupgraded FMG hit does not add a spurious affinity prefix.
        assert_eq!(
            lookup_weapon_name(1_000_105, &fmg, &BTreeMap::new()),
            "Special Blade +5"
        );

        // Custom overrides take precedence over FMG (exact param_id omits duplicate suffix).
        assert_eq!(lookup_weapon_name(33_090_010, &fmg, &custom), "My Exact Scepter");
        assert_eq!(lookup_weapon_name(3_000_025, &fmg, &custom), "Custom Greatsword +25");

        // Unknown weapon ID falls back cleanly with upgrade suffix.
        assert_eq!(lookup_weapon_name(99_990_007, &fmg, &custom), "Weapon #99990000 +7");
        assert_eq!(lookup_weapon_name(99_990_000, &fmg, &custom), "Weapon #99990000");
    }

    // Pins each (source, id candidate) branch of the weapon name lookup on the same infused,
    // upgraded weapon `3_000_125` (Heavy Claymore +25): an exact-id hit is used verbatim, an
    // unupgraded hit gains `+N`, and a base hit gains `+N` plus, for the FMG only, the affinity.
    // Bugs caught: 0, False positives: 0
    #[test]
    fn lookup_weapon_name_formats_each_source_and_id_candidate() {
        let none = BTreeMap::new();
        let name = |fmg: &[(i32, &str)], custom: &[(i32, &str)]| {
            let to_map = |rows: &[(i32, &str)]| {
                rows.iter()
                    .map(|&(id, s)| (id, s.to_string()))
                    .collect::<BTreeMap<_, _>>()
            };
            lookup_weapon_name(3_000_125, &to_map(fmg), &to_map(custom))
        };

        // Custom names: exact, unupgraded, base. A custom base name gets no affinity prefix.
        assert_eq!(name(&[], &[(3_000_125, "Mine")]), "Mine");
        assert_eq!(name(&[], &[(3_000_100, "Mine")]), "Mine +25");
        assert_eq!(name(&[], &[(3_000_000, "Mine")]), "Mine +25");
        // Native names: exact, unupgraded, base (affinity prefix only on the base fallback).
        assert_eq!(name(&[(3_000_125, "Native")], &[]), "Native");
        assert_eq!(name(&[(3_000_100, "Native")], &[]), "Native +25");
        assert_eq!(name(&[(3_000_000, "Native")], &[]), "Heavy Native +25");
        // A custom name at any candidate beats a native name at a more specific one.
        assert_eq!(
            name(&[(3_000_125, "Native")], &[(3_000_000, "Mine")]),
            "Mine +25"
        );
        // Within one source the more specific id wins.
        assert_eq!(
            name(&[(3_000_100, "Unup"), (3_000_000, "Base")], &[]),
            "Unup +25"
        );
        // An unupgraded, uninfused weapon matches its base row with neither suffix nor prefix.
        let fmg = BTreeMap::from([(3_000_000, "Claymore".to_string())]);
        assert_eq!(lookup_weapon_name(3_000_000, &fmg, &none), "Claymore");
        // An infused +0 weapon gets the prefix but no suffix.
        assert_eq!(lookup_weapon_name(3_000_100, &none, &none), "Weapon #3000100");
        assert_eq!(lookup_weapon_name(3_000_100, &fmg, &none), "Heavy Claymore");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn find_equip_gear_offset_requires_unique_match_and_valid_prologue_offset() {
        let mut text = vec![0x90u8; 0x80];
        let func_start = 0x20usize;
        let pat_off = func_start + EQUIP_GEAR_AOB_BACK_OFFSET;
        let sample: [u8; 12] = [
            0x41, 0x8B, 0xF1, 0x49, 0x8B, 0xD8, 0x48, 0x63, 0xEA, 0x48, 0x8B, 0xF9,
        ];
        text[func_start..func_start + EQUIP_GEAR_PROLOGUE_PREFIX.len()]
            .copy_from_slice(&EQUIP_GEAR_PROLOGUE_PREFIX);
        text[pat_off..pat_off + 12].copy_from_slice(&sample);

        assert_eq!(find_equip_gear_offset(&text), Ok(func_start));

        // Duplicate match must fail cleanly instead of guessing.
        let mut dup = text.clone();
        dup.extend_from_slice(&text);
        assert_eq!(
            find_equip_gear_offset(&dup),
            Err(EquipGearScanError::Ambiguous)
        );

        // Missing pattern returns NotFound cleanly.
        assert_eq!(
            find_equip_gear_offset(&[0x90u8; 0x80]),
            Err(EquipGearScanError::NotFound)
        );

        // Match earlier than EQUIP_GEAR_AOB_BACK_OFFSET returns InvalidPrologue cleanly.
        let mut too_early = vec![0x90u8; 0x40];
        too_early[4..16].copy_from_slice(&sample);
        assert_eq!(
            find_equip_gear_offset(&too_early),
            Err(EquipGearScanError::InvalidPrologue)
        );

        // Missing or changed prologue bytes (even at a 16-byte-aligned offset) are rejected.
        let mut bad_prologue = text.clone();
        bad_prologue[func_start] = 0xCC;
        assert_eq!(
            find_equip_gear_offset(&bad_prologue),
            Err(EquipGearScanError::InvalidPrologue)
        );

        // Unaligned prologue offset (shifted by +2 bytes) is rejected.
        let mut unaligned = vec![0x90u8; 0x80];
        let shifted_start = 0x22usize;
        unaligned[shifted_start..shifted_start + EQUIP_GEAR_PROLOGUE_PREFIX.len()]
            .copy_from_slice(&EQUIP_GEAR_PROLOGUE_PREFIX);
        let shifted_pat = shifted_start + EQUIP_GEAR_AOB_BACK_OFFSET;
        unaligned[shifted_pat..shifted_pat + 12].copy_from_slice(&sample);
        assert_eq!(
            find_equip_gear_offset(&unaligned),
            Err(EquipGearScanError::InvalidPrologue)
        );
    }
}
