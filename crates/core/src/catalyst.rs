//! Catalyst capability descriptors, weapon stance handling, and automatic cast-button selection.

use crate::layout::{CastHand, PadSide};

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

fn right_button_for_stance(
    stance: WeaponStance,
    right: CatalystCapabilities,
    left: CatalystCapabilities,
) -> CastButton {
    match stance {
        // While two-handing the left weapon, R1/R2 act on the left weapon.
        WeaponStance::TwoHandLeft => right_hand_button(left),
        WeaponStance::OneHanded | WeaponStance::TwoHandRight => right_hand_button(right),
    }
}

fn left_hand_button(cap: CatalystCapabilities, stance: WeaponStance) -> CastButton {
    match stance {
        // Two-handing a left-hand weapon (or drawing it on Torrent) uses the right-hand
        // attack/strong-attack inputs in Elden Ring.
        WeaponStance::TwoHandLeft => right_hand_button(cap),
        WeaponStance::OneHanded | WeaponStance::TwoHandRight => {
            if cap.is_weapon_catalyst {
                CastButton::LeftSkill
            } else {
                CastButton::LeftLight
            }
        }
    }
}

/// Resolves which in-game button should be injected to cast a spell of `school`.
///
/// In `CastHand::Auto` mode, returns `None` if no currently active hand can cast `school`
/// (avoiding accidental melee swings or shields when no matching catalyst is active).
/// Explicit overrides (`Right`, `Left`, `PerPad`) always return a button while still
/// selecting heavy/skill inputs for weapon catalysts and respecting two-handed left stance.
pub fn resolve_cast_button(
    hand_pref: CastHand,
    source_pad: PadSide,
    school: SpellSchool,
    stance: WeaponStance,
    right: CatalystCapabilities,
    left: CatalystCapabilities,
) -> Option<CastButton> {
    match hand_pref {
        CastHand::Auto => match stance {
            WeaponStance::OneHanded => {
                if right.can_cast(school) {
                    Some(right_hand_button(right))
                } else if left.can_cast(school) {
                    Some(left_hand_button(left, stance))
                } else {
                    None
                }
            }
            WeaponStance::TwoHandRight => {
                if right.can_cast(school) {
                    Some(right_hand_button(right))
                } else {
                    None
                }
            }
            WeaponStance::TwoHandLeft => {
                if left.can_cast(school) {
                    Some(left_hand_button(left, stance))
                } else {
                    None
                }
            }
        },
        CastHand::Right => Some(right_button_for_stance(stance, right, left)),
        CastHand::Left => Some(left_hand_button(left, stance)),
        CastHand::PerPad => match source_pad {
            PadSide::Right => Some(right_button_for_stance(stance, right, left)),
            PadSide::Left => Some(left_hand_button(left, stance)),
        },
    }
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
    match stance {
        WeaponStance::OneHanded => [
            right.can_cast_any().then(|| right_hand_button(right)),
            left.can_cast_any().then(|| left_hand_button(left, stance)),
        ],
        WeaponStance::TwoHandRight => [
            right.can_cast_any().then(|| right_hand_button(right)),
            None,
        ],
        WeaponStance::TwoHandLeft => [
            left.can_cast_any().then(|| left_hand_button(left, stance)),
            None,
        ],
    }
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
    let r2_hand = match stance {
        WeaponStance::TwoHandLeft => left,
        WeaponStance::OneHanded | WeaponStance::TwoHandRight => right,
    };
    if !r2_hand.is_pure_catalyst() {
        return None;
    }
    if r2_hand.can_cast(slot2_school) {
        return Some(CastButton::RightLight);
    }
    if stance == WeaponStance::OneHanded && left.can_cast(slot2_school) {
        return Some(left_hand_button(left, stance));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staff() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(true, false, false, CatalystCapabilities::WEP_TYPE_STAFF)
    }

    fn seal() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(false, true, false, CatalystCapabilities::WEP_TYPE_SEAL)
    }

    fn dual_staff() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(true, true, false, CatalystCapabilities::WEP_TYPE_STAFF)
    }

    fn carian_sorcery_sword() -> CatalystCapabilities {
        // Thrusting sword (wep_type 15) with native is_weapon_catalyst flag
        CatalystCapabilities::from_weapon_param(true, false, true, 15)
    }

    fn plain_sword() -> CatalystCapabilities {
        CatalystCapabilities::from_weapon_param(false, false, false, 3)
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn auto_int_fth_staff_right_seal_left_picks_matching_hand() {
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                staff(),
                seal(),
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                staff(),
                seal(),
            ),
            Some(CastButton::LeftLight)
        );
        // Reversed hands (Seal Right, Staff Left)
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                seal(),
                staff(),
            ),
            Some(CastButton::LeftLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                seal(),
                staff(),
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
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                plain_sword(),
                dual_staff(),
            ),
            Some(CastButton::LeftLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                plain_sword(),
                dual_staff(),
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
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                css,
                seal(),
            ),
            Some(CastButton::RightHeavy)
        );
        // Incantation still goes to Seal in Left hand (L1)
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                css,
                seal(),
            ),
            Some(CastButton::LeftLight)
        );
        // Left hand 1H -> L2 (Skill)
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                plain_sword(),
                css,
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
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::TwoHandRight,
                staff(),
                seal(),
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::TwoHandRight,
                staff(),
                seal(),
            ),
            None
        );

        // Two-handing left seal (or left seal drawn on Torrent) -> casts via R1, right staff sheathed
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::TwoHandLeft,
                staff(),
                seal(),
            ),
            Some(CastButton::RightLight)
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::TwoHandLeft,
                staff(),
                seal(),
            ),
            None
        );

        // Two-handing left weapon catalyst -> casts via R2 (StrongAttack)
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::TwoHandLeft,
                plain_sword(),
                carian_sorcery_sword(),
            ),
            Some(CastButton::RightHeavy)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn auto_returns_none_when_no_matching_catalyst_is_active() {
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Sorcery,
                WeaponStance::OneHanded,
                plain_sword(),
                seal(),
            ),
            None
        );
        assert_eq!(
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Incantation,
                WeaponStance::OneHanded,
                plain_sword(),
                plain_sword(),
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
            resolve_cast_button(
                CastHand::Auto,
                PadSide::Right,
                SpellSchool::Other,
                WeaponStance::OneHanded,
                plain_sword(),
                seal(),
            ),
            Some(CastButton::LeftLight)
        );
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
