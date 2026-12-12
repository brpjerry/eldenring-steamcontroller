//! What goes on each pad's wheel: the per-category caps, splitting a category between
//! a primary and an overflow pad, the frame's wheel plan, and the hardswap weapon pool.

use crate::catalyst::{CatalystCapabilities, SpellSchool, WeaponStance, resolve_cast_button};
use crate::roles::{CastHand, PadAssignment, PadCategory, PadSide, PerPad};
use crate::state::StateConfig;

/// Maximum configurable spells assigned to the primary touchpad before overflowing.
pub const MAX_PRIMARY_PAD_SPELLS: usize = 12;

/// Default maximum spells assigned to the primary touchpad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_SPELLS: usize = 4;

/// Maximum configurable consumables (Quick Items) assigned to the primary touchpad before overflowing.
pub const MAX_PRIMARY_PAD_CONSUMABLES: usize = 10;

/// Default maximum consumables assigned to the primary touchpad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES: usize = 4;

/// Maximum number of Order-of-Acquisition weapons pulled into the Hardswaps pool.
pub const MAX_HARDSWAP_WEAPONS: usize = 10;

/// Default number of Order-of-Acquisition weapons pulled into the Hardswaps pool.
pub const DEFAULT_HARDSWAP_MAX_WEAPONS: usize = 4;

/// Default maximum weapons assigned to the primary Hardswaps pad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_HARDSWAPS: usize = 4;

/// Returns `(start, len)` within `0..available_count` assigned to `pad` for `category` under
/// the two pads' independent roles.
///
/// Rules:
/// - If `pad` is not assigned to `category` (or is `Disabled`), returns `(0, 0)`.
/// - Primary + Overflow of the same category: primary receives `0..min(available, primary_max)`
///   and overflow receives `min(available, primary_max)..available`.
/// - Primary WITHOUT a matching Overflow pad: primary receives **all** `0..available` slots
///   (never silently drops extra slots).
/// - Overflow WITHOUT a matching Primary pad: receives `min(available, primary_max)..available`.
/// - Duplicate identical roles on both pads mirror the same slice.
///
/// `primary_max` is used as given; `StateConfig::sanitize` keeps the configured caps in range.
pub fn pad_category_slot_slice(
    pad: PadSide,
    assignments: PerPad<PadAssignment>,
    category: PadCategory,
    available_count: usize,
    primary_max: usize,
) -> (usize, usize) {
    let (mine, other) = (assignments[pad], assignments[pad.other()]);
    if mine.category() != Some(category) {
        return (0, 0);
    }
    if mine.is_primary() {
        if other == PadAssignment::overflow_for(category) {
            (0, available_count.min(primary_max))
        } else {
            (0, available_count)
        }
    } else {
        let start = available_count.min(primary_max);
        (start, available_count.saturating_sub(start))
    }
}

/// How many items each category has to put on the wheels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WheelCounts {
    /// Attuned spells.
    pub spells: usize,
    /// Equipped Quick Items.
    pub consumables: usize,
    /// Order-of-Acquisition weapons, before the `hardswap_max_weapons` pool cap.
    pub weapons: usize,
}

/// One trackpad's wheel for a frame, planned by [`plan_wheels`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadWheel {
    pub category: PadCategory,
    /// The compacted item index behind each zone, in zone order. Empty when the pad's share of
    /// its category holds no items.
    pub slots: Vec<usize>,
    /// Whether the zones are rotated by
    /// [`zone_rotation_offset_deg`](crate::zones::zone_rotation_offset_deg).
    pub rotate_half_step: bool,
}

/// Plans both pads' wheels for a frame: `None` for a `Disabled` pad, else the pad's category, the
/// items on its wheel and its rotation. The state machine hit-tests against this plan and the
/// overlay draws it, so the reserved-slot rules live here and nowhere else:
///
/// - Spells: Slot 1 (`index 0`, default shoulder button) is off the wheels when
///   `lock_slot1_default_spell` is set, and Slot 2 (`index 1`) when `slot2_reserved`: the
///   caller's verdict that `R2` casts it this frame (`catalyst_heavy_casts_slot2` is set and the
///   active catalyst can cast it).
/// - Consumables: Quick Slot 1 (`index 0`, default `UseItem` button) is off the wheels when
///   `lock_slot1_default_consumable` is set.
/// - Hardswaps: only the first `hardswap_max_weapons` weapons in Order of Acquisition are in the
///   pool.
///
/// What is left of a category is split between the pads by [`pad_category_slot_slice`].
pub fn plan_wheels(
    cfg: &StateConfig,
    counts: WheelCounts,
    slot2_reserved: bool,
) -> PerPad<Option<PadWheel>> {
    let assignments = cfg.assignments();
    PerPad::from_fn(|pad| {
        let category = assignments[pad].category()?;
        // `reserved[i]`: index `i` (Slot 1, Slot 2) stays off the wheels.
        let (count, reserved, primary_max, rotate_half_step) = match category {
            PadCategory::Spells => (
                counts.spells,
                [cfg.lock_slot1_default_spell, slot2_reserved],
                cfg.primary_pad_max_spells,
                cfg.rotate_spell_zones_half_step,
            ),
            PadCategory::Consumables => (
                counts.consumables,
                [cfg.lock_slot1_default_consumable, false],
                cfg.primary_pad_max_consumables,
                cfg.rotate_consumable_zones_half_step,
            ),
            PadCategory::Hardswaps => (
                counts.weapons.min(cfg.hardswap_max_weapons),
                [false, false],
                cfg.primary_pad_max_hardswaps,
                cfg.rotate_hardswap_zones_half_step,
            ),
        };
        let pool = || (0..count).filter(|&idx| !reserved.get(idx).copied().unwrap_or(false));
        let (start, len) =
            pad_category_slot_slice(pad, assignments, category, pool().count(), primary_max);
        // `len` is exact, which a filtered iterator cannot tell `collect`.
        let mut slots = Vec::with_capacity(len);
        slots.extend(pool().skip(start).take(len));
        Some(PadWheel {
            category,
            slots,
            rotate_half_step,
        })
    })
}

/// An equippable weapon entry in Elden Ring's inventory eligible for Hardswaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeaponInventoryCandidate {
    /// Full inventory slot index (`key_items_capacity + normal_entry_index`).
    pub inventory_slot: u32,
    /// Unique `GaitemHandle` preserving upgrade level, affinity, and Ash of War.
    pub gaitem_handle: u32,
    /// Full `ItemId` raw value (category bits in upper nibble, weapon param ID in lower 28 bits).
    pub item_id: u32,
    /// Acquisition order ID (`EquipInventoryDataListEntry.sort_id`; lower = earlier in the menu).
    pub sort_id: u32,
}

impl WeaponInventoryCandidate {
    /// Extracts the 28-bit weapon parameter ID from `item_id`.
    pub const fn param_id(self) -> u32 {
        self.item_id & 0x0FFF_FFFF
    }
}

/// Sorts `candidates` by `sort_id` **ascending** (matching Elden Ring's "Order of Acquisition
/// (Ascending)" sort so the first items in the menu appear first), breaking ties deterministically
/// by `inventory_slot` then `gaitem_handle`, and keeps the first [`MAX_HARDSWAP_WEAPONS`]. Callers
/// pass only hand-equippable weapons.
pub fn select_hardswap_weapons(
    mut candidates: Vec<WeaponInventoryCandidate>,
) -> Vec<WeaponInventoryCandidate> {
    candidates.sort_unstable_by(|a, b| {
        a.sort_id
            .cmp(&b.sort_id)
            .then_with(|| a.inventory_slot.cmp(&b.inventory_slot))
            .then_with(|| a.gaitem_handle.cmp(&b.gaitem_handle))
    });
    candidates.truncate(MAX_HARDSWAP_WEAPONS);
    candidates
}

/// Returns whether `wheel` is currently usable for gameplay: it has at least one slot, plus a
/// drawn catalyst able to cast at least one spell on the wheel (for Spells, checked via
/// [`CastHand::Auto`] regardless of the configured cast-hand preference) or a resolved `EquipGear`
/// hook (for Hardswaps).
pub fn is_pad_wheel_available<F>(
    wheel: Option<&PadWheel>,
    stance: WeaponStance,
    right_catalyst: CatalystCapabilities,
    left_catalyst: CatalystCapabilities,
    hardswap_ready: bool,
    spell_school: F,
) -> bool
where
    F: Fn(usize) -> Option<SpellSchool>,
{
    let Some(wheel) = wheel else {
        return false;
    };
    if wheel.slots.is_empty() {
        return false;
    }
    match wheel.category {
        PadCategory::Spells => wheel.slots.iter().any(|&idx| {
            spell_school(idx).is_some_and(|school| {
                resolve_cast_button(
                    CastHand::Auto,
                    PadSide::Right,
                    school,
                    stance,
                    right_catalyst,
                    left_catalyst,
                )
                .is_some()
            })
        }),
        PadCategory::Consumables => true,
        PadCategory::Hardswaps => hardswap_ready,
    }
}

/// Returns whether at least one pad currently owns an active (non-fallback) wheel for `category`.
/// Used to stand down `lock_slot1_default_spell` / `lock_slot1_default_consumable` (and switch
/// `HeavySlot2Controller` to its own save/restore path) while every pad assigned to that category
/// is currently in fallback.
pub fn has_active_wheel_category(wheels: &PerPad<Option<PadWheel>>, category: PadCategory) -> bool {
    PadSide::BOTH.into_iter().any(|side| {
        wheels[side]
            .as_ref()
            .is_some_and(|w| w.category == category)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::roles::HardswapHand;

    // Bugs caught: 0, False positives: 1
    #[test]
    fn pad_category_slot_slice_covers_all_role_pairings_and_uncapped_primary() {
        // Every (left, right) pairing across all 3 categories, with fewer, equal and more items
        // than the primary cap:
        // - Primary + Overflow of the same category partitions 0..total with zero gap or overlap.
        // - Primary without matching Overflow gets the full 0..total slice.
        // - Identical roles mirror the exact same slice.
        // - Disabled or mismatched-category pads stay empty.
        for left in PadAssignment::ALL {
            for right in PadAssignment::ALL {
                for (cat, pri, ovf) in [
                    (
                        PadCategory::Spells,
                        PadAssignment::Spells,
                        PadAssignment::SpellOverflow,
                    ),
                    (
                        PadCategory::Consumables,
                        PadAssignment::Consumables,
                        PadAssignment::ConsumableOverflow,
                    ),
                    (
                        PadCategory::Hardswaps,
                        PadAssignment::Hardswaps,
                        PadAssignment::HardswapOverflow,
                    ),
                ] {
                    for total in [0, 2, 4, 7, 14] {
                        for cap in [1, 4, 12] {
                            let slice = |pad| {
                                let assignments = PerPad { left, right };
                                pad_category_slot_slice(pad, assignments, cat, total, cap)
                            };
                            let (l, r) = (slice(PadSide::Left), slice(PadSide::Right));
                            let split = total.min(cap);
                            let all = (0, total);
                            let head = (0, split);
                            let tail = (split, total - split);
                            let none = (0, 0);
                            let roles = (left == pri, left == ovf, right == pri, right == ovf);
                            let expected = match roles {
                                (true, _, _, true) => (head, tail),
                                (_, true, true, _) => (tail, head),
                                (true, _, true, _) => (all, all),
                                (_, true, _, true) => (tail, tail),
                                (true, _, false, false) => (all, none),
                                (false, false, true, _) => (none, all),
                                (_, true, false, false) => (tail, none),
                                (false, false, _, true) => (none, tail),
                                (false, false, false, false) => (none, none),
                            };
                            assert_eq!(
                                (l, r),
                                expected,
                                "left={left:?} right={right:?} cat={cat:?} total={total} cap={cap}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// `pad`'s wheel slots when its wheel is of `category`, else none.
    fn category_slots(
        pad: PadSide,
        cfg: &StateConfig,
        category: PadCategory,
        counts: WheelCounts,
        slot2_reserved: bool,
    ) -> Vec<usize> {
        let mut wheels = plan_wheels(cfg, counts, slot2_reserved);
        wheels[pad]
            .take()
            .filter(|wheel| wheel.category == category)
            .map(|wheel| wheel.slots)
            .unwrap_or_default()
    }

    fn roles_cfg(assignments: PerPad<PadAssignment>) -> StateConfig {
        StateConfig {
            left_pad_assignment: assignments.left,
            right_pad_assignment: assignments.right,
            ..StateConfig::default()
        }
    }

    /// `pad`'s Spells slots with `count` attuned spells.
    fn spell_slots(
        pad: PadSide,
        assignments: PerPad<PadAssignment>,
        count: usize,
        primary_pad_max_spells: usize,
        lock_slot1: bool,
        slot2_reserved: bool,
    ) -> Vec<usize> {
        let cfg = StateConfig {
            primary_pad_max_spells,
            lock_slot1_default_spell: lock_slot1,
            ..roles_cfg(assignments)
        };
        let counts = WheelCounts {
            spells: count,
            ..WheelCounts::default()
        };
        category_slots(pad, &cfg, PadCategory::Spells, counts, slot2_reserved)
    }

    /// `pad`'s Consumables slots with `count` equipped Quick Items.
    fn consumable_slots(
        pad: PadSide,
        assignments: PerPad<PadAssignment>,
        count: usize,
        primary_pad_max_consumables: usize,
        lock_slot1: bool,
    ) -> Vec<usize> {
        let cfg = StateConfig {
            primary_pad_max_consumables,
            lock_slot1_default_consumable: lock_slot1,
            ..roles_cfg(assignments)
        };
        let counts = WheelCounts {
            consumables: count,
            ..WheelCounts::default()
        };
        category_slots(pad, &cfg, PadCategory::Consumables, counts, false)
    }

    /// `pad`'s Hardswaps slots with `count` pooled weapons.
    fn hardswap_slots(
        pad: PadSide,
        assignments: PerPad<PadAssignment>,
        count: usize,
        hardswap_max_weapons: usize,
        primary_pad_max_hardswaps: usize,
    ) -> Vec<usize> {
        let cfg = StateConfig {
            hardswap_max_weapons,
            primary_pad_max_hardswaps,
            ..roles_cfg(assignments)
        };
        let counts = WheelCounts {
            weapons: count,
            ..WheelCounts::default()
        };
        category_slots(pad, &cfg, PadCategory::Hardswaps, counts, false)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn plan_wheels_gives_each_assigned_pad_its_category_rotation_and_share() {
        let cfg = StateConfig {
            left_pad_assignment: PadAssignment::Consumables,
            right_pad_assignment: PadAssignment::Spells,
            lock_slot1_default_spell: true,
            lock_slot1_default_consumable: false,
            catalyst_heavy_casts_slot2: true,
            rotate_spell_zones_half_step: false,
            rotate_consumable_zones_half_step: true,
            ..StateConfig::default()
        };
        let counts = WheelCounts {
            spells: 4,
            consumables: 2,
            weapons: 9,
        };
        let wheel = |category, slots: &[usize], rotate_half_step| {
            Some(PadWheel {
                category,
                slots: slots.to_vec(),
                rotate_half_step,
            })
        };

        // Each pad draws from its own category's count, with that category's rotation flag.
        assert_eq!(
            plan_wheels(&cfg, counts, true),
            PerPad {
                left: wheel(PadCategory::Consumables, &[0, 1], true),
                right: wheel(PadCategory::Spells, &[2, 3], false),
            }
        );
        // The setting alone does not take Slot 2 off the wheel: the caller's verdict does.
        assert_eq!(
            plan_wheels(&cfg, counts, false).right,
            wheel(PadCategory::Spells, &[1, 2, 3], false)
        );

        // A Disabled pad has no wheel; an assigned pad without items keeps an empty one, which
        // the settings preview draws.
        let cfg = StateConfig {
            left_pad_assignment: PadAssignment::Disabled,
            right_pad_assignment: PadAssignment::HardswapOverflow,
            rotate_hardswap_zones_half_step: true,
            ..StateConfig::default()
        };
        assert_eq!(
            plan_wheels(&cfg, WheelCounts::default(), false),
            PerPad {
                left: None,
                right: wheel(PadCategory::Hardswaps, &[], true)
            }
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn spell_and_consumable_wheels_exclude_reserved_slots_and_repartition() {
        let defaults = PerPad {
            left: PadAssignment::SpellOverflow,
            right: PadAssignment::Spells,
        };

        // Without exclusion: matches contiguous 0..N slicing.
        assert_eq!(
            spell_slots(PadSide::Right, defaults, 5, 4, false, false),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            spell_slots(PadSide::Left, defaults, 5, 4, false, false),
            vec![4]
        );

        // With Slot 1 locked (excluded): 5 attuned spells -> 4 remaining spells on primary pad.
        assert_eq!(
            spell_slots(PadSide::Right, defaults, 5, 4, true, false),
            vec![1, 2, 3, 4]
        );
        assert!(spell_slots(PadSide::Left, defaults, 5, 4, true, false).is_empty());

        // With Slot 2 reserved for R2 only: Slot 1 stays on wheel and Slot 2 is skipped.
        assert_eq!(
            spell_slots(PadSide::Right, defaults, 5, 4, false, true),
            vec![0, 2, 3, 4]
        );
        assert!(spell_slots(PadSide::Left, defaults, 5, 4, false, true).is_empty());
        assert_eq!(
            spell_slots(PadSide::Right, defaults, 1, 4, false, true),
            vec![0]
        );

        // Both Slot 1 and Slot 2 reserved: 10 spells -> Right [2, 3, 4, 5], Left [6, 7, 8, 9].
        assert_eq!(
            spell_slots(PadSide::Right, defaults, 10, 4, true, true),
            vec![2, 3, 4, 5]
        );
        assert_eq!(
            spell_slots(PadSide::Left, defaults, 10, 4, true, true),
            vec![6, 7, 8, 9]
        );

        // Without overflow pad (Left = Consumables, Right = Spells): Right gets ALL non-excluded spells!
        assert_eq!(
            spell_slots(
                PadSide::Right,
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                8,
                4,
                true,
                false
            ),
            vec![1, 2, 3, 4, 5, 6, 7]
        );
        assert!(
            spell_slots(
                PadSide::Left,
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                8,
                4,
                true,
                false
            )
            .is_empty()
        );

        // Consumables with Slot 1 locked: Left = Consumables (uncapped), Right = Spells.
        assert_eq!(
            consumable_slots(
                PadSide::Left,
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                6,
                4,
                true
            ),
            vec![1, 2, 3, 4, 5]
        );
        // Consumables + ConsumableOverflow splits cleanly at primary_max.
        let items_l_ovf_r = PerPad {
            left: PadAssignment::Consumables,
            right: PadAssignment::ConsumableOverflow,
        };
        assert_eq!(
            consumable_slots(PadSide::Left, items_l_ovf_r, 7, 4, true),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            consumable_slots(PadSide::Right, items_l_ovf_r, 7, 4, true),
            vec![5, 6]
        );

        // Left = Spells, Right = SpellOverflow assigns remaining spells to Left first.
        assert_eq!(
            spell_slots(
                PadSide::Left,
                PerPad {
                    left: PadAssignment::Spells,
                    right: PadAssignment::SpellOverflow
                },
                6,
                4,
                true,
                false
            ),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            spell_slots(
                PadSide::Right,
                PerPad {
                    left: PadAssignment::Spells,
                    right: PadAssignment::SpellOverflow
                },
                6,
                4,
                true,
                false
            ),
            vec![5]
        );

        // Edge counts: 0..=2 attuned spells with both Slot 1 & Slot 2 reserved leave pads empty.
        for total in [0usize, 1, 2] {
            assert!(spell_slots(PadSide::Right, defaults, total, 8, true, true).is_empty());
            assert!(spell_slots(PadSide::Left, defaults, total, 8, true, true).is_empty());
        }

        // Sweep all 4 exclusion flags across 0..=10 spells to guarantee disjoint union & order.
        for total in 0..=10 {
            for exclude_s1 in [false, true] {
                for exclude_s2 in [false, true] {
                    let expected: Vec<usize> = (0..total)
                        .filter(|&i| !(exclude_s1 && i == 0) && !(exclude_s2 && i == 1))
                        .collect();
                    let mut combined =
                        spell_slots(PadSide::Right, defaults, total, 4, exclude_s1, exclude_s2);
                    combined.extend(spell_slots(
                        PadSide::Left,
                        defaults,
                        total,
                        4,
                        exclude_s1,
                        exclude_s2,
                    ));
                    assert_eq!(combined, expected);
                }
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn select_hardswap_weapons_sorts_ascending_breaks_ties_and_caps_at_10() {
        let mk = |slot: u32, handle: u32, item_id: u32, sort_id: u32| WeaponInventoryCandidate {
            inventory_slot: slot,
            gaitem_handle: handle,
            item_id,
            sort_id,
        };
        let mut pool = vec![
            mk(500, 0x8000_0001, 3_000_025, 100), // Claymore +25 (older / earlier in menu)
            mk(501, 0x8000_0002, 3_000_025, 250), // Duplicate Claymore +25 (newer, distinct handle)
            mk(510, 0x8000_0010, 3_050_000, 200), // Tie sort_id=200, slot 510
            mk(505, 0x8000_0011, 3_060_000, 200), // Tie sort_id=200, slot 505 (wins tie)
        ];

        // Fewer than 10 weapons: all kept, earliest first, ties broken by inventory slot.
        let handles: Vec<u32> = select_hardswap_weapons(pool.clone())
            .iter()
            .map(|c| c.gaitem_handle)
            .collect();
        assert_eq!(
            handles,
            vec![0x8000_0001, 0x8000_0011, 0x8000_0010, 0x8000_0002]
        );

        // 9 earlier weapons push the total past 10; only the first 10 (lowest sort_id) remain.
        for i in 0..9u32 {
            pool.push(mk(600 + i, 0x8000_0100 + i, 1_000_000 + i * 100, 10 + i));
        }
        let first10 = select_hardswap_weapons(pool);
        assert_eq!(first10.len(), MAX_HARDSWAP_WEAPONS);
        assert_eq!(first10[0].sort_id, 10);
        assert_eq!(first10[8].sort_id, 18);
        assert_eq!(first10[9].gaitem_handle, 0x8000_0001);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_hand_and_wheels_partition_and_respect_max_weapons() {
        assert!(HardswapHand::RightActive.resolve_is_right_hand(PadSide::Right));
        assert!(HardswapHand::RightActive.resolve_is_right_hand(PadSide::Left));
        assert!(!HardswapHand::LeftActive.resolve_is_right_hand(PadSide::Right));
        assert!(!HardswapHand::LeftActive.resolve_is_right_hand(PadSide::Left));
        assert!(HardswapHand::MatchPad.resolve_is_right_hand(PadSide::Right));
        assert!(!HardswapHand::MatchPad.resolve_is_right_hand(PadSide::Left));

        // Single Hardswaps pad without HardswapOverflow gets all weapons up to hardswap_max_weapons.
        assert_eq!(
            hardswap_slots(
                PadSide::Left,
                PerPad {
                    left: PadAssignment::Hardswaps,
                    right: PadAssignment::Spells
                },
                10,
                6,
                4,
            ),
            vec![0, 1, 2, 3, 4, 5]
        );
        // Spells pad receives no hardswap weapons.
        assert!(
            hardswap_slots(
                PadSide::Right,
                PerPad {
                    left: PadAssignment::Hardswaps,
                    right: PadAssignment::Spells
                },
                10,
                6,
                4,
            )
            .is_empty()
        );
        // Primary Hardswaps + HardswapOverflow splits pool (capped at hardswap_max_weapons) cleanly.
        assert_eq!(
            hardswap_slots(
                PadSide::Right,
                PerPad {
                    left: PadAssignment::HardswapOverflow,
                    right: PadAssignment::Hardswaps
                },
                10,
                7,
                4,
            ),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            hardswap_slots(
                PadSide::Left,
                PerPad {
                    left: PadAssignment::HardswapOverflow,
                    right: PadAssignment::Hardswaps
                },
                10,
                7,
                4,
            ),
            vec![4, 5, 6]
        );
        // Default 4/4 split gives empty overflow, and fewer owned weapons than max_weapons shrinks pool.
        assert!(
            hardswap_slots(
                PadSide::Left,
                PerPad {
                    left: PadAssignment::HardswapOverflow,
                    right: PadAssignment::Hardswaps
                },
                10,
                4,
                4,
            )
            .is_empty()
        );
        assert_eq!(
            hardswap_slots(
                PadSide::Right,
                PerPad {
                    left: PadAssignment::Disabled,
                    right: PadAssignment::Hardswaps
                },
                2,
                6,
                4,
            ),
            vec![0, 1]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn pad_wheel_availability_checks_slots_catalysts_and_hardswap_hook() {
        let none_cat = CatalystCapabilities::default();
        let staff = CatalystCapabilities {
            can_sorcery: true,
            ..Default::default()
        };
        let seal = CatalystCapabilities {
            can_incantation: true,
            ..Default::default()
        };
        let schools = [SpellSchool::Sorcery, SpellSchool::Incantation];
        let lookup = |idx: usize| schools.get(idx).copied();

        let empty_spells = PadWheel {
            category: PadCategory::Spells,
            slots: vec![],
            rotate_half_step: false,
        };
        let sorcery_wheel = PadWheel {
            category: PadCategory::Spells,
            slots: vec![0],
            rotate_half_step: false,
        };
        let incant_wheel = PadWheel {
            category: PadCategory::Spells,
            slots: vec![1],
            rotate_half_step: false,
        };
        let consumables_wheel = PadWheel {
            category: PadCategory::Consumables,
            slots: vec![0],
            rotate_half_step: false,
        };
        let hardswap_wheel = PadWheel {
            category: PadCategory::Hardswaps,
            slots: vec![0],
            rotate_half_step: false,
        };

        // Disabled or empty wheels are unavailable.
        assert!(!is_pad_wheel_available(
            None,
            WeaponStance::OneHanded,
            staff,
            seal,
            true,
            lookup
        ));
        assert!(!is_pad_wheel_available(
            Some(&empty_spells),
            WeaponStance::OneHanded,
            staff,
            seal,
            true,
            lookup
        ));

        // Spells require a drawn catalyst matching at least one spell on that pad.
        assert!(!is_pad_wheel_available(
            Some(&sorcery_wheel),
            WeaponStance::OneHanded,
            none_cat,
            none_cat,
            true,
            lookup
        ));
        assert!(!is_pad_wheel_available(
            Some(&sorcery_wheel),
            WeaponStance::OneHanded,
            none_cat,
            seal,
            true,
            lookup
        ));
        assert!(is_pad_wheel_available(
            Some(&incant_wheel),
            WeaponStance::OneHanded,
            none_cat,
            seal,
            true,
            lookup
        ));
        // Two-handing a non-catalyst right weapon sheathes the left-hand seal.
        assert!(!is_pad_wheel_available(
            Some(&incant_wheel),
            WeaponStance::TwoHandRight,
            none_cat,
            seal,
            true,
            lookup
        ));

        // Consumables are available whenever non-empty; Hardswaps also require `EquipGear`.
        assert!(is_pad_wheel_available(
            Some(&consumables_wheel),
            WeaponStance::OneHanded,
            none_cat,
            none_cat,
            false,
            lookup
        ));
        assert!(!is_pad_wheel_available(
            Some(&hardswap_wheel),
            WeaponStance::OneHanded,
            none_cat,
            none_cat,
            false,
            lookup
        ));
        assert!(is_pad_wheel_available(
            Some(&hardswap_wheel),
            WeaponStance::OneHanded,
            none_cat,
            none_cat,
            true,
            lookup
        ));
    }
}
