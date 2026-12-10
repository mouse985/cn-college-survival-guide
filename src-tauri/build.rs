fn main() {
    // Android 15（API 35）起，系统开始支持 16 KB 内存页；Google Play 也要求
    // 提交的 native 库按 16 KB 对齐，否则安装时会弹「应用不符合 16 KB 对齐要求」。
    //
    // ELF 的 LOAD 段带一个 p_align，声明这段内存按多大页粒度映射。
    // 当前 NDK 是 r25，lld 默认 max-page-size=4096，产出的 .so 的 p_align 是 0x1000；
    // 16 KB 页设备按 0x4000 去映射就会判定「段未对齐」。
    //
    // 这里显式把最大页大小抬到 16384：链接器会重新排布所有 LOAD 段，
    // 把段偏移与虚拟地址都按 16 KB 对齐。libc++/libunwind 等是静态链接进来的，
    // 整个 .so 只有一次最终链接，所以这一个参数就能覆盖全部内容。
    //
    // 用 rustc-link-arg 而不是 .cargo/config.toml：Tauri 的 Android 构建会注入
    // RUSTFLAGS，环境变量会整体覆盖 config 里的 target.rustflags，config 不生效。
    // rustc-link-arg 只作用于本包的最终链接产物（这里的 cdylib），并且用 cfg 判断，
    // 桌面端（msvc 的 link.exe 不认识 -z 参数）完全不受影响。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-link-arg=-Wl,-z,max-page-size=16384");
    }
    // 构建标识：服务端用它区分「哪一批安装包」。本仓库没有 .git，
    // 取不到提交哈希，因此以构建时间作为批次标识；cargo 只在 build.rs
    // 重新执行时生成新值，同一次构建内稳定。发布流水线可显式指定
    // QINGQIAN_BUILD_ID 覆盖（例如渠道号）。
    let build_id = match std::env::var("QINGQIAN_BUILD_ID") {
        Ok(value) if !value.trim().is_empty() => value.trim().to_string(),
        _ => {
            use std::time::{SystemTime, UNIX_EPOCH};
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            format!("b{secs}")
        }
    };
    println!("cargo:rustc-env=QINGQIAN_BUILD_ID={build_id}");
    println!("cargo:rerun-if-env-changed=QINGQIAN_BUILD_ID");

    tauri_build::build()
}
