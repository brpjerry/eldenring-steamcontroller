//! Hardswaps (menu-swap) weapon metadata: weapon param id rounding, upgrade/affinity formatting,
//! and display names. The native `EquipGear` call lives in [`crate::hardswap`].

use std::collections::BTreeMap;

use crate::names::{NameSource, resolve_name};

/// Bare-fist / unarmed placeholder weapon param ID (excluded from the Hardswaps pool).
pub const UNARMED_WEAPON_PARAM_ID: u32 = 110_000;

/// A weapon param id is `base + affinity + upgrade`: the upgrade level (`+0..=+25`) is the last
/// two digits and the affinity offset (`100..=1200`) the two digits above it.
const UPGRADE_DIVISOR: u32 = 100;
const AFFINITY_DIVISOR: u32 = 10_000;

/// `param_id` without its upgrade level: `3_000_125` (Heavy Claymore +25) -> `3_000_100`.
pub fn unupgraded_id(param_id: u32) -> u32 {
    param_id / UPGRADE_DIVISOR * UPGRADE_DIVISOR
}

/// `param_id` without upgrade level or affinity: `3_000_125` -> `3_000_000` (Claymore).
pub fn base_id(param_id: u32) -> u32 {
    param_id / AFFINITY_DIVISOR * AFFINITY_DIVISOR
}

/// The `EquipParamWeapon` row for `param_id`: the unupgraded (infused) row, else the base
/// weapon's row.
#[cfg(windows)]
pub fn weapon_row(
    params: &eldenring::cs::SoloParamRepository,
    param_id: u32,
) -> Option<&eldenring::param::EQUIP_PARAM_WEAPON_ST> {
    use eldenring::cs::EquipParamWeapon;
    params
        .get::<EquipParamWeapon>(unupgraded_id(param_id))
        .or_else(|| params.get::<EquipParamWeapon>(base_id(param_id)))
}

/// Live metadata for one weapon in the Order-of-Acquisition Hardswaps pool.
#[derive(Debug, Clone)]
pub struct HardswapWeaponInfo {
    /// Index in the first-N Order-of-Acquisition Hardswaps pool (`0..N`).
    pub compact_index: usize,
    /// Full inventory slot index (`key_items_capacity + normal_entry_index`).
    pub inventory_slot: u32,
    /// Unique `GaitemHandle` preserving upgrade level, affinity, and Ash of War.
    pub gaitem_handle: u32,
    /// Acquisition order sort ID (`EquipInventoryDataListEntry.sort_id`; lower = earlier in the menu).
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

impl HardswapWeaponInfo {
    /// Whether this weapon is in the active Right-Hand slot (`right_hand`) or the active
    /// Left-Hand slot.
    pub fn equipped_in_active_hand(&self, right_hand: bool) -> bool {
        if right_hand {
            self.equipped_right_active
        } else {
            self.equipped_left_active
        }
    }
}

/// Extracts reinforcement level (`+N`) from an Elden Ring weapon `param_id`.
pub fn weapon_upgrade_level(param_id: u32) -> u8 {
    (param_id % UPGRADE_DIVISOR) as u8
}

/// Maps standard Elden Ring affinity ID offsets (`100..=1200`) to their English prefix.
pub fn weapon_affinity_prefix(param_id: u32) -> Option<&'static str> {
    match unupgraded_id(param_id) - base_id(param_id) {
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
/// Candidates, via [`resolve_name`] (any `[custom_weapon_names]` entry beats the native
/// `WeaponName` FMG): exact `param_id`, then [`unupgraded_id`], then [`base_id`].
///
/// - An exact match is the whole display name.
/// - Any other match gets the ` +N` suffix when upgraded. A native base-id match on an infused
///   weapon also gets the affinity prefix (`"Heavy Claymore +25"`); a custom base-id match does
///   not (`"My Claymore +25"`), since the user named that row.
/// - No match: `"Weapon #<unupgraded>"` with the suffix.
pub fn lookup_weapon_name(
    param_id: u32,
    fmg_names: &BTreeMap<i32, String>,
    custom_names: &BTreeMap<i32, String>,
) -> String {
    let unupgraded = unupgraded_id(param_id);
    let candidates = [param_id, unupgraded, base_id(param_id)];
    let name = match resolve_name(&candidates, custom_names, fmg_names) {
        Some((name, 0, _)) => return name.to_string(),
        Some((name, 2, NameSource::Native)) => match weapon_affinity_prefix(param_id) {
            Some(prefix) => format!("{prefix} {name}"),
            None => name.to_string(),
        },
        Some((name, ..)) => name.to_string(),
        None => format!("Weapon #{unupgraded}"),
    };
    match weapon_upgrade_level(param_id) {
        0 => name,
        level => format!("{name} +{level}"),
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
        assert_eq!(
            lookup_weapon_name(33_090_010, &fmg, &custom),
            "My Exact Scepter"
        );
        assert_eq!(
            lookup_weapon_name(3_000_025, &fmg, &custom),
            "Custom Greatsword +25"
        );

        // Unknown weapon ID falls back cleanly with upgrade suffix.
        assert_eq!(
            lookup_weapon_name(99_990_007, &fmg, &custom),
            "Weapon #99990000 +7"
        );
        assert_eq!(
            lookup_weapon_name(99_990_000, &fmg, &custom),
            "Weapon #99990000"
        );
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
        assert_eq!(
            lookup_weapon_name(3_000_100, &none, &none),
            "Weapon #3000100"
        );
        assert_eq!(lookup_weapon_name(3_000_100, &fmg, &none), "Heavy Claymore");
    }
}
