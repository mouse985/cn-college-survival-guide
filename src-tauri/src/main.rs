// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    /* 停用，保留原实现。
    // 提权 helper：主进程用 ShellExecuteW("runas") 拉起同一个 exe，
    // 子进程只探测系统能力并写 JSON，然后立即退出，不初始化 Tauri。
    #[cfg(target_os = "windows")]
    if qingqian_lib::system_location::run_cli_helper() {
        return;
    }
    */
    qingqian_lib::run()
}
