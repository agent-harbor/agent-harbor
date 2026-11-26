// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The indicator plots' geometry as SVG path data for Slint's `Path`
//! (specs/Fleet-Balance/Fleet-Summary.md § Charts): step lines for counts,
//! monotone curves for rates, a gap in the data a gap in the line (never a
//! bridged segment), and rules on whole pixels. Slint has no dash pattern,
//! so a dashed line is emitted as a run of separate segments.
//!
//! The geometry is in the plot's own logical pixels: the path's viewbox is
//! the plot's size, so a stroke width is in logical pixels too.

use std::fmt::Write as _;

/// The plot box and the value range it shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotFrame {
    pub width: f32,
    pub height: f32,
    /// A dashed line's on and off lengths (`FleetPopupStyle.plot-dash`).
    pub dash: (f32, f32),
    /// A tick's length (`FleetPopupStyle.plot-tick`).
    pub tick: f32,
    pub from_ms: i64,
    pub to_ms: i64,
    /// The value at the top edge; higher values are drawn at the top.
    pub top: f64,
}

impl PlotFrame {
    /// Keeps a stroke inside the box: the line's centre never touches an edge.
    const INSET: f32 = 1.0;

    fn x(&self, t: i64) -> f32 {
        let span = (self.to_ms - self.from_ms).max(1) as f32;
        ((t - self.from_ms) as f32 / span * self.width).clamp(0.0, self.width)
    }

    fn y(&self, v: f64) -> f32 {
        let share = if self.top > 0.0 {
            (v / self.top).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let usable = self.height - 2.0 * Self::INSET;
        Self::INSET + usable * (1.0 - share)
    }

    /// A rule's y on a whole pixel's centre, so a 1 px line stays crisp.
    pub fn rule_y(&self, v: f64) -> f32 {
        self.y(v).floor() + 0.5
    }

    /// The series as runs of points, split at gaps and at stretches longer
    /// than `max_gap_ms` without a sample.
    fn runs(&self, points: &[(i64, Option<f64>)], max_gap_ms: i64) -> Vec<Vec<(f32, f32)>> {
        let mut runs: Vec<Vec<(f32, f32)>> = Vec::new();
        let mut current: Vec<(f32, f32)> = Vec::new();
        let mut last_t: Option<i64> = None;
        for &(t, v) in points {
            if t < self.from_ms || t > self.to_ms {
                continue;
            }
            let broken = last_t.is_some_and(|last| t - last > max_gap_ms);
            match v {
                Some(v) if !broken => current.push((self.x(t), self.y(v))),
                Some(v) => {
                    runs.push(std::mem::take(&mut current));
                    current.push((self.x(t), self.y(v)));
                }
                None => runs.push(std::mem::take(&mut current)),
            }
            last_t = Some(t);
        }
        runs.push(current);
        runs.retain(|run| !run.is_empty());
        runs
    }
}

fn move_to(out: &mut String, (x, y): (f32, f32)) {
    let _ = write!(out, "M {x:.2} {y:.2} ");
}

fn line_to(out: &mut String, (x, y): (f32, f32)) {
    let _ = write!(out, "L {x:.2} {y:.2} ");
}

/// A run of one point is drawn as a short tick, so a lone sample is visible.
fn lone(out: &mut String, (x, y): (f32, f32)) {
    move_to(out, (x - 1.0, y));
    line_to(out, (x + 1.0, y));
}

/// A straight polyline through each run.
pub fn polyline(frame: &PlotFrame, points: &[(i64, Option<f64>)], max_gap_ms: i64) -> String {
    let mut out = String::new();
    for run in frame.runs(points, max_gap_ms) {
        emit_polyline(&mut out, &run);
    }
    out.trim_end().to_owned()
}

fn emit_polyline(out: &mut String, run: &[(f32, f32)]) {
    if run.len() == 1 {
        lone(out, run[0]);
        return;
    }
    move_to(out, run[0]);
    for &point in &run[1..] {
        line_to(out, point);
    }
}

/// A step line: each value holds until the next sample (counts).
pub fn step_points(
    frame: &PlotFrame,
    points: &[(i64, Option<f64>)],
    max_gap_ms: i64,
) -> Vec<Vec<(f32, f32)>> {
    frame
        .runs(points, max_gap_ms)
        .into_iter()
        .map(|run| {
            let mut stepped = Vec::with_capacity(run.len() * 2);
            for (index, &(x, y)) in run.iter().enumerate() {
                if index > 0 {
                    let (_, prev_y) = run[index - 1];
                    stepped.push((x, prev_y));
                }
                stepped.push((x, y));
            }
            stepped
        })
        .collect()
}

pub fn step_line(frame: &PlotFrame, points: &[(i64, Option<f64>)], max_gap_ms: i64) -> String {
    let mut out = String::new();
    for run in step_points(frame, points, max_gap_ms) {
        emit_polyline(&mut out, &run);
    }
    out.trim_end().to_owned()
}

/// The same runs as separate dash segments (Slint has no dash pattern).
pub fn dashed_runs(runs: &[Vec<(f32, f32)>], dash: (f32, f32)) -> String {
    let mut out = String::new();
    for run in runs {
        if run.len() == 1 {
            lone(&mut out, run[0]);
            continue;
        }
        // Walk the run, toggling between drawing and skipping every `on` or
        // `off` length of path travelled.
        let mut drawing = true;
        let mut left = dash.0;
        let mut pen_down = false;
        for pair in run.windows(2) {
            let (mut x0, mut y0) = pair[0];
            let (x1, y1) = pair[1];
            let mut length = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
            while length > 0.0 {
                let step = left.min(length);
                let ratio = step / length;
                let (nx, ny) = (x0 + (x1 - x0) * ratio, y0 + (y1 - y0) * ratio);
                if drawing {
                    if !pen_down {
                        move_to(&mut out, (x0, y0));
                        pen_down = true;
                    }
                    line_to(&mut out, (nx, ny));
                }
                (x0, y0) = (nx, ny);
                length -= step;
                left -= step;
                if left <= f32::EPSILON {
                    drawing = !drawing;
                    pen_down = false;
                    left = if drawing { dash.0 } else { dash.1 };
                }
            }
        }
    }
    out.trim_end().to_owned()
}

pub fn dashed_step_line(
    frame: &PlotFrame,
    points: &[(i64, Option<f64>)],
    max_gap_ms: i64,
) -> String {
    dashed_runs(&step_points(frame, points, max_gap_ms), frame.dash)
}

pub fn dashed_polyline(
    frame: &PlotFrame,
    points: &[(i64, Option<f64>)],
    max_gap_ms: i64,
) -> String {
    dashed_runs(&frame.runs(points, max_gap_ms), frame.dash)
}

/// A horizontal rule at `value` across the whole plot, on a whole pixel.
pub fn rule(frame: &PlotFrame, value: f64, dashed: bool) -> String {
    let y = frame.rule_y(value);
    let run = vec![vec![(0.0, y), (frame.width, y)]];
    if dashed {
        dashed_runs(&run, frame.dash)
    } else {
        let mut out = String::new();
        emit_polyline(&mut out, &run[0]);
        out.trim_end().to_owned()
    }
}

/// A monotone cubic through each run (Fritsch–Carlson: no overshoot, so a
/// rate never dips below zero or peaks above its samples), for rates.
/// https://en.wikipedia.org/wiki/Monotone_cubic_interpolation
pub fn monotone(frame: &PlotFrame, points: &[(i64, Option<f64>)], max_gap_ms: i64) -> String {
    let mut out = String::new();
    for run in frame.runs(points, max_gap_ms) {
        if run.len() < 3 {
            emit_polyline(&mut out, &run);
            continue;
        }
        let n = run.len();
        let slopes: Vec<f32> = run
            .windows(2)
            .map(|w| {
                let dx = w[1].0 - w[0].0;
                if dx.abs() < f32::EPSILON {
                    0.0
                } else {
                    (w[1].1 - w[0].1) / dx
                }
            })
            .collect();
        let mut tangents = vec![0.0f32; n];
        tangents[0] = slopes[0];
        tangents[n - 1] = slopes[n - 2];
        for i in 1..n - 1 {
            let (a, b) = (slopes[i - 1], slopes[i]);
            tangents[i] = if a * b <= 0.0 { 0.0 } else { (a + b) / 2.0 };
        }
        for i in 0..n - 1 {
            let s = slopes[i];
            if s.abs() < f32::EPSILON {
                tangents[i] = 0.0;
                tangents[i + 1] = 0.0;
                continue;
            }
            let (a, b) = (tangents[i] / s, tangents[i + 1] / s);
            let h = a * a + b * b;
            if h > 9.0 {
                let k = 3.0 / h.sqrt();
                tangents[i] = k * a * s;
                tangents[i + 1] = k * b * s;
            }
        }
        move_to(&mut out, run[0]);
        for i in 0..n - 1 {
            let (x0, y0) = run[i];
            let (x1, y1) = run[i + 1];
            let dx = (x1 - x0) / 3.0;
            let _ = write!(
                out,
                "C {:.2} {:.2} {:.2} {:.2} {x1:.2} {y1:.2} ",
                x0 + dx,
                y0 + tangents[i] * dx,
                x1 - dx,
                y1 - tangents[i + 1] * dx
            );
        }
    }
    out.trim_end().to_owned()
}

/// Upright ticks along the top where a series leaves the plot above it (the
/// CPU's highest load above the scale, Fleet-Summary.md § The tile).
pub fn ticks_above(frame: &PlotFrame, points: &[(i64, Option<f64>)]) -> String {
    let mut out = String::new();
    for &(t, v) in points {
        if t < frame.from_ms || t > frame.to_ms {
            continue;
        }
        if v.is_some_and(|v| v > frame.top) {
            let x = frame.x(t).floor() + 0.5;
            move_to(&mut out, (x, 0.0));
            line_to(&mut out, (x, frame.tick));
        }
    }
    out.trim_end().to_owned()
}
