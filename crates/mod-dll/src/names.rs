//! Native localized spell, item and weapon names: the `GoodsName` and `WeaponName` FMG tables
//! inside Elden Ring's `item*.msgbnd.dcx` binders, loaded once on a background thread.

use std::collections::BTreeMap;

use crate::bhd::{Bnd4Entry, parse_bnd4, parse_fmg};

/// `(GoodsName, WeaponName)` tables keyed by param row id.
pub type ItemNames = (BTreeMap<i32, String>, BTreeMap<i32, String>);

/// Parses one uncompressed msgbnd `BND4` once and merges its `GoodsName` and `WeaponName` tables
/// into `names`. Returns the entries merged per table. Both tables are attempted, so a corrupt
/// one does not keep the other out; its error is still returned.
pub fn merge_item_names(
    bnd4_bytes: &[u8],
    names: &mut ItemNames,
) -> Result<(usize, usize), String> {
    let entries = parse_bnd4(bnd4_bytes)?;
    let goods = merge_fmg_tables(&entries, "goodsname", &mut names.0);
    let weapons = merge_fmg_tables(&entries, "weaponname", &mut names.1);
    Ok((goods?, weapons?))
}

/// Merges `<stem>.fmg`, `<stem>_dlc01.fmg` and `<stem>_dlc02.fmg` from a msgbnd's entries into
/// `dest` in that order, so a later table wins, whatever their order in the binder.
fn merge_fmg_tables(
    entries: &[Bnd4Entry<'_>],
    stem: &str,
    dest: &mut BTreeMap<i32, String>,
) -> Result<usize, String> {
    let ranked_names = [
        format!("{stem}.fmg"),
        format!("{stem}_dlc01.fmg"),
        format!("{stem}_dlc02.fmg"),
    ];
    let mut matched: Vec<(usize, &[u8])> = Vec::new();
    for entry in entries {
        let file_name = entry
            .name
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&entry.name)
            .to_ascii_lowercase();
        if let Some(rank) = ranked_names.iter().position(|name| *name == file_name) {
            matched.push((rank, entry.data));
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

/// Which table [`resolve_name`] found a name in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    /// A user `[custom_*_names]` override.
    Custom,
    /// The game's own name table.
    Native,
}

/// Finds a display name for the first of `ids` present in `custom`, else the first present in
/// `native`, so a custom name for any candidate beats a native one. Returns the name, the index
/// in `ids` of the candidate that matched, and its table. An id that does not fit the `i32` map
/// keys never matches.
pub fn resolve_name<'a, I: Copy + TryInto<i32>>(
    ids: &[I],
    custom: &'a BTreeMap<i32, String>,
    native: &'a BTreeMap<i32, String>,
) -> Option<(&'a str, usize, NameSource)> {
    [(custom, NameSource::Custom), (native, NameSource::Native)]
        .into_iter()
        .find_map(|(names, source)| {
            ids.iter().enumerate().find_map(|(index, &id)| {
                let name = names.get(&id.try_into().ok()?)?;
                Some((name.as_str(), index, source))
            })
        })
}

#[cfg(windows)]
mod runtime {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::{Arc, OnceLock};

    use tracing::{debug, info, warn};

    use super::{ItemNames, merge_item_names};
    use crate::game_files::GameFiles;
    use crate::state::SharedState;

    const MSGBND_FILES: [&str; 3] = [
        "item.msgbnd.dcx",
        "item_dlc01.msgbnd.dcx",
        "item_dlc02.msgbnd.dcx",
    ];

    /// Spawns a one-shot background worker thread to load native localized `GoodsName` and
    /// `WeaponName` FMG strings without ever blocking `GameFlowStep` or DX12 `Present`.
    pub fn spawn_fmg_name_loader(shared: Arc<SharedState>) {
        let spawn = std::thread::Builder::new()
            .name("er-sc-fmg".to_string())
            .spawn(move || {
                let Some(files) = GameFiles::get() else {
                    warn!("Could not resolve eldenring.exe path for FMG name loader");
                    return;
                };
                let (goods, weapons) = load_item_names(files);
                publish("GoodsName", "item and spell", goods, &shared.goods_names);
                publish("WeaponName", "weapon", weapons, &shared.weapon_names);
            });
        if let Err(e) = spawn {
            warn!("Failed to spawn FMG name loader thread: {e}");
        }
    }

    fn publish(
        table: &str,
        kind: &str,
        names: BTreeMap<i32, String>,
        dest: &OnceLock<BTreeMap<i32, String>>,
    ) {
        if names.is_empty() {
            warn!("No native {table} FMG entries loaded; using fallback {kind} names");
            return;
        }
        let count = names.len();
        // The loader runs once, so the table cannot already be set.
        let _ = dest.set(names);
        info!(count, "Loaded native Elden Ring {table} FMG entries");
    }

    /// Loads both name tables from the three `msg/engus/item*.msgbnd.dcx` binders. Each loose
    /// (or me3-redirected) binder in the game directory is tried first; a read or parse error or
    /// an empty result falls back to the packed copy in `Data0`, which is only opened when
    /// needed. Loose entries merged before such an error stay, with loose priority.
    ///
    /// For an id defined more than once, the winner is, highest priority first:
    /// 1. a loose binder over a packed one (even a loose base binder over a packed DLC one);
    /// 2. `item_dlc02` over `item_dlc01` over `item`;
    /// 3. inside one binder, the `_dlc02` FMG over `_dlc01` over the base FMG.
    pub(crate) fn load_item_names(files: &GameFiles) -> ItemNames {
        let mut loose = ItemNames::default();
        let mut packed = ItemNames::default();
        let mut data0 = None;
        for filename in MSGBND_FILES {
            let path = files.dir.join("msg").join("engus").join(filename);
            if let Ok(raw) = fs::read(&path) {
                let merged = files
                    .decompress_dcx(&raw)
                    .and_then(|bnd| merge_item_names(&bnd, &mut loose));
                match merged {
                    Ok((goods, weapons)) if goods > 0 || weapons > 0 => {
                        debug!(file = filename, goods, weapons, "Loaded loose FMG entries");
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) => warn!(path = %path.display(), "Failed parsing loose msgbnd: {e}"),
                }
            }

            // Not usable as a loose file: read this binder from Data0 instead.
            let opened = data0.get_or_insert_with(|| {
                files
                    .open_data0()
                    .map_err(|e| warn!("Data0 archive unavailable for FMG names: {e}"))
                    .ok()
            });
            let Some((archive, bdt_file)) = opened else {
                continue;
            };
            let vpath = format!("/msg/engus/{filename}");
            let Some(entry) = archive.find_entry(&vpath) else {
                continue;
            };
            let merged = archive
                .read_entry(bdt_file, &entry)
                .and_then(|raw| merge_item_names(&files.decompress_dcx(&raw)?, &mut packed));
            match merged {
                Ok((goods, weapons)) => {
                    debug!(file = filename, goods, weapons, "Loaded Data0 FMG entries")
                }
                Err(e) => warn!(vpath, "Failed loading packed msgbnd: {e}"),
            }
        }

        // `append` lets loose entries replace packed ones, and is a swap when nothing was packed.
        packed.0.append(&mut loose.0);
        packed.1.append(&mut loose.1);
        packed
    }
}

#[cfg(windows)]
pub use runtime::spawn_fmg_name_loader;

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn resolve_name_tries_every_custom_candidate_before_native_and_reports_the_match() {
        let custom = BTreeMap::from([(30, "custom 30".to_string())]);
        let native = BTreeMap::from([(10, "native 10".to_string()), (30, "native 30".to_string())]);

        assert_eq!(
            resolve_name(&[10u32, 20, 30], &custom, &native),
            Some(("custom 30", 2, NameSource::Custom))
        );
        assert_eq!(
            resolve_name(&[20u32, 10], &custom, &native),
            Some(("native 10", 1, NameSource::Native))
        );
        assert_eq!(resolve_name(&[20u32], &custom, &native), None);
        // Signed ids work as-is; unsigned ids beyond the `i32` keys are skipped, not wrapped.
        assert_eq!(
            resolve_name(&[10i32], &custom, &native),
            Some(("native 10", 0, NameSource::Native))
        );
        assert_eq!(
            resolve_name(&[u32::MAX, 10], &custom, &native),
            Some(("native 10", 1, NameSource::Native))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn merge_item_names_applies_base_then_dlc01_then_dlc02_priority() {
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

        // Names from an earlier binder are replaced where this binder defines the id, else kept.
        let mut names = ItemNames::default();
        names.0.insert(2000, "Earlier Binder Fire Pot".to_string());
        names.0.insert(3000, "Earlier Binder Only".to_string());
        let counts = merge_item_names(&bnd4, &mut names).expect("BND4 FMG merge should succeed");
        assert_eq!(counts, (4, 1));
        let (merged, weapons) = names;
        assert_eq!(
            merged.get(&1000).map(String::as_str),
            Some("DLC02 Override")
        );
        assert_eq!(
            merged.get(&1050).map(String::as_str),
            Some("Flask of Cerulean Tears")
        );
        assert_eq!(
            merged.get(&2000).map(String::as_str),
            Some("Hefty Fire Pot")
        );
        assert_eq!(
            merged.get(&3000).map(String::as_str),
            Some("Earlier Binder Only")
        );
        assert_eq!(weapons.len(), 1);
        assert_eq!(weapons.get(&1000).map(String::as_str), Some("Wrong Table"));

        assert!(merge_item_names(&bnd4[..40], &mut ItemNames::default()).is_err());
    }

    // Bugs caught: 0, False positives: 0
    #[cfg(windows)]
    #[test]
    #[ignore = "requires local Elden Ring install via ER_GAME_DIR"]
    fn loads_real_goods_names_from_game_archive() {
        use std::io::{Seek, SeekFrom};

        let game_dir = std::path::PathBuf::from(
            std::env::var("ER_GAME_DIR").expect("set ER_GAME_DIR to Elden Ring Game directory"),
        );
        let files = crate::game_files::GameFiles::new(game_dir.join("eldenring.exe"))
            .expect("game directory");

        // What the two worker threads rely on: one parsed index, a file cursor each.
        let (index_a, mut bdt_a) = files.open_data0().expect("open Data0");
        let (index_b, mut bdt_b) = files.open_data0().expect("open Data0 again");
        assert!(
            std::ptr::eq(index_a, index_b),
            "Data0.bhd must be parsed once"
        );
        bdt_a.seek(SeekFrom::Start(4096)).expect("seek");
        assert_eq!(bdt_b.stream_position().expect("position"), 0);

        let (goods, weapons) = runtime::load_item_names(&files);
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
        // Shadow of the Erdtree names are in the DLC binders only, not in `item.msgbnd.dcx`.
        assert_eq!(
            goods.get(&2010000).map(String::as_str),
            Some("Scadutree Fragment")
        );
        // Spell names come from `GoodsName` under the `Magic` row id: a sorcery, an
        // incantation, and a Shadow of the Erdtree sorcery.
        for (id, spell) in [
            (4000, "Glintstone Pebble"),
            (6000, "Catch Flame"),
            (2004320, "Rellana's Twin Moons"),
        ] {
            assert_eq!(
                goods.get(&id).map(String::as_str),
                Some(spell),
                "spell {id}"
            );
        }
        assert!(
            weapons.values().any(|v| v == "Milady"),
            "expected the DLC weapon Milady in loaded WeaponName entries"
        );
    }
}
