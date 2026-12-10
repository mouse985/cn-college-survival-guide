//! 帧模型。
//!
//! 编解码内核统一使用 I420（Y/U/V 三平面，8bit，4:2:0）。
//! 外部输入（BGRA、NV12）在 `color` 模块做一次转换；解码输出同样转回
//! 目标格式。这样预测、变换、熵编码只需要面对一种内存布局。
//!
//! 尺寸会补齐到 16 的倍数（宏块边界），补边像素由边缘复制生成。
//! 这样每个宏块都是完整的 16x16 / 8x8，边缘处理不会散落在预测代码里。
//! 可见区域尺寸单独保存，PSNR/输出时裁剪。

use crate::error::{CodecError, Result};
use crate::sys::mem::AlignedBuffer;
use crate::MB_SIZE;

const ALIGN: usize = 64;

#[inline]
fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}

/// 外部像素格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 三平面 4:2:0，8bit。
    I420,
    /// Y 平面 + UV 交错平面，8bit。
    Nv12,
    /// 桌面捕获常见的 BGRA 8bit。
    Bgra8,
    /// 10bit 4:2:0（HDR）。v1 明确不支持，返回 `Unsupported`。
    P010,
}

/// 单个平面。
#[derive(Debug)]
pub struct Plane {
    buf: AlignedBuffer,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

impl Plane {
    pub fn new(width: usize, height: usize) -> Self {
        let stride = align_up(width.max(1), ALIGN);
        let buf = AlignedBuffer::zeroed(stride * height.max(1), ALIGN);
        Self {
            buf,
            width,
            height,
            stride,
        }
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        self.buf.as_slice()
    }

    #[inline]
    pub fn data_mut(&mut self) -> &mut [u8] {
        self.buf.as_mut_slice()
    }

    #[inline]
    pub fn at(&self, x: usize, y: usize) -> u8 {
        self.buf.as_slice()[y * self.stride + x]
    }

    #[inline]
    pub fn set(&mut self, x: usize, y: usize, v: u8) {
        self.buf.as_mut_slice()[y * self.stride + x] = v;
    }

    #[inline]
    pub fn row(&self, y: usize) -> &[u8] {
        let off = y * self.stride;
        &self.buf.as_slice()[off..off + self.width]
    }

    #[inline]
    pub fn row_mut(&mut self, y: usize) -> &mut [u8] {
        let off = y * self.stride;
        &mut self.buf.as_mut_slice()[off..off + self.width]
    }

    /// 从 (x, y) 开始的 `len` 个像素。
    #[inline]
    pub fn span(&self, x: usize, y: usize, len: usize) -> &[u8] {
        let off = y * self.stride + x;
        &self.buf.as_slice()[off..off + len]
    }

    /// 把可见区域之外的补边像素用边缘复制填满。
    pub fn replicate_padding(&mut self, visible_w: usize, visible_h: usize) {
        debug_assert!(visible_w <= self.width && visible_h <= self.height);
        if visible_w == 0 || visible_h == 0 {
            return;
        }
        let stride = self.stride;
        let d = self.buf.as_mut_slice();
        // 1) 底部：复制最后一行可见像素到所有补边行
        if visible_h < self.height {
            let src_off = (visible_h - 1) * stride;
            for y in visible_h..self.height {
                let dst_off = y * stride;
                d.copy_within(src_off..src_off + visible_w, dst_off);
            }
        }
        // 2) 右侧：每一行把最后一列可见像素向右复制
        if visible_w < self.width {
            for y in 0..self.height {
                let base = y * stride;
                let v = d[base + visible_w - 1];
                for x in visible_w..self.width {
                    d[base + x] = v;
                }
            }
        }
    }
}

impl Clone for Plane {
    fn clone(&self) -> Self {
        let mut p = Plane::new(self.width, self.height);
        p.data_mut().copy_from_slice(self.data());
        p
    }
}

/// 一帧 I420。
#[derive(Debug)]
pub struct Frame {
    /// 可见宽度（输入图的真实宽度）。
    pub visible_width: usize,
    /// 可见高度。
    pub visible_height: usize,
    /// 补齐到 16 倍数后的亮度宽度。
    pub width: usize,
    /// 补齐到 16 倍数后的亮度高度。
    pub height: usize,
    pub y: Plane,
    pub u: Plane,
    pub v: Plane,
}

impl Frame {
    pub fn new(visible_width: usize, visible_height: usize) -> Result<Self> {
        if visible_width == 0 || visible_height == 0 {
            return Err(CodecError::InvalidArgument("frame size is zero".into()));
        }
        if visible_width % 2 != 0 || visible_height % 2 != 0 {
            return Err(CodecError::InvalidArgument(
                "4:2:0 requires even width/height".into(),
            ));
        }
        if visible_width > 65_534 || visible_height > 65_534 {
            return Err(CodecError::InvalidArgument(
                "frame dimensions exceed u16 packet field".into(),
            ));
        }
        // 上限略高于 4K（3840x2160 = 8.29M）。防止损坏码流用超大尺寸
        // 触发 OOM；8K 属于后续版本再放宽的能力。
        const MAX_PIXELS: usize = 12_000_000;
        if visible_width
            .checked_mul(visible_height)
            .map_or(true, |p| p > MAX_PIXELS)
        {
            return Err(CodecError::InvalidArgument(
                "frame pixel count exceeds codec limit".into(),
            ));
        }
        let width = align_up(visible_width.max(MB_SIZE), MB_SIZE);
        let height = align_up(visible_height.max(MB_SIZE), MB_SIZE);
        Ok(Self {
            visible_width,
            visible_height,
            width,
            height,
            y: Plane::new(width, height),
            u: Plane::new(width / 2, height / 2),
            v: Plane::new(width / 2, height / 2),
        })
    }

    #[inline]
    pub fn mb_cols(&self) -> usize {
        self.width / MB_SIZE
    }

    #[inline]
    pub fn mb_rows(&self) -> usize {
        self.height / MB_SIZE
    }

    /// 可见区域补边（转换完外部像素后必须调用）。
    pub fn replicate_padding(&mut self) {
        self.y
            .replicate_padding(self.visible_width, self.visible_height);
        self.u
            .replicate_padding(self.visible_width / 2, self.visible_height / 2);
        self.v
            .replicate_padding(self.visible_width / 2, self.visible_height / 2);
    }

    /// 把 `src` 的一个宏块复制到本帧。用于脏区域编码中「未变化块」。
    pub fn copy_mb_from(&mut self, src: &Frame, mb_x: usize, mb_y: usize) {
        let bx = mb_x * MB_SIZE;
        let by = mb_y * MB_SIZE;
        {
            let src_stride = src.y.stride;
            let dst_stride = self.y.stride;
            let s = src.y.data();
            let d = self.y.data_mut();
            for r in 0..MB_SIZE {
                let so = (by + r) * src_stride + bx;
                let dof = (by + r) * dst_stride + bx;
                d[dof..dof + MB_SIZE].copy_from_slice(&s[so..so + MB_SIZE]);
            }
        }
        let cw = MB_SIZE / 2;
        let cbx = bx / 2;
        let cby = by / 2;
        for (dst, srcp) in [(&mut self.u, &src.u), (&mut self.v, &src.v)] {
            let src_stride = srcp.stride;
            let dst_stride = dst.stride;
            let s = srcp.data();
            let d = dst.data_mut();
            for r in 0..cw {
                let so = (cby + r) * src_stride + cbx;
                let dof = (cby + r) * dst_stride + cbx;
                d[dof..dof + cw].copy_from_slice(&s[so..so + cw]);
            }
        }
    }

    /// 瓦片编码前，把瓦片首行上方的一行从参考帧复制过来。
    ///
    /// 这样瓦片首行的帧内预测仍有确定的上方上下文，而不同瓦片之间
    /// 不需要等待彼此重建。解码端执行同一步骤，保证逐位一致。
    pub fn copy_row_above(&mut self, src: &Frame, start_mb_y: usize) {
        if start_mb_y == 0 {
            return;
        }
        let y = start_mb_y * MB_SIZE - 1;
        {
            let s = src.y.row(y);
            let d = self.y.row_mut(y);
            d.copy_from_slice(s);
        }
        let cy = y / 2;
        {
            let s = src.u.row(cy);
            let d = self.u.row_mut(cy);
            d.copy_from_slice(s);
        }
        {
            let s = src.v.row(cy);
            let d = self.v.row_mut(cy);
            d.copy_from_slice(s);
        }
    }

    /// 把一个瓦片覆盖的宏块行从 `self` 复制到 `dst`。
    pub fn copy_tile_rows_to(&self, dst: &mut Frame, start_mb_y: usize, end_mb_y: usize) {
        let y0 = start_mb_y * MB_SIZE;
        let y1 = end_mb_y * MB_SIZE;
        for y in y0..y1 {
            dst.y.row_mut(y).copy_from_slice(self.y.row(y));
        }
        let c0 = start_mb_y * (MB_SIZE / 2);
        let c1 = end_mb_y * (MB_SIZE / 2);
        for y in c0..c1 {
            dst.u.row_mut(y).copy_from_slice(self.u.row(y));
            dst.v.row_mut(y).copy_from_slice(self.v.row(y));
        }
    }

    /// 深拷贝。
    pub fn deep_clone(&self) -> Self {
        Self {
            visible_width: self.visible_width,
            visible_height: self.visible_height,
            width: self.width,
            height: self.height,
            y: self.y.clone(),
            u: self.u.clone(),
            v: self.v.clone(),
        }
    }

    /// 校验两块帧的补齐尺寸是否一致。
    pub fn same_geometry(&self, other: &Frame) -> bool {
        self.width == other.width && self.height == other.height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_replicates_edges() {
        let mut f = Frame::new(18, 18).unwrap();
        for y in 0..18 {
            for x in 0..18 {
                f.y.set(x, y, (x + y) as u8);
            }
        }
        f.replicate_padding();
        assert_eq!(f.y.at(17, 17), 34);
        assert_eq!(f.y.at(20, 5), f.y.at(17, 5));
        assert_eq!(f.y.at(5, 25), f.y.at(5, 17));
    }
}
