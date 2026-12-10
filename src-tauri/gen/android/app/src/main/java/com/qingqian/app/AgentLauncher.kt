package com.qingqian.app

import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * 从 `:core` 拉起 `:agent` 工具进程的唯一入口。
 *
 * Rust 侧在启动时缓存了本类的全局引用，之后每次工具调用都直接 JNI 调 [launch]；
 * 所以 [launch] 必须是 `@JvmStatic`，签名要和 `core::launch_tool_process` 对齐。
 */
object AgentLauncher {

    private const val TAG = "QingqianAgent"

    @Volatile
    private var appContext: Context? = null

    /** 在 `:core` 的 StudyOverlayService.onCreate 里调一次 */
    fun init(context: Context) {
        appContext = context.applicationContext
    }

    @JvmStatic
    fun launch(requestPath: String): Boolean {
        val ctx = appContext
        if (ctx == null) {
            Log.e(TAG, "launch: context 未初始化")
            return false
        }
        return try {
            val intent = Intent(ctx, AgentToolService::class.java)
                .putExtra(AgentToolService.EXTRA_REQUEST, requestPath)
            ctx.startService(intent)
            true
        } catch (t: Throwable) {
            Log.e(TAG, "launch failed", t)
            false
        }
    }

    /**
     * `:core` 侧的兜底：工具调用超时后停掉 `:agent`。
     *
     * 正常的 `run_python` 超时由 [PyRuntime] 的看门狗 `halt` 处理；
     * 这里兜住“连看门狗都没起来”的情况（比如 JNI 卡在初始化）。
     */
    @JvmStatic
    fun stop(): Boolean {
        val ctx = appContext
        if (ctx == null) {
            Log.e(TAG, "stop: context 未初始化")
            return false
        }
        return try {
            ctx.stopService(Intent(ctx, AgentToolService::class.java))
        } catch (t: Throwable) {
            Log.e(TAG, "stop failed", t)
            false
        }
    }
}
