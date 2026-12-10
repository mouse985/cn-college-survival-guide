//! 自适应二进制区间编码器（LZMA 风格 range coder）。
//!
//! 为什么不用哈夫曼：区间编码没有「整数比特」的浪费，符号概率可以逐位
//! 自适应，特别适合屏幕内容这种局部统计差异极大的数据。
//!
//! 每个二进制上下文是一个 11bit 概率（0..2048），初始 1024（等概率）。
//! 每编/解一个 bit，按 `p += (2048 - p) >> 5`（bit=0）或
//! `p -= p >> 5`（bit=1）向真实分布滑动。这个更新规则与 LZMA 相同，
//! 收敛速度适中，编解码两侧完全确定。
//!
//! 码流尾部：编码器 flush 后额外补 4 个 0 字节，保证解码端在最后一两个
//! 符号归一化时不会越界；损坏码流则由 `next_byte` 返回错误。

use crate::error::{CodecError, Result};

/// 概率初始值。
pub const PROB_INIT: u16 = 1024;
/// 概率上限（不含）。
pub const PROB_MAX: u16 = 2048;

/// 区间编码器。
pub struct RangeEncoder {
    low: u64,
    range: u32,
    cache: u8,
    cache_size: u64,
    out: Vec<u8>,
}

impl Default for RangeEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl RangeEncoder {
    pub fn new() -> Self {
        Self {
            low: 0,
            range: u32::MAX,
            cache: 0,
            cache_size: 1,
            out: Vec::new(),
        }
    }

    /// 预分配输出容量。每个瓦片每帧都新建一个编码器，预分配能避免
    /// 反复 realloc 在多线程下争抢堆锁。
    pub fn with_capacity(cap: usize) -> Self {
        let mut s = Self::new();
        s.out.reserve(cap);
        s
    }

    /// 编码一个 bit。`prob` 是「bit=0」的概率（11bit）。
    #[inline]
    pub fn encode_bit(&mut self, bit: u8, prob: &mut u16) {
        debug_assert!(*prob > 0 && *prob < PROB_MAX);
        let bound = (self.range >> 11) * (*prob as u32);
        if bit == 0 {
            self.range = bound;
            *prob += (PROB_MAX - *prob) >> 5;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *prob -= *prob >> 5;
        }
        while self.range < (1 << 24) {
            self.range <<= 8;
            self.shift_low();
        }
    }

    #[inline]
    fn shift_low(&mut self) {
        if (self.low as u32) < 0xFF00_0000u32 || (self.low >> 32) != 0 {
            let carry = (self.low >> 32) as u8;
            let mut temp = self.cache;
            loop {
                self.out.push(temp.wrapping_add(carry));
                temp = 0xFF;
                self.cache_size -= 1;
                if self.cache_size == 0 {
                    break;
                }
            }
            self.cache = ((self.low >> 24) & 0xFF) as u8;
        }
        self.cache_size += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }

    /// 结束编码，返回完整载荷。
    pub fn finish(mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift_low();
        }
        // 解码端归一化可能比编码端多读 1~4 字节；补零避免误报截断。
        self.out.extend_from_slice(&[0u8; 4]);
        self.out
    }

    #[inline]
    pub fn bytes_written(&self) -> usize {
        self.out.len()
    }
}

/// 区间解码器。
pub struct RangeDecoder<'a> {
    code: u32,
    range: u32,
    buf: &'a [u8],
    pos: usize,
}

impl<'a> RangeDecoder<'a> {
    pub fn new(buf: &'a [u8]) -> Result<Self> {
        if buf.len() < 5 {
            return Err(CodecError::InvalidPacket("range coder init truncated"));
        }
        let mut code = 0u32;
        for &b in &buf[..5] {
            code = (code << 8) | b as u32;
        }
        Ok(Self {
            code,
            range: u32::MAX,
            buf,
            pos: 5,
        })
    }

    #[inline]
    fn next_byte(&mut self) -> Result<u8> {
        if self.pos >= self.buf.len() {
            return Err(CodecError::InvalidPacket("range coder ran past payload"));
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    /// 解码一个 bit。`prob` 必须与编码端同上下文同步更新。
    #[inline]
    pub fn decode_bit(&mut self, prob: &mut u16) -> Result<u8> {
        let bound = (self.range >> 11) * (*prob as u32);
        let bit;
        if self.code < bound {
            self.range = bound;
            *prob += (PROB_MAX - *prob) >> 5;
            bit = 0;
        } else {
            self.code -= bound;
            self.range -= bound;
            *prob -= *prob >> 5;
            bit = 1;
        }
        while self.range < (1 << 24) {
            self.range <<= 8;
            self.code = (self.code << 8) | self.next_byte()? as u32;
        }
        Ok(bit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(state: &mut u64) -> u32 {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*state >> 33) as u32
    }

    #[test]
    fn roundtrip_random_bits() {
        let mut state = 0x1234_5678_9abc_def0u64;
        let n = 20_000usize;
        let mut bits = Vec::with_capacity(n);
        let mut probs = vec![PROB_INIT; 8];
        let mut enc = RangeEncoder::new();
        for i in 0..n {
            let ctx = i % 8;
            let bit = (lcg(&mut state) & 1) as u8;
            bits.push((ctx, bit));
            enc.encode_bit(bit, &mut probs[ctx]);
        }
        let buf = enc.finish();
        let mut dec_probs = vec![PROB_INIT; 8];
        let mut dec = RangeDecoder::new(&buf).unwrap();
        for (ctx, expect) in bits {
            let got = dec.decode_bit(&mut dec_probs[ctx]).unwrap();
            assert_eq!(got, expect);
        }
    }

    #[test]
    fn truncated_payload_errors() {
        let mut enc = RangeEncoder::new();
        let mut p = PROB_INIT;
        for _ in 0..1000 {
            enc.encode_bit(1, &mut p);
        }
        let buf = enc.finish();
        let short = &buf[..6];
        let mut dec = RangeDecoder::new(short).unwrap();
        let mut q = PROB_INIT;
        let mut err = false;
        for _ in 0..100_000 {
            if dec.decode_bit(&mut q).is_err() {
                err = true;
                break;
            }
        }
        assert!(err, "decoder should detect truncation");
    }
}
