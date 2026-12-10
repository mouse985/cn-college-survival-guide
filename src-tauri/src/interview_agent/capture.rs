//! 双通道音频采集（从旧 asr.rs 剥离，输入源不变）：
//! - 环回（loopback）：WASAPI 对「正在播放声音的设备」开 Capture 方向 = 考官的声音；
//! - 麦克风（microphone）：本机输入 = 考生的声音，经 sonora AEC3 消除外放回声。
//!
//! 与旧实现的差别：不再把包送到讯飞 WebSocket，而是写入两路 [`ChannelBuffer`]
//! 环形缓冲，并把考官通道的 20ms 包喂给 [`Segmenter`] 做本地能量 VAD 切段——
//! 切出的语音段交给主控智能体做意图分析。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// 上行/处理格式：16 kHz / 单声道 / 16bit
pub const TARGET_RATE: u32 = 16_000;
/// 10ms 一块（AEC3 要求的处理粒度）
pub const FRAME_SAMPLES: usize = 160;
/// 一包 = 2 帧 = 20ms，VAD 以包为粒度
pub const PACKET_FRAMES: usize = 2;
pub const PACKET_MS: u64 = (FRAME_SAMPLES as u64 * PACKET_FRAMES as u64) * 1000 / TARGET_RATE as u64;
/// 环形缓冲保留的音频时长（秒）：足够覆盖一段完整提问
const BUFFER_SECONDS: u64 = 120;
/// AEC 对齐帧数：远端参考必须领先近端回声（旧实现实测值，AEC3 自带时延估计吸收余量）
const NEAR_DELAY_FRAMES: usize = 18;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AudioSource {
    Loopback,
    Microphone,
}

impl AudioSource {
    pub fn role(self) -> &'static str {
        match self {
            AudioSource::Loopback => "interviewer",
            AudioSource::Microphone => "candidate",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            AudioSource::Loopback => "loopback",
            AudioSource::Microphone => "mic",
        }
    }
}

#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
pub enum AudioDirection {
    Output,
    Input,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub name: String,
    pub is_default: bool,
}

/// 一路采集的运行时指标：电平、包计数、实际设备名。
/// 电平是 dBFS 标度（0-1000），全 0 才是数字静音。
pub struct StreamRuntime {
    pub source: AudioSource,
    device: Mutex<String>,
    pub level: AtomicU32,
    pub packets: AtomicU64,
}

impl StreamRuntime {
    pub fn new(source: AudioSource) -> Self {
        Self {
            source,
            device: Mutex::new(String::new()),
            level: AtomicU32::new(0),
            packets: AtomicU64::new(0),
        }
    }

    pub fn set_device(&self, name: &str) {
        *self.device.lock().unwrap_or_else(|e| e.into_inner()) = name.to_string();
    }

    pub fn device(&self) -> String {
        self.device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// 一路 16k/mono i16 PCM 的环形缓冲，保留最近 BUFFER_SECONDS 秒。
/// 主控切段后直接从自己累积的段缓冲取音频，这里主要作为排障与回看的原始流。
pub struct ChannelBuffer {
    inner: Mutex<VecDeque<i16>>,
}

impl ChannelBuffer {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(16_384)),
        }
    }

    pub fn push(&self, samples: &[i16]) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.extend(samples.iter().copied());
        let max = (BUFFER_SECONDS * TARGET_RATE as u64) as usize;
        while q.len() > max {
            q.pop_front();
        }
    }
}

impl Default for ChannelBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/* ---------- 设备枚举 ---------- */

#[cfg(windows)]
pub fn devices(direction: AudioDirection) -> Result<Vec<AudioDeviceInfo>> {
    // 设备枚举需要 COM。Tauri 同步命令跑在主线程（WebView 的 STA 线程）上，
    // 直接 initialize_mta 会撞 RPC_E_CHANGED_MODE (0x80010106)。
    // 专用线程自己初始化 COM，用完即销毁，与调用线程的线程模式互不影响。
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("ia-device-enum".into())
        .spawn(move || {
            let _ = tx.send(enumerate_devices(direction));
        })
        .map_err(|e| AppError::Platform(format!("创建枚举线程失败: {e}")))?;
    rx.recv()
        .map_err(|_| AppError::Platform("设备枚举线程意外退出".into()))?
}

#[cfg(windows)]
fn enumerate_devices(direction: AudioDirection) -> Result<Vec<AudioDeviceInfo>> {
    use wasapi::{initialize_mta, DeviceEnumerator, Direction};

    let _mta = initialize_mta()
        .ok()
        .map_err(|e| AppError::Platform(format!("初始化音频 COM 失败: {e}")))?;
    let enumerator =
        DeviceEnumerator::new().map_err(|e| AppError::Platform(format!("枚举音频设备失败: {e}")))?;
    let dir = match direction {
        AudioDirection::Output => Direction::Render,
        AudioDirection::Input => Direction::Capture,
    };
    let default_name = enumerator
        .get_default_device(dir)
        .ok()
        .and_then(|d| d.get_friendlyname().ok())
        .unwrap_or_default();
    let list = enumerator
        .get_device_collection(dir)
        .map_err(|e| AppError::Platform(format!("枚举设备失败: {e}")))?;
    let count = list
        .get_nbr_devices()
        .map_err(|e| AppError::Platform(format!("读取设备数量失败: {e}")))?;
    let mut out = Vec::new();
    for idx in 0..count {
        let Ok(dev) = list.get_device_at_index(idx) else {
            continue;
        };
        let Ok(name) = dev.get_friendlyname() else {
            continue;
        };
        out.push(AudioDeviceInfo {
            is_default: name == default_name,
            name,
        });
    }
    out.sort_by(|a, b| b.is_default.cmp(&a.is_default).then(a.name.cmp(&b.name)));
    Ok(out)
}

#[cfg(not(windows))]
pub fn devices(_direction: AudioDirection) -> Result<Vec<AudioDeviceInfo>> {
    Err(AppError::Platform("面试助手音频采集仅支持 Windows".into()))
}

/* ---------- 采集线程（Windows 实现） ---------- */

/// 远端（环回）参考帧的共享缓冲。
/// 麦克风线程每次取最新一帧，让远端参考在时间上领先近端回声（因果性）。
#[derive(Default)]
pub struct FarEnd {
    inner: Mutex<VecDeque<Vec<f32>>>,
}

impl FarEnd {
    fn push(&self, frame: Vec<f32>) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(frame);
        while q.len() > 8 {
            q.pop_front();
        }
    }

    fn latest(&self) -> Option<Vec<f32>> {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let v = q.pop_back();
        q.clear();
        v
    }
}

/// 启动一路采集线程。
///
/// `tx` 每收到一个 20ms 包（PACKET_FRAMES×FRAME_SAMPLES 个 i16）就发一条；
/// `buffer` 同步累积原始 PCM；发送失败（接收端已关闭）返回 false 让线程退出。
#[cfg(windows)]
pub fn spawn_capture(
    source: AudioSource,
    device: Option<String>,
    runtime: Arc<StreamRuntime>,
    farend: Option<Arc<FarEnd>>,
    aec: bool,
    buffer: Arc<ChannelBuffer>,
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    ready: std::sync::mpsc::Sender<std::result::Result<(), String>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("ia-capture-{}", source.word()))
        .spawn(move || {
            let result = run_capture(
                source, device, &runtime, &buffer, &tx, farend.as_ref(), aec, &stop, &ready,
            );
            if let Err(e) = result {
                let _ = ready.send(Err(e.clone()));
                crate::diag::log(
                    "interview",
                    &format!("[{}] 采集线程退出: {e}", source.word()),
                );
            }
        })
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn run_capture(
    source: AudioSource,
    device: Option<String>,
    runtime: &Arc<StreamRuntime>,
    buffer: &Arc<ChannelBuffer>,
    tx: &tokio::sync::mpsc::Sender<Vec<u8>>,
    farend: Option<&Arc<FarEnd>>,
    aec: bool,
    stop: &Arc<std::sync::atomic::AtomicBool>,
    ready: &std::sync::mpsc::Sender<std::result::Result<(), String>>,
) -> std::result::Result<(), String> {
    use std::sync::atomic::Ordering;

    use wasapi::{initialize_mta, DeviceEnumerator, Direction, SampleType, StreamMode};

    // COM 按线程初始化，MTA 守卫要活到采集结束
    let _mta = initialize_mta()
        .ok()
        .map_err(|e| format!("初始化音频 COM 失败: {e}"))?;
    let enumerator =
        DeviceEnumerator::new().map_err(|e| format!("枚举音频设备失败: {e}"))?;
    let dir = match source {
        // 环回：拿「正在播放声音的设备」
        AudioSource::Loopback => Direction::Render,
        AudioSource::Microphone => Direction::Capture,
    };
    let dev = match device {
        Some(name) => {
            let list = enumerator
                .get_device_collection(dir)
                .map_err(|e| format!("枚举设备失败: {e}"))?;
            list.get_device_with_name(&name)
                .map_err(|e| format!("找不到设备 {name}: {e}"))?
        }
        None => enumerator
            .get_default_device(dir)
            .map_err(|e| format!("获取默认设备失败: {e}"))?,
    };
    let dev_name = dev.get_friendlyname().unwrap_or_else(|_| "<未知设备>".into());
    runtime.set_device(&dev_name);

    let mut client = dev
        .get_iaudioclient()
        .map_err(|e| format!("打开音频客户端失败: {e}"))?;
    // 环回必须沿用设备混音格式
    let fmt = client
        .get_mixformat()
        .map_err(|e| format!("读取设备混音格式失败: {e}"))?;
    let (_, min_hns) = client
        .get_device_period()
        .map_err(|e| format!("读取设备周期失败: {e}"))?;
    let src_rate = fmt.get_samplespersec();
    let channels = fmt.get_nchannels() as usize;
    let bits = fmt.get_bitspersample() as usize;
    let kind = fmt
        .get_subformat()
        .map_err(|e| format!("读取采样格式失败: {e}"))?;
    let is_float = matches!(&kind, SampleType::Float);
    let supported = (is_float && bits == 32) || (!is_float && (bits == 16 || bits == 32));
    if !supported {
        return Err(format!(
            "不支持的设备格式：{} / {}bit / {}ch（支持 f32、i16、i32）",
            if is_float { "float" } else { "int" },
            bits,
            channels
        ));
    }

    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_hns,
    };
    client
        .initialize_client(&fmt, Direction::Capture, mode, None)
        .map_err(|e| format!("初始化采集失败: {e}"))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|e| format!("创建采集事件失败: {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| format!("获取采集客户端失败: {e}"))?;
    client
        .start_stream()
        .map_err(|e| format!("启动采集流失败: {e}"))?;

    // 初始化全部完成：通知 ia_start 这一路已就绪（它靠这个信号做 5 秒超时判断）
    let _ = ready.send(Ok(()));

    // 麦克风一路建 AEC3：远端=环回，近端=麦克风
    let mut ap = if source == AudioSource::Microphone && aec {
        Some(build_aec()?)
    } else {
        None
    };

    crate::diag::log(
        "interview",
        &format!(
            "[{}] 设备={dev_name} 原始={src_rate}Hz/{channels}ch/{bits}bit → 16kHz/mono AEC={}",
            source.word(),
            ap.is_some()
        ),
    );

    let mut deque: VecDeque<u8> = VecDeque::new();
    let mut mono: Vec<f32> = Vec::new();
    let mut resampled: Vec<f32> = Vec::new();
    let mut resampler = LinearResampler::new(src_rate, TARGET_RATE);
    let mut frame_buf: Vec<f32> = Vec::new();
    let mut packet = Packetizer::default();
    let mut near_delay: VecDeque<Vec<f32>> = VecDeque::new();
    let block_align = channels * bits / 8;

    while !stop.load(Ordering::SeqCst) {
        capture
            .read_from_device_to_deque(&mut deque)
            .map_err(|e| format!("读取音频失败: {e}"))?;
        while deque.len() >= block_align {
            let mut sum = 0.0f32;
            for _ in 0..channels {
                let sample = if is_float {
                    let mut b = [0u8; 4];
                    for slot in b.iter_mut() {
                        *slot = deque.pop_front().unwrap_or(0);
                    }
                    f32::from_le_bytes(b)
                } else if bits == 16 {
                    let mut b = [0u8; 2];
                    for slot in b.iter_mut() {
                        *slot = deque.pop_front().unwrap_or(0);
                    }
                    i16::from_le_bytes(b) as f32 / 32768.0
                } else {
                    let mut b = [0u8; 4];
                    for slot in b.iter_mut() {
                        *slot = deque.pop_front().unwrap_or(0);
                    }
                    i32::from_le_bytes(b) as f32 / 2_147_483_648.0
                };
                sum += sample;
            }
            mono.push(sum / channels as f32);
        }
        if !mono.is_empty() {
            resampled.clear();
            resampler.push(&mono, &mut resampled);
            mono.clear();
            frame_buf.extend_from_slice(&resampled);
        }

        while frame_buf.len() >= FRAME_SAMPLES {
            let frame: Vec<f32> = frame_buf.drain(..FRAME_SAMPLES).collect();
            let frame = match source {
                AudioSource::Loopback => {
                    if let Some(far) = farend {
                        far.push(frame.clone());
                    }
                    frame
                }
                AudioSource::Microphone => {
                    near_delay.push_back(frame);
                    // 近端先攒够 NEAR_DELAY_FRAMES，保证远端参考在时间上领先
                    if near_delay.len() <= NEAR_DELAY_FRAMES {
                        continue;
                    }
                    let near = near_delay.pop_front().unwrap_or_default();
                    match ap.as_mut() {
                        Some(ap) => {
                            let far = farend
                                .and_then(|f| f.latest())
                                .unwrap_or_else(|| vec![0.0; FRAME_SAMPLES]);
                            process_aec(ap, &far, &near)?
                        }
                        None => near,
                    }
                }
            };
            if let Some(pcm) = packet.push_frame(&frame) {
                if !emit(runtime, buffer, tx, stop, pcm) {
                    // 接收端关闭或会话停止：emit 内部已打日志，这里安静退出
                    let _ = client.stop_stream();
                    return Ok(());
                }
            }
        }
        // 按设备周期取数据：等太久会把音频攒成一批，白白增加切段延迟
        let _ = event.wait_for_event(10);
    }
    let _ = client.stop_stream();
    Ok(())
}

/// 电平 + 计数 + 写缓冲 + 发包。返回 false 表示接收端关闭或会话停止。
///
/// 通道满时小睡重试而不是 blocking_send：blocking_send 在接收端卡住时会
/// 永久阻塞采集线程（连停止标志都检查不到），而且死的时候一条日志都没有。
/// 这里两条失败路径都会打日志，方便从日志区分「接收端关闭」和「接收端不消费」。
fn emit(
    runtime: &Arc<StreamRuntime>,
    buffer: &Arc<ChannelBuffer>,
    tx: &tokio::sync::mpsc::Sender<Vec<u8>>,
    stop: &Arc<std::sync::atomic::AtomicBool>,
    pcm: Vec<i16>,
) -> bool {
    use std::sync::atomic::Ordering;

    let level = rms_level(&pcm);
    runtime.level.store(level, Ordering::SeqCst);
    let packets = runtime.packets.fetch_add(1, Ordering::SeqCst) + 1;
    // 每 2 秒（50 包）打一条电平：用来区分「设备静音 / 没权限」和「有声但没切到段」
    if packets % 50 == 0 {
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        crate::diag::log(
            "interview",
            &format!(
                "stream={} role={} 电平 packets={} level={} peak={}（level 是 dBFS 标度，全 0 才是数字静音）",
                runtime.source.word(),
                runtime.source.role(),
                packets,
                level,
                peak
            ),
        );
    }
    buffer.push(&pcm);
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut waits = 0u32;
    loop {
        if stop.load(Ordering::SeqCst) {
            crate::diag::log(
                "interview",
                &format!("[{}] 会话停止，采集线程退出 packets={}", runtime.source.word(), packets),
            );
            return false;
        }
        match tx.try_send(bytes.clone()) {
            Ok(()) => return true,
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                // 接收端活着但暂时不消费（主控在做意图分析）：背压等待
                waits += 1;
                if waits == 1 || waits % 250 == 0 {
                    crate::diag::log(
                        "interview",
                        &format!(
                            "[{}] 通道已满 {}ms，等待主控消费 packets={}（长时间满说明主控任务卡住）",
                            runtime.source.word(),
                            waits * 4,
                            packets
                        ),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(4));
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                crate::diag::log(
                    "interview",
                    &format!("[{}] 接收端已关闭，采集线程退出 packets={}", runtime.source.word(), packets),
                );
                return false;
            }
        }
    }
}

#[cfg(windows)]
fn build_aec() -> std::result::Result<sonora::AudioProcessing, String> {
    use sonora::config::EchoCanceller;
    use sonora::{AudioProcessing, Config, StreamConfig};

    let config = Config {
        echo_canceller: Some(EchoCanceller::default()),
        ..Default::default()
    };
    Ok(AudioProcessing::builder()
        .config(config)
        .capture_config(StreamConfig::new(TARGET_RATE, 1))
        .render_config(StreamConfig::new(TARGET_RATE, 1))
        .build())
}

#[cfg(windows)]
fn process_aec(
    ap: &mut sonora::AudioProcessing,
    far: &[f32],
    near: &[f32],
) -> std::result::Result<Vec<f32>, String> {
    let mut render_out = vec![0.0f32; FRAME_SAMPLES];
    let mut capture_out = vec![0.0f32; FRAME_SAMPLES];
    ap.process_render_f32(&[far], &mut [&mut render_out[..]])
        .map_err(|e| format!("AEC 远端处理失败: {e}"))?;
    ap.process_capture_f32(&[near], &mut [&mut capture_out[..]])
        .map_err(|e| format!("AEC 近端处理失败: {e}"))?;
    Ok(capture_out)
}

/// 线性插值重采样：48k/44.1k → 16k。
struct LinearResampler {
    step: f64,
    acc: f64,
    prev: f32,
    has_prev: bool,
}

impl LinearResampler {
    fn new(src: u32, dst: u32) -> Self {
        Self {
            step: src as f64 / dst as f64,
            acc: 0.0,
            prev: 0.0,
            has_prev: false,
        }
    }

    fn push(&mut self, src: &[f32], out: &mut Vec<f32>) {
        for &cur in src {
            if !self.has_prev {
                self.prev = cur;
                self.has_prev = true;
                continue;
            }
            self.acc += 1.0;
            while self.acc >= self.step {
                self.acc -= self.step;
                let t = (1.0 - self.acc / self.step) as f32;
                out.push(self.prev + (cur - self.prev) * t);
            }
            self.prev = cur;
        }
    }
}

#[derive(Default)]
struct Packetizer {
    pcm: Vec<i16>,
}

impl Packetizer {
    fn push_frame(&mut self, frame: &[f32]) -> Option<Vec<i16>> {
        for &s in frame {
            self.pcm.push(to_i16(s));
        }
        if self.pcm.len() >= FRAME_SAMPLES * PACKET_FRAMES {
            Some(self.pcm.drain(..).collect())
        } else {
            None
        }
    }
}

fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0) as i16
}

/// 电平映射成 0–1000，用 dBFS 而不是线性 RMS。
///
/// 线性映射下安静环境（rms 0.0003）乘 3000 取整还是 0，看起来像「麦克风没声音」；
/// dB 标度把 -80dB（≈ 数字噪声底）到 0dB 铺满整个刻度。
pub fn rms_level(packet: &[i16]) -> u32 {
    if packet.is_empty() {
        return 0;
    }
    let sum: f64 = packet
        .iter()
        .map(|&s| {
            let x = s as f64 / 32768.0;
            x * x
        })
        .sum();
    let rms = (sum / packet.len() as f64).sqrt();
    if rms <= 1e-7 {
        // 全零 = 数字静音（设备被禁用 / 被系统屏蔽）
        return 0;
    }
    let dbfs = 20.0 * rms.log10();
    (((dbfs + 80.0) / 80.0) * 1000.0).clamp(0.0, 1000.0) as u32
}

/* ---------- 本地能量 VAD 切段 ---------- */

/// VAD 阈值（dBFS 标度 0-1000）：
/// 高于 SPEECH_ON 判有声，低于 SPEECH_OFF 持续 SPEECH_SILENCE_MS 判段尾。
/// 迟滞双阈值防止呼吸声在阈值附近反复抖动。
pub const SPEECH_ON: u32 = 420; // ≈ -46 dBFS
pub const SPEECH_OFF: u32 = 300; // ≈ -56 dBFS
pub const SPEECH_SILENCE_MS: u64 = 800;
/// 短于这个时长的段不发给主控（按钮声、咳嗽）
pub const SEGMENT_MIN_MS: u64 = 500;
/// 超长强制切段（一段话最多这么久，防止 VAD 卡在有声状态）。
///
/// 25 秒 ≈ 800KB 的 wav，base64 约 1MB；原来是 60 秒（2.5MB），
/// 一段长独白会把主控的上行和 prefill 都拖到几秒。
pub const SEGMENT_MAX_MS: u64 = 25_000;

/// 考官通道的能量切段器：吃 20ms 包（dBFS 电平 + PCM），吐完整语音段。
pub struct Segmenter {
    active: bool,
    segment: Vec<i16>,
    voiced_ms: u64,
    silence_ms: u64,
}

impl Segmenter {
    pub fn new() -> Self {
        Self {
            active: false,
            segment: Vec::new(),
            voiced_ms: 0,
            silence_ms: 0,
        }
    }

    /// 喂一个 20ms 包。段结束时返回整段 PCM（16k mono i16）。
    pub fn feed(&mut self, pcm: &[i16], level: u32) -> Option<Vec<i16>> {
        let ms = PACKET_MS;
        if !self.active {
            if level >= SPEECH_ON {
                self.active = true;
                self.segment.clear();
                self.voiced_ms = ms;
                self.silence_ms = 0;
                self.segment.extend_from_slice(pcm);
            }
            return None;
        }
        self.segment.extend_from_slice(pcm);
        if level >= SPEECH_OFF {
            self.voiced_ms += ms;
            self.silence_ms = 0;
        } else {
            self.silence_ms += ms;
        }
        let segment_ms = (self.segment.len() as u64 * 1000) / TARGET_RATE as u64;
        let force = segment_ms >= SEGMENT_MAX_MS;
        let settled = self.silence_ms >= SPEECH_SILENCE_MS && self.voiced_ms >= SEGMENT_MIN_MS;
        if force || settled {
            self.active = false;
            let out = std::mem::take(&mut self.segment);
            self.voiced_ms = 0;
            self.silence_ms = 0;
            // 超长强制切段一定交出去；正常收尾段已在 settled 里保证最短时长
            return Some(out);
        }
        None
    }
}

impl Default for Segmenter {
    fn default() -> Self {
        Self::new()
    }
}

/// 把 i16 PCM 编码成 16k/mono/16bit 的完整 WAV 文件（进多模态模型用）。
pub fn pcm_to_wav(samples: &[i16]) -> Vec<u8> {
    let data_len = samples.len() * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt 块长度
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // 单声道
    out.extend_from_slice(&TARGET_RATE.to_le_bytes());
    out.extend_from_slice(&(TARGET_RATE * 2).to_le_bytes()); // 字节率 = rate * block_align
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header() {
        let pcm = vec![0i16; 1600]; // 100ms
        let wav = pcm_to_wav(&pcm);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 3200);
    }

    #[test]
    fn segmenter_hysteresis() {
        let mut seg = Segmenter::new();
        let loud = vec![1000i16; PACKET_FRAMES * FRAME_SAMPLES];
        let quiet = vec![0i16; PACKET_FRAMES * FRAME_SAMPLES];
        // 安静包不切段
        assert!(seg.feed(&quiet, 100).is_none());
        // 一包响声进入有声态
        assert!(seg.feed(&loud, 700).is_none());
        // 响声太短：800ms 静音后段被丢弃
        let mut out = None;
        for _ in 0..50 {
            out = seg.feed(&quiet, 100);
        }
        assert!(out.is_none());
        // 足够长的有声段：800ms 静音后切段
        assert!(seg.feed(&loud, 700).is_none());
        for _ in 0..30 {
            assert!(seg.feed(&loud, 700).is_none());
        }
        for i in 0..50 {
            out = seg.feed(&quiet, 100);
            if i < 39 {
                assert!(out.is_none());
            }
        }
        let segment = out.expect("应切出语音段");
        let ms = segment.len() * 1000 / TARGET_RATE as usize;
        assert!(ms > 500, "段长 {ms}ms 应超过最小段长");
    }
}
