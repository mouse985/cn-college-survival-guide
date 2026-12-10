package com.qingqian.app

import android.app.Service
import android.content.Intent
import android.os.Build
import android.os.IBinder
import android.os.SystemClock
import android.webkit.WebView
import org.json.JSONObject
import java.io.File

/**
 * `:agent`：一次性工具进程。
 *
 * 每次 start 只处理**一个**请求：
 * - `render_html_png`：本进程有 UI 线程，用 WebView 排版后画成 PNG；
 * - 其它（docx）：交给 Rust 的 [AgentBridge.nativeRunTool]。
 *
 * 写完回执、记一行日志就 `stopSelf`，不常驻、不重建（START_NOT_STICKY）。
 * `run_python` 也在这里：由 [PyRuntime] 在同进程内调用 Chaquopy 的 CPython，
 * 脚本 panic 或死循环只死这个进程，`:core` 的队列不受影响。
 */
class AgentToolService : Service() {

    companion object {
        const val EXTRA_REQUEST = "request"

        /** `WebView.setDataDirectorySuffix` 每个进程只能成功一次，用进程内标记兜住重复 onCreate */
        @Volatile
        private var webViewSuffixApplied = false
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        // Android 要求：非默认进程里使用 WebView 必须先声明独立数据目录，
        // 否则 new WebView(...) 直接抛异常（2026-11-09 崩溃现场：WebView.<init>）。
        // 但它是**进程级**设置，同一进程里只能成功一次；服务被 stopSelf 后
        // 再次 startService 会重走 onCreate，第二次调用抛
        // IllegalStateException: Can't set data directory suffix，进程直接被杀。
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && !webViewSuffixApplied) {
            try {
                WebView.setDataDirectorySuffix("agent")
            } catch (e: IllegalStateException) {
                AgentBridge.log("WebView 数据目录后缀设置失败（进程内已初始化过）: ${e.message}")
            }
            webViewSuffixApplied = true
        }
        // 每次拉起都是新进程，diag 与 .so 都要在这里初始化
        AgentBridge.init(this)
        // 只存 context，不初始化 Python：docx / 渲染不应该背 CPython 的启动开销
        PyRuntime.attach(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val path = intent?.getStringExtra(EXTRA_REQUEST)
        if (path.isNullOrEmpty()) {
            stopSelf(startId)
            return START_NOT_STICKY
        }
        val started = SystemClock.elapsedRealtime()
        val request = try {
            JSONObject(File(path).readText())
        } catch (t: Throwable) {
            writeResult(path, AgentBridge.failureJson("读取工具请求失败: ${t.message}"))
            stopSelf(startId)
            return START_NOT_STICKY
        }

        val op = request.optString("op")
        val args = request.optJSONObject("args") ?: JSONObject()
        if (op == "render_html_png") {
            AgentRender.render(
                this,
                args.optString("html"),
                args.optString("out"),
                args.optInt("width", 794),
                args.optInt("page_height", 0),
            ) { ok, content, error ->
                val body = AgentBridge.resultJson(ok, content, error)
                // 回调在 UI 线程：复制到下载目录也要挪到工作线程，
                // 而且必须在写回执之前做完，否则 `:core` 可能先进入下一步
                Thread {
                    val elapsed = SystemClock.elapsedRealtime() - started
                    val reason = if (error.isNullOrEmpty()) "" else " error=$error"
                    val saved = MediaExport.export(this, body)
                    val note = if (saved == null) "" else " 导出=Download/$saved"
                    AgentBridge.log("op=render_html_png 耗时=${elapsed}ms ok=$ok$reason$note")
                    writeResult(path, body)
                    stopSelf(startId)
                }.start()
            }
            return START_NOT_STICKY
        }

        // 文件类工具是阻塞的：放到工作线程，别占住主线程
        Thread {
            // 任何异常都必须变成回执：`:core` 只认 `res-<id>.json`，
            // 线程静默死掉的话那一侧要白等满 60s 才超时。
            val body = try {
                AgentBridge.runTool(path)
            } catch (t: Throwable) {
                AgentBridge.failureJson("工具进程异常: ${t.javaClass.simpleName}: ${t.message}")
            }
            MediaExport.export(this, body)?.let {
                AgentBridge.log("op=$op 导出=Download/$it")
            }
            writeResult(path, body)
            stopSelf(startId)
        }.start()
        return START_NOT_STICKY
    }

    /** 回执写成 `res-<id>.json`，`:core` 侧按同一目录轮询 */
    private fun writeResult(requestPath: String, body: String) {
        val file = File(requestPath)
        val dir = file.parentFile ?: return
        val id = file.name.removePrefix("req-").removeSuffix(".json")
        val target = File(dir, "res-$id.json")
        val tmp = File(dir, "res-$id.json.tmp")
        tmp.writeText(body)
        tmp.renameTo(target)
    }
}
