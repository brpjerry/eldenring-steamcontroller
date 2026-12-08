//! What a trackpad wheel shows, as plain data: the item behind each zone and its state, and the
//! banner, caption and label strings. Nothing here draws, so it compiles and is tested on every
//! platform; `overlay.rs` renders it.

use std::borrow::Cow;
use std::fmt::{self, Write};

use er_sc_core::{
    CastButton, CastHand, HardswapHand, PadCategory, PadSide, PadWheel, StateConfig, TriggerMode,
    preferred_pad_for_category, resolve_cast_button,
};

use crate::config::{ModConfig, OverlayConfig};
use crate::items::EquippedConsumableInfo;
use crate::spells::{AttunedSpellInfo, SpellSchool};
use crate::state::HudSnapshot;
use crate::weapons::HardswapWeaponInfo;

/// The item behind one wheel zone.
#[derive(Debug, Clone, Copy)]
pub enum WheelSlot<'a> {
    Spell(&'a AttunedSpellInfo),
    Consumable(&'a EquippedConsumableInfo),
    Weapon {
        info: &'a HardswapWeaponInfo,
        target_is_right: bool,
        available: bool,
    },
}

impl<'a> WheelSlot<'a> {
    pub fn icon_id(self) -> Option<u16> {
        match self {
            Self::Spell(s) => s.icon_id,
            Self::Consumable(c) => c.icon_id,
            Self::Weapon { info, .. } => info.icon_id,
        }
    }

    pub fn can_use(self) -> bool {
        match self {
            Self::Spell(s) => s.has_enough_fp,
            Self::Consumable(c) => c.can_use,
            Self::Weapon { available, .. } => available,
        }
    }

    pub fn name(self) -> &'a str {
        match self {
            Self::Spell(s) => &s.name,
            Self::Consumable(c) => &c.name,
            Self::Weapon { info, .. } => &info.name,
        }
    }

    /// Whether this is the slot Elden Ring has selected: the active spell or Quick Item, or
    /// the weapon in the hand the wheel swaps into.
    fn is_selected_in_game(self, snap: &HudSnapshot) -> bool {
        match self {
            WheelSlot::Spell(s) => s.raw_slot_index as i32 == snap.active_raw_slot,
            WheelSlot::Consumable(c) => c.raw_slot_index as i32 == snap.active_quick_raw_slot,
            WheelSlot::Weapon {
                info,
                target_is_right,
                ..
            } => info.equipped_in_active_hand(target_is_right),
        }
    }
}

/// `"RH"` or `"LH"`.
fn hand_tag(right_hand: bool) -> &'static str {
    if right_hand { "RH" } else { "LH" }
}

/// True when a Hardswap can run right now: the swap routine was found and no lockout is active.
fn hardswap_available(snap: &HudSnapshot) -> bool {
    snap.diag.hardswap_ready && snap.hardswap_lockout.is_none()
}

/// One zone of a wheel: its item and what the frame's pad state says about it.
#[derive(Debug, Clone, Copy)]
pub struct SlotView<'a> {
    /// Index of the zone on the wheel (and of its geometry).
    pub zone: usize,
    pub slot: WheelSlot<'a>,
    pub is_hovered: bool,
    pub is_acting: bool,
    pub is_selected_in_game: bool,
}

/// One pad's wheel for a frame, resolved against the snapshot it was published with.
#[derive(Debug, Clone)]
pub struct WheelView<'a> {
    pub side: PadSide,
    pub category: PadCategory,
    pub slots: Vec<SlotView<'a>>,
    /// True while this pad's action on this category is running: a cast, use or swap of one of
    /// the wheel's slots, or of a slot kept off the wheel (a Diagnostics test cast).
    pub pad_acting: bool,
    /// True while this wheel's cast is latched into a Stage 2 full-charge hold.
    pub charge_locked: bool,
}

impl<'a> WheelView<'a> {
    pub fn new(cfg: &ModConfig, snap: &'a HudSnapshot, side: PadSide, wheel: &PadWheel) -> Self {
        let category = wheel.category;
        let hovered_zone = snap.pads[side].state.hovered_zone;
        let hardswap_target_is_right = cfg.state.hardswap_hand.resolve_is_right_hand(side);
        let hardswap_available = hardswap_available(snap);
        let acting_slot = snap.acting_slot(side, category);

        // The wheel's indices were planned from the lengths of the snapshot lists, so every
        // zone has a slot; `filter_map` keeps a stale index (the weapon list is read again
        // after a Hardswap) from panicking the render.
        let slots = wheel
            .slots
            .iter()
            .enumerate()
            .filter_map(|(zone, &slot_idx)| {
                let slot = match category {
                    PadCategory::Spells => WheelSlot::Spell(snap.attuned_spells.get(slot_idx)?),
                    PadCategory::Consumables => {
                        WheelSlot::Consumable(snap.equipped_consumables.get(slot_idx)?)
                    }
                    PadCategory::Hardswaps => WheelSlot::Weapon {
                        info: snap.hardswap_weapons.get(slot_idx)?,
                        target_is_right: hardswap_target_is_right,
                        available: hardswap_available,
                    },
                };
                Some(SlotView {
                    zone,
                    slot,
                    is_hovered: hovered_zone == Some(zone),
                    is_acting: acting_slot == Some(slot_idx),
                    is_selected_in_game: slot.is_selected_in_game(snap),
                })
            })
            .collect();

        let pad_acting = acting_slot.is_some();
        Self {
            side,
            category,
            slots,
            pad_acting,
            charge_locked: category == PadCategory::Spells
                && pad_acting
                && snap.active_cast_charge_locked,
        }
    }

    pub fn hovered_slot(&self) -> Option<WheelSlot<'a>> {
        self.slots.iter().find(|z| z.is_hovered).map(|z| z.slot)
    }

    /// The slot the banner names: the hovered one, else the wheel slot selected in game.
    fn banner_slot(&self) -> Option<WheelSlot<'a>> {
        self.hovered_slot().or_else(|| {
            self.slots
                .iter()
                .find(|z| z.is_selected_in_game)
                .map(|z| z.slot)
        })
    }
}

/// `"R SPELLS"`: the pad letter and its role tag.
fn role_badge(side: PadSide, cfg: &StateConfig) -> String {
    format!("{} {}", side.letter(), cfg.assignments()[side].short_tag())
}

/// The label in the middle of a wheel that holds no items.
pub fn empty_wheel_label(side: PadSide, cfg: &StateConfig) -> String {
    let assignment = cfg.assignments()[side];
    let state = if assignment.is_overflow() {
        "overflow"
    } else {
        "empty"
    };
    format!("{} {} ({state})", side.letter(), assignment.short_tag())
}

/// The text of a wheel's banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerText {
    /// The named item and its cost or quantity; `None` when the banner names no item.
    pub title: Option<String>,
    /// `"R SPELLS"`: the pad and its role, which also labels the top ribbon.
    pub role_badge: String,
    /// The role badge, the action hint and (Spells) the FP readout.
    pub subtitle: String,
    /// True when the title names the hovered slot rather than the one selected in game.
    pub title_is_hovered: bool,
    /// True when the named item cannot be used right now.
    pub title_unusable: bool,
}

/// Builds the banner for `view`: it names the hovered slot, else the wheel slot selected in
/// game. For Spells and Consumables a slot with a shortcut setting (Slot 1, Slot 2, Quick
/// Slot 1) is also named while the game has it selected, although it is not on this wheel.
pub fn banner_text(cfg: &ModConfig, snap: &HudSnapshot, view: &WheelView<'_>) -> BannerText {
    let slot = view.banner_slot();
    let (title, hint, title_unusable) = match view.category {
        PadCategory::Spells => spell_banner(cfg, snap, view, slot),
        PadCategory::Consumables => consumable_banner(cfg, snap, slot),
        PadCategory::Hardswaps => hardswap_banner(cfg, snap, view.side, slot),
    };
    let role_badge = role_badge(view.side, &cfg.state);
    BannerText {
        title,
        subtitle: format!("{role_badge}  |  {hint}"),
        role_badge,
        title_is_hovered: view.hovered_slot().is_some(),
        title_unusable,
    }
}

/// A banner's `(title, hint after the role badge, title unusable)`.
type BannerParts = (Option<String>, String, bool);

fn spell_banner(
    cfg: &ModConfig,
    snap: &HudSnapshot,
    view: &WheelView<'_>,
    slot: Option<WheelSlot<'_>>,
) -> BannerParts {
    let selected = |s: &&AttunedSpellInfo| s.raw_slot_index as i32 == snap.active_raw_slot;
    // Slot 1 and Slot 2 are named while their shortcut setting is on. For Slot 2 that is the
    // setting, not `slot2_reserved`: it holds even when the catalyst in hand cannot cast it.
    let spell = match slot {
        Some(WheelSlot::Spell(s)) => Some(s),
        _ => snap
            .attuned_spells
            .first()
            .filter(|s| cfg.state.lock_slot1_default_spell && selected(s))
            .or_else(|| {
                let slot2 = snap.attuned_spells.get(1);
                slot2.filter(|s| cfg.state.catalyst_heavy_casts_slot2 && selected(s))
            }),
    };
    let cast_button = |school| {
        resolve_cast_button(
            cfg.cast_hand,
            view.side,
            school,
            snap.diag.stance,
            snap.diag.right_catalyst,
            snap.diag.left_catalyst,
        )
    };
    let hand_hint: Cow<'_, str> =
        if snap.slot2_reserved && spell.is_some_and(|s| s.compact_index == 1) {
            "R2".into()
        } else if !cfg.state.trigger_mode.casts_from_touchpad() {
            "HOVER SELECT".into()
        } else if cfg.cast_hand == CastHand::Auto {
            match spell.map(|s| cast_button(s.school)) {
                Some(Some(button)) => format!("AUTO {}", button.label()).into(),
                Some(None) => "NO CATALYST".into(),
                None => "AUTO".into(),
            }
        } else {
            let school = spell.map_or(SpellSchool::Other, |s| s.school);
            cast_button(school).map_or("--", CastButton::label).into()
        };
    let charging = if view.charge_locked {
        "  |  CHARGING"
    } else {
        ""
    };
    let hint = format!(
        "{hand_hint}{charging}  |  FP {}/{}",
        snap.current_fp, snap.max_fp
    );
    let title = spell.map(|sp| {
        if sp.fp_cost > 0 {
            format!("{}   ({} FP)", sp.name, sp.fp_cost)
        } else {
            sp.name.clone()
        }
    });
    (title, hint, spell.is_some_and(|sp| !sp.has_enough_fp))
}

fn consumable_banner(
    cfg: &ModConfig,
    snap: &HudSnapshot,
    slot: Option<WheelSlot<'_>>,
) -> BannerParts {
    // Quick Slot 1 is named while its shortcut setting is on.
    let item = match slot {
        Some(WheelSlot::Consumable(c)) => Some(c),
        _ => snap.equipped_consumables.first().filter(|c| {
            cfg.state.lock_slot1_default_consumable
                && c.raw_slot_index as i32 == snap.active_quick_raw_slot
        }),
    };
    let hint = if item.is_some_and(|it| it.is_consumable && it.quantity == 0) {
        "EMPTY"
    } else if item.is_some_and(|it| !it.has_enough_fp) {
        "LOW FP"
    } else if !cfg.state.trigger_mode.casts_from_touchpad() {
        "HOVER SELECT"
    } else {
        "USE ITEM (X)"
    };
    let title = item.map(|it| {
        if it.is_consumable {
            if it.quantity == 0 {
                format!("{}   (EMPTY)", it.name)
            } else if it.fp_cost > 0 {
                format!("{}   (x{}, {} FP)", it.name, it.quantity, it.fp_cost)
            } else {
                format!("{}   (x{})", it.name, it.quantity)
            }
        } else if it.fp_cost > 0 {
            format!("{}   ({} FP)", it.name, it.fp_cost)
        } else {
            it.name.clone()
        }
    });
    (title, hint.to_string(), item.is_some_and(|it| !it.can_use))
}

fn hardswap_banner(
    cfg: &ModConfig,
    snap: &HudSnapshot,
    side: PadSide,
    slot: Option<WheelSlot<'_>>,
) -> BannerParts {
    let target_is_right = cfg.state.hardswap_hand.resolve_is_right_hand(side);
    let hand = hand_tag(target_is_right);
    let weapon = match slot {
        Some(WheelSlot::Weapon { info, .. }) => Some(info),
        _ => None,
    };
    let hint = if !snap.diag.hardswap_ready {
        "UNAVAILABLE".to_string()
    } else if snap.hardswap_lockout.is_some() {
        "LOCKED".to_string()
    } else if weapon.is_some_and(|w| w.equipped_in_active_hand(target_is_right)) {
        format!("EQUIPPED {hand}")
    } else if cfg.state.trigger_mode == TriggerMode::HoverOnly {
        format!("SWAP {hand} (CLICK)")
    } else {
        format!("SWAP {hand}")
    };
    let title_unusable = weapon.is_some() && !hardswap_available(snap);
    (weapon.map(|w| w.name.clone()), hint, title_unusable)
}

/// The compact pill under a slot: `#N` badge (Show Slot Badges), FP cost / quantity / `+N`
/// (Show Cost / Qty / +Lvl), and, independent of both toggles, the `RH`/`LH` tag on a weapon
/// equipped in the opposite hand. Empty when there is nothing to show.
pub fn slot_caption(slot: WheelSlot<'_>, overlay: &OverlayConfig) -> String {
    let (compact_index, separator) = match slot {
        WheelSlot::Spell(spell) => (spell.compact_index, "  "),
        WheelSlot::Consumable(item) => (item.compact_index, "  "),
        WheelSlot::Weapon { info, .. } => (info.compact_index, " "),
    };
    let mut caption = String::new();
    // Writing to a `String` cannot fail.
    let mut piece = |piece: fmt::Arguments<'_>| {
        if !caption.is_empty() {
            caption.push_str(separator);
        }
        let _ = caption.write_fmt(piece);
    };
    if overlay.show_slot_badges {
        piece(format_args!("#{}", compact_index + 1));
    }
    match slot {
        WheelSlot::Spell(spell) => {
            if overlay.show_fp_cost && spell.fp_cost > 0 {
                piece(format_args!("{} FP", spell.fp_cost));
            }
        }
        WheelSlot::Consumable(item) => {
            // A stack shows its count, a reusable tool its FP cost if it has one.
            if overlay.show_fp_cost && item.is_consumable {
                if item.quantity == 0 {
                    piece(format_args!("0"));
                } else {
                    piece(format_args!("x{}", item.quantity));
                }
            } else if overlay.show_fp_cost && item.fp_cost > 0 {
                piece(format_args!("{} FP", item.fp_cost));
            }
        }
        WheelSlot::Weapon {
            info,
            target_is_right,
            ..
        } => {
            if overlay.show_fp_cost && info.upgrade_level > 0 {
                piece(format_args!("+{}", info.upgrade_level));
            }
            if info.equipped_in_active_hand(!target_is_right) {
                piece(format_args!("{}", hand_tag(!target_is_right)));
            }
        }
    }
    caption
}

/// Longest slot name drawn in place of a missing icon, in characters.
const SLOT_LABEL_MAX_CHARS: usize = 14;

/// `name` cut to [`SLOT_LABEL_MAX_CHARS`] characters; a cut name ends in `.`.
pub fn abbreviate_name(name: &str) -> Cow<'_, str> {
    if name.chars().count() <= SLOT_LABEL_MAX_CHARS {
        return Cow::Borrowed(name);
    }
    let mut short: String = name.chars().take(SLOT_LABEL_MAX_CHARS - 1).collect();
    short.push('.');
    Cow::Owned(short)
}

/// The pad whose wheel the settings panel previews in tap-to-show mode when no pad is active:
/// the pad of the category being edited (for Hardswaps under Match Pad, the pad of the hand
/// whose anchor is being dragged), else the primary Spells pad, else any enabled pad.
pub fn preview_pad(
    preview_category: Option<PadCategory>,
    preview_hardswap_right: Option<bool>,
    cfg: &StateConfig,
) -> Option<PadSide> {
    let assignments = cfg.assignments();
    preview_category
        .and_then(|cat| {
            if cat == PadCategory::Hardswaps
                && cfg.hardswap_hand == HardswapHand::MatchPad
                && let Some(want_right) = preview_hardswap_right
            {
                let target_side = if want_right {
                    PadSide::Right
                } else {
                    PadSide::Left
                };
                if assignments[target_side].category() == Some(PadCategory::Hardswaps) {
                    return Some(target_side);
                }
            }
            preferred_pad_for_category(assignments, cat)
        })
        .or_else(|| cfg.primary_spell_pad())
        .or_else(|| {
            PadSide::BOTH
                .into_iter()
                .find(|&side| !assignments[side].is_disabled())
        })
}

#[cfg(test)]
mod tests {
    use er_sc_core::{
        CatalystCapabilities, PadActionTarget, PadAssignment, WheelCounts, plan_wheels,
    };

    use super::*;

    fn spell(
        compact_index: usize,
        name: &str,
        school: SpellSchool,
        fp_cost: i16,
    ) -> AttunedSpellInfo {
        AttunedSpellInfo {
            compact_index,
            raw_slot_index: compact_index,
            icon_id: None,
            name: name.to_string(),
            school,
            fp_cost,
            chargeable: true,
            has_enough_fp: true,
        }
    }

    /// A finite-stack consumable.
    fn item(
        compact_index: usize,
        name: &str,
        quantity: u32,
        fp_cost: i16,
    ) -> EquippedConsumableInfo {
        EquippedConsumableInfo {
            compact_index,
            raw_slot_index: compact_index,
            param_id: 1000 + compact_index as u32,
            icon_id: None,
            name: name.to_string(),
            quantity,
            fp_cost,
            is_consumable: true,
            has_enough_fp: true,
            can_use: quantity > 0,
        }
    }

    /// A reusable tool.
    fn tool(compact_index: usize, name: &str, fp_cost: i16) -> EquippedConsumableInfo {
        EquippedConsumableInfo {
            is_consumable: false,
            can_use: true,
            ..item(compact_index, name, 1, fp_cost)
        }
    }

    fn weapon(compact_index: usize, name: &str, upgrade_level: u8) -> HardswapWeaponInfo {
        HardswapWeaponInfo {
            compact_index,
            inventory_slot: compact_index as u32,
            gaitem_handle: 0x8000_0000 + compact_index as u32,
            sort_id: compact_index as u32 + 1,
            icon_id: None,
            name: name.to_string(),
            upgrade_level,
            equipped_right_active: false,
            equipped_left_active: false,
            equipped_slot: None,
        }
    }

    fn wheel(category: PadCategory, slots: &[usize]) -> PadWheel {
        PadWheel {
            category,
            slots: slots.to_vec(),
            rotate_half_step: false,
        }
    }

    const STAFF: CatalystCapabilities = CatalystCapabilities {
        can_sorcery: true,
        can_incantation: false,
        is_weapon_catalyst: false,
    };

    /// Four attuned spells (the last a free incantation), 80/120 FP, a staff in the right
    /// hand that reserves Slot 2 for `R2`, and the game's active spell on raw slot 0. Comet
    /// takes two memory slots, so the last two spells' raw slots (3, 4) are one past their
    /// compact indices (2, 3).
    fn spell_snapshot() -> HudSnapshot {
        let mut snap = HudSnapshot {
            current_fp: 80,
            max_fp: 120,
            slot2_reserved: true,
            attuned_spells: vec![
                spell(0, "Glintstone Pebble", SpellSchool::Sorcery, 7),
                spell(1, "Comet", SpellSchool::Sorcery, 24),
                spell(2, "Carian Slicer", SpellSchool::Sorcery, 4),
                spell(3, "Urgent Heal", SpellSchool::Incantation, 0),
            ],
            ..HudSnapshot::default()
        };
        snap.attuned_spells[2].raw_slot_index = 3;
        snap.attuned_spells[3].raw_slot_index = 4;
        snap.diag.right_catalyst = STAFF;
        snap
    }

    /// `side`'s wheel as the game plans it for `cfg` and the snapshot's item lists.
    fn planned_wheel(cfg: &ModConfig, snap: &HudSnapshot, side: PadSide) -> PadWheel {
        let counts = WheelCounts {
            spells: snap.attuned_spells.len(),
            consumables: snap.equipped_consumables.len(),
            weapons: snap.hardswap_weapons.len(),
        };
        let wheels = plan_wheels(&cfg.state, counts, snap.slot2_reserved);
        wheels[side].clone().expect("the pad has a role")
    }

    /// The banner of `side`'s planned wheel with its zone `hovered` hovered.
    fn planned_banner(
        cfg: &ModConfig,
        snap: &mut HudSnapshot,
        side: PadSide,
        hovered: Option<usize>,
    ) -> BannerText {
        snap.pads[side].state.hovered_zone = hovered;
        let wheel = planned_wheel(cfg, snap, side);
        let view = WheelView::new(cfg, snap, side, &wheel);
        banner_text(cfg, snap, &view)
    }

    /// The banner of the Right pad's Spells wheel, which in these tests always holds spells 2
    /// and 3: by default Slot 1 and Slot 2 are off the wheels.
    fn spell_banner(cfg: &ModConfig, snap: &mut HudSnapshot, hovered: Option<usize>) -> BannerText {
        assert_eq!(planned_wheel(cfg, snap, PadSide::Right).slots, [2, 3]);
        planned_banner(cfg, snap, PadSide::Right, hovered)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn wheel_view_resolves_each_zone_and_skips_a_stale_index() {
        let cfg = ModConfig::default();
        let mut snap = spell_snapshot();
        snap.active_raw_slot = 4;
        snap.pads[PadSide::Right].state.hovered_zone = Some(0);
        snap.active = Some((PadSide::Right, PadActionTarget::Spell(2)));
        snap.active_cast_charge_locked = true;

        // Index 9 is past the snapshot's spell list: its zone is dropped, the others keep
        // their zone numbers.
        let spells = wheel(PadCategory::Spells, &[2, 9, 3]);
        let view = WheelView::new(&cfg, &snap, PadSide::Right, &spells);
        let zones: Vec<_> = view
            .slots
            .iter()
            .map(|z| {
                (
                    z.zone,
                    z.slot.name(),
                    z.is_hovered,
                    z.is_acting,
                    z.is_selected_in_game,
                )
            })
            .collect();
        assert_eq!(
            zones,
            [
                (0, "Carian Slicer", true, true, false),
                (2, "Urgent Heal", false, false, true)
            ]
        );
        assert!(view.pad_acting && view.charge_locked);
        assert_eq!(
            view.hovered_slot().map(WheelSlot::name),
            Some("Carian Slicer")
        );

        // The other pad's wheel is neither acting nor hovered.
        let left = WheelView::new(&cfg, &snap, PadSide::Left, &spells);
        assert!(!left.pad_acting && !left.charge_locked);
        assert!(left.hovered_slot().is_none());

        // Only a Spells wheel can be charge locked.
        snap.equipped_consumables = vec![item(0, "Flask", 3, 0)];
        snap.active = Some((PadSide::Right, PadActionTarget::Consumable(0)));
        let items = wheel(PadCategory::Consumables, &[0]);
        let view = WheelView::new(&cfg, &snap, PadSide::Right, &items);
        assert!(view.pad_acting && !view.charge_locked);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn spell_banner_names_the_hovered_spell_with_its_cost_and_cast_button() {
        let cfg = ModConfig::default();
        let mut snap = spell_snapshot();

        let hovered = spell_banner(&cfg, &mut snap, Some(0));
        assert_eq!(hovered.title.as_deref(), Some("Carian Slicer   (4 FP)"));
        assert_eq!(hovered.subtitle, "R SPELLS  |  AUTO R1  |  FP 80/120");
        assert!(hovered.title_is_hovered && !hovered.title_unusable);

        // A free spell shows no cost; nothing equipped casts incantations.
        let free = spell_banner(&cfg, &mut snap, Some(1));
        assert_eq!(free.title.as_deref(), Some("Urgent Heal"));
        assert_eq!(free.subtitle, "R SPELLS  |  NO CATALYST  |  FP 80/120");

        snap.attuned_spells[2].has_enough_fp = false;
        assert!(spell_banner(&cfg, &mut snap, Some(0)).title_unusable);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn spell_banner_without_a_hover_names_the_slot_selected_in_game() {
        let cfg = ModConfig::default();
        let mut snap = spell_snapshot();

        // A wheel slot selected in game, found by its raw slot and not its compact index.
        snap.active_raw_slot = 4;
        let on_wheel = spell_banner(&cfg, &mut snap, None);
        assert_eq!(on_wheel.title.as_deref(), Some("Urgent Heal"));
        assert!(!on_wheel.title_is_hovered);
        snap.active_raw_slot = 3;
        let raw3 = spell_banner(&cfg, &mut snap, None);
        assert_eq!(raw3.title.as_deref(), Some("Carian Slicer   (4 FP)"));

        // Slot 1 and Slot 2 are off the wheel, and named while their setting keeps them there.
        snap.active_raw_slot = 0;
        let slot1 = spell_banner(&cfg, &mut snap, None);
        assert_eq!(slot1.title.as_deref(), Some("Glintstone Pebble   (7 FP)"));
        assert_eq!(slot1.subtitle, "R SPELLS  |  AUTO R1  |  FP 80/120");

        snap.active_raw_slot = 1;
        let slot2 = spell_banner(&cfg, &mut snap, None);
        assert_eq!(slot2.title.as_deref(), Some("Comet   (24 FP)"));
        assert_eq!(slot2.subtitle, "R SPELLS  |  R2  |  FP 80/120");

        // With neither slot kept off the wheels, Slot 1 and Slot 2 are on the Left primary
        // wheel (two spells) and the Right overflow wheel still holds spells 2 and 3: its
        // banner names nothing while the game has Slot 1 or Slot 2 selected.
        let mut unlocked = cfg.clone();
        unlocked.state.lock_slot1_default_spell = false;
        unlocked.state.catalyst_heavy_casts_slot2 = false;
        unlocked.state.left_pad_assignment = PadAssignment::Spells;
        unlocked.state.right_pad_assignment = PadAssignment::SpellOverflow;
        unlocked.state.primary_pad_max_spells = 2;
        snap.slot2_reserved = false;
        for raw in [0, 1] {
            snap.active_raw_slot = raw;
            let none = spell_banner(&unlocked, &mut snap, None);
            assert_eq!(none.title, None);
            assert_eq!(none.subtitle, "R SPELLS+  |  AUTO  |  FP 80/120");
            assert!(!none.title_unusable);
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn spell_banner_hint_follows_trigger_mode_cast_hand_and_charge() {
        let mut cfg = ModConfig::default();
        let mut snap = spell_snapshot();
        let hint = |cfg: &ModConfig, snap: &mut HudSnapshot| {
            let subtitle = spell_banner(cfg, snap, Some(0)).subtitle;
            subtitle.split("  |  ").nth(1).map(str::to_string)
        };

        cfg.cast_hand = CastHand::Left;
        assert_eq!(hint(&cfg, &mut snap).as_deref(), Some("L1"));
        cfg.cast_hand = CastHand::PerPad;
        assert_eq!(hint(&cfg, &mut snap).as_deref(), Some("R1"));

        cfg.state.trigger_mode = TriggerMode::HoverOnly;
        assert_eq!(hint(&cfg, &mut snap).as_deref(), Some("HOVER SELECT"));

        // A latched full charge on this wheel adds CHARGING.
        cfg.state.trigger_mode = TriggerMode::Click;
        snap.active = Some((PadSide::Right, PadActionTarget::Spell(2)));
        snap.active_cast_charge_locked = true;
        assert_eq!(
            spell_banner(&cfg, &mut snap, Some(0)).subtitle,
            "R SPELLS  |  R1  |  CHARGING  |  FP 80/120"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn consumable_banner_shows_quantity_cost_and_why_an_item_cannot_be_used() {
        let mut cfg = ModConfig::default();
        cfg.state.left_pad_assignment = PadAssignment::Consumables;
        let mut snap = HudSnapshot {
            equipped_consumables: vec![
                item(0, "Flask of Crimson Tears", 3, 0),
                item(1, "Flask of Cerulean Tears", 0, 0),
                item(2, "Ancestral Infant's Head", 2, 12),
                tool(3, "Spectral Steed Whistle", 0),
                tool(4, "Black Knife Tiche", 100),
            ],
            ..HudSnapshot::default()
        };
        snap.equipped_consumables[4].has_enough_fp = false;
        snap.equipped_consumables[4].can_use = false;
        // Belt slot 1 is empty, so every item after the first sits one raw slot further on.
        for item in &mut snap.equipped_consumables[1..] {
            item.raw_slot_index += 1;
        }
        // Quick Slot 1 is off the wheel by default, which leaves the Left wheel items 1 to 4.
        assert_eq!(
            planned_wheel(&cfg, &snap, PadSide::Left).slots,
            [1, 2, 3, 4]
        );
        let banner = |cfg: &ModConfig, snap: &mut HudSnapshot, hovered: Option<usize>| {
            planned_banner(cfg, snap, PadSide::Left, hovered)
        };

        let empty = banner(&cfg, &mut snap, Some(0));
        assert_eq!(
            empty.title.as_deref(),
            Some("Flask of Cerulean Tears   (EMPTY)")
        );
        assert_eq!(empty.subtitle, "L ITEMS  |  EMPTY");
        assert!(empty.title_is_hovered && empty.title_unusable);

        let stack = banner(&cfg, &mut snap, Some(1));
        assert_eq!(
            stack.title.as_deref(),
            Some("Ancestral Infant's Head   (x2, 12 FP)")
        );
        assert_eq!(stack.subtitle, "L ITEMS  |  USE ITEM (X)");
        assert!(!stack.title_unusable);

        let free_tool = banner(&cfg, &mut snap, Some(2));
        assert_eq!(free_tool.title.as_deref(), Some("Spectral Steed Whistle"));

        let low_fp = banner(&cfg, &mut snap, Some(3));
        assert_eq!(
            low_fp.title.as_deref(),
            Some("Black Knife Tiche   (100 FP)")
        );
        assert_eq!(low_fp.subtitle, "L ITEMS  |  LOW FP");
        assert!(low_fp.title_unusable);

        // Without a hover: Quick Slot 1 is off the wheel and selected in game (raw slot 0).
        let slot1 = banner(&cfg, &mut snap, None);
        assert_eq!(
            slot1.title.as_deref(),
            Some("Flask of Crimson Tears   (x3)")
        );
        assert!(!slot1.title_is_hovered);
        // A wheel item selected in game is found by its raw belt slot (3), not its index (2).
        snap.active_quick_raw_slot = 3;
        assert_eq!(
            banner(&cfg, &mut snap, None).title.as_deref(),
            Some("Ancestral Infant's Head   (x2, 12 FP)")
        );
        snap.active_quick_raw_slot = 0;

        cfg.state.trigger_mode = TriggerMode::HoverOnly;
        assert_eq!(
            banner(&cfg, &mut snap, Some(1)).subtitle,
            "L ITEMS  |  HOVER SELECT"
        );

        // Unlocked, Quick Slot 1 is on the wheel and named as its selected slot.
        cfg.state.lock_slot1_default_consumable = false;
        let unlocked = banner(&cfg, &mut snap, None);
        assert_eq!(
            unlocked.title.as_deref(),
            Some("Flask of Crimson Tears   (x3)")
        );
        assert_eq!(unlocked.subtitle, "L ITEMS  |  HOVER SELECT");

        // On the other pad's wheel instead, it is not named here.
        cfg.state.right_pad_assignment = PadAssignment::Consumables;
        cfg.state.left_pad_assignment = PadAssignment::ConsumableOverflow;
        cfg.state.primary_pad_max_consumables = 1;
        assert_eq!(
            planned_wheel(&cfg, &snap, PadSide::Left).slots,
            [1, 2, 3, 4]
        );
        let none = banner(&cfg, &mut snap, None);
        assert_eq!(
            (none.title, none.subtitle.as_str()),
            (None, "L ITEMS+  |  HOVER SELECT")
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_banner_names_the_target_hand_and_why_a_swap_is_blocked() {
        let mut cfg = ModConfig::default();
        cfg.state.right_pad_assignment = PadAssignment::Hardswaps;
        cfg.state.left_pad_assignment = PadAssignment::HardswapOverflow;
        cfg.state.hardswap_hand = HardswapHand::MatchPad;
        cfg.state.primary_pad_max_hardswaps = 2;
        let mut snap = HudSnapshot {
            hardswap_weapons: vec![
                weapon(0, "Claymore +25", 25),
                weapon(1, "Uchigatana", 0),
                weapon(2, "Dagger", 0),
            ],
            ..HudSnapshot::default()
        };
        snap.hardswap_weapons[0].equipped_right_active = true;
        snap.diag.hardswap_ready = true;
        // The Right primary wheel holds the first two weapons, the Left overflow the Dagger.
        assert_eq!(planned_wheel(&cfg, &snap, PadSide::Right).slots, [0, 1]);
        assert_eq!(planned_wheel(&cfg, &snap, PadSide::Left).slots, [2]);
        let banner = planned_banner;

        // The Right pad swaps the right hand, where the Claymore already is; with no hover
        // the banner names it as the weapon in that hand.
        let equipped = banner(&cfg, &mut snap, PadSide::Right, None);
        assert_eq!(equipped.title.as_deref(), Some("Claymore +25"));
        assert_eq!(equipped.subtitle, "R SWAP  |  EQUIPPED RH");
        assert!(!equipped.title_is_hovered && !equipped.title_unusable);
        let swap = banner(&cfg, &mut snap, PadSide::Right, Some(1));
        assert_eq!(swap.title.as_deref(), Some("Uchigatana"));
        assert_eq!(swap.subtitle, "R SWAP  |  SWAP RH");

        // The Left pad swaps the left hand, which holds none of the weapons: nothing is named
        // until its one zone, the Dagger (weapon 2), is hovered.
        let left = banner(&cfg, &mut snap, PadSide::Left, None);
        assert_eq!(
            (left.title, left.subtitle.as_str()),
            (None, "L SWAP+  |  SWAP LH")
        );
        cfg.state.trigger_mode = TriggerMode::HoverOnly;
        let click = banner(&cfg, &mut snap, PadSide::Left, Some(0));
        assert_eq!(click.title.as_deref(), Some("Dagger"));
        assert_eq!(click.subtitle, "L SWAP+  |  SWAP LH (CLICK)");

        snap.hardswap_lockout = Some("mid-roll");
        let locked = banner(&cfg, &mut snap, PadSide::Right, Some(1));
        assert_eq!(locked.subtitle, "R SWAP  |  LOCKED");
        assert!(locked.title_unusable);
        // The flag describes the named weapon: a banner that names none does not set it.
        let untitled = banner(&cfg, &mut snap, PadSide::Left, None);
        assert_eq!(
            (untitled.title, untitled.subtitle.as_str()),
            (None, "L SWAP+  |  LOCKED")
        );
        assert!(!untitled.title_unusable);
        snap.diag.hardswap_ready = false;
        let unavailable = banner(&cfg, &mut snap, PadSide::Right, Some(1));
        assert_eq!(unavailable.subtitle, "R SWAP  |  UNAVAILABLE");
        assert!(unavailable.title_unusable);
    }

    /// `slot`'s caption under each `(show_slot_badges, show_fp_cost)` combination, in the
    /// order `(off, off)`, `(on, off)`, `(off, on)`, `(on, on)`.
    fn captions(slot: WheelSlot<'_>) -> [String; 4] {
        [(false, false), (true, false), (false, true), (true, true)].map(|(badges, cost)| {
            let overlay = OverlayConfig {
                show_slot_badges: badges,
                show_fp_cost: cost,
                ..OverlayConfig::default()
            };
            slot_caption(slot, &overlay)
        })
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn spell_and_consumable_captions_follow_the_badge_and_cost_toggles() {
        // The badge counts compact indices, whatever raw slot the spell sits in.
        let mut comet = spell(1, "Comet", SpellSchool::Sorcery, 24);
        comet.raw_slot_index = 5;
        assert_eq!(
            captions(WheelSlot::Spell(&comet)),
            ["", "#2", "24 FP", "#2  24 FP"]
        );
        let free = spell(3, "Urgent Heal", SpellSchool::Incantation, 0);
        assert_eq!(captions(WheelSlot::Spell(&free)), ["", "#4", "", "#4"]);

        let stack = item(0, "Flask", 3, 0);
        assert_eq!(
            captions(WheelSlot::Consumable(&stack)),
            ["", "#1", "x3", "#1  x3"]
        );
        // An empty stack shows `0`; a stack's FP cost is only in the banner.
        let empty = item(2, "Head", 0, 12);
        assert_eq!(
            captions(WheelSlot::Consumable(&empty)),
            ["", "#3", "0", "#3  0"]
        );
        // A reusable tool shows its FP cost, or nothing when it is free.
        let ashes = tool(4, "Tiche", 100);
        assert_eq!(
            captions(WheelSlot::Consumable(&ashes)),
            ["", "#5", "100 FP", "#5  100 FP"]
        );
        let whistle = tool(5, "Whistle", 0);
        assert_eq!(
            captions(WheelSlot::Consumable(&whistle)),
            ["", "#6", "", "#6"]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn weapon_caption_always_tags_a_weapon_equipped_in_the_opposite_hand() {
        fn slot(info: &HardswapWeaponInfo, target_is_right: bool) -> WheelSlot<'_> {
            WheelSlot::Weapon {
                info,
                target_is_right,
                available: true,
            }
        }
        let mut claymore = weapon(0, "Claymore +25", 25);
        assert_eq!(captions(slot(&claymore, true)), ["", "#1", "+25", "#1 +25"]);

        // In the left hand while the wheel swaps the right hand: `LH` under every toggle
        // combination. The same weapon on a left-hand wheel is in its target hand: no tag.
        claymore.equipped_left_active = true;
        assert_eq!(
            captions(slot(&claymore, true)),
            ["LH", "#1 LH", "+25 LH", "#1 +25 LH"]
        );
        assert_eq!(
            captions(slot(&claymore, false)),
            ["", "#1", "+25", "#1 +25"]
        );

        let mut dagger = weapon(1, "Dagger", 0);
        dagger.equipped_right_active = true;
        assert_eq!(
            captions(slot(&dagger, false)),
            ["RH", "#2 RH", "RH", "#2 RH"]
        );
        assert_eq!(captions(slot(&dagger, true)), ["", "#2", "", "#2"]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn abbreviate_name_cuts_past_the_limit_by_characters() {
        assert_eq!(abbreviate_name("Comet"), "Comet");
        assert_eq!(abbreviate_name("Carian Slicer!"), "Carian Slicer!");
        assert_eq!(abbreviate_name("Glintstone Pebble"), "Glintstone Pe.");
        // Counted in characters, not bytes: 14 two-byte characters fit, 15 are cut to 13.
        assert_eq!(abbreviate_name(&"é".repeat(14)), "é".repeat(14));
        assert_eq!(
            abbreviate_name(&"é".repeat(15)),
            format!("{}.", "é".repeat(13))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn role_badge_and_empty_label_name_the_pad_and_its_role() {
        let cfg = StateConfig::default();
        assert_eq!(role_badge(PadSide::Right, &cfg), "R SPELLS");
        assert_eq!(role_badge(PadSide::Left, &cfg), "L SPELLS+");
        assert_eq!(empty_wheel_label(PadSide::Right, &cfg), "R SPELLS (empty)");
        assert_eq!(
            empty_wheel_label(PadSide::Left, &cfg),
            "L SPELLS+ (overflow)"
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn preview_pad_follows_the_edited_category_then_falls_back() {
        let mut cfg = StateConfig {
            right_pad_assignment: PadAssignment::Spells,
            left_pad_assignment: PadAssignment::Consumables,
            ..StateConfig::default()
        };
        assert_eq!(
            preview_pad(Some(PadCategory::Consumables), None, &cfg),
            Some(PadSide::Left)
        );
        assert_eq!(
            preview_pad(Some(PadCategory::Spells), None, &cfg),
            Some(PadSide::Right)
        );
        // No pad has the category, or nothing is being edited: the primary Spells pad.
        assert_eq!(
            preview_pad(Some(PadCategory::Hardswaps), None, &cfg),
            Some(PadSide::Right)
        );
        assert_eq!(preview_pad(None, None, &cfg), Some(PadSide::Right));

        // No Spells pad either: the first enabled pad, Right before Left.
        cfg.right_pad_assignment = PadAssignment::Disabled;
        assert_eq!(preview_pad(None, None, &cfg), Some(PadSide::Left));
        cfg.left_pad_assignment = PadAssignment::Disabled;
        assert_eq!(preview_pad(None, None, &cfg), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn preview_pad_follows_the_dragged_hand_anchor_under_match_pad() {
        let mut cfg = StateConfig {
            right_pad_assignment: PadAssignment::Hardswaps,
            left_pad_assignment: PadAssignment::HardswapOverflow,
            hardswap_hand: HardswapHand::MatchPad,
            ..StateConfig::default()
        };
        let hardswaps = Some(PadCategory::Hardswaps);
        assert_eq!(
            preview_pad(hardswaps, Some(false), &cfg),
            Some(PadSide::Left)
        );
        assert_eq!(
            preview_pad(hardswaps, Some(true), &cfg),
            Some(PadSide::Right)
        );
        assert_eq!(preview_pad(hardswaps, None, &cfg), Some(PadSide::Right));

        // The dragged hand's pad is not a Hardswaps pad: the category's preferred pad.
        cfg.left_pad_assignment = PadAssignment::Spells;
        assert_eq!(
            preview_pad(hardswaps, Some(false), &cfg),
            Some(PadSide::Right)
        );
        // Outside Match Pad the hand override is ignored.
        cfg.left_pad_assignment = PadAssignment::HardswapOverflow;
        cfg.hardswap_hand = HardswapHand::LeftActive;
        assert_eq!(
            preview_pad(hardswaps, Some(false), &cfg),
            Some(PadSide::Right)
        );
    }
}
