//! 运行时模块仓库：把大型第三方工具链做成「热下载安装」的模块，主包保持轻量。
//!
//! 安装目录：`<安装目录>/mod/<name>/`（与卸载器的清理逻辑对应，见 nsis/hooks.nsh）。
//! 每个模块一份 manifest（版本 / 下载源 / 体积 / 自检文件），安装流程四段：
//! 下载（流式 + 进度事件）→ 解压（zip CRC 自校验）→ 自检 → 落版本标记。
//!
//! 每一个细节都双通道记录：`mod/logs/<name>.log` 落盘（卸载后仍可排查）+
//! ModEvent::Log 实时推给前端日志面板。失败如实报错，不做半成品安装
//! （下载文件用 .part 后缀，只有自检通过才落版本标记）。

use crate::error::{AppError, Result};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;
use tauri::ipc::Channel;

/// 前端模块事件（安装过程每个阶段的进度与日志）
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type")]
pub enum ModEvent {
    Stage { stage: String },
    Progress { received: u64, total: Option<u64> },
    Log { line: String, ts_ms: u64 },
    Done { version: String },
    Error { message: String },
}

/// 模块清单条目（对外仅暴露状态摘要，不泄漏结构）
#[derive(Clone, Copy)]
pub(crate) struct ModuleSpec {
    name: &'static str,
    title: &'static str,
    version: &'static str,
    /// 官方发布 zip 的直链
    url: &'static str,
    /// 安装后必须存在的自检文件（相对模块根目录）
    check_file: &'static str,
    /// 展示用体积（MB，进度条 hint）
    size_hint_mb: u64,
}

/// 模块清单（当前只有 Lean 4；新增模块往 MODS 加条目即可，命令层无感知）
const MODS: [ModuleSpec; 1] = [ModuleSpec {
    name: "lean",
    title: "Lean 4 定理证明器（数学公式与定理验证）",
    version: "4.21.0",
    url: "https://github.com/leanprover/lean4/releases/download/v4.21.0/lean-4.21.0-windows.zip",
    check_file: "bin/lean.exe",
    size_hint_mb: 300,
}];

pub(crate) fn spec(name: &str) -> Result<&'static ModuleSpec> {
    MODS
        .iter()
        .find(|m| m.name == name)
        .ok_or_else(|| AppError::Api(format!("未知模块：{name}")))
}

// ---------- 目录与状态 ----------

/// 安装目录下 mod/（exe 同级；卸载器按 $INSTDIR\mod 清理）
pub fn mod_base() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| AppError::Io(format!("定位安装目录失败: {e}")))?;
    let dir = exe
        .parent()
        .ok_or_else(|| AppError::Io("无法定位安装目录".into()))?
        .join("mod");
    Ok(dir)
}

fn module_dir(name: &str) -> Result<PathBuf> {
    Ok(mod_base()?.join(name))
}

fn logs_dir() -> Result<PathBuf> {
    Ok(mod_base()?.join("logs"))
}

/// 模块自检文件路径（lean → mod/lean/bin/lean.exe），供工具层判定可用性
pub fn check_file_path(name: &str) -> Result<PathBuf> {
    let s = spec(name)?;
    Ok(module_dir(name)?.join(s.check_file))
}

/// 已安装版本（读 mod-version.txt）
pub fn installed_version(name: &str) -> Option<String> {
    let v = std::fs::read_to_string(module_dir(name).ok()?.join("mod-version.txt")).ok()?;
    let v = v.trim().to_string();
    if v.is_empty() { None } else { Some(v) }
}

/// 单条模块状态（前端卡片）
#[derive(Serialize)]
pub struct ModStatus {
    pub name: &'static str,
    pub title: &'static str,
    /// 清单里的最新版本（有更新时前端提示）
    pub latest_version: &'static str,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub size_hint_mb: u64,
}

pub fn status() -> Vec<ModStatus> {
    MODS
        .iter()
        .map(|m| ModStatus {
            name: m.name,
            title: m.title,
            latest_version: m.version,
            installed: installed_version(m.name).is_some(),
            installed_version: installed_version(m.name),
            size_hint_mb: m.size_hint_mb,
        })
        .collect()
}

// ---------- 并发与停止 ----------

/// 正在安装的模块（同一模块不允许并发装两份）
static INSTALLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
/// 停止标记（卸载/关窗时中断下载与解压）
static STOPS: LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn try_register(name: &str) -> Option<Arc<AtomicBool>> {
    let mut g = INSTALLING.lock().unwrap();
    if g.contains(name) {
        return None;
    }
    g.insert(name.to_string());
    let stop = Arc::new(AtomicBool::new(false));
    STOPS.lock().unwrap().insert(name.to_string(), stop.clone());
    Some(stop)
}

fn unregister(name: &str) {
    INSTALLING.lock().unwrap().remove(name);
    STOPS.lock().unwrap().remove(name);
}

pub fn request_stop(name: &str) {
    if let Some(s) = STOPS.lock().unwrap().get(name) {
        s.store(true, Ordering::SeqCst);
    }
}

// ---------- 日志 ----------

fn ts_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 日志双通道：追加到 mod/logs/<name>.log + 实时事件
fn log_line(name: &str, channel: Option<&Channel<ModEvent>>, msg: &str) {
    let t = ts_ms();
    let line = format!("[{t}] {msg}");
    if let Ok(dir) = logs_dir() {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("{name}.log")))
        {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }
    if let Some(ch) = channel {
        let _ = ch.send(ModEvent::Log { line: msg.to_string(), ts_ms: t });
    }
}

// ---------- 安装 ----------

/// 完整安装流程（在 spawn 的任务里跑；每个阶段都有事件与日志）
pub async fn install(name: &str, channel: Channel<ModEvent>) -> Result<()> {
    let s = spec(name)?;
    let Some(stop) = try_register(name) else {
        return Err(AppError::Api("该模块正在安装中".into()));
    };
    let ch = &channel;
    let result = (|| async {
        let started = Instant::now();
        log_line(name, Some(ch), &format!("开始安装 {} v{}：{}", s.name, s.version, s.title));
        let dir = module_dir(name)?;
        std::fs::create_dir_all(&dir).map_err(|e| {
            AppError::Io(format!(
                "创建 {} 失败: {e}（若软件装在 Program Files，热安装需要管理员权限，请把软件装到可写目录）",
                dir.display()
            ))
        })?;
        log_line(name, Some(ch), &format!("模块目录：{}", dir.display()));

        // 权限探测：能写才继续，避免下完 300MB 才发现装不进去
        let probe = dir.join(".probe");
        std::fs::write(&probe, b"ok")
            .map_err(|e| AppError::Io(format!("目录不可写: {e}")))?;
        let _ = std::fs::remove_file(&probe);
        log_line(name, Some(ch), "目录可写，开始下载");

        // 下载（流式，每 256KB 推一次进度）
        ch.send(ModEvent::Stage { stage: "download".into() })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| AppError::Http(format!("构建下载器失败: {e}")))?;
        log_line(name, Some(ch), &format!("GET {}", s.url));
        let mut resp = http
            .get(s.url)
            .send()
            .await
            .map_err(|e| AppError::Http(format!("下载请求失败: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Http(format!(
                "下载失败：HTTP {}（{}）",
                resp.status(),
                s.url
            )));
        }
        let total = resp.content_length();
        log_line(
            name,
            Some(ch),
            &format!(
                "响应 {}，总大小 {}",
                resp.status(),
                total.map(|t| format!("{t} bytes")).unwrap_or_else(|| "未知".into())
            ),
        );
        let zip_path = dir.join(format!("{}.zip", s.name));
        let part_path = dir.join(format!("{}.zip.part", s.name));
        let mut file = std::fs::File::create(&part_path)
            .map_err(|e| AppError::Io(format!("创建临时文件失败: {e}")))?;
        let mut received: u64 = 0;
        let mut next_mark: u64 = 0;
        loop {
            if stop.load(Ordering::SeqCst) {
                let _ = std::fs::remove_file(&part_path);
                return Err(AppError::Api("安装已取消".into()));
            }
            let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| AppError::Http(format!("下载中断: {e}")))?
            else {
                break;
            };
            file.write_all(&chunk)
                .map_err(|e| AppError::Io(format!("写临时文件失败: {e}")))?;
            received += chunk.len() as u64;
            if received >= next_mark {
                ch.send(ModEvent::Progress { received, total })
                    .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;
                next_mark = received + 256 * 1024;
            }
        }
        file.sync_all().ok();
        drop(file);
        log_line(
            name,
            Some(ch),
            &format!("下载完成：{received} bytes，耗时 {:.1}s", started.elapsed().as_secs_f32()),
        );
        std::fs::rename(&part_path, &zip_path)
            .map_err(|e| AppError::Io(format!("固化 zip 失败: {e}")))?;

        // 解压（zip CRC 校验随解压进行）
        ch.send(ModEvent::Stage { stage: "extract".into() })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;
        log_line(name, Some(ch), &format!("解压 {}", zip_path.display()));
        let f = std::fs::File::open(&zip_path)
            .map_err(|e| AppError::Io(format!("打开 zip 失败: {e}")))?;
        let mut archive = zip::ZipArchive::new(f)
            .map_err(|e| AppError::Store(format!("zip 打开失败（CRC 或格式损坏）: {e}")))?;
        // 官方 zip 有一层顶层目录（如 lean-4.21.0-windows/），自动剥掉
        let strip = archive
            .file_names()
            .next()
            .and_then(|n| n.split(['/', '\\']).next().map(|s| s.to_string()))
            .unwrap_or_default();
        log_line(name, Some(ch), &format!("顶层目录剥离：{strip:?}，共 {} 项", archive.len()));
        let mut files = 0usize;
        for i in 0..archive.len() {
            if stop.load(Ordering::SeqCst) {
                return Err(AppError::Api("安装已取消".into()));
            }
            let mut entry = archive.by_index(i).map_err(|e| {
                AppError::Store(format!("zip 第 {i} 项读取失败（CRC 校验未过）: {e}"))
            })?;
            let raw = entry.name().replace('\\', "/");
            let rel = raw
                .strip_prefix(&format!("{strip}/"))
                .unwrap_or(&raw)
                .to_string();
            if rel.is_empty() || rel.ends_with('/') {
                continue;
            }
            if rel.contains("..") || rel.starts_with('/') {
                return Err(AppError::Store(format!("zip 内出现不安全路径：{raw}")));
            }
            let target = dir.join(&rel);
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)
                    .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", p.display())))?;
            }
            let mut out = std::fs::File::create(&target)
                .map_err(|e| AppError::Io(format!("创建 {} 失败: {e}", target.display())))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| AppError::Store(format!("解压 {rel} 失败: {e}")))?;
            files += 1;
            if files % 200 == 0 {
                log_line(name, Some(ch), &format!("已解压 {files} 个文件…"));
            }
        }
        log_line(name, Some(ch), &format!("解压完成：{files} 个文件"));

        // 自检
        ch.send(ModEvent::Stage { stage: "verify".into() })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;
        let check = dir.join(s.check_file);
        if !check.is_file() {
            return Err(AppError::Store(format!(
                "自检失败：{} 不存在（发行版结构可能变了，需要更新模块清单）",
                s.check_file
            )));
        }
        log_line(name, Some(ch), &format!("自检通过：{}", check.display()));

        // 版本标记 + 清理 zip
        std::fs::write(dir.join("mod-version.txt"), s.version)
            .map_err(|e| AppError::Io(format!("写版本标记失败: {e}")))?;
        let _ = std::fs::remove_file(&zip_path);
        log_line(name, Some(ch), &format!("安装完成 v{}（总耗时 {:.1}s）", s.version, started.elapsed().as_secs_f32()));
        ch.send(ModEvent::Done { version: s.version.to_string() })
            .map_err(|e| AppError::Api(format!("事件推送失败: {e}")))?;
        Ok(())
    })()
    .await;

    unregister(name);
    if let Err(e) = &result {
        log_line(name, Some(ch), &format!("安装失败：{e}"));
        let _ = ch.send(ModEvent::Error { message: e.to_string() });
    }
    result
}

/// 卸载（应用内）：删除模块目录；日志保留在 mod/logs（不随模块删除，便于回查）
pub fn remove(name: &str) -> Result<()> {
    let s = spec(name)?;
    request_stop(name);
    let dir = module_dir(name)?;
    if !dir.exists() {
        return Err(AppError::Store(format!("模块未安装：{}", s.title)));
    }
    std::fs::remove_dir_all(&dir).map_err(|e| {
        AppError::Io(format!("删除 {} 失败: {e}（文件被占用时请先关闭相关功能）", dir.display()))
    })?;
    log_line(name, None, &format!("模块已卸载：{}", dir.display()));
    Ok(())
}

/// 读取安装日志尾部（前端打开面板时先回填）
pub fn logs_tail(name: &str, max_lines: usize) -> Result<Vec<String>> {
    spec(name)?;
    let path = logs_dir()?.join(format!("{name}.log"));
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| AppError::Io(format!("读取日志失败: {e}")))?;
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    Ok(lines[start..].iter().map(|s| s.to_string()).collect())
}

/// 模块名校验（只能字母数字与连字符，防路径穿越）
pub fn validate_name(name: &str) -> Result<()> {
    let _ = spec(name)?;
    if name.chars().any(|c| !c.is_ascii_alphanumeric() && c != '-') {
        return Err(AppError::Api("非法模块名".into()));
    }
    Ok(())
}
