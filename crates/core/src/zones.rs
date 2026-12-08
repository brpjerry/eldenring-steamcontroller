//! Splitting a pad into equal zones and resolving a touch to a zone.

use crate::state::PadSample;

/// Default normalized center deadzone radius (`0.0..=0.75`, settings slider `0.0..=0.65`) so resting
/// a thumb in the center of the trackpad feels comfortable without accidentally selecting or
/// triggering a slot, while framing Elden Ring's stock bottom-left HUD slot.
pub const DEFAULT_CENTER_DEADZONE: f32 = 0.40;

/// Largest normalized center deadzone radius a config may hold.
pub const MAX_CENTER_DEADZONE: f32 = 0.75;

/// Radial hysteresis applied when exiting an already-hovered zone inward toward the center
/// deadzone, preventing boundary jitter from flickering between `None` and `Some(zone)`.
const DEADZONE_RADIAL_HYSTERESIS: f32 = 0.03;

/// Describes a single visual/logical zone on a pad for both hit-testing and overlay drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ZoneGeometry {
    /// Entire usable pad surface (used when a pad has exactly 1 slot).
    FullPad,
    /// Angular wedge centered at `center_deg` (0 deg = North, clockwise) spanning `span_deg`.
    Wedge { center_deg: f32, span_deg: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadZoneSpec {
    pub geometry: ZoneGeometry,
}

/// Returns the clockwise angular offset in degrees applied to all sectors when
/// `rotate_half_step` is enabled: `(360 / zone_count) / 2` (`180 / zone_count`) for
/// `zone_count >= 2`, and `0.0` otherwise.
///
/// With 4 zones, this rotates `N/E/S/W` by `45 deg` into the four corner quadrants
/// (`NE/SE/SW/NW`) with vertical and horizontal dividers.
pub fn zone_rotation_offset_deg(zone_count: usize, rotate_half_step: bool) -> f32 {
    if rotate_half_step && zone_count >= 2 {
        180.0 / zone_count as f32
    } else {
        0.0
    }
}

/// Returns the dynamic zone specifications partitioning a pad cleanly into `zone_count` zones,
/// one per slot on its wheel, with no empty wasted slots.
pub fn dynamic_zones(zone_count: usize, rotate_half_step: bool) -> Vec<PadZoneSpec> {
    match zone_count {
        0 => Vec::new(),
        1 => vec![PadZoneSpec {
            geometry: ZoneGeometry::FullPad,
        }],
        n => {
            let step = 360.0 / n as f32;
            let offset = zone_rotation_offset_deg(n, rotate_half_step);
            (0..n)
                .map(|i| PadZoneSpec {
                    geometry: ZoneGeometry::Wedge {
                        center_deg: (i as f32 * step + offset).rem_euclid(360.0),
                        span_deg: step,
                    },
                })
                .collect()
        }
    }
}

/// Resolves a touchpad sample into a zone index `0..zone_count` for a dynamically partitioned pad.
///
/// - `zone_count == 0`: always returns `None` (pad inactive).
/// - `zone_count == 1`: entire usable pad maps to `Some(0)`.
/// - `zone_count >= 2`: partitions into `zone_count` equal angular sectors starting at North (`0 deg`)
///   plus [`zone_rotation_offset_deg`] clockwise, respecting `center_deadzone` and `hysteresis_deg`
///   (clamped to 35% of sector width).
pub fn resolve_zone(
    zone_count: usize,
    sample: PadSample,
    center_deadzone: f32,
    hysteresis_deg: f32,
    previous_zone: Option<usize>,
    rotate_half_step: bool,
) -> Option<usize> {
    if !sample.touched || zone_count == 0 {
        return None;
    }
    if zone_count == 1 {
        return Some(0);
    }

    let radius = sample.radius();
    let has_valid_prev = previous_zone.is_some_and(|p| p < zone_count);
    let effective_deadzone = if has_valid_prev {
        let margin = DEADZONE_RADIAL_HYSTERESIS.min(center_deadzone * 0.25);
        center_deadzone - margin
    } else {
        center_deadzone
    };
    if center_deadzone > 0.0 && radius < effective_deadzone {
        return None;
    }
    if radius == 0.0 {
        return Some(previous_zone.filter(|&p| p < zone_count).unwrap_or(0));
    }

    let step = 360.0 / zone_count as f32;
    let offset = zone_rotation_offset_deg(zone_count, rotate_half_step);
    // Screen-space clockwise angle from North (0, -1).
    let angle_deg = sample.x.atan2(-sample.y).to_degrees().rem_euclid(360.0);

    if let Some(prev) = previous_zone
        && prev < zone_count
    {
        let prev_center = (prev as f32 * step + offset).rem_euclid(360.0);
        let diff = shortest_angular_distance_deg(angle_deg, prev_center);
        let half_span = step * 0.5 + hysteresis_deg.clamp(0.0, step * 0.35);
        if diff <= half_span {
            return Some(prev);
        }
    }

    let shifted = (angle_deg - offset + step * 0.5).rem_euclid(360.0);
    let wedge = ((shifted / step).floor() as usize) % zone_count;
    Some(wedge)
}

fn shortest_angular_distance_deg(a: f32, b: f32) -> f32 {
    let mut d = (a - b).rem_euclid(360.0);
    if d > 180.0 {
        d = 360.0 - d;
    }
    d
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn touch(x: f32, y: f32) -> PadSample {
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
        assert!(dynamic_zones(0, false).is_empty());
        assert!(dynamic_zones(0, true).is_empty());
        assert_eq!(
            resolve_zone(0, touch(0.0, -0.8), 0.24, 6.0, None, false),
            None
        );

        for rotate in [false, true] {
            let one = dynamic_zones(1, rotate);
            assert_eq!(one.len(), 1);
            assert_eq!(one[0].geometry, ZoneGeometry::FullPad);
            // Full pad maps everywhere — including center — to spell 0.
            assert_eq!(
                resolve_zone(1, touch(0.0, 0.0), 0.24, 6.0, None, rotate),
                Some(0)
            );
            assert_eq!(
                resolve_zone(1, touch(-0.9, 0.9), 0.24, 6.0, None, rotate),
                Some(0)
            );
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_split_two_spells_divides_pad_into_two_halves() {
        let two = dynamic_zones(2, false);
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
        assert_eq!(
            resolve_zone(2, touch(0.0, -0.8), 0.2, 6.0, None, false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(2, touch(0.8, -0.2), 0.2, 6.0, None, false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(2, touch(-0.8, -0.2), 0.2, 6.0, None, false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(2, touch(0.0, 0.8), 0.2, 6.0, None, false),
            Some(1)
        );
        assert_eq!(
            resolve_zone(2, touch(0.8, 0.2), 0.2, 6.0, None, false),
            Some(1)
        );
        assert_eq!(
            resolve_zone(2, touch(-0.8, 0.2), 0.2, 6.0, None, false),
            Some(1)
        );
        assert_eq!(
            resolve_zone(2, touch(0.0, 0.0), 0.2, 6.0, None, false),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_split_covers_3_4_5_and_8_equal_sectors() {
        // 3 spells: N (0 deg), SE (120 deg), SW (240 deg).
        assert_eq!(
            resolve_zone(3, touch(0.0, -0.8), 0.2, 5.0, None, false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(3, touch(0.7, 0.4), 0.2, 5.0, None, false),
            Some(1)
        );
        assert_eq!(
            resolve_zone(3, touch(-0.7, 0.4), 0.2, 5.0, None, false),
            Some(2)
        );

        // 4 spells: N, E, S, W.
        assert_eq!(
            resolve_zone(4, touch(0.0, -0.8), 0.2, 5.0, None, false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(4, touch(0.8, 0.0), 0.2, 5.0, None, false),
            Some(1)
        );
        assert_eq!(
            resolve_zone(4, touch(0.0, 0.8), 0.2, 5.0, None, false),
            Some(2)
        );
        assert_eq!(
            resolve_zone(4, touch(-0.8, 0.0), 0.2, 5.0, None, false),
            Some(3)
        );

        // 5 spells: 72-degree sectors centered at 0, 72, 144, 216, 288.
        let five = dynamic_zones(5, false);
        assert_eq!(five.len(), 5);
        for (i, deg) in [0.0_f32, 72.0, 144.0, 216.0, 288.0].into_iter().enumerate() {
            let rad = deg.to_radians();
            let s = touch(rad.sin() * 0.8, -rad.cos() * 0.8);
            assert_eq!(resolve_zone(5, s, 0.2, 5.0, None, false), Some(i));
        }

        // 8 spells: N, NE, E, SE, S, SW, W, NW.
        assert_eq!(
            resolve_zone(8, touch(0.0, -0.8), 0.25, 5.0, None, false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(8, touch(0.6, -0.6), 0.25, 5.0, None, false),
            Some(1)
        );
        assert_eq!(
            resolve_zone(8, touch(0.8, 0.0), 0.25, 5.0, None, false),
            Some(2)
        );
        assert_eq!(
            resolve_zone(8, touch(0.6, 0.6), 0.25, 5.0, None, false),
            Some(3)
        );
        assert_eq!(
            resolve_zone(8, touch(0.0, 0.8), 0.25, 5.0, None, false),
            Some(4)
        );
        assert_eq!(
            resolve_zone(8, touch(-0.6, 0.6), 0.25, 5.0, None, false),
            Some(5)
        );
        assert_eq!(
            resolve_zone(8, touch(-0.8, 0.0), 0.25, 5.0, None, false),
            Some(6)
        );
        assert_eq!(
            resolve_zone(8, touch(-0.6, -0.6), 0.25, 5.0, None, false),
            Some(7)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn half_sector_rotation_aligns_zones_and_wraparound_hysteresis() {
        assert_eq!(zone_rotation_offset_deg(0, true), 0.0);
        assert_eq!(zone_rotation_offset_deg(1, true), 0.0);
        assert_eq!(zone_rotation_offset_deg(2, true), 90.0);
        assert_eq!(zone_rotation_offset_deg(3, true), 60.0);
        assert_eq!(zone_rotation_offset_deg(4, true), 45.0);
        assert_eq!(zone_rotation_offset_deg(8, true), 22.5);
        assert_eq!(zone_rotation_offset_deg(4, false), 0.0);

        // 2 spells rotated (+90 deg): Right half = zone 0, Left half = zone 1.
        let centers = |n: usize| -> Vec<f32> {
            dynamic_zones(n, true)
                .iter()
                .map(|z| match z.geometry {
                    ZoneGeometry::Wedge { center_deg, .. } => center_deg,
                    ZoneGeometry::FullPad => f32::NAN,
                })
                .collect()
        };
        assert_eq!(centers(2), vec![90.0, 270.0]);
        assert_eq!(
            resolve_zone(2, touch(0.8, 0.0), 0.2, 5.0, None, true),
            Some(0)
        );
        assert_eq!(
            resolve_zone(2, touch(0.2, -0.8), 0.2, 5.0, None, true),
            Some(0)
        );
        assert_eq!(
            resolve_zone(2, touch(-0.8, 0.0), 0.2, 5.0, None, true),
            Some(1)
        );
        assert_eq!(
            resolve_zone(2, touch(-0.2, 0.8), 0.2, 5.0, None, true),
            Some(1)
        );

        // 4 spells rotated (+45 deg): NE, SE, SW, NW corner quadrants with cardinal dividers.
        assert_eq!(centers(4), vec![45.0, 135.0, 225.0, 315.0]);
        assert_eq!(
            resolve_zone(4, touch(0.6, -0.6), 0.2, 5.0, None, true),
            Some(0)
        );
        assert_eq!(
            resolve_zone(4, touch(0.6, 0.6), 0.2, 5.0, None, true),
            Some(1)
        );
        assert_eq!(
            resolve_zone(4, touch(-0.6, 0.6), 0.2, 5.0, None, true),
            Some(2)
        );
        assert_eq!(
            resolve_zone(4, touch(-0.6, -0.6), 0.2, 5.0, None, true),
            Some(3)
        );

        // Wrap-around across the 0/360 deg divider between NW (zone 3, center 315) and NE (zone 0, center 45).
        let just_past_north = {
            let rad = 3.0_f32.to_radians();
            touch(rad.sin() * 0.8, -rad.cos() * 0.8)
        };
        let well_past_north = {
            let rad = 8.0_f32.to_radians();
            touch(rad.sin() * 0.8, -rad.cos() * 0.8)
        };
        assert_eq!(
            resolve_zone(4, just_past_north, 0.2, 6.0, Some(3), true),
            Some(3)
        );
        assert_eq!(
            resolve_zone(4, just_past_north, 0.2, 6.0, None, true),
            Some(0)
        );
        assert_eq!(
            resolve_zone(4, well_past_north, 0.2, 6.0, Some(3), true),
            Some(0)
        );

        // 3, 5, and 8 rotated sectors resolve accurately at every sector center.
        for n in [3usize, 5, 8] {
            let zones = dynamic_zones(n, true);
            assert_eq!(zones.len(), n);
            for (i, spec) in zones.iter().enumerate() {
                if let ZoneGeometry::Wedge { center_deg, .. } = spec.geometry {
                    let rad = center_deg.to_radians();
                    let s = touch(rad.sin() * 0.8, -rad.cos() * 0.8);
                    assert_eq!(resolve_zone(n, s, 0.2, 5.0, None, true), Some(i));
                }
            }
        }
    }

    // Bugs caught: 1, False positives: 0
    #[test]
    fn hysteresis_and_zero_deadzone_behave_cleanly() {
        // 25 deg is 2.5 deg past the 22.5 deg boundary between zone 0 and zone 1 in an 8-way split.
        let angle_rad = 25.0_f32.to_radians();
        let sample = touch(angle_rad.sin() * 0.8, -angle_rad.cos() * 0.8);
        assert_eq!(resolve_zone(8, sample, 0.25, 6.0, Some(0), false), Some(0));
        assert_eq!(resolve_zone(8, sample, 0.25, 6.0, None, false), Some(1));

        // Stale previous_zone >= zone_count (after unequipping spells) does not stick or panic.
        assert_eq!(
            resolve_zone(2, touch(0.0, 0.8), 0.2, 6.0, Some(5), false),
            Some(1)
        );

        // Zero deadzone allows selecting right at the origin.
        assert_eq!(
            resolve_zone(4, touch(0.0, 0.0), 0.0, 6.0, None, false),
            Some(0)
        );

        // Radial deadzone hysteresis keeps an active zone stable against boundary jitter near 0.40,
        // while moving well inside (< 0.37) exits cleanly back to the deadzone.
        let dz = DEFAULT_CENTER_DEADZONE;
        assert_eq!(
            resolve_zone(4, touch(0.0, -0.39), dz, 6.0, None, false),
            None
        );
        assert_eq!(
            resolve_zone(4, touch(0.0, -0.39), dz, 6.0, Some(0), false),
            Some(0)
        );
        assert_eq!(
            resolve_zone(4, touch(0.0, -0.36), dz, 6.0, Some(0), false),
            None
        );
        // Tiny positive deadzone still cancels cleanly at the origin.
        assert_eq!(
            resolve_zone(4, touch(0.0, 0.0), 0.02, 6.0, Some(0), false),
            None
        );
    }
}
