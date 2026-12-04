//! Attuned spell snapshot and display name lookup.

use std::collections::BTreeMap;

pub use er_sc_core::SpellSchool;

use crate::names::resolve_name;

/// Snapshot of a single attuned player spell, safely transferred from the game thread
/// to the DX12 ImGui overlay thread.
#[derive(Debug, Clone)]
pub struct AttunedSpellInfo {
    /// 0-based compacted index across currently attuned spells.
    pub compact_index: usize,
    /// True index inside `EquipMagicData.entries[14]` (written to `selected_slot`).
    pub raw_slot_index: usize,
    /// `MAGIC_PARAM_ST` / `EQUIP_PARAM_GOODS_ST` row ID.
    pub param_id: i32,
    /// Native menu icon ID (`EQUIP_PARAM_GOODS_ST::icon_id`, matching `MENU_Knowledge_XXXXX`).
    pub icon_id: Option<u16>,
    /// Display name for the overlay.
    pub name: String,
    /// Sorcery vs. Incantation (from `MAGIC_PARAM_ST::ez_state_behavior_type`).
    pub school: SpellSchool,
    /// Base FP cost (`MAGIC_PARAM_ST::mp`).
    pub fp_cost: i16,
    /// Whether this spell has a charged cast cost (`mp_charge > 0`).
    pub chargeable: bool,
    /// Memory slots occupied (1..=3).
    pub slot_length: u8,
    /// Whether the player currently has enough FP to cast this spell.
    pub has_enough_fp: bool,
}

/// Resolves a display name for an attuned spell `param_id`. Spells are `EquipParamGoods` rows
/// with the same id as their `Magic` row, so the native name is in `GoodsName`.
/// Priority: user `[custom_spell_names]` override > loaded native `GoodsName` FMG > `"Spell #<id>"`.
pub fn lookup_spell_name(
    param_id: i32,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> String {
    resolve_name(&[param_id], custom_names, fmg_names).map_or_else(
        || format!("Spell #{param_id}"),
        |(name, ..)| name.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lookup_spell_name_prefers_custom_then_goods_fmg_then_id_fallback() {
        let goods = BTreeMap::from([
            (4000, "Glintstone Pebble".to_string()),
            (2004320, "Rellana's Twin Moons".to_string()),
        ]);
        let custom = BTreeMap::from([
            (4000, "Super Pebble".to_string()),
            (99999, "Custom Overhaul Spell".to_string()),
        ]);
        let none = BTreeMap::new();

        assert_eq!(lookup_spell_name(4000, &goods, &none), "Glintstone Pebble");
        assert_eq!(lookup_spell_name(2004320, &goods, &custom), "Rellana's Twin Moons");
        assert_eq!(lookup_spell_name(4000, &goods, &custom), "Super Pebble");
        assert_eq!(lookup_spell_name(99999, &goods, &custom), "Custom Overhaul Spell");
        assert_eq!(lookup_spell_name(123456, &goods, &custom), "Spell #123456");
        // While the FMG loader is still running, names fall back to the id; overrides still apply.
        assert_eq!(lookup_spell_name(4000, &none, &none), "Spell #4000");
        assert_eq!(lookup_spell_name(4000, &none, &custom), "Super Pebble");
    }
}
