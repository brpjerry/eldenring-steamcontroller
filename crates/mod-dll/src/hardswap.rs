//! Weapon hardswaps through the game's own `EquipGameData::EquipGear`: resolving it by AOB scan
//! of the running executable, the vanilla menu-swap lockouts, and the swap itself.

/// Relative offset from the `EquipGear` AOB pattern match back to the function prologue.
pub const EQUIP_GEAR_AOB_BACK_OFFSET: usize = 0x17;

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
                write!(
                    f,
                    "EquipGear AOB match is not at a valid 16-byte-aligned prologue"
                )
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

/// Outcome of attempting a safe weapon hardswap into an armament slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardswapOutcome {
    Swapped,
    AlreadyEquipped,
    LockedOut(&'static str),
    Unavailable,
    /// The target is not an armament slot, or the inventory slot no longer holds the weapon
    /// instance. Callers treat both the same (the pooled entry is stale), so they share one
    /// variant.
    InvalidSlot,
}

impl HardswapOutcome {
    /// The Diagnostics "Last Action" text for this outcome of swapping the weapon `name` into
    /// the hand labeled `hand` (`RH` / `LH`).
    pub fn summary(self, hand: &str, name: &str) -> String {
        match self {
            Self::Swapped => format!("Hardswap {hand}: {name}"),
            Self::AlreadyEquipped => format!("Already in {hand}: {name}"),
            Self::LockedOut(reason) => format!("Hardswap blocked ({reason}): {name}"),
            Self::Unavailable => "Hardswap unavailable (EquipGear not resolved)".to_string(),
            Self::InvalidSlot => format!("Hardswap stale slot: {name}"),
        }
    }
}

#[cfg(windows)]
pub mod runtime {
    use eldenring::cs::{
        CSMenuManImp, ChrAsmSlot, EquipGameData, GaitemHandle, LadderState, PlayerIns,
        ThrowNodeState,
    };
    use fromsoftware_shared::FromStatic;
    use fromsoftware_shared::program::Program;
    use pelite::image::IMAGE_SCN_MEM_EXECUTE;
    use pelite::pe64::Pe;
    use tracing::{debug, info, warn};

    use super::{EquipGearScanError, HardswapOutcome, find_equip_gear_offset};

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
    pub type EquipGearFn =
        unsafe extern "C" fn(*mut EquipGameData, u32, *const u32, u32, u8, u8, u8);

    /// Scans the executable sections of the running `eldenring.exe` image to resolve
    /// `EquipGameData::EquipGear`. Returns `Err(reason)` cleanly if the signature cannot be
    /// uniquely resolved on a future patch.
    pub fn resolve_equip_gear_fn() -> Result<EquipGearFn, String> {
        let program = Program::current();
        let mut resolved: Option<(*const u8, usize)> = None;

        for section in program.section_headers() {
            if section.Characteristics & IMAGE_SCN_MEM_EXECUTE == 0 || section.VirtualSize < 0x100 {
                continue;
            }
            let code = program
                .get_section_bytes(section)
                .map_err(|e| format!("unreadable executable section: {e}"))?;
            match find_equip_gear_offset(code) {
                Ok(func_off) => {
                    if resolved.is_some() {
                        return Err(
                            "EquipGear AOB matched across multiple executable sections".to_string()
                        );
                    }
                    let rva = section.VirtualAddress as usize + func_off;
                    resolved = Some((code[func_off..].as_ptr(), rva));
                }
                Err(
                    err @ (EquipGearScanError::Ambiguous | EquipGearScanError::InvalidPrologue),
                ) => {
                    return Err(err.to_string());
                }
                Err(EquipGearScanError::NotFound | EquipGearScanError::SectionTooSmall) => {}
            }
        }

        // Logged only once every section has been checked, so a later ambiguity or error never
        // follows a "resolved" line.
        let (entry, rva) = resolved
            .ok_or_else(|| "EquipGear AOB pattern not found in executable sections".to_string())?;
        info!(
            rva = format!("0x{rva:x}"),
            "Resolved native Elden Ring EquipGear function for Hardswaps"
        );
        Ok(unsafe { std::mem::transmute::<*const u8, EquipGearFn>(entry) })
    }

    /// Checks Elden Ring's vanilla menu-swap lockout states (dead, mid-roll, mid-throw/riposte,
    /// ladder, or TAE global cancel/menu disable) so hardswaps never force-mutate equipment
    /// during animations where the native Equipment menu would disallow swapping.
    pub fn hardswap_lockout_reason(player_ins: &PlayerIns) -> Option<&'static str> {
        let modules = &*player_ins.chr_ins.modules;
        // None of the checks below looks at HP, so a dead player that is still `main_player`
        // (death animation, "YOU DIED") would otherwise pass.
        if modules.data.hp <= 0 {
            return Some("dead");
        }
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
        let equip = |data: &mut EquipGameData, slot: u32, handle: GaitemHandle, inv_slot: u32| {
            // Force-equip and update the inventory entries, as the Equipment menu does.
            unsafe { equip_gear(data, slot, &handle.0, inv_slot, 1, 1, 0) }
        };

        let slot_idx = target_slot as u32;
        if slot_idx > ChrAsmSlot::WeaponRight3 as u32 {
            return HardswapOutcome::InvalidSlot;
        }

        if let Some(reason) = hardswap_lockout_reason(player_ins) {
            debug!(
                reason,
                slot = slot_idx,
                "Blocked hardswap during vanilla lockout"
            );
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
        let existing_other_slot = ARMAMENT_SLOTS
            .into_iter()
            .find(|&s| s != target_slot && equip_data.chr_asm.gaitem_handles[s] == target_handle);
        let prev_target_handle = equip_data.chr_asm.gaitem_handles[target_slot];
        let prev_target_inv_slot = equip_data.equipment_item_idx_list[target_slot];

        equip(equip_data, slot_idx, target_handle, inventory_slot);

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
                equip(
                    equip_data,
                    other_slot as u32,
                    prev_target_handle,
                    prev_target_inv_slot,
                );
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
    fn hardswap_summary_gives_each_outcome_its_diagnostics_text() {
        let summary = |outcome: HardswapOutcome| outcome.summary("LH", "Claymore +3");
        assert_eq!(
            summary(HardswapOutcome::Swapped),
            "Hardswap LH: Claymore +3"
        );
        assert_eq!(
            summary(HardswapOutcome::AlreadyEquipped),
            "Already in LH: Claymore +3"
        );
        assert_eq!(
            summary(HardswapOutcome::LockedOut("mid-dodge")),
            "Hardswap blocked (mid-dodge): Claymore +3"
        );
        assert_eq!(
            summary(HardswapOutcome::Unavailable),
            "Hardswap unavailable (EquipGear not resolved)"
        );
        assert_eq!(
            summary(HardswapOutcome::InvalidSlot),
            "Hardswap stale slot: Claymore +3"
        );
        assert_eq!(
            HardswapOutcome::Swapped.summary("RH", "Staff"),
            "Hardswap RH: Staff"
        );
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
