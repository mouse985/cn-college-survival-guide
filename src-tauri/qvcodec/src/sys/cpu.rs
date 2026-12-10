//! CPU 能力探测。
//!
//! 只做两件事：并行度（线程池规模）与 x86 SIMD 能力（SAD/DCT 走哪条路径）。
//! 不使用第三方 `num_cpus` / `raw-cpuid`。

/// 可用的逻辑线程数。
pub fn available_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// 是否支持 AVX2（仅 x86/x86_64 有意义）。
pub fn has_avx2() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        is_x86_feature_detected!("avx2")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

/// 是否支持 SSE4.1（部分像素内核的加速路径）。
pub fn has_sse41() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        is_x86_feature_detected!("sse4.1")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

/// AArch64 上是否有 NEON（v1 暂未写 NEON 内核，保留探测）。
pub fn has_neon() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        true
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        false
    }
}
