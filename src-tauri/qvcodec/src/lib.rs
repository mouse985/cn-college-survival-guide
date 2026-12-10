//! QVCodec —— 青签自研、零第三方依赖的低延迟屏幕/游戏视频编解码器。
//!
//! 设计目标来自《自研视频编解码器考评规范》的 RDL 三元约束：
//! 码率（Rate）、失真（Distortion）、时延（Latency）同时受约束。
//!
//! 整体结构（哑铃形：输入口 → 单一编解码内核 → 输出口）：
//!
//! ```text
//! 捕获帧(BGRA/NV12) ──► color::Frame(I420) ──► Encoder
//!                                               ├─ 脏块检测（办公场景）
//!                                               ├─ 帧内预测（4 种方向）
//!                                               ├─ 帧间运动估计/补偿（游戏场景）
//!                                               ├─ 4x4 整数 DCT + 量化
//!                                               ├─ 自适应二进制区间编码
//!                                               └─ CBR 码率控制
//!                                     │
//!                                     ▼
//!                              QVC1 码流包（含 CRC32）
//!                                     │
//!                                     ▼
//! 渲染/上传 ◄── color::Frame(I420) ◄── Decoder
//! ```
//!
//! 关键约束：
//! - 本 crate 不依赖任何第三方库；系统调用通过 `sys` 层手写 FFI。
//! - 编码器与解码器的预测、变换、量化必须逐位一致，否则重建帧会漂移。
//! - 任何非法码流都返回 `CodecError`，不允许 panic。
//!
//! 当前版本（v1）只接受 8bit 4:2:0 输入（NV12 / I420 / BGRA）。P010/HDR
//! 属于下一阶段专项，未实现时明确返回 `Unsupported`，不做静默降级。

pub mod bitstream;
pub mod coding;
pub mod color;
pub mod decoder;
pub mod dirty;
pub mod encoder;
pub mod entropy;
pub mod error;
pub mod frame;
pub mod me;
pub mod metrics;
pub mod predict;
pub mod rc;
pub mod simd;
pub mod sys;
pub mod tile;
pub mod transform;

pub use decoder::{DecodeInfo, Decoder};
pub use encoder::{EncodeStats, EncodedFrame, Encoder, EncoderConfig, SceneMode};
pub use error::{CodecError, Result};
pub use frame::{Frame, PixelFormat, Plane};

/// 码流魔数，写在每个包的头部。
pub const CODEC_MAGIC: [u8; 4] = *b"QVC1";
/// 码流版本。修改语法时必须递增。
/// v2：增加瓦片数量字段与每瓦片长度表。
pub const CODEC_VERSION: u8 = 2;
/// 编码块固定为 16x16 宏块（亮度），色度为 8x8。
pub const MB_SIZE: usize = 16;
/// 变换块固定为 4x4。
pub const TB_SIZE: usize = 4;
