//! 字形包：单文件、索引加密、逐字随机访问。
//!
//! 磁盘形态：
//!   头 32B | 加密索引 | 加密载荷
//!
//! 索引与单个字形的载荷都用同一套密钥流派生（按字符码取种子），
//! 因此可以只解密需要的那一个字，不需要整包解密；
//! 字符标签不在磁盘上以明文出现，安装目录里也不再是散装 PNG。

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::ZlibDecoder;

use crate::{Error, Result};

const MAGIC: &[u8; 4] = b"QXYG";
const VERSION: u16 = 1;
const HEADER_LEN: u64 = 32;
const ENTRY_LEN: usize = 20;

// 32 字节密钥按 4 个 u64 存，源码里再与常量异或还原，避免明文常量直接出现。
const OBF: [u64; 4] = [
    0x488f_7de3_9d3b_408a,
    0x9d22_85d5_8b97_9c52,
    0x1728_f18b_6a2f_b49b,
    0x7dbf_f03c_0a8a_d426,
];
const MASK: [u64; 4] = [
    0x9E37_79B9_7F4A_7C15,
    0xC2B2_AE3D_27D4_EB4F,
    0x1656_67B1_9E37_79F9,
    0xD6E8_FEB8_6659_FD93,
];

/// 索引载荷使用的伪字符码（真实字符不会取到这个值）。
const INDEX_ID: u32 = 0xFFFF_FFFF;

#[derive(Clone, Copy)]
pub struct Entry {
    pub offset: u64,
    pub len: u32,
    pub width: u32,
    pub height: u32,
    pub anchor: f32,
}

pub struct GlyphPack {
    file: File,
    entries: HashMap<char, Entry>,
    /// 载荷区起点；索引里的 offset 是相对载荷区的偏移
    payload_offset: u64,
}

impl GlyphPack {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path).map_err(|e| crate::error::io(path, e))?;
        let mut header = [0u8; HEADER_LEN as usize];
        file.read_exact(&mut header)
            .map_err(|e| crate::error::io(path, e))?;
        if &header[0..4] != MAGIC {
            return Err(Error::Convert(format!(
                "字库包标识不正确: {}",
                path.display()
            )));
        }
        let version = u16::from_le_bytes([header[4], header[5]]);
        if version != VERSION {
            return Err(Error::Convert(format!(
                "字库包版本 {version} 不受支持（期望 {VERSION}）"
            )));
        }
        let count = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        let index_offset =
            u32::from_le_bytes([header[12], header[13], header[14], header[15]]) as u64;
        let index_len =
            u32::from_le_bytes([header[16], header[17], header[18], header[19]]) as usize;
        let payload_offset =
            u32::from_le_bytes([header[20], header[21], header[22], header[23]]) as u64;

        file.seek(SeekFrom::Start(index_offset))
            .map_err(|e| crate::error::io(path, e))?;
        let mut index = vec![0u8; index_len];
        file.read_exact(&mut index)
            .map_err(|e| crate::error::io(path, e))?;
        xor_stream(&mut index, seed_for(INDEX_ID));

        let mut raw = Vec::with_capacity(count * ENTRY_LEN);
        ZlibDecoder::new(&index[..])
            .read_to_end(&mut raw)
            .map_err(|e| Error::Convert(format!("字库索引解压失败: {e}")))?;
        if raw.len() != count * ENTRY_LEN {
            return Err(Error::Convert(format!(
                "字库索引长度不符：{} ≠ {}×{ENTRY_LEN}",
                raw.len(),
                count
            )));
        }

        let mut entries = HashMap::with_capacity(count);
        for slot in raw.chunks_exact(ENTRY_LEN) {
            let code = u32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]);
            let Some(ch) = char::from_u32(code) else {
                continue;
            };
            entries.insert(
                ch,
                Entry {
                    offset: u32::from_le_bytes([slot[4], slot[5], slot[6], slot[7]]) as u64,
                    len: u32::from_le_bytes([slot[8], slot[9], slot[10], slot[11]]),
                    width: u16::from_le_bytes([slot[12], slot[13]]) as u32,
                    height: u16::from_le_bytes([slot[14], slot[15]]) as u32,
                    anchor: u16::from_le_bytes([slot[16], slot[17]]) as f32,
                },
            );
        }
        Ok(Self { file, entries, payload_offset })
    }

    pub fn entry(&self, ch: char) -> Option<Entry> {
        self.entries.get(&ch).copied()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 读取并还原一个字的 alpha；只读该字自己那段载荷。
    pub fn read_alpha(&mut self, ch: char, entry: Entry) -> Result<Vec<u8>> {
        self.file
            .seek(SeekFrom::Start(self.payload_offset + entry.offset))
            .map_err(|e| Error::Convert(format!("字库包定位失败: {e}")))?;
        let mut buf = vec![0u8; entry.len as usize];
        self.file
            .read_exact(&mut buf)
            .map_err(|e| Error::Convert(format!("字库包读取失败: {e}")))?;
        xor_stream(&mut buf, seed_for(ch as u32));

        let expected = (entry.width * entry.height) as usize;
        let mut raw = Vec::with_capacity(expected);
        ZlibDecoder::new(&buf[..])
            .read_to_end(&mut raw)
            .map_err(|e| Error::Convert(format!("字形解压失败（{ch}）: {e}")))?;
        if raw.len() != expected {
            return Err(Error::Convert(format!(
                "字形尺寸不符（{ch}）：{} ≠ {expected}",
                raw.len()
            )));
        }
        Ok(raw)
    }
}

fn key_words() -> [u64; 4] {
    [
        OBF[0] ^ MASK[0],
        OBF[1] ^ MASK[1],
        OBF[2] ^ MASK[2],
        OBF[3] ^ MASK[3],
    ]
}

fn base_seed() -> u64 {
    let k = key_words();
    k[0] ^ k[1].rotate_left(17) ^ k[2].rotate_left(31) ^ k[3].rotate_left(47)
}

fn seed_for(id: u32) -> u64 {
    base_seed() ^ (0x9E37_79B9_7F4A_7C15u64 ^ id as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

/// splitmix64：只用于打散密钥流，不做密码学强度承诺。
fn next_u64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// 与 splitmix64 输出逐字节异或，等价于一次流密码。
fn xor_stream(data: &mut [u8], seed: u64) {
    let mut state = seed;
    let mut block = 0u64;
    let mut used = 8usize;
    for byte in data.iter_mut() {
        if used == 8 {
            block = next_u64(&mut state);
            used = 0;
        }
        *byte ^= (block >> (used * 8)) as u8;
        used += 1;
    }
}

/// 逐设备水印：在墨迹像素上做 ±1 的 alpha 微扰，肉眼不可见。
/// `seed == 0` 时不处理。
pub fn watermark_alpha(alpha: &mut [u8], seed: u64, ch: char) {
    if seed == 0 {
        return;
    }
    let mut state = seed ^ (ch as u32 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    for value in alpha.iter_mut() {
        // 空白像素保持纯净，只在墨迹上做扰动
        if *value == 0 {
            continue;
        }
        let r = next_u64(&mut state);
        if (r & 0xFF) < 3 {
            let delta = if r & 0x100 == 0 { 1i16 } else { -1i16 };
            *value = (*value as i16 + delta).clamp(0, 255) as u8;
        }
    }
}
