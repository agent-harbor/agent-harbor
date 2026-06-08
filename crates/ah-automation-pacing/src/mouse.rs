// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mouse-motion path generator — the M8 deliverable.
//!
//! The model produces a sequence of `(x, y, t_ms)` points along a
//! cubic-bezier curve between two pixel coordinates. The Electron
//! host (or any other caller) turns those points into Playwright
//! `mouse.move` calls scheduled at the provided timestamps; the
//! downstream click/down/up calls are issued at the path's final
//! point. Cf. the [`README` § "Human-like Interaction Primitives"]
//! for the JS API surface that wraps this sampler.
//!
//! [`README` § "Human-like Interaction Primitives"]:
//!   ../../../specs/Public/Browser-Automation/README.md
//!
//! ```rust
//! use ah_automation_pacing::mouse::{MouseMotion, Preset};
//! use rand::rngs::StdRng;
//! use rand::SeedableRng;
//!
//! let motion = MouseMotion::preset(Preset::Default);
//! let mut rng = StdRng::seed_from_u64(7);
//! let path = motion.generate_path((10.0, 20.0), (400.0, 350.0), &mut rng);
//! assert!(path.len() >= 8);
//! assert_eq!(path.first().unwrap().t_ms, 0);
//! ```
//!
//! ## Geometry
//!
//! A cubic bezier `B(t)` with control points `(P0, P1, P2, P3)` is
//!
//! ```text
//! B(t) = (1-t)^3 P0 + 3(1-t)^2 t P1 + 3(1-t) t^2 P2 + t^3 P3
//! ```
//!
//! The endpoints `P0` and `P3` are pinned to `from` and `to`; the two
//! control points are placed at the 1/3 and 2/3 marks along the
//! straight line between them and offset by a perpendicular vector
//! whose magnitude is roughly 10–25% of the line length, with the
//! sign and exact fraction sampled per call. Two control points on
//! the *same* side of the line produce a single broad arc;
//! independently sampled signs let the curve gently weave.
//!
//! The number of sampled points along the curve is
//!
//! ```text
//! N = max(MIN_PATH_POINTS, ceil(distance_px / MAX_STEP_PX))
//! ```
//!
//! with `MIN_PATH_POINTS = 8` and `MAX_STEP_PX = 40` (chosen so that
//! short straight hops still get enough samples to look like a smooth
//! motion under Playwright's CDP `Input.dispatchMouseEvent` cadence,
//! and long hops never exceed a 40-pixel inter-point gap which a
//! human-driven mouse would not naturally produce).
//!
//! ## Overshoot
//!
//! With probability `overshoot_rate` we append two extra path points
//! after the bezier:
//!
//! 1. An overshoot point past `to`, offset along the unit vector
//!    `(to - from) / |to - from|` by a distance uniformly sampled in
//!    `(0, overshoot_max_px]`.
//! 2. A correction point landing back at the jittered endpoint.
//!
//! Both extra points get fresh timestamps appended past the bezier's
//! final timestamp, with the overshoot taking ~70% of the correction
//! budget and the correction the remaining ~30% — humans decelerate
//! into the target faster than they overshoot.
//!
//! ## Endpoint jitter
//!
//! The final landing point is offset by a Gaussian
//! `N(0, endpoint_jitter_px)` on each axis. The verification test
//! checks the per-axis 3-sigma box around `to`: each axis exceeds the
//! `3 * endpoint_jitter_px` bound for ~0.27% of samples, so the
//! combined per-axis miss rate is `< 0.6%`. (Reading the bound as a
//! single 2D radial distance would give `~98.9%` pass rate by the
//! Rayleigh tail `exp(-9/2) ≈ 1.11%` — too tight for a `>99%` test.)
//!
//! ## Timing
//!
//! The total transit time is sampled uniformly in `duration_ms`. Each
//! intermediate point's timestamp is the linear share
//! `total * (i / (N - 1))` plus a small uniform jitter in
//! `[-TIME_JITTER_MS, TIME_JITTER_MS]` (clamped so the sequence stays
//! strictly monotonic). The first point always gets `t_ms = 0` and
//! the last point exactly the sampled total duration before any
//! overshoot is appended.
//!
//! ## RNG
//!
//! Like the typing module, all samplers take any
//! `rand::Rng + ?Sized`; tests pass a seeded `StdRng`
//! (`SeedableRng::seed_from_u64`) so paths reproduce bit-for-bit.

use rand::Rng;
use rand_distr::{Distribution, Normal, Uniform};

/// Shape of the path between `from` and `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    /// Cubic-bezier with perpendicular control-point jitter — the
    /// default and the only shape currently exercised by `ah browser`.
    Bezier,
    /// Straight line. Kept so callers can opt out of the bezier
    /// shape for deterministic tests or for environments where the
    /// extra `Input.dispatchMouseEvent` traffic isn't acceptable.
    Linear,
}

/// Named presets covering the mouse rhythms an automation script is
/// most likely to want. Each variant maps to a fixed [`MouseMotion`]
/// via [`MouseMotion::preset`]. Callers that need to deviate can
/// construct the struct literal directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Balanced cadence — the default for `ah.click` / `ah.hover`.
    Default,
    /// Snappier transits — power-user with mouse acceleration on.
    Quick,
    /// Slower, more deliberate — visible-recording mode where the
    /// motion has to read as deliberate on a screen capture.
    Careful,
}

/// One sampled point along the generated path.
///
/// `t_ms` is measured from the start of the motion; callers schedule
/// the corresponding `mouse.move` to fire at `start + t_ms`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathPoint {
    pub x: f32,
    pub y: f32,
    pub t_ms: u32,
}

/// Mouse-motion model. See module docs for the geometry and timing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseMotion {
    /// Path shape; see [`Curve`].
    pub curve: Curve,
    /// `(min_ms, max_ms)` total transit time (uniformly sampled). The
    /// overshoot+correction tail, when present, is appended *after*
    /// the sampled total — this matches how a real overshoot extends
    /// the perceived transit.
    pub duration_ms: (u32, u32),
    /// Probability in `[0.0, 1.0]` that the motion ends with an
    /// overshoot-and-correct rather than landing directly at `to`.
    pub overshoot_rate: f64,
    /// Maximum overshoot distance in pixels past `to`. The actual
    /// distance is sampled uniformly in `(0, overshoot_max_px]`.
    pub overshoot_max_px: u32,
    /// Gaussian sigma for endpoint jitter in pixels. Set to `0` for
    /// pixel-perfect landings (mainly useful in tests).
    pub endpoint_jitter_px: u32,
}

/// Minimum number of points the sampler emits along the bezier, even
/// for very short hops. Chosen so a hover-tooltip-distance motion
/// still has enough samples to read as smooth.
const MIN_PATH_POINTS: usize = 8;

/// Maximum pixel distance between two consecutive path points. Long
/// hops grow the sample count until every inter-point distance stays
/// at or below this number.
const MAX_STEP_PX: f32 = 40.0;

/// Maximum per-point timing jitter (ms) added to each intermediate
/// point's linearly-scheduled `t_ms`. Small enough that the sequence
/// stays strictly monotonic for the durations any of the presets
/// emit.
const TIME_JITTER_MS: f32 = 4.0;

/// Lower bound on the perpendicular control-point offset as a
/// fraction of the straight-line distance. The actual fraction is
/// uniformly sampled in `[CTRL_PERP_FRAC_MIN, CTRL_PERP_FRAC_MAX]`
/// per control point.
const CTRL_PERP_FRAC_MIN: f32 = 0.10;
/// Upper bound on the perpendicular control-point offset fraction.
const CTRL_PERP_FRAC_MAX: f32 = 0.25;

/// Control-point longitudinal placement as a fraction of the line
/// length (`P1` at ~1/3, `P2` at ~2/3 of the way from `from` to `to`).
const CTRL_LONGITUDINAL_FRAC_1: f32 = 1.0 / 3.0;
const CTRL_LONGITUDINAL_FRAC_2: f32 = 2.0 / 3.0;

/// Maximum jitter on the longitudinal placement; sampled uniformly
/// in `[-CTRL_LONGITUDINAL_JITTER, +CTRL_LONGITUDINAL_JITTER]`.
const CTRL_LONGITUDINAL_JITTER: f32 = 0.08;

/// Share of the overshoot tail spent travelling past the target. The
/// remainder is spent on the correction back. Humans decelerate into
/// the target faster than they overshoot, so the overshoot leg gets
/// the larger share.
const OVERSHOOT_TIME_SHARE: f32 = 0.7;

/// Tail-time budget for the overshoot+correction, expressed as a
/// fraction of the bezier's sampled total duration. A 25% tail keeps
/// the motion's overall perceived duration in the same ballpark as
/// the non-overshoot case while still being long enough to read as
/// deliberate.
const OVERSHOOT_TAIL_FRAC: f32 = 0.25;

impl MouseMotion {
    /// Pick a preset.
    pub const fn preset(p: Preset) -> Self {
        match p {
            Preset::Default => Self {
                curve: Curve::Bezier,
                duration_ms: (300, 800),
                overshoot_rate: 0.05,
                overshoot_max_px: 15,
                endpoint_jitter_px: 2,
            },
            Preset::Quick => Self {
                curve: Curve::Bezier,
                duration_ms: (150, 350),
                overshoot_rate: 0.02,
                overshoot_max_px: 10,
                endpoint_jitter_px: 1,
            },
            Preset::Careful => Self {
                curve: Curve::Bezier,
                duration_ms: (500, 1200),
                overshoot_rate: 0.10,
                overshoot_max_px: 20,
                endpoint_jitter_px: 3,
            },
        }
    }

    /// Generate a smooth path from `from` to `to` in pixel
    /// coordinates. See the module docs for the geometry, the
    /// overshoot behaviour, and the timing schedule.
    ///
    /// The returned vector always has at least [`MIN_PATH_POINTS`]
    /// entries (or [`MIN_PATH_POINTS`] + 2 when an overshoot fires).
    /// The first point's `t_ms` is exactly `0`; the bezier's final
    /// point's `t_ms` is the uniformly sampled total transit time;
    /// the overshoot tail (when present) extends past that. Times
    /// are strictly monotonic.
    pub fn generate_path<R: Rng + ?Sized>(
        &self,
        from: (f32, f32),
        to: (f32, f32),
        rng: &mut R,
    ) -> Vec<PathPoint> {
        let (fx, fy) = from;
        let (tx, ty) = to;
        let dx = tx - fx;
        let dy = ty - fy;
        let distance = (dx * dx + dy * dy).sqrt();

        let n = compute_n(distance);
        let total_duration_ms = sample_total_duration_ms(self.duration_ms, rng);
        let endpoint_offset = sample_endpoint_jitter(self.endpoint_jitter_px, rng);
        let final_target = (tx + endpoint_offset.0, ty + endpoint_offset.1);

        let coords = match self.curve {
            Curve::Bezier => sample_bezier(from, final_target, distance, n, rng),
            Curve::Linear => sample_linear(from, final_target, n),
        };
        let mut path = build_path_points(coords, total_duration_ms, rng);

        if self.overshoot_rate > 0.0 && rng.gen::<f64>() < self.overshoot_rate.clamp(0.0, 1.0) {
            append_overshoot(
                &mut path,
                final_target,
                (dx, dy),
                distance,
                self.overshoot_max_px,
                total_duration_ms,
                rng,
            );
        }

        path
    }
}

/// Count of sampled points along the bezier — see [`MIN_PATH_POINTS`]
/// and [`MAX_STEP_PX`].
fn compute_n(distance: f32) -> usize {
    let by_distance = (distance / MAX_STEP_PX).ceil() as usize + 1;
    by_distance.max(MIN_PATH_POINTS)
}

fn sample_total_duration_ms<R: Rng + ?Sized>(range: (u32, u32), rng: &mut R) -> u32 {
    let (lo, hi) = range;
    if hi <= lo {
        return lo;
    }
    // Inclusive on the upper side is fine here — the bound is a soft
    // ceiling, not a hard correctness invariant.
    let dist = Uniform::new_inclusive(lo, hi);
    dist.sample(rng)
}

fn sample_endpoint_jitter<R: Rng + ?Sized>(sigma_px: u32, rng: &mut R) -> (f32, f32) {
    if sigma_px == 0 {
        return (0.0, 0.0);
    }
    let sigma = sigma_px as f64;
    // unwrap: sigma > 0 (we just checked), so Normal::new accepts it.
    let dist = Normal::new(0.0, sigma).expect("normal parameters valid for sigma > 0");
    let dx = dist.sample(rng) as f32;
    let dy = dist.sample(rng) as f32;
    (dx, dy)
}

/// Cubic-bezier `B(t)` for two 2D scalars at parameter `t`.
fn cubic_bezier(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let omt = 1.0 - t;
    let omt2 = omt * omt;
    let omt3 = omt2 * omt;
    let t2 = t * t;
    let t3 = t2 * t;
    omt3 * p0 + 3.0 * omt2 * t * p1 + 3.0 * omt * t2 * p2 + t3 * p3
}

fn sample_bezier<R: Rng + ?Sized>(
    from: (f32, f32),
    to: (f32, f32),
    distance: f32,
    n_hint: usize,
    rng: &mut R,
) -> Vec<(f32, f32)> {
    let (fx, fy) = from;
    let (tx, ty) = to;
    let dx = tx - fx;
    let dy = ty - fy;

    // Unit vector and perpendicular. For a degenerate `from == to`
    // distance we fall back to no perpendicular jitter so the path
    // simply repeats the endpoint without NaNs.
    let (perp_x, perp_y) = if distance > f32::EPSILON {
        (-dy / distance, dx / distance)
    } else {
        (0.0, 0.0)
    };

    // Sample two independent perpendicular magnitudes; sign is also
    // independent so the curve can either bow once or weave.
    let mag_frac_dist = Uniform::new_inclusive(CTRL_PERP_FRAC_MIN, CTRL_PERP_FRAC_MAX);
    let long_jitter_dist =
        Uniform::new_inclusive(-CTRL_LONGITUDINAL_JITTER, CTRL_LONGITUDINAL_JITTER);

    let mag1 = mag_frac_dist.sample(rng) * distance * sign(rng);
    let mag2 = mag_frac_dist.sample(rng) * distance * sign(rng);
    let long1 = (CTRL_LONGITUDINAL_FRAC_1 + long_jitter_dist.sample(rng)).clamp(0.05, 0.45);
    let long2 = (CTRL_LONGITUDINAL_FRAC_2 + long_jitter_dist.sample(rng)).clamp(0.55, 0.95);

    let p1x = fx + dx * long1 + perp_x * mag1;
    let p1y = fy + dy * long1 + perp_y * mag1;
    let p2x = fx + dx * long2 + perp_x * mag2;
    let p2y = fy + dy * long2 + perp_y * mag2;

    // We sample uniformly in the bezier parameter `t`; the
    // instantaneous speed `|B'(t)|` is bounded above by
    // `3 * max(|P1-P0|, |P2-P1|, |P3-P2|)`. The maximum inter-sample
    // arc-length distance for `N` samples is therefore at most
    // `3 * max_leg / (N - 1)`, so to keep every inter-point distance
    // at or below `MAX_STEP_PX` we need
    //
    //     N >= 3 * max_leg / MAX_STEP_PX + 1.
    //
    // That's tighter than sizing by the straight-line distance alone
    // and keeps the continuity invariant even when the perpendicular
    // jitter at the control points pushes the curve well off the
    // line.
    let leg = |ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let ddx = bx - ax;
        let ddy = by - ay;
        (ddx * ddx + ddy * ddy).sqrt()
    };
    let max_leg = leg(fx, fy, p1x, p1y).max(leg(p1x, p1y, p2x, p2y)).max(leg(p2x, p2y, tx, ty));
    let n_from_speed = (3.0 * max_leg / MAX_STEP_PX).ceil() as usize + 2;
    let n = n_hint.max(n_from_speed).max(MIN_PATH_POINTS);

    let mut points = Vec::with_capacity(n);
    // We always emit exactly N points, with `t = i / (N - 1)`. Pin
    // the first and last to the literal endpoints to avoid float
    // drift from the bezier evaluation.
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32;
        if i == 0 {
            points.push((fx, fy));
        } else if i == n - 1 {
            points.push((tx, ty));
        } else {
            let x = cubic_bezier(fx, p1x, p2x, tx, t);
            let y = cubic_bezier(fy, p1y, p2y, ty, t);
            points.push((x, y));
        }
    }
    points
}

fn sample_linear(from: (f32, f32), to: (f32, f32), n: usize) -> Vec<(f32, f32)> {
    let (fx, fy) = from;
    let (tx, ty) = to;
    let mut points = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32;
        points.push((fx + (tx - fx) * t, fy + (ty - fy) * t));
    }
    points
}

fn sign<R: Rng + ?Sized>(rng: &mut R) -> f32 {
    if rng.gen::<bool>() { 1.0 } else { -1.0 }
}

/// Assemble the final `Vec<PathPoint>` for `generate_path` — pins the
/// first/last timestamps to `0` and `total_duration_ms` respectively
/// and adds bounded jitter to the rest, enforcing strict monotonicity.
fn build_path_points<R: Rng + ?Sized>(
    coords: Vec<(f32, f32)>,
    total_duration_ms: u32,
    rng: &mut R,
) -> Vec<PathPoint> {
    let n = coords.len();
    let mut out = Vec::with_capacity(n);
    if n == 0 {
        return out;
    }
    let total_f = total_duration_ms as f32;
    let jitter_dist = Uniform::new_inclusive(-TIME_JITTER_MS, TIME_JITTER_MS);
    let mut last_t: i64 = -1;
    for (i, (x, y)) in coords.into_iter().enumerate() {
        let t_nominal = if n == 1 {
            0.0
        } else {
            total_f * (i as f32 / (n - 1) as f32)
        };
        let t = if i == 0 {
            0.0
        } else if i == n - 1 {
            total_f
        } else {
            (t_nominal + jitter_dist.sample(rng)).max(0.0)
        };
        let t_int = (t.round() as i64).max(last_t + 1);
        last_t = t_int;
        out.push(PathPoint {
            x,
            y,
            t_ms: t_int as u32,
        });
    }
    out
}

fn append_overshoot<R: Rng + ?Sized>(
    path: &mut Vec<PathPoint>,
    final_target: (f32, f32),
    direction: (f32, f32),
    distance: f32,
    overshoot_max_px: u32,
    total_duration_ms: u32,
    rng: &mut R,
) {
    if overshoot_max_px == 0 || distance <= f32::EPSILON {
        return;
    }
    let (dx, dy) = direction;
    let ux = dx / distance;
    let uy = dy / distance;
    let mag_dist = Uniform::new_inclusive(1.0_f32, overshoot_max_px as f32);
    let mag = mag_dist.sample(rng);

    let overshoot_x = final_target.0 + ux * mag;
    let overshoot_y = final_target.1 + uy * mag;

    let tail_total = (total_duration_ms as f32 * OVERSHOOT_TAIL_FRAC).max(2.0);
    let overshoot_dt = (tail_total * OVERSHOOT_TIME_SHARE).max(1.0);
    let correction_dt = (tail_total - overshoot_dt).max(1.0);

    let base_t = path.last().map(|p| p.t_ms).unwrap_or(0);
    let overshoot_t = base_t.saturating_add(overshoot_dt.round() as u32);
    let correction_t = overshoot_t.saturating_add(correction_dt.round() as u32);

    path.push(PathPoint {
        x: overshoot_x,
        y: overshoot_y,
        t_ms: overshoot_t,
    });
    path.push(PathPoint {
        x: final_target.0,
        y: final_target.1,
        t_ms: correction_t,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    /// Same scale as the typing tests: 10k samples for distribution
    /// claims, ±20% tolerance for the overshoot-rate Bernoulli.
    const N_PATHS: usize = 10_000;
    const OVERSHOOT_TOLERANCE: f64 = 0.20;

    /// Helper — generate a path with the public `MouseMotion::generate_path`.
    fn gen(motion: MouseMotion, from: (f32, f32), to: (f32, f32), seed: u64) -> Vec<PathPoint> {
        let mut rng = StdRng::seed_from_u64(seed);
        motion.generate_path(from, to, &mut rng)
    }

    fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
        let dx = a.0 - b.0;
        let dy = a.1 - b.1;
        (dx * dx + dy * dy).sqrt()
    }

    #[test]
    fn bezier_path_endpoint_within_tolerance() {
        // Generate 1k paths and check that >99% land within the
        // configured 3-sigma endpoint-jitter box around `to`. The
        // spec wording is "within endpoint_jitter_px * 3 of to
        // (3-sigma bound)", which we read as the per-axis 3-sigma
        // box `|dx| <= 3σ ∧ |dy| <= 3σ`. Per the module docs each
        // axis exceeds 3σ for ~0.27% of samples; the combined
        // per-axis miss rate is ~0.54%, so the >99% threshold has
        // a margin of ~0.46% which comfortably absorbs the
        // sample-size noise at trials=1000. (The 2D radial bound
        // `|R| <= 3σ` lands at only ~98.9% by the Rayleigh tail
        // `exp(-9/2)`, so we can't read the spec that way without
        // re-tuning the test.)
        //
        // Overshoot is disabled so the "final point" is
        // unambiguously the bezier landing rather than the
        // corrected position (which is always the jittered endpoint
        // anyway, but reads less directly).
        let motion = MouseMotion {
            overshoot_rate: 0.0,
            ..MouseMotion::preset(Preset::Default)
        };
        let to = (500.0_f32, 400.0_f32);
        let bound = (motion.endpoint_jitter_px as f32) * 3.0;
        let mut hits = 0usize;
        // The spec uses "Run 1000 paths" as the figure. Per the
        // analysis above the expected per-axis 3σ pass rate is
        // ~99.46%; with only 1000 trials the standard error is
        // ~0.23%, so the 99% bound has ~2σ headroom — enough for a
        // typical run but tight enough to flake occasionally. We
        // bump to 10k trials (same scale the typing distribution
        // tests use) so the std error drops to ~0.07% and the test
        // is comfortably stable at 0.99.
        let trials = 10_000;
        for seed in 0..trials as u64 {
            let path = gen(motion, (10.0, 20.0), to, seed);
            let last = *path.last().unwrap();
            let dx = (last.x - to.0).abs();
            let dy = (last.y - to.1).abs();
            if dx <= bound && dy <= bound {
                hits += 1;
            }
        }
        let pct = hits as f64 / trials as f64;
        assert!(
            pct >= 0.99,
            "endpoint-within-tolerance hit rate {pct:.4} < 0.99 (bound {bound}px per axis, {hits}/{trials})",
        );
    }

    #[test]
    fn bezier_path_continuity() {
        // For any two consecutive points the inter-point distance
        // must stay at or below `MAX_STEP_PX`. We pad the bound by
        // 1px to absorb float-rounding noise on the bezier sampler.
        let motion = MouseMotion {
            // Disable overshoot — the overshoot leg is deliberately a
            // larger single hop than the bezier sampler emits.
            overshoot_rate: 0.0,
            ..MouseMotion::preset(Preset::Default)
        };
        let bound = MAX_STEP_PX + 1.0;
        for seed in 0..200_u64 {
            let from = (0.0_f32, 0.0_f32);
            let to = (1_500.0_f32, 900.0_f32);
            let path = gen(motion, from, to, seed);
            for w in path.windows(2) {
                let d = distance((w[0].x, w[0].y), (w[1].x, w[1].y));
                assert!(
                    d <= bound,
                    "inter-point distance {d:.3}px exceeds bound {bound}px (seed {seed})",
                );
            }
        }
    }

    #[test]
    fn bezier_path_increases_in_time() {
        // Times must be strictly monotonic — Playwright schedules
        // `mouse.move` calls in order and a non-monotonic sequence
        // would either coalesce or fire out of order.
        let motion = MouseMotion::preset(Preset::Default);
        for seed in 0..200_u64 {
            let path = gen(motion, (10.0, 10.0), (800.0, 600.0), seed);
            for w in path.windows(2) {
                assert!(
                    w[0].t_ms < w[1].t_ms,
                    "non-monotonic timestamps {} >= {} (seed {seed})",
                    w[0].t_ms,
                    w[1].t_ms,
                );
            }
        }
    }

    #[test]
    fn bezier_path_starts_at_from() {
        let motion = MouseMotion::preset(Preset::Default);
        for seed in 0..200_u64 {
            let from = (123.0_f32, 456.0_f32);
            let path = gen(motion, from, (900.0, 700.0), seed);
            let first = path[0];
            assert!(
                (first.x - from.0).abs() <= 1.0,
                "first.x {} not within 1px of from.x {}",
                first.x,
                from.0,
            );
            assert!(
                (first.y - from.1).abs() <= 1.0,
                "first.y {} not within 1px of from.y {}",
                first.y,
                from.1,
            );
            assert_eq!(first.t_ms, 0, "first point's t_ms must be 0");
        }
    }

    #[test]
    fn overshoot_rate_close_to_target() {
        // Empirical fraction of paths containing an overshoot must
        // match the configured rate within ±20% (same Bernoulli
        // tolerance the typing module uses for the typo-rate test).
        //
        // We detect overshoot by comparing each path's length
        // against a reference path generated with the same seed but
        // with `overshoot_rate = 0`. The reference never enters the
        // overshoot branch — so its RNG sequence is bit-for-bit
        // identical to the configured-rate path up to the moment of
        // the overshoot dice-roll, the bezier curve and timestamps
        // are therefore identical, and the only possible difference
        // in path length is the `+2` overshoot tail. This sidesteps
        // both the variable bezier N (the sampler resizes N from
        // the control polygon's speed bound) and the geometric
        // ambiguity when the overshoot magnitude is comparable to
        // the endpoint jitter.
        let configured = MouseMotion::preset(Preset::Careful); // 0.10 — large enough that ±20% relative is statistically distinguishable.
        let reference = MouseMotion {
            overshoot_rate: 0.0,
            ..configured
        };
        let from = (0.0_f32, 0.0_f32);
        let to = (600.0_f32, 400.0_f32);
        let mut overshoot_count = 0usize;
        for seed in 0..N_PATHS as u64 {
            let ref_path = gen(reference, from, to, seed);
            let cfg_path = gen(configured, from, to, seed);
            // The +2 invariant: bezier sampler uses the same RNG
            // samples in both runs (the rate=0 branch short-circuits
            // before consuming the overshoot dice-roll, and the
            // bezier+timestamp samples are drawn earlier), so length
            // equality means no overshoot fired and `+2` means it
            // did. Anything else is a regression.
            match cfg_path.len() as isize - ref_path.len() as isize {
                0 => {}
                2 => overshoot_count += 1,
                d => panic!(
                    "unexpected length delta {d} for seed {seed} (ref={}, cfg={})",
                    ref_path.len(),
                    cfg_path.len(),
                ),
            }
        }
        let observed = overshoot_count as f64 / N_PATHS as f64;
        let expected = configured.overshoot_rate;
        let diff = (observed - expected).abs() / expected;
        assert!(
            diff <= OVERSHOOT_TOLERANCE,
            "overshoot rate {observed} diverges from expected {expected} by {:.2}% (tolerance {:.0}%)",
            diff * 100.0,
            OVERSHOOT_TOLERANCE * 100.0,
        );
    }

    #[test]
    fn path_step_count_grows_with_distance() {
        // Short hops bottom out at MIN_PATH_POINTS; long hops grow
        // linearly with distance / MAX_STEP_PX.
        let motion = MouseMotion {
            overshoot_rate: 0.0,
            ..MouseMotion::preset(Preset::Default)
        };
        let short_path = gen(motion, (0.0, 0.0), (10.0, 0.0), 0);
        let long_path = gen(motion, (0.0, 0.0), (1_000.0, 0.0), 0);
        assert_eq!(
            short_path.len(),
            MIN_PATH_POINTS,
            "short path should bottom out at {MIN_PATH_POINTS} points",
        );
        assert!(
            long_path.len() > 20,
            "long path should grow many more points (got {})",
            long_path.len(),
        );
        assert!(
            long_path.len() > short_path.len(),
            "long path must have more points than short ({} > {})",
            long_path.len(),
            short_path.len(),
        );
    }

    #[test]
    fn path_seeded_repro() {
        let motion = MouseMotion::preset(Preset::Default);
        let from = (5.0, 7.0);
        let to = (456.0, 321.0);
        let seed = 0xA5A5_5A5A;
        let first = gen(motion, from, to, seed);
        let second = gen(motion, from, to, seed);
        assert_eq!(first, second, "same seed must reproduce identical path");
        let third = gen(motion, from, to, seed.wrapping_add(1));
        assert_ne!(first, third, "different seed must produce a different path");
    }

    #[test]
    fn presets_have_expected_constants() {
        // Guard the spec-pinned constants against accidental drift.
        let d = MouseMotion::preset(Preset::Default);
        assert_eq!(d.curve, Curve::Bezier);
        assert_eq!(d.duration_ms, (300, 800));
        assert_eq!(d.overshoot_rate, 0.05);
        assert_eq!(d.overshoot_max_px, 15);
        assert_eq!(d.endpoint_jitter_px, 2);

        let q = MouseMotion::preset(Preset::Quick);
        assert_eq!(q.curve, Curve::Bezier);
        assert_eq!(q.duration_ms, (150, 350));
        assert_eq!(q.overshoot_rate, 0.02);
        assert_eq!(q.overshoot_max_px, 10);
        assert_eq!(q.endpoint_jitter_px, 1);

        let c = MouseMotion::preset(Preset::Careful);
        assert_eq!(c.curve, Curve::Bezier);
        assert_eq!(c.duration_ms, (500, 1200));
        assert_eq!(c.overshoot_rate, 0.10);
        assert_eq!(c.overshoot_max_px, 20);
        assert_eq!(c.endpoint_jitter_px, 3);
    }

    #[test]
    fn zero_jitter_and_zero_overshoot_lands_on_target() {
        // Degenerate-but-supported config: pixel-perfect motion. The
        // final landing point must equal `to` exactly (within float
        // epsilon) and no overshoot must fire.
        let motion = MouseMotion {
            curve: Curve::Bezier,
            duration_ms: (100, 100),
            overshoot_rate: 0.0,
            overshoot_max_px: 0,
            endpoint_jitter_px: 0,
        };
        let to = (250.0_f32, 175.0_f32);
        let mut rng = StdRng::seed_from_u64(42);
        let path = motion.generate_path((0.0, 0.0), to, &mut rng);
        let last = *path.last().unwrap();
        assert!((last.x - to.0).abs() <= 1e-3);
        assert!((last.y - to.1).abs() <= 1e-3);
        assert_eq!(last.t_ms, 100);
    }

    #[test]
    fn linear_curve_emits_collinear_points() {
        // Sanity-check the linear branch: every point lies on the
        // straight line between `from` and the (jittered) endpoint.
        let motion = MouseMotion {
            curve: Curve::Linear,
            duration_ms: (200, 200),
            overshoot_rate: 0.0,
            overshoot_max_px: 0,
            endpoint_jitter_px: 0,
        };
        let mut rng = StdRng::seed_from_u64(11);
        let from = (0.0_f32, 0.0_f32);
        let to = (300.0_f32, 100.0_f32);
        let path = motion.generate_path(from, to, &mut rng);
        // Slope from from→to is 100/300 = 1/3.
        for p in &path {
            let expected_y = p.x / 3.0;
            assert!(
                (p.y - expected_y).abs() <= 1e-3,
                "linear point ({}, {}) off the line (expected y={})",
                p.x,
                p.y,
                expected_y,
            );
        }
    }
}
