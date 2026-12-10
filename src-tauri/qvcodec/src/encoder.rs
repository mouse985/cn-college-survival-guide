//! 编码器主链路（瓦片并行版）。
//!
//! 每帧流程：
//! ```text
//! 源帧 ──► 脏检测（办公）──► 水平瓦片切分
//!                              ├─ 每瓦片独立区间编码器 / 概率模型
//!                              ├─ 帧内预测（4 模式）或帧间运动补偿
//!                              ├─ 4x4 DCT + 量化
//!                              └─ 自适应二进制区间编码
//!                        ──► 瓦片长度表 + QVC1 包 + CRC32 → CBR 码控
//! ```
//!
//! 瓦片之间的帧内预测不共享上下文：瓦片首行的「上方」取自上一帧
//! 同位行（编码/解码执行同一动作），因此各瓦片可以完全并行重建。
//! 脏区域帧（办公）只有少量宏块变化，强制单瓦片，避免并行调度开销。

use crate::bitstream::{pack_tiles, write_packet};
use crate::coding::{self, Models, M_INTRA, M_MODE, M_SKIP};
use crate::dirty::{self, DirtyMap};
use crate::entropy::RangeEncoder;
use crate::error::{CodecError, Result};
use crate::frame::{Frame, Plane};
use crate::me;
use crate::predict::{self, IntraMode};
use crate::rc::RateControl;
use crate::simd;
use crate::tile::TileLayout;
use crate::transform::{dequantize, fdct4x4, idct4x4, quantize};
use crate::{MB_SIZE, TB_SIZE};

/// 场景档位：决定是否启用脏区域编码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneMode {
    /// 根据脏块比例自动判断（默认）。
    Auto,
    /// 办公桌面：始终开启脏区域编码。
    Office,
    /// 游戏串流：关闭脏检测，走全帧运动补偿。
    Game,
}

#[derive(Clone, Debug)]
pub struct EncoderConfig {
    /// 可见宽度（必须为偶数）。
    pub width: usize,
    /// 可见高度（必须为偶数）。
    pub height: usize,
    pub fps: u32,
    /// IDR 间隔（帧）。1 表示全帧内。
    pub gop: u32,
    pub qp_min: u8,
    pub qp_max: u8,
    pub init_qp: u8,
    /// 目标码率（bps）。0 表示固定 QP、不做码控。
    pub target_bitrate: u32,
    pub dirty_enabled: bool,
    /// 16x16 块的 SAD 阈值，超过即判脏。
    pub dirty_threshold: u32,
    /// 运动搜索半径（整数像素，1..=64）。
    pub me_range: i32,
    /// 是否启用 1/2 像素运动估计细化。
    /// 关闭后 MV 为整数像素，运动补偿可走整行 memcpy 快路径，适合游戏高速档。
    pub half_pel: bool,
    /// 瓦片数。0 表示自动（逻辑核心数，最多 8）。
    /// 瓦片是并行粒度：每个瓦片有独立区间编码器，瓦片间无重建依赖。
    pub tiles: usize,
    pub scene: SceneMode,
    /// 低码率档启用死区量化。
    pub deadzone: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            gop: 120,
            qp_min: 10,
            qp_max: 48,
            init_qp: 28,
            target_bitrate: 6_000_000,
            dirty_enabled: true,
            dirty_threshold: 512,
            me_range: 16,
            half_pel: true,
            tiles: 0,
            scene: SceneMode::Auto,
            deadzone: false,
        }
    }
}

impl EncoderConfig {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            ..Default::default()
        }
    }

    fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 || self.width % 2 != 0 || self.height % 2 != 0 {
            return Err(CodecError::InvalidArgument(
                "encoder requires even non-zero dimensions".into(),
            ));
        }
        if self.fps == 0 {
            return Err(CodecError::InvalidArgument("fps must be > 0".into()));
        }
        if self.gop == 0 {
            return Err(CodecError::InvalidArgument("gop must be >= 1".into()));
        }
        if self.qp_min > self.qp_max || self.qp_max > 63 {
            return Err(CodecError::InvalidArgument("invalid qp range".into()));
        }
        if !(1..=64).contains(&self.me_range) {
            return Err(CodecError::InvalidArgument("me_range must be 1..=64".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct EncodeStats {
    pub mb_total: usize,
    pub mb_coded: usize,
    pub intra_mbs: usize,
    pub inter_mbs: usize,
    pub skip_mbs: usize,
    pub dirty_ratio: f64,
    pub payload_bytes: usize,
}

pub struct EncodedFrame {
    /// 完整 QVC1 包（含头部、脏位图、瓦片载荷）。
    pub data: Vec<u8>,
    pub key: bool,
    pub qp: u8,
    pub frame_id: u32,
    pub stats: EncodeStats,
}

pub struct Encoder {
    cfg: EncoderConfig,
    prev: Frame,
    cur: Frame,
    rc: RateControl,
    /// 全帧尺寸的瓦片工作帧，按需增长并跨帧复用。
    tile_pool: Vec<Frame>,
    /// 每个瓦片独立的 MV 网格，跨帧复用，避免每帧分配。
    tile_mv: Vec<Vec<(i32, i32)>>,
    /// 每个瓦片上帧的载荷大小，用于预分配区间编码器输出。
    tile_hint: Vec<usize>,
    max_tiles: usize,
    frame_id: u32,
    force_key: bool,
}

impl Encoder {
    pub fn new(cfg: EncoderConfig) -> Result<Self> {
        cfg.validate()?;
        let prev = Frame::new(cfg.width, cfg.height)?;
        let cur = Frame::new(cfg.width, cfg.height)?;
        let rc = RateControl::new(
            cfg.target_bitrate,
            cfg.fps,
            cfg.qp_min,
            cfg.qp_max,
            cfg.init_qp,
        );
        let auto_tiles = crate::sys::cpu::available_threads().clamp(1, 8);
        // 自动模式：小帧没有足够的宏块行可切，至少每瓦片保留 4 行，
        // 避免瓦片边界损失大于并行收益。显式指定时按用户值裁剪。
        let max_tiles = if cfg.tiles == 0 {
            auto_tiles.min((cur.mb_rows() / 4).max(1))
        } else {
            cfg.tiles.min(cur.mb_rows())
        }
        .max(1);
        Ok(Self {
            cfg,
            prev,
            cur,
            rc,
            tile_pool: Vec::new(),
            tile_mv: Vec::new(),
            tile_hint: Vec::new(),
            max_tiles,
            frame_id: 0,
            force_key: true,
        })
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.cfg
    }

    pub fn force_keyframe(&mut self) {
        self.force_key = true;
    }

    /// 最近一帧的重建结果（编码器内部与解码器完全一致）。
    pub fn recon(&self) -> &Frame {
        &self.prev
    }

    fn ensure_tile_pool(&mut self, n: usize) -> Result<()> {
        let mb_total = self.cur.mb_cols() * self.cur.mb_rows();
        while self.tile_pool.len() < n {
            self.tile_pool
                .push(Frame::new(self.cfg.width, self.cfg.height)?);
        }
        while self.tile_mv.len() < n {
            self.tile_mv.push(vec![(0i32, 0i32); mb_total]);
        }
        while self.tile_hint.len() < n {
            self.tile_hint.push(4096);
        }
        Ok(())
    }

    /// 编码一帧源图像。
    pub fn encode(&mut self, src: &Frame) -> Result<EncodedFrame> {
        if src.visible_width != self.cfg.width || src.visible_height != self.cfg.height {
            return Err(CodecError::InvalidArgument(format!(
                "frame size {}x{} != encoder {}x{}",
                src.visible_width, src.visible_height, self.cfg.width, self.cfg.height
            )));
        }
        if !src.same_geometry(&self.cur) {
            return Err(CodecError::InvalidArgument(
                "frame padding geometry mismatch".into(),
            ));
        }

        let key = self.force_key || self.frame_id % self.cfg.gop == 0;
        let qp = self.rc.frame_qp(key);
        let mb_cols = self.cur.mb_cols();
        let mb_rows = self.cur.mb_rows();
        let mb_total = mb_cols * mb_rows;

        let mut dirty_map = DirtyMap::all_dirty(mb_cols, mb_rows);
        let mut partial = false;
        if !key && self.cfg.dirty_enabled {
            let scene_on = match self.cfg.scene {
                SceneMode::Office => true,
                SceneMode::Game => false,
                SceneMode::Auto => true,
            };
            if scene_on {
                let map = dirty::detect(
                    &src.y,
                    &self.prev.y,
                    mb_cols,
                    mb_rows,
                    self.cfg.dirty_threshold,
                );
                let auto_off = self.cfg.scene == SceneMode::Auto && map.ratio() > 0.5;
                if !auto_off {
                    dirty_map = map;
                    partial = dirty_map.count() < mb_total;
                }
            }
        }

        // 脏区域帧只有少量块要编码，单瓦片更快；全帧才并行。
        let tile_target = if partial { 1 } else { self.max_tiles };
        let layout = TileLayout::new(mb_rows, tile_target);
        self.ensure_tile_pool(layout.count)?;

        let mut payloads: Vec<Option<Vec<u8>>> = (0..layout.count).map(|_| None).collect();
        let mut tile_stats = vec![EncodeStats::default(); layout.count];
        {
            let pool = &mut self.tile_pool;
            let mvs = &mut self.tile_mv;
            let hints = &self.tile_hint;
            let prev = &self.prev;
            let src_ref = src;
            let dirty_ref = &dirty_map;
            let cfg = &self.cfg;
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(layout.count);
                for (ti, (cur_tile, mv)) in pool
                    .iter_mut()
                    .zip(mvs.iter_mut())
                    .take(layout.count)
                    .enumerate()
                {
                    let layout = layout;
                    let hint = hints[ti];
                    handles.push(s.spawn(move || {
                        let out = encode_tile(
                            cur_tile, src_ref, prev, layout, ti, dirty_ref, key, partial, qp,
                            cfg, mv, hint,
                        );
                        (ti, out)
                    }));
                }
                for h in handles {
                    match h.join() {
                        Ok((ti, out)) => {
                            payloads[ti] = Some(out.payload);
                            tile_stats[ti] = out.stats;
                        }
                        Err(_) => {
                            // 线程 panic 不应发生；把它转成可读错误，不吞掉。
                            payloads.clear();
                            return;
                        }
                    }
                }
            });
        }
        if payloads.len() != layout.count || payloads.iter().any(|p| p.is_none()) {
            return Err(CodecError::InvalidArgument("tile worker panicked".into()));
        }

        // 把各瓦片的重建行写回全局当前帧。
        {
            let pool = &self.tile_pool;
            let cur = &mut self.cur;
            for ti in 0..layout.count {
                let (start, end) = layout.range(ti);
                pool[ti].copy_tile_rows_to(cur, start, end);
            }
        }

        let tiles_data: Vec<Vec<u8>> = payloads.into_iter().map(|p| p.unwrap()).collect();
        for (ti, data) in tiles_data.iter().enumerate() {
            if ti < self.tile_hint.len() {
                self.tile_hint[ti] = data.len();
            }
        }
        let payload = pack_tiles(&tiles_data);

        let mut stats = EncodeStats {
            mb_total,
            dirty_ratio: dirty_map.ratio(),
            ..Default::default()
        };
        for s in tile_stats {
            stats.mb_coded += s.mb_coded;
            stats.intra_mbs += s.intra_mbs;
            stats.inter_mbs += s.inter_mbs;
            stats.skip_mbs += s.skip_mbs;
            stats.payload_bytes += s.payload_bytes;
        }

        let mut dirty_bytes = Vec::new();
        if partial {
            dirty::encode_rle(&dirty_map, &mut dirty_bytes);
        }
        let packet = write_packet(
            key,
            partial,
            self.frame_id,
            self.cfg.width,
            self.cfg.height,
            qp,
            layout.count,
            &dirty_bytes,
            &payload,
        );

        std::mem::swap(&mut self.prev, &mut self.cur);
        self.rc.update(packet.len() * 8, key);
        self.force_key = false;
        let out = EncodedFrame {
            data: packet,
            key,
            qp,
            frame_id: self.frame_id,
            stats,
        };
        self.frame_id = self.frame_id.wrapping_add(1);
        Ok(out)
    }
}

struct TileEncodeOut {
    payload: Vec<u8>,
    stats: EncodeStats,
}

#[allow(clippy::too_many_arguments)]
fn encode_tile(
    cur: &mut Frame,
    src: &Frame,
    prev: &Frame,
    layout: TileLayout,
    tile_index: usize,
    dirty_map: &DirtyMap,
    key: bool,
    partial: bool,
    qp: u8,
    cfg: &EncoderConfig,
    mv_grid: &mut [(i32, i32)],
    payload_hint: usize,
) -> TileEncodeOut {
    let mb_cols = cur.mb_cols();
    let (start, end) = layout.range(tile_index);
    if start > 0 {
        // 瓦片首行的上方上下文取上一帧同位行；解码端执行同一步。
        cur.copy_row_above(prev, start);
    }
    // 只重置本瓦片用到的 MV 行（含首行上方一行），保证预测器确定。
    let reset_from = start.saturating_sub(1) * mb_cols;
    let reset_to = end * mb_cols;
    for v in &mut mv_grid[reset_from..reset_to] {
        *v = (0, 0);
    }

    let mut enc = RangeEncoder::with_capacity(payload_hint);
    let mut models = Models::new();
    let mut stats = EncodeStats {
        mb_total: (end - start) * mb_cols,
        ..Default::default()
    };

    for mby in start..end {
        for mbx in 0..mb_cols {
            let idx = mby * mb_cols + mbx;
            let coded = key || !partial || dirty_map.is_dirty(mbx, mby);
            if !coded {
                cur.copy_mb_from(prev, mbx, mby);
                mv_grid[idx] = (0, 0);
                continue;
            }
            stats.mb_coded += 1;
            let r = encode_mb(
                &mut enc,
                &mut models,
                cur,
                src,
                prev,
                mbx,
                mby,
                qp,
                !key,
                cfg.me_range,
                &mut mv_grid[..],
                mb_cols,
                cfg.deadzone,
                cfg.half_pel,
            );
            if r.intra {
                stats.intra_mbs += 1;
            } else {
                stats.inter_mbs += 1;
            }
            if r.skip {
                stats.skip_mbs += 1;
            }
        }
    }
    let payload = enc.finish();
    stats.payload_bytes = payload.len();
    TileEncodeOut { payload, stats }
}

struct MbEncResult {
    intra: bool,
    skip: bool,
}

#[allow(clippy::too_many_arguments)]
fn encode_mb(
    enc: &mut RangeEncoder,
    models: &mut Models,
    cur: &mut Frame,
    src: &Frame,
    prev: &Frame,
    mb_x: usize,
    mb_y: usize,
    qp: u8,
    is_p: bool,
    me_range: i32,
    mv_grid: &mut [(i32, i32)],
    mb_cols: usize,
    deadzone: bool,
    half_pel: bool,
) -> MbEncResult {
    let px = mb_x * MB_SIZE;
    let py = mb_y * MB_SIZE;
    let cx = px / 2;
    let cy = py / 2;
    let idx = mb_y * mb_cols + mb_x;

    if !is_p {
        encode_intra_mb(enc, models, cur, src, px, py, cx, cy, qp, deadzone);
        mv_grid[idx] = (0, 0);
        return MbEncResult {
            intra: true,
            skip: false,
        };
    }

    let mvp = mv_predictor(mv_grid, mb_cols, mb_x, mb_y);
    let me_res = me::estimate(&src.y, &prev.y, mb_x, mb_y, mvp, me_range, half_pel);
    // 快速决策：帧间已经足够好时，不再做 4 种帧内预测；否则只在
    // DC / TrueMotion 两种低成本模式里兜底，垂直/水平留给 I 帧。
    let (intra_mode, intra_sad) = if me_res.sad <= (MB_SIZE * MB_SIZE * 2) as u32 {
        (IntraMode::Dc, u32::MAX)
    } else {
        choose_intra(&src.y, &cur.y, px, py, MB_SIZE)
    };
    let use_inter = me_res.sad <= intra_sad;

    // intra flag: 1 = 帧内
    coding::put_bit(enc, models, M_INTRA, if use_inter { 0 } else { 1 });

    if !use_inter {
        put_mode(enc, models, intra_mode);
        predict::intra_predict(&mut cur.y, px, py, MB_SIZE, intra_mode);
        let (um, _) = choose_intra(&src.u, &cur.u, cx, cy, MB_SIZE / 2);
        let (vm, _) = choose_intra(&src.v, &cur.v, cx, cy, MB_SIZE / 2);
        put_mode(enc, models, um);
        put_mode(enc, models, vm);
        predict::intra_predict(&mut cur.u, cx, cy, MB_SIZE / 2, um);
        predict::intra_predict(&mut cur.v, cx, cy, MB_SIZE / 2, vm);

        let mut luma = [[0i32; 16]; 16];
        let mut uu = [[0i32; 16]; 16];
        let mut vv = [[0i32; 16]; 16];
        quantize_plane(&src.y, &mut cur.y, px, py, 4, 4, qp, deadzone, &mut luma);
        quantize_plane(&src.u, &mut cur.u, cx, cy, 2, 2, qp, deadzone, &mut uu);
        quantize_plane(&src.v, &mut cur.v, cx, cy, 2, 2, qp, deadzone, &mut vv);
        code_plane(enc, models, &luma[..], 4, 4);
        code_plane(enc, models, &uu[..], 2, 2);
        code_plane(enc, models, &vv[..], 2, 2);
        mv_grid[idx] = (0, 0);
        return MbEncResult {
            intra: true,
            skip: false,
        };
    }

    // 帧间：先用 MV 预测，再量化判断是否 skip。
    predict::mc_block(
        &mut cur.y, px, py, MB_SIZE, MB_SIZE, &prev.y, me_res.mvx, me_res.mvy,
    );
    predict::mc_block(
        &mut cur.u,
        cx,
        cy,
        MB_SIZE / 2,
        MB_SIZE / 2,
        &prev.u,
        me_res.mvx / 2,
        me_res.mvy / 2,
    );
    predict::mc_block(
        &mut cur.v,
        cx,
        cy,
        MB_SIZE / 2,
        MB_SIZE / 2,
        &prev.v,
        me_res.mvx / 2,
        me_res.mvy / 2,
    );

    let mut luma = [[0i32; 16]; 16];
    let mut uu = [[0i32; 16]; 16];
    let mut vv = [[0i32; 16]; 16];
    quantize_plane(&src.y, &mut cur.y, px, py, 4, 4, qp, deadzone, &mut luma);
    quantize_plane(&src.u, &mut cur.u, cx, cy, 2, 2, qp, deadzone, &mut uu);
    quantize_plane(&src.v, &mut cur.v, cx, cy, 2, 2, qp, deadzone, &mut vv);

    let all_zero =
        all_zero_plane(&luma[..]) && all_zero_plane(&uu[..]) && all_zero_plane(&vv[..]);
    let mv_matches = (me_res.mvx, me_res.mvy) == mvp;
    let skip = all_zero && mv_matches;

    coding::put_bit(enc, models, M_SKIP, skip as u8);
    if !skip {
        coding::put_signed(enc, models, me_res.mvx - mvp.0);
        coding::put_signed(enc, models, me_res.mvy - mvp.1);
        code_plane(enc, models, &luma[..], 4, 4);
        code_plane(enc, models, &uu[..], 2, 2);
        code_plane(enc, models, &vv[..], 2, 2);
    }
    mv_grid[idx] = (me_res.mvx, me_res.mvy);
    MbEncResult {
        intra: false,
        skip,
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_intra_mb(
    enc: &mut RangeEncoder,
    models: &mut Models,
    cur: &mut Frame,
    src: &Frame,
    px: usize,
    py: usize,
    cx: usize,
    cy: usize,
    qp: u8,
    deadzone: bool,
) {
    let (mode, _) = choose_intra(&src.y, &cur.y, px, py, MB_SIZE);
    put_mode(enc, models, mode);
    predict::intra_predict(&mut cur.y, px, py, MB_SIZE, mode);
    let (um, _) = choose_intra(&src.u, &cur.u, cx, cy, MB_SIZE / 2);
    let (vm, _) = choose_intra(&src.v, &cur.v, cx, cy, MB_SIZE / 2);
    put_mode(enc, models, um);
    put_mode(enc, models, vm);
    predict::intra_predict(&mut cur.u, cx, cy, MB_SIZE / 2, um);
    predict::intra_predict(&mut cur.v, cx, cy, MB_SIZE / 2, vm);

    let mut luma = [[0i32; 16]; 16];
    let mut uu = [[0i32; 16]; 16];
    let mut vv = [[0i32; 16]; 16];
    quantize_plane(&src.y, &mut cur.y, px, py, 4, 4, qp, deadzone, &mut luma);
    quantize_plane(&src.u, &mut cur.u, cx, cy, 2, 2, qp, deadzone, &mut uu);
    quantize_plane(&src.v, &mut cur.v, cx, cy, 2, 2, qp, deadzone, &mut vv);
    code_plane(enc, models, &luma[..], 4, 4);
    code_plane(enc, models, &uu[..], 2, 2);
    code_plane(enc, models, &vv[..], 2, 2);
}

fn put_mode(enc: &mut RangeEncoder, models: &mut Models, mode: IntraMode) {
    let v = mode as u8;
    coding::put_bit(enc, models, M_MODE, v >> 1);
    coding::put_bit(enc, models, M_MODE + 1, v & 1);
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

fn choose_intra(src: &Plane, cur: &Plane, x: usize, y: usize, size: usize) -> (IntraMode, u32) {
    choose_intra_modes(src, cur, x, y, size, &IntraMode::ALL)
}

fn choose_intra_modes(
    src: &Plane,
    cur: &Plane,
    x: usize,
    y: usize,
    size: usize,
    modes: &[IntraMode],
) -> (IntraMode, u32) {
    let nb = predict::gather(cur, x, y, size);
    let src_off = y * src.stride + x;
    let src_data = &src.data()[src_off..];
    let mut scratch = [0u8; 256];
    let mut best = modes[0];
    let mut best_sad = u32::MAX;
    for &mode in modes {
        predict::predict_into(&mut scratch[..size * size], size, &nb, size, mode);
        let s = simd::sad(
            &scratch[..size * size],
            size,
            src_data,
            src.stride,
            size,
            size,
        );
        if s < best_sad {
            best_sad = s;
            best = mode;
        }
    }
    (best, best_sad)
}

#[allow(clippy::too_many_arguments)]
fn quantize_plane(
    src: &Plane,
    dst: &mut Plane,
    x0: usize,
    y0: usize,
    bx: usize,
    by: usize,
    qp: u8,
    deadzone: bool,
    out: &mut [[i32; 16]; 16],
) {
    for byi in 0..by {
        for bxi in 0..bx {
            let x = x0 + bxi * TB_SIZE;
            let y = y0 + byi * TB_SIZE;
            out[byi * bx + bxi] = quantize_block(src, dst, x, y, qp, deadzone);
        }
    }
}

fn quantize_block(
    src: &Plane,
    dst: &mut Plane,
    x: usize,
    y: usize,
    qp: u8,
    deadzone: bool,
) -> [i32; 16] {
    let mut res = [0i32; 16];
    for r in 0..TB_SIZE {
        for c in 0..TB_SIZE {
            let s = src.at(x + c, y + r) as i32;
            let p = dst.at(x + c, y + r) as i32;
            res[r * TB_SIZE + c] = s - p;
        }
    }
    let coef = fdct4x4(&res);
    let levels = quantize(&coef, qp, deadzone);
    if levels.iter().any(|&v| v != 0) {
        let dq = dequantize(&levels, qp);
        let rec = idct4x4(&dq);
        for r in 0..TB_SIZE {
            for c in 0..TB_SIZE {
                let v = (dst.at(x + c, y + r) as i32 + rec[r * TB_SIZE + c]).clamp(0, 255) as u8;
                dst.set(x + c, y + r, v);
            }
        }
    }
    levels
}

fn all_zero_plane(levels: &[[i32; 16]]) -> bool {
    levels.iter().all(|b| b.iter().all(|&v| v == 0))
}

fn code_plane(
    enc: &mut RangeEncoder,
    models: &mut Models,
    levels: &[[i32; 16]],
    bx: usize,
    by: usize,
) {
    let mut nz = [false; 16];
    for y in 0..by {
        for x in 0..bx {
            let left = if x > 0 { nz[y * bx + x - 1] as u8 } else { 0 };
            let top = if y > 0 { nz[(y - 1) * bx + x] as u8 } else { 0 };
            nz[y * bx + x] = coding::encode_coeffs(enc, models, &levels[y * bx + x], left, top);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth(w: usize, h: usize, idx: u32) -> Frame {
        let mut f = Frame::new(w, h).unwrap();
        for y in 0..h {
            for x in 0..w {
                let v = ((x as u32 * 3 + y as u32 * 5 + idx * 17) % 236 + 16) as u8;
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
    fn encoder_rejects_bad_size() {
        let cfg = EncoderConfig::new(64, 64);
        let mut e = Encoder::new(cfg).unwrap();
        let f = Frame::new(32, 32).unwrap();
        assert!(e.encode(&f).is_err());
    }

    #[test]
    fn keyframe_is_produced_first() {
        let mut e = Encoder::new(EncoderConfig::new(64, 64)).unwrap();
        let f = synth(64, 64, 0);
        let pkt = e.encode(&f).unwrap();
        assert!(pkt.key);
        assert_eq!(pkt.frame_id, 0);
    }

    #[test]
    fn explicit_tiles_produce_packets() {
        let mut cfg = EncoderConfig::new(128, 128);
        cfg.tiles = 4;
        cfg.gop = 30;
        cfg.dirty_enabled = false;
        let mut e = Encoder::new(cfg).unwrap();
        for i in 0..3 {
            let f = synth(128, 128, i);
            let pkt = e.encode(&f).unwrap();
            assert!(!pkt.data.is_empty());
        }
    }
}
