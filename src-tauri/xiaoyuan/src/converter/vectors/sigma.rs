//! Σ：按宽高参数算 Z 形折线。

use super::{Metrics, Stroke};

pub fn strokes() -> Vec<Stroke> {
    let top = 0.94;
    let mid = 0.48;
    let bottom = 0.02;
    let left = 0.10;
    let right = 0.90;
    vec![Stroke {
        points: vec![
            (right - 0.04, top),
            (left, top),
            ((left + right) * 0.5, mid),
            (left, bottom),
            (right, bottom),
        ],
        width: 0.065,
        taper: 0.30,
    }]
}

pub fn metrics() -> Metrics {
    Metrics {
        advance: 0.96,
        height: 0.94,
        depth: 0.02,
    }
}
