//! Dynamic touchpad zone partitioning, primary-pad spell cap, and coordinate-to-zone resolution.

use std::ops::{Index, IndexMut};

use serde::{Deserialize, Serialize};

use crate::state::{PadSample, StateConfig};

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

/// Largest normalized center deadzone radius a config may hold.
pub const MAX_CENTER_DEADZONE: f32 = 0.75;

/// Radial hysteresis applied when exiting an already-hovered zone inward toward the center
/// deadzone, preventing boundary jitter from flickering between `None` and `Some(zone)`.
const DEADZONE_RADIAL_HYSTERESIS: f32 = 0.03;

/// Maximum hover/cast pulse scale factor applied to a spell icon ([`acting_icon_boost`] at its
/// peak); [`compute_icon_layout`] reserves room for it.
pub const MAX_ICON_HOVER_BOOST: f32 = 1.09;

/// Icon scale for an acting (casting / using) slot as `pulse` swings `0.0..=1.0`: from `1.06` up
/// to [`MAX_ICON_HOVER_BOOST`].
pub fn acting_icon_boost(pulse: f32) -> f32 {
    MAX_ICON_HOVER_BOOST - 0.03 * (1.0 - pulse.clamp(0.0, 1.0))
}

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

impl PadIconLayout {
    /// The box around a wheel centered at `center`: its pad square of half-side `half` and
    /// every unboosted icon (icons may overhang the pad), as `(min, max)` corners.
    pub fn content_bounds(&self, center: [f32; 2], half: f32) -> ([f32; 2], [f32; 2]) {
        let icon_r = self.base_side * 0.5;
        let mut min = [center[0] - half, center[1] - half];
        let mut max = [center[0] + half, center[1] + half];
        for &[ox, oy] in &self.offsets {
            let [x, y] = [center[0] + ox, center[1] + oy];
            min = [min[0].min(x - icon_r), min[1].min(y - icon_r)];
            max = [max[0].max(x + icon_r), max[1].max(y + icon_r)];
        }
        (min, max)
    }
}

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

    pub fn overflow_for(category: PadCategory) -> Self {
        match category {
            PadCategory::Spells => PadAssignment::SpellOverflow,
            PadCategory::Consumables => PadAssignment::ConsumableOverflow,
            PadCategory::Hardswaps => PadAssignment::HardswapOverflow,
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
    pub geometry: ZoneGeometry,
}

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
    /// Recent-acquisition weapons, before the `hardswap_max_weapons` pool cap.
    pub weapons: usize,
}

/// One trackpad's wheel for a frame, planned by [`plan_wheels`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadWheel {
    pub category: PadCategory,
    /// The compacted item index behind each zone, in zone order. Empty when the pad's share of
    /// its category holds no items.
    pub slots: Vec<usize>,
    /// Whether the zones are rotated by [`zone_rotation_offset_deg`].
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
/// - Hardswaps: only the first `hardswap_max_weapons` recent weapons are in the pool.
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

/// Exact distance from the center `(0, 0)` to the perimeter of the normalized `[-1, 1] x [-1, 1]`
/// rounded-square trackpad along screen-space clockwise ray `angle_deg` (`0 deg` = North).
///
/// `corner_ratio` is the corner radius as a fraction of full side length (`0.0..=0.5`).
pub fn ray_rounded_square_distance(angle_deg: f32, corner_ratio: f32) -> f32 {
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    ray_distance_along(sin, cos, corner_ratio)
}

/// [`ray_rounded_square_distance`] along the unit direction `(dx, dy)`; only the magnitudes of
/// the components matter, since the rounded square is symmetric about both axes.
fn ray_distance_along(dx: f32, dy: f32, corner_ratio: f32) -> f32 {
    let ax = dx.abs();
    let ay = dy.abs();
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
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    let dist = ray_distance_along(sin, cos, corner_ratio);
    [sin * dist, -cos * dist]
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
        let d = ray_distance_along(cx / r, cy / r, corner_ratio);
        if r > d {
            return [cx * (d / r), cy * (d / r)];
        }
    }
    [cx, cy]
}

/// Samples ordered angles `(angle_deg, [x, y])` along the rounded-square perimeter for a sector
/// spanning `[start_deg, end_deg]` (`start_deg <= end_deg`), preserving exact endpoints and any
/// diagonal corners inside.
pub fn rounded_square_sector_samples(
    start_deg: f32,
    end_deg: f32,
    corner_ratio: f32,
) -> Vec<(f32, [f32; 2])> {
    let span = end_deg - start_deg;
    let steps = (span / 4.0).ceil().clamp(6.0, 64.0) as usize;
    let mut angles = Vec::with_capacity(steps + 5);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        angles.push(start_deg + span * t);
    }

    // Include exact 45-degree diagonal corners inside `(start_deg, end_deg)` so sharp/low-radius
    // corners never clip off vertices.
    let k_start = ((start_deg - 45.0) / 90.0).floor() as i32;
    let k_end = ((end_deg - 45.0) / 90.0).ceil() as i32;
    for k in k_start..=k_end {
        let corner = 45.0 + 90.0 * k as f32;
        if corner > start_deg + 0.05 && corner < end_deg - 0.05 {
            angles.push(corner);
        }
    }

    angles.sort_by(|a, b| a.total_cmp(b));
    angles.dedup_by(|a, prev| (*a - *prev).abs() <= 0.02);

    angles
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
///
/// The per-zone-count minimum side is a target, not a guarantee. When neighbors sit too close
/// for the target size, the shrink loop lowers the side and re-places every icon for the smaller
/// side, which moves icons inward (they need less push to clear the deadzone), tightens their
/// spacing and shrinks them again. After three passes the side can end below both the minimum
/// and what the first placement allowed (4 zones at size 70: 51.3 px against a 64 px minimum,
/// where the first placement allowed 57.2). Changing that changes tuned visuals; see ticket 38.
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

    // (Desired side as a fraction of `half`, minimum side at `scale = 1`) per zone count.
    let (desired_ratio, min_desired) = match n {
        2 => (0.66, 72.0),
        3 => (0.74, 68.0),
        4 => (0.70, 64.0),
        5 => (0.62, 56.0),
        6 => (0.56, 50.0),
        7 => (0.50, 44.0),
        8 => (0.46, 40.0),
        _ => (0.38, 32.0),
    };
    let target_side = (half * desired_ratio)
        .max(min_desired * scale)
        .min(150.0 * scale);

    let dz_margin = 3.5 * scale;
    let pair_gap = 4.0 * scale;
    let inner_r = inner_r.max(0.0);

    let place_for_side = |side: f32| -> Vec<[f32; 2]> {
        let peak_half = side * MAX_ICON_HOVER_BOOST * 0.5;
        zones
            .iter()
            .map(|spec| match spec.geometry {
                ZoneGeometry::FullPad => [0.0, 0.0],
                ZoneGeometry::Wedge { center_deg, .. } => {
                    let (ux, cos) = center_deg.to_radians().sin_cos();
                    let uy = -cos;
                    let outer_r = half * ray_distance_along(ux, uy, corner_ratio);
                    let r = icon_radius([ux, uy], outer_r, inner_r, dz_margin, peak_half);
                    [ux * r, uy * r]
                }
            })
            .collect()
    };

    let mut side = target_side;
    for _ in 0..3 {
        let min_cheb = min_pairwise_chebyshev(&place_for_side(side));
        let max_base = max_boosted_for_spacing(min_cheb, pair_gap) / MAX_ICON_HOVER_BOOST;
        if side <= max_base + 0.05 {
            break;
        }
        side = max_base;
    }

    let offsets = place_for_side(side);
    let max_boosted_side = max_boosted_for_spacing(min_pairwise_chebyshev(&offsets), pair_gap)
        .min(target_side * MAX_ICON_HOVER_BOOST);
    let base_side = side.min(max_boosted_side / MAX_ICON_HOVER_BOOST);

    PadIconLayout {
        offsets,
        base_side,
        max_boosted_side,
    }
}

/// Distance from the pad center at which to place an icon along the unit direction `dir`: 58% of
/// the way from `inner_r` to the pad edge `outer_r` (67% of `outer_r` without a deadzone), pushed
/// outward until the icon's peak-boosted square (half-side `peak_half`) clears
/// `inner_r + dz_margin`.
fn icon_radius(dir: [f32; 2], outer_r: f32, inner_r: f32, dz_margin: f32, peak_half: f32) -> f32 {
    if inner_r <= 0.0 {
        return outer_r * 0.67;
    }
    let r = inner_r + (outer_r - inner_r).max(0.0) * 0.58;
    let target_clear = inner_r + dz_margin;
    let clears = |r: f32| min_dist_origin_to_square(dir[0] * r, dir[1] * r, peak_half) >= target_clear;
    if clears(r) {
        return r;
    }
    // Bisect for the smallest clearing radius between `r` and one that clears by construction.
    let mut lo = r;
    let mut hi = target_clear + peak_half * std::f32::consts::SQRT_2 + 1.0;
    for _ in 0..16 {
        let mid = 0.5 * (lo + hi);
        if clears(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// Smallest Chebyshev (max of |dx|, |dy|) distance between any two icon centers in `pts`.
fn min_pairwise_chebyshev(pts: &[[f32; 2]]) -> f32 {
    let mut best = f32::INFINITY;
    for (i, a) in pts.iter().enumerate() {
        for b in &pts[i + 1..] {
            best = best.min((a[0] - b[0]).abs().max((a[1] - b[1]).abs()));
        }
    }
    best
}

/// Largest peak-boosted icon side for icon centers `min_cheb` apart (Chebyshev): keeps a
/// `pair_gap` between neighbors, or 10% of `min_cheb` when that is the smaller gap.
fn max_boosted_for_spacing(min_cheb: f32, pair_gap: f32) -> f32 {
    (min_cheb - pair_gap).max(min_cheb * 0.90).max(1.0)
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
    assignments: PerPad<PadAssignment>,
    activity: PerPad<PadOverlayActivity>,
    base_opacity: f32,
) -> Option<(PadSide, f32)> {
    let primary = priority_pad(assignments);
    let secondary = primary.other();
    let (p, s) = (activity[primary], activity[secondary]);
    let eligible = |side: PadSide| !assignments[side].is_disabled() && activity[side].has_items;
    let (p_elig, s_elig) = (eligible(primary), eligible(secondary));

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
            if assignments.left.category() != assignments.right.category()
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
    // How far the pad and its icons reach from the wheel center on each side.
    let (min, max) = icon_layout.content_bounds([0.0, 0.0], half);
    let [ext_left, ext_top] = [-min[0], -min[1]];
    let [ext_right, ext_bottom] = max;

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

/// Sorts `candidates` by `sort_id` **descending** (matching Elden Ring's "Order of Acquisition
/// (Descending)" sort), breaking ties deterministically by `inventory_slot` then `gaitem_handle`,
/// and keeps the first [`MAX_HARDSWAP_WEAPONS`]. Callers pass only hand-equippable weapons.
pub fn select_recent_weapons(
    mut candidates: Vec<WeaponInventoryCandidate>,
) -> Vec<WeaponInventoryCandidate> {
    candidates.sort_unstable_by(|a, b| {
        b.sort_id
            .cmp(&a.sort_id)
            .then_with(|| a.inventory_slot.cmp(&b.inventory_slot))
            .then_with(|| a.gaitem_handle.cmp(&b.gaitem_handle))
    });
    candidates.truncate(MAX_HARDSWAP_WEAPONS);
    candidates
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
        assert_eq!(resolve_zone(2, touch(0.8, 0.0), 0.2, 5.0, None, true), Some(0));
        assert_eq!(resolve_zone(2, touch(0.2, -0.8), 0.2, 5.0, None, true), Some(0));
        assert_eq!(resolve_zone(2, touch(-0.8, 0.0), 0.2, 5.0, None, true), Some(1));
        assert_eq!(resolve_zone(2, touch(-0.2, 0.8), 0.2, 5.0, None, true), Some(1));

        // 4 spells rotated (+45 deg): NE, SE, SW, NW corner quadrants with cardinal dividers.
        assert_eq!(centers(4), vec![45.0, 135.0, 225.0, 315.0]);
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

    // Bugs caught: 0, False positives: 0
    #[test]
    fn per_pad_indexes_by_side_and_both_lists_right_first() {
        let mut pads = PerPad::from_fn(PadSide::letter);
        assert_eq!(pads, PerPad { left: "L", right: "R" });
        assert_eq!((pads[PadSide::Left], pads[PadSide::Right]), ("L", "R"));
        pads[PadSide::Left] = "x";
        assert_eq!(pads, PerPad { left: "x", right: "R" });

        // Right first is the order the wheels are drawn and the settings list the pads in.
        assert_eq!(PadSide::BOTH, [PadSide::Right, PadSide::Left]);
        assert_eq!(PadSide::BOTH.map(PadSide::other), [PadSide::Left, PadSide::Right]);
        assert_eq!(PadSide::BOTH.map(PadSide::label), ["Right", "Left"]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn preferred_pad_for_category_handles_primary_overflow_ties_and_absent_roles() {
        assert_eq!(
            preferred_pad_for_category(
                PerPad { left: PadAssignment::SpellOverflow, right: PadAssignment::Spells },
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        assert_eq!(
            preferred_pad_for_category(
                PerPad { left: PadAssignment::Spells, right: PadAssignment::SpellOverflow },
                PadCategory::Spells
            ),
            Some(PadSide::Left)
        );
        // Duplicate primary or duplicate overflow breaks ties in favor of Right.
        assert_eq!(
            preferred_pad_for_category(
                PerPad { left: PadAssignment::Spells, right: PadAssignment::Spells },
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        assert_eq!(
            preferred_pad_for_category(
                PerPad { left: PadAssignment::SpellOverflow, right: PadAssignment::SpellOverflow },
                PadCategory::Spells
            ),
            Some(PadSide::Right)
        );
        // Single-category pad wins regardless of side; absent category returns None.
        assert_eq!(
            preferred_pad_for_category(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
                PadCategory::Consumables
            ),
            Some(PadSide::Left)
        );
        assert_eq!(
            preferred_pad_for_category(
                PerPad { left: PadAssignment::Disabled, right: PadAssignment::Disabled },
                PadCategory::Spells
            ),
            None
        );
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
        let counts = WheelCounts { spells: count, ..WheelCounts::default() };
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
        let counts = WheelCounts { consumables: count, ..WheelCounts::default() };
        category_slots(pad, &cfg, PadCategory::Consumables, counts, false)
    }

    /// `pad`'s Hardswaps slots with `count` recent weapons.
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
        let counts = WheelCounts { weapons: count, ..WheelCounts::default() };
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
        let counts = WheelCounts { spells: 4, consumables: 2, weapons: 9 };
        let wheel = |category, slots: &[usize], rotate_half_step| {
            Some(PadWheel { category, slots: slots.to_vec(), rotate_half_step })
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
            PerPad { left: None, right: wheel(PadCategory::Hardswaps, &[], true) }
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn spell_and_consumable_wheels_exclude_reserved_slots_and_repartition() {
        let defaults = PerPad { left: PadAssignment::SpellOverflow, right: PadAssignment::Spells };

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
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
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
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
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
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
                6,
                4,
                true
            ),
            vec![1, 2, 3, 4, 5]
        );
        // Consumables + ConsumableOverflow splits cleanly at primary_max.
        let items_l_ovf_r =
            PerPad { left: PadAssignment::Consumables, right: PadAssignment::ConsumableOverflow };
        assert_eq!(
            consumable_slots(PadSide::Left, items_l_ovf_r, 7, 4, true),
            vec![1, 2, 3, 4]
        );
        assert_eq!(consumable_slots(PadSide::Right, items_l_ovf_r, 7, 4, true), vec![5, 6]);

        // Left = Spells, Right = SpellOverflow assigns remaining spells to Left first.
        assert_eq!(
            spell_slots(
                PadSide::Left,
                PerPad { left: PadAssignment::Spells, right: PadAssignment::SpellOverflow },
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
                PerPad { left: PadAssignment::Spells, right: PadAssignment::SpellOverflow },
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
                spell_slots(PadSide::Right, defaults, total, 8, true, true)
                    .is_empty()
            );
            assert!(
                spell_slots(PadSide::Left, defaults, total, 8, true, true)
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
                    let mut combined = spell_slots(
                        PadSide::Right,
                        defaults,
                        total,
                        4,
                        exclude_s1,
                        exclude_s2,
                    );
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
        let pad = |touched: bool, acting: bool, fade_alpha: f32, last_touch_seq: u64| {
            PadOverlayActivity {
                has_items: true,
                touched,
                acting,
                fade_alpha,
                last_touch_seq,
            }
        };
        let active = |touched: bool, fade_alpha: f32| pad(touched, false, fade_alpha, 0);
        let empty = PadOverlayActivity::default();

        let r_pri_l_ovf =
            PerPad { left: PadAssignment::SpellOverflow, right: PadAssignment::Spells };
        let l_pri_r_ovf =
            PerPad { left: PadAssignment::Spells, right: PadAssignment::SpellOverflow };

        // Both held simultaneously under Right=Spells, Left=SpellOverflow -> Right takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad { left: active(true, 0.9), right: active(true, 0.9) },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Same under Left=Spells, Right=SpellOverflow -> Left takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                l_pri_r_ovf,
                PerPad { left: active(true, 0.9), right: active(true, 0.9) },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Releasing primary (Right) while still holding secondary (Left) switches cleanly to Left.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad { left: active(true, 0.92), right: active(false, 0.85) },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Fade-out picks more recently touched pad (higher fade_alpha), ties go to primary.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad { left: active(false, 0.75), right: active(false, 0.40) },
                0.92
            ),
            Some((PadSide::Left, 0.75))
        );
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad { left: active(false, 0.60), right: active(false, 0.60) },
                0.92
            ),
            Some((PadSide::Right, 0.60))
        );

        // Disabled pad (Left) is never selected even if touched with fade_alpha.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Disabled, right: PadAssignment::Spells },
                PerPad { left: active(true, 0.92), right: active(false, 0.0) },
                0.92
            ),
            None
        );

        // Ineligible primary partner (Left=Consumables with no items) still lets Right=SpellOverflow show.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::SpellOverflow },
                PerPad {
                    left: PadOverlayActivity {
                        has_items: false,
                        ..pad(true, false, 0.92, 1)
                    },
                    right: active(true, 0.92),
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );

        // Pad without assigned items is never selected even if touched.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad {
                    left: PadOverlayActivity {
                        has_items: false,
                        ..pad(true, false, 0.92, 1)
                    },
                    right: active(false, 0.0),
                },
                0.92
            ),
            None
        );
        assert_eq!(
            select_shared_overlay_pad(r_pri_l_ovf, PerPad { left: empty, right: empty }, 0.92),
            None
        );

        // Active casting/using pulse beats a merely touched partner pad even across categories.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
                PerPad { left: pad(false, true, 0.0, 1), right: pad(true, false, 0.92, 5) },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Distinct categories (Left=Consumables, Right=Spells) touched simultaneously:
        // most-recently-touched pad wins; equal sequence favors Right.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
                PerPad { left: pad(true, false, 0.92, 4), right: pad(true, false, 0.92, 2) },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::Spells },
                PerPad { left: pad(true, false, 0.92, 3), right: pad(true, false, 0.92, 3) },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Same-category primary still beats overflow even if overflow was touched more recently.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::ConsumableOverflow,
                    right: PadAssignment::Consumables,
                },
                PerPad { left: pad(true, false, 0.92, 10), right: pad(true, false, 0.92, 1) },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Cross-category with Left as Primary (Consumables) and Right as Overflow (SpellOverflow):
        // higher last_touch_seq still wins, and equal sequence ties favor the Primary (Left) pad.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::SpellOverflow },
                PerPad { left: pad(true, false, 0.92, 2), right: pad(true, false, 0.92, 9) },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PerPad { left: PadAssignment::Consumables, right: PadAssignment::SpellOverflow },
                PerPad { left: pad(true, false, 0.92, 4), right: pad(true, false, 0.92, 4) },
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
        // Left Armament slot (0.047, 0.841) is clamped right just enough to keep the West icon
        // inside the viewport without shifting Y (README quotes these numbers, including the
        // smaller sizes below: x ~= 106 px at size 85, unshifted at 70).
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
            (clamped_lh[0] - 132.0).abs() < 1.0,
            "Left Armament at size 110 should clamp to x ~= 132 px (0.069): got {clamped_lh:?}"
        );
        assert!(
            (clamped_lh[1] - left_wep_anchor[1]).abs() < 1e-4,
            "Left Armament default Y should stay unshifted: got {clamped_lh:?}"
        );
        for (small_half, expected_x) in [(85.0_f32, 106.0_f32), (70.0, left_wep_anchor[0])] {
            let layout4_small = compute_icon_layout(
                &dynamic_zones(4, false),
                small_half,
                small_half * DEFAULT_CENTER_DEADZONE,
                DEFAULT_TRACKPAD_CORNER_RATIO,
                scale,
            );
            let clamped_lh_small = clamp_wheel_center_to_viewport(
                left_wep_anchor,
                small_half,
                &layout4_small,
                disp_w,
                disp_h,
                scale,
            );
            assert!(
                (clamped_lh_small[0] - expected_x).abs() < 1.0,
                "Left Armament at size {small_half} should clamp to x ~= {expected_x} px: got {clamped_lh_small:?}"
            );
        }

        // Degenerate tiny viewport centers gracefully without panicking or inverting clamp bounds.
        let tiny = clamp_wheel_center_to_viewport(item_anchor, half, &layout4, 120.0, 120.0, scale);
        assert!((tiny[0] - 60.0).abs() < 1e-4 && (tiny[1] - 60.0).abs() < 1e-4);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn content_bounds_cover_the_pad_and_any_overhanging_icon() {
        // Icons inside the pad: the bounds are the pad square around the center.
        let inside = PadIconLayout {
            offsets: vec![[0.0, -40.0], [40.0, 0.0]],
            base_side: 30.0,
            max_boosted_side: 32.0,
        };
        assert_eq!(inside.content_bounds([500.0, 300.0], 100.0), ([400.0, 200.0], [600.0, 400.0]));

        // A 60 px icon centered 80 px below and 90 px left of the center overhangs the bottom
        // edge by 10 px and the left edge by 20 px; the other two sides stay at the pad.
        let overhang = PadIconLayout {
            offsets: vec![[-90.0, 80.0]],
            base_side: 60.0,
            max_boosted_side: 65.0,
        };
        assert_eq!(
            overhang.content_bounds([500.0, 300.0], 100.0),
            ([380.0, 200.0], [600.0, 410.0])
        );

        // No icons (an empty wheel): the pad square alone.
        let empty = compute_icon_layout(&[], 100.0, 0.0, DEFAULT_TRACKPAD_CORNER_RATIO, 1.0);
        assert_eq!(empty.content_bounds([0.0, 0.0], 100.0), ([-100.0, -100.0], [100.0, 100.0]));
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
    fn select_recent_weapons_sorts_descending_breaks_ties_and_caps_at_10() {
        let mk = |slot: u32, handle: u32, item_id: u32, sort_id: u32| WeaponInventoryCandidate {
            inventory_slot: slot,
            gaitem_handle: handle,
            item_id,
            sort_id,
        };
        let mut pool = vec![
            mk(500, 0x8000_0001, 3_000_025, 100), // Claymore +25 (older)
            mk(501, 0x8000_0002, 3_000_025, 250), // Duplicate Claymore +25 (newer, distinct handle)
            mk(510, 0x8000_0010, 3_050_000, 200), // Tie sort_id=200, slot 510
            mk(505, 0x8000_0011, 3_060_000, 200), // Tie sort_id=200, slot 505 (wins tie)
        ];

        // Fewer than 10 weapons: all kept, newest first, ties broken by inventory slot.
        let handles: Vec<u32> = select_recent_weapons(pool.clone())
            .iter()
            .map(|c| c.gaitem_handle)
            .collect();
        assert_eq!(
            handles,
            vec![0x8000_0002, 0x8000_0011, 0x8000_0010, 0x8000_0001]
        );

        // 9 newer weapons push the total past 10; only the 10 most recent remain.
        for i in 0..9u32 {
            pool.push(mk(600 + i, 0x8000_0100 + i, 1_000_000 + i * 100, 300 + i));
        }
        let top10 = select_recent_weapons(pool);
        assert_eq!(top10.len(), MAX_HARDSWAP_WEAPONS);
        assert_eq!(top10[0].sort_id, 308);
        assert_eq!(top10[8].sort_id, 300);
        assert_eq!(top10[9].gaitem_handle, 0x8000_0002);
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
    fn icon_layout_stays_finite_for_coinciding_zone_centers() {
        let full = PadZoneSpec {
            geometry: ZoneGeometry::FullPad,
        };
        let layout = compute_icon_layout(&[full, full], 110.0, 44.0, 0.18, 1.0);
        assert!(layout.offsets.iter().flatten().all(|v| v.is_finite()));
        assert!(layout.base_side.is_finite() && layout.max_boosted_side.is_finite());
        assert!(layout.max_boosted_side <= 1.0 + 1e-6);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn acting_icon_boost_never_exceeds_the_layout_reserve() {
        assert!((acting_icon_boost(0.0) - 1.06).abs() < 1e-6);
        assert_eq!(acting_icon_boost(1.0), MAX_ICON_HOVER_BOOST);
        for i in 0..=20 {
            assert!(acting_icon_boost(i as f32 / 10.0 - 0.5) <= MAX_ICON_HOVER_BOOST);
        }
    }

    /// One line per (size, rotate, zone count) at the default deadzone and corner ratio:
    /// base side, peak boosted side, and mean icon distance from the pad center.
    fn icon_layout_table() -> String {
        let mut out = String::new();
        for size in [70.0_f32, 85.0, 110.0, 160.0] {
            for rotate in [false, true] {
                for n in 1..=14 {
                    let inner_r = if n >= 2 { size * DEFAULT_CENTER_DEADZONE } else { 0.0 };
                    let layout = compute_icon_layout(
                        &dynamic_zones(n, rotate),
                        size,
                        inner_r,
                        DEFAULT_TRACKPAD_CORNER_RATIO,
                        1.0,
                    );
                    let mean_r = layout.offsets.iter().map(|o| o[0].hypot(o[1])).sum::<f32>()
                        / n as f32;
                    out.push_str(&format!(
                        "{size} {} {n:2}: {:.2} {:.2} {:.2}\n",
                        if rotate { "rot" } else { "std" },
                        layout.base_side,
                        layout.max_boosted_side,
                        mean_r
                    ));
                }
            }
        }
        out
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn icon_layout_golden_table() {
        let golden = "\
            70 std  1: 75.60 82.40 0.00\n\
            70 std  2: 72.00 78.48 70.74\n\
            70 std  3: 68.00 74.12 75.56\n\
            70 std  4: 51.31 55.92 59.92\n\
            70 std  5: 50.81 55.38 64.78\n\
            70 std  6: 49.30 53.73 63.91\n\
            70 std  7: 32.46 35.38 56.77\n\
            70 std  8: 37.28 40.63 57.74\n\
            70 std  9: 26.41 28.79 56.76\n\
            70 std 10: 27.18 29.63 56.85\n\
            70 std 11: 22.35 24.36 56.77\n\
            70 std 12: 17.72 19.32 56.55\n\
            70 std 13: 19.30 21.04 56.77\n\
            70 std 14: 19.62 21.39 56.77\n\
            70 rot  1: 75.60 82.40 0.00\n\
            70 rot  2: 72.00 78.48 70.74\n\
            70 rot  3: 68.00 74.12 75.56\n\
            70 rot  4: 64.00 69.76 80.83\n\
            70 rot  5: 50.81 55.38 64.78\n\
            70 rot  6: 49.30 53.73 63.91\n\
            70 rot  7: 32.46 35.38 56.77\n\
            70 rot  8: 24.89 27.13 55.71\n\
            70 rot  9: 26.41 28.79 56.76\n\
            70 rot 10: 27.18 29.63 56.85\n\
            70 rot 11: 22.35 24.36 56.77\n\
            70 rot 12: 22.99 25.06 56.90\n\
            70 rot 13: 19.30 21.04 56.77\n\
            70 rot 14: 19.62 21.39 56.77\n\
            85 std  1: 91.80 100.06 0.00\n\
            85 std  2: 72.00 78.48 76.74\n\
            85 std  3: 68.00 74.12 81.91\n\
            85 std  4: 61.63 67.17 71.17\n\
            85 std  5: 56.00 61.04 74.02\n\
            85 std  6: 50.00 54.50 70.50\n\
            85 std  7: 40.12 43.74 68.94\n\
            85 std  8: 40.00 43.60 70.11\n\
            85 std  9: 32.07 34.96 68.92\n\
            85 std 10: 32.30 35.21 69.03\n\
            85 std 11: 27.14 29.58 68.94\n\
            85 std 12: 21.52 23.46 68.66\n\
            85 std 13: 23.44 25.54 68.94\n\
            85 std 14: 23.83 25.97 68.94\n\
            85 rot  1: 91.80 100.06 0.00\n\
            85 rot  2: 72.00 78.48 76.74\n\
            85 rot  3: 68.00 74.12 81.91\n\
            85 rot  4: 64.00 69.76 86.83\n\
            85 rot  5: 56.00 61.04 74.02\n\
            85 rot  6: 50.00 54.50 70.50\n\
            85 rot  7: 40.12 43.74 68.94\n\
            85 rot  8: 30.23 32.95 67.64\n\
            85 rot  9: 32.07 34.96 68.92\n\
            85 rot 10: 32.30 35.21 69.03\n\
            85 rot 11: 27.14 29.58 68.94\n\
            85 rot 12: 27.92 30.43 69.10\n\
            85 rot 13: 23.44 25.54 68.94\n\
            85 rot 14: 23.83 25.97 68.94\n\
            110 std  1: 118.80 129.49 0.00\n\
            110 std  2: 72.60 79.13 87.07\n\
            110 std  3: 81.40 88.73 100.78\n\
            110 std  4: 77.00 83.93 89.47\n\
            110 std  5: 68.20 74.34 92.02\n\
            110 std  6: 61.60 67.14 88.86\n\
            110 std  7: 53.01 57.78 89.22\n\
            110 std  8: 50.60 55.15 90.74\n\
            110 std  9: 41.80 45.56 89.19\n\
            110 std 10: 41.80 45.56 89.33\n\
            110 std 11: 35.35 38.53 89.21\n\
            110 std 12: 27.85 30.36 88.86\n\
            110 std 13: 30.33 33.06 89.22\n\
            110 std 14: 30.84 33.61 89.22\n\
            110 rot  1: 118.80 129.49 0.00\n\
            110 rot  2: 72.60 79.13 87.07\n\
            110 rot  3: 81.40 88.73 100.78\n\
            110 rot  4: 77.00 83.93 106.85\n\
            110 rot  5: 68.20 74.34 92.02\n\
            110 rot  6: 61.60 67.14 88.86\n\
            110 rot  7: 53.01 57.78 89.22\n\
            110 rot  8: 39.79 43.37 87.54\n\
            110 rot  9: 41.80 45.56 89.19\n\
            110 rot 10: 41.80 45.56 89.33\n\
            110 rot 11: 35.35 38.53 89.21\n\
            110 rot 12: 36.47 39.76 89.42\n\
            110 rot 13: 30.33 33.06 89.22\n\
            110 rot 14: 30.84 33.61 89.22\n\
            160 std  1: 160.00 174.40 0.00\n\
            160 std  2: 105.60 115.10 125.05\n\
            160 std  3: 118.40 129.06 144.93\n\
            160 std  4: 112.00 122.08 128.54\n\
            160 std  5: 99.20 108.13 132.22\n\
            160 std  6: 89.60 97.66 129.25\n\
            160 std  7: 78.77 85.86 129.77\n\
            160 std  8: 73.60 80.22 131.98\n\
            160 std  9: 60.80 66.27 129.73\n\
            160 std 10: 60.80 66.27 129.94\n\
            160 std 11: 53.09 57.87 129.76\n\
            160 std 12: 41.34 45.06 129.25\n\
            160 std 13: 45.35 49.43 129.77\n\
            160 std 14: 46.17 50.32 129.77\n\
            160 rot  1: 160.00 174.40 0.00\n\
            160 rot  2: 105.60 115.10 125.05\n\
            160 rot  3: 118.40 129.06 144.93\n\
            160 rot  4: 112.00 122.08 153.82\n\
            160 rot  5: 99.20 108.13 132.22\n\
            160 rot  6: 89.60 97.66 129.25\n\
            160 rot  7: 78.77 85.86 129.77\n\
            160 rot  8: 59.55 64.91 127.33\n\
            160 rot  9: 60.80 66.27 129.73\n\
            160 rot 10: 60.80 66.27 129.94\n\
            160 rot 11: 53.09 57.87 129.76\n\
            160 rot 12: 54.72 59.65 130.06\n\
            160 rot 13: 45.35 49.43 129.77\n\
            160 rot 14: 46.17 50.32 129.77\n";
        assert_eq!(icon_layout_table(), golden);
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
                PerPad { left: PadAssignment::Hardswaps, right: PadAssignment::Spells },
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
                PerPad { left: PadAssignment::Hardswaps, right: PadAssignment::Spells },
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
                PerPad { left: PadAssignment::HardswapOverflow, right: PadAssignment::Hardswaps },
                10,
                7,
                4,
            ),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            hardswap_slots(
                PadSide::Left,
                PerPad { left: PadAssignment::HardswapOverflow, right: PadAssignment::Hardswaps },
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
                PerPad { left: PadAssignment::HardswapOverflow, right: PadAssignment::Hardswaps },
                10,
                4,
                4,
            )
            .is_empty()
        );
        assert_eq!(
            hardswap_slots(
                PadSide::Right,
                PerPad { left: PadAssignment::Disabled, right: PadAssignment::Hardswaps },
                2,
                6,
                4,
            ),
            vec![0, 1]
        );
    }
}
