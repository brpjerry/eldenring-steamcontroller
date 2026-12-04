//! Quick Item (consumable) metadata, usability classification, and display name lookup.
//! The native `GoodsName` table itself is loaded by [`crate::names`].

use std::collections::BTreeMap;

use crate::names::resolve_name;

/// Snapshot of a single equipped Quick Item belt slot, safely transferred from the
/// game thread to the DX12 ImGui overlay thread.
#[derive(Debug, Clone)]
pub struct EquippedConsumableInfo {
    /// 0-based compacted index across currently equipped Quick Items.
    pub compact_index: usize,
    /// True slot index inside `EquipItemData.quick_slots[10]` (written to `selected_quick_slot`).
    pub raw_slot_index: usize,
    /// `EQUIP_PARAM_GOODS_ST` row ID (without `ItemCategory::Goods` upper nibble).
    pub param_id: u32,
    /// Native menu icon ID (`EQUIP_PARAM_GOODS_ST::icon_id`, matching `MENU_Knowledge_XXXXX`).
    pub icon_id: Option<u16>,
    /// Display name for the overlay (`custom_item_names` > native `GoodsName` FMG > fallback).
    pub name: String,
    /// Effective remaining charges/stack count (`0` for empty flasks or depleted items).
    pub quantity: u32,
    /// Base FP cost (`EQUIP_PARAM_GOODS_ST::consume_mp`).
    pub fp_cost: i16,
    /// True for finite-charge consumables and flasks (displays `xN` / `0`); false for infinite
    /// reusable tools (e.g. Spectral Steed Whistle, Lantern, Mimic's Veil, Spirit Ashes).
    pub is_consumable: bool,
    /// True when the player currently has enough FP to use this item.
    pub has_enough_fp: bool,
    /// True when the item can currently be used (`(!is_consumable || quantity > 0) && has_enough_fp`).
    pub can_use: bool,
}

/// Pure classification output for a Quick Item row from `EQUIP_PARAM_GOODS_ST` + inventory count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoodsUsageState {
    pub effective_quantity: u32,
    pub is_consumable: bool,
    pub has_enough_fp: bool,
    pub can_use: bool,
}

/// True when `current_fp` covers an FP cost (`consume_mp` for items, `mp` for spells); a zero or
/// negative cost is always affordable.
pub fn has_enough_fp(fp_cost: i16, current_fp: u32) -> bool {
    fp_cost <= 0 || current_fp >= fp_cost as u32
}

/// Classifies an equipped Quick Item's effective quantity, consumable/reusable type, and usability.
///
/// Elden Ring encodes empty flasks (Crimson, Cerulean, Wondrous Physick) as distinct `Goods` rows
/// where `is_supple_item == true && !is_full_supple_item` even though inventory holds 1 empty bottle.
/// Treating those empty-flask rows as `effective_quantity = 0` keeps their slot stable on the wheel
/// while dimming and blocking accidental empty-flask animations.
#[allow(clippy::too_many_arguments)]
pub fn classify_goods_state(
    is_consume: bool,
    is_supple_item: bool,
    is_full_supple_item: bool,
    supple_type: u8,
    max_num: i16,
    raw_quantity: u32,
    fp_cost: i16,
    current_fp: u32,
) -> GoodsUsageState {
    let is_empty_flask = is_supple_item && !is_full_supple_item;
    let is_flask = is_supple_item || is_full_supple_item || supple_type > 0;
    let is_consumable = is_consume || is_flask || max_num > 1;
    let effective_quantity = if is_empty_flask { 0 } else { raw_quantity };
    let has_enough_fp = has_enough_fp(fp_cost, current_fp);
    let can_use = (!is_consumable || effective_quantity > 0) && has_enough_fp;

    GoodsUsageState {
        effective_quantity,
        is_consumable,
        has_enough_fp,
        can_use,
    }
}

/// Resolves a human-readable display name for a Quick Item `param_id`.
/// Priority: user `[custom_item_names]` override > loaded native `GoodsName` FMG > `"Item #<id>"`.
pub fn lookup_item_name(
    param_id: u32,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> String {
    resolve_name(&[param_id], custom_names, fmg_names).map_or_else(
        || format!("Item #{param_id}"),
        |(name, ..)| name.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn classify_goods_state_handles_flasks_empty_flasks_consumables_and_reusables() {
        // Full Flask of Crimson Tears (+12): is_consume=false, supple=true, full_supple=true, qty=10.
        let full_flask = classify_goods_state(false, true, true, 1, 14, 10, 0, 100);
        assert!(full_flask.is_consumable);
        assert_eq!(full_flask.effective_quantity, 10);
        assert!(full_flask.has_enough_fp);
        assert!(full_flask.can_use);

        // Empty Flask of Crimson Tears (+12): is_consume=false, supple=true, full_supple=false, raw qty=1 bottle.
        let empty_flask = classify_goods_state(false, true, false, 1, 14, 1, 0, 100);
        assert!(empty_flask.is_consumable);
        assert_eq!(empty_flask.effective_quantity, 0);
        assert!(!empty_flask.can_use);

        // Stackable consumable (Boiled Crab): is_consume=true, qty=0 -> depleted.
        let depleted_crab = classify_goods_state(true, false, false, 0, 99, 0, 0, 100);
        assert!(depleted_crab.is_consumable);
        assert_eq!(depleted_crab.effective_quantity, 0);
        assert!(!depleted_crab.can_use);

        // Stackable consumable with stock -> usable.
        let crab = classify_goods_state(true, false, false, 0, 99, 12, 0, 100);
        assert!(crab.is_consumable);
        assert_eq!(crab.effective_quantity, 12);
        assert!(crab.can_use);

        // Reusable zero-FP tool (Spectral Steed Whistle / Lantern): not consumable, always usable.
        let whistle = classify_goods_state(false, false, false, 0, 1, 1, 0, 0);
        assert!(!whistle.is_consumable);
        assert!(whistle.has_enough_fp);
        assert!(whistle.can_use);

        // Reusable FP-cost tool (Wraith Calling Bell / Spirit Ash): gated on FP only.
        let bell_ok = classify_goods_state(false, false, false, 0, 1, 1, 6, 10);
        assert!(!bell_ok.is_consumable);
        assert!(bell_ok.has_enough_fp);
        assert!(bell_ok.can_use);

        let bell_low_fp = classify_goods_state(false, false, false, 0, 1, 1, 6, 4);
        assert!(!bell_low_fp.is_consumable);
        assert!(!bell_low_fp.has_enough_fp);
        assert!(!bell_low_fp.can_use);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn has_enough_fp_treats_non_positive_costs_as_free_and_exact_fp_as_enough() {
        assert!(has_enough_fp(-1, 0));
        assert!(has_enough_fp(0, 0));
        assert!(has_enough_fp(6, 6));
        assert!(!has_enough_fp(6, 5));
        assert!(has_enough_fp(i16::MAX, i16::MAX as u32));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn lookup_item_name_prefers_custom_over_fmg_over_fallback() {
        let mut fmg = BTreeMap::new();
        fmg.insert(1014, "Flask of Crimson Tears +12".to_string());
        fmg.insert(250, "Flask of Wondrous Physick".to_string());

        let mut custom = BTreeMap::new();
        custom.insert(1014, "Estus".to_string());

        assert_eq!(lookup_item_name(1014, &fmg, &custom), "Estus");
        assert_eq!(
            lookup_item_name(250, &fmg, &custom),
            "Flask of Wondrous Physick"
        );
        assert_eq!(lookup_item_name(99999, &fmg, &custom), "Item #99999");
        // Ids above `i32::MAX` cannot be map keys and fall back without panicking.
        assert_eq!(
            lookup_item_name(u32::MAX, &fmg, &custom),
            format!("Item #{}", u32::MAX)
        );
    }
}
