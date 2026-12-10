//! 屏幕画面捕获：GDI BitBlt 抓全屏一帧 → 缩放 ≤1280px → JPEG → data URL。
//!
//! 为什么用 GDI 而不是 DXGI Desktop Duplication：主控切段时只需要「此刻的
//! 一帧」，BitBlt 一次几毫秒、CPU 占用低、实现简单；逐段一帧的粒度足够
//! 覆盖「屏幕上贴着题目」的场景。将来需要连续帧时再换 DXGI。

use crate::error::{AppError, Result};

use base64::Engine;

/// 主控切段时取的屏幕帧最长边（像素），太大既慢又费 token
const MAX_SIDE: u32 = 1280;
/// JPEG 压缩质量（image crate 0–100）
const JPEG_QUALITY: u8 = 80;

/// 抓取全屏一帧，返回 `data:image/jpeg;base64,...` 形式的 data URL。
#[cfg(windows)]
pub fn grab_frame() -> Result<String> {
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HDC, HBITMAP, SRCCOPY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    unsafe {
        let screen_dc: HDC = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(AppError::Platform("GetDC 失败".into()));
        }
        let width = GetSystemMetrics(SM_CXSCREEN);
        let height = GetSystemMetrics(SM_CYSCREEN);
        if width <= 0 || height <= 0 {
            ReleaseDC(None, screen_dc);
            return Err(AppError::Platform(format!(
                "读取屏幕尺寸失败: {width}x{height}"
            )));
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return Err(AppError::Platform("CreateCompatibleDC 失败".into()));
        }
        let bitmap: HBITMAP = CreateCompatibleBitmap(screen_dc, width, height);
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return Err(AppError::Platform("CreateCompatibleBitmap 失败".into()));
        }
        let old = SelectObject(mem_dc, bitmap.into());
        let blit = BitBlt(mem_dc, 0, 0, width, height, Some(screen_dc), 0, 0, SRCCOPY);
        // 先问一遍像素布局，再拿顶朝下的 BGRA 数据
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // 负值 = 自顶向下
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            ..Default::default()
        };
        let mut pixels: Vec<u8> =
            vec![0; (width as usize) * (height as usize) * 4];
        let ok = blit.is_ok()
            && GetDIBits(
                mem_dc,
                bitmap,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut bi,
                DIB_RGB_COLORS,
            ) != 0;
        SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        if !ok {
            return Err(AppError::Platform("BitBlt/GetDIBits 抓屏失败".into()));
        }

        // BGRA → RGB
        let mut rgb = vec![0u8; (width as usize) * (height as usize) * 3];
        for (i, chunk) in pixels.chunks_exact(4).enumerate() {
            rgb[i * 3] = chunk[2];
            rgb[i * 3 + 1] = chunk[1];
            rgb[i * 3 + 2] = chunk[0];
        }
        let img = image::RgbImage::from_raw(width as u32, height as u32, rgb)
            .ok_or_else(|| AppError::Platform("屏幕帧像素数据不完整".into()))?;
        // 等比缩到最长边 MAX_SIDE
        let (w, h) = (img.width(), img.height());
        let scaled = if w.max(h) > MAX_SIDE {
            let (nw, nh) = if w >= h {
                (MAX_SIDE, (h as f32 * MAX_SIDE as f32 / w as f32).round() as u32)
            } else {
                ((w as f32 * MAX_SIDE as f32 / h as f32).round() as u32, MAX_SIDE)
            };
            image::imageops::thumbnail(&img, nw.max(1), nh.max(1))
        } else {
            img
        };
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);
        encoder
            .encode_image(&scaled)
            .map_err(|e| AppError::Platform(format!("JPEG 编码失败: {e}")))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
        Ok(format!("data:image/jpeg;base64,{b64}"))
    }
}

#[cfg(not(windows))]
pub fn grab_frame() -> Result<String> {
    Err(AppError::Platform("屏幕捕获仅支持 Windows".into()))
}
