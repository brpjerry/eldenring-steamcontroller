//! Dynamic touchpad zone partitioning, primary-pad spell cap, and coordinate-to-zone resolution.

use serde::{Deserialize, Serialize};

use crate::state::PadSample;

/// Maximum configurable spells assigned to the primary touchpad before overflowing.
pub const MAX_PRIMARY_PAD_SPELLS: usize = 12;

/// Default maximum spells assigned to the primary touchpad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_SPELLS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadSide {
    Left,
    Right,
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

/// How touchpad interaction triggers an immediate spell cast.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TriggerMode {
    /// Touch to preview/aim on the overlay; press/click the touchpad to immediately cast.
    /// Holding the click keeps the cast button held so chargeable spells charge naturally.
    #[default]
    Click,
    /// Touch and slide onto a spell slice; lifting your thumb casts it immediately
    /// (return to the center deadzone to cancel).
    TouchRelease,
    /// Cast immediately the moment your thumb touches a non-deadzone spell slice.
    TouchImmediate,
}

impl TriggerMode {
    pub const ALL: [TriggerMode; 3] = [
        TriggerMode::Click,
        TriggerMode::TouchRelease,
        TriggerMode::TouchImmediate,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TriggerMode::Click => "Click to Cast (Hold to Charge)",
            TriggerMode::TouchRelease => "Release to Cast (Deadzone Cancels)",
            TriggerMode::TouchImmediate => "Touch Immediate",
        }
    }
}

/// Controls which pad gets the first batch of attuned spell slots before overflowing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadSplitOrder {
    /// Right pad gets slots `0..primary_pad_max_spells`, overflow spills to Left pad.
    #[default]
    RightFirst,
    /// Left pad gets slots `0..primary_pad_max_spells`, overflow spills to Right pad.
    LeftFirst,
}

impl PadSplitOrder {
    pub const ALL: [PadSplitOrder; 2] = [PadSplitOrder::RightFirst, PadSplitOrder::LeftFirst];

    pub fn label(self) -> &'static str {
        match self {
            PadSplitOrder::RightFirst => "Right Pad First (Overflow -> Left)",
            PadSplitOrder::LeftFirst => "Left Pad First (Overflow -> Right)",
        }
    }

    pub fn primary_pad(self) -> PadSide {
        match self {
            PadSplitOrder::RightFirst => PadSide::Right,
            PadSplitOrder::LeftFirst => PadSide::Left,
        }
    }

    pub fn secondary_pad(self) -> PadSide {
        match self {
            PadSplitOrder::RightFirst => PadSide::Left,
            PadSplitOrder::LeftFirst => PadSide::Right,
        }
    }
}

/// Describes a single visual/logical zone on a pad for both hit-testing and overlay drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoneGeometry {
    /// Entire usable pad surface (used when a pad has exactly 1 assigned spell).
    FullPad,
    /// Angular wedge centered at `center_deg` (0 deg = North, clockwise) spanning `span_deg`.
    Wedge { center_deg: f32, span_deg: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadZoneSpec {
    pub zone_index: usize,
    pub short_dir: &'static str,
    pub geometry: ZoneGeometry,
}

/// Returns `(start_spell_index, spell_count)` assigned to `pad` for the given
/// `attuned_spell_count`, `primary_pad_max_spells` (clamped to `1..=12`), and `split_order`.
pub fn pad_spell_slice(
    pad: PadSide,
    attuned_spell_count: usize,
    primary_pad_max_spells: usize,
    split_order: PadSplitOrder,
) -> (usize, usize) {
    let cap = primary_pad_max_spells.clamp(1, MAX_PRIMARY_PAD_SPELLS);
    let primary_count = attuned_spell_count.min(cap);
    let secondary_count = attuned_spell_count.saturating_sub(primary_count);

    if pad == split_order.primary_pad() {
        (0, primary_count)
    } else {
        (primary_count, secondary_count)
    }
}

/// Returns the dynamic zone specifications partitioning a pad cleanly across `spell_count`
/// assigned spells with no empty wasted slots.
pub fn dynamic_zones(spell_count: usize) -> Vec<PadZoneSpec> {
    match spell_count {
        0 => Vec::new(),
        1 => vec![PadZoneSpec {
            zone_index: 0,
            short_dir: "ALL",
            geometry: ZoneGeometry::FullPad,
        }],
        n => {
            let step = 360.0 / n as f32;
            (0..n)
                .map(|i| PadZoneSpec {
                    zone_index: i,
                    short_dir: short_dir_label(n, i),
                    geometry: ZoneGeometry::Wedge {
                        center_deg: i as f32 * step,
                        span_deg: step,
                    },
                })
                .collect()
        }
    }
}

fn short_dir_label(total: usize, index: usize) -> &'static str {
    match total {
        2 => match index {
            0 => "TOP",
            1 => "BOT",
            _ => "",
        },
        4 => match index {
            0 => "N",
            1 => "E",
            2 => "S",
            3 => "W",
            _ => "",
        },
        8 => {
            const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
            DIRS.get(index).copied().unwrap_or("")
        }
        _ => "",
    }
}

/// Resolves a touchpad sample into a zone index `0..zone_count` for a dynamically partitioned pad.
///
/// - `zone_count == 0`: always returns `None` (pad inactive).
/// - `zone_count == 1`: entire usable pad maps to `Some(0)`.
/// - `zone_count >= 2`: partitions into `zone_count` equal angular sectors starting at North (`0 deg`)
///   clockwise, respecting `center_deadzone` and `hysteresis_deg` (clamped to 35% of sector width).
pub fn resolve_zone(
    zone_count: usize,
    sample: PadSample,
    center_deadzone: f32,
    hysteresis_deg: f32,
    previous_zone: Option<usize>,
) -> Option<usize> {
    if !sample.touched || zone_count == 0 {
        return None;
    }
    if zone_count == 1 {
        return Some(0);
    }

    let radius = sample.radius();
    let deadzone = center_deadzone.clamp(0.0, 0.75);
    if deadzone > 0.0 && radius < deadzone {
        return None;
    }
    if radius == 0.0 {
        return Some(previous_zone.filter(|&p| p < zone_count).unwrap_or(0));
    }

    let step = 360.0 / zone_count as f32;
    // Screen-space clockwise angle from North (0, -1).
    let angle_deg = sample.x.atan2(-sample.y).to_degrees().rem_euclid(360.0);

    if let Some(prev) = previous_zone
        && prev < zone_count
    {
        let prev_center = prev as f32 * step;
        let diff = shortest_angular_distance_deg(angle_deg, prev_center);
        let half_span = step * 0.5 + hysteresis_deg.clamp(0.0, step * 0.35);
        if diff <= half_span {
            return Some(prev);
        }
    }

    let wedge = (((angle_deg + step * 0.5) / step).floor() as usize) % zone_count;
    Some(wedge)
}

fn shortest_angular_distance_deg(a: f32, b: f32) -> f32 {
    let mut d = (a - b).rem_euclid(360.0);
    if d > 180.0 {
        d = 360.0 - d;
    }
    d
}

/// Maps `(pad, zone_index)` to a compacted attuned spell index (`0..attuned_spell_count`).
pub fn spell_index_for_zone(
    pad: PadSide,
    zone_index: usize,
    attuned_spell_count: usize,
    primary_pad_max_spells: usize,
    split_order: PadSplitOrder,
) -> Option<usize> {
    let (start, count) = pad_spell_slice(
        pad,
        attuned_spell_count,
        primary_pad_max_spells,
        split_order,
    );
    (zone_index < count).then_some(start + zone_index)
}

/// A single non-empty attuned spell entry compacted from `EquipMagicData.entries[14]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpellSlotRef {
    pub compact_index: usize,
    pub raw_slot_index: usize,
    pub param_id: i32,
}

/// Compacts raw `EquipMagicData.entries` (skipping `-1` empty and multi-slot continuation
/// holes) so every touchpad zone maps to a real attuned spell with its true `raw_slot_index`.
pub fn compact_attuned_spells(raw_param_ids: &[i32]) -> Vec<SpellSlotRef> {
    let mut out = Vec::new();
    for (raw_idx, &param_id) in raw_param_ids.iter().enumerate() {
        if param_id > 0 {
            out.push(SpellSlotRef {
                compact_index: out.len(),
                raw_slot_index: raw_idx,
                param_id,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(x: f32, y: f32) -> PadSample {
        PadSample {
            touched: true,
            clicked: false,
            x,
            y,
            pressure: 0.5,
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_split_zero_and_one_spell_cover_inactive_and_full_pad() {
        assert!(dynamic_zones(0).is_empty());
        assert_eq!(resolve_zone(0, touch(0.0, -0.8), 0.24, 6.0, None), None);

        let one = dynamic_zones(1);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].geometry, ZoneGeometry::FullPad);
        // Full pad maps everywhere — including center — to spell 0.
        assert_eq!(resolve_zone(1, touch(0.0, 0.0), 0.24, 6.0, None), Some(0));
        assert_eq!(resolve_zone(1, touch(-0.9, 0.9), 0.24, 6.0, None), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_split_two_spells_divides_pad_into_two_halves() {
        let two = dynamic_zones(2);
        assert_eq!(two.len(), 2);
        assert_eq!(
            two[0].geometry,
            ZoneGeometry::Wedge {
                center_deg: 0.0,
                span_deg: 180.0
            }
        );
        assert_eq!(
            two[1].geometry,
            ZoneGeometry::Wedge {
                center_deg: 180.0,
                span_deg: 180.0
            }
        );

        // Top half (including upper-left and upper-right) -> zone 0; bottom half -> zone 1.
        assert_eq!(resolve_zone(2, touch(0.0, -0.8), 0.2, 6.0, None), Some(0));
        assert_eq!(resolve_zone(2, touch(0.8, -0.2), 0.2, 6.0, None), Some(0));
        assert_eq!(resolve_zone(2, touch(-0.8, -0.2), 0.2, 6.0, None), Some(0));
        assert_eq!(resolve_zone(2, touch(0.0, 0.8), 0.2, 6.0, None), Some(1));
        assert_eq!(resolve_zone(2, touch(0.8, 0.2), 0.2, 6.0, None), Some(1));
        assert_eq!(resolve_zone(2, touch(-0.8, 0.2), 0.2, 6.0, None), Some(1));
        assert_eq!(resolve_zone(2, touch(0.0, 0.0), 0.2, 6.0, None), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_split_covers_3_4_5_and_8_equal_sectors() {
        // 3 spells: N (0 deg), SE (120 deg), SW (240 deg).
        assert_eq!(resolve_zone(3, touch(0.0, -0.8), 0.2, 5.0, None), Some(0));
        assert_eq!(resolve_zone(3, touch(0.7, 0.4), 0.2, 5.0, None), Some(1));
        assert_eq!(resolve_zone(3, touch(-0.7, 0.4), 0.2, 5.0, None), Some(2));

        // 4 spells: N, E, S, W.
        assert_eq!(resolve_zone(4, touch(0.0, -0.8), 0.2, 5.0, None), Some(0));
        assert_eq!(resolve_zone(4, touch(0.8, 0.0), 0.2, 5.0, None), Some(1));
        assert_eq!(resolve_zone(4, touch(0.0, 0.8), 0.2, 5.0, None), Some(2));
        assert_eq!(resolve_zone(4, touch(-0.8, 0.0), 0.2, 5.0, None), Some(3));

        // 5 spells: 72-degree sectors centered at 0, 72, 144, 216, 288.
        let five = dynamic_zones(5);
        assert_eq!(five.len(), 5);
        for (i, deg) in [0.0_f32, 72.0, 144.0, 216.0, 288.0].into_iter().enumerate() {
            let rad = deg.to_radians();
            let s = touch(rad.sin() * 0.8, -rad.cos() * 0.8);
            assert_eq!(resolve_zone(5, s, 0.2, 5.0, None), Some(i));
        }

        // 8 spells: N, NE, E, SE, S, SW, W, NW.
        assert_eq!(resolve_zone(8, touch(0.0, -0.8), 0.25, 5.0, None), Some(0));
        assert_eq!(resolve_zone(8, touch(0.6, -0.6), 0.25, 5.0, None), Some(1));
        assert_eq!(resolve_zone(8, touch(0.8, 0.0), 0.25, 5.0, None), Some(2));
        assert_eq!(resolve_zone(8, touch(0.6, 0.6), 0.25, 5.0, None), Some(3));
        assert_eq!(resolve_zone(8, touch(0.0, 0.8), 0.25, 5.0, None), Some(4));
        assert_eq!(resolve_zone(8, touch(-0.6, 0.6), 0.25, 5.0, None), Some(5));
        assert_eq!(resolve_zone(8, touch(-0.8, 0.0), 0.25, 5.0, None), Some(6));
        assert_eq!(resolve_zone(8, touch(-0.6, -0.6), 0.25, 5.0, None), Some(7));
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn hysteresis_and_zero_deadzone_behave_cleanly() {
        // 25 deg is 2.5 deg past the 22.5 deg boundary between zone 0 and zone 1 in an 8-way split.
        let angle_rad = 25.0_f32.to_radians();
        let sample = touch(angle_rad.sin() * 0.8, -angle_rad.cos() * 0.8);
        assert_eq!(resolve_zone(8, sample, 0.25, 6.0, Some(0)), Some(0));
        assert_eq!(resolve_zone(8, sample, 0.25, 6.0, None), Some(1));

        // Stale previous_zone >= zone_count (after unequipping spells) does not stick or panic.
        assert_eq!(resolve_zone(2, touch(0.0, 0.8), 0.2, 6.0, Some(5)), Some(1));

        // Zero deadzone allows selecting right at the origin.
        assert_eq!(resolve_zone(4, touch(0.0, 0.0), 0.0, 6.0, None), Some(0));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn primary_pad_cap_splits_overflow_for_right_first_and_left_first() {
        // 6 spells with primary cap = 4 -> primary gets 0..4, secondary gets 4..6.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 6, 4, PadSplitOrder::RightFirst),
            (0, 4)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 6, 4, PadSplitOrder::RightFirst),
            (4, 2)
        );
        assert_eq!(
            spell_index_for_zone(PadSide::Right, 3, 6, 4, PadSplitOrder::RightFirst),
            Some(3)
        );
        assert_eq!(
            spell_index_for_zone(PadSide::Right, 4, 6, 4, PadSplitOrder::RightFirst),
            None
        );
        assert_eq!(
            spell_index_for_zone(PadSide::Left, 0, 6, 4, PadSplitOrder::RightFirst),
            Some(4)
        );
        assert_eq!(
            spell_index_for_zone(PadSide::Left, 1, 6, 4, PadSplitOrder::RightFirst),
            Some(5)
        );
        assert_eq!(
            spell_index_for_zone(PadSide::Left, 2, 6, 4, PadSplitOrder::RightFirst),
            None
        );

        // LeftFirst flips primary and secondary pads.
        assert_eq!(
            pad_spell_slice(PadSide::Left, 6, 4, PadSplitOrder::LeftFirst),
            (0, 4)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Right, 6, 4, PadSplitOrder::LeftFirst),
            (4, 2)
        );

        // Fewer spells than cap -> secondary pad gets 0.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 2, 8, PadSplitOrder::RightFirst),
            (0, 2)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 2, 8, PadSplitOrder::RightFirst),
            (2, 0)
        );

        // Cap clamps cleanly to 1..=12.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 5, 0, PadSplitOrder::RightFirst),
            (0, 1)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 5, 0, PadSplitOrder::RightFirst),
            (1, 4)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Right, 14, 99, PadSplitOrder::RightFirst),
            (0, 12)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 14, 99, PadSplitOrder::RightFirst),
            (12, 2)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn compact_attuned_spells_skips_multislot_continuation_holes() {
        let raw = [4000, 4361, -1, 4200, -1, -1, 6700, -1, -1, -1, -1, -1, -1, -1];
        let compacted = compact_attuned_spells(&raw);
        assert_eq!(compacted.len(), 4);
        assert_eq!(
            compacted[0],
            SpellSlotRef {
                compact_index: 0,
                raw_slot_index: 0,
                param_id: 4000
            }
        );
        assert_eq!(
            compacted[1],
            SpellSlotRef {
                compact_index: 1,
                raw_slot_index: 1,
                param_id: 4361
            }
        );
        assert_eq!(
            compacted[2],
            SpellSlotRef {
                compact_index: 2,
                raw_slot_index: 3,
                param_id: 4200
            }
        );
        assert_eq!(
            compacted[3],
            SpellSlotRef {
                compact_index: 3,
                raw_slot_index: 6,
                param_id: 6700
            }
        );
    }
}
