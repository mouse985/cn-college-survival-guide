//! 桌面端 Python 运行时的配置层
//!
//! 本模块不拉起任何进程，只保留两样东西：
//! - 启动时注入资源目录与共享依赖目录（`init`），并把依赖目录挂进
//!   随包解释器的 site-packages（`link_env_pth`）；
//! - 各处要用的路径助手（`root` / `env_dir`）。

use crate::error::{AppError, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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
