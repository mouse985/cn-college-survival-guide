//! ∫ / ∬ / ∭ / ∮：用参数曲线采样，不保存点表。

use std::f32::consts::PI;

use super::{Metrics, Stroke};

fn cubic(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), p3: (f32, f32), t: f32) -> (f32, f32) {
    let u = 1.0 - t;
    let x = u * u * u * p0.0
        + 3.0 * u * u * t * p1.0
        + 3.0 * u * t * t * p2.0
        + t * t * t * p3.0;
    let y = u * u * u * p0.1
        + 3.0 * u * u * t * p1.1
        + 3.0 * u * t * t * p2.1
        + t * t * t * p3.1;
    (x, y)
}

fn curve() -> Vec<(f32, f32)> {
    let p0 = (0.54, 1.00);
    let p1 = (0.28, 0.96);
    let p2 = (0.46, 0.02);
    let p3 = (0.07, -0.08);
    (0..=14)
        .map(|i| cubic(p0, p1, p2, p3, i as f32 / 14.0))
        .collect()
}

fn offset(points: &[(f32, f32)], dx: f32) -> Vec<(f32, f32)> {
    points.iter().map(|&(x, y)| (x + dx, y)).collect()
}

pub fn strokes(count: usize) -> Vec<Stroke> {
    let base = curve();
    (0..count)
        .map(|i| Stroke {
            points: offset(&base, i as f32 * 0.16),
            width: 0.060,
            taper: 0.30,
        })
        .collect()
}

fn loop_points() -> Vec<(f32, f32)> {
    let (cx, cy, rx, ry) = (0.40, 0.48, 0.105, 0.115);
    (0..=10)
        .map(|i| {
            let angle = 2.0 * PI * i as f32 / 10.0;
            (cx + rx * angle.cos(), cy + ry * angle.sin())
        })
        .collect()
}

pub fn closed() -> Vec<Stroke> {
    let mut strokes = strokes(1);
    strokes.push(Stroke {
        points: loop_points(),
        width: 0.052,
        taper: 0.25,
    });
    strokes
}

pub fn metrics(count: usize) -> Metrics {
    let advance = match count {
        1 => 0.56,
        2 => 0.72,
        3 => 0.88,
        _ => 0.58,
    };
    Metrics {
        advance,
        height: 1.00,
        depth: 0.10,
    }
}
