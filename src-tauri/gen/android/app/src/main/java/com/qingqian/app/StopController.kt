package com.qingqian.app

import android.content.Context
import android.os.Process
import android.util.Log
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 统一停止入口：停掉任务并真正结束后台。
 *
 * 语义等同于系统设置里的「强行停止」：
 * 1. 取消精确闹钟 —— 这是唯一会复活 `:core` 的东西，不断开就会 20 秒后又起来；
 * 2. 解绑 `:py` —— 已解压的运行时与绑定的服务一起释放；
 * 3. 写结束帧 —— 让仍在轮询的外部观察者立刻看到「已结束」；
 * 4. 结束 `:core` 进程 —— Rust runtime、所有队列 worker、agent 绑定一并退出。
 *
 * 不写任何「永久停止」标志：用户下次主动点开始时，`StudyOverlayService.onCreate`
 * 会重新排闹钟、重启 runtime，行为与第一次启动完全一致。
 *
 * 悬浮窗的「停止」按钮和 UI 上的「停止刷课 / 停止刷题」最终都走到这里，
 * 保证只有一套停止行为。
 */
object StopController {

    private const val TAG = "QingqianStop"

    /** 幂等：多入口同时触发时只执行一次 */
    private val stopping = AtomicBoolean(false)

    private var appContext: Context? = null

    fun init(context: Context) {
        appContext = context.applicationContext
    }

    /**
     * 彻底停止。
     *
     * 必须在 `:core` 进程内调用（悬浮窗按钮、Rust 队列命令都在这个进程）；
     * 主进程只能通过 `stop_all` 命令间接触发，避免杀掉 UI 自己。
     */
    @JvmStatic
    fun hardStop(reason: String) {
        val context = appContext ?: return
        if (!stopping.compareAndSet(false, true)) {
            return
        }
        Log.i(TAG, "彻底停止：$reason")

        // 1. 先断复活链：晚一步就可能被闹钟重新拉起
        runCatching { StudyAlarm.cancel(context) }
            .onFailure { Log.w(TAG, "取消闹钟失败", it) }

        // 2. 停掉 `:agent` 工具进程：它是独立进程，不会随 `:core` 一起退出
        runCatching { AgentLauncher.stop() }
            .onFailure { Log.w(TAG, "停止工具进程失败", it) }

        // 3. 写结束帧：`study_overlay_state.json` 是 Service 与外部观察者共用的信号
        runCatching {
            File(context.filesDir, StudyOverlayService.STATE_FILE)
                .writeText("""{"seq":0,"state":"finished"}""")
        }.onFailure { Log.w(TAG, "写结束帧失败", it) }

        // 4. 结束 :core。窗口、悬浮窗、Rust runtime 都随进程一起消失
        Process.killProcess(Process.myPid())
    }
}
