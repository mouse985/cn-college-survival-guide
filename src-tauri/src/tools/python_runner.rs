//! 桌面端 CPython 执行器
//!
//! 与 Android 的 `:py` 运行时使用同一份 `scripts/python/harness.py` 和请求/回执协议。
//! 这里不把 CPython 嵌进进程，而是执行随包分发的 `python.exe`：
//! - C 扩展崩溃只死子进程；
//! - 超时可直接 kill；
//! - 不需要把 Python C API 和 Tauri 生命周期绑在一起。
//!
//! 资源目录由 `lib.rs` 启动时注入（`resources/python`），缺失时明确报错，
//! 不允许回落到系统 Python。

use crate::error::{AppError, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static PYTHON_ROOT: OnceLock<PathBuf> = OnceLock::new();
/// 共享依赖目录：应用私有数据目录下，所有题目共用
static PYTHON_ENV: OnceLock<PathBuf> = OnceLock::new();

/// 启动时注入资源目录与共享依赖目录；只在桌面端调用
pub fn init(root: PathBuf, env: PathBuf) {
    let _ = PYTHON_ROOT.set(root);
    let _ = PYTHON_ENV.set(env);
    link_env_pth();
}

/// 把共享依赖目录挂进随包解释器的 `site-packages`
///
/// 随包的是 embeddable 发行版，`python313._pth` 一旦存在，`PYTHONPATH`
/// 会被整个忽略（实测装进去的包装完 import 不到）。`.pth` 由 site 模块
/// 自动读取，因此对 `python -c`、`pip`、用户代码起的子进程全部生效。
/// 写入失败不报错：`runner.py` 还会从 `QINGQIAN_PYENV` 兜底插一次。
fn link_env_pth() {
    let (Some(root), Some(env)) = (PYTHON_ROOT.get(), PYTHON_ENV.get()) else {
        return;
    };
    let pth = root
        .join("Lib")
        .join("site-packages")
        .join("qingqian-env.pth");
    let text = format!("{}\n", env.display());
    if std::fs::read_to_string(&pth).ok().as_deref() == Some(text.as_str()) {
        return;
    }
    let _ = std::fs::write(&pth, text);
}

fn root() -> Result<&'static Path> {
    PYTHON_ROOT
        .get()
        .map(PathBuf::as_path)
        .ok_or_else(|| AppError::Io("Python 运行时目录未初始化".into()))
}

/// 共享依赖目录
///
/// 放在应用私有数据目录（不是题目目录）：装一次，之后每道题都能 import。
/// 题目目录只放本次的源码与图表，不带依赖。
pub(crate) fn env_dir() -> Result<&'static Path> {
    PYTHON_ENV
        .get()
        .map(PathBuf::as_path)
        .ok_or_else(|| AppError::Io("Python 依赖目录未初始化".into()))
}

/// 随包 `python.exe` 的绝对路径（包管理终端用它，避免用户 PATH 里另有一个 Python）
pub(crate) fn python_exe() -> Result<PathBuf> {
    let exe = root()?.join("python.exe");
    if !exe.is_file() {
        return Err(AppError::Io(format!(
            "找不到桌面 Python：{}",
            exe.display()
        )));
    }
    Ok(exe)
}

/// 包名归一化（PEP 503）：`Scikit_Learn` 与 `scikit-learn` 是同一个包
pub(crate) fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_dash = false;
    for ch in name.chars() {
        if matches!(ch, '-' | '_' | '.') {
            if !last_dash {
                out.push('-');
                last_dash = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        }
    }
    out
}

/// 从 `scipy>=1.10` 这类声明里取出包名与 `==` 指定的版本
fn split_spec(spec: &str) -> (String, Option<String>) {
    let cut = spec.find(['=', '>', '<', '!', '~', ' ', ';', '[']).unwrap_or(spec.len());
    let name = normalize(&spec[..cut].trim());
    let rest = spec[cut..].trim();
    let wanted = rest
        .strip_prefix("==")
        .map(|v| v.split([';', ',', ' ']).next().unwrap_or(v).trim().to_string())
        .filter(|v| !v.is_empty());
    (name, wanted)
}

/// 共享目录里是否已经有这个包；返回已安装的版本
///
/// 只看 `*.dist-info` 元数据，不启动 Python：pip 不会因为目标目录里已有
/// 同版本而少下一次网络，所以「装过就跳过」必须自己判断，否则每道题都要重新下载。
fn installed_version(env: &Path, spec: &str) -> Option<String> {
    let (name, wanted) = split_spec(spec);
    if name.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(env).ok()?;
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().to_string();
        let Some(stem) = file_name.strip_suffix(".dist-info") else {
            continue;
        };
        let Some((found_name, version)) = stem.rsplit_once('-') else {
            continue;
        };
        if normalize(found_name) != name {
            continue;
        }
        if let Some(wanted) = wanted.as_deref() {
            if wanted != version {
                continue;
            }
        }
        return Some(version.to_string());
    }
    None
}

/// 安装第三方库到本机共享依赖目录
///
/// 只走二进制 wheel：sdist 需要本机编译器，桌面端不保证有。
/// 装过一次之后所有题目复用；已存在的包直接跳过，不再联网。
pub fn install(packages: &[String]) -> Result<String> {
    let root = root()?;
    let python = root.join("python.exe");
    if !python.is_file() {
        return Err(AppError::Io(format!(
            "找不到桌面 Python：{}",
            python.display()
        )));
    }
    if packages.is_empty() {
        return Err(AppError::Api("install_packages 缺少 packages 参数".into()));
    }

    let target = env_dir()?;
    std::fs::create_dir_all(target)
        .map_err(|e| AppError::Io(format!("创建共享依赖目录失败: {e}")))?;

    let mut reused = Vec::new();
    let mut pending = Vec::new();
    for spec in packages {
        match installed_version(target, spec) {
            Some(version) => reused.push(json!({ "package": spec, "version": version })),
            None => pending.push(spec.clone()),
        }
    }
    if pending.is_empty() {
        return Ok(json!({
            "ok": true,
            "reused": true,
            "target": target.display().to_string(),
            "installed": reused,
            "stdout": "",
            "stderr": "",
        })
        .to_string());
    }

    let output = Command::new(&python)
        .arg("-m")
        .arg("pip")
        .arg("install")
        .arg("--disable-pip-version-check")
        .arg("--no-input")
        .arg("--only-binary=:all:")
        .arg("--target")
        .arg(target)
        .args(&pending)
        .current_dir(target)
        .env("PYTHONUTF8", "1")
        // 缓存放依赖目录内：清缓存时和依赖一起清，不往用户目录里丢东西
        .env("PIP_CACHE_DIR", target.join(".pip-cache"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| AppError::Io(format!("启动 pip 失败: {e}")))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !output.status.success() {
        // 原样回填给模型：包名错、没网、没有对应 wheel，都要让它看见真实原因
        return Err(AppError::Api(format!(
            "pip 安装失败（退出码 {}）：\n{stdout}\n{stderr}",
            output
                .status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        )));
    }

    Ok(json!({
        "ok": true,
        "reused": reused,
        "target": target.display().to_string(),
        "packages": pending,
        "stdout": stdout,
        "stderr": stderr,
    })
    .to_string())
}

/// 执行一次脚本；回执就是 harness 的 JSON 文本，交给 `to_outcome` 解析
pub fn run(args: &Value, task_dir: &Path) -> Result<String> {
    let root = root()?;
    let python = root.join("python.exe");
    let runner = root.join("runner.py");
    if !python.is_file() || !runner.is_file() {
        return Err(AppError::Io(format!(
            "找不到桌面 Python 运行时：{}（请先运行 python scripts/fetch_python_runtime.py --desktop）",
            root.display()
        )));
    }

    let code = args.get("code").and_then(Value::as_str).unwrap_or("");
    if code.trim().is_empty() {
        return Err(AppError::Api("run_python 缺少 code 参数".into()));
    }
    let stdin = args.get("stdin").and_then(Value::as_str).unwrap_or("");
    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        // 与安卓侧保持一致：90 秒，重计算被打断时图和 stdout 会一起丢
        .unwrap_or(90_000)
        .clamp(1_000, 120_000);
    let max_output = args
        .get("max_output")
        .and_then(Value::as_u64)
        .unwrap_or(262_144)
        .clamp(1_024, 4 * 1024 * 1024);

    std::fs::create_dir_all(task_dir)
        .map_err(|e| AppError::Io(format!("创建 Python 输出目录失败: {e}")))?;
    // 协议文件不能落在题目工作区：那是模型 `os.listdir('.')` 能看见的地方，
    // 一个它没写过的 JSON 会被当成题目资料。实测模型会先读它，拿到
    // out_dir / result_path 这些宿主字段，再顺着去翻 Python 运行时，
    // 最后跑成「pip install scipy」——整题 16 轮全花在探索环境上。
    // 放到系统临时目录后，工作区里只剩模型自己产出的源码与图表。
    let channel = std::env::temp_dir().join("qingqian-py-channel");
    std::fs::create_dir_all(&channel)
        .map_err(|e| AppError::Io(format!("创建 Python 协议目录失败: {e}")))?;
    let stamp = crate::store::now_unix();
    let request_path = channel.join(format!("py-req-{}-{stamp}.json", std::process::id()));
    let result_path = channel.join(format!("py-res-{}-{stamp}.json", std::process::id()));
    let out_dir = task_dir.display().to_string();
    let request = json!({
        "code": code,
        "stdin": stdin,
        "out_dir": out_dir,
        "timeout_ms": timeout_ms,
        "max_output": max_output,
        "result_path": result_path.display().to_string(),
    });
    std::fs::write(
        &request_path,
        serde_json::to_string(&request)
            .map_err(|e| AppError::Io(format!("序列化 Python 请求失败: {e}")))?,
    )
    .map_err(|e| AppError::Io(format!("写 Python 请求失败: {e}")))?;

    // 共享依赖目录：通过 QINGQIAN_PYENV 交给 runner.py 插到 sys.path 最前
    let env = env_dir()?;
    std::fs::create_dir_all(env)
        .map_err(|e| AppError::Io(format!("创建共享依赖目录失败: {e}")))?;
    let mut command = Command::new(&python);
    command
        .arg(&runner)
        .arg(&request_path)
        .current_dir(root)
        .env("QINGQIAN_FONT_DIR", root.join("fonts"))
        .env("MPLCONFIGDIR", task_dir.join(".mpl"))
        // embeddable 发行版忽略 PYTHONPATH，runner.py 用这个变量自己插 sys.path
        .env("QINGQIAN_PYENV", env)
        // 模型若绕过 install_packages 直接调 pip，也让它落到共享目录，
        // 而不是污染随包运行时
        .env("PIP_TARGET", env)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|e| AppError::Io(format!("启动桌面 Python 失败: {e}")))?;

    let deadline = Instant::now() + Duration::from_millis(timeout_ms + 10_000);
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = std::fs::remove_file(&request_path);
                    return Err(AppError::Api("Python 执行超时，子进程已终止".into()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&request_path);
                return Err(AppError::Io(format!("等待桌面 Python 失败: {e}")));
            }
        }
    };

    let result = std::fs::read_to_string(&result_path);
    let _ = std::fs::remove_file(&request_path);
    let _ = std::fs::remove_file(&result_path);
    match result {
        Ok(text) => Ok(text),
        Err(e) => {
            let code = exit.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
            Err(AppError::Api(format!(
                "桌面 Python 没有写回结果（退出码 {code}，读取失败: {e}）"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 需要先运行 `python scripts/fetch_python_runtime.py --desktop`。
    /// 运行时约 160MB，不放进普通单测，避免 CI 每次拉资源。
    #[test]
    #[ignore = "需要 scripts/fetch_python_runtime.py --desktop 生成的运行时"]
    fn runs_python_and_collects_figure() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/python");
        assert!(
            root.join("python.exe").is_file(),
            "缺少桌面 Python 运行时：{}",
            root.display()
        );
        init(root, std::env::temp_dir().join("qingqian-pyenv-test"));
        let dir =
            std::env::temp_dir().join(format!("qingqian-py-runner-{}", crate::store::now_unix()));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let args = json!({
            "code": concat!(
                "print('runner-ok')\n",
                "import matplotlib\n",
                "matplotlib.use('Agg')\n",
                "import matplotlib.pyplot as plt\n",
                "plt.plot([1, 2, 3])\n",
                "plt.title('测试')\n",
                "plt.savefig('out.png')\n"
            ),
            "stdin": ""
        });
        let content = run(&args, &dir).expect("桌面 CPython 应执行成功");
        let value: Value = serde_json::from_str(&content).expect("回执应是 JSON");
        assert_eq!(value["ok"].as_bool(), Some(true), "{content}");
        assert!(
            value["stdout"].as_str().unwrap_or("").contains("runner-ok"),
            "{content}"
        );
        assert!(
            !value["figures"]
                .as_array()
                .expect("figures 应是数组")
                .is_empty(),
            "应收集到图表: {content}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reuses_installed_distribution_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "qingqian-pyenv-{}-{}",
            crate::store::now_unix(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("建临时目录");
        std::fs::create_dir_all(dir.join("scipy-1.14.0.dist-info")).expect("造假 dist-info");

        // 名字归一化：Scikit_Learn 与 scikit-learn 同一个包
        assert_eq!(normalize("Scikit_Learn"), "scikit-learn");
        assert_eq!(normalize("scipy"), "scipy");

        assert_eq!(
            installed_version(&dir, "scipy"),
            Some("1.14.0".to_string()),
            "装过的包应判定为已存在"
        );
        assert_eq!(
            installed_version(&dir, "scipy>=1.10"),
            Some("1.14.0".to_string()),
            "只要求下限时，已装版本算命中"
        );
        assert_eq!(
            installed_version(&dir, "scipy==1.15.0"),
            None,
            "显式锁到别的版本时必须重装"
        );
        assert_eq!(installed_version(&dir, "scikit-learn"), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
