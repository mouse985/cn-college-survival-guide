//! √：起笔短横下探、回锋到顶点、再抬到右上角并拖出顶梁，一条折线运行时生成。
//!
//! 坐标按光栅字库里的 u221A.png 实测反推：锚点 158px = 1em，
//! 墨迹 x 34..173 / y 39..152，换算后宽 0.868em、高 0.715em，
//! 底点落在基线上方 0.038em，整体横向居中。

use super::{Metrics, Stroke};

pub fn strokes() -> Vec<Stroke> {
    vec![Stroke {
        points: vec![
            (-0.434, 0.335), // 左端起笔
            (-0.168, 0.038), // 折到底点
            (0.028, 0.715),  // 长斜笔到顶
            (0.434, 0.715),  // 顶梁向右拖出
        ],
        width: 0.058,
        taper: 0.28,
    }]
}

pub fn metrics() -> Metrics {
    Metrics {
        advance: 0.90,
        height: 0.72,
        depth: 0.00,
    }
}
