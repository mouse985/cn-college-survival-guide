//! 禁网工具：对指定 exe 加 Windows 防火墙 block 规则（出入站各一条）。
//!
//! 安全边界（这是本模块存在的前提，改任何一行都要对照）：
//! - 规则名固定 `qingqian-netblock-` 前缀：枚举、开关、删除只操作自己创建的规则，
//!   绝不碰用户或其它软件的防火墙规则；
//! - 规则只按 program 路径匹配单个 exe，不涉及端口/协议/IP → 系统与其它程序的网络零影响；
//! - 热开关 = 取回规则对象改 `Enabled`（COM 属性翻转），不删规则、瞬时生效、随时恢复；
//! - 写规则走官方 COM API `INetFwPolicy2`（不走 netsh 命令行：netsh 的参数解析
//!   对引号/空格敏感，且错误文本写 stdout 不可靠，失败只剩退出码）；
//! - 规则本体持久在 Windows 防火墙里（重启后仍生效），`netblock.json`
//!   （app_data_dir）只是 UI 清单；两者不一致时以 netsh 校验结果为准；
//! - 规则写入需要管理员：未提权时所有写操作直接报错，由前端引导
//!   `netblock_relaunch_elevated` 一键提权重启（避免每次操作弹 UAC）。
//!
//! 平台边界：仅 Windows 桌面端有实际实现；其它平台所有命令返回明确错误
//! （与 `system_location` 同款 `#[cfg]` 写法，命令本身全平台编译注册）。

use crate::error::{AppError, Result};
use serde::{Deserialize, Serialize};

#[cfg(windows)]
use windows::Win32::NetworkManagement::WindowsFirewall::INetFwPolicy2;

/// 规则名前缀：本模块的一切枚举与删除都只匹配这个前缀。
const RULE_PREFIX: &str = "qingqian-netblock-";
/// UI 清单文件名（app_data_dir 下）。
const LIST_FILE: &str = "netblock.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetBlockEntry {
    /// 规则名核心段（`<slug>-<hash>`），完整规则名 = 前缀 + id + `-in/-out`
    pub id: String,
    /// 展示名（exe 文件名或注册表 DisplayName）
    pub name: String,
    /// 被禁网的 exe 完整路径（防火墙规则的 program 匹配值）
    pub path: String,
    /// 热开关：true = 阻断中，false = 已暂停（规则保留但 enable=no）
    pub enabled: bool,
    pub added_at: i64,
    /// 提权态下经 netsh 校验两条规则确实还在防火墙里；普通权限下无法读取，为 false
    pub verified: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetBlockStatus {
    pub platform: String,
    pub elevated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetBlockProcess {
    pub pid: u32,
    pub name: String,
    /// 完整路径；受保护/系统进程可能读不到 → None（前端禁用「禁网」按钮）
    pub path: Option<String>,
    /// 路径位于系统目录（%SystemRoot% 下）
    pub system: bool,
    /// 同路径多实例合并后的数量
    pub instances: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetBlockApp {
    /// 注册表 DisplayName
    pub name: String,
    /// 解析出的主程序 exe（DisplayIcon 优先，其次安装目录下唯一的顶层 exe）
    pub exe: Option<String>,
    pub location: String,
    pub publisher: Option<String>,
}

// ---------------------------------------------------------------- 清单读写

fn list_path(_app: &tauri::AppHandle) -> Result<std::path::PathBuf> {
    // 禁网清单是设备级规则，归共享区
    Ok(crate::paths::shared()?.join(LIST_FILE))
}

fn load_list(path: &std::path::Path) -> Vec<NetBlockEntry> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_list(path: &std::path::Path, list: &[NetBlockEntry]) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(list).map_err(|e| AppError::Io(e.to_string()))?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// exe 路径 → 规则名核心段：文件名里的非 ASCII 字母数字一律折叠成 `-`，
/// 再拼路径哈希 8 位十六进制避免同名冲突。
fn slug_id(path: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let stem = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut slug: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if slug.is_empty() {
        slug = "app".into();
    }
    slug.truncate(24);
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    format!("{slug}-{:08x}", hasher.finish())
}

fn rule_names(id: &str) -> (String, String) {
    (
        format!("{RULE_PREFIX}{id}-in"),
        format!("{RULE_PREFIX}{id}-out"),
    )
}

// ---------------------------------------------------------------- netsh 执行

#[cfg(windows)]
fn require_elevated() -> Result<()> {
    if crate::system_location::is_elevated() {
        Ok(())
    } else {
        Err(AppError::NetBlock(
            "需要管理员权限：请先以管理员身份重启应用".into(),
        ))
    }
}

/// netsh 只用于只读的存在性校验，退出码即答案，不做输出解析。
#[cfg(windows)]
fn run_netsh(args: &[String]) -> Result<std::process::Output> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    std::process::Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| AppError::NetBlock(format!("netsh 启动失败: {e}")))
}

/// 规则是否存在（`show rule name=` 命中返回 0，未命中非 0）
#[cfg(windows)]
fn rule_exists(name: &str) -> Result<bool> {
    let out = run_netsh(&[
        "advfirewall".into(),
        "firewall".into(),
        "show".into(),
        "rule".into(),
        format!("name={name}"),
    ])?;
    Ok(out.status.success())
}

/// 本线程初始化 COM → 创建 INetFwPolicy2 → 执行写操作 → 按需 CoUninitialize。
#[cfg(windows)]
fn with_firewall<T>(step: &str, f: impl FnOnce(&INetFwPolicy2) -> Result<T>) -> Result<T> {
    use windows::Win32::NetworkManagement::WindowsFirewall::{NetFwPolicy2, INetFwPolicy2};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };

    unsafe {
        // 线程可能已被初始化成别的套间模式（RPC_E_CHANGED_MODE）：此时 COM 依旧可用
        let init: windows::core::HRESULT = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let owned = init.is_ok();
        let outcome = (|| {
            let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| {
                    AppError::NetBlock(format!("{step} 失败：防火墙服务不可用（{e}）"))
                })?;
            f(&policy)
        })();
        if owned {
            CoUninitialize();
        }
        outcome
    }
}

#[cfg(windows)]
fn add_rule(name: &str, dir: &str, path: &str) -> Result<()> {
    use windows::Win32::Foundation::VARIANT_TRUE;
    use windows::Win32::NetworkManagement::WindowsFirewall::{
        NetFwRule, INetFwRule, NET_FW_ACTION_BLOCK, NET_FW_PROFILE2_ALL,
        NET_FW_RULE_DIR_IN, NET_FW_RULE_DIR_OUT,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    use windows::core::{BSTR, Result as ComResult};

    let step = format!("写入 {dir} 规则 {name}");
    with_firewall(&step, |policy| -> Result<()> {
        let write = || -> ComResult<()> {
            unsafe {
                let rule: INetFwRule =
                    CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
                rule.SetName(&BSTR::from(name))?;
                rule.SetDescription(&BSTR::from(format!("青签禁网 · {dir} · 只匹配该程序")))?;
                rule.SetApplicationName(&BSTR::from(path))?;
                rule.SetDirection(if dir == "in" {
                    NET_FW_RULE_DIR_IN
                } else {
                    NET_FW_RULE_DIR_OUT
                })?;
                rule.SetAction(NET_FW_ACTION_BLOCK)?;
                rule.SetEnabled(VARIANT_TRUE)?;
                rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
                policy.Rules()?.Add(&rule)?;
            }
            Ok(())
        };
        write().map_err(|e| AppError::NetBlock(format!("{step} 失败: {e}")))
    })
}

#[cfg(windows)]
fn set_rule_enable(name: &str, enabled: bool) -> Result<()> {
    use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
    use windows::core::{BSTR, Result as ComResult};

    let step = format!("切换规则 {name}");
    with_firewall(&step, |policy| -> Result<()> {
        let toggle = || -> ComResult<()> {
            unsafe {
                let rule = policy.Rules()?.Item(&BSTR::from(name))?;
                rule.SetEnabled(if enabled { VARIANT_TRUE } else { VARIANT_FALSE })?;
            }
            Ok(())
        };
        toggle()
            .map_err(|e| AppError::NetBlock(format!("{step} 失败（规则未找到？）: {e}")))
    })
}

#[cfg(windows)]
fn delete_rule(name: &str) -> Result<()> {
    use windows::core::{BSTR, Result as ComResult};

    let step = format!("删除规则 {name}");
    with_firewall(&step, |policy| -> Result<()> {
        let remove = || -> ComResult<()> {
            unsafe { policy.Rules()?.Remove(&BSTR::from(name)) }
        };
        match remove() {
            Ok(()) => Ok(()),
            Err(e) => {
                // 规则可能已被用户在系统里手动删除：确认真的不存在才算幂等成功
                if rule_exists(name)? {
                    Err(AppError::NetBlock(format!("{step} 失败: {e}")))
                } else {
                    Ok(())
                }
            }
        }
    })
}

// ---------------------------------------------------------------- 命令

/// 提权状态与平台信息：前端据此渲染「管理员/普通权限」徽标与引导卡。
#[tauri::command]
pub async fn netblock_status() -> Result<NetBlockStatus> {
    tauri::async_runtime::spawn_blocking(|| NetBlockStatus {
        platform: std::env::consts::OS.to_string(),
        #[cfg(windows)]
        elevated: crate::system_location::is_elevated(),
        #[cfg(not(windows))]
        elevated: false,
    })
    .await
    .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))
}

/// 弹出系统文件选择框挑一个 exe（桌面端；`rfd` 挂在非安卓依赖块上）。
#[tauri::command]
pub async fn netblock_pick_exe() -> Result<Option<String>> {
    #[cfg(not(target_os = "android"))]
    {
        tauri::async_runtime::spawn_blocking(|| {
            rfd::FileDialog::new()
                .add_filter("可执行文件", &["exe"])
                .set_title("选择要禁网的程序")
                .pick_file()
                .map(|p| p.to_string_lossy().to_string())
        })
        .await
        .map_err(|e| AppError::NetBlock(format!("文件选择失败: {e}")))
    }
    #[cfg(target_os = "android")]
    {
        Err(AppError::NetBlock("禁网工具仅支持 Windows 桌面端".into()))
    }
}

/// 枚举运行中进程（同路径多实例合并；系统目录进程打 system 标记）。
#[tauri::command]
pub async fn netblock_list_processes() -> Result<Vec<NetBlockProcess>> {
    tauri::async_runtime::spawn_blocking(list_processes)
        .await
        .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
}

/// 枚举已安装程序（注册表 Uninstall 项，解析出主程序 exe）。
#[tauri::command]
pub async fn netblock_list_installed() -> Result<Vec<NetBlockApp>> {
    tauri::async_runtime::spawn_blocking(list_installed)
        .await
        .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
}

/// 已禁网清单：读 `netblock.json`；提权态下逐条 netsh 校验规则仍在防火墙里。
#[tauri::command]
pub async fn netblock_rules(app: tauri::AppHandle) -> Result<Vec<NetBlockEntry>> {
    tauri::async_runtime::spawn_blocking(move || -> Result<Vec<NetBlockEntry>> {
        let path = list_path(&app)?;
        let mut list = load_list(&path);
        #[cfg(windows)]
        {
            if crate::system_location::is_elevated() {
                for entry in &mut list {
                    let (rin, rout) = rule_names(&entry.id);
                    entry.verified = rule_exists(&rin)? && rule_exists(&rout)?;
                }
                // 不在此处删除 verified=false 的条目：规则可能被用户在系统里手动移除，
                // 要如实显示「规则缺失」，让用户决定移除清单项还是重建
            }
        }
        list.sort_by(|a, b| b.added_at.cmp(&a.added_at));
        Ok(list)
    })
    .await
    .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
}

/// 禁网一个 exe：写 `dir=in` + `dir=out` 两条 block 规则，成功后记入清单。
#[tauri::command]
pub async fn netblock_add(
    app: tauri::AppHandle,
    path: String,
    name: Option<String>,
) -> Result<NetBlockEntry> {
    tauri::async_runtime::spawn_blocking(move || -> Result<NetBlockEntry> {
        #[cfg(windows)]
        {
            let path = path.trim().trim_matches('"').to_string();
            if path.is_empty() {
                return Err(AppError::NetBlock("程序路径为空".into()));
            }
            if !path.to_ascii_lowercase().ends_with(".exe") {
                return Err(AppError::NetBlock(format!("不是可执行文件: {path}")));
            }
            if !std::path::Path::new(&path).is_file() {
                return Err(AppError::NetBlock(format!("文件不存在: {path}")));
            }
            require_elevated()?;

            let list_path = list_path(&app)?;
            let mut list = load_list(&list_path);
            let path_lower = path.to_ascii_lowercase();
            if list
                .iter()
                .any(|e| e.path.to_ascii_lowercase() == path_lower)
            {
                return Err(AppError::NetBlock("该程序已在禁网清单中".into()));
            }

            let id = slug_id(&path);
            let (rin, rout) = rule_names(&id);
            add_rule(&rin, "in", &path)?;
            if let Err(e) = add_rule(&rout, "out", &path) {
                // 出站写失败要回滚入站，不留半套规则
                let _ = delete_rule(&rin);
                return Err(e);
            }

            let display = name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| {
                    std::path::Path::new(&path)
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.clone())
                });
            let entry = NetBlockEntry {
                id,
                name: display,
                path,
                enabled: true,
                added_at: chrono::Utc::now().timestamp(),
                verified: true,
            };
            list.push(entry.clone());
            save_list(&list_path, &list)?;
            Ok(entry)
        }
        #[cfg(not(windows))]
        {
            let _ = (app, path, name);
            Err(AppError::NetBlock("禁网工具仅支持 Windows 桌面端".into()))
        }
    })
    .await
    .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
}

/// 热开关：切换两条规则的 enable=yes/no，不删规则、瞬时生效。
#[tauri::command]
pub async fn netblock_toggle(app: tauri::AppHandle, id: String, enabled: bool) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || -> Result<()> {
        #[cfg(windows)]
        {
            require_elevated()?;
            let list_path = list_path(&app)?;
            let mut list = load_list(&list_path);
            let entry = list
                .iter_mut()
                .find(|e| e.id == id)
                .ok_or_else(|| AppError::NetBlock("规则不存在或已被移除".into()))?;
            let (rin, rout) = rule_names(&id);
            set_rule_enable(&rin, enabled)?;
            if let Err(e) = set_rule_enable(&rout, enabled) {
                // 出站切换失败要把入站切回去，保持两条规则状态一致
                let _ = set_rule_enable(&rin, !enabled);
                return Err(e);
            }
            entry.enabled = enabled;
            save_list(&list_path, &list)?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (app, id, enabled);
            Err(AppError::NetBlock("禁网工具仅支持 Windows 桌面端".into()))
        }
    })
    .await
    .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
}

/// 移除禁网：删除两条防火墙规则并从清单去掉，程序联网完全恢复。
#[tauri::command]
pub async fn netblock_remove(app: tauri::AppHandle, id: String) -> Result<()> {
    tauri::async_runtime::spawn_blocking(move || -> Result<()> {
        #[cfg(windows)]
        {
            require_elevated()?;
            let list_path = list_path(&app)?;
            let list = load_list(&list_path);
            // 只确认条目在清单里；规则本体删除走 delete_rule（幂等）
            if !list.iter().any(|e| e.id == id) {
                return Err(AppError::NetBlock("规则不存在或已被移除".into()));
            }
            let (rin, rout) = rule_names(&id);
            delete_rule(&rin)?;
            delete_rule(&rout)?;

            let list: Vec<NetBlockEntry> = list.into_iter().filter(|e| e.id != id).collect();
            save_list(&list_path, &list)?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (app, id);
            Err(AppError::NetBlock("禁网工具仅支持 Windows 桌面端".into()))
        }
    })
    .await
    .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
}

/// 一键提权重启：runas 拉起自身，成功后当前实例退出。
#[tauri::command]
pub async fn netblock_relaunch_elevated() -> Result<()> {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        tauri::async_runtime::spawn_blocking(|| -> Result<()> {
            let exe = std::env::current_exe()
                .map_err(|e| AppError::NetBlock(format!("读取当前程序路径失败: {e}")))?;
            let verb = HSTRING::from("runas");
            let file = HSTRING::from(exe.to_string_lossy().to_string());
            let ret =
                unsafe { ShellExecuteW(None, &verb, &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
            if ret.0 as isize <= 32 {
                return Err(AppError::NetBlock(format!(
                    "提权失败（ShellExecuteW={}），可能是取消了管理员授权",
                    ret.0 as isize
                )));
            }
            // 新实例已经拉起，旧实例立即退出让位
            std::process::exit(0);
        })
        .await
        .map_err(|e| AppError::NetBlock(format!("任务执行失败: {e}")))?
    }
    #[cfg(not(windows))]
    {
        Err(AppError::NetBlock("禁网工具仅支持 Windows 桌面端".into()))
    }
}

// ---------------------------------------------------------------- 进程枚举

fn list_processes() -> Result<Vec<NetBlockProcess>> {
    #[cfg(windows)]
    {
        list_processes_windows()
    }
    #[cfg(not(windows))]
    {
        Err(AppError::NetBlock("进程枚举仅支持 Windows 桌面端".into()))
    }
}

#[cfg(windows)]
fn list_processes_windows() -> Result<Vec<NetBlockProcess>> {
    use std::collections::HashMap;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    let sys_root = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".into())
        .trim_end_matches('\\')
        .to_ascii_lowercase();

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
        .map_err(|e| AppError::NetBlock(format!("创建进程快照失败: {e}")))?;

    let mut merged: HashMap<String, NetBlockProcess> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    unsafe {
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let raw = String::from_utf16_lossy(&entry.szExeFile);
            let name = raw.trim_end_matches('\0').trim().to_string();
            if !name.is_empty() {
                let path = query_process_path(entry.th32ProcessID);
                // 分组键：路径读得到按路径合并（大小写不敏感）；读不到按进程名合并
                let key = match &path {
                    Some(p) => p.to_ascii_lowercase(),
                    None => format!("\\0{}", name.to_ascii_lowercase()),
                };
                let system = path
                    .as_deref()
                    .map(|p| p.to_ascii_lowercase().starts_with(&sys_root))
                    .unwrap_or(false);
                match merged.get_mut(&key) {
                    Some(item) => item.instances += 1,
                    None => {
                        order.push(key.clone());
                        merged.insert(
                            key,
                            NetBlockProcess {
                                pid: entry.th32ProcessID,
                                name,
                                path,
                                system,
                                instances: 1,
                            },
                        );
                    }
                }
            }
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }

    let mut items: Vec<NetBlockProcess> =
        order.into_iter().filter_map(|k| merged.remove(&k)).collect();
    // 可读出路径的在前，系统进程垫底；同组内按名称排序
    items.sort_by(|a, b| {
        b.path.is_some()
            .cmp(&a.path.is_some())
            .then_with(|| a.system.cmp(&b.system))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    Ok(items)
}

/// 读进程 exe 完整路径；打不开（权限不足/已退出）返回 None。
#[cfg(windows)]
fn query_process_path(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------- 已安装程序

fn list_installed() -> Result<Vec<NetBlockApp>> {
    #[cfg(windows)]
    {
        list_installed_windows()
    }
    #[cfg(not(windows))]
    {
        Err(AppError::NetBlock("已安装程序枚举仅支持 Windows 桌面端".into()))
    }
}

#[cfg(windows)]
fn list_installed_windows() -> Result<Vec<NetBlockApp>> {
    use std::collections::HashSet;
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY,
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE,
    };

    const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
    const UNINSTALL_WOW64: &str =
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

    /// 读一个字符串值；缺失/非字符串返回 None。
    unsafe fn read_string(key: HKEY, value: &str) -> Option<String> {
        unsafe {
            let name = HSTRING::from(value);
            let mut kind = REG_VALUE_TYPE(0);
            let mut size = 0u32;
            if RegQueryValueExW(key, &name, None, Some(&mut kind), None, Some(&mut size)).0 != 0 {
                return None;
            }
            if size == 0 {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            if RegQueryValueExW(
                key,
                &name,
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            )
            .0
                != 0
            {
                return None;
            }
            // REG_SZ / REG_EXPAND_SZ 都是 UTF-16，按对齐截断
            let pairs = size as usize / 2;
            let wide: Vec<u16> = buf
                .chunks_exact(2)
                .take(pairs)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let text = String::from_utf16_lossy(&wide);
            let text = text.trim_end_matches('\0').trim().to_string();
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
    }

    /// 枚举一个 Uninstall 根下的所有子项。
    fn collect(root: HKEY, subkey: &str) -> Vec<NetBlockApp> {
        let mut apps = Vec::new();
        unsafe {
            let sub = HSTRING::from(subkey);
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, &sub, None, KEY_READ, &mut key).0 != 0 {
                return apps;
            }
            let mut index = 0u32;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                if RegEnumKeyExW(
                    key,
                    index,
                    Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    None,
                    None,
                    None,
                )
                .0
                    != 0
                {
                    break; // ERROR_NO_MORE_ITEMS 或异常，都结束枚举
                }
                index += 1;
                let child_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                let child = HSTRING::from(format!("{subkey}\\{child_name}"));
                let mut child_key = HKEY::default();
                if RegOpenKeyExW(root, &child, None, KEY_READ, &mut child_key).0 != 0 {
                    continue;
                }
                let display = read_string(child_key, "DisplayName");
                let icon = read_string(child_key, "DisplayIcon");
                let location = read_string(child_key, "InstallLocation").unwrap_or_default();
                let publisher = read_string(child_key, "Publisher");
                let _ = RegCloseKey(child_key);

                let Some(display) = display else { continue };
                let exe = resolve_exe(icon.as_deref().unwrap_or(""), &location);
                apps.push(NetBlockApp {
                    name: display,
                    exe,
                    location,
                    publisher,
                });
            }
            let _ = RegCloseKey(key);
        }
        apps
    }

    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    for (root, sub) in [
        (HKEY_LOCAL_MACHINE, UNINSTALL),
        (HKEY_LOCAL_MACHINE, UNINSTALL_WOW64),
        (HKEY_CURRENT_USER, UNINSTALL),
    ] {
        for app in collect(root, sub) {
            // 三处根之间按显示名去重（同一软件常同时登记两份）
            if seen.insert(app.name.to_ascii_lowercase()) {
                apps.push(app);
            }
        }
    }
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(apps)
}

/// 从注册表项解析主程序 exe：DisplayIcon 形如 `"C:\x\app.exe,0"`，
/// 剥掉引号与图标序号；拿不到再看安装目录下是否恰好只有一个顶层 exe。
#[cfg(windows)]
fn resolve_exe(display_icon: &str, location: &str) -> Option<String> {
    let icon = display_icon.split(',').next().unwrap_or("").trim();
    let icon = icon.trim_matches('"');
    if icon.to_ascii_lowercase().ends_with(".exe") && std::path::Path::new(icon).is_file() {
        return Some(icon.to_string());
    }
    if !location.is_empty() {
        let dir = std::path::Path::new(location);
        if dir.is_dir() {
            let exes: Vec<_> = match std::fs::read_dir(dir) {
                Ok(rd) => rd
                    .filter_map(|e| e.ok())
                    .filter(|e| {
                        e.path()
                            .extension()
                            .map(|x| x.to_ascii_lowercase() == "exe")
                            .unwrap_or(false)
                    })
                    .map(|e| e.path().to_string_lossy().to_string())
                    .collect(),
                Err(_) => Vec::new(),
            };
            if exes.len() == 1 {
                return Some(exes.into_iter().next().unwrap());
            }
        }
    }
    None
}
