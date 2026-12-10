//! 颜色空间转换：BGRA / NV12 / I420 → 内部 I420。
//!
//! 转换公式采用 BT.709 有限范围（16~235 / 16~240），这是桌面显示器和
//! 视频编码器之间最常见的约定。所有计算用整数，避免浮点在跨平台上的
//! 细微差异。
//!
//! 4:2:0 色度：对 2x2 像素的 Cb/Cr 取平均后写入一个色度样本。

use crate::error::{CodecError, Result};
use crate::frame::Frame;

#[inline]
fn clamp_u8(v: i32, lo: i32, hi: i32) -> u8 {
    v.clamp(lo, hi) as u8
}

#[inline]
fn rgb_to_ycbcr(r: i32, g: i32, b: i32) -> (i32, i32, i32) {
    // Y' = 0.2126R + 0.7152G + 0.0722B（BT.709），再压到有限范围。
    let yf = (54 * r + 183 * g + 19 * b + 128) >> 8;
    let y_limited = ((219 * yf + 128) >> 8) + 16;
    // Cb/Cr 采用 BT.709 的 224 级色度范围。
    let cb = 128 + (((b - yf) * 121 + 128) >> 8);
    let cr = 128 + (((r - yf) * 143 + 128) >> 8);
    (y_limited, cb, cr)
}

/// BGRA8（Windows/macOS 捕获常见布局）转内部 I420 帧。
///
/// `src_stride` 是每行字节数（通常为 width * 4）。
pub fn frame_from_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    src_stride: usize,
) -> Result<Frame> {
    if width % 2 != 0 || height % 2 != 0 {
        return Err(CodecError::InvalidArgument(
            "BGRA->I420 requires even dimensions".into(),
        ));
    }
    let need = src_stride
        .checked_mul(height)
        .ok_or_else(|| CodecError::InvalidArgument("stride overflow".into()))?;
    if src.len() < need {
        return Err(CodecError::BufferTooSmall {
            need,
            got: src.len(),
        });
    }
    let mut f = Frame::new(width, height)?;

    for y in 0..height {
        let row = &src[y * src_stride..];
        for x in 0..width {
            let o = x * 4;
            let b = row[o] as i32;
            let g = row[o + 1] as i32;
            let r = row[o + 2] as i32;
            let (yy, _, _) = rgb_to_ycbcr(r, g, b);
            f.y.set(x, y, clamp_u8(yy, 16, 235));
        }
    }

    for cy in 0..height / 2 {
        for cx in 0..width / 2 {
            let mut cb_sum = 0i32;
            let mut cr_sum = 0i32;
            for dy in 0..2 {
                let row = &src[(cy * 2 + dy) * src_stride..];
                for dx in 0..2 {
                    let o = (cx * 2 + dx) * 4;
                    let b = row[o] as i32;
                    let g = row[o + 1] as i32;
                    let r = row[o + 2] as i32;
                    let (_, cb, cr) = rgb_to_ycbcr(r, g, b);
                    cb_sum += cb;
                    cr_sum += cr;
                }
            }
            f.u.set(cx, cy, clamp_u8((cb_sum + 2) >> 2, 16, 240));
            f.v.set(cx, cy, clamp_u8((cr_sum + 2) >> 2, 16, 240));
        }
    }

    f.replicate_padding();
    Ok(f)
}

/// NV12（Y + UV 交错）转内部 I420 帧。
pub fn frame_from_nv12(src: &[u8], width: usize, height: usize) -> Result<Frame> {
    frame_from_nv12_strided(src, width, height, width, width)
}

/// 带行跨度的 NV12 转换。
pub fn frame_from_nv12_strided(
    src: &[u8],
    width: usize,
    height: usize,
    y_stride: usize,
    uv_stride: usize,
) -> Result<Frame> {
    if width % 2 != 0 || height % 2 != 0 {
        return Err(CodecError::InvalidArgument(
            "NV12 requires even dimensions".into(),
        ));
    }
    let y_size = y_stride
        .checked_mul(height)
        .ok_or_else(|| CodecError::InvalidArgument("stride overflow".into()))?;
    let uv_size = uv_stride
        .checked_mul(height / 2)
        .ok_or_else(|| CodecError::InvalidArgument("stride overflow".into()))?;
    let need = y_size
        .checked_add(uv_size)
        .ok_or_else(|| CodecError::InvalidArgument("size overflow".into()))?;
    if src.len() < need {
        return Err(CodecError::BufferTooSmall {
            need,
            got: src.len(),
        });
    }
    let mut f = Frame::new(width, height)?;
    for y in 0..height {
        let s = &src[y * y_stride..y * y_stride + width];
        let d = f.y.row_mut(y);
        d[..width].copy_from_slice(s);
    }
    let uv_base = y_size;
    for cy in 0..height / 2 {
        let row = &src[uv_base + cy * uv_stride..];
        for cx in 0..width / 2 {
            f.u.set(cx, cy, row[cx * 2]);
            f.v.set(cx, cy, row[cx * 2 + 1]);
        }
    }
    f.replicate_padding();
    Ok(f)
}

/// 三平面 I420 转内部帧。
#[allow(clippy::too_many_arguments)]
pub fn frame_from_i420(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    width: usize,
    height: usize,
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
) -> Result<Frame> {
    if width % 2 != 0 || height % 2 != 0 {
        return Err(CodecError::InvalidArgument(
            "I420 requires even dimensions".into(),
        ));
    }
    let cw = width / 2;
    let ch = height / 2;
    let need_y = y_stride
        .checked_mul(height)
        .ok_or_else(|| CodecError::InvalidArgument("stride overflow".into()))?;
    let need_u = u_stride
        .checked_mul(ch)
        .ok_or_else(|| CodecError::InvalidArgument("stride overflow".into()))?;
    let need_v = v_stride
        .checked_mul(ch)
        .ok_or_else(|| CodecError::InvalidArgument("stride overflow".into()))?;
    if y_plane.len() < need_y {
        return Err(CodecError::BufferTooSmall {
            need: need_y,
            got: y_plane.len(),
        });
    }
    if u_plane.len() < need_u {
        return Err(CodecError::BufferTooSmall {
            need: need_u,
            got: u_plane.len(),
        });
    }
    if v_plane.len() < need_v {
        return Err(CodecError::BufferTooSmall {
            need: need_v,
            got: v_plane.len(),
        });
    }
    let mut f = Frame::new(width, height)?;
    for y in 0..height {
        let d = f.y.row_mut(y);
        d[..width].copy_from_slice(&y_plane[y * y_stride..y * y_stride + width]);
    }
    for cy in 0..ch {
        {
            let d = f.u.row_mut(cy);
            d[..cw].copy_from_slice(&u_plane[cy * u_stride..cy * u_stride + cw]);
        }
        {
            let d = f.v.row_mut(cy);
            d[..cw].copy_from_slice(&v_plane[cy * v_stride..cy * v_stride + cw]);
        }
    }
    f.replicate_padding();
    Ok(f)
}

/// 内部帧（可见区域）写回 NV12，供上传/渲染使用。
pub fn frame_to_nv12(frame: &Frame, out: &mut Vec<u8>) {
    let w = frame.visible_width;
    let h = frame.visible_height;
    out.clear();
    out.reserve(w * h * 3 / 2);
    for y in 0..h {
        out.extend_from_slice(&frame.y.row(y)[..w]);
    }
    for cy in 0..h / 2 {
        let u = frame.u.row(cy);
        let v = frame.v.row(cy);
        for cx in 0..w / 2 {
            out.push(u[cx]);
            out.push(v[cx]);
        }
    }
}

/// 内部帧（可见区域）写回 BGRA8，便于调试与 UI 预览。
pub fn frame_to_bgra(frame: &Frame, out: &mut Vec<u8>) {
    let w = frame.visible_width;
    let h = frame.visible_height;
    out.clear();
    out.reserve(w * h * 4);
    for y in 0..h {
        let yy = frame.y.row(y);
        let uu = frame.u.row(y / 2);
        let vv = frame.v.row(y / 2);
        for x in 0..w {
            let c = yy[x] as i32 - 16;
            let d = uu[x / 2] as i32 - 128;
            let e = vv[x / 2] as i32 - 128;
            let r = ((298 * c + 459 * e + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 55 * d - 136 * e + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 541 * d + 128) >> 8).clamp(0, 255) as u8;
            out.push(b);
            out.push(g);
            out.push(r);
            out.push(255);
        }
    }
}
