//! qbench —— QVCodec 评测工具。
//!
//! 对齐《自研视频编解码器考评规范》的 L1 单元层口径：
//! - 单帧编码/解码耗时 P50 / P95 / P99 与标准差；
//! - 帧交付率、平均码率、压缩比；
//! - PSNR（Y/U/V）与 SSIM（Y）；
//! - I/P 帧与帧内/帧间/skip 宏块统计。
//!
//! 只依赖标准库。用法：
//! ```text
//! qbench synth 1920 1080 120 --qp 28 --gop 120 --fps 60 --scene game
//! qbench yuv input.nv12 1920 1080 120 --qp 28 --out decoded.nv12
//! ```

use qvcodec::color::{frame_from_nv12, frame_to_nv12};
use qvcodec::encoder::{Encoder, EncoderConfig, SceneMode};
use qvcodec::metrics::{mean_std, percentile, psnr_plane, ssim_plane};
use qvcodec::sys::time::{host_info, Stopwatch};
use qvcodec::{Decoder, Frame};
use std::io::{Read, Write};

struct Options {
    mode: String,
    input: Option<String>,
    width: usize,
    height: usize,
    frames: usize,
    qp: u8,
    gop: u32,
    fps: u32,
    scene: SceneMode,
    bitrate: u32,
    tiles: usize,
    me_range: i32,
    half_pel: bool,
    out: Option<String>,
}

fn main() {
    match run() {
        Ok(()) => {}
        Err(e) => {
            eprintln!("qbench error: {e}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let opts = parse_args()?;
    if opts.mode == "yuv" {
        let input = opts
            .input
            .as_ref()
            .ok_or("yuv mode requires input file path")?;
        let frames = if opts.frames == 0 {
            let len = std::fs::metadata(input)?.len() as usize;
            let per = opts.width * opts.height * 3 / 2;
            len / per
        } else {
            opts.frames
        };
        bench_yuv(&opts, input, frames)
    } else {
        bench_synth(&opts)
    }
}

fn parse_args() -> Result<Options, Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err(usage().into());
    }
    let mode = args[0].clone();
    let mut idx = 1usize;
    let input = if mode == "yuv" {
        let s = args
            .get(idx)
            .ok_or("missing input path")?
            .clone();
        idx += 1;
        if std::fs::metadata(&s).is_err() {
            return Err(format!("input file not found: {s}").into());
        }
        Some(s)
    } else if mode == "synth" {
        None
    } else {
        return Err(usage().into());
    };

    let mut positional = Vec::new();
    let mut opts = Options {
        mode,
        input,
        width: 0,
        height: 0,
        frames: 0,
        qp: 28,
        gop: 120,
        fps: 60,
        scene: SceneMode::Auto,
        bitrate: 0,
        tiles: 0,
        me_range: 16,
        half_pel: true,
        out: None,
    };
    while idx < args.len() {
        let a = &args[idx];
        if a.starts_with("--") {
            let val = args
                .get(idx + 1)
                .ok_or_else(|| format!("missing value for {a}"))?;
            match a.as_str() {
                "--qp" => opts.qp = val.parse()?,
                "--gop" => opts.gop = val.parse()?,
                "--fps" => opts.fps = val.parse()?,
                "--bitrate" => opts.bitrate = val.parse()?,
                "--tiles" | "--threads" => opts.tiles = val.parse()?,
                "--me-range" => opts.me_range = val.parse()?,
                "--half-pel" => {
                    opts.half_pel = !matches!(val.as_str(), "0" | "false" | "off");
                }
                "--scene" => {
                    opts.scene = match val.as_str() {
                        "office" => SceneMode::Office,
                        "game" => SceneMode::Game,
                        "auto" => SceneMode::Auto,
                        _ => return Err("scene must be office|game|auto".into()),
                    }
                }
                "--out" => opts.out = Some(val.clone()),
                _ => return Err(format!("unknown option {a}").into()),
            }
            idx += 2;
        } else {
            positional.push(a.clone());
            idx += 1;
        }
    }
    if positional.len() < 3 {
        return Err(usage().into());
    }
    opts.width = positional[0].parse()?;
    opts.height = positional[1].parse()?;
    opts.frames = positional[2].parse()?;
    if opts.width == 0 || opts.height == 0 {
        return Err("width/height must be > 0".into());
    }
    Ok(opts)
}

fn usage() -> String {
    "usage:\n  qbench synth <w> <h> <frames> [--qp N] [--gop N] [--fps N] [--scene office|game|auto] [--bitrate N] [--tiles N] [--me-range N] [--half-pel 0|1] [--out decoded.nv12]\n  qbench yuv <file> <w> <h> <frames> [options]".into()
}

fn encoder_config(opts: &Options) -> EncoderConfig {
    let mut cfg = EncoderConfig::new(opts.width, opts.height);
    cfg.fps = opts.fps;
    cfg.gop = opts.gop;
    cfg.scene = opts.scene;
    cfg.init_qp = opts.qp;
    cfg.target_bitrate = opts.bitrate;
    cfg.tiles = opts.tiles;
    cfg.me_range = opts.me_range;
    cfg.half_pel = opts.half_pel;
    if opts.bitrate > 0 {
        cfg.qp_min = 8;
        cfg.qp_max = 51;
    } else {
        cfg.qp_min = opts.qp;
        cfg.qp_max = opts.qp;
    }
    cfg.deadzone = opts.qp >= 36;
    cfg
}

fn bench_synth(opts: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let mut enc = Encoder::new(encoder_config(opts))?;
    let mut dec = Decoder::new();
    let mut enc_ns = Vec::with_capacity(opts.frames);
    let mut dec_ns = Vec::with_capacity(opts.frames);
    let mut psnr_y = Vec::new();
    let mut psnr_u = Vec::new();
    let mut psnr_v = Vec::new();
    let mut ssim_y = Vec::new();
    let mut total_bytes = 0usize;
    let mut key_frames = 0usize;
    let mut intra_mbs = 0usize;
    let mut inter_mbs = 0usize;
    let mut skip_mbs = 0usize;
    let mut dirty_sum = 0.0f64;
    let mut out_file = match &opts.out {
        Some(p) => Some(std::fs::File::create(p)?),
        None => None,
    };
    let mut decoded = Vec::new();

    for i in 0..opts.frames {
        let src = synth_frame(opts.width, opts.height, i as u32, opts.scene);
        let sw = Stopwatch::start();
        let pkt = enc.encode(&src)?;
        if std::env::var("QBENCH_TRACE").is_ok() {
            eprintln!(
                "frame {} key={} qp={} bytes={}",
                i,
                pkt.key,
                pkt.qp,
                pkt.data.len()
            );
        }
        enc_ns.push(sw.elapsed_ns());
        total_bytes += pkt.data.len();
        if pkt.key {
            key_frames += 1;
        }
        intra_mbs += pkt.stats.intra_mbs;
        inter_mbs += pkt.stats.inter_mbs;
        skip_mbs += pkt.stats.skip_mbs;
        dirty_sum += pkt.stats.dirty_ratio;

        let sw = Stopwatch::start();
        dec.decode(&pkt.data)?;
        dec_ns.push(sw.elapsed_ns());
        let out = dec
            .frame()
            .ok_or("decoder produced no frame")?;
        psnr_y.push(psnr_plane(&out.y, &src.y, opts.width, opts.height));
        psnr_u.push(psnr_plane(
            &out.u,
            &src.u,
            opts.width / 2,
            opts.height / 2,
        ));
        psnr_v.push(psnr_plane(
            &out.v,
            &src.v,
            opts.width / 2,
            opts.height / 2,
        ));
        ssim_y.push(ssim_plane(&out.y, &src.y, opts.width, opts.height));
        if let Some(f) = out_file.as_mut() {
            frame_to_nv12(out, &mut decoded);
            f.write_all(&decoded)?;
        }
    }

    print_report(
        opts,
        opts.frames,
        &enc_ns,
        &dec_ns,
        &psnr_y,
        &psnr_u,
        &psnr_v,
        &ssim_y,
        total_bytes,
        key_frames,
        intra_mbs,
        inter_mbs,
        skip_mbs,
        dirty_sum / opts.frames.max(1) as f64,
    );
    Ok(())
}

fn bench_yuv(
    opts: &Options,
    path: &str,
    frames: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut file = std::fs::File::open(path)?;
    let frame_size = opts.width * opts.height * 3 / 2;
    let mut buf = vec![0u8; frame_size];
    let mut enc = Encoder::new(encoder_config(opts))?;
    let mut dec = Decoder::new();
    let mut enc_ns = Vec::with_capacity(frames);
    let mut dec_ns = Vec::with_capacity(frames);
    let mut psnr_y = Vec::new();
    let mut psnr_u = Vec::new();
    let mut psnr_v = Vec::new();
    let mut ssim_y = Vec::new();
    let mut total_bytes = 0usize;
    let mut key_frames = 0usize;
    let mut intra_mbs = 0usize;
    let mut inter_mbs = 0usize;
    let mut skip_mbs = 0usize;
    let mut dirty_sum = 0.0f64;
    let mut out_file = match &opts.out {
        Some(p) => Some(std::fs::File::create(p)?),
        None => None,
    };
    let mut decoded = Vec::new();
    let mut read_frames = 0usize;

    for _ in 0..frames {
        match file.read_exact(&mut buf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        read_frames += 1;
        let src = frame_from_nv12(&buf, opts.width, opts.height)?;
        let sw = Stopwatch::start();
        let pkt = enc.encode(&src)?;
        enc_ns.push(sw.elapsed_ns());
        total_bytes += pkt.data.len();
        if pkt.key {
            key_frames += 1;
        }
        intra_mbs += pkt.stats.intra_mbs;
        inter_mbs += pkt.stats.inter_mbs;
        skip_mbs += pkt.stats.skip_mbs;
        dirty_sum += pkt.stats.dirty_ratio;

        let sw = Stopwatch::start();
        dec.decode(&pkt.data)?;
        dec_ns.push(sw.elapsed_ns());
        let out = dec.frame().ok_or("decoder produced no frame")?;
        psnr_y.push(psnr_plane(&out.y, &src.y, opts.width, opts.height));
        psnr_u.push(psnr_plane(&out.u, &src.u, opts.width / 2, opts.height / 2));
        psnr_v.push(psnr_plane(&out.v, &src.v, opts.width / 2, opts.height / 2));
        ssim_y.push(ssim_plane(&out.y, &src.y, opts.width, opts.height));
        if let Some(f) = out_file.as_mut() {
            frame_to_nv12(out, &mut decoded);
            f.write_all(&decoded)?;
        }
    }

    print_report(
        opts,
        read_frames,
        &enc_ns,
        &dec_ns,
        &psnr_y,
        &psnr_u,
        &psnr_v,
        &ssim_y,
        total_bytes,
        key_frames,
        intra_mbs,
        inter_mbs,
        skip_mbs,
        dirty_sum / read_frames.max(1) as f64,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn print_report(
    opts: &Options,
    frames: usize,
    enc_ns: &[u64],
    dec_ns: &[u64],
    psnr_y: &[f64],
    psnr_u: &[f64],
    psnr_v: &[f64],
    ssim_y: &[f64],
    total_bytes: usize,
    key_frames: usize,
    intra_mbs: usize,
    inter_mbs: usize,
    skip_mbs: usize,
    dirty_avg: f64,
) {
    let mut enc_sorted = enc_ns.to_vec();
    enc_sorted.sort_unstable();
    let mut dec_sorted = dec_ns.to_vec();
    dec_sorted.sort_unstable();
    let ms = |ns: u64| ns as f64 / 1_000_000.0;
    let (enc_mean, enc_std) = mean_std(enc_ns);
    let (dec_mean, _) = mean_std(dec_ns);
    let uncompressed = opts.width * opts.height * 3 / 2 * frames;
    let avg = |v: &[f64]| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    let fps = opts.fps.max(1) as f64;
    let mbps = if frames == 0 {
        0.0
    } else {
        total_bytes as f64 * 8.0 * fps / frames as f64 / 1_000_000.0
    };
    let ratio = if total_bytes == 0 {
        0.0
    } else {
        uncompressed as f64 / total_bytes as f64
    };

    println!("QVCodec 基准测试");
    println!("环境: {}", host_info());
    println!(
        "分辨率: {}x{}  帧数: {}  目标QP: {}  GOP: {}  FPS: {}  场景: {:?}",
        opts.width, opts.height, frames, opts.qp, opts.gop, opts.fps, opts.scene
    );
    if opts.bitrate > 0 {
        println!("目标码率: {} bps", opts.bitrate);
    }
    println!("---- 吞吐与时延 ----");
    println!(
        "编码耗时 P50/P95/P99: {:.3} / {:.3} / {:.3} ms  (均值 {:.3} ms, 标准差 {:.3} ms)",
        ms(percentile(&enc_sorted, 0.50)),
        ms(percentile(&enc_sorted, 0.95)),
        ms(percentile(&enc_sorted, 0.99)),
        ms(enc_mean as u64),
        ms(enc_std as u64)
    );
    println!(
        "解码耗时 P50/P95/P99: {:.3} / {:.3} / {:.3} ms  (均值 {:.3} ms)",
        ms(percentile(&dec_sorted, 0.50)),
        ms(percentile(&dec_sorted, 0.95)),
        ms(percentile(&dec_sorted, 0.99)),
        ms(dec_mean as u64)
    );
    if enc_mean > 0.0 {
        println!(
            "编码吞吐上限: {:.1} fps  解码吞吐上限: {:.1} fps",
            1e9 / enc_mean,
            if dec_mean > 0.0 { 1e9 / dec_mean } else { 0.0 }
        );
    }
    println!("---- 压缩与质量 ----");
    println!(
        "总码率(按 {} fps): {:.3} Mbps  平均每帧: {:.1} 字节",
        opts.fps,
        mbps,
        if frames > 0 {
            total_bytes as f64 / frames as f64
        } else {
            0.0
        }
    );
    println!("压缩比: {:.2} : 1", ratio);
    println!(
        "PSNR Y/U/V: {:.2} / {:.2} / {:.2} dB",
        avg(psnr_y),
        avg(psnr_u),
        avg(psnr_v)
    );
    println!("SSIM Y: {:.4}", avg(ssim_y));
    println!("帧交付率: {:.2}%", if frames > 0 { 100.0 } else { 0.0 });
    println!("---- 语法统计 ----");
    println!(
        "I 帧: {}  P 帧: {}  帧内宏块: {}  帧间宏块: {}  skip 宏块: {}  平均脏块比例: {:.1}%",
        key_frames,
        frames.saturating_sub(key_frames),
        intra_mbs,
        inter_mbs,
        skip_mbs,
        dirty_avg * 100.0
    );
    println!(
        "VMAF: 未实现（需要外部模型与素材库，v1 不伪造指标）"
    );
}

fn synth_frame(w: usize, h: usize, idx: u32, scene: SceneMode) -> Frame {
    let mut f = Frame::new(w, h).expect("frame alloc");
    let office = matches!(scene, SceneMode::Office);
    for y in 0..h {
        for x in 0..w {
            let v = if office {
                // 静态文档：浅底 + 每 24 行一条深色「文字行」 + 左侧竖线
                let mut v = 235i32;
                if y % 24 < 2 {
                    v = 40;
                } else if x % 220 < 2 {
                    v = 70;
                }
                v
            } else {
                // 游戏：快速平移的纹理 + 渐变，制造全帧变化
                let xx = x as i32 + (idx as i32) * 7;
                let yy = y as i32 + (idx as i32) * 3;
                let base = ((xx ^ yy) & 0xFF) as i32;
                let grad = ((x + y) as i32 / 4) & 63;
                (base + grad).clamp(0, 255)
            };
            f.y.set(x, y, v as u8);
        }
    }
    if office {
        // 移动光标块：每帧 8x8 区域变化，制造脏块
        if w >= 8 && h >= 8 {
            let cx = (idx as usize * 17) % (w - 8 + 1);
            let cy = (idx as usize * 11) % (h - 8 + 1);
            for y in 0..8 {
                for x in 0..8 {
                    f.y.set(cx + x, cy + y, 20);
                }
            }
        }
    } else {
        // 游戏：几块高速移动的亮块
        if w >= 64 && h >= 64 {
            for k in 0..8usize {
                let cx = (idx as usize * (13 + k * 5) + k * 97) % (w - 64 + 1);
                let cy = (idx as usize * (7 + k * 3) + k * 53) % (h - 64 + 1);
                for y in 0..64 {
                    for x in 0..64 {
                        f.y.set(cx + x, cy + y, 250 - (k as u8) * 10);
                    }
                }
            }
        }
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            let (u, v) = if office {
                (128u8, 128u8)
            } else {
                (
                    (((x * 3 + idx as usize * 5) & 127) + 64) as u8,
                    (((y * 5 + idx as usize * 3) & 127) + 64) as u8,
                )
            };
            f.u.set(x, y, u);
            f.v.set(x, y, v);
        }
    }
    f.replicate_padding();
    f
}
