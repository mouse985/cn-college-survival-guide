package com.qingqian.app

import android.content.Context
import com.chaquo.python.PyException
import com.chaquo.python.Python
import com.chaquo.python.android.AndroidPlatform
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * `:agent` 进程内的 CPython 3.13（Chaquopy）。
 *
 * 只做一件事：把脚本交给 `harness.py` 执行，把它的回执原样回给 Rust。
 * 执行、stdout 截断、自动保存未 savefig 的 figure、收集 `figures[]` 全在 harness 里，
 * 与桌面 `runner.py` 是同一份代码。
 *
 * 为什么不在 Kotlin 里自己 exec：上一版就是这么写的，结果安卓永远拿不到
 * `figures[]`（只有相对文件名），模型没有图片绝对路径可插，Word 里的图表留空，
 * 而且没显式 savefig 的图直接消失。两端必须共用同一个执行外壳。
 *
 * 边界：
 * - 解释器随 APK 装在 nativeLibraryDir，不是私有目录里的可执行文件，不经过 exec；
 * - 不联网、不 exec 子进程、不 dlopen 私有目录的 .so；
 * - 每次执行先 chdir 到题目目录，脚本只能看到这个目录。
 */
object PyRuntime {

    @Volatile
    private var appContext: Context? = null

    @Volatile
    private var started = false

    /** 由 [AgentToolService.onCreate] 注入；不在这里初始化 Python，避免 docx 渲染也背一次启动开销 */
    fun attach(context: Context) {
        appContext = context.applicationContext
    }

    @Synchronized
    private fun ensureStarted(): Boolean {
        if (started) {
            return true
        }
        val context = appContext ?: return false
        if (!Python.isStarted()) {
            Python.start(AndroidPlatform(context))
        }
        started = true
        return true
    }

    @Volatile
    private var finished = false

    /**
     * 执行一段脚本，返回与桌面 harness 同构的回执 JSON：
     * `ok / timed_out / truncated / stdout / stderr / error / elapsed_ms / figures[]`。
     *
     * [timeoutMs] 是硬超时：进程内执行无法从内部中断死循环，
     * 由看门狗线程到点 `halt` 整个 `:agent` 进程。
     * `:core` 侧的 CALL_TIMEOUT 必须比它大，否则两边抢着收尾，
     * 拿到的是「工具进程无响应」而不是脚本自己的报错。
     *
     * 必须是 `@JvmStatic`：Rust 用 `GetStaticMethodID` 按
     * `(Ljava/lang/String;Ljava/lang/String;J)Ljava/lang/String;` 找它。
     * 少了这个注解，Kotlin 只生成 `INSTANCE.run(...)` 实例方法，
     * JNI 会抛 NoSuchMethodError，而带未决异常的 JNI 调用会让进程 SIGABRT。
     */
    @JvmStatic
    fun run(code: String, cwd: String, timeoutMs: Long): String {
        val startedAt = System.currentTimeMillis()
        if (!ensureStarted()) {
            return failure("Python 运行时未初始化：AgentToolService 没有调用 PyRuntime.attach", startedAt)
        }
        val dir = File(cwd)
        if (!dir.isDirectory) {
            return failure("题目目录不存在: $cwd", startedAt)
        }

        finished = false
        val watchdog = Thread {
            try {
                Thread.sleep((timeoutMs - 2_000).coerceAtLeast(1_000))
                if (!finished) {
                    AgentBridge.log("run_python 超时 ${timeoutMs}ms，终止 :agent 进程")
                    Runtime.getRuntime().halt(124)
                }
            } catch (_: InterruptedException) {
                // 正常结束，看门狗退出
            }
        }
        watchdog.isDaemon = true
        watchdog.start()

        val request = JSONObject()
            .put("code", code)
            .put("stdin", "")
            .put("out_dir", dir.absolutePath)
            .put("max_output", 262_144)
            .toString()
        return try {
            val py = Python.getInstance()
            // 临时文件与 matplotlib 缓存都锁在题目目录内：
            // 安卓没有 /tmp，往根目录写会被 SELinux 拒。
            val tmp = File(dir, ".tmp").apply { mkdirs() }
            File(dir, ".mpl").apply { mkdirs() }
            py.getModule("os").get("environ")!!
                .callAttr("__setitem__", "TMPDIR", tmp.absolutePath)
            // 脚本里 import 同目录模块时要用到
            py.getModule("sys").get("path")!!
                .callAttr("insert", 0, dir.absolutePath)
            py.getModule("harness")
                .callAttr("run_json", request)
                .toString()
        } catch (t: Throwable) {
            failure(if (t is PyException) t.message else t.toString(), startedAt)
        } finally {
            finished = true
            watchdog.interrupt()
        }
    }

    private fun failure(message: String?, startedAt: Long): String = JSONObject()
        .put("ok", false)
        .put("stdout", "")
        .put("stderr", "")
        .put("error", message ?: "工具进程异常")
        .put("elapsed_ms", System.currentTimeMillis() - startedAt)
        .put("figures", JSONArray())
        .toString()
}
