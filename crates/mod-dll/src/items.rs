//! Quick Item (consumable) metadata, usability classification, and asynchronous
//! native localized name loading from Elden Ring's `GoodsName` FMG archives.

use std::collections::BTreeMap;

use crate::bhd::{parse_bnd4, parse_fmg};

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
    let has_enough_fp = fp_cost <= 0 || current_fp >= fp_cost as u32;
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
    if let Ok(id) = i32::try_from(param_id) {
        if let Some(custom) = custom_names.get(&id) {
            return custom.clone();
        }
        if let Some(native) = fmg_names.get(&id) {
            return native.clone();
        }
    }
    format!("Item #{param_id}")
}

/// Extracts and merges matching FMG tables (e.g. `goodsname.fmg`, `goodsname_dlc01.fmg`,
/// `goodsname_dlc02.fmg`) from an uncompressed `BND4` container into `dest` in base -> DLC order.
pub fn merge_fmg_from_bnd4(
    bnd4_bytes: &[u8],
    stem_prefix: &str,
    dest: &mut BTreeMap<i32, String>,
) -> Result<usize, String> {
    let entries = parse_bnd4(bnd4_bytes)?;
    let prefix_lower = stem_prefix.to_ascii_lowercase();
    let base_name = format!("{prefix_lower}.fmg");
    let dlc1_name = format!("{prefix_lower}_dlc01.fmg");
    let dlc2_name = format!("{prefix_lower}_dlc02.fmg");

    let mut matched: Vec<(u8, &[u8])> = Vec::new();
    for entry in entries {
        let file_name = entry
            .name
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&entry.name)
            .to_ascii_lowercase();
        let rank = if file_name == base_name {
            Some(0u8)
        } else if file_name == dlc1_name {
            Some(1u8)
        } else if file_name == dlc2_name {
            Some(2u8)
        } else {
            None
        };
        if let Some(r) = rank {
            matched.push((r, entry.data));
        }
    }
    matched.sort_by_key(|&(rank, _)| rank);

    let mut merged_count = 0usize;
    for (_, fmg_bytes) in matched {
        let table = parse_fmg(fmg_bytes)?;
        merged_count += table.len();
        dest.extend(table);
    }
    Ok(merged_count)
}

#[cfg(windows)]
pub mod runtime {
    use std::collections::BTreeMap;
    use std::fs::{self, File};
    use std::path::Path;
    use std::sync::Arc;

    use tracing::{debug, info, warn};

    use crate::bhd::{
        Bhd5Archive, DcxPayload, decompress_dcx_deflate, decrypt_bhd5, extract_rsa_keys_from_reader,
        parse_dcx,
    };
    use crate::icons::{OodleDecompressor, resolve_exe_path};
    use crate::items::merge_fmg_from_bnd4;
    use crate::state::SharedState;

    const MSGBND_FILES: [&str; 3] = [
        "item.msgbnd.dcx",
        "item_dlc01.msgbnd.dcx",
        "item_dlc02.msgbnd.dcx",
    ];

    /// Spawns a one-shot background worker thread to load native localized `GoodsName` and
    /// `WeaponName` FMG strings in a single pass over loose/me3 `msg/` overrides or
    /// `Data0.bhd`/`Data0.bdt` without ever blocking `GameFlowStep` or DX12 `Present`.
    pub fn spawn_fmg_name_loader(shared: Arc<SharedState>) {
        let spawn = std::thread::Builder::new()
            .name("er-sc-fmg".to_string())
            .spawn(move || {
                let Some(exe_path) = resolve_exe_path() else {
                    warn!("Could not resolve eldenring.exe path for FMG name loader");
                    return;
                };
                let Some(game_dir) = exe_path.parent() else {
                    return;
                };
                let (goods, weapons) = load_goods_and_weapon_names_from_game(game_dir, &exe_path);
                let goods_count = goods.len();
                let weapons_count = weapons.len();
                if goods_count > 0 {
                    if let Ok(mut guard) = shared.goods_names.write() {
                        *guard = goods;
                    }
                    info!(count = goods_count, "Loaded native Elden Ring GoodsName FMG entries");
                } else {
                    warn!("No native GoodsName FMG entries loaded; using fallback item names");
                }
                if weapons_count > 0 {
                    if let Ok(mut guard) = shared.weapon_names.write() {
                        *guard = weapons;
                    }
                    info!(count = weapons_count, "Loaded native Elden Ring WeaponName FMG entries");
                } else {
                    warn!("No native WeaponName FMG entries loaded; using fallback weapon names");
                }
            });
        if let Err(e) = spawn {
            warn!("Failed to spawn FMG name loader thread: {e}");
        }
    }

    pub(crate) fn load_goods_and_weapon_names_from_game(
        game_dir: &Path,
        exe_path: &Path,
    ) -> (BTreeMap<i32, String>, BTreeMap<i32, String>) {
        let oodle = OodleDecompressor::load(Some(game_dir));
        let mut loose_goods = BTreeMap::new();
        let mut loose_weapons = BTreeMap::new();

        // 1. Prefer loose / me3-redirected `msg/engus/item*.msgbnd.dcx`.
        let loose_dir = game_dir.join("msg").join("engus");
        let mut loaded_loose = [false; 3];
        for (idx, filename) in MSGBND_FILES.iter().enumerate() {
            let path = loose_dir.join(filename);
            if let Ok(raw) = fs::read(&path) {
                match decompress_dcx_payload(&raw, oodle.as_ref()) {
                    Ok(bnd) => {
                        let g = merge_fmg_from_bnd4(&bnd, "goodsname", &mut loose_goods);
                        let w = merge_fmg_from_bnd4(&bnd, "weaponname", &mut loose_weapons);
                        match (g, w) {
                            (Ok(g), Ok(w)) if g > 0 || w > 0 => {
                                loaded_loose[idx] = true;
                                debug!(
                                    file = filename,
                                    goods = g,
                                    weapons = w,
                                    "Loaded loose FMG entries"
                                );
                            }
                            (Ok(_), Ok(_)) => {}
                            (Err(e), _) | (_, Err(e)) => {
                                warn!(path = %path.display(), "Failed parsing loose msgbnd: {e}");
                            }
                        }
                    }
                    Err(e) => warn!(path = %path.display(), "Failed parsing loose msgbnd: {e}"),
                }
            }
        }
        if loaded_loose.iter().all(|&ok| ok) {
            return (loose_goods, loose_weapons);
        }

        // 2. Load any missing base/DLC msgbnd files from packed `Data0.bhd` / `Data0.bdt`.
        let (archive, mut bdt_file) = match open_data0(game_dir, exe_path) {
            Ok(opened) => opened,
            Err(e) => {
                warn!("Data0 archive unavailable for FMG names: {e}");
                return (loose_goods, loose_weapons);
            }
        };

        let mut packed_goods = BTreeMap::new();
        let mut packed_weapons = BTreeMap::new();
        for (idx, filename) in MSGBND_FILES.iter().enumerate() {
            if loaded_loose[idx] {
                continue;
            }
            let vpath = format!("/msg/engus/{filename}");
            let Some(entry) = archive.find_entry(&vpath) else {
                continue;
            };
            match archive
                .read_entry(&mut bdt_file, &entry)
                .and_then(|raw| decompress_dcx_payload(&raw, oodle.as_ref()))
            {
                Ok(bnd) => {
                    let g = merge_fmg_from_bnd4(&bnd, "goodsname", &mut packed_goods);
                    let w = merge_fmg_from_bnd4(&bnd, "weaponname", &mut packed_weapons);
                    match (g, w) {
                        (Ok(gc), Ok(wc)) => debug!(
                            file = filename,
                            goods = gc,
                            weapons = wc,
                            "Loaded Data0 FMG entries"
                        ),
                        (Err(e), _) | (_, Err(e)) => {
                            warn!(vpath, "Failed parsing packed FMG tables: {e}")
                        }
                    }
                }
                Err(e) => warn!(vpath, "Failed loading packed msgbnd: {e}"),
            }
        }

        // Keep loose/me3 overrides higher priority than packed Data0 entries.
        packed_goods.extend(loose_goods);
        packed_weapons.extend(loose_weapons);
        (packed_goods, packed_weapons)
    }

    fn open_data0(game_dir: &Path, exe_path: &Path) -> Result<(Bhd5Archive, File), String> {
        let exe_file =
            File::open(exe_path).map_err(|e| format!("open eldenring.exe failed: {e}"))?;
        let keys = extract_rsa_keys_from_reader(exe_file)?;
        if keys.is_empty() {
            return Err("no RSA public keys found in eldenring.exe".to_string());
        }
        let bhd_raw = fs::read(game_dir.join("Data0.bhd"))
            .map_err(|e| format!("read Data0.bhd failed: {e}"))?;
        let archive = Bhd5Archive::parse(decrypt_bhd5(&bhd_raw, &keys)?)?;
        let bdt_file = File::open(game_dir.join("Data0.bdt"))
            .map_err(|e| format!("open Data0.bdt failed: {e}"))?;
        Ok((archive, bdt_file))
    }

    fn decompress_dcx_payload(
        raw: &[u8],
        oodle: Option<&OodleDecompressor>,
    ) -> Result<Vec<u8>, String> {
        match parse_dcx(raw)? {
            DcxPayload::Raw(slice) => Ok(slice.to_vec()),
            DcxPayload::Deflate {
                uncompressed_size,
                compressed,
            } => decompress_dcx_deflate(compressed, uncompressed_size),
            DcxPayload::Kraken {
                uncompressed_size,
                compressed,
            } => {
                let oodle =
                    oodle.ok_or_else(|| "Oodle decompressor unavailable for KRAK msgbnd".to_string())?;
                oodle.decompress(compressed, uncompressed_size)
            }
        }
    }
}

#[cfg(windows)]
pub use runtime::spawn_fmg_name_loader;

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
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn merge_fmg_from_bnd4_applies_base_then_dlc01_then_dlc02_priority() {
        let build_fmg = |pairs: &[(i32, &str)]| -> Vec<u8> {
            let groups_off = 40usize;
            let offsets_off = groups_off + pairs.len() * 16;
            let strings_base = offsets_off + pairs.len() * 8;
            let mut string_blob = Vec::new();
            let mut str_offsets = Vec::new();
            for &(_, text) in pairs {
                str_offsets.push((strings_base + string_blob.len()) as u64);
                let encoded: Vec<u8> = text
                    .encode_utf16()
                    .chain(std::iter::once(0u16))
                    .flat_map(u16::to_le_bytes)
                    .collect();
                string_blob.extend_from_slice(&encoded);
            }
            let total_len = strings_base + string_blob.len();
            let mut buf = vec![0u8; offsets_off];
            buf[2] = 2;
            buf[4..8].copy_from_slice(&(total_len as i32).to_le_bytes());
            buf[8] = 1;
            buf[12..16].copy_from_slice(&(pairs.len() as i32).to_le_bytes());
            buf[16..20].copy_from_slice(&(pairs.len() as i32).to_le_bytes());
            buf[20..24].copy_from_slice(&0xFFi32.to_le_bytes());
            buf[24..32].copy_from_slice(&(offsets_off as u64).to_le_bytes());
            for (i, &(id, _)) in pairs.iter().enumerate() {
                let g = groups_off + i * 16;
                buf[g..g + 4].copy_from_slice(&(i as i32).to_le_bytes());
                buf[g + 4..g + 8].copy_from_slice(&id.to_le_bytes());
                buf[g + 8..g + 12].copy_from_slice(&id.to_le_bytes());
            }
            for off in str_offsets {
                buf.extend_from_slice(&off.to_le_bytes());
            }
            buf.extend_from_slice(&string_blob);
            buf
        };

        // Put DLC02 BEFORE base in the BND4 directory to verify rank sorting overrides order.
        let dlc2_fmg = build_fmg(&[(1000, "DLC02 Override"), (2000, "Hefty Fire Pot")]);
        let base_fmg = build_fmg(&[(1000, "Base Name"), (1050, "Flask of Cerulean Tears")]);
        let unrelated_fmg = build_fmg(&[(1000, "Wrong Table")]);

        let files: Vec<(&str, &[u8])> = vec![
            ("msg\\engUS\\GoodsName_dlc02.fmg", &dlc2_fmg),
            ("msg\\engUS\\GoodsName.fmg", &base_fmg),
            ("msg\\engUS\\WeaponName.fmg", &unrelated_fmg),
        ];

        let header_size = 64usize;
        let entry_size = 32usize;
        let mut names_blob = Vec::new();
        let mut name_offs = Vec::new();
        let names_base = header_size + files.len() * entry_size;
        for &(name, _) in &files {
            name_offs.push((names_base + names_blob.len()) as u32);
            let encoded: Vec<u8> = name
                .encode_utf16()
                .chain(std::iter::once(0u16))
                .flat_map(u16::to_le_bytes)
                .collect();
            names_blob.extend_from_slice(&encoded);
        }
        let data_base = names_base + names_blob.len();
        let mut data_blob = Vec::new();
        let mut data_offs = Vec::new();
        for &(_, bytes) in &files {
            data_offs.push((data_base + data_blob.len()) as u64);
            data_blob.extend_from_slice(bytes);
        }

        let mut bnd4 = vec![0u8; header_size];
        bnd4[0..4].copy_from_slice(b"BND4");
        bnd4[10] = 0; // bit_big_endian = true (header byte is stored inverted)
        bnd4[12..16].copy_from_slice(&(files.len() as u32).to_le_bytes());
        bnd4[16..24].copy_from_slice(&(header_size as u64).to_le_bytes());
        bnd4[32..40].copy_from_slice(&(entry_size as u64).to_le_bytes());
        bnd4[48] = 1;
        bnd4[49] = 0x16;

        for (i, &(_, bytes)) in files.iter().enumerate() {
            let mut e = [0u8; 32];
            e[0] = 0x40;
            e[4..8].copy_from_slice(&(-1i32).to_le_bytes());
            e[8..16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            e[16..24].copy_from_slice(&data_offs[i].to_le_bytes());
            e[24..28].copy_from_slice(&(i as i32).to_le_bytes());
            e[28..32].copy_from_slice(&name_offs[i].to_le_bytes());
            bnd4.extend_from_slice(&e);
        }
        bnd4.extend_from_slice(&names_blob);
        bnd4.extend_from_slice(&data_blob);

        let mut merged = BTreeMap::new();
        let count = merge_fmg_from_bnd4(&bnd4, "goodsname", &mut merged)
            .expect("BND4 FMG merge should succeed");
        assert_eq!(count, 4);
        assert_eq!(merged.get(&1000).map(String::as_str), Some("DLC02 Override"));
        assert_eq!(
            merged.get(&1050).map(String::as_str),
            Some("Flask of Cerulean Tears")
        );
        assert_eq!(merged.get(&2000).map(String::as_str), Some("Hefty Fire Pot"));

        let mut weapons = BTreeMap::new();
        let w_count = merge_fmg_from_bnd4(&bnd4, "weaponname", &mut weapons)
            .expect("BND4 WeaponName FMG merge should succeed");
        assert_eq!(w_count, 1);
        assert_eq!(weapons.get(&1000).map(String::as_str), Some("Wrong Table"));
    }

    // Bugs caught: 0, False positives: 0
    #[cfg(windows)]
    #[test]
    #[ignore = "requires local Elden Ring install via ER_GAME_DIR"]
    fn loads_real_goods_names_from_game_archive() {
        let game_dir = std::path::PathBuf::from(
            std::env::var("ER_GAME_DIR").expect("set ER_GAME_DIR to Elden Ring Game directory"),
        );
        let exe_path = game_dir.join("eldenring.exe");
        let (goods, weapons) = runtime::load_goods_and_weapon_names_from_game(&game_dir, &exe_path);
        assert!(
            goods.len() > 500,
            "expected >500 native GoodsName entries, got {}",
            goods.len()
        );
        assert!(
            goods.values().any(|v| v.contains("Flask of Crimson Tears")),
            "expected Flask of Crimson Tears in loaded GoodsName entries"
        );
        assert!(
            weapons.len() > 200,
            "expected >200 native WeaponName entries, got {}",
            weapons.len()
        );
        assert!(
            weapons.values().any(|v| v == "Claymore"),
            "expected Claymore in loaded WeaponName entries"
        );
    }
}
