//! Touchpad zone layouts, spell-slot splitting, and coordinate-to-zone resolution.

use serde::{Deserialize, Serialize};

use crate::state::PadSample;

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

/// Spatial division of a single Steam Controller touchpad into spell zones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadLayout {
    Disabled,
    /// 4 cardinal radial wedges (N, E, S, W) with a cancel deadzone in the center.
    Radial4,
    /// Center button + 4 cardinal radial wedges (Center, N, E, S, W).
    Radial4WithCenter,
    /// 8 radial wedges including diagonals (N, NE, E, SE, S, SW, W, NW) with a cancel deadzone.
    Radial8,
    /// Center button + 8 radial wedges including diagonals (9 slots total).
    Radial8WithCenter,
    /// 3x3 square grid (9 slots total, matching the Steam Controller's square trackpad).
    Grid3x3,
}

impl PadLayout {
    pub const ALL: [PadLayout; 6] = [
        PadLayout::Disabled,
        PadLayout::Radial4,
        PadLayout::Radial4WithCenter,
        PadLayout::Radial8,
        PadLayout::Radial8WithCenter,
        PadLayout::Grid3x3,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PadLayout::Disabled => "Disabled (0 slots)",
            PadLayout::Radial4 => "4-Way Radial + Deadzone (4 slots)",
            PadLayout::Radial4WithCenter => "4-Way + Center (5 slots)",
            PadLayout::Radial8 => "8-Way Radial + Deadzone (8 slots)",
            PadLayout::Radial8WithCenter => "8-Way + Center (9 slots)",
            PadLayout::Grid3x3 => "3x3 Grid (9 slots)",
        }
    }

    pub fn zone_count(self) -> usize {
        match self {
            PadLayout::Disabled => 0,
            PadLayout::Radial4 => 4,
            PadLayout::Radial4WithCenter => 5,
            PadLayout::Radial8 => 8,
            PadLayout::Radial8WithCenter => 9,
            PadLayout::Grid3x3 => 9,
        }
    }

    pub fn is_grid(self) -> bool {
        matches!(self, PadLayout::Grid3x3)
    }

    pub fn has_center_slot(self) -> bool {
        matches!(
            self,
            PadLayout::Radial4WithCenter | PadLayout::Radial8WithCenter
        )
    }

    pub fn radial_wedge_count(self) -> usize {
        match self {
            PadLayout::Radial4 | PadLayout::Radial4WithCenter => 4,
            PadLayout::Radial8 | PadLayout::Radial8WithCenter => 8,
            PadLayout::Disabled | PadLayout::Grid3x3 => 0,
        }
    }
}

/// Controls which pad gets the first batch of attuned spell slots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PadSplitOrder {
    /// Right pad gets slots `0..right_zones`, overflow spills to Left pad.
    /// Default so most spells fit on the right pad alone via diagonals.
    #[default]
    RightFirst,
    /// Left pad gets slots `0..left_zones`, overflow spills to Right pad.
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
}

/// Describes a single visual/logical zone on a pad for both hit-testing and overlay drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoneGeometry {
    /// Center circle with normalized radius `0..=deadzone`.
    Center,
    /// Angular wedge centered at `center_deg` (0 deg = North, clockwise) spanning `span_deg`.
    Wedge { center_deg: f32, span_deg: f32 },
    /// Cell `(col, row)` in a 3x3 grid (`0..3`, left-to-right, top-to-bottom).
    GridCell { col: usize, row: usize },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadZoneSpec {
    pub zone_index: usize,
    pub short_dir: &'static str,
    pub geometry: ZoneGeometry,
}

/// Returns the ordered zone specifications for a given `PadLayout`.
pub fn layout_zones(layout: PadLayout) -> Vec<PadZoneSpec> {
    match layout {
        PadLayout::Disabled => Vec::new(),
        PadLayout::Radial4 => vec![
            PadZoneSpec {
                zone_index: 0,
                short_dir: "N",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 0.0,
                    span_deg: 90.0,
                },
            },
            PadZoneSpec {
                zone_index: 1,
                short_dir: "E",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 90.0,
                    span_deg: 90.0,
                },
            },
            PadZoneSpec {
                zone_index: 2,
                short_dir: "S",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 180.0,
                    span_deg: 90.0,
                },
            },
            PadZoneSpec {
                zone_index: 3,
                short_dir: "W",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 270.0,
                    span_deg: 90.0,
                },
            },
        ],
        PadLayout::Radial4WithCenter => vec![
            PadZoneSpec {
                zone_index: 0,
                short_dir: "C",
                geometry: ZoneGeometry::Center,
            },
            PadZoneSpec {
                zone_index: 1,
                short_dir: "N",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 0.0,
                    span_deg: 90.0,
                },
            },
            PadZoneSpec {
                zone_index: 2,
                short_dir: "E",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 90.0,
                    span_deg: 90.0,
                },
            },
            PadZoneSpec {
                zone_index: 3,
                short_dir: "S",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 180.0,
                    span_deg: 90.0,
                },
            },
            PadZoneSpec {
                zone_index: 4,
                short_dir: "W",
                geometry: ZoneGeometry::Wedge {
                    center_deg: 270.0,
                    span_deg: 90.0,
                },
            },
        ],
        PadLayout::Radial8 => {
            const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
            DIRS.iter()
                .enumerate()
                .map(|(i, &short_dir)| PadZoneSpec {
                    zone_index: i,
                    short_dir,
                    geometry: ZoneGeometry::Wedge {
                        center_deg: i as f32 * 45.0,
                        span_deg: 45.0,
                    },
                })
                .collect()
        }
        PadLayout::Radial8WithCenter => {
            const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
            let mut out = Vec::with_capacity(9);
            out.push(PadZoneSpec {
                zone_index: 0,
                short_dir: "C",
                geometry: ZoneGeometry::Center,
            });
            for (i, &short_dir) in DIRS.iter().enumerate() {
                out.push(PadZoneSpec {
                    zone_index: i + 1,
                    short_dir,
                    geometry: ZoneGeometry::Wedge {
                        center_deg: i as f32 * 45.0,
                        span_deg: 45.0,
                    },
                });
            }
            out
        }
        PadLayout::Grid3x3 => {
            const DIRS: [&str; 9] = ["NW", "N", "NE", "W", "C", "E", "SW", "S", "SE"];
            (0..9)
                .map(|i| PadZoneSpec {
                    zone_index: i,
                    short_dir: DIRS[i],
                    geometry: ZoneGeometry::GridCell {
                        col: i % 3,
                        row: i / 3,
                    },
                })
                .collect()
        }
    }
}

/// Resolves a touchpad sample into a zone index for `layout`.
///
/// Uses `previous_zone` and `hysteresis_deg` to prevent boundary jitter when the thumb
/// hovers near the edge between two radial wedges (especially diagonals).
pub fn resolve_zone(
    layout: PadLayout,
    sample: PadSample,
    center_deadzone: f32,
    hysteresis_deg: f32,
    previous_zone: Option<usize>,
) -> Option<usize> {
    if !sample.touched || layout == PadLayout::Disabled {
        return None;
    }

    if layout == PadLayout::Grid3x3 {
        let margin = (hysteresis_deg / 180.0).clamp(0.0, 0.12);
        let prev_col = previous_zone.map(|z| z % 3);
        let prev_row = previous_zone.map(|z| z / 3);

        let col = grid_axis_bucket(sample.x, prev_col, margin);
        let row = grid_axis_bucket(sample.y, prev_row, margin);
        return Some(row * 3 + col);
    }

    let radius = sample.radius();
    let deadzone = center_deadzone.clamp(0.05, 0.75);
    let radial_hyst = 0.03;

    let prev_is_center = layout.has_center_slot() && previous_zone == Some(0);
    let in_center = if prev_is_center {
        radius < deadzone + radial_hyst
    } else {
        radius < deadzone
    };

    if in_center {
        return if layout.has_center_slot() {
            Some(0)
        } else {
            None
        };
    }

    let wedges = layout.radial_wedge_count();
    let step = 360.0 / wedges as f32;
    let offset = if layout.has_center_slot() { 1 } else { 0 };

    // Screen-space clockwise angle from North (0, -1).
    let angle_deg = sample.x.atan2(-sample.y).to_degrees().rem_euclid(360.0);

    if let Some(prev) = previous_zone
        && prev >= offset
        && prev < offset + wedges
    {
        let prev_wedge = prev - offset;
        let prev_center = prev_wedge as f32 * step;
        let diff = shortest_angular_distance_deg(angle_deg, prev_center);
        let half_span = step * 0.5 + hysteresis_deg.clamp(0.0, step * 0.35);
        if diff <= half_span {
            return Some(prev);
        }
    }

    let wedge = (((angle_deg + step * 0.5) / step).floor() as usize) % wedges;
    Some(offset + wedge)
}

fn grid_axis_bucket(coord: f32, prev: Option<usize>, margin: f32) -> usize {
    let lo = -1.0 / 3.0;
    let hi = 1.0 / 3.0;
    match prev {
        Some(0) if coord < lo + margin => 0,
        Some(2) if coord > hi - margin => 2,
        Some(1) if coord > lo - margin && coord < hi + margin => 1,
        _ => {
            if coord < lo {
                0
            } else if coord > hi {
                2
            } else {
                1
            }
        }
    }
}

fn shortest_angular_distance_deg(a: f32, b: f32) -> f32 {
    let mut d = (a - b).rem_euclid(360.0);
    if d > 180.0 {
        d = 360.0 - d;
    }
    d
}

/// Maps `(pad, zone_index)` to a compacted attuned spell index (`0..14`) based on
/// the configured pad layouts and split order.
pub fn spell_index_for_zone(
    pad: PadSide,
    zone_index: usize,
    left_layout: PadLayout,
    right_layout: PadLayout,
    split_order: PadSplitOrder,
) -> Option<usize> {
    let left_count = left_layout.zone_count();
    let right_count = right_layout.zone_count();

    match (split_order, pad) {
        (PadSplitOrder::RightFirst, PadSide::Right) => {
            (zone_index < right_count).then_some(zone_index)
        }
        (PadSplitOrder::RightFirst, PadSide::Left) => {
            (zone_index < left_count).then(|| right_count + zone_index)
        }
        (PadSplitOrder::LeftFirst, PadSide::Left) => {
            (zone_index < left_count).then_some(zone_index)
        }
        (PadSplitOrder::LeftFirst, PadSide::Right) => {
            (zone_index < right_count).then(|| left_count + zone_index)
        }
    }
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
    fn radial8_resolves_cardinals_diagonals_and_center_deadzone() {
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.0, 0.0), 0.25, 5.0, None),
            None
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.1, -0.1), 0.25, 5.0, None),
            None
        );

        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.0, -0.8), 0.25, 5.0, None),
            Some(0)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.6, -0.6), 0.25, 5.0, None),
            Some(1)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.8, 0.0), 0.25, 5.0, None),
            Some(2)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.6, 0.6), 0.25, 5.0, None),
            Some(3)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(0.0, 0.8), 0.25, 5.0, None),
            Some(4)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(-0.6, 0.6), 0.25, 5.0, None),
            Some(5)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(-0.8, 0.0), 0.25, 5.0, None),
            Some(6)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, touch(-0.6, -0.6), 0.25, 5.0, None),
            Some(7)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn radial8_with_center_maps_center_to_zero_and_shifts_wedges() {
        assert_eq!(
            resolve_zone(
                PadLayout::Radial8WithCenter,
                touch(0.0, 0.0),
                0.25,
                5.0,
                None
            ),
            Some(0)
        );
        assert_eq!(
            resolve_zone(
                PadLayout::Radial8WithCenter,
                touch(0.0, -0.8),
                0.25,
                5.0,
                None
            ),
            Some(1)
        );
        assert_eq!(
            resolve_zone(
                PadLayout::Radial8WithCenter,
                touch(-0.6, -0.6),
                0.25,
                5.0,
                None
            ),
            Some(8)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hysteresis_prevents_flicker_near_diagonal_boundary() {
        let angle_rad = 25.0_f32.to_radians();
        let sample = touch(angle_rad.sin() * 0.8, -angle_rad.cos() * 0.8);
        assert_eq!(
            resolve_zone(PadLayout::Radial8, sample, 0.25, 6.0, Some(0)),
            Some(0)
        );
        assert_eq!(
            resolve_zone(PadLayout::Radial8, sample, 0.25, 6.0, None),
            Some(1)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn grid3x3_maps_all_nine_cells_in_reading_order() {
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(-0.8, -0.8), 0.2, 4.0, None),
            Some(0)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(0.0, -0.8), 0.2, 4.0, None),
            Some(1)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(0.8, -0.8), 0.2, 4.0, None),
            Some(2)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(-0.8, 0.0), 0.2, 4.0, None),
            Some(3)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(0.0, 0.0), 0.2, 4.0, None),
            Some(4)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(0.8, 0.0), 0.2, 4.0, None),
            Some(5)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(-0.8, 0.8), 0.2, 4.0, None),
            Some(6)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(0.0, 0.8), 0.2, 4.0, None),
            Some(7)
        );
        assert_eq!(
            resolve_zone(PadLayout::Grid3x3, touch(0.8, 0.8), 0.2, 4.0, None),
            Some(8)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn split_order_assigns_right_pad_first_and_overflows_to_left() {
        assert_eq!(
            spell_index_for_zone(
                PadSide::Right,
                0,
                PadLayout::Radial4,
                PadLayout::Radial8,
                PadSplitOrder::RightFirst
            ),
            Some(0)
        );
        assert_eq!(
            spell_index_for_zone(
                PadSide::Right,
                7,
                PadLayout::Radial4,
                PadLayout::Radial8,
                PadSplitOrder::RightFirst
            ),
            Some(7)
        );
        assert_eq!(
            spell_index_for_zone(
                PadSide::Left,
                0,
                PadLayout::Radial4,
                PadLayout::Radial8,
                PadSplitOrder::RightFirst
            ),
            Some(8)
        );
        assert_eq!(
            spell_index_for_zone(
                PadSide::Left,
                3,
                PadLayout::Radial4,
                PadLayout::Radial8,
                PadSplitOrder::RightFirst
            ),
            Some(11)
        );
        assert_eq!(
            spell_index_for_zone(
                PadSide::Left,
                4,
                PadLayout::Radial4,
                PadLayout::Radial8,
                PadSplitOrder::RightFirst
            ),
            None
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
