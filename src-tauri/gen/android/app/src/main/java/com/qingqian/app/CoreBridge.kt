package com.qingqian.app

import android.content.Context
import android.os.Environment
import android.util.Base64
import android.util.Log

/**
 * `:core` 进程进入 Rust 的唯一入口。
 *
 * 为什么需要它：Tauri 的 Rust runtime 历来只能在 `WryActivity.onCreate` 链上启动，
 * 也就是绑死在主进程的 Activity 上——Activity 被 `removeTask(killProcess=true)`
 * 杀掉，刷课队列就一起没了。路线 B 把队列搬到 `android:process=":core"` 的独立
 * 进程里，由前台 Service 通过这里 JNI 进来，在主进程死后继续跑。
 *
 * 这个进程里没有 WebView、没有 Activity，Tauri 的 `run()` 不会执行，
 * 所以只能直接调 `qingqian_lib` 导出的 `Java_com_qingqian_app_CoreBridge_nativeStartCore`。
 *
 * 三个目录都由 Android 侧给绝对路径：Rust 算不出 `filesDir`，也不该把包名写死。
 */
object CoreBridge {

    private const val TAG = "QingqianCore"

    /** 装载的是 `libqingqian_lib.so`（Cargo.toml 的 `[lib] name`） */
    private const val LIBRARY = "qingqian_lib"

    init {
        System.loadLibrary(LIBRARY)
    }

    /**
     * 启动 `:core` 里的 Rust runtime（内部幂等）。
     *
     * @param filesDir 跨进程文件通道的根目录，与主进程 `StudyOverlayPlugin.filesDir` 同一个
     * @param dataDir 账号库 / 队列断点所在目录（= `context.dataDir`，不是 `filesDir`）
     * @param cacheDir 智能体产物与页面原文的落盘目录（= `context.cacheDir`）。
     *                 放缓存目录是为了让系统管家的「清理缓存」能扫走这些用完即弃的中间文件
     * @param logDir 诊断日志目录，与主进程 `diag::init` 用的是同一个
     * @param dekBase64 Android Keystore 解包出来的数据密钥；:core 里没有 Tauri 插件通道，
     *                  只能在这里解包后作为 JNI 参数传进去
     */
    external fun nativeStartCore(
        filesDir: String,
        dataDir: String,
        cacheDir: String,
        logDir: String,
        dekBase64: String,
    ): Boolean

    /** 本进程内 Rust runtime 是否已经起来（含 JNI 调用结果） */
    @Volatile
    private var started = false

    /**
     * 确保 Rust runtime 已启动。
     *
     * 失败会原样把异常抛给调用方：`UnsatisfiedLinkError` 说明 `.so` 没打进包或 ABI
     * 不匹配，`false` 说明 Rust 侧初始化失败——两者都必须炸出来，不能吞掉之后让
     * 用户面对一个「服务在、但什么都不刷」的空壳。
     */
    fun start(context: Context): Boolean {
        if (started) {
            return true
        }
        // 诊断日志跟主进程同一份：`document_dir()` 在安卓上就是外部文档目录，
        // 这样刷课与 UI 两边的日志能按时间戳拼起来看。
        val logDir = context.getExternalFilesDir(Environment.DIRECTORY_DOCUMENTS)
            ?: context.filesDir
        // Keystore 解包在 :core 进程里也会执行：同一应用 UID 能拿到同一把 DEK。
        // 这里不 catch：解不出来就不能启动 runtime，否则 Rust 会在读凭证时才发现。
        val dek = SecretBox.getOrCreateDek(context)
        val ok = nativeStartCore(
            context.filesDir.absolutePath,
            context.dataDir.absolutePath,
            context.cacheDir.absolutePath,
            logDir.absolutePath,
            Base64.encodeToString(dek, Base64.NO_WRAP),
        )
        started = ok
        RuntimeState.ready = ok
        Log.i(TAG, "nativeStartCore -> $ok (files=${context.filesDir})")
        return ok
    }
}
