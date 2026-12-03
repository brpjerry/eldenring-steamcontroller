//! Dynamic touchpad zone partitioning, primary-pad spell cap, and coordinate-to-zone resolution.

use serde::{Deserialize, Serialize};

use crate::state::PadSample;

/// Maximum configurable spells assigned to the primary touchpad before overflowing.
pub const MAX_PRIMARY_PAD_SPELLS: usize = 12;

/// Default maximum spells assigned to the primary touchpad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_SPELLS: usize = 8;

/// Default Steam Controller 2 ("Triton") rounded-square trackpad corner radius as a fraction
/// of full pad side length (`0.0` = sharp square, `0.5` = circle).
pub const DEFAULT_TRACKPAD_CORNER_RATIO: f32 = 0.18;

/// Default normalized center deadzone radius (`0.0..=0.75`, settings slider `0.0..=0.65`) so resting
/// a thumb in the center of the trackpad feels comfortable without accidentally selecting or
/// casting a spell.
pub const DEFAULT_CENTER_DEADZONE: f32 = 0.35;

/// Radial hysteresis applied when exiting an already-hovered zone inward toward the center
/// deadzone, preventing boundary jitter from flickering between `None` and `Some(zone)`.
const DEADZONE_RADIAL_HYSTERESIS: f32 = 0.03;

/// Maximum hover/cast pulse scale factor applied to a spell icon (`1.06 + 0.03 * 1.0`).
pub const MAX_ICON_HOVER_BOOST: f32 = 1.09;

/// Pure per-pad spell icon placement and size budget computed for a pad's zones.
#[derive(Debug, Clone, PartialEq)]
pub struct PadIconLayout {
    /// Icon centers relative to the trackpad center (in pixels, matching `half` and `scale`).
    pub offsets: Vec<[f32; 2]>,
    /// Unboosted square icon side length in pixels.
    pub base_side: f32,
    /// Maximum allowed square icon side length at peak hover/cast pulse boost (`>= base_side`),
    /// strictly bounded so no two spell icons overlap even when icons overflow the pad outline.
    pub max_boosted_side: f32,
}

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

/// How touchpad interaction selects and/or casts spells.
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
    /// Disable touchpad casting entirely; hovering a slice switches Elden Ring's equipped
    /// spell slot so normal shoulder buttons/triggers (`R1`/`L1`/`R2`/`L2`) handle casting.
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
/// `attuned_spell_count`, `primary_pad_max_spells` (clamped to `1..=12`), `split_order`,
/// and whether overflow onto the secondary pad is enabled.
pub fn pad_spell_slice(
    pad: PadSide,
    attuned_spell_count: usize,
    primary_pad_max_spells: usize,
    split_order: PadSplitOrder,
    secondary_pad_enabled: bool,
) -> (usize, usize) {
    let cap = primary_pad_max_spells.clamp(1, MAX_PRIMARY_PAD_SPELLS);
    let primary_count = attuned_spell_count.min(cap);
    let secondary_count = if secondary_pad_enabled {
        attuned_spell_count.saturating_sub(primary_count)
    } else {
        0
    };

    if pad == split_order.primary_pad() {
        (0, primary_count)
    } else {
        (primary_count, secondary_count)
    }
}

/// Returns the ordered compacted attuned spell indices (`0..attuned_spell_count`) assigned to
/// `pad` after optionally reserving Slot 1 (`index 0`, default shoulder button) and/or Slot 2
/// (`index 1`, catalyst heavy attack `R2`).
pub fn pad_spell_indices(
    pad: PadSide,
    attuned_spell_count: usize,
    primary_pad_max_spells: usize,
    split_order: PadSplitOrder,
    secondary_pad_enabled: bool,
    exclude_slot1: bool,
    exclude_slot2: bool,
) -> Vec<usize> {
    let wheel_spells: Vec<usize> = (0..attuned_spell_count)
        .filter(|&idx| !(exclude_slot1 && idx == 0) && !(exclude_slot2 && idx == 1))
        .collect();
    let (slice_start, slice_len) = pad_spell_slice(
        pad,
        wheel_spells.len(),
        primary_pad_max_spells,
        split_order,
        secondary_pad_enabled,
    );
    wheel_spells[slice_start..slice_start + slice_len].to_vec()
}

/// Returns the clockwise angular offset in degrees applied to all sectors when
/// `rotate_half_step` is enabled: `(360 / zone_count) / 2` (`180 / zone_count`) for
/// `zone_count >= 2`, and `0.0` otherwise.
///
/// With 4 spells, this rotates `N/E/S/W` by `45 deg` into the four corner quadrants
/// (`NE/SE/SW/NW`) with vertical and horizontal dividers.
pub fn zone_rotation_offset_deg(zone_count: usize, rotate_half_step: bool) -> f32 {
    if rotate_half_step && zone_count >= 2 {
        180.0 / zone_count as f32
    } else {
        0.0
    }
}

/// Returns the dynamic zone specifications partitioning a pad cleanly across `spell_count`
/// assigned spells with no empty wasted slots.
pub fn dynamic_zones(spell_count: usize, rotate_half_step: bool) -> Vec<PadZoneSpec> {
    match spell_count {
        0 => Vec::new(),
        1 => vec![PadZoneSpec {
            zone_index: 0,
            short_dir: "ALL",
            geometry: ZoneGeometry::FullPad,
        }],
        n => {
            let step = 360.0 / n as f32;
            let offset = zone_rotation_offset_deg(n, rotate_half_step);
            (0..n)
                .map(|i| PadZoneSpec {
                    zone_index: i,
                    short_dir: short_dir_label(n, i, rotate_half_step),
                    geometry: ZoneGeometry::Wedge {
                        center_deg: (i as f32 * step + offset).rem_euclid(360.0),
                        span_deg: step,
                    },
                })
                .collect()
        }
    }
}

fn short_dir_label(total: usize, index: usize, rotate_half_step: bool) -> &'static str {
    if rotate_half_step {
        return match total {
            2 => match index {
                0 => "RIGHT",
                1 => "LEFT",
                _ => "",
            },
            4 => match index {
                0 => "NE",
                1 => "SE",
                2 => "SW",
                3 => "NW",
                _ => "",
            },
            _ => "",
        };
    }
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
    let deadzone = center_deadzone.clamp(0.0, 0.75);
    let has_valid_prev = previous_zone.is_some_and(|p| p < zone_count);
    let effective_deadzone = if has_valid_prev {
        let margin = DEADZONE_RADIAL_HYSTERESIS.min(deadzone * 0.25);
        deadzone - margin
    } else {
        deadzone
    };
    if deadzone > 0.0 && radius < effective_deadzone {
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

/// Exact distance from the center `(0, 0)` to the perimeter of the normalized `[-1, 1] x [-1, 1]`
/// rounded-square trackpad along screen-space clockwise ray `angle_deg` (`0 deg` = North).
///
/// `corner_ratio` is the corner radius as a fraction of full side length (`0.0..=0.5`).
pub fn ray_rounded_square_distance(angle_deg: f32, corner_ratio: f32) -> f32 {
    let rad = angle_deg.to_radians();
    let ax = rad.sin().abs();
    let ay = (-rad.cos()).abs();
    let t_box = 1.0 / ax.max(ay);

    let c = (corner_ratio.clamp(0.0, 0.5)) * 2.0;
    if c <= 0.0 {
        return t_box;
    }
    let k = 1.0 - c;
    if t_box * ax <= k || t_box * ay <= k {
        return t_box;
    }

    let b = k * (ax + ay);
    let diff = ax - ay;
    let disc = (c * c - k * k * diff * diff).max(0.0);
    b + disc.sqrt()
}

/// Returns the normalized point `[x, y]` in `[-1, 1] x [-1, 1]` where the ray at `angle_deg`
/// intersects the rounded-square trackpad perimeter.
pub fn rounded_square_boundary_point(angle_deg: f32, corner_ratio: f32) -> [f32; 2] {
    let rad = angle_deg.to_radians();
    let dist = ray_rounded_square_distance(angle_deg, corner_ratio);
    [rad.sin() * dist, -rad.cos() * dist]
}

/// Clamps a raw normalized touchpad sample `(x, y)` cleanly inside the rounded-square trackpad
/// silhouette with zero distortion anywhere inside the flat-edged interior.
pub fn clamp_to_rounded_square(x: f32, y: f32, corner_ratio: f32) -> [f32; 2] {
    let cx = x.clamp(-1.0, 1.0);
    let cy = y.clamp(-1.0, 1.0);
    let c = (corner_ratio.clamp(0.0, 0.5)) * 2.0;
    if c <= 0.0 {
        return [cx, cy];
    }
    let k = 1.0 - c;
    if cx.abs() > k && cy.abs() > k {
        // Project radially so the on-screen cursor angle always matches `resolve_zone`.
        let r = (cx * cx + cy * cy).sqrt();
        let d = ray_rounded_square_distance(cx.atan2(-cy).to_degrees(), corner_ratio);
        if r > d {
            return [cx * (d / r), cy * (d / r)];
        }
    }
    [cx, cy]
}

/// Samples ordered angles `(angle_deg, [x, y])` along the rounded-square perimeter for a sector
/// spanning `[start_deg, end_deg]`, preserving exact endpoints and any diagonal corners inside.
pub fn rounded_square_sector_samples(
    start_deg: f32,
    end_deg: f32,
    corner_ratio: f32,
) -> Vec<(f32, [f32; 2])> {
    let span = (end_deg - start_deg).abs();
    let steps = (span / 4.0).ceil().clamp(6.0, 64.0) as usize;
    let mut angles = Vec::with_capacity(steps + 5);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        angles.push(start_deg + (end_deg - start_deg) * t);
    }

    // Include exact 45-degree diagonal corners inside `(start_deg, end_deg)` so sharp/low-radius
    // corners never clip off vertices.
    let lo = start_deg.min(end_deg);
    let hi = start_deg.max(end_deg);
    let k_start = ((lo - 45.0) / 90.0).floor() as i32;
    let k_end = ((hi - 45.0) / 90.0).ceil() as i32;
    for k in k_start..=k_end {
        let corner = 45.0 + 90.0 * k as f32;
        if corner > lo + 0.05 && corner < hi - 0.05 {
            angles.push(corner);
        }
    }

    angles.sort_by(|a, b| a.total_cmp(b));
    let mut deduped: Vec<f32> = Vec::with_capacity(angles.len());
    for a in angles {
        if deduped.last().is_none_or(|&prev| (a - prev).abs() > 0.02) {
            deduped.push(a);
        }
    }
    if end_deg < start_deg {
        deduped.reverse();
    }

    deduped
        .into_iter()
        .map(|a| (a, rounded_square_boundary_point(a, corner_ratio)))
        .collect()
}

/// Computes the visual label/icon anchor `[x, y]` in normalized `[-1, 1] x [-1, 1]` trackpad
/// coordinates from pre-sampled wedge boundary points, keeping labels clear of the inner deadzone.
pub fn wedge_anchor_from_samples(
    center_deg: f32,
    samples: &[(f32, [f32; 2])],
    center_deadzone: f32,
    corner_ratio: f32,
) -> [f32; 2] {
    let deadzone = center_deadzone.clamp(0.0, 0.75);
    let mut net_area = 0.0_f32;
    let mut sum_x = 0.0_f32;
    let mut sum_y = 0.0_f32;
    for w in samples.windows(2) {
        let (a0, o0) = w[0];
        let (a1, o1) = w[1];
        let area_out = 0.5 * (o0[0] * o1[1] - o0[1] * o1[0]).abs();
        net_area += area_out;
        sum_x += area_out * (o0[0] + o1[0]) / 3.0;
        sum_y += area_out * (o0[1] + o1[1]) / 3.0;

        if deadzone > 0.0 {
            let r0 = a0.to_radians();
            let r1 = a1.to_radians();
            let i0 = [r0.sin() * deadzone, -r0.cos() * deadzone];
            let i1 = [r1.sin() * deadzone, -r1.cos() * deadzone];
            let area_in = 0.5 * (i0[0] * i1[1] - i0[1] * i1[0]).abs();
            net_area -= area_in;
            sum_x -= area_in * (i0[0] + i1[0]) / 3.0;
            sum_y -= area_in * (i0[1] + i1[1]) / 3.0;
        }
    }

    let center_rad = center_deg.to_radians();
    let outer_center = ray_rounded_square_distance(center_deg, corner_ratio);
    let min_r = deadzone + (outer_center - deadzone) * 0.50;

    if net_area <= 1e-5 {
        return [center_rad.sin() * min_r, -center_rad.cos() * min_r];
    }

    let cx = sum_x / net_area;
    let cy = sum_y / net_area;
    let r = (cx * cx + cy * cy).sqrt();
    if r < min_r {
        [center_rad.sin() * min_r, -center_rad.cos() * min_r]
    } else {
        [cx, cy]
    }
}

/// Computes the visual label/icon anchor `[x, y]` in normalized `[-1, 1] x [-1, 1]` trackpad
/// coordinates for `geometry`, using the area-weighted centroid of the clipped rounded-square
/// sector while keeping labels clear of the inner deadzone and outer border.
pub fn zone_anchor_normalized(
    geometry: ZoneGeometry,
    center_deadzone: f32,
    corner_ratio: f32,
) -> [f32; 2] {
    match geometry {
        ZoneGeometry::FullPad => [0.0, 0.0],
        ZoneGeometry::Wedge {
            center_deg,
            span_deg,
        } => {
            let start_deg = center_deg - span_deg * 0.5;
            let end_deg = center_deg + span_deg * 0.5;
            let samples = rounded_square_sector_samples(start_deg, end_deg, corner_ratio);
            wedge_anchor_from_samples(center_deg, &samples, center_deadzone, corner_ratio)
        }
    }
}

/// Minimum Euclidean distance from the origin `(0, 0)` to an axis-aligned square of half-side
/// `half_side` centered at `(cx, cy)`.
fn min_dist_origin_to_square(cx: f32, cy: f32, half_side: f32) -> f32 {
    let dx = (cx.abs() - half_side).max(0.0);
    let dy = (cy.abs() - half_side).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

/// Computes generous, legible spell icon centers and sizes for a pad overlay.
///
/// Icons are allowed to overflow the outer bounds of the rounded-square trackpad graphic so they
/// remain crisp and readable on compact overlays, while strictly obeying two geometric invariants:
/// 1. Every icon's bounding square clears the center deadzone (`inner_r`) so Elden Ring's stock
///    spell slot remains unobstructed when centered behind the deadzone.
/// 2. No two spell icons can ever overlap each other, even at peak hover/cast pulse scale
///    ([`MAX_ICON_HOVER_BOOST`]).
pub fn compute_icon_layout(
    zones: &[PadZoneSpec],
    half: f32,
    inner_r: f32,
    corner_ratio: f32,
    scale: f32,
) -> PadIconLayout {
    let n = zones.len();
    if n == 0 || half <= 0.0 || scale <= 0.0 {
        return PadIconLayout {
            offsets: Vec::new(),
            base_side: 0.0,
            max_boosted_side: 0.0,
        };
    }
    if n == 1 {
        let base_side = (half * 1.08).clamp(52.0 * scale, 160.0 * scale);
        return PadIconLayout {
            offsets: vec![[0.0, 0.0]],
            base_side,
            max_boosted_side: base_side * MAX_ICON_HOVER_BOOST,
        };
    }

    let desired_ratio = match n {
        2 => 0.78,
        3 => 0.74,
        4 => 0.70,
        5 => 0.62,
        6 => 0.56,
        7 => 0.50,
        8 => 0.46,
        _ => 0.38,
    };
    let min_desired = match n {
        2 => 72.0,
        3 => 68.0,
        4 => 64.0,
        5 => 56.0,
        6 => 50.0,
        7 => 44.0,
        8 => 40.0,
        _ => 32.0,
    } * scale;
    let target_side = (half * desired_ratio).max(min_desired).min(150.0 * scale);

    let dz_margin = 3.5 * scale;
    let pair_gap = 4.0 * scale;
    let clamped_inner_r = inner_r.max(0.0);

    let place_for_side = |side: f32| -> Vec<[f32; 2]> {
        let hs = side * 0.5;
        zones
            .iter()
            .map(|spec| match spec.geometry {
                ZoneGeometry::FullPad => [0.0, 0.0],
                ZoneGeometry::Wedge { center_deg, .. } => {
                    let rad = center_deg.to_radians();
                    let ux = rad.sin();
                    let uy = -rad.cos();
                    let outer_r = half * ray_rounded_square_distance(center_deg, corner_ratio);
                    let mut r = if clamped_inner_r > 0.0 {
                        clamped_inner_r + (outer_r - clamped_inner_r).max(0.0) * 0.58
                    } else {
                        outer_r * 0.55
                    };
                    if clamped_inner_r > 0.0 {
                        let target_clear = clamped_inner_r + dz_margin;
                        if min_dist_origin_to_square(ux * r, uy * r, hs) < target_clear {
                            let mut lo = r;
                            let mut hi = target_clear + hs * std::f32::consts::SQRT_2 + 1.0;
                            for _ in 0..16 {
                                let mid = 0.5 * (lo + hi);
                                if min_dist_origin_to_square(ux * mid, uy * mid, hs) < target_clear
                                {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            r = hi;
                        }
                    }
                    r = r.min(outer_r + hs * 0.55);
                    [ux * r, uy * r]
                }
            })
            .collect()
    };

    let min_pairwise_chebyshev = |pts: &[[f32; 2]]| -> f32 {
        let mut best = f32::INFINITY;
        for i in 0..pts.len() {
            for j in (i + 1)..pts.len() {
                let cheb = (pts[i][0] - pts[j][0])
                    .abs()
                    .max((pts[i][1] - pts[j][1]).abs());
                best = best.min(cheb);
            }
        }
        best
    };

    let mut side = target_side;
    for _ in 0..3 {
        let offsets = place_for_side(side);
        let min_cheb = min_pairwise_chebyshev(&offsets);
        let max_allowed_boosted = (min_cheb - pair_gap).max(min_cheb * 0.90).max(1.0);
        let max_base = max_allowed_boosted / MAX_ICON_HOVER_BOOST;
        if side <= max_base + 0.05 {
            break;
        }
        side = max_base;
    }

    let offsets = place_for_side(side);
    let min_cheb = min_pairwise_chebyshev(&offsets);
    let max_boosted_side = (min_cheb - pair_gap)
        .max(min_cheb * 0.90)
        .max(1.0)
        .min(target_side * MAX_ICON_HOVER_BOOST);
    let base_side = side.min(max_boosted_side / MAX_ICON_HOVER_BOOST);

    PadIconLayout {
        offsets,
        base_side,
        max_boosted_side,
    }
}

/// Input activity for one touchpad when deciding which pad occupies the shared tap-to-show overlay.
#[derive(Debug, Clone, Copy, Default)]
pub struct PadOverlayActivity {
    pub has_spells: bool,
    pub touched: bool,
    pub casting: bool,
    /// Pre-computed fade alpha (`0.0..=base_opacity`) from the pad's most recent touch.
    pub fade_alpha: f32,
}

/// Selects at most one `(pad, alpha)` to render in the shared bottom-left tap-to-show area
/// when `always_show` is disabled.
///
/// Precedence:
/// 1. Primary pad (per `split_order`) if it has spells and is touched or actively casting.
/// 2. Secondary pad if it has spells and is touched or actively casting.
/// 3. During post-release fade-out, whichever active pad has the higher remaining `fade_alpha`
///    (breaking ties in favor of the primary pad).
pub fn select_shared_overlay_pad(
    split_order: PadSplitOrder,
    right: PadOverlayActivity,
    left: PadOverlayActivity,
    base_opacity: f32,
) -> Option<(PadSide, f32)> {
    let primary = split_order.primary_pad();
    let secondary = split_order.secondary_pad();
    let (p, s) = match primary {
        PadSide::Right => (right, left),
        PadSide::Left => (left, right),
    };

    if p.has_spells && (p.touched || p.casting) {
        return Some((primary, base_opacity));
    }
    if s.has_spells && (s.touched || s.casting) {
        return Some((secondary, base_opacity));
    }

    let p_fade = (p.has_spells && p.fade_alpha > 0.01).then_some(p.fade_alpha);
    let s_fade = (s.has_spells && s.fade_alpha > 0.01).then_some(s.fade_alpha);
    match (p_fade, s_fade) {
        (Some(pa), Some(sa)) if pa >= sa => Some((primary, pa)),
        (Some(_), Some(sa)) => Some((secondary, sa)),
        (Some(pa), None) => Some((primary, pa)),
        (None, Some(sa)) => Some((secondary, sa)),
        (None, None) => None,
    }
}

/// Computes a smooth quadratic ease-out opacity during post-release fade-out (`elapsed_ms` in
/// `0..fade_out_ms`), reaching `0.0` with zero slope so the overlay dissolves cleanly like
/// Elden Ring's native HUD prompts.
pub fn ease_out_fade_alpha(elapsed_ms: f32, fade_out_ms: f32, base_opacity: f32) -> f32 {
    let base = base_opacity.clamp(0.0, 1.0);
    if fade_out_ms <= 0.0 {
        return 0.0;
    }
    let t = (elapsed_ms / fade_out_ms).clamp(0.0, 1.0);
    let remaining = 1.0 - t;
    (remaining * remaining * base).clamp(0.0, 1.0)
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
        assert!(dynamic_zones(0, false).is_empty());
        assert!(dynamic_zones(0, true).is_empty());
        assert_eq!(resolve_zone(0, touch(0.0, -0.8), 0.24, 6.0, None, false), None);

        for rotate in [false, true] {
            let one = dynamic_zones(1, rotate);
            assert_eq!(one.len(), 1);
            assert_eq!(one[0].geometry, ZoneGeometry::FullPad);
            // Full pad maps everywhere — including center — to spell 0.
            assert_eq!(resolve_zone(1, touch(0.0, 0.0), 0.24, 6.0, None, rotate), Some(0));
            assert_eq!(resolve_zone(1, touch(-0.9, 0.9), 0.24, 6.0, None, rotate), Some(0));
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
        assert_eq!(resolve_zone(2, touch(0.0, -0.8), 0.2, 6.0, None, false), Some(0));
        assert_eq!(resolve_zone(2, touch(0.8, -0.2), 0.2, 6.0, None, false), Some(0));
        assert_eq!(resolve_zone(2, touch(-0.8, -0.2), 0.2, 6.0, None, false), Some(0));
        assert_eq!(resolve_zone(2, touch(0.0, 0.8), 0.2, 6.0, None, false), Some(1));
        assert_eq!(resolve_zone(2, touch(0.8, 0.2), 0.2, 6.0, None, false), Some(1));
        assert_eq!(resolve_zone(2, touch(-0.8, 0.2), 0.2, 6.0, None, false), Some(1));
        assert_eq!(resolve_zone(2, touch(0.0, 0.0), 0.2, 6.0, None, false), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dynamic_split_covers_3_4_5_and_8_equal_sectors() {
        // 3 spells: N (0 deg), SE (120 deg), SW (240 deg).
        assert_eq!(resolve_zone(3, touch(0.0, -0.8), 0.2, 5.0, None, false), Some(0));
        assert_eq!(resolve_zone(3, touch(0.7, 0.4), 0.2, 5.0, None, false), Some(1));
        assert_eq!(resolve_zone(3, touch(-0.7, 0.4), 0.2, 5.0, None, false), Some(2));

        // 4 spells: N, E, S, W.
        assert_eq!(resolve_zone(4, touch(0.0, -0.8), 0.2, 5.0, None, false), Some(0));
        assert_eq!(resolve_zone(4, touch(0.8, 0.0), 0.2, 5.0, None, false), Some(1));
        assert_eq!(resolve_zone(4, touch(0.0, 0.8), 0.2, 5.0, None, false), Some(2));
        assert_eq!(resolve_zone(4, touch(-0.8, 0.0), 0.2, 5.0, None, false), Some(3));

        // 5 spells: 72-degree sectors centered at 0, 72, 144, 216, 288.
        let five = dynamic_zones(5, false);
        assert_eq!(five.len(), 5);
        for (i, deg) in [0.0_f32, 72.0, 144.0, 216.0, 288.0].into_iter().enumerate() {
            let rad = deg.to_radians();
            let s = touch(rad.sin() * 0.8, -rad.cos() * 0.8);
            assert_eq!(resolve_zone(5, s, 0.2, 5.0, None, false), Some(i));
        }

        // 8 spells: N, NE, E, SE, S, SW, W, NW.
        assert_eq!(resolve_zone(8, touch(0.0, -0.8), 0.25, 5.0, None, false), Some(0));
        assert_eq!(resolve_zone(8, touch(0.6, -0.6), 0.25, 5.0, None, false), Some(1));
        assert_eq!(resolve_zone(8, touch(0.8, 0.0), 0.25, 5.0, None, false), Some(2));
        assert_eq!(resolve_zone(8, touch(0.6, 0.6), 0.25, 5.0, None, false), Some(3));
        assert_eq!(resolve_zone(8, touch(0.0, 0.8), 0.25, 5.0, None, false), Some(4));
        assert_eq!(resolve_zone(8, touch(-0.6, 0.6), 0.25, 5.0, None, false), Some(5));
        assert_eq!(resolve_zone(8, touch(-0.8, 0.0), 0.25, 5.0, None, false), Some(6));
        assert_eq!(resolve_zone(8, touch(-0.6, -0.6), 0.25, 5.0, None, false), Some(7));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn half_sector_rotation_aligns_zones_labels_and_wraparound_hysteresis() {
        assert_eq!(zone_rotation_offset_deg(0, true), 0.0);
        assert_eq!(zone_rotation_offset_deg(1, true), 0.0);
        assert_eq!(zone_rotation_offset_deg(2, true), 90.0);
        assert_eq!(zone_rotation_offset_deg(3, true), 60.0);
        assert_eq!(zone_rotation_offset_deg(4, true), 45.0);
        assert_eq!(zone_rotation_offset_deg(8, true), 22.5);
        assert_eq!(zone_rotation_offset_deg(4, false), 0.0);

        // 2 spells rotated (+90 deg): Right half = zone 0, Left half = zone 1.
        let two_rot = dynamic_zones(2, true);
        assert_eq!(two_rot[0].short_dir, "RIGHT");
        assert_eq!(two_rot[1].short_dir, "LEFT");
        assert_eq!(resolve_zone(2, touch(0.8, 0.0), 0.2, 5.0, None, true), Some(0));
        assert_eq!(resolve_zone(2, touch(0.2, -0.8), 0.2, 5.0, None, true), Some(0));
        assert_eq!(resolve_zone(2, touch(-0.8, 0.0), 0.2, 5.0, None, true), Some(1));
        assert_eq!(resolve_zone(2, touch(-0.2, 0.8), 0.2, 5.0, None, true), Some(1));

        // 4 spells rotated (+45 deg): NE, SE, SW, NW corner quadrants with cardinal dividers.
        let four_rot = dynamic_zones(4, true);
        let dirs: Vec<&str> = four_rot.iter().map(|z| z.short_dir).collect();
        assert_eq!(dirs, vec!["NE", "SE", "SW", "NW"]);
        assert_eq!(resolve_zone(4, touch(0.6, -0.6), 0.2, 5.0, None, true), Some(0));
        assert_eq!(resolve_zone(4, touch(0.6, 0.6), 0.2, 5.0, None, true), Some(1));
        assert_eq!(resolve_zone(4, touch(-0.6, 0.6), 0.2, 5.0, None, true), Some(2));
        assert_eq!(resolve_zone(4, touch(-0.6, -0.6), 0.2, 5.0, None, true), Some(3));

        // Wrap-around across the 0/360 deg divider between NW (zone 3, center 315) and NE (zone 0, center 45).
        let just_past_north = {
            let rad = 3.0_f32.to_radians();
            touch(rad.sin() * 0.8, -rad.cos() * 0.8)
        };
        let well_past_north = {
            let rad = 8.0_f32.to_radians();
            touch(rad.sin() * 0.8, -rad.cos() * 0.8)
        };
        assert_eq!(resolve_zone(4, just_past_north, 0.2, 6.0, Some(3), true), Some(3));
        assert_eq!(resolve_zone(4, just_past_north, 0.2, 6.0, None, true), Some(0));
        assert_eq!(resolve_zone(4, well_past_north, 0.2, 6.0, Some(3), true), Some(0));

        // 3, 5, and 8 rotated sectors resolve accurately at every sector center.
        for n in [3usize, 5, 8] {
            let zones = dynamic_zones(n, true);
            assert_eq!(zones.len(), n);
            for spec in &zones {
                if let ZoneGeometry::Wedge { center_deg, .. } = spec.geometry {
                    let rad = center_deg.to_radians();
                    let s = touch(rad.sin() * 0.8, -rad.cos() * 0.8);
                    assert_eq!(
                        resolve_zone(n, s, 0.2, 5.0, None, true),
                        Some(spec.zone_index)
                    );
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
        assert_eq!(resolve_zone(2, touch(0.0, 0.8), 0.2, 6.0, Some(5), false), Some(1));

        // Zero deadzone allows selecting right at the origin.
        assert_eq!(resolve_zone(4, touch(0.0, 0.0), 0.0, 6.0, None, false), Some(0));

        // Radial deadzone hysteresis keeps an active zone stable against boundary jitter near 0.35,
        // while moving well inside (< 0.32) exits cleanly back to the deadzone.
        let dz = DEFAULT_CENTER_DEADZONE;
        assert_eq!(resolve_zone(4, touch(0.0, -0.34), dz, 6.0, None, false), None);
        assert_eq!(resolve_zone(4, touch(0.0, -0.34), dz, 6.0, Some(0), false), Some(0));
        assert_eq!(resolve_zone(4, touch(0.0, -0.31), dz, 6.0, Some(0), false), None);
        // Tiny positive deadzone still cancels cleanly at the origin.
        assert_eq!(resolve_zone(4, touch(0.0, 0.0), 0.02, 6.0, Some(0), false), None);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn primary_pad_cap_splits_overflow_for_right_first_and_left_first() {
        // 6 spells with primary cap = 4 -> primary gets 0..4, secondary gets 4..6.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 6, 4, PadSplitOrder::RightFirst, true),
            (0, 4)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 6, 4, PadSplitOrder::RightFirst, true),
            (4, 2)
        );

        // Disabling the secondary pad keeps it inert even when attuned spells exceed cap.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 10, 8, PadSplitOrder::RightFirst, false),
            (0, 8)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 10, 8, PadSplitOrder::RightFirst, false),
            (8, 0)
        );

        // LeftFirst flips primary and secondary pads.
        assert_eq!(
            pad_spell_slice(PadSide::Left, 6, 4, PadSplitOrder::LeftFirst, true),
            (0, 4)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Right, 6, 4, PadSplitOrder::LeftFirst, true),
            (4, 2)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Right, 6, 4, PadSplitOrder::LeftFirst, false),
            (4, 0)
        );

        // Fewer spells than cap -> secondary pad gets 0.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 2, 8, PadSplitOrder::RightFirst, true),
            (0, 2)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 2, 8, PadSplitOrder::RightFirst, true),
            (2, 0)
        );

        // Cap clamps cleanly to 1..=12.
        assert_eq!(
            pad_spell_slice(PadSide::Right, 5, 0, PadSplitOrder::RightFirst, true),
            (0, 1)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 5, 0, PadSplitOrder::RightFirst, true),
            (1, 4)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Right, 14, 99, PadSplitOrder::RightFirst, true),
            (0, 12)
        );
        assert_eq!(
            pad_spell_slice(PadSide::Left, 14, 99, PadSplitOrder::RightFirst, true),
            (12, 2)
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn pad_spell_indices_excludes_reserved_slots_and_repartitions_remaining_spells() {
        // Without exclusion: matches contiguous 0..N slicing.
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                5,
                4,
                PadSplitOrder::RightFirst,
                true,
                false,
                false
            ),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            pad_spell_indices(
                PadSide::Left,
                5,
                4,
                PadSplitOrder::RightFirst,
                true,
                false,
                false
            ),
            vec![4]
        );

        // With Slot 1 locked (excluded): 5 attuned spells partition 4 remaining spells (1..5)
        // cleanly on the primary pad with zero overflow.
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                5,
                4,
                PadSplitOrder::RightFirst,
                true,
                true,
                false
            ),
            vec![1, 2, 3, 4]
        );
        assert!(
            pad_spell_indices(
                PadSide::Left,
                5,
                4,
                PadSplitOrder::RightFirst,
                true,
                true,
                false
            )
            .is_empty()
        );

        // With Slot 2 reserved for R2 only: Slot 1 stays on the wheel and Slot 2 is skipped.
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                5,
                4,
                PadSplitOrder::RightFirst,
                true,
                false,
                true
            ),
            vec![0, 2, 3, 4]
        );
        assert!(
            pad_spell_indices(
                PadSide::Left,
                5,
                4,
                PadSplitOrder::RightFirst,
                true,
                false,
                true
            )
            .is_empty()
        );
        // Only 1 attuned spell with Slot 2 reserved still keeps Slot 1 on the pad.
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                1,
                4,
                PadSplitOrder::RightFirst,
                true,
                false,
                true
            ),
            vec![0]
        );

        // Both Slot 1 and Slot 2 reserved: 6 spells -> 4 corner slots [2, 3, 4, 5] on primary pad;
        // 10 spells -> Right [2, 3, 4, 5], Left [6, 7, 8, 9].
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                6,
                4,
                PadSplitOrder::RightFirst,
                true,
                true,
                true
            ),
            vec![2, 3, 4, 5]
        );
        assert!(
            pad_spell_indices(
                PadSide::Left,
                6,
                4,
                PadSplitOrder::RightFirst,
                true,
                true,
                true
            )
            .is_empty()
        );
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                10,
                4,
                PadSplitOrder::RightFirst,
                true,
                true,
                true
            ),
            vec![2, 3, 4, 5]
        );
        assert_eq!(
            pad_spell_indices(
                PadSide::Left,
                10,
                4,
                PadSplitOrder::RightFirst,
                true,
                true,
                true
            ),
            vec![6, 7, 8, 9]
        );

        // LeftFirst assigns remaining spells to Left first, then overflows to Right.
        assert_eq!(
            pad_spell_indices(
                PadSide::Left,
                6,
                4,
                PadSplitOrder::LeftFirst,
                true,
                true,
                false
            ),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                6,
                4,
                PadSplitOrder::LeftFirst,
                true,
                true,
                false
            ),
            vec![5]
        );

        // Edge counts: 0..=2 attuned spells with both Slot 1 & Slot 2 reserved leave pads empty.
        for total in [0usize, 1, 2] {
            assert!(
                pad_spell_indices(
                    PadSide::Right,
                    total,
                    8,
                    PadSplitOrder::RightFirst,
                    true,
                    true,
                    true
                )
                .is_empty()
            );
            assert!(
                pad_spell_indices(
                    PadSide::Left,
                    total,
                    8,
                    PadSplitOrder::RightFirst,
                    true,
                    true,
                    true
                )
                .is_empty()
            );
        }

        // Sweep all 4 exclusion flags across 0..=10 spells to guarantee disjoint union & order.
        for total in 0..=10 {
            for exclude_s1 in [false, true] {
                for exclude_s2 in [false, true] {
                    let expected: Vec<usize> = (0..total)
                        .filter(|&i| !(exclude_s1 && i == 0) && !(exclude_s2 && i == 1))
                        .collect();
                    let mut combined = pad_spell_indices(
                        PadSide::Right,
                        total,
                        4,
                        PadSplitOrder::RightFirst,
                        true,
                        exclude_s1,
                        exclude_s2,
                    );
                    combined.extend(pad_spell_indices(
                        PadSide::Left,
                        total,
                        4,
                        PadSplitOrder::RightFirst,
                        true,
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

    // Bugs caught: 0, False positives: 0
    #[test]
    fn rounded_square_ray_intersection_matches_edges_corners_and_limits() {
        // Cardinal axes always hit flat edges at distance 1.0 regardless of corner ratio.
        for deg in [0.0_f32, 90.0, 180.0, 270.0] {
            let d = ray_rounded_square_distance(deg, DEFAULT_TRACKPAD_CORNER_RATIO);
            assert!((d - 1.0).abs() < 1e-5, "cardinal {deg} deg got {d}");
        }

        // Sharp square (ratio = 0.0) reaches sqrt(2) on diagonals; circle (ratio = 0.5) stays 1.0.
        let diag_sharp = ray_rounded_square_distance(45.0, 0.0);
        assert!((diag_sharp - std::f32::consts::SQRT_2).abs() < 1e-5);
        let diag_circle = ray_rounded_square_distance(45.0, 0.5);
        assert!((diag_circle - 1.0).abs() < 1e-5);

        // Rounded square corner at 45 deg: distance = (1 - c) * sqrt(2) + c where c = 2 * ratio.
        let c = DEFAULT_TRACKPAD_CORNER_RATIO * 2.0;
        let expected_diag = (1.0 - c) * std::f32::consts::SQRT_2 + c;
        for deg in [45.0_f32, 135.0, 225.0, 315.0] {
            let d = ray_rounded_square_distance(deg, DEFAULT_TRACKPAD_CORNER_RATIO);
            assert!((d - expected_diag).abs() < 1e-5, "diag {deg} deg got {d}");
        }

        // C1 continuity across the corner tangent angle atan2(1, 1 - c).
        let tangent_deg = (1.0_f32).atan2(1.0 - c).to_degrees();
        let d_before = ray_rounded_square_distance(tangent_deg - 0.01, DEFAULT_TRACKPAD_CORNER_RATIO);
        let d_after = ray_rounded_square_distance(tangent_deg + 0.01, DEFAULT_TRACKPAD_CORNER_RATIO);
        assert!((d_before - d_after).abs() < 1e-3);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn clamp_to_rounded_square_is_identity_on_interior_and_projects_corners() {
        let r = DEFAULT_TRACKPAD_CORNER_RATIO;
        // Flat edges & interior map 1:1 with zero distortion.
        for [x, y] in [[0.0, 0.0], [1.0, 0.0], [-1.0, 0.5], [0.5, -1.0], [0.6, 0.6]] {
            let clamped = clamp_to_rounded_square(x, y, r);
            assert!((clamped[0] - x).abs() < 1e-5 && (clamped[1] - y).abs() < 1e-5);
        }

        // Raw corner (1.0, 1.0) projects directly onto the 45-degree rounded corner arc.
        let corner = clamp_to_rounded_square(1.0, 1.0, r);
        let boundary = rounded_square_boundary_point(135.0, r);
        assert!((corner[0] - boundary[0]).abs() < 1e-4);
        assert!((corner[1] - boundary[1]).abs() < 1e-4);

        // Off-diagonal corner overflow preserves exact ray angle so cursor & resolve_zone agree.
        let raw = [1.0_f32, -0.95_f32];
        let clamped = clamp_to_rounded_square(raw[0], raw[1], r);
        let raw_angle = raw[0].atan2(-raw[1]).to_degrees();
        let clamped_angle = clamped[0].atan2(-clamped[1]).to_degrees();
        assert!((raw_angle - clamped_angle).abs() < 1e-4);
        for n in [5, 7, 9, 11] {
            for rotate in [false, true] {
                assert_eq!(
                    resolve_zone(n, touch(raw[0], raw[1]), 0.24, 0.0, None, rotate),
                    resolve_zone(n, touch(clamped[0], clamped[1]), 0.24, 0.0, None, rotate)
                );
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn zone_anchors_stay_strictly_inside_their_own_hit_tested_zone() {
        let ratio = DEFAULT_TRACKPAD_CORNER_RATIO;
        for rotate in [false, true] {
            for deadzone in [0.24_f32, DEFAULT_CENTER_DEADZONE, 0.50, 0.65] {
                for n in 1..=12 {
                    let zones = dynamic_zones(n, rotate);
                    for spec in &zones {
                        let anchor = zone_anchor_normalized(spec.geometry, deadzone, ratio);
                        let resolved =
                            resolve_zone(n, touch(anchor[0], anchor[1]), deadzone, 0.0, None, rotate);
                        assert_eq!(
                            resolved,
                            Some(spec.zone_index),
                            "rotate={rotate} deadzone={deadzone} n={n} zone={} anchor={anchor:?} resolved to {resolved:?}",
                            spec.zone_index
                        );
                        // Anchor must also lie strictly inside the rounded square boundary.
                        let clamped = clamp_to_rounded_square(anchor[0], anchor[1], ratio);
                        assert!((clamped[0] - anchor[0]).abs() < 1e-4);
                        assert!((clamped[1] - anchor[1]).abs() < 1e-4);
                    }
                }
            }
            // Extreme deadzone on n = 2 still keeps both anchors outside the deadzone.
            for spec in dynamic_zones(2, rotate) {
                let anchor = zone_anchor_normalized(spec.geometry, 0.70, ratio);
                assert_eq!(
                    resolve_zone(2, touch(anchor[0], anchor[1]), 0.70, 0.0, None, rotate),
                    Some(spec.zone_index)
                );
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn shared_overlay_prefers_primary_on_simultaneous_hold_and_handles_fade_ties() {
        let active = |touched: bool, fade_alpha: f32| PadOverlayActivity {
            has_spells: true,
            touched,
            casting: false,
            fade_alpha,
        };
        let empty = PadOverlayActivity::default();

        // Both held simultaneously under RightFirst -> Right takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::RightFirst,
                active(true, 0.9),
                active(true, 0.9),
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Same under LeftFirst -> Left takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::LeftFirst,
                active(true, 0.9),
                active(true, 0.9),
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Releasing primary while still holding secondary switches cleanly to secondary.
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::RightFirst,
                active(false, 0.85),
                active(true, 0.92),
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Fade-out picks more recently touched pad (higher fade_alpha), ties go to primary.
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::RightFirst,
                active(false, 0.40),
                active(false, 0.75),
                0.92
            ),
            Some((PadSide::Left, 0.75))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::RightFirst,
                active(false, 0.60),
                active(false, 0.60),
                0.92
            ),
            Some((PadSide::Right, 0.60))
        );

        // Pad without assigned spells is never selected even if touched.
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::RightFirst,
                active(false, 0.0),
                PadOverlayActivity {
                    has_spells: false,
                    touched: true,
                    casting: false,
                    fade_alpha: 0.92
                },
                0.92
            ),
            None
        );
        assert_eq!(
            select_shared_overlay_pad(PadSplitOrder::RightFirst, empty, empty, 0.92),
            None
        );

        // Active casting pulse keeps pad visible even right after touch lift.
        assert_eq!(
            select_shared_overlay_pad(
                PadSplitOrder::RightFirst,
                PadOverlayActivity {
                    has_spells: true,
                    touched: false,
                    casting: true,
                    fade_alpha: 0.0
                },
                active(true, 0.92),
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn ease_out_fade_alpha_decays_monotonically_and_smoothly_to_zero() {
        let base = 0.92;
        let a0 = ease_out_fade_alpha(0.0, 260.0, base);
        let a_mid = ease_out_fade_alpha(130.0, 260.0, base);
        let a_end = ease_out_fade_alpha(260.0, 260.0, base);
        let a_past = ease_out_fade_alpha(500.0, 260.0, base);

        assert!((a0 - base).abs() < 1e-6);
        // Quadratic ease-out at t=0.5 is 0.25 * base (faster initial decay, soft tail).
        assert!((a_mid - 0.25 * base).abs() < 1e-5);
        assert_eq!(a_end, 0.0);
        assert_eq!(a_past, 0.0);
        assert_eq!(ease_out_fade_alpha(10.0, 0.0, base), 0.0);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_layout_never_overlaps_across_sizes_rotations_and_zone_counts() {
        for &scale in &[1.0_f32, 2.0] {
            for &wheel_r in &[70.0_f32, 95.0, 110.0, 130.0, 155.0, 220.0] {
                let half = wheel_r * scale;
                for &dz in &[0.0_f32, 0.25, 0.40, 0.65] {
                    let inner_r = half * dz;
                    for &corner_ratio in &[0.0_f32, DEFAULT_TRACKPAD_CORNER_RATIO, 0.50] {
                        for rotate in [false, true] {
                            for n in 1..=MAX_PRIMARY_PAD_SPELLS {
                                let zones = dynamic_zones(n, rotate);
                                let layout = compute_icon_layout(
                                    &zones,
                                    half,
                                    if n >= 2 { inner_r } else { 0.0 },
                                    corner_ratio,
                                    scale,
                                );
                                assert_eq!(layout.offsets.len(), n);
                                assert!(layout.base_side > 0.0);
                                assert!(layout.max_boosted_side >= layout.base_side - 1e-4);

                                for i in 0..n {
                                    for j in (i + 1)..n {
                                        let dx = (layout.offsets[i][0] - layout.offsets[j][0]).abs();
                                        let dy = (layout.offsets[i][1] - layout.offsets[j][1]).abs();
                                        let cheb = dx.max(dy);
                                        assert!(
                                            cheb > layout.max_boosted_side,
                                            "overlap for n={n} rot={rotate} r={wheel_r} dz={dz} cr={corner_ratio} scale={scale}: cheb={cheb} <= boosted={}",
                                            layout.max_boosted_side
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn compact_four_zone_icon_layout_is_large_and_clears_center_deadzone() {
        let scale = 1.0_f32;
        let half = 110.0_f32;
        let inner_r = half * 0.40;
        for rotate in [false, true] {
            let zones = dynamic_zones(4, rotate);
            let layout = compute_icon_layout(
                &zones,
                half,
                inner_r,
                DEFAULT_TRACKPAD_CORNER_RATIO,
                scale,
            );
            assert!(
                layout.base_side >= 68.0,
                "compact 4-zone icons should stay large & legible (got {}, rotate={rotate})",
                layout.base_side
            );
            for offset in &layout.offsets {
                let clear = min_dist_origin_to_square(offset[0], offset[1], layout.base_side * 0.5);
                assert!(
                    clear > inner_r,
                    "icon must stay clear of transparent center deadzone (clear={clear} <= inner_r={inner_r}, rotate={rotate})"
                );
            }
        }
    }
}
