//! ∏：两竖 + 顶横，运行时生成线段。

use super::{Metrics, Stroke};

pub fn strokes() -> Vec<Stroke> {
    let bottom = 0.02;
    let top = 0.84;
    let left = 0.10;
    let right = 0.62;
    vec![
        Stroke {
            points: vec![(left, bottom), (left, top)],
            width: 0.060,
            taper: 0.28,
        },
        Stroke {
            points: vec![(right, bottom), (right, top)],
            width: 0.060,
            taper: 0.28,
        },
        Stroke {
            points: vec![(left - 0.04, top), (right + 0.04, top)],
            width: 0.060,
            taper: 0.30,
        },
    ]
}

pub fn metrics() -> Metrics {
    Metrics {
        advance: 0.72,
        height: 0.84,
        depth: 0.02,
    }
}
