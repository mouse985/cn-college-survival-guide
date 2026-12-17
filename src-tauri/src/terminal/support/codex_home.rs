// [qingqian] 替代 crate::config::find_codex_home：青签的应用数据目录
// （%APPDATA%\com.qingqian.app），供 Windows 沙箱提权安装器定位身份文件用。
use std::path::PathBuf;

pub fn find_codex_home() -> std::io::Result<PathBuf> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| std::io::Error::other("APPDATA 环境变量不存在"))?;
    let dir = PathBuf::from(appdata).join("com.qingqian.app");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
