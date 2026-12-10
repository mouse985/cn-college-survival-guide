//! 单调高精度时钟。
//!
//! 考评规范要求单帧编码/解码耗时统计到 P50/P95/P99，分辨率 4K 时单帧
//! 预算只有几毫秒，所以必须用 OS 的高精度单调计数器：
//! - Windows: `QueryPerformanceCounter`
//! - Unix: `clock_gettime(CLOCK_MONOTONIC)`
//!
//! 不使用 `std::time::Instant` 是为了在 `sys` 层留下可替换、可审计的
//! 系统调用入口，也避免 Instant 在不同平台内部实现差异带来的困惑。

/// 返回自开机以来的单调纳秒数。
#[inline]
pub fn now_ns() -> u64 {
    imp::now_ns()
}

/// 轻量计时器。
pub struct Stopwatch {
    start_ns: u64,
}

impl Stopwatch {
    #[inline]
    pub fn start() -> Self {
        Self {
            start_ns: now_ns(),
        }
    }

    #[inline]
    pub fn elapsed_ns(&self) -> u64 {
        now_ns().saturating_sub(self.start_ns)
    }

    #[inline]
    pub fn elapsed_ms(&self) -> f64 {
        self.elapsed_ns() as f64 / 1_000_000.0
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};

    unsafe extern "system" {
        fn QueryPerformanceCounter(out: *mut i64) -> i32;
        fn QueryPerformanceFrequency(out: *mut i64) -> i32;
    }

    static FREQ: AtomicU64 = AtomicU64::new(0);

    pub fn now_ns() -> u64 {
        let mut freq = FREQ.load(Ordering::Relaxed);
        if freq == 0 {
            let mut f: i64 = 0;
            unsafe {
                QueryPerformanceFrequency(&mut f);
            }
            freq = f.max(1) as u64;
            FREQ.store(freq, Ordering::Relaxed);
        }
        let mut c: i64 = 0;
        unsafe {
            QueryPerformanceCounter(&mut c);
        }
        ((c as u128 * 1_000_000_000u128) / freq as u128) as u64
    }
}

#[cfg(unix)]
mod imp {
    #[repr(C)]
    struct Timespec {
        #[cfg(target_pointer_width = "64")]
        tv_sec: i64,
        #[cfg(target_pointer_width = "32")]
        tv_sec: i32,
        #[cfg(target_pointer_width = "64")]
        tv_nsec: i64,
        #[cfg(target_pointer_width = "32")]
        tv_nsec: i32,
    }

    // Linux/Android: CLOCK_MONOTONIC = 1；Apple 系: = 6；BSD: = 4。
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const CLOCK_MONOTONIC: i32 = 1;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    const CLOCK_MONOTONIC: i32 = 6;
    #[cfg(any(
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    const CLOCK_MONOTONIC: i32 = 4;

    unsafe extern "C" {
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
    }

    pub fn now_ns() -> u64 {
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let rc = unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
        if rc != 0 {
            // 单调时钟在正常系统上不会失败；失败说明运行环境异常，
            // 这里返回 0 会让耗时变成饱和差值，但不会 panic。
            return 0;
        }
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64)
    }
}

/// 进程内只计算一次的机器信息，用于评测报告。
pub fn host_info() -> String {
    format!(
        "{} {} / {} 逻辑核心 / AVX2={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::sys::cpu::available_threads(),
        crate::sys::cpu::has_avx2()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_clock_moves_forward() {
        let a = now_ns();
        let mut spin = 0u64;
        for i in 0..100_000 {
            spin = spin.wrapping_add(i);
        }
        let b = now_ns();
        assert!(b >= a, "clock went backwards: {a} -> {b} ({spin})");
    }
}
