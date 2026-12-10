//! 平台系统调用层：不依赖 libc crate，直接声明所需的最小 FFI。
//!
//! 这里只暴露编解码器真正需要的能力：
//! - 页对齐的大块内存（帧缓冲）分配 / 释放；
//! - 单调高精度时钟（时延统计）；
//! - CPU 并行度与 SIMD 能力探测。

pub mod cpu;
pub mod mem;
pub mod time;

#[cfg(not(any(windows, unix)))]
compile_error!(
    "qvcodec 只实现了 Windows / Unix（Linux/macOS/Android/iOS）平台的内存与计时系统调用"
);
