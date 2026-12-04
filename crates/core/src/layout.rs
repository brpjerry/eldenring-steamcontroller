//! Dynamic touchpad zone partitioning, primary-pad spell cap, and coordinate-to-zone resolution.

use serde::{Deserialize, Serialize};

use crate::state::PadSample;

/// Maximum configurable spells assigned to the primary touchpad before overflowing.
pub const MAX_PRIMARY_PAD_SPELLS: usize = 12;

/// Default maximum spells assigned to the primary touchpad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_SPELLS: usize = 4;

/// Maximum configurable consumables (Quick Items) assigned to the primary touchpad before overflowing.
pub const MAX_PRIMARY_PAD_CONSUMABLES: usize = 10;

/// Default maximum consumables assigned to the primary touchpad before overflowing.
pub const DEFAULT_PRIMARY_PAD_MAX_CONSUMABLES: usize = 4;

/// Maximum number of recent-acquisition weapons pulled into the Hardswaps pool.
pub const MAX_HARDSWAP_WEAPONS: usize = 10;

/// Default number of recent-acquisition weapons pulled into the Hardswaps pool.
pub const DEFAULT_HARDSWAP_MAX_WEAPONS: usize = 4;

/// Default Steam Controller 2 ("Triton") rounded-square trackpad corner radius as a fraction
/// of full pad side length (`0.0` = sharp square, `0.5` = circle).
pub const DEFAULT_TRACKPAD_CORNER_RATIO: f32 = 0.18;

/// Default normalized center deadzone radius (`0.0..=0.75`, settings slider `0.0..=0.65`) so resting
/// a thumb in the center of the trackpad feels comfortable without accidentally selecting or
/// casting a spell, while framing Elden Ring's stock bottom-left top spell slot.
pub const DEFAULT_CENTER_DEADZONE: f32 = 0.40;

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
    /// Primary recent-acquisition weapon Hardswaps wheel (all pooled weapons up to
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

    pub fn primary_for(category: PadCategory) -> Self {
        match category {
            PadCategory::Spells => PadAssignment::Spells,
            PadCategory::Consumables => PadAssignment::Consumables,
            PadCategory::Hardswaps => PadAssignment::Hardswaps,
        }
    }

    pub fn overflow_for(category: PadCategory) -> Self {
        match category {
            PadCategory::Spells => PadAssignment::SpellOverflow,
            PadCategory::Consumables => PadAssignment::ConsumableOverflow,
            PadCategory::Hardswaps => PadAssignment::HardswapOverflow,
        }
    }
}

/// Returns the preferred pad for `category` (Primary beats Overflow; ties favor Right),
/// or `None` if neither pad is assigned to `category`.
pub fn preferred_pad_for_category(
    left_assignment: PadAssignment,
    right_assignment: PadAssignment,
    category: PadCategory,
) -> Option<PadSide> {
    let r_cat = right_assignment.category() == Some(category);
    let l_cat = left_assignment.category() == Some(category);
    match (r_cat, l_cat) {
        (true, true) => {
            if left_assignment.is_primary() && !right_assignment.is_primary() {
                Some(PadSide::Left)
            } else {
                Some(PadSide::Right)
            }
        }
        (true, false) => Some(PadSide::Right),
        (false, true) => Some(PadSide::Left),
        (false, false) => None,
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

/// Returns `(start, len)` within `0..available_count` assigned to `pad` for `category` under
/// independent `(left_assignment, right_assignment)` pad roles.
///
/// Rules:
/// - If `pad` is not assigned to `category` (or is `Disabled`), returns `(0, 0)`.
/// - Primary + Overflow of the same category: primary receives `0..min(available, cap)` and
///   overflow receives `min(available, cap)..available`.
/// - Primary WITHOUT a matching Overflow pad: primary receives **all** `0..available` slots
///   (never silently drops extra slots).
/// - Overflow WITHOUT a matching Primary pad: receives `min(available, cap)..available`.
/// - Duplicate identical roles on both pads mirror the same slice.
pub fn pad_category_slot_slice(
    pad: PadSide,
    left_assignment: PadAssignment,
    right_assignment: PadAssignment,
    category: PadCategory,
    available_count: usize,
    primary_max: usize,
    max_cap: usize,
) -> (usize, usize) {
    let (mine, other) = match pad {
        PadSide::Left => (left_assignment, right_assignment),
        PadSide::Right => (right_assignment, left_assignment),
    };
    if mine.category() != Some(category) {
        return (0, 0);
    }
    let cap = primary_max.clamp(1, max_cap.max(1));
    if mine.is_primary() {
        if other == PadAssignment::overflow_for(category) {
            (0, available_count.min(cap))
        } else {
            (0, available_count)
        }
    } else {
        let start = available_count.min(cap);
        (start, available_count.saturating_sub(start))
    }
}

/// Returns the ordered compacted attuned spell indices (`0..attuned_spell_count`) assigned to
/// `pad` after optionally reserving Slot 1 (`index 0`, default shoulder button) and/or Slot 2
/// (`index 1`, catalyst heavy attack `R2`).
pub fn pad_spell_indices(
    pad: PadSide,
    left_assignment: PadAssignment,
    right_assignment: PadAssignment,
    attuned_spell_count: usize,
    primary_pad_max_spells: usize,
    exclude_slot1: bool,
    exclude_slot2: bool,
) -> Vec<usize> {
    let wheel_spells: Vec<usize> = (0..attuned_spell_count)
        .filter(|&idx| !(exclude_slot1 && idx == 0) && !(exclude_slot2 && idx == 1))
        .collect();
    let (slice_start, slice_len) = pad_category_slot_slice(
        pad,
        left_assignment,
        right_assignment,
        PadCategory::Spells,
        wheel_spells.len(),
        primary_pad_max_spells,
        MAX_PRIMARY_PAD_SPELLS,
    );
    wheel_spells[slice_start..slice_start + slice_len].to_vec()
}

/// Returns the ordered compacted Quick Item indices (`0..quick_item_count`) assigned to `pad`
/// after optionally reserving Quick Slot 1 (`index 0`, default `UseItem` button).
pub fn pad_consumable_indices(
    pad: PadSide,
    left_assignment: PadAssignment,
    right_assignment: PadAssignment,
    quick_item_count: usize,
    primary_pad_max_consumables: usize,
    exclude_slot1: bool,
) -> Vec<usize> {
    let wheel_items: Vec<usize> = (0..quick_item_count)
        .filter(|&idx| !(exclude_slot1 && idx == 0))
        .collect();
    let (slice_start, slice_len) = pad_category_slot_slice(
        pad,
        left_assignment,
        right_assignment,
        PadCategory::Consumables,
        wheel_items.len(),
        primary_pad_max_consumables,
        MAX_PRIMARY_PAD_CONSUMABLES,
    );
    wheel_items[slice_start..slice_start + slice_len].to_vec()
}

/// Returns the ordered compacted recent-acquisition weapon indices (`0..pool_len`) assigned to
/// `pad` for Hardswaps, capping the total pool at `hardswap_max_weapons` (`1..=10`) and
/// splitting at `primary_pad_max_hardswaps` when `HardswapOverflow` is also assigned.
pub fn pad_hardswap_indices(
    pad: PadSide,
    left_assignment: PadAssignment,
    right_assignment: PadAssignment,
    recent_weapon_count: usize,
    hardswap_max_weapons: usize,
    primary_pad_max_hardswaps: usize,
) -> Vec<usize> {
    let pool_len = recent_weapon_count.min(hardswap_max_weapons.clamp(1, MAX_HARDSWAP_WEAPONS));
    let (slice_start, slice_len) = pad_category_slot_slice(
        pad,
        left_assignment,
        right_assignment,
        PadCategory::Hardswaps,
        pool_len,
        primary_pad_max_hardswaps,
        MAX_HARDSWAP_WEAPONS,
    );
    (slice_start..slice_start + slice_len).collect()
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
/// remain crisp and readable on compact overlays, while strictly obeying two geometric invariants
/// even at peak hover/cast pulse scale ([`MAX_ICON_HOVER_BOOST`]):
/// 1. Every icon's peak-boosted bounding square clears the center deadzone (`inner_r`) so Elden
///    Ring's stock spell slot remains unobstructed when centered behind the deadzone.
/// 2. No two spell icons can ever overlap each other.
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
        2 => 0.66,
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
        let peak_hs = side * MAX_ICON_HOVER_BOOST * 0.5;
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
                        outer_r * 0.67
                    };
                    if clamped_inner_r > 0.0 {
                        let target_clear = clamped_inner_r + dz_margin;
                        if min_dist_origin_to_square(ux * r, uy * r, peak_hs) < target_clear {
                            let mut lo = r;
                            let mut hi = target_clear + peak_hs * std::f32::consts::SQRT_2 + 1.0;
                            for _ in 0..16 {
                                let mid = 0.5 * (lo + hi);
                                if min_dist_origin_to_square(ux * mid, uy * mid, peak_hs)
                                    < target_clear
                                {
                                    lo = mid;
                                } else {
                                    hi = mid;
                                }
                            }
                            r = hi;
                        }
                    }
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

/// Input activity for one touchpad when deciding which pad occupies the tap-to-show overlay.
#[derive(Debug, Clone, Copy, Default)]
pub struct PadOverlayActivity {
    pub has_items: bool,
    pub touched: bool,
    pub acting: bool,
    /// Pre-computed fade alpha (`0.0..=base_opacity`) from the pad's most recent touch.
    pub fade_alpha: f32,
    /// Monotonic touch sequence number (higher = touched more recently) used to break
    /// simultaneous-touch ties across distinct pad categories (e.g. Spells vs Consumables).
    pub last_touch_seq: u64,
}

/// Selects at most one `(pad, alpha)` to render in tap-to-show mode when `always_show` is disabled.
///
/// Precedence:
/// 1. Disabled pads and pads with no assigned items are never selected.
/// 2. An actively executing (`casting` / `using`) pad beats a merely touched or fading pad.
/// 3. An actively touched pad beats a fading pad. When both eligible pads are touched:
///    - Same category (`Spells` + `SpellOverflow`, etc.): Primary beats Overflow (ties favor Right).
///    - Distinct categories (`Spells` + `Consumables`): higher `last_touch_seq` wins (ties favor a
///      Primary pad over an Overflow pad, then Right).
/// 4. During post-release fade-out, whichever eligible pad has the higher remaining `fade_alpha`
///    wins (ties favor the higher-precedence pad).
pub fn select_shared_overlay_pad(
    left_assignment: PadAssignment,
    right_assignment: PadAssignment,
    left: PadOverlayActivity,
    right: PadOverlayActivity,
    base_opacity: f32,
) -> Option<(PadSide, f32)> {
    let right_eligible = !right_assignment.is_disabled() && right.has_items;
    let left_eligible = !left_assignment.is_disabled() && left.has_items;

    let left_first = left_assignment.is_primary() && !right_assignment.is_primary();
    let (primary, secondary, p, s, p_elig, s_elig) = if left_first {
        (
            PadSide::Left,
            PadSide::Right,
            left,
            right,
            left_eligible,
            right_eligible,
        )
    } else {
        (
            PadSide::Right,
            PadSide::Left,
            right,
            left,
            right_eligible,
            left_eligible,
        )
    };

    // 2. Actively executing (casting / using item) wins over merely touched or fading pads.
    if p_elig && p.acting {
        return Some((primary, base_opacity));
    }
    if s_elig && s.acting {
        return Some((secondary, base_opacity));
    }

    // 3. Actively touched beats fading.
    let p_touched = p_elig && p.touched;
    let s_touched = s_elig && s.touched;
    match (p_touched, s_touched) {
        (true, true) => {
            if left_assignment.category() != right_assignment.category()
                && s.last_touch_seq > p.last_touch_seq
            {
                return Some((secondary, base_opacity));
            }
            return Some((primary, base_opacity));
        }
        (true, false) => return Some((primary, base_opacity)),
        (false, true) => return Some((secondary, base_opacity)),
        (false, false) => {}
    }

    // 4. Post-release fade-out: highest remaining fade alpha wins (ties go to primary).
    let p_fade = (p_elig && p.fade_alpha > 0.01).then_some(p.fade_alpha);
    let s_fade = (s_elig && s.fade_alpha > 0.01).then_some(s.fade_alpha);
    match (p_fade, s_fade) {
        (Some(pa), Some(sa)) if pa >= sa => Some((primary, pa)),
        (Some(_), Some(sa)) => Some((secondary, sa)),
        (Some(pa), None) => Some((primary, pa)),
        (None, Some(sa)) => Some((secondary, sa)),
        (None, None) => None,
    }
}

/// Clamps a trackpad overlay's screen center so neither the rounded pad border nor any
/// overhanging slot icons (including their flush bottom captions) clip outside the viewport.
///
/// Leaves `center` completely unchanged whenever the wheel and its icons already fit inside
/// `[edge_margin, disp - edge_margin]`, preserving pixel-exact HUD slot alignment where room exists.
pub fn clamp_wheel_center_to_viewport(
    center: [f32; 2],
    half: f32,
    icon_layout: &PadIconLayout,
    disp_w: f32,
    disp_h: f32,
    scale: f32,
) -> [f32; 2] {
    let icon_r = icon_layout.base_side * 0.5;
    let mut ext_left = half;
    let mut ext_right = half;
    let mut ext_top = half;
    let mut ext_bottom = half;
    for &[ox, oy] in &icon_layout.offsets {
        ext_left = ext_left.max(-ox + icon_r);
        ext_right = ext_right.max(ox + icon_r);
        ext_top = ext_top.max(-oy + icon_r);
        ext_bottom = ext_bottom.max(oy + icon_r);
    }

    let edge_pad = 4.0 * scale.max(0.5);
    let min_x = ext_left + edge_pad;
    let max_x = disp_w - ext_right - edge_pad;
    let min_y = ext_top + edge_pad;
    let max_y = disp_h - ext_bottom - edge_pad;

    let clamped_x = if min_x <= max_x {
        center[0].clamp(min_x, max_x)
    } else if disp_w > 0.0 {
        disp_w * 0.5
    } else {
        center[0]
    };
    let clamped_y = if min_y <= max_y {
        center[1].clamp(min_y, max_y)
    } else if disp_h > 0.0 {
        disp_h * 0.5
    } else {
        center[1]
    };
    [clamped_x, clamped_y]
}

/// Computed screen placement for an overlay's vignette banner (below the wheel by default,
/// automatically flipped above `content_min_y` near the bottom viewport edge so South icons
/// remain unobstructed).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BannerPlacement {
    pub center_x: f32,
    pub center_y: f32,
    pub placed_above: bool,
}

/// Places a vignette banner horizontally clamped inside the viewport and vertically below
/// `content_max_y` unless clamping against the bottom screen edge would overlap `content_max_y`,
/// in which case it flips cleanly above `content_min_y`.
///
/// `flip_check_h` should be the banner's full titled height so whether the banner sits above
/// or below the wheel never jumps when a hovered title appears or disappears.
#[allow(clippy::too_many_arguments)]
pub fn compute_banner_placement(
    wheel_center_x: f32,
    content_min_y: f32,
    content_max_y: f32,
    banner_w: f32,
    banner_h: f32,
    flip_check_h: f32,
    disp_w: f32,
    disp_h: f32,
    scale: f32,
) -> BannerPlacement {
    let margin_x = banner_w * 0.5 + 12.0 * scale;
    let center_x = if disp_w > margin_x * 2.0 {
        wheel_center_x.clamp(margin_x, disp_w - margin_x)
    } else {
        wheel_center_x
    };

    let gap = 10.0 * scale;
    let edge_pad = 6.0 * scale;
    let below_y = content_max_y + gap + banner_h * 0.5;
    let max_y = disp_h - banner_h * 0.5 - edge_pad;
    let min_y = banner_h * 0.5 + edge_pad;
    let check_h = flip_check_h.max(banner_h);

    if disp_h <= check_h + edge_pad * 2.0 {
        return BannerPlacement {
            center_x,
            center_y: below_y,
            placed_above: false,
        };
    }

    let check_below_y = (content_max_y + gap + check_h * 0.5).min(disp_h - check_h * 0.5 - edge_pad);
    let check_below_top = check_below_y - check_h * 0.5;
    if check_below_top >= content_max_y + 2.0 * scale {
        BannerPlacement {
            center_x,
            center_y: below_y.min(max_y),
            placed_above: false,
        }
    } else {
        let above_y = (content_min_y - gap - banner_h * 0.5).max(min_y);
        BannerPlacement {
            center_x,
            center_y: above_y,
            placed_above: true,
        }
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

/// A single non-empty equipped Quick Item entry compacted from `ChrAsmEquipEntries.quick_tems[10]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickItemSlotRef {
    pub compact_index: usize,
    pub raw_slot_index: usize,
    pub param_id: u32,
}

/// Compacts raw Quick Item slots (skipping `None` / empty belt slots while preserving
/// equipped items even at `0` quantity so trackpad muscle memory never shifts mid-combat).
pub fn compact_equipped_items(raw_param_ids: &[Option<u32>]) -> Vec<QuickItemSlotRef> {
    let mut out = Vec::new();
    for (raw_idx, &maybe_id) in raw_param_ids.iter().enumerate() {
        if let Some(param_id) = maybe_id
            && param_id > 0
        {
            out.push(QuickItemSlotRef {
                compact_index: out.len(),
                raw_slot_index: raw_idx,
                param_id,
            });
        }
    }
    out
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
    /// Acquisition order ID (`EquipInventoryDataListEntry.sort_id`; higher = more recently acquired).
    pub sort_id: u32,
}

impl WeaponInventoryCandidate {
    /// Extracts the 28-bit weapon parameter ID from `item_id`.
    pub const fn param_id(self) -> u32 {
        self.item_id & 0x0FFF_FFFF
    }
}

/// Selects up to `max_weapons` (clamped to `0..=MAX_HARDSWAP_WEAPONS`) weapons sorted by
/// `sort_id` **descending** (matching Elden Ring's "Order of Acquisition (Descending)" sort),
/// breaking ties deterministically by `inventory_slot` then `gaitem_handle`.
///
/// Only entries whose upper category nibble is `0` (`ItemCategory::Weapon`) and whose param ID
/// is non-zero are retained.
pub fn select_recent_weapons(
    candidates: &[WeaponInventoryCandidate],
    max_weapons: usize,
) -> Vec<WeaponInventoryCandidate> {
    let cap = max_weapons.min(MAX_HARDSWAP_WEAPONS);
    if cap == 0 {
        return Vec::new();
    }
    let mut filtered: Vec<WeaponInventoryCandidate> = candidates
        .iter()
        .copied()
        .filter(|c| (c.item_id >> 28) == 0 && (c.item_id & 0x0FFF_FFFF) != 0)
        .collect();
    filtered.sort_by(|a, b| {
        b.sort_id
            .cmp(&a.sort_id)
            .then_with(|| a.inventory_slot.cmp(&b.inventory_slot))
            .then_with(|| a.gaitem_handle.cmp(&b.gaitem_handle))
    });
    filtered.truncate(cap);
    filtered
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

        // Radial deadzone hysteresis keeps an active zone stable against boundary jitter near 0.40,
        // while moving well inside (< 0.37) exits cleanly back to the deadzone.
        let dz = DEFAULT_CENTER_DEADZONE;
        assert_eq!(resolve_zone(4, touch(0.0, -0.39), dz, 6.0, None, false), None);
        assert_eq!(resolve_zone(4, touch(0.0, -0.39), dz, 6.0, Some(0), false), Some(0));
        assert_eq!(resolve_zone(4, touch(0.0, -0.36), dz, 6.0, Some(0), false), None);
        // Tiny positive deadzone still cancels cleanly at the origin.
        assert_eq!(resolve_zone(4, touch(0.0, 0.0), 0.02, 6.0, Some(0), false), None);
    }

    // Bugs caught: 0, False positives: 1
    #[test]
    fn pad_category_slot_slice_covers_all_role_pairings_and_uncapped_primary() {
        // Primary + Overflow splits at primary_max.
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Right,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                6,
                4,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (0, 4)
        );
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Left,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                6,
                4,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (4, 2)
        );

        // Primary WITHOUT matching Overflow receives ALL available slots (never silently drops extras).
        for other in [
            PadAssignment::Disabled,
            PadAssignment::Consumables,
            PadAssignment::ConsumableOverflow,
            PadAssignment::Spells,
        ] {
            assert_eq!(
                pad_category_slot_slice(
                    PadSide::Right,
                    other,
                    PadAssignment::Spells,
                    PadCategory::Spells,
                    10,
                    4,
                    MAX_PRIMARY_PAD_SPELLS
                ),
                (0, 10),
                "primary Spells without SpellOverflow should stay uncapped when Left={other:?}"
            );
        }
        for other in [
            PadAssignment::Disabled,
            PadAssignment::Spells,
            PadAssignment::SpellOverflow,
            PadAssignment::Consumables,
        ] {
            assert_eq!(
                pad_category_slot_slice(
                    PadSide::Left,
                    PadAssignment::Consumables,
                    other,
                    PadCategory::Consumables,
                    8,
                    4,
                    MAX_PRIMARY_PAD_CONSUMABLES
                ),
                (0, 8),
                "primary Consumables without ConsumableOverflow should stay uncapped when Right={other:?}"
            );
        }

        // Left primary + Right overflow flips cleanly.
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Left,
                PadAssignment::Spells,
                PadAssignment::SpellOverflow,
                PadCategory::Spells,
                6,
                4,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (0, 4)
        );
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Right,
                PadAssignment::Spells,
                PadAssignment::SpellOverflow,
                PadCategory::Spells,
                6,
                4,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (4, 2)
        );

        // Overflow WITHOUT Primary still deterministically slices slots after primary_max.
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Left,
                PadAssignment::SpellOverflow,
                PadAssignment::Disabled,
                PadCategory::Spells,
                6,
                4,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (4, 2)
        );

        // Fewer spells than cap -> overflow pad gets 0.
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Left,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                2,
                8,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (2, 0)
        );

        // Cap clamps cleanly to 1..=max_cap.
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Right,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                5,
                0,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (0, 1)
        );
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Left,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                5,
                0,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (1, 4)
        );
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Right,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                14,
                99,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (0, 12)
        );
        assert_eq!(
            pad_category_slot_slice(
                PadSide::Left,
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells,
                14,
                99,
                MAX_PRIMARY_PAD_SPELLS
            ),
            (12, 2)
        );

        // Exhaustively verify every one of the 49 (left, right) pairings across all 3 categories:
        // - Primary + Overflow of the same category partitions 0..total with zero gap or overlap.
        // - Primary without matching Overflow gets the full 0..total slice.
        // - Identical roles mirror the exact same slice.
        // - Disabled or mismatched-category pads stay empty.
        for left in PadAssignment::ALL {
            for right in PadAssignment::ALL {
                for cat in [
                    PadCategory::Spells,
                    PadCategory::Consumables,
                    PadCategory::Hardswaps,
                ] {
                    let max_cap = match cat {
                        PadCategory::Spells => MAX_PRIMARY_PAD_SPELLS,
                        PadCategory::Consumables => MAX_PRIMARY_PAD_CONSUMABLES,
                        PadCategory::Hardswaps => MAX_HARDSWAP_WEAPONS,
                    };
                    let total = 7;
                    let cap = 4;
                    let (ls, ll) = pad_category_slot_slice(
                        PadSide::Left,
                        left,
                        right,
                        cat,
                        total,
                        cap,
                        max_cap,
                    );
                    let (rs, rl) = pad_category_slot_slice(
                        PadSide::Right,
                        left,
                        right,
                        cat,
                        total,
                        cap,
                        max_cap,
                    );
                    assert!(ls + ll <= total);
                    assert!(rs + rl <= total);

                    let pri = PadAssignment::primary_for(cat);
                    let ovf = PadAssignment::overflow_for(cat);
                    match (left == pri, left == ovf, right == pri, right == ovf) {
                        (true, _, _, true) => {
                            assert_eq!((ls, ll), (0, cap));
                            assert_eq!((rs, rl), (cap, total - cap));
                        }
                        (_, true, true, _) => {
                            assert_eq!((rs, rl), (0, cap));
                            assert_eq!((ls, ll), (cap, total - cap));
                        }
                        (true, _, true, _) => {
                            assert_eq!((ls, ll), (0, total));
                            assert_eq!((rs, rl), (0, total));
                        }
                        (_, true, _, true) => {
                            assert_eq!((ls, ll), (cap, total - cap));
                            assert_eq!((rs, rl), (cap, total - cap));
                        }
                        (true, _, false, false) => {
                            assert_eq!((ls, ll), (0, total));
                            assert_eq!((rs, rl), (0, 0));
                        }
                        (false, false, true, _) => {
                            assert_eq!((ls, ll), (0, 0));
                            assert_eq!((rs, rl), (0, total));
                        }
                        (_, true, false, false) => {
                            assert_eq!((ls, ll), (cap, total - cap));
                            assert_eq!((rs, rl), (0, 0));
                        }
                        (false, false, _, true) => {
                            assert_eq!((ls, ll), (0, 0));
                            assert_eq!((rs, rl), (cap, total - cap));
                        }
                        (false, false, false, false) => {
                            assert_eq!((ls, ll), (0, 0));
                            assert_eq!((rs, rl), (0, 0));
                        }
                    }
                }
            }
        }
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn preferred_pad_for_category_handles_primary_overflow_ties_and_absent_roles() {
        assert_eq!(
            preferred_pad_for_category(
                PadAssignment::SpellOverflow,
                PadAssignment::Spells,
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        assert_eq!(
            preferred_pad_for_category(
                PadAssignment::Spells,
                PadAssignment::SpellOverflow,
                PadCategory::Spells
            ),
            Some(PadSide::Left)
        );
        // Duplicate primary or duplicate overflow breaks ties in favor of Right.
        assert_eq!(
            preferred_pad_for_category(
                PadAssignment::Spells,
                PadAssignment::Spells,
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        assert_eq!(
            preferred_pad_for_category(
                PadAssignment::SpellOverflow,
                PadAssignment::SpellOverflow,
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        // Single-category pad wins regardless of side; absent category returns None.
        assert_eq!(
            preferred_pad_for_category(
                PadAssignment::Consumables,
                PadAssignment::Spells,
                PadCategory::Consumables
            ),
            Some(PadSide::Left)
        );
        assert_eq!(
            preferred_pad_for_category(
                PadAssignment::Disabled,
                PadAssignment::Disabled,
                PadCategory::Spells
            ),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn pad_spell_and_consumable_indices_exclude_reserved_slots_and_repartition() {
        let default_l = PadAssignment::SpellOverflow;
        let default_r = PadAssignment::Spells;

        // Without exclusion: matches contiguous 0..N slicing.
        assert_eq!(
            pad_spell_indices(PadSide::Right, default_l, default_r, 5, 4, false, false),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            pad_spell_indices(PadSide::Left, default_l, default_r, 5, 4, false, false),
            vec![4]
        );

        // With Slot 1 locked (excluded): 5 attuned spells -> 4 remaining spells on primary pad.
        assert_eq!(
            pad_spell_indices(PadSide::Right, default_l, default_r, 5, 4, true, false),
            vec![1, 2, 3, 4]
        );
        assert!(pad_spell_indices(PadSide::Left, default_l, default_r, 5, 4, true, false).is_empty());

        // With Slot 2 reserved for R2 only: Slot 1 stays on wheel and Slot 2 is skipped.
        assert_eq!(
            pad_spell_indices(PadSide::Right, default_l, default_r, 5, 4, false, true),
            vec![0, 2, 3, 4]
        );
        assert!(pad_spell_indices(PadSide::Left, default_l, default_r, 5, 4, false, true).is_empty());
        assert_eq!(
            pad_spell_indices(PadSide::Right, default_l, default_r, 1, 4, false, true),
            vec![0]
        );

        // Both Slot 1 and Slot 2 reserved: 10 spells -> Right [2, 3, 4, 5], Left [6, 7, 8, 9].
        assert_eq!(
            pad_spell_indices(PadSide::Right, default_l, default_r, 10, 4, true, true),
            vec![2, 3, 4, 5]
        );
        assert_eq!(
            pad_spell_indices(PadSide::Left, default_l, default_r, 10, 4, true, true),
            vec![6, 7, 8, 9]
        );

        // Without overflow pad (Left = Consumables, Right = Spells): Right gets ALL non-excluded spells!
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                PadAssignment::Consumables,
                PadAssignment::Spells,
                8,
                4,
                true,
                false
            ),
            vec![1, 2, 3, 4, 5, 6, 7]
        );
        assert!(
            pad_spell_indices(
                PadSide::Left,
                PadAssignment::Consumables,
                PadAssignment::Spells,
                8,
                4,
                true,
                false
            )
            .is_empty()
        );

        // Consumables with Slot 1 locked: Left = Consumables (uncapped), Right = Spells.
        assert_eq!(
            pad_consumable_indices(
                PadSide::Left,
                PadAssignment::Consumables,
                PadAssignment::Spells,
                6,
                4,
                true
            ),
            vec![1, 2, 3, 4, 5]
        );
        // Consumables + ConsumableOverflow splits cleanly at primary_max.
        assert_eq!(
            pad_consumable_indices(
                PadSide::Left,
                PadAssignment::Consumables,
                PadAssignment::ConsumableOverflow,
                7,
                4,
                true
            ),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            pad_consumable_indices(
                PadSide::Right,
                PadAssignment::Consumables,
                PadAssignment::ConsumableOverflow,
                7,
                4,
                true
            ),
            vec![5, 6]
        );

        // Left = Spells, Right = SpellOverflow assigns remaining spells to Left first.
        assert_eq!(
            pad_spell_indices(
                PadSide::Left,
                PadAssignment::Spells,
                PadAssignment::SpellOverflow,
                6,
                4,
                true,
                false
            ),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            pad_spell_indices(
                PadSide::Right,
                PadAssignment::Spells,
                PadAssignment::SpellOverflow,
                6,
                4,
                true,
                false
            ),
            vec![5]
        );

        // Edge counts: 0..=2 attuned spells with both Slot 1 & Slot 2 reserved leave pads empty.
        for total in [0usize, 1, 2] {
            assert!(
                pad_spell_indices(PadSide::Right, default_l, default_r, total, 8, true, true)
                    .is_empty()
            );
            assert!(
                pad_spell_indices(PadSide::Left, default_l, default_r, total, 8, true, true)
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
                        default_l,
                        default_r,
                        total,
                        4,
                        exclude_s1,
                        exclude_s2,
                    );
                    combined.extend(pad_spell_indices(
                        PadSide::Left,
                        default_l,
                        default_r,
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
    fn compact_equipped_items_skips_gaps_and_preserves_belt_order() {
        let raw = [
            Some(1014),
            None,
            Some(1064),
            Some(250),
            Some(0),
            None,
            Some(1700),
            None,
            None,
            Some(130),
        ];
        let compacted = compact_equipped_items(&raw);
        assert_eq!(
            compacted,
            vec![
                QuickItemSlotRef {
                    compact_index: 0,
                    raw_slot_index: 0,
                    param_id: 1014,
                },
                QuickItemSlotRef {
                    compact_index: 1,
                    raw_slot_index: 2,
                    param_id: 1064,
                },
                QuickItemSlotRef {
                    compact_index: 2,
                    raw_slot_index: 3,
                    param_id: 250,
                },
                QuickItemSlotRef {
                    compact_index: 3,
                    raw_slot_index: 6,
                    param_id: 1700,
                },
                QuickItemSlotRef {
                    compact_index: 4,
                    raw_slot_index: 9,
                    param_id: 130,
                },
            ]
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
    fn shared_overlay_prefers_primary_on_simultaneous_hold_and_handles_fade_ties() {
        let active = |touched: bool, fade_alpha: f32| PadOverlayActivity {
            has_items: true,
            touched,
            acting: false,
            fade_alpha,
            last_touch_seq: 0,
        };
        let empty = PadOverlayActivity::default();

        let r_pri_l_ovf = (PadAssignment::SpellOverflow, PadAssignment::Spells);
        let l_pri_r_ovf = (PadAssignment::Spells, PadAssignment::SpellOverflow);

        // Both held simultaneously under Right=Spells, Left=SpellOverflow -> Right takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf.0,
                r_pri_l_ovf.1,
                active(true, 0.9),
                active(true, 0.9),
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Same under Left=Spells, Right=SpellOverflow -> Left takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                l_pri_r_ovf.0,
                l_pri_r_ovf.1,
                active(true, 0.9),
                active(true, 0.9),
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Releasing primary (Right) while still holding secondary (Left) switches cleanly to Left.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf.0,
                r_pri_l_ovf.1,
                active(true, 0.92),
                active(false, 0.85),
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Fade-out picks more recently touched pad (higher fade_alpha), ties go to primary.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf.0,
                r_pri_l_ovf.1,
                active(false, 0.75),
                active(false, 0.40),
                0.92
            ),
            Some((PadSide::Left, 0.75))
        );
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf.0,
                r_pri_l_ovf.1,
                active(false, 0.60),
                active(false, 0.60),
                0.92
            ),
            Some((PadSide::Right, 0.60))
        );

        // Disabled pad (Left) is never selected even if touched with fade_alpha.
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Disabled,
                PadAssignment::Spells,
                active(true, 0.92),
                active(false, 0.0),
                0.92
            ),
            None
        );

        // Ineligible primary partner (Left=Consumables with no items) still lets Right=SpellOverflow show.
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Consumables,
                PadAssignment::SpellOverflow,
                PadOverlayActivity {
                    has_items: false,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 1,
                },
                active(true, 0.92),
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );

        // Pad without assigned items is never selected even if touched.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf.0,
                r_pri_l_ovf.1,
                PadOverlayActivity {
                    has_items: false,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 1,
                },
                active(false, 0.0),
                0.92
            ),
            None
        );
        assert_eq!(
            select_shared_overlay_pad(r_pri_l_ovf.0, r_pri_l_ovf.1, empty, empty, 0.92),
            None
        );

        // Active casting/using pulse beats a merely touched partner pad even across categories.
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Consumables,
                PadAssignment::Spells,
                PadOverlayActivity {
                    has_items: true,
                    touched: false,
                    acting: true,
                    fade_alpha: 0.0,
                    last_touch_seq: 1,
                },
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 5,
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Distinct categories (Left=Consumables, Right=Spells) touched simultaneously:
        // most-recently-touched pad wins; equal sequence favors Right.
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Consumables,
                PadAssignment::Spells,
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 4,
                },
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 2,
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Consumables,
                PadAssignment::Spells,
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 3,
                },
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 3,
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Same-category primary still beats overflow even if overflow was touched more recently.
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::ConsumableOverflow,
                PadAssignment::Consumables,
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 10,
                },
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 1,
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Cross-category with Left as Primary (Consumables) and Right as Overflow (SpellOverflow):
        // higher last_touch_seq still wins, and equal sequence ties favor the Primary (Left) pad.
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Consumables,
                PadAssignment::SpellOverflow,
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 2,
                },
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 9,
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PadAssignment::Consumables,
                PadAssignment::SpellOverflow,
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 4,
                },
                PadOverlayActivity {
                    has_items: true,
                    touched: true,
                    acting: false,
                    fade_alpha: 0.92,
                    last_touch_seq: 4,
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn wheel_center_clamp_preserves_inbounds_anchor_and_prevents_bottom_and_edge_clipping() {
        let scale = 1.0_f32;
        let disp_w = 1920.0_f32;
        let disp_h = 1080.0_f32;
        let half = 110.0_f32;
        let inner_r = half * DEFAULT_CENTER_DEADZONE;

        // Default Top Spell slot (0.097, 0.791) fits comfortably with 0 px shift.
        let spell_anchor = [0.097 * disp_w, 0.791 * disp_h];
        for n in [2, 4, 6, 8] {
            let zones = dynamic_zones(n, false);
            let layout = compute_icon_layout(
                &zones,
                half,
                inner_r,
                DEFAULT_TRACKPAD_CORNER_RATIO,
                scale,
            );
            let clamped =
                clamp_wheel_center_to_viewport(spell_anchor, half, &layout, disp_w, disp_h, scale);
            assert!(
                (clamped[0] - spell_anchor[0]).abs() < 1e-4
                    && (clamped[1] - spell_anchor[1]).abs() < 1e-4,
                "in-bounds spell wheel (n={n}) should not shift: got {clamped:?} vs {spell_anchor:?}"
            );
        }

        // Default Bottom Quick Item slot (0.097, 0.893) with 2, 4, or 6 items keeps the entire
        // South icon (and its flush bottom quantity pill) cleanly inside the 1080p viewport.
        let item_anchor = [0.097 * disp_w, 0.893 * disp_h];
        for n in [2, 4, 6] {
            let zones = dynamic_zones(n, false);
            let layout = compute_icon_layout(
                &zones,
                half,
                inner_r,
                DEFAULT_TRACKPAD_CORNER_RATIO,
                scale,
            );
            let clamped =
                clamp_wheel_center_to_viewport(item_anchor, half, &layout, disp_w, disp_h, scale);
            let icon_r = layout.base_side * 0.5;
            assert!(
                clamped[1] + half <= disp_h - 4.0 + 1e-3,
                "pad bottom must fit inside viewport for n={n}"
            );
            for &[ox, oy] in &layout.offsets {
                assert!(
                    clamped[1] + oy + icon_r <= disp_h - 4.0 + 1e-3,
                    "South icon must not clip below viewport for n={n}: bottom={}",
                    clamped[1] + oy + icon_r
                );
                assert!(
                    clamped[0] + ox - icon_r >= 4.0 - 1e-3,
                    "West icon must not clip left of viewport for n={n}"
                );
            }
        }

        // Default Right Armament slot (0.146, 0.841) stays unshifted at default size, while the
        // Left Armament slot (0.047, 0.841) is clamped right just enough to keep the left edge
        // inside the viewport without shifting Y.
        let layout4 = compute_icon_layout(
            &dynamic_zones(4, false),
            half,
            inner_r,
            DEFAULT_TRACKPAD_CORNER_RATIO,
            scale,
        );
        let right_wep_anchor = [0.146 * disp_w, 0.841 * disp_h];
        let clamped_rh =
            clamp_wheel_center_to_viewport(right_wep_anchor, half, &layout4, disp_w, disp_h, scale);
        assert!(
            (clamped_rh[0] - right_wep_anchor[0]).abs() < 1e-4
                && (clamped_rh[1] - right_wep_anchor[1]).abs() < 1e-4,
            "Right Armament default anchor should not shift: got {clamped_rh:?} vs {right_wep_anchor:?}"
        );
        let left_wep_anchor = [0.047 * disp_w, 0.841 * disp_h];
        let clamped_lh =
            clamp_wheel_center_to_viewport(left_wep_anchor, half, &layout4, disp_w, disp_h, scale);
        assert!(
            clamped_lh[0] > left_wep_anchor[0] && clamped_lh[0] - half >= 4.0 - 1e-3,
            "Left Armament default anchor should clamp right to stay on-screen: got {clamped_lh:?}"
        );
        assert!(
            (clamped_lh[1] - left_wep_anchor[1]).abs() < 1e-4,
            "Left Armament default Y should stay unshifted: got {clamped_lh:?}"
        );

        // Degenerate tiny viewport centers gracefully without panicking or inverting clamp bounds.
        let tiny = clamp_wheel_center_to_viewport(item_anchor, half, &layout4, 120.0, 120.0, scale);
        assert!((tiny[0] - 60.0).abs() < 1e-4 && (tiny[1] - 60.0).abs() < 1e-4);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn banner_placement_stays_below_midscreen_and_flips_above_near_bottom_edge() {
        // At 4K (3840x2160, scale=2.0), Top Spell slot at y=0.791 (~1709) with wheel radius 220
        // leaves plenty of room below content_max_y (~1940) for a 96px banner.
        let spell = compute_banner_placement(
            373.0,  // wheel_center_x (0.097 * 3840)
            1480.0, // content_min_y
            1940.0, // content_max_y
            520.0,  // banner_w
            96.0,   // banner_h
            96.0,   // flip_check_h
            3840.0,
            2160.0,
            2.0,
        );
        assert!(!spell.placed_above);
        assert!(
            spell.center_y - 48.0 >= 1940.0 + 4.0,
            "below banner must clear content_max_y"
        );
        assert!(
            spell.center_y + 48.0 <= 2160.0 - 12.0,
            "below banner must stay inside bottom viewport margin"
        );

        // Horizontal clamping keeps a wide banner inside the left screen edge when wheel_center_x
        // is closer to x=0 than half the banner width + horizontal margin (260 + 24 = 284).
        let left_clamped = compute_banner_placement(
            120.0, // below margin_x = 284.0
            1480.0, 1940.0, 520.0, 96.0, 96.0, 3840.0, 2160.0, 2.0,
        );
        assert!(
            (left_clamped.center_x - 284.0).abs() < 1e-3,
            "wide banner near left edge should clamp to margin_x=284, got {}",
            left_clamped.center_x
        );

        // Near bottom viewport edge (Bottom Quick Item slot), clamping below would collide with
        // the South icon, so banner flips cleanly above content_min_y.
        let consumable = compute_banner_placement(
            373.0, 1640.0, 2140.0, 520.0, 96.0, 96.0, 3840.0, 2160.0, 2.0,
        );
        assert!(consumable.placed_above);
        assert!(
            consumable.center_y + 48.0 <= 1640.0 - 20.0 + 1e-3,
            "flipped above banner must clear content_min_y"
        );
        assert!(consumable.center_y - 48.0 >= 12.0 - 1e-3);

        // Flip decision is driven by `flip_check_h` (titled height), so toggling between titled
        // (banner_h=56) and untitled (banner_h=28) in the threshold band never jumps sides.
        let titled = compute_banner_placement(
            400.0, 750.0, 1020.0, 260.0, 56.0, 56.0, 1920.0, 1080.0, 1.0,
        );
        let untitled = compute_banner_placement(
            400.0, 750.0, 1020.0, 260.0, 28.0, 56.0, 1920.0, 1080.0, 1.0,
        );
        assert!(titled.placed_above);
        assert_eq!(
            titled.placed_above, untitled.placed_above,
            "banner side must stay invariant when title line appears/disappears"
        );

        // Flipped banner near top edge clamps cleanly at `min_y = banner_h/2 + edge_pad`.
        let top_clamped = compute_banner_placement(
            400.0, 15.0, 1030.0, 260.0, 56.0, 56.0, 1920.0, 1080.0, 1.0,
        );
        assert!(top_clamped.placed_above);
        assert!(
            (top_clamped.center_y - (28.0 + 6.0)).abs() < 1e-3,
            "top-clamped flipped banner should rest at min_y=34, got {}",
            top_clamped.center_y
        );

        // Tiny viewport early return stays finite and unflipped.
        let tiny_vp = compute_banner_placement(
            200.0, 10.0, 40.0, 200.0, 56.0, 56.0, 320.0, 60.0, 1.0,
        );
        assert!(!tiny_vp.placed_above);
        assert!(tiny_vp.center_y.is_finite());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn select_recent_weapons_sorts_descending_filters_non_weapons_and_caps_at_10() {
        let mk = |slot: u32, handle: u32, item_id: u32, sort_id: u32| WeaponInventoryCandidate {
            inventory_slot: slot,
            gaitem_handle: handle,
            item_id,
            sort_id,
        };
        let mut pool = vec![
            mk(500, 0x8000_0001, 3_000_025, 100), // Claymore +25 (older)
            mk(501, 0x8000_0002, 3_000_025, 250), // Duplicate Claymore +25 (newer, distinct handle)
            mk(502, 0x8000_0003, 0x1000_0000 | 10_000, 999),    // Protector (filtered out!)
            mk(503, 0x8000_0004, 0x4000_0000 | 1_014, 998),     // Goods (filtered out!)
            mk(504, 0x8000_0005, 0x0000_0000, 997),             // Zero weapon param_id (filtered out!)
            mk(510, 0x8000_0010, 3_050_000, 200),               // Tie sort_id=200, slot 510
            mk(505, 0x8000_0011, 3_060_000, 200),               // Tie sort_id=200, slot 505 (wins tie)
        ];
        // Add 9 more valid weapons so total valid weapons > 10.
        for i in 0..9u32 {
            pool.push(mk(600 + i, 0x8000_0100 + i, 1_000_000 + i * 100, 300 + i));
        }

        assert!(select_recent_weapons(&pool, 0).is_empty());

        // Capped at 10 even if caller asks for 20.
        let top10 = select_recent_weapons(&pool, 20);
        assert_eq!(top10.len(), MAX_HARDSWAP_WEAPONS);
        // Most recent (sort_id 308 down to 300 = 9 items), then sort_id 250 (duplicate Claymore).
        assert_eq!(top10[0].sort_id, 308);
        assert_eq!(top10[8].sort_id, 300);
        assert_eq!(top10[9].gaitem_handle, 0x8000_0002);
        assert_eq!(top10[9].sort_id, 250);

        // Smaller cap returns exact prefix; verify tiebreak ordering on a smaller pool.
        let tie_pool = vec![
            mk(510, 0x8000_0010, 3_050_000, 200),
            mk(505, 0x8000_0011, 3_060_000, 200),
            mk(500, 0x8000_0001, 3_000_025, 100),
            mk(501, 0x8000_0002, 3_000_025, 250),
        ];
        let top4 = select_recent_weapons(&tie_pool, 4);
        let handles: Vec<u32> = top4.iter().map(|c| c.gaitem_handle).collect();
        assert_eq!(
            handles,
            vec![0x8000_0002, 0x8000_0011, 0x8000_0010, 0x8000_0001]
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
    fn icon_layout_never_overlaps_and_clears_deadzone_across_all_configs() {
        for &scale in &[1.0_f32, 2.0] {
            for &wheel_r in &[70.0_f32, 95.0, 110.0, 130.0, 155.0, 220.0] {
                let half = wheel_r * scale;
                for &dz in &[0.0_f32, 0.25, 0.40, 0.65] {
                    let inner_r = half * dz;
                    for &corner_ratio in &[0.0_f32, DEFAULT_TRACKPAD_CORNER_RATIO, 0.50] {
                        for rotate in [false, true] {
                            for n in 1..=MAX_PRIMARY_PAD_SPELLS {
                                let zones = dynamic_zones(n, rotate);
                                let effective_inner_r = if n >= 2 { inner_r } else { 0.0 };
                                let layout = compute_icon_layout(
                                    &zones,
                                    half,
                                    effective_inner_r,
                                    corner_ratio,
                                    scale,
                                );
                                assert_eq!(layout.offsets.len(), n);
                                assert!(layout.base_side > 0.0);
                                assert!(layout.max_boosted_side >= layout.base_side - 1e-4);

                                let peak_half = layout.max_boosted_side * 0.5;
                                for (i, offset) in layout.offsets.iter().enumerate() {
                                    if effective_inner_r > 0.0 {
                                        let clear =
                                            min_dist_origin_to_square(offset[0], offset[1], peak_half);
                                        assert!(
                                            clear > effective_inner_r,
                                            "peak icon intrudes deadzone for n={n} rot={rotate} r={wheel_r} dz={dz} cr={corner_ratio} scale={scale}: clear={clear} <= inner_r={effective_inner_r}"
                                        );
                                    }
                                    if n >= 2 {
                                        let norm_x = offset[0] / half;
                                        let norm_y = offset[1] / half;
                                        let resolved = resolve_zone(
                                            n,
                                            touch(norm_x, norm_y),
                                            dz,
                                            0.0,
                                            None,
                                            rotate,
                                        );
                                        assert_eq!(
                                            resolved,
                                            Some(i),
                                            "icon center must resolve to its own zone (n={n} rot={rotate} dz={dz} i={i})"
                                        );
                                    }
                                    for j in (i + 1)..n {
                                        let dx = (offset[0] - layout.offsets[j][0]).abs();
                                        let dy = (offset[1] - layout.offsets[j][1]).abs();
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
            let peak_half = layout.max_boosted_side * 0.5;
            for offset in &layout.offsets {
                let clear = min_dist_origin_to_square(offset[0], offset[1], peak_half);
                assert!(
                    clear > inner_r,
                    "peak-boosted icon must stay clear of transparent center deadzone (clear={clear} <= inner_r={inner_r}, rotate={rotate})"
                );
            }
        }
        // Zero deadzone keeps four-zone icons generous too (~64 px at r=110).
        let zero_dz = compute_icon_layout(
            &dynamic_zones(4, false),
            half,
            0.0,
            DEFAULT_TRACKPAD_CORNER_RATIO,
            scale,
        );
        assert!(zero_dz.base_side >= 62.0, "zero-dz 4-zone icon was {}", zero_dz.base_side);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn hardswap_hand_and_indices_partition_and_respect_max_weapons() {
        assert!(HardswapHand::RightActive.resolve_is_right_hand(PadSide::Right));
        assert!(HardswapHand::RightActive.resolve_is_right_hand(PadSide::Left));
        assert!(!HardswapHand::LeftActive.resolve_is_right_hand(PadSide::Right));
        assert!(!HardswapHand::LeftActive.resolve_is_right_hand(PadSide::Left));
        assert!(HardswapHand::MatchPad.resolve_is_right_hand(PadSide::Right));
        assert!(!HardswapHand::MatchPad.resolve_is_right_hand(PadSide::Left));

        // Single Hardswaps pad without HardswapOverflow gets all weapons up to hardswap_max_weapons.
        assert_eq!(
            pad_hardswap_indices(
                PadSide::Left,
                PadAssignment::Hardswaps,
                PadAssignment::Spells,
                10,
                6,
                4,
            ),
            vec![0, 1, 2, 3, 4, 5]
        );
        // Spells pad receives no hardswap weapons.
        assert!(
            pad_hardswap_indices(
                PadSide::Right,
                PadAssignment::Hardswaps,
                PadAssignment::Spells,
                10,
                6,
                4,
            )
            .is_empty()
        );
        // Primary Hardswaps + HardswapOverflow splits pool (capped at hardswap_max_weapons) cleanly.
        assert_eq!(
            pad_hardswap_indices(
                PadSide::Right,
                PadAssignment::HardswapOverflow,
                PadAssignment::Hardswaps,
                10,
                7,
                4,
            ),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            pad_hardswap_indices(
                PadSide::Left,
                PadAssignment::HardswapOverflow,
                PadAssignment::Hardswaps,
                10,
                7,
                4,
            ),
            vec![4, 5, 6]
        );
        // hardswap_max_weapons clamps cleanly to 1..=10.
        assert_eq!(
            pad_hardswap_indices(
                PadSide::Right,
                PadAssignment::Disabled,
                PadAssignment::Hardswaps,
                10,
                0,
                4,
            ),
            vec![0]
        );
        assert_eq!(
            pad_hardswap_indices(
                PadSide::Right,
                PadAssignment::Disabled,
                PadAssignment::Hardswaps,
                10,
                99,
                4,
            ),
            (0..10).collect::<Vec<_>>()
        );
        // Default 4/4 split gives empty overflow, and fewer owned weapons than max_weapons shrinks pool.
        assert!(
            pad_hardswap_indices(
                PadSide::Left,
                PadAssignment::HardswapOverflow,
                PadAssignment::Hardswaps,
                10,
                4,
                4,
            )
            .is_empty()
        );
        assert_eq!(
            pad_hardswap_indices(
                PadSide::Right,
                PadAssignment::Disabled,
                PadAssignment::Hardswaps,
                2,
                6,
                4,
            ),
            vec![0, 1]
        );
    }
}
