package com.qingqian.app

import android.content.Context
import android.os.Environment
import org.json.JSONObject

/**
 * `:agent` 一次性工具进程进入 Rust 的入口。
 *
 * 与 [CoreBridge] 的区别：那个是为队列开的常驻 runtime，这个只为**一次工具调用**开进程，
 * 用完就退出——docx 排版或 WebView 渲染崩了也只丢这一次调用。
 * Python 走 `:py` 的 CPython 运行时，不经过这里。
 */
object AgentBridge {

    /** 装载的是 `libqingqian_lib.so`（Cargo.toml 的 `[lib] name`） */
    private const val LIBRARY = "qingqian_lib"

    init {
        System.loadLibrary(LIBRARY)
    }

    external fun nativeInitAgent(logDir: String): Boolean

    /** 执行请求文件里的工具，返回回执 JSON 文本 */
    external fun nativeRunTool(requestPath: String): String

    /** 往诊断日志追加一行（tag 固定为 agent） */
    external fun nativeLog(message: String)

    @Volatile
    private var started = false

    fun init(context: Context) {
        if (started) {
            return
        }
        val logDir = context.getExternalFilesDir(Environment.DIRECTORY_DOCUMENTS)
            ?: context.filesDir
        started = nativeInitAgent(logDir.absolutePath)
    }

    fun runTool(requestPath: String): String = try {
        nativeRunTool(requestPath)
    } catch (t: Throwable) {
        failureJson("工具进程执行异常: ${t.message}")
    }

    fun log(message: String) {
        try {
            nativeLog(message)
        } catch (_: Throwable) {
            // 日志失败不影响结果
        }
    }

    /** 与 Rust 侧 `agent_host::failure` 同一种回执结构 */
    fun failureJson(message: String): String = JSONObject()
        .put("ok", false)
        .put("content", JSONObject.NULL)
        .put("error", message)
        .toString()

    fun resultJson(ok: Boolean, content: String?, error: String?): String = JSONObject()
        .put("ok", ok)
        .put("content", content ?: JSONObject.NULL)
        .put("error", error ?: JSONObject.NULL)
        .toString()
}
