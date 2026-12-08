//! Catalyst capability descriptors, weapon stance handling, and automatic cast-button selection.

use crate::roles::{CastHand, PadSide};

/// Elden Ring spell school derived from `MAGIC_PARAM_ST::ez_state_behavior_type()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpellSchool {
    Sorcery,
    Incantation,
    Other,
}

impl SpellSchool {
    /// Converts `MAGIC_PARAM_ST::ez_state_behavior_type()`.
    /// In Elden Ring: 0 = Sorcery, 1 = Incantation.
    pub fn from_ez_state_behavior_type(val: u8) -> Self {
        match val {
            0 => SpellSchool::Sorcery,
            1 => SpellSchool::Incantation,
            _ => SpellSchool::Other,
        }
    }
}

/// Casting capabilities of a single equipped weapon/catalyst in one hand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CatalystCapabilities {
    pub can_sorcery: bool,
    pub can_incantation: bool,
    /// True for hybrid melee-weapon catalysts (e.g. Carian Sorcery Sword) that cast via
    /// Heavy Attack (`R2`) in the right hand / two-handed stance or Skill (`L2`) in the left hand.
    pub is_weapon_catalyst: bool,
}

impl CatalystCapabilities {
    /// Dedicated Glintstone Staff `WEP_TYPE` in `EquipParamWeapon`.
    pub const WEP_TYPE_STAFF: u16 = 57;
    /// Dedicated Sacred Seal `WEP_TYPE` in `EquipParamWeapon`.
    pub const WEP_TYPE_SEAL: u16 = 61;

    /// Builds a `CatalystCapabilities` descriptor from `EquipParamWeapon` fields.
    pub fn from_weapon_param(
        enable_magic: bool,
        enable_miracle: bool,
        is_weapon_catalyst_flag: bool,
        wep_type: u16,
    ) -> Self {
        let can_cast_anything = enable_magic || enable_miracle;
        let is_weapon_catalyst = can_cast_anything
            && (is_weapon_catalyst_flag
                || !matches!(wep_type, Self::WEP_TYPE_STAFF | Self::WEP_TYPE_SEAL));
        Self {
            can_sorcery: enable_magic,
            can_incantation: enable_miracle,
            is_weapon_catalyst,
        }
    }

    pub fn can_cast_any(self) -> bool {
        self.can_sorcery || self.can_incantation
    }

    /// True for dedicated non-weapon catalysts (Glintstone Staves and Sacred Seals) whose heavy
    /// attack (`R2`) is normally a melee bonk rather than a weapon swing or weapon-catalyst cast.
    pub fn is_pure_catalyst(self) -> bool {
        self.can_cast_any() && !self.is_weapon_catalyst
    }

    pub fn can_cast(self, school: SpellSchool) -> bool {
        match school {
            SpellSchool::Sorcery => self.can_sorcery,
            SpellSchool::Incantation => self.can_incantation,
            SpellSchool::Other => self.can_cast_any(),
        }
    }
}

/// Active weapon grip stance (maps directly from `ChrAsmArmStyle`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WeaponStance {
    #[default]
    OneHanded,
    TwoHandRight,
    TwoHandLeft,
}

impl WeaponStance {
    pub fn label(self) -> &'static str {
        match self {
            WeaponStance::OneHanded => "1H",
            WeaponStance::TwoHandRight => "2H-R",
            WeaponStance::TwoHandLeft => "2H-L",
        }
    }
}

/// In-game button to inject into `CSInGamePad` to trigger a spell cast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastButton {
    /// Right-hand / two-handed light attack (`UserInputKey::Attack`, R1).
    RightLight,
    /// Right-hand / two-handed heavy attack (`UserInputKey::StrongAttack`, R2).
    RightHeavy,
    /// Left-hand light attack / guard slot (`UserInputKey::Guard`, L1).
    LeftLight,
    /// Left-hand skill slot (`UserInputKey::Skill`, L2 — casts left-hand weapon catalysts).
    LeftSkill,
}

impl CastButton {
    pub fn label(self) -> &'static str {
        match self {
            CastButton::RightLight => "R1",
            CastButton::RightHeavy => "R2",
            CastButton::LeftLight => "L1",
            CastButton::LeftSkill => "L2",
        }
    }
}

fn right_hand_button(cap: CatalystCapabilities) -> CastButton {
    if cap.is_weapon_catalyst {
        CastButton::RightHeavy
    } else {
        CastButton::RightLight
    }
}

/// A drawn weapon and the in-game button that casts with it.
type ActiveHand = (CatalystCapabilities, CastButton);

/// Returns the drawn hands for `stance`: first the weapon on `R1`/`R2` (the right weapon, or the
/// left one while two-handing it, which Elden Ring also does when drawing it on Torrent), then
/// the one-handed left weapon on `L1`/`L2`. The second entry is `None` while two-handing, since
/// the other weapon is sheathed and `L1`/`L2` act on the two-handed weapon.
fn active_hands(
    stance: WeaponStance,
    right: CatalystCapabilities,
    left: CatalystCapabilities,
) -> [Option<ActiveHand>; 2] {
    let on_r1_r2 = |cap| Some((cap, right_hand_button(cap)));
    match stance {
        WeaponStance::OneHanded => {
            let left_button = if left.is_weapon_catalyst {
                CastButton::LeftSkill
            } else {
                CastButton::LeftLight
            };
            [on_r1_r2(right), Some((left, left_button))]
        }
        WeaponStance::TwoHandRight => [on_r1_r2(right), None],
        WeaponStance::TwoHandLeft => [on_r1_r2(left), None],
    }
}

/// Button of the first of `hands` that can cast `school`.
fn first_casting_button(hands: [Option<ActiveHand>; 2], school: SpellSchool) -> Option<CastButton> {
    hands
        .into_iter()
        .flatten()
        .find(|(cap, _)| cap.can_cast(school))
        .map(|(_, button)| button)
}

/// Resolves which in-game button should be injected to cast a spell of `school`.
///
/// In `CastHand::Auto` mode, returns `None` if no currently active hand can cast `school`
/// (avoiding accidental melee swings or shields when no matching catalyst is active).
/// Explicit overrides (`Right`, `Left`, `PerPad`) always return a button while still
/// selecting heavy/skill inputs for weapon catalysts. While two-handing either weapon
/// (`TwoHandRight` or `TwoHandLeft`), only that weapon is drawn and it is on `R1`/`R2`, so a
/// right and a left preference both resolve to the two-handed weapon's `R1`/`R2` button.
pub fn resolve_cast_button(
    hand_pref: CastHand,
    source_pad: PadSide,
    school: SpellSchool,
    stance: WeaponStance,
    right: CatalystCapabilities,
    left: CatalystCapabilities,
) -> Option<CastButton> {
    let hands = active_hands(stance, right, left);
    let [r1_r2_hand, left_hand] = hands;
    let hand = match (hand_pref, source_pad) {
        (CastHand::Auto, _) => return first_casting_button(hands, school),
        (CastHand::Right, _) | (CastHand::PerPad, PadSide::Right) => r1_r2_hand,
        (CastHand::Left, _) | (CastHand::PerPad, PadSide::Left) => left_hand.or(r1_r2_hand),
    };
    hand.map(|(_, button)| button)
}

/// Returns the physical shoulder buttons (`R1`/`R2`/`L1`/`L2`) that trigger a spell cast for
/// the active grip stance and equipped catalysts. Non-catalyst melee weapons, shields, and
/// sheathed off-hands are omitted so actions like shield block (`L1`) or melee swings do not
/// count as spell-cast holds.
pub fn active_cast_buttons(
    stance: WeaponStance,
    right: CatalystCapabilities,
    left: CatalystCapabilities,
) -> [Option<CastButton>; 2] {
    active_hands(stance, right, left).map(|hand| {
        hand.filter(|(cap, _)| cap.can_cast_any())
            .map(|(_, button)| button)
    })
}

/// Resolves which cast button to inject when intercepting heavy attack (`R2` / `StrongAttack`)
/// to cast Attuned Spell Slot 2.
///
/// Only activates when the hand controlled by `R2` (`left` in `TwoHandLeft`, `right` otherwise)
/// holds a **pure** non-weapon catalyst (Glintstone Staff or Sacred Seal) so normal melee weapons,
/// shields, bare hands, and hybrid weapon catalysts (e.g. Carian Sorcery Sword) keep their native
/// `R2` behavior completely untouched.
///
/// If the active `R2`-hand pure catalyst can cast `slot2_school`, returns `Some(RightLight)`
/// (`R1`, which casts right-hand or two-handed catalysts). In `OneHanded` stance, if the
/// right-hand pure catalyst is a different school than `slot2_school` (e.g. Staff RH + Seal LH
/// with an Incantation in Slot 2), falls back to the off-hand catalyst button when it can cast
/// `slot2_school`. Returns `None` if no active catalyst can cast `slot2_school`.
pub fn resolve_heavy_slot2_cast_button(
    stance: WeaponStance,
    right: CatalystCapabilities,
    left: CatalystCapabilities,
    slot2_school: SpellSchool,
) -> Option<CastButton> {
    let hands = active_hands(stance, right, left);
    // A pure catalyst on R2 is never a weapon catalyst, so its own cast button is `RightLight`.
    match hands[0] {
        Some((r2_hand, _)) if r2_hand.is_pure_catalyst() => {
            first_casting_button(hands, slot2_school)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staff() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(
            true,
            false,
            false,
            CatalystCapabilities::WEP_TYPE_STAFF,
        )
    }

    fn seal() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(
            false,
            true,
            false,
            CatalystCapabilities::WEP_TYPE_SEAL,
        )
    }

    fn dual_staff() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(
            true,
            true,
            false,
            CatalystCapabilities::WEP_TYPE_STAFF,
        )
    }

    fn carian_sorcery_sword() -> CatalystCapabilities {
        // Thrusting sword (wep_type 15) with native is_weapon_catalyst flag
        CatalystCapabilities::from_weapon_param(true, false, true, 15)
    }

    fn plain_sword() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(false, false, false, 3)
    }

    /// `resolve_cast_button` in `CastHand::Auto` mode, where the source pad does not matter.
    fn auto(
        school: SpellSchool,
        stance: WeaponStance,
        right: CatalystCapabilities,
        left: CatalystCapabilities,
    ) -> Option<CastButton> {
        resolve_cast_button(CastHand::Auto, PadSide::Right, school, stance, right, left)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn auto_int_fth_staff_right_seal_left_picks_matching_hand() {
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                staff(),
                seal()
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                staff(),
                seal()
            ),
            Some(CastButton::LeftLight)
        );
        // Reversed hands (Seal Right, Staff Left)
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                seal(),
                staff()
            ),
            Some(CastButton::LeftLight)
        );
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                seal(),
                staff()
            ),
            Some(CastButton::RightLight)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn auto_prefers_right_hand_for_dual_school_or_duplicate_catalysts() {
        // Staff of the Great Beyond in Right hand + Seal in Left hand -> prefers Right R1
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Left,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                dual_staff(),
                seal(),
            ),
            Some(CastButton::RightLight)
        );
        // Staff of the Great Beyond in Left hand only -> L1 for both schools
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                plain_sword(),
                dual_staff()
            ),
            Some(CastButton::LeftLight)
        );
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                plain_sword(),
                dual_staff()
            ),
            Some(CastButton::LeftLight)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn weapon_catalyst_uses_heavy_right_and_skill_left() {
        let css = carian_sorcery_sword();
        assert!(css.is_weapon_catalyst);

        // Right hand 1H -> R2
        assert_eq!(
            auto(SpellSchool::Sorcery, WeaponStance::OneHanded, css, seal()),
            Some(CastButton::RightHeavy)
        );
        // Incantation still goes to Seal in Left hand (L1)
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                css,
                seal()
            ),
            Some(CastButton::LeftLight)
        );
        // Left hand 1H -> L2 (Skill)
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                plain_sword(),
                css
            ),
            Some(CastButton::LeftSkill)
        );
        // Explicit Right override with weapon catalyst still injects R2 instead of thrusting R1
        assert_eq!(
            resolve_cast_button(
                CastHand::Right,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                css,
                plain_sword(),
            ),
            Some(CastButton::RightHeavy)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn two_handing_ignores_sheathed_hand_and_maps_left_2h_to_right_attacks() {
        // Two-handing right staff -> left seal is sheathed, so incantation skips instead of blocking
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::TwoHandRight,
                staff(),
                seal()
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::TwoHandRight,
                staff(),
                seal()
            ),
            None
        );

        // Two-handing left seal (or left seal drawn on Torrent) -> casts via R1, right staff sheathed
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::TwoHandLeft,
                staff(),
                seal()
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::TwoHandLeft,
                staff(),
                seal()
            ),
            None
        );

        // Two-handing left weapon catalyst -> casts via R2 (StrongAttack)
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::TwoHandLeft,
                plain_sword(),
                carian_sorcery_sword()
            ),
            Some(CastButton::RightHeavy)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn auto_returns_none_when_no_matching_catalyst_is_active() {
        assert_eq!(
            auto(
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                plain_sword(),
                seal()
            ),
            None
        );
        assert_eq!(
            auto(
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                plain_sword(),
                plain_sword()
            ),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn modded_melee_catalyst_without_sote_flag_still_detected_by_wep_type() {
        // Non-staff/seal wep_type with enable_miracle=true and flag=false -> still weapon catalyst
        let modded = CatalystCapabilities::from_weapon_param(false, true, false, 15);
        assert!(modded.can_incantation);
        assert!(modded.is_weapon_catalyst);

        // Non-catalyst weapon never flagged as weapon catalyst
        let non_cat = CatalystCapabilities::from_weapon_param(false, false, true, 15);
        assert!(!non_cat.can_cast(SpellSchool::Other));
        assert!(!non_cat.is_weapon_catalyst);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn explicit_overrides_respect_two_handed_left_stance_and_other_school() {
        let css = carian_sorcery_sword();

        // While two-handing a left-hand seal with a sheathed right weapon catalyst,
        // Right and PerPad(Right) must choose R1 (not R2 from the sheathed sword).
        assert_eq!(
            resolve_cast_button(
                CastHand::Right,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::TwoHandLeft,
                css,
                seal(),
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::PerPad,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::TwoHandLeft,
                css,
                seal(),
            ),
            Some(CastButton::RightLight)
        );
        // Conversely, two-handing a left weapon catalyst with a sheathed right staff -> R2.
        assert_eq!(
            resolve_cast_button(
                CastHand::Right,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::TwoHandLeft,
                staff(),
                css,
            ),
            Some(CastButton::RightHeavy)
        );

        // Explicit Left / PerPad(Left) overrides in 1H vs 2H-Left.
        assert_eq!(
            resolve_cast_button(
                CastHand::Left,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                staff(),
                seal(),
            ),
            Some(CastButton::LeftLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::PerPad,
                PadSide::Left,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                staff(),
                css,
            ),
            Some(CastButton::LeftSkill)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Left,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::TwoHandLeft,
                staff(),
                css,
            ),
            Some(CastButton::RightHeavy)
        );

        // SpellSchool::Other in Auto mode matches any active catalyst (prefers Right).
        assert_eq!(
            auto(
                SpellSchool::Other,
                WeaponStance::OneHanded,
                plain_sword(),
                seal()
            ),
            Some(CastButton::LeftLight)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn explicit_left_overrides_in_two_handed_right_stance_use_the_right_weapon() {
        // While two-handing the right weapon the left one is sheathed and L1/L2 are the right
        // weapon's guard/skill, so every hand preference must cast with R1/R2.
        // The sheathed left weapon (pure or weapon catalyst) must not affect the button.
        for (right, left) in [
            (staff(), seal()),
            (staff(), carian_sorcery_sword()),
            (carian_sorcery_sword(), seal()),
        ] {
            let expected = if right.is_weapon_catalyst {
                CastButton::RightHeavy
            } else {
                CastButton::RightLight
            };
            for (hand_pref, source_pad) in [
                (CastHand::Left, PadSide::Right),
                (CastHand::Left, PadSide::Left),
                (CastHand::PerPad, PadSide::Left),
                (CastHand::PerPad, PadSide::Right),
                (CastHand::Right, PadSide::Left),
            ] {
                assert_eq!(
                    resolve_cast_button(
                        hand_pref,
                        source_pad,
                        SpellSchool::Incantation,
                        WeaponStance::TwoHandRight,
                        right,
                        left,
                    ),
                    Some(expected),
                    "{hand_pref:?} from {source_pad:?} pad, right {right:?}, left {left:?}"
                );
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn active_cast_buttons_excludes_non_catalysts_and_sheathed_hands() {
        let css = carian_sorcery_sword();
        // Staff right + shield/sword left -> only R1 is a cast button (L1 shield block excluded).
        assert_eq!(
            active_cast_buttons(WeaponStance::OneHanded, staff(), plain_sword()),
            [Some(CastButton::RightLight), None]
        );
        // Staff right + Seal left -> R1 and L1.
        assert_eq!(
            active_cast_buttons(WeaponStance::OneHanded, staff(), seal()),
            [Some(CastButton::RightLight), Some(CastButton::LeftLight)]
        );
        // 2H Right Staff sheaths off-hand Seal -> only R1.
        assert_eq!(
            active_cast_buttons(WeaponStance::TwoHandRight, staff(), seal()),
            [Some(CastButton::RightLight), None]
        );
        // 2H Left Carian Sorcery Sword -> only R2.
        assert_eq!(
            active_cast_buttons(WeaponStance::TwoHandLeft, staff(), css),
            [Some(CastButton::RightHeavy), None]
        );
        // 1H Sword right + Carian Sorcery Sword left -> only L2.
        assert_eq!(
            active_cast_buttons(WeaponStance::OneHanded, plain_sword(), css),
            [None, Some(CastButton::LeftSkill)]
        );
        // Dual non-catalysts -> none.
        assert_eq!(
            active_cast_buttons(WeaponStance::OneHanded, plain_sword(), plain_sword()),
            [None, None]
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn heavy_slot2_only_intercepts_pure_non_weapon_catalysts() {
        let css = carian_sorcery_sword();

        // 1H pure Staff right + Sorcery in Slot 2 -> intercepts R2 and casts via R1.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                staff(),
                plain_sword(),
                SpellSchool::Sorcery,
            ),
            Some(CastButton::RightLight)
        );
        // 1H pure Seal right + Incantation in Slot 2 -> R1.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                seal(),
                plain_sword(),
                SpellSchool::Incantation,
            ),
            Some(CastButton::RightLight)
        );
        // 1H pure Staff right + pure Seal left + Incantation in Slot 2 -> off-hand Seal L1.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                staff(),
                seal(),
                SpellSchool::Incantation,
            ),
            Some(CastButton::LeftLight)
        );
        // 2H Right pure Staff sheaths off-hand Seal -> Incantation cannot cast, do not intercept.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::TwoHandRight,
                staff(),
                seal(),
                SpellSchool::Incantation,
            ),
            None
        );
        // 2H Left pure Seal (even with Sword in right hand) -> R2 belongs to Seal, casts via R1.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::TwoHandLeft,
                plain_sword(),
                seal(),
                SpellSchool::Incantation,
            ),
            Some(CastButton::RightLight)
        );
        // 1H plain Sword right + pure Seal left -> R2 is the Sword's heavy attack, NEVER intercept.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                plain_sword(),
                seal(),
                SpellSchool::Incantation,
            ),
            None
        );
        // Weapon catalyst (Carian Sorcery Sword) in R2 hand (1H, 2H-R, or 2H-L) -> NEVER intercept.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                css,
                seal(),
                SpellSchool::Sorcery,
            ),
            None
        );
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::TwoHandLeft,
                staff(),
                css,
                SpellSchool::Sorcery,
            ),
            None
        );
        // Pure Staff alone with Incantation in Slot 2 -> school mismatch, do not intercept.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                staff(),
                plain_sword(),
                SpellSchool::Incantation,
            ),
            None
        );
        // Dual-school pure Staff casts both schools on R1.
        assert_eq!(
            resolve_heavy_slot2_cast_button(
                WeaponStance::OneHanded,
                dual_staff(),
                plain_sword(),
                SpellSchool::Incantation,
            ),
            Some(CastButton::RightLight)
        );
    }
}
