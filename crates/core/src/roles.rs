//! The pads and the roles a config gives them: pad sides, per-pad values, pad
//! assignments and their categories, and the cast and hardswap hand choices.

use std::ops::{Index, IndexMut};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadSide {
    Left,
    Right,
}

impl PadSide {
    /// Both pads, Right first: the order the mod draws and lists them in.
    pub const BOTH: [PadSide; 2] = [PadSide::Right, PadSide::Left];

    pub const fn other(self) -> Self {
        match self {
            PadSide::Left => PadSide::Right,
            PadSide::Right => PadSide::Left,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            PadSide::Left => "Left",
            PadSide::Right => "Right",
        }
    }

    /// `"L"` or `"R"`, the pad's tag in the overlay and diagnostics.
    pub const fn letter(self) -> &'static str {
        match self {
            PadSide::Left => "L",
            PadSide::Right => "R",
        }
    }
}

/// One value per trackpad, indexed by [`PadSide`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PerPad<T> {
    pub left: T,
    pub right: T,
}

impl<T> PerPad<T> {
    /// Builds each pad's value from its side.
    pub fn from_fn(mut f: impl FnMut(PadSide) -> T) -> Self {
        Self {
            left: f(PadSide::Left),
            right: f(PadSide::Right),
        }
    }
}

impl<T> Index<PadSide> for PerPad<T> {
    type Output = T;

    fn index(&self, side: PadSide) -> &T {
        match side {
            PadSide::Left => &self.left,
            PadSide::Right => &self.right,
        }
    }
}

impl<T> IndexMut<PadSide> for PerPad<T> {
    fn index_mut(&mut self, side: PadSide) -> &mut T {
        match side {
            PadSide::Left => &mut self.left,
            PadSide::Right => &mut self.right,
        }
    }
}

/// Which hand's cast action to trigger when casting a spell from a touchpad.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CastHand {
    /// Automatically choose the active hand and button (R1/L1/R2/L2) capable of casting
    /// the spell's school, including weapon catalysts. Default.
    #[default]
    Auto,
    /// Cast using Right Hand (R1, or R2 for a weapon catalyst).
    Right,
    /// Cast using Left Hand (L1, or L2 for a left-hand weapon catalyst).
    Left,
    /// Right touchpad casts with Right hand; Left touchpad casts with Left hand.
    PerPad,
}

impl CastHand {
    pub const ALL: [CastHand; 4] = [
        CastHand::Auto,
        CastHand::Right,
        CastHand::Left,
        CastHand::PerPad,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CastHand::Auto => "Auto-Detect Catalyst",
            CastHand::Right => "Right Hand (R1/R2)",
            CastHand::Left => "Left Hand (L1/L2)",
            CastHand::PerPad => "Match Pad (R->RH, L->LH)",
        }
    }
}

/// How touchpad interaction selects and/or triggers a wheel's slots (cast a spell, use a Quick
/// Item, or hardswap a weapon).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriggerMode {
    /// Touch to preview/aim on the overlay; press/click the touchpad to immediately cast.
    /// Holding the click keeps the cast button held so chargeable spells charge naturally.
    #[default]
    Click,
    /// Touch and slide onto a slice; lifting your thumb triggers it immediately
    /// (return to the center deadzone to cancel).
    TouchRelease,
    /// Trigger immediately the moment your thumb touches a non-deadzone slice.
    TouchImmediate,
    /// Disable touchpad casting and item use; hovering a slice switches Elden Ring's equipped
    /// spell or Quick Item slot so the normal buttons (`R1`/`L1`/`R2`/`L2`, `UseItem`) act on
    /// it. Hardswaps pads still swap on click.
    HoverOnly,
}

impl TriggerMode {
    pub const ALL: [TriggerMode; 4] = [
        TriggerMode::Click,
        TriggerMode::TouchRelease,
        TriggerMode::TouchImmediate,
        TriggerMode::HoverOnly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TriggerMode::Click => "Click to Cast (Hold to Charge)",
            TriggerMode::TouchRelease => "Release to Cast (Deadzone Cancels)",
            TriggerMode::TouchImmediate => "Touch Immediate",
            TriggerMode::HoverOnly => "Hover to Select Only (Shoulder Buttons Cast)",
        }
    }

    /// Returns `true` when this mode injects virtual cast inputs directly from the touchpad,
    /// or `false` for [`TriggerMode::HoverOnly`].
    pub fn casts_from_touchpad(self) -> bool {
        !matches!(self, TriggerMode::HoverOnly)
    }
}

/// High-level item category assigned to a trackpad wheel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadCategory {
    Spells,
    Consumables,
    Hardswaps,
}

/// Which hand's active armament slot a Hardswaps trackpad swaps into.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HardswapHand {
    /// Swap into whichever Right-Hand armament slot (`RH1..RH3`) is currently active. Default.
    #[default]
    RightActive,
    /// Swap into whichever Left-Hand armament slot (`LH1..LH3`) is currently active.
    LeftActive,
    /// Right trackpad swaps Active Right Hand; Left trackpad swaps Active Left Hand.
    MatchPad,
}

impl HardswapHand {
    pub const ALL: [HardswapHand; 3] = [
        HardswapHand::RightActive,
        HardswapHand::LeftActive,
        HardswapHand::MatchPad,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HardswapHand::RightActive => "Active Right Hand",
            HardswapHand::LeftActive => "Active Left Hand",
            HardswapHand::MatchPad => "Match Pad (R->RH, L->LH)",
        }
    }

    /// Resolves whether a swap triggered on `source_pad` targets Right Hand (`true`) or Left Hand (`false`).
    pub const fn resolve_is_right_hand(self, source_pad: PadSide) -> bool {
        match self {
            HardswapHand::RightActive => true,
            HardswapHand::LeftActive => false,
            HardswapHand::MatchPad => matches!(source_pad, PadSide::Right),
        }
    }
}

/// Independent functional role assigned to either the Left or Right Steam Controller trackpad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadAssignment {
    /// Primary Attuned Spells wheel (all spells if no `SpellOverflow` pad is assigned,
    /// otherwise up to `primary_pad_max_spells`).
    Spells,
    /// Primary Quick Items (Consumables) wheel (all quick items if no `ConsumableOverflow`
    /// pad is assigned, otherwise up to `primary_pad_max_consumables`).
    Consumables,
    /// Primary Order-of-Acquisition weapon Hardswaps wheel (all pooled weapons up to
    /// `hardswap_max_weapons` if no `HardswapOverflow` pad is assigned, otherwise up to
    /// `primary_pad_max_hardswaps`).
    Hardswaps,
    /// Overflow Attuned Spells beyond `primary_pad_max_spells`.
    SpellOverflow,
    /// Overflow Quick Items beyond `primary_pad_max_consumables`.
    ConsumableOverflow,
    /// Overflow Hardswap weapons beyond `primary_pad_max_hardswaps`.
    HardswapOverflow,
    /// Pad left completely inert by this mod (no hover, actions, haptics, or overlay).
    Disabled,
}

impl PadAssignment {
    pub const ALL: [PadAssignment; 7] = [
        PadAssignment::Spells,
        PadAssignment::Consumables,
        PadAssignment::Hardswaps,
        PadAssignment::SpellOverflow,
        PadAssignment::ConsumableOverflow,
        PadAssignment::HardswapOverflow,
        PadAssignment::Disabled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PadAssignment::Spells => "Spells",
            PadAssignment::Consumables => "Consumables",
            PadAssignment::Hardswaps => "Hardswaps",
            PadAssignment::SpellOverflow => "Spell Overflow",
            PadAssignment::ConsumableOverflow => "Consumable Overflow",
            PadAssignment::HardswapOverflow => "Hardswap Overflow",
            PadAssignment::Disabled => "Disabled",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            PadAssignment::Spells => "SPELLS",
            PadAssignment::Consumables => "ITEMS",
            PadAssignment::Hardswaps => "SWAP",
            PadAssignment::SpellOverflow => "SPELLS+",
            PadAssignment::ConsumableOverflow => "ITEMS+",
            PadAssignment::HardswapOverflow => "SWAP+",
            PadAssignment::Disabled => "OFF",
        }
    }

    pub fn category(self) -> Option<PadCategory> {
        match self {
            PadAssignment::Spells | PadAssignment::SpellOverflow => Some(PadCategory::Spells),
            PadAssignment::Consumables | PadAssignment::ConsumableOverflow => {
                Some(PadCategory::Consumables)
            }
            PadAssignment::Hardswaps | PadAssignment::HardswapOverflow => {
                Some(PadCategory::Hardswaps)
            }
            PadAssignment::Disabled => None,
        }
    }

    pub fn is_primary(self) -> bool {
        matches!(
            self,
            PadAssignment::Spells | PadAssignment::Consumables | PadAssignment::Hardswaps
        )
    }

    pub fn is_overflow(self) -> bool {
        matches!(
            self,
            PadAssignment::SpellOverflow
                | PadAssignment::ConsumableOverflow
                | PadAssignment::HardswapOverflow
        )
    }

    pub fn is_disabled(self) -> bool {
        matches!(self, PadAssignment::Disabled)
    }

    pub fn overflow_for(category: PadCategory) -> Self {
        match category {
            PadCategory::Spells => PadAssignment::SpellOverflow,
            PadCategory::Consumables => PadAssignment::ConsumableOverflow,
            PadCategory::Hardswaps => PadAssignment::HardswapOverflow,
        }
    }
}

/// Fallback gamepad emulation for a trackpad when its assigned wheel role is currently
/// unavailable (for example, an empty overflow wheel, no active catalyst for any spell on the
/// wheel, or no available items/weapons).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadFallback {
    /// Leave the pad inert when its assigned wheel is unavailable (default).
    #[default]
    None,
    /// Emulate the Left analog stick (movement).
    LeftStick,
    /// Emulate the Right analog stick (camera).
    RightStick,
    /// Emulate the D-pad (Up / Down / Left / Right) on click / soft-press.
    DPad,
}

impl PadFallback {
    pub const ALL: [PadFallback; 4] = [
        PadFallback::None,
        PadFallback::LeftStick,
        PadFallback::RightStick,
        PadFallback::DPad,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PadFallback::None => "None",
            PadFallback::LeftStick => "Left Stick",
            PadFallback::RightStick => "Right Stick",
            PadFallback::DPad => "D-pad",
        }
    }
}

/// Pad that wins ties between the two pads: Left only when it is primary and Right is not.
pub fn priority_pad(assignments: PerPad<PadAssignment>) -> PadSide {
    if assignments.left.is_primary() && !assignments.right.is_primary() {
        PadSide::Left
    } else {
        PadSide::Right
    }
}

/// Returns the preferred pad for `category` (Primary beats Overflow; ties favor Right),
/// or `None` if neither pad is assigned to `category`.
pub fn preferred_pad_for_category(
    assignments: PerPad<PadAssignment>,
    category: PadCategory,
) -> Option<PadSide> {
    let r_cat = assignments.right.category() == Some(category);
    let l_cat = assignments.left.category() == Some(category);
    match (r_cat, l_cat) {
        (true, true) => Some(priority_pad(assignments)),
        (true, false) => Some(PadSide::Right),
        (false, true) => Some(PadSide::Left),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn per_pad_indexes_by_side_and_both_lists_right_first() {
        let mut pads = PerPad::from_fn(PadSide::letter);
        assert_eq!(
            pads,
            PerPad {
                left: "L",
                right: "R"
            }
        );
        assert_eq!((pads[PadSide::Left], pads[PadSide::Right]), ("L", "R"));
        pads[PadSide::Left] = "x";
        assert_eq!(
            pads,
            PerPad {
                left: "x",
                right: "R"
            }
        );

        // Right first is the order the wheels are drawn and the settings list the pads in.
        assert_eq!(PadSide::BOTH, [PadSide::Right, PadSide::Left]);
        assert_eq!(
            PadSide::BOTH.map(PadSide::other),
            [PadSide::Left, PadSide::Right]
        );
        assert_eq!(PadSide::BOTH.map(PadSide::label), ["Right", "Left"]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn preferred_pad_for_category_handles_primary_overflow_ties_and_absent_roles() {
        assert_eq!(
            preferred_pad_for_category(
                PerPad {
                    left: PadAssignment::SpellOverflow,
                    right: PadAssignment::Spells
                },
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        assert_eq!(
            preferred_pad_for_category(
                PerPad {
                    left: PadAssignment::Spells,
                    right: PadAssignment::SpellOverflow
                },
                PadCategory::Spells
            ),
            Some(PadSide::Left)
        );
        // Duplicate primary or duplicate overflow breaks ties in favor of Right.
        assert_eq!(
            preferred_pad_for_category(
                PerPad {
                    left: PadAssignment::Spells,
                    right: PadAssignment::Spells
                },
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        assert_eq!(
            preferred_pad_for_category(
                PerPad {
                    left: PadAssignment::SpellOverflow,
                    right: PadAssignment::SpellOverflow
                },
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        // Single-category pad wins regardless of side; absent category returns None.
        assert_eq!(
            preferred_pad_for_category(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                PadCategory::Consumables
            ),
            Some(PadSide::Left)
        );
        assert_eq!(
            preferred_pad_for_category(
                PerPad {
                    left: PadAssignment::Disabled,
                    right: PadAssignment::Disabled
                },
                PadCategory::Spells
            ),
            None
        );
    }
}
