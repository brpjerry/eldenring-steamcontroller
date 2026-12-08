//! Where the overlay puts things: icon placement and size on a wheel, which pad shows in
//! tap-to-show mode, keeping a wheel and its banner on screen, and the fade-out curve.

use crate::geometry::ray_distance_along;
use crate::roles::{PadAssignment, PadSide, PerPad, priority_pad};
use crate::zones::{PadZoneSpec, ZoneGeometry, dynamic_zones};

/// Maximum hover/cast pulse scale factor applied to a slot icon ([`acting_icon_boost`] at its
/// peak); [`compute_icon_layout`] reserves room for it.
pub const MAX_ICON_HOVER_BOOST: f32 = 1.09;

/// Icon scale for an acting (casting / using) slot as `pulse` swings `0.0..=1.0`: from `1.06` up
/// to [`MAX_ICON_HOVER_BOOST`].
pub fn acting_icon_boost(pulse: f32) -> f32 {
    MAX_ICON_HOVER_BOOST - 0.03 * (1.0 - pulse.clamp(0.0, 1.0))
}

/// Pure per-pad slot icon placement and size budget computed for a pad's zones.
#[derive(Debug, Clone, PartialEq)]
pub struct PadIconLayout {
    /// Icon centers relative to the trackpad center (in pixels, matching `half` and `scale`).
    pub offsets: Vec<[f32; 2]>,
    /// Unboosted square icon side length in pixels.
    pub base_side: f32,
    /// Maximum allowed square icon side length at peak hover/cast pulse boost (`>= base_side`),
    /// strictly bounded so no two slot icons overlap even when icons overflow the pad outline.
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

/// Minimum Euclidean distance from the origin `(0, 0)` to an axis-aligned square of half-side
/// `half_side` centered at `(cx, cy)`.
fn min_dist_origin_to_square(cx: f32, cy: f32, half_side: f32) -> f32 {
    let dx = (cx.abs() - half_side).max(0.0);
    let dy = (cy.abs() - half_side).max(0.0);
    (dx * dx + dy * dy).sqrt()
}

/// Computes generous, legible slot icon centers and sizes for a pad overlay. `zones` is one wheel
/// as [`dynamic_zones`] returns it: its first wedge tells whether the layout is half-step rotated.
///
/// Icons are allowed to overflow the outer bounds of the rounded-square trackpad graphic so they
/// remain crisp and readable on compact overlays, while obeying two geometric invariants even at
/// peak hover/cast pulse scale ([`MAX_ICON_HOVER_BOOST`]):
/// 1. Every icon's peak-boosted bounding square clears the center deadzone (`inner_r`) so Elden
///    Ring's stock HUD slot remains unobstructed when centered behind the deadzone. Exception:
///    in a half-step rotated layout whose zone count is a multiple of four (see below) the
///    inner corner of an icon's square may enter the deadzone circle, by about 14 px at peak
///    boost for 4 zones at size 110 with the default deadzone.
/// 2. No two slot icons can ever overlap each other.
///
/// The per-zone-count minimum side is a target, not a guarantee. When neighbors sit too close
/// for the target size, the shrink loop lowers the side and re-places every icon for the smaller
/// side, which moves icons inward (they need less push to clear the deadzone), tightens their
/// spacing and shrinks them again. After three passes the side can end below both the minimum
/// and what the first placement allowed (4 zones at size 70: 51.3 px against a 64 px minimum,
/// where the first placement allowed 57.2). Changing that changes tuned visuals; see ticket 38.
/// At size 90 (the mod's smallest Overlay Size), with the default deadzone and corner ratio, 7
/// zones fall short of their minimum (42.7 px against 44), as do 8 rotated zones (32.0 px
/// against 40) and 11 to 14 zones; the other counts from 2 to 10 get at least their minimum.
/// Larger sizes give all of them more room.
///
/// Half-step rotation: a rotated layout places no icon farther from the center than the farthest
/// icon of the unrotated layout for the same zone count, not even to clear the deadzone. For 4
/// zones that puts the corner icons on the one ring the four unrotated icons sit on, at full
/// size (size 110, default deadzone: 77 px icons 89.5 px out). A square icon toward a pad corner
/// points a corner at the center, so clearing the deadzone there would take 106.9 px; staying on
/// the ring is the exception to invariant 1. Only a count that is a multiple of four is
/// affected: for any other count the rotated layout is the unrotated one mirrored or turned a
/// quarter turn, so its icons already sit at the same distances and clear the deadzone.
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

    // How far out a half-step rotated layout may place an icon (see above). A layout is rotated
    // when its first wedge is not centered on North, which is where `dynamic_zones` puts it.
    let rotated =
        matches!(zones[0].geometry, ZoneGeometry::Wedge { center_deg, .. } if center_deg != 0.0);
    let unrotated_reach = if rotated && n.is_multiple_of(4) {
        compute_icon_layout(&dynamic_zones(n, false), half, inner_r, corner_ratio, scale)
            .offsets
            .iter()
            .map(|o| o[0].hypot(o[1]))
            .fold(0.0, f32::max)
    } else {
        f32::INFINITY
    };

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
                    let r = icon_radius([ux, uy], outer_r, inner_r, dz_margin, peak_half)
                        .min(unrotated_reach);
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
    let clears =
        |r: f32| min_dist_origin_to_square(dir[0] * r, dir[1] * r, peak_half) >= target_clear;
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
/// Leaves `center` completely unchanged whenever the wheel and its icons already fit inside the
/// viewport with an `edge_pad` (`4 px * scale`) to spare on every side, preserving pixel-exact
/// HUD slot alignment where room exists.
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

    let check_below_y =
        (content_max_y + gap + check_h * 0.5).min(disp_h - check_h * 0.5 - edge_pad);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::DEFAULT_TRACKPAD_CORNER_RATIO;
    use crate::wheels::MAX_PRIMARY_PAD_SPELLS;
    use crate::zones::tests::touch;
    use crate::zones::{DEFAULT_CENTER_DEADZONE, dynamic_zones, resolve_zone};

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

        let r_pri_l_ovf = PerPad {
            left: PadAssignment::SpellOverflow,
            right: PadAssignment::Spells,
        };
        let l_pri_r_ovf = PerPad {
            left: PadAssignment::Spells,
            right: PadAssignment::SpellOverflow,
        };

        // Both held simultaneously under Right=Spells, Left=SpellOverflow -> Right takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad {
                    left: active(true, 0.9),
                    right: active(true, 0.9)
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Same under Left=Spells, Right=SpellOverflow -> Left takes precedence.
        assert_eq!(
            select_shared_overlay_pad(
                l_pri_r_ovf,
                PerPad {
                    left: active(true, 0.9),
                    right: active(true, 0.9)
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Releasing primary (Right) while still holding secondary (Left) switches cleanly to Left.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad {
                    left: active(true, 0.92),
                    right: active(false, 0.85)
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Fade-out picks more recently touched pad (higher fade_alpha), ties go to primary.
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad {
                    left: active(false, 0.75),
                    right: active(false, 0.40)
                },
                0.92
            ),
            Some((PadSide::Left, 0.75))
        );
        assert_eq!(
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad {
                    left: active(false, 0.60),
                    right: active(false, 0.60)
                },
                0.92
            ),
            Some((PadSide::Right, 0.60))
        );

        // Disabled pad (Left) is never selected even if touched with fade_alpha.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Disabled,
                    right: PadAssignment::Spells
                },
                PerPad {
                    left: active(true, 0.92),
                    right: active(false, 0.0)
                },
                0.92
            ),
            None
        );

        // Ineligible primary partner (Left=Consumables with no items) still lets Right=SpellOverflow show.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::SpellOverflow
                },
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
            select_shared_overlay_pad(
                r_pri_l_ovf,
                PerPad {
                    left: empty,
                    right: empty
                },
                0.92
            ),
            None
        );

        // Active casting/using pulse beats a merely touched partner pad even across categories.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                PerPad {
                    left: pad(false, true, 0.0, 1),
                    right: pad(true, false, 0.92, 5)
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );

        // Distinct categories (Left=Consumables, Right=Spells) touched simultaneously:
        // most-recently-touched pad wins; equal sequence favors Right.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                PerPad {
                    left: pad(true, false, 0.92, 4),
                    right: pad(true, false, 0.92, 2)
                },
                0.92
            ),
            Some((PadSide::Left, 0.92))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::Spells
                },
                PerPad {
                    left: pad(true, false, 0.92, 3),
                    right: pad(true, false, 0.92, 3)
                },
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
                PerPad {
                    left: pad(true, false, 0.92, 10),
                    right: pad(true, false, 0.92, 1)
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        // Cross-category with Left as Primary (Consumables) and Right as Overflow (SpellOverflow):
        // higher last_touch_seq still wins, and equal sequence ties favor the Primary (Left) pad.
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::SpellOverflow
                },
                PerPad {
                    left: pad(true, false, 0.92, 2),
                    right: pad(true, false, 0.92, 9)
                },
                0.92
            ),
            Some((PadSide::Right, 0.92))
        );
        assert_eq!(
            select_shared_overlay_pad(
                PerPad {
                    left: PadAssignment::Consumables,
                    right: PadAssignment::SpellOverflow
                },
                PerPad {
                    left: pad(true, false, 0.92, 4),
                    right: pad(true, false, 0.92, 4)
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
            let layout =
                compute_icon_layout(&zones, half, inner_r, DEFAULT_TRACKPAD_CORNER_RATIO, scale);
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
            let layout =
                compute_icon_layout(&zones, half, inner_r, DEFAULT_TRACKPAD_CORNER_RATIO, scale);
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
        // inside the viewport without shifting Y. ARCHITECTURE.md quotes these numbers, and the one
        // below for the smallest Overlay Size: x ~= 110 px (0.057) at size 90, still right of the
        // slot.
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
        let min_half = 90.0_f32;
        let layout4_min = compute_icon_layout(
            &dynamic_zones(4, false),
            min_half,
            min_half * DEFAULT_CENTER_DEADZONE,
            DEFAULT_TRACKPAD_CORNER_RATIO,
            scale,
        );
        let clamped_lh_min = clamp_wheel_center_to_viewport(
            left_wep_anchor,
            min_half,
            &layout4_min,
            disp_w,
            disp_h,
            scale,
        );
        assert!(
            (clamped_lh_min[0] - 110.4).abs() < 1.0,
            "Left Armament at size 90 should clamp to x ~= 110 px (0.057): got {clamped_lh_min:?}"
        );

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
        assert_eq!(
            inside.content_bounds([500.0, 300.0], 100.0),
            ([400.0, 200.0], [600.0, 400.0])
        );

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
        assert_eq!(
            empty.content_bounds([0.0, 0.0], 100.0),
            ([-100.0, -100.0], [100.0, 100.0])
        );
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
            3840.0, 2160.0, 2.0,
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
        let titled =
            compute_banner_placement(400.0, 750.0, 1020.0, 260.0, 56.0, 56.0, 1920.0, 1080.0, 1.0);
        let untitled =
            compute_banner_placement(400.0, 750.0, 1020.0, 260.0, 28.0, 56.0, 1920.0, 1080.0, 1.0);
        assert!(titled.placed_above);
        assert_eq!(
            titled.placed_above, untitled.placed_above,
            "banner side must stay invariant when title line appears/disappears"
        );

        // Flipped banner near top edge clamps cleanly at `min_y = banner_h/2 + edge_pad`.
        let top_clamped =
            compute_banner_placement(400.0, 15.0, 1030.0, 260.0, 56.0, 56.0, 1920.0, 1080.0, 1.0);
        assert!(top_clamped.placed_above);
        assert!(
            (top_clamped.center_y - (28.0 + 6.0)).abs() < 1e-3,
            "top-clamped flipped banner should rest at min_y=34, got {}",
            top_clamped.center_y
        );

        // Tiny viewport early return stays finite and unflipped.
        let tiny_vp =
            compute_banner_placement(200.0, 10.0, 40.0, 200.0, 56.0, 56.0, 320.0, 60.0, 1.0);
        assert!(!tiny_vp.placed_above);
        assert!(tiny_vp.center_y.is_finite());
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
                                    // Four rotated zones reach into the deadzone and twelve
                                    // can; eight never do.
                                    let may_intrude = rotate && (n == 4 || n == 12);
                                    if effective_inner_r > 0.0 && !may_intrude {
                                        let clear = min_dist_origin_to_square(
                                            offset[0], offset[1], peak_half,
                                        );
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
            let layout =
                compute_icon_layout(&zones, half, inner_r, DEFAULT_TRACKPAD_CORNER_RATIO, scale);
            assert!(
                layout.base_side >= 68.0,
                "compact 4-zone icons should stay large & legible (got {}, rotate={rotate})",
                layout.base_side
            );
            let peak_half = layout.max_boosted_side * 0.5;
            for offset in &layout.offsets {
                let clear = min_dist_origin_to_square(offset[0], offset[1], peak_half);
                if rotate {
                    // The documented exception: on the unrotated ring, the inner corner of the
                    // peak-boosted square is about 14 px inside the 44 px deadzone circle.
                    assert!(
                        (inner_r - clear - 13.9).abs() < 0.5,
                        "rotated peak-boosted icon corner should be ~14 px inside the deadzone (clear={clear}, inner_r={inner_r})"
                    );
                } else {
                    assert!(
                        clear > inner_r,
                        "peak-boosted icon must stay clear of transparent center deadzone (clear={clear} <= inner_r={inner_r})"
                    );
                }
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
        assert!(
            zero_dz.base_side >= 62.0,
            "zero-dz 4-zone icon was {}",
            zero_dz.base_side
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn half_step_rotated_icons_stay_within_the_unrotated_layouts_reach() {
        let scale = 1.0_f32;
        let farthest = |layout: &PadIconLayout| {
            layout
                .offsets
                .iter()
                .map(|o| o[0].hypot(o[1]))
                .fold(0.0, f32::max)
        };
        for &half in &[90.0_f32, 110.0, 160.0, 260.0] {
            for &dz in &[0.0_f32, 0.15, 0.40, 0.65, 0.75] {
                for n in 2..=14 {
                    let layout = |rotate| {
                        compute_icon_layout(
                            &dynamic_zones(n, rotate),
                            half,
                            half * dz,
                            DEFAULT_TRACKPAD_CORNER_RATIO,
                            scale,
                        )
                    };
                    let (unrotated, rotated) = (layout(false), layout(true));
                    let reach = farthest(&unrotated);
                    assert!(
                        farthest(&rotated) <= reach + 0.01,
                        "rotated icon beyond the unrotated layout (n={n} half={half} dz={dz}): {} > {reach}",
                        farthest(&rotated)
                    );
                    if n == 4 {
                        // Four rotated icons fit on the unrotated ring at their full size.
                        for offset in &rotated.offsets {
                            let r = offset[0].hypot(offset[1]);
                            assert!(
                                (r - reach).abs() < 0.01,
                                "rotated 4-zone icon off the unrotated ring (half={half} dz={dz}): {r} vs {reach}"
                            );
                        }
                        let full_side = (half * 0.70).clamp(64.0 * scale, 150.0 * scale);
                        assert!(
                            (rotated.base_side - full_side).abs() < 0.01,
                            "rotated 4-zone icon not full size (half={half} dz={dz}): {} vs {full_side}",
                            rotated.base_side
                        );
                    }
                    // Any count but a multiple of four: the unrotated layout mirrored or turned.
                    if !n.is_multiple_of(4) {
                        assert!(
                            (rotated.base_side - unrotated.base_side).abs() < 0.01
                                && (farthest(&rotated) - reach).abs() < 0.01,
                            "rotating {n} zones should only mirror or turn the layout (half={half} dz={dz})"
                        );
                    }
                }
            }
        }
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
                    let inner_r = if n >= 2 {
                        size * DEFAULT_CENTER_DEADZONE
                    } else {
                        0.0
                    };
                    let layout = compute_icon_layout(
                        &dynamic_zones(n, rotate),
                        size,
                        inner_r,
                        DEFAULT_TRACKPAD_CORNER_RATIO,
                        1.0,
                    );
                    let mean_r =
                        layout.offsets.iter().map(|o| o[0].hypot(o[1])).sum::<f32>() / n as f32;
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
            70 rot  4: 64.00 69.76 59.92\n\
            70 rot  5: 50.81 55.38 64.78\n\
            70 rot  6: 49.30 53.73 63.91\n\
            70 rot  7: 32.46 35.38 56.77\n\
            70 rot  8: 24.89 27.13 55.71\n\
            70 rot  9: 26.41 28.79 56.76\n\
            70 rot 10: 27.18 29.63 56.85\n\
            70 rot 11: 22.35 24.36 56.77\n\
            70 rot 12: 22.74 24.79 55.41\n\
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
            85 rot  4: 64.00 69.76 71.17\n\
            85 rot  5: 56.00 61.04 74.02\n\
            85 rot  6: 50.00 54.50 70.50\n\
            85 rot  7: 40.12 43.74 68.94\n\
            85 rot  8: 30.23 32.95 67.64\n\
            85 rot  9: 32.07 34.96 68.92\n\
            85 rot 10: 32.30 35.21 69.03\n\
            85 rot 11: 27.14 29.58 68.94\n\
            85 rot 12: 27.62 30.10 67.28\n\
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
            110 rot  4: 77.00 83.93 89.47\n\
            110 rot  5: 68.20 74.34 92.02\n\
            110 rot  6: 61.60 67.14 88.86\n\
            110 rot  7: 53.01 57.78 89.22\n\
            110 rot  8: 39.79 43.37 87.54\n\
            110 rot  9: 41.80 45.56 89.19\n\
            110 rot 10: 41.80 45.56 89.33\n\
            110 rot 11: 35.35 38.53 89.21\n\
            110 rot 12: 36.04 39.28 87.07\n\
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
            160 rot  4: 112.00 122.08 128.54\n\
            160 rot  5: 99.20 108.13 132.22\n\
            160 rot  6: 89.60 97.66 129.25\n\
            160 rot  7: 78.77 85.86 129.77\n\
            160 rot  8: 59.55 64.91 127.33\n\
            160 rot  9: 60.80 66.27 129.73\n\
            160 rot 10: 60.80 66.27 129.94\n\
            160 rot 11: 53.09 57.87 129.76\n\
            160 rot 12: 54.09 58.96 126.65\n\
            160 rot 13: 45.35 49.43 129.77\n\
            160 rot 14: 46.17 50.32 129.77\n";
        assert_eq!(icon_layout_table(), golden);
    }
}
