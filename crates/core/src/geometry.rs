//! The rounded-square pad outline: ray distances, boundary points, clamping and sector
//! sampling, in normalized pad coordinates.

/// Default Steam Controller 2 ("Triton") rounded-square trackpad corner radius as a fraction
/// of full pad side length (`0.0` = sharp square, `0.5` = circle).
pub const DEFAULT_TRACKPAD_CORNER_RATIO: f32 = 0.18;

/// Exact distance from the center `(0, 0)` to the perimeter of the normalized `[-1, 1] x [-1, 1]`
/// rounded-square trackpad along screen-space clockwise ray `angle_deg` (`0 deg` = North).
///
/// `corner_ratio` is the corner radius as a fraction of full side length (`0.0..=0.5`).
#[cfg(test)]
pub fn ray_rounded_square_distance(angle_deg: f32, corner_ratio: f32) -> f32 {
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    ray_distance_along(sin, cos, corner_ratio)
}

/// Exact distance from `(0, 0)` to the `[-1, 1] x [-1, 1]` rounded-square perimeter along the unit
/// direction `(dx, dy)`; only the magnitudes matter, since the shape is symmetric about both axes.
pub(crate) fn ray_distance_along(dx: f32, dy: f32, corner_ratio: f32) -> f32 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zones::resolve_zone;
    use crate::zones::tests::touch;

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
        let d_before =
            ray_rounded_square_distance(tangent_deg - 0.01, DEFAULT_TRACKPAD_CORNER_RATIO);
        let d_after =
            ray_rounded_square_distance(tangent_deg + 0.01, DEFAULT_TRACKPAD_CORNER_RATIO);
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
}
