//! 脏区域检测（办公桌面专项）。
//!
//! 办公场景（IDE 滚动、打字、鼠标拖选）每帧只有少量宏块变化。把未变化
//! 宏块完全跳过编码，可以同时拿到考评规范 3.4.2 的 CPU 增益与码率增益。
//!
//! 判定方法：对每个 16x16 亮度块与上一帧重建值求 SAD，超过阈值即认为脏。
//! 阈值以「绝对差之和」为单位，默认 512，约等于每像素平均差 2。
//! 高速游戏/视频场景由编码器根据脏块比例自动关闭脏检测。
//!
//! 传输：脏块位图用游程编码（run-length + LEB128）压进帧头，未编码块
//! 由解码器从参考帧整块复制。

use crate::error::{CodecError, Result};
use crate::frame::Plane;
use crate::simd;
use crate::MB_SIZE;

/// 宏块级脏位图。
pub struct DirtyMap {
    pub mb_cols: usize,
    pub mb_rows: usize,
    bits: Vec<bool>,
}

impl DirtyMap {
    pub fn new(mb_cols: usize, mb_rows: usize) -> Self {
        Self {
            mb_cols,
            mb_rows,
            bits: vec![false; mb_cols * mb_rows],
        }
    }

    pub fn all_dirty(mb_cols: usize, mb_rows: usize) -> Self {
        Self {
            mb_cols,
            mb_rows,
            bits: vec![true; mb_cols * mb_rows],
        }
    }

    #[inline]
    pub fn is_dirty(&self, x: usize, y: usize) -> bool {
        self.bits[y * self.mb_cols + x]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, v: bool) {
        self.bits[y * self.mb_cols + x] = v;
    }

    pub fn count(&self) -> usize {
        self.bits.iter().filter(|&&b| b).count()
    }

    pub fn total(&self) -> usize {
        self.bits.len()
    }

    pub fn ratio(&self) -> f64 {
        if self.bits.is_empty() {
            0.0
        } else {
            self.count() as f64 / self.bits.len() as f64
        }
    }
}

/// 对比当前源帧与参考帧，生成脏位图。
pub fn detect(cur: &Plane, prev: &Plane, mb_cols: usize, mb_rows: usize, threshold: u32) -> DirtyMap {
    let mut map = DirtyMap::new(mb_cols, mb_rows);
    for by in 0..mb_rows {
        for bx in 0..mb_cols {
            let so = by * MB_SIZE * cur.stride + bx * MB_SIZE;
            let ro = by * MB_SIZE * prev.stride + bx * MB_SIZE;
            let sad = simd::sad(
                &cur.data()[so..],
                cur.stride,
                &prev.data()[ro..],
                prev.stride,
                MB_SIZE,
                MB_SIZE,
            );
            map.set(bx, by, sad > threshold);
        }
    }
    map
}

fn put_varint(out: &mut Vec<u8>, mut v: usize) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn get_varint(data: &[u8], pos: &mut usize) -> Result<usize> {
    let mut v = 0usize;
    let mut shift = 0u32;
    loop {
        if *pos >= data.len() {
            return Err(CodecError::InvalidPacket("dirty rle truncated"));
        }
        let b = data[*pos];
        *pos += 1;
        if shift >= usize::BITS {
            return Err(CodecError::InvalidPacket("dirty rle varint overflow"));
        }
        v |= ((b & 0x7F) as usize) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
    }
    Ok(v)
}

/// 游程编码，起始游程值为 `false`（干净）。
pub fn encode_rle(map: &DirtyMap, out: &mut Vec<u8>) {
    out.clear();
    let mut value = false;
    let mut run = 0usize;
    for &b in &map.bits {
        if b == value {
            run += 1;
        } else {
            put_varint(out, run);
            value = b;
            run = 1;
        }
    }
    put_varint(out, run);
}

/// 解码游程位图。任何长度不一致都视为损坏码流。
pub fn decode_rle(data: &[u8], mb_cols: usize, mb_rows: usize) -> Result<DirtyMap> {
    let total = mb_cols
        .checked_mul(mb_rows)
        .ok_or(CodecError::InvalidPacket("dirty map size overflow"))?;
    let mut map = DirtyMap::new(mb_cols, mb_rows);
    let mut pos = 0usize;
    let mut idx = 0usize;
    let mut value = false;
    while idx < total {
        let run = get_varint(data, &mut pos)?;
        if run == 0 {
            // 只有一个合法的零长度游程：最开始的「干净」前缀为 0。
            if idx == 0 && !value {
                value = true;
                continue;
            }
            return Err(CodecError::InvalidPacket("dirty rle zero run"));
        }
        if idx + run > total {
            return Err(CodecError::InvalidPacket("dirty rle run exceeds map"));
        }
        if value {
            for i in idx..idx + run {
                map.bits[i] = true;
            }
        }
        idx += run;
        value = !value;
    }
    if pos != data.len() {
        return Err(CodecError::InvalidPacket("dirty rle trailing bytes"));
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rle_roundtrip() {
        let mut m = DirtyMap::new(7, 5);
        m.set(0, 0, true);
        m.set(6, 4, true);
        m.set(3, 2, true);
        let mut buf = Vec::new();
        encode_rle(&m, &mut buf);
        let d = decode_rle(&buf, 7, 5).unwrap();
        for y in 0..5 {
            for x in 0..7 {
                assert_eq!(m.is_dirty(x, y), d.is_dirty(x, y));
            }
        }
    }

    #[test]
    fn detect_only_moving_block() {
        let mut a = Plane::new(64, 64);
        let mut b = Plane::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                a.set(x, y, 120);
                b.set(x, y, 120);
            }
        }
        // 只改动第二个宏块
        for y in 16..32 {
            for x in 16..32 {
                b.set(x, y, 30);
            }
        }
        let map = detect(&b, &a, 4, 4, 512);
        assert!(map.is_dirty(1, 1));
        assert_eq!(map.count(), 1);
    }
}
