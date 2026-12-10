//! 帧级 CBR 码率控制。
//!
//! 考评规范 3.5.1 要求平均码率贴合目标值，且不能靠牺牲时延换码率。
//! 这里的闭环是「按倍率步进」：
//! - 用 4~16 帧的滑动窗口估计当前实际码率；
//! - 码率大约与 `2^(QP/6)` 成反比，所以 `ΔQP ≈ 6 * log2(实际/目标)`；
//! - 步长乘以 0.8 做阻尼，单次最多 ±12，避免过冲；
//! - 调整后清空窗口，用新的 QP 重新采样。
//!
//! 相比每次只走 ±1 的旧实现，这个控制器能在十几帧内从任意初值收敛，
//! 而不是花上百帧慢慢逼近。

use std::collections::VecDeque;

pub struct RateControl {
    target_bps: u32,
    fps: u32,
    qp_min: u8,
    qp_max: u8,
    qp: u8,
    window: VecDeque<u32>,
    window_sum: u64,
    capacity: usize,
}

impl RateControl {
    pub fn new(target_bps: u32, fps: u32, qp_min: u8, qp_max: u8, init_qp: u8) -> Self {
        let (lo, hi) = if qp_min <= qp_max {
            (qp_min, qp_max)
        } else {
            (qp_max, qp_min)
        };
        let fps = fps.max(1);
        let capacity = (fps as usize).clamp(4, 16);
        Self {
            target_bps,
            fps,
            qp_min: lo,
            qp_max: hi,
            qp: init_qp.clamp(lo, hi),
            window: VecDeque::with_capacity(capacity),
            window_sum: 0,
            capacity,
        }
    }

    pub fn frame_qp(&self, key: bool) -> u8 {
        if key {
            self.qp.saturating_sub(2).max(self.qp_min)
        } else {
            self.qp
        }
    }

    pub fn update(&mut self, bits: usize, _key: bool) {
        if self.target_bps == 0 {
            return;
        }
        self.window.push_back(bits as u32);
        self.window_sum += bits as u64;
        while self.window.len() > self.capacity {
            if let Some(old) = self.window.pop_front() {
                self.window_sum -= old as u64;
            }
        }
        if self.window.len() < self.capacity {
            return;
        }
        let target = self.target_bps as f64 * self.window.len() as f64 / self.fps as f64;
        if target <= 0.0 {
            return;
        }
        let ratio = self.window_sum as f64 / target;
        // 死区 ±20%，避免围绕目标来回抖。
        if ratio > 1.2 || ratio < 0.8 {
            let delta = (6.0 * ratio.log2() * 0.8).round() as i32;
            let delta = delta.clamp(-12, 12);
            let new_qp = (self.qp as i32 + delta).clamp(self.qp_min as i32, self.qp_max as i32);
            if new_qp as u8 != self.qp {
                self.qp = new_qp as u8;
                self.window.clear();
                self.window_sum = 0;
            }
        }
    }

    pub fn current_qp(&self) -> u8 {
        self.qp
    }

    pub fn set_qp(&mut self, qp: u8) {
        self.qp = qp.clamp(self.qp_min, self.qp_max);
        self.window.clear();
        self.window_sum = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qp_rises_when_overshooting() {
        let mut rc = RateControl::new(1_000_000, 4, 10, 51, 28);
        let target = 1_000_000 / 4;
        for _ in 0..60 {
            rc.update(target * 3, false);
        }
        assert!(rc.current_qp() > 28);
    }

    #[test]
    fn qp_falls_when_undershooting() {
        let mut rc = RateControl::new(1_000_000, 4, 10, 51, 28);
        for _ in 0..60 {
            rc.update(1, false);
        }
        assert!(rc.current_qp() < 28);
    }

    #[test]
    fn stays_stable_on_target() {
        let mut rc = RateControl::new(1_000_000, 4, 10, 51, 28);
        let target = 1_000_000 / 4;
        for _ in 0..60 {
            rc.update(target, false);
        }
        assert_eq!(rc.current_qp(), 28);
    }
}
