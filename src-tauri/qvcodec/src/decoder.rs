//! 解码器主链路（瓦片并行版）。
//!
//! 与编码器严格对称：同样的瓦片布局、同样的瓦片首行上下文、同样的
//! 预测顺序、上下文索引和反量化表。所有码流解析都做边界检查；
//! 损坏包返回错误而不是 panic。

use crate::bitstream::{parse_packet, split_tiles};
use crate::coding::{self, Models, M_INTRA, M_MODE, M_SKIP};
use crate::dirty::{self, DirtyMap};
use crate::entropy::RangeDecoder;
use crate::error::{CodecError, Result};
use crate::frame::Frame;
use crate::me;
use crate::predict::{self, IntraMode};
use crate::tile::TileLayout;
use crate::transform::{dequantize, idct4x4};
use crate::{MB_SIZE, TB_SIZE};

#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeInfo {
    pub key: bool,
    pub partial: bool,
    pub qp: u8,
    pub frame_id: u32,
    pub tiles: usize,
    pub mb_total: usize,
    pub mb_coded: usize,
    pub intra_mbs: usize,
    pub inter_mbs: usize,
    pub skip_mbs: usize,
}

pub struct Decoder {
    prev: Option<Frame>,
    cur: Option<Frame>,
    /// 全帧尺寸的瓦片工作帧，按需增长并跨帧复用。
    tile_pool: Vec<Frame>,
    /// 每个瓦片独立的 MV 网格，跨帧复用。
    tile_mv: Vec<Vec<(i32, i32)>>,
    has_ref: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        Self {
            prev: None,
            cur: None,
            tile_pool: Vec::new(),
            tile_mv: Vec::new(),
            has_ref: false,
        }
    }

    fn ensure_tile_pool(&mut self, n: usize, width: usize, height: usize) -> Result<()> {
        let mb_cols = (width + MB_SIZE - 1) / MB_SIZE;
        let mb_rows = (height + MB_SIZE - 1) / MB_SIZE;
        let mb_total = mb_cols * mb_rows;
        while self.tile_pool.len() < n {
            self.tile_pool.push(Frame::new(width, height)?);
        }
        while self.tile_mv.len() < n {
            self.tile_mv.push(vec![(0i32, 0i32); mb_total]);
        }
        Ok(())
    }

    /// 解码一帧。成功后 `frame()` 返回最新重建帧。
    pub fn decode(&mut self, packet: &[u8]) -> Result<DecodeInfo> {
        let p = parse_packet(packet)?;

        let need_alloc = match &self.prev {
            None => true,
            Some(f) => f.visible_width != p.width || f.visible_height != p.height,
        };
        if need_alloc {
            if !p.key {
                return Err(CodecError::InvalidPacket(
                    "non-key frame without matching reference",
                ));
            }
            self.prev = Some(Frame::new(p.width, p.height)?);
            self.cur = Some(Frame::new(p.width, p.height)?);
            self.tile_pool.clear();
            self.tile_mv.clear();
            self.has_ref = false;
        }
        if !p.key && !self.has_ref {
            return Err(CodecError::InvalidPacket("missing reference frame"));
        }

        let mb_rows;
        let mb_cols;
        {
            let cur = self.cur.as_ref().ok_or(CodecError::InvalidPacket(
                "reconstruction not allocated",
            ))?;
            mb_cols = cur.mb_cols();
            mb_rows = cur.mb_rows();
        }
        let mb_total = mb_cols * mb_rows;
        let layout = TileLayout::new(mb_rows, p.tiles);
        self.ensure_tile_pool(layout.count, p.width, p.height)?;

        let dirty_map = if p.partial {
            Some(dirty::decode_rle(p.dirty, mb_cols, mb_rows)?)
        } else {
            None
        };
        let tile_payloads = split_tiles(p.payload, layout.count)?;
        let p_key = p.key;
        let p_qp = p.qp;
        let p_partial = p.partial;

        let mut infos: Vec<Option<DecodeInfo>> = (0..layout.count).map(|_| None).collect();
        let mut first_err: Option<CodecError> = None;
        {
            let prev = self.prev.as_ref().ok_or(CodecError::InvalidPacket(
                "reference not allocated",
            ))?;
            let pool = &mut self.tile_pool;
            let mvs = &mut self.tile_mv;
            let dirty_ref = dirty_map.as_ref();
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(layout.count);
                for (ti, (cur_tile, mv)) in pool
                    .iter_mut()
                    .zip(mvs.iter_mut())
                    .take(layout.count)
                    .enumerate()
                {
                    let layout = layout;
                    let payload = tile_payloads[ti];
                    handles.push(s.spawn(move || {
                        let info = decode_tile(
                            cur_tile, prev, layout, ti, payload, p_qp, !p_key, p_key, p_partial,
                            dirty_ref, mv,
                        );
                        (ti, info)
                    }));
                }
                for h in handles {
                    match h.join() {
                        Ok((ti, Ok(info))) => infos[ti] = Some(info),
                        Ok((_, Err(e))) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                        Err(_) => {
                            if first_err.is_none() {
                                first_err =
                                    Some(CodecError::InvalidPacket("tile worker panicked"));
                            }
                        }
                    }
                }
            });
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        if infos.iter().any(|i| i.is_none()) {
            return Err(CodecError::InvalidPacket("tile decode incomplete"));
        }

        {
            let pool = &self.tile_pool;
            let cur = self.cur.as_mut().ok_or(CodecError::InvalidPacket(
                "reconstruction lost",
            ))?;
            for ti in 0..layout.count {
                let (start, end) = layout.range(ti);
                pool[ti].copy_tile_rows_to(cur, start, end);
            }
        }

        std::mem::swap(
            self.prev
                .as_mut()
                .ok_or(CodecError::InvalidPacket("reference lost"))?,
            self.cur
                .as_mut()
                .ok_or(CodecError::InvalidPacket("reconstruction lost"))?,
        );
        self.has_ref = true;

        let mut info = DecodeInfo {
            key: p.key,
            partial: p.partial,
            qp: p.qp,
            frame_id: p.frame_id,
            tiles: layout.count,
            mb_total,
            ..Default::default()
        };
        for t in infos.into_iter().flatten() {
            info.mb_coded += t.mb_coded;
            info.intra_mbs += t.intra_mbs;
            info.inter_mbs += t.inter_mbs;
            info.skip_mbs += t.skip_mbs;
        }
        Ok(info)
    }

    /// 最新重建帧（可见区域有效，补边像素可忽略）。
    pub fn frame(&self) -> Option<&Frame> {
        self.prev.as_ref()
    }

    pub fn dimensions(&self) -> Option<(usize, usize)> {
        self.prev
            .as_ref()
            .map(|f| (f.visible_width, f.visible_height))
    }
}

struct MbDecResult {
    intra: bool,
    skip: bool,
}

#[allow(clippy::too_many_arguments)]
fn decode_tile(
    cur: &mut Frame,
    prev: &Frame,
    layout: TileLayout,
    tile_index: usize,
    payload: &[u8],
    qp: u8,
    is_p: bool,
    key: bool,
    partial: bool,
    dirty_map: Option<&DirtyMap>,
    mv_grid: &mut [(i32, i32)],
) -> Result<DecodeInfo> {
    let mb_cols = cur.mb_cols();
    let (start, end) = layout.range(tile_index);
    if start > 0 {
        // 与编码器一致：瓦片首行的上方上下文取上一帧同位行。
        cur.copy_row_above(prev, start);
    }
    let reset_from = start.saturating_sub(1) * mb_cols;
    let reset_to = end * mb_cols;
    for v in &mut mv_grid[reset_from..reset_to] {
        *v = (0, 0);
    }

    let mut dec = RangeDecoder::new(payload)?;
    let mut models = Models::new();
    let mut info = DecodeInfo {
        key,
        partial,
        qp,
        mb_total: (end - start) * mb_cols,
        ..Default::default()
    };

    for mby in start..end {
        for mbx in 0..mb_cols {
            let idx = mby * mb_cols + mbx;
            let coded = key
                || !partial
                || dirty_map.map_or(true, |m| m.is_dirty(mbx, mby));
            if !coded {
                cur.copy_mb_from(prev, mbx, mby);
                mv_grid[idx] = (0, 0);
                continue;
            }
            info.mb_coded += 1;
            let r = decode_mb(
                &mut dec,
                &mut models,
                cur,
                prev,
                mbx,
                mby,
                qp,
                is_p,
                &mut mv_grid[..],
                mb_cols,
            )?;
            if r.intra {
                info.intra_mbs += 1;
            } else {
                info.inter_mbs += 1;
            }
            if r.skip {
                info.skip_mbs += 1;
            }
        }
    }
    Ok(info)
}

#[allow(clippy::too_many_arguments)]
fn decode_mb(
    dec: &mut RangeDecoder<'_>,
    models: &mut Models,
    cur: &mut Frame,
    prev: &Frame,
    mb_x: usize,
    mb_y: usize,
    qp: u8,
    is_p: bool,
    mv_grid: &mut [(i32, i32)],
    mb_cols: usize,
) -> Result<MbDecResult> {
    let px = mb_x * MB_SIZE;
    let py = mb_y * MB_SIZE;
    let cx = px / 2;
    let cy = py / 2;
    let idx = mb_y * mb_cols + mb_x;

    if is_p {
        let intra = coding::get_bit(dec, models, M_INTRA)?;
        if intra == 0 {
            let mvp = mv_predictor(mv_grid, mb_cols, mb_x, mb_y);
            let skip = coding::get_bit(dec, models, M_SKIP)?;
            let mv = if skip == 1 {
                mvp
            } else {
                let dx = coding::get_signed(dec, models)?;
                let dy = coding::get_signed(dec, models)?;
                (
                    (mvp.0 + dx).clamp(-2048, 2048),
                    (mvp.1 + dy).clamp(-2048, 2048),
                )
            };
            predict::mc_block(&mut cur.y, px, py, MB_SIZE, MB_SIZE, &prev.y, mv.0, mv.1);
            predict::mc_block(
                &mut cur.u,
                cx,
                cy,
                MB_SIZE / 2,
                MB_SIZE / 2,
                &prev.u,
                mv.0 / 2,
                mv.1 / 2,
            );
            predict::mc_block(
                &mut cur.v,
                cx,
                cy,
                MB_SIZE / 2,
                MB_SIZE / 2,
                &prev.v,
                mv.0 / 2,
                mv.1 / 2,
            );
            if skip == 0 {
                decode_residual_plane(dec, models, &mut cur.y, px, py, 4, 4, qp)?;
                decode_residual_plane(dec, models, &mut cur.u, cx, cy, 2, 2, qp)?;
                decode_residual_plane(dec, models, &mut cur.v, cx, cy, 2, 2, qp)?;
            }
            mv_grid[idx] = mv;
            return Ok(MbDecResult {
                intra: false,
                skip: skip == 1,
            });
        }
    }

    // 帧内宏块
    let mode = get_mode(dec, models)?;
    predict::intra_predict(&mut cur.y, px, py, MB_SIZE, mode);
    let um = get_mode(dec, models)?;
    let vm = get_mode(dec, models)?;
    predict::intra_predict(&mut cur.u, cx, cy, MB_SIZE / 2, um);
    predict::intra_predict(&mut cur.v, cx, cy, MB_SIZE / 2, vm);
    decode_residual_plane(dec, models, &mut cur.y, px, py, 4, 4, qp)?;
    decode_residual_plane(dec, models, &mut cur.u, cx, cy, 2, 2, qp)?;
    decode_residual_plane(dec, models, &mut cur.v, cx, cy, 2, 2, qp)?;
    mv_grid[idx] = (0, 0);
    Ok(MbDecResult {
        intra: true,
        skip: false,
    })
}

fn get_mode(dec: &mut RangeDecoder<'_>, models: &mut Models) -> Result<IntraMode> {
    let hi = coding::get_bit(dec, models, M_MODE)?;
    let lo = coding::get_bit(dec, models, M_MODE + 1)?;
    IntraMode::from_code((hi << 1) | lo).ok_or(CodecError::CorruptStream("invalid intra mode"))
}

fn mv_predictor(grid: &[(i32, i32)], mb_cols: usize, x: usize, y: usize) -> (i32, i32) {
    let left = if x > 0 {
        Some(grid[y * mb_cols + x - 1])
    } else {
        None
    };
    let top = if y > 0 {
        Some(grid[(y - 1) * mb_cols + x])
    } else {
        None
    };
    let top_right = if y > 0 && x + 1 < mb_cols {
        Some(grid[(y - 1) * mb_cols + x + 1])
    } else {
        None
    };
    me::median_predictor(left, top, top_right)
}

#[allow(clippy::too_many_arguments)]
fn decode_residual_plane(
    dec: &mut RangeDecoder<'_>,
    models: &mut Models,
    plane: &mut crate::frame::Plane,
    x0: usize,
    y0: usize,
    bx: usize,
    by: usize,
    qp: u8,
) -> Result<()> {
    let mut nz = [false; 16];
    for y in 0..by {
        for x in 0..bx {
            let left = if x > 0 { nz[y * bx + x - 1] as u8 } else { 0 };
            let top = if y > 0 { nz[(y - 1) * bx + x] as u8 } else { 0 };
            let levels = coding::decode_coeffs(dec, models, left, top)?;
            let coded = levels.iter().any(|&v| v != 0);
            nz[y * bx + x] = coded;
            if coded {
                let dq = dequantize(&levels, qp);
                let rec = idct4x4(&dq);
                let bx_pix = x0 + x * TB_SIZE;
                let by_pix = y0 + y * TB_SIZE;
                for r in 0..TB_SIZE {
                    for c in 0..TB_SIZE {
                        let v = (plane.at(bx_pix + c, by_pix + r) as i32
                            + rec[r * TB_SIZE + c])
                            .clamp(0, 255) as u8;
                        plane.set(bx_pix + c, by_pix + r, v);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{Encoder, EncoderConfig};
    use crate::metrics::psnr_plane;

    fn synth(w: usize, h: usize, idx: u32) -> Frame {
        let mut f = Frame::new(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let v = ((x as u32 * 3 + y as u32 * 5 + idx * 11) % 220 + 16) as u8;
                f.y.set(x, y, v);
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                f.u.set(x, y, 128);
                f.v.set(x, y, 128);
            }
        }
        f.replicate_padding();
        f
    }

    #[test]
    fn intra_roundtrip_quality() {
        let mut cfg = EncoderConfig::new(64, 64);
        cfg.gop = 1;
        cfg.init_qp = 20;
        cfg.dirty_enabled = false;
        let mut enc = Encoder::new(cfg).unwrap();
        let mut dec = Decoder::new();
        let src = synth(64, 64, 0);
        let pkt = enc.encode(&src).unwrap();
        dec.decode(&pkt.data).unwrap();
        let out = dec.frame().unwrap();
        let psnr = psnr_plane(&out.y, &src.y, 64, 64);
        assert!(psnr > 35.0, "intra psnr={psnr}");
    }

    #[test]
    fn p_frame_roundtrip() {
        let mut cfg = EncoderConfig::new(64, 64);
        cfg.gop = 30;
        cfg.init_qp = 24;
        cfg.dirty_enabled = false;
        let mut enc = Encoder::new(cfg).unwrap();
        let mut dec = Decoder::new();
        for i in 0..4 {
            let src = synth(64, 64, i);
            let pkt = enc.encode(&src).unwrap();
            dec.decode(&pkt.data).unwrap();
            let out = dec.frame().unwrap();
            let psnr = psnr_plane(&out.y, &src.y, 64, 64);
            assert!(psnr > 30.0, "frame {i} psnr={psnr}");
        }
    }

    #[test]
    fn tiled_roundtrip_quality() {
        let mut cfg = EncoderConfig::new(128, 128);
        cfg.gop = 30;
        cfg.init_qp = 24;
        cfg.dirty_enabled = false;
        cfg.tiles = 4;
        let mut enc = Encoder::new(cfg).unwrap();
        let mut dec = Decoder::new();
        for i in 0..5 {
            let src = synth(128, 128, i);
            let pkt = enc.encode(&src).unwrap();
            let info = dec.decode(&pkt.data).unwrap();
            assert_eq!(info.tiles, 4);
            let out = dec.frame().unwrap();
            let psnr = psnr_plane(&out.y, &src.y, 128, 128);
            assert!(psnr > 30.0, "tiled frame {i} psnr={psnr}");
        }
    }

    #[test]
    fn corrupt_payload_returns_error() {
        let mut enc = Encoder::new(EncoderConfig::new(64, 64)).unwrap();
        let src = synth(64, 64, 0);
        let pkt = enc.encode(&src).unwrap();
        let mut bad = pkt.data.clone();
        let n = bad.len();
        bad[n - 2] ^= 0xFF;
        let mut dec = Decoder::new();
        assert!(dec.decode(&bad).is_err());
    }

    #[test]
    fn corrupted_streams_never_panic() {
        let mut enc = Encoder::new(EncoderConfig::new(64, 64)).unwrap();
        let src = synth(64, 64, 0);
        let pkt = enc.encode(&src).unwrap().data;
        // 跳过 magic/version/尺寸字段，只破坏 qp、frame_id、脏图和载荷。
        for i in 10..pkt.len() {
            for mask in [0x01u8, 0x80, 0xFF] {
                let mut bad = pkt.clone();
                bad[i] ^= mask;
                let mut dec = Decoder::new();
                // 允许返回错误，不允许 panic。
                let _ = dec.decode(&bad);
            }
        }
        // 截断也必须优雅报错。
        for cut in 0..pkt.len().min(64) {
            let mut dec = Decoder::new();
            let _ = dec.decode(&pkt[..cut]);
        }
    }
}
