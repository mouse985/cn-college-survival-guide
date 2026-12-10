//! 瓦片布局。
//!
//! 低延迟编码里，帧内并行最实用的粒度是水平瓦片（tile band）：
//! - 每个瓦片拥有独立的预测边界、独立的区间编码器和概率模型；
//! - 瓦片之间没有重建依赖，可以直接分配给不同线程；
//! - 只牺牲瓦片首行的上方预测上下文，压缩率损失很小。
//!
//! 瓦片行数按宏块行分配，尽量均分，保证每个瓦片至少 1 行。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileLayout {
    pub count: usize,
    pub mb_rows: usize,
    base_rows: usize,
    remainder: usize,
}

impl TileLayout {
    /// `requested` 为期望瓦片数；会被裁剪到 `1..=mb_rows`。
    pub fn new(mb_rows: usize, requested: usize) -> Self {
        let mb_rows = mb_rows.max(1);
        let count = requested.clamp(1, mb_rows);
        let base_rows = mb_rows / count;
        let remainder = mb_rows % count;
        Self {
            count,
            mb_rows,
            base_rows,
            remainder,
        }
    }

    /// 第 `index` 个瓦片覆盖的宏块行范围 `[start, end)`。
    pub fn range(&self, index: usize) -> (usize, usize) {
        debug_assert!(index < self.count);
        let start = index * self.base_rows + index.min(self.remainder);
        let len = self.base_rows + usize::from(index < self.remainder);
        (start, start + len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_cover_all_rows_exactly() {
        for mb_rows in 1..=70usize {
            for requested in 1..=12usize {
                let l = TileLayout::new(mb_rows, requested);
                assert_eq!(l.count, requested.min(mb_rows));
                let mut covered = 0;
                let mut prev_end = 0;
                for i in 0..l.count {
                    let (s, e) = l.range(i);
                    assert_eq!(s, prev_end);
                    assert!(e > s, "empty tile {i} for rows={mb_rows} req={requested}");
                    covered += e - s;
                    prev_end = e;
                }
                assert_eq!(covered, mb_rows);
            }
        }
    }
}
