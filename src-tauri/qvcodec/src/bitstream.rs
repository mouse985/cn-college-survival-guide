//! 码流封装：每个视频帧一个独立包。
//!
//! 布局（小端）：
//! ```text
//! 0   magic "QVC1"
//! 4   version u8
//! 5   flags u8        bit0=I 帧, bit1=只编码脏宏块
//! 6   width u16       可见宽度
//! 8   height u16      可见高度
//! 10  qp u8
//! 11  reserved u8
//! 12  frame_id u32
//! 16  payload_len u32
//! 20  dirty_len u16   脏位图 RLE 字节数
//! 22  reserved u16
//! 24  crc32 u32       对 payload 的校验
//! 28  dirty map
//! ..  payload
//! ```
//!
//! 解码器先校验结构、长度与 CRC，再进入熵解码；任何一项不通过都返回
//! `CodecError::InvalidPacket`，不会 panic。

use crate::error::{CodecError, Result};
use crate::{CODEC_MAGIC, CODEC_VERSION};

pub const HEADER_LEN: usize = 28;

/// 解析后的包视图。
pub struct ParsedPacket<'a> {
    pub key: bool,
    pub partial: bool,
    pub width: usize,
    pub height: usize,
    pub qp: u8,
    pub frame_id: u32,
    pub tiles: usize,
    pub dirty: &'a [u8],
    pub payload: &'a [u8],
}

/// 组装一个完整帧包。`payload` 必须是已经打包好的瓦片表（见 `pack_tiles`）。
#[allow(clippy::too_many_arguments)]
pub fn write_packet(
    key: bool,
    partial: bool,
    frame_id: u32,
    width: usize,
    height: usize,
    qp: u8,
    tiles: usize,
    dirty: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + dirty.len() + payload.len());
    out.extend_from_slice(&CODEC_MAGIC);
    out.push(CODEC_VERSION);
    let mut flags = 0u8;
    if key {
        flags |= 0x01;
    }
    if partial {
        flags |= 0x02;
    }
    out.push(flags);
    out.extend_from_slice(&(width as u16).to_le_bytes());
    out.extend_from_slice(&(height as u16).to_le_bytes());
    out.push(qp);
    out.push(0);
    out.extend_from_slice(&frame_id.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&(dirty.len() as u16).to_le_bytes());
    out.extend_from_slice(&(tiles as u16).to_le_bytes());
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(dirty);
    out.extend_from_slice(payload);
    out
}

/// 把各瓦片的熵编码载荷打包成「长度表 + 数据」。
pub fn pack_tiles(tiles: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = 4 * tiles.len() + tiles.iter().map(|t| t.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    for t in tiles {
        out.extend_from_slice(&(t.len() as u32).to_le_bytes());
        out.extend_from_slice(t);
    }
    out
}

/// 从载荷中切出各瓦片。任何长度不一致都视为损坏码流。
pub fn split_tiles<'a>(payload: &'a [u8], count: usize) -> Result<Vec<&'a [u8]>> {
    let mut out = Vec::with_capacity(count);
    let mut pos = 0usize;
    for _ in 0..count {
        if pos + 4 > payload.len() {
            return Err(CodecError::InvalidPacket("tile length table truncated"));
        }
        let len = u32::from_le_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]) as usize;
        pos += 4;
        let end = pos
            .checked_add(len)
            .ok_or(CodecError::InvalidPacket("tile length overflow"))?;
        if end > payload.len() {
            return Err(CodecError::InvalidPacket("tile payload truncated"));
        }
        out.push(&payload[pos..end]);
        pos = end;
    }
    if pos != payload.len() {
        return Err(CodecError::InvalidPacket("trailing tile payload"));
    }
    Ok(out)
}

/// 解析并校验一个帧包。
pub fn parse_packet(data: &[u8]) -> Result<ParsedPacket<'_>> {
    if data.len() < HEADER_LEN {
        return Err(CodecError::InvalidPacket("truncated header"));
    }
    if data[0..4] != CODEC_MAGIC[..] {
        return Err(CodecError::InvalidPacket("bad magic"));
    }
    if data[4] != CODEC_VERSION {
        return Err(CodecError::InvalidPacket("unsupported version"));
    }
    let flags = data[5];
    if flags & !0x03 != 0 {
        return Err(CodecError::InvalidPacket("unknown flags"));
    }
    let key = flags & 0x01 != 0;
    let partial = flags & 0x02 != 0;
    if key && partial {
        return Err(CodecError::InvalidPacket("keyframe cannot be partial"));
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as usize;
    let height = u16::from_le_bytes([data[8], data[9]]) as usize;
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return Err(CodecError::InvalidPacket("invalid dimensions"));
    }
    let qp = data[10];
    if qp > 63 {
        return Err(CodecError::InvalidPacket("qp out of range"));
    }
    let frame_id = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let payload_len = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) as usize;
    let dirty_len = u16::from_le_bytes([data[20], data[21]]) as usize;
    let tiles = u16::from_le_bytes([data[22], data[23]]) as usize;
    if tiles == 0 || tiles > height / 16 || tiles > 1024 {
        return Err(CodecError::InvalidPacket("invalid tile count"));
    }
    if !partial && dirty_len != 0 {
        return Err(CodecError::InvalidPacket("dirty map on full frame"));
    }
    let expect_len = HEADER_LEN
        .checked_add(dirty_len)
        .and_then(|v| v.checked_add(payload_len))
        .ok_or(CodecError::InvalidPacket("packet length overflow"))?;
    if data.len() != expect_len {
        return Err(CodecError::InvalidPacket("packet length mismatch"));
    }
    let crc = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let dirty = &data[HEADER_LEN..HEADER_LEN + dirty_len];
    let payload = &data[HEADER_LEN + dirty_len..];
    if crc32(payload) != crc {
        return Err(CodecError::InvalidPacket("payload crc mismatch"));
    }
    Ok(ParsedPacket {
        key,
        partial,
        width,
        height,
        qp,
        frame_id,
        tiles,
        dirty,
        payload,
    })
}

/// CRC32（IEEE 802.3 多项式 0xEDB88320）。
pub fn crc32(data: &[u8]) -> u32 {
    // 按位计算即可：每帧只校验一次载荷，CRC 表不是热点。
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_roundtrip() {
        let payload = b"hello qvcodec";
        let dirty = [1u8, 2, 3];
        let pkt = write_packet(false, true, 7, 1920, 1080, 28, 1, &dirty, payload);
        let p = parse_packet(&pkt).unwrap();
        assert!(!p.key);
        assert!(p.partial);
        assert_eq!(p.frame_id, 7);
        assert_eq!((p.width, p.height), (1920, 1080));
        assert_eq!(p.qp, 28);
        assert_eq!(p.tiles, 1);
        assert_eq!(p.dirty, dirty);
        assert_eq!(p.payload, payload);
    }

    #[test]
    fn corrupt_packet_is_rejected() {
        let mut pkt = write_packet(true, false, 0, 64, 64, 20, 1, &[], b"data");
        pkt[0] = b'X';
        assert!(parse_packet(&pkt).is_err());

        let mut pkt = write_packet(true, false, 0, 64, 64, 20, 1, &[], b"data");
        pkt[HEADER_LEN] ^= 0xFF;
        assert!(parse_packet(&pkt).is_err());

        let pkt = write_packet(true, false, 0, 64, 64, 20, 1, &[], b"data");
        assert!(parse_packet(&pkt[..20]).is_err());
    }

    #[test]
    fn tile_table_roundtrip() {
        let tiles = vec![vec![1u8, 2, 3], vec![], vec![9u8; 17]];
        let packed = pack_tiles(&tiles);
        let split = split_tiles(&packed, 3).unwrap();
        assert_eq!(split[0], &tiles[0]);
        assert_eq!(split[1], &tiles[1]);
        assert_eq!(split[2], &tiles[2]);
        assert!(split_tiles(&packed, 2).is_err());
        assert!(split_tiles(&packed[..5], 3).is_err());
    }

    #[test]
    fn crc_known_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
