//! 输出 PDF：每页一张 200dpi RGB 图，按原页面尺寸铺满（与输入同尺寸叠合）。
//!
//! 这里自己写最小 PDF（catalog / pages / page / content / image XObject），
//! 不依赖 MuPDF 的写接口：0.5 版安全封装没有 insert_image，而升级到 0.8 会
//! 在 Windows 的 bindgen 上编译失败。

use std::io::Write;
use std::path::Path;

use flate2::write::ZlibEncoder;
use flate2::Compression;
use image::RgbImage;

use crate::{Error, Result};

pub struct OutPage<'a> {
    pub width_pt: f32,
    pub height_pt: f32,
    pub image: &'a RgbImage,
}

fn zlib(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(data)
        .map_err(|e| Error::Pdf(format!("压缩图像失败: {e}")))?;
    encoder
        .finish()
        .map_err(|e| Error::Pdf(format!("压缩图像失败: {e}")))
}

pub fn write_pdf(pages: &[OutPage], output: &Path) -> Result<()> {
    if pages.is_empty() {
        return Err(Error::Convert("没有可输出的页面".to_owned()));
    }

    let mut buffer: Vec<u8> = Vec::new();
    buffer.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");
    // offsets[0] 是占位；对象号从 1 开始，offsets[id] 记录该对象起始字节
    let mut offsets: Vec<usize> = vec![0];

    let pages_id = 2usize;
    let kids: Vec<String> = (0..pages.len())
        .map(|index| format!("{} 0 R", 3 + index * 3))
        .collect();

    push_object(&mut buffer, &mut offsets, 1, |body| {
        body.extend_from_slice(b"<< /Type /Catalog /Pages 2 0 R >>");
    });
    push_object(&mut buffer, &mut offsets, pages_id, |body| {
        body.extend_from_slice(
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.len()
            )
            .as_bytes(),
        );
    });

    for (index, page) in pages.iter().enumerate() {
        let page_id = 3 + index * 3;
        let content_id = page_id + 1;
        let image_id = page_id + 2;

        let (width, height) = page.image.dimensions();
        let compressed = zlib(page.image.as_raw())?;

        let page_body = format!(
            "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {} {}] \
             /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>",
            page.width_pt, page.height_pt
        );
        push_object(&mut buffer, &mut offsets, page_id, |body| {
            body.extend_from_slice(page_body.as_bytes());
        });

        let content = format!(
            "q\n{} 0 0 {} 0 0 cm\n/Im0 Do\nQ\n",
            page.width_pt, page.height_pt
        );
        push_object(&mut buffer, &mut offsets, content_id, |body| {
            body.extend_from_slice(
                format!("<< /Length {} >>\nstream\n", content.len()).as_bytes(),
            );
            body.extend_from_slice(content.as_bytes());
            body.extend_from_slice(b"endstream");
        });

        push_object(&mut buffer, &mut offsets, image_id, |body| {
            body.extend_from_slice(
                format!(
                    "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} \
                     /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode \
                     /Length {} >>\nstream\n",
                    compressed.len()
                )
                .as_bytes(),
            );
            body.extend_from_slice(&compressed);
            body.extend_from_slice(b"\nendstream");
        });
    }

    let xref_position = buffer.len();
    buffer.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    buffer.extend_from_slice(b"0000000000 65535 f \n");
    for id in 1..offsets.len() {
        buffer.extend_from_slice(format!("{:010} 00000 n \n", offsets[id]).as_bytes());
    }
    buffer.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            offsets.len(),
            xref_position
        )
        .as_bytes(),
    );

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::error::io(parent, e))?;
    }
    std::fs::write(output, buffer).map_err(|e| crate::error::io(output, e))?;
    Ok(())
}

fn push_object(
    buffer: &mut Vec<u8>,
    offsets: &mut Vec<usize>,
    id: usize,
    body: impl FnOnce(&mut Vec<u8>),
) {
    debug_assert_eq!(offsets.len(), id);
    offsets.push(buffer.len());
    buffer.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
    body(buffer);
    buffer.extend_from_slice(b"\nendobj\n");
}
