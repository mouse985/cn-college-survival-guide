package com.qingqian.app

import android.app.Activity
import android.app.ActivityManager
import android.app.AppOpsManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Process
import android.provider.Settings
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File

@InvokeArg
class LockTaskArgs {
    var exclude: Boolean = false
}

/**
 * study-overlay 插件：Rust 侧的 Kotlin 宿主。
 *
 * 这里只做「转发」：所有视图与生命周期都在 [StudyOverlayService] 里，
 * 因为悬浮窗必须由 Service 持有才能在 Activity 销毁后继续存在。
 *
 * 注意这里没有 `update` / `stop`：进度刷新与停止标志都走文件
 * （见 `study_overlay.rs` 顶部注释）。插件通道要经过当前 Activity 的 JNI 代理，
 * Activity 一销毁就不可靠，不能拿它当「刷课还活着」的通道。
 *
 * 授权不降级：未授予 `SYSTEM_ALERT_WINDOW` 时 `start` 直接 reject。
 * 退回应用内 DOM 悬浮窗等于把 Activity 重新绑回保活链路，需求要解决的
 * 「划掉 / 息屏被杀」就完全没解决。
 */
@TauriPlugin
class StudyOverlayPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun status(invoke: Invoke) {
        val result = JSObject()
        result.put("granted", hasOverlayPermission())
        invoke.resolve(result)
    }

    /**
     * 是否已获得「显示在其他应用上层」。
     *
     * 不能只看 `Settings.canDrawOverlays`：部分 ROM（HyperOS / ColorOS / 部分
     * 三星固件）在用户已经打开开关后，这个查询仍会短暂或长期返回 false，
     * 表现为「明明授权成功，界面一直提示去授权」。app op
     * `SYSTEM_ALERT_WINDOW` 是悬浮窗真正的系统判定依据，两个来源取并集。
     */
    private fun hasOverlayPermission(): Boolean {
        if (Settings.canDrawOverlays(activity)) return true
        val ops = activity.getSystemService(AppOpsManager::class.java) ?: return false
        return try {
            ops.checkOpNoThrow(
                AppOpsManager.OPSTR_SYSTEM_ALERT_WINDOW,
                Process.myUid(),
                activity.packageName,
            ) == AppOpsManager.MODE_ALLOWED
        } catch (e: Exception) {
            false
        }
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        val pkgUri = Uri.parse("package:${activity.packageName}")
        // 按「最精确 → 最通用」依次尝试：
        // 部分 ROM 没有按包名的悬浮窗页，直接 startActivity 会抛
        // ActivityNotFoundException，用户看到的就是「点了没反应」。
        val candidates = listOf(
            Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, pkgUri),
            Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION),
            Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, pkgUri),
        )
        for (intent in candidates) {
            try {
                activity.startActivity(intent)
                invoke.resolve(JSObject())
                return
            } catch (e: ActivityNotFoundException) {
                // 这个入口在本机不存在，继续试下一个
            } catch (e: SecurityException) {
                // 个别 ROM 禁止应用直接跳该页，同样继续试下一个
            }
        }
        invoke.reject(
            "无法打开悬浮窗授权页：请手动进入 系统设置 → 应用 → 青签 → 显示在其他应用上层",
        )
    }

    /**
     * 启动服务，并把通道目录回传给 Rust。
     *
     * 目录由 Android 自己给出（`filesDir` 绝对路径），Rust 不猜路径。
     * 主进程与 `:core` 是同一个 uid、同一个私有目录，两边按同一个绝对路径读写
     * 状态文件即可，不需要任何跨进程 Binder 通道。
     */
    @Command
    fun start(invoke: Invoke) {
        if (!hasOverlayPermission()) {
            invoke.reject("尚未授予「显示在其他应用上层」权限")
            return
        }
        // 上一轮收尾时 Rust 会留下 state=finished 的状态文件和可能的停止标志，
        // 不清掉的话 :core 里刚起来的服务一读到就照着旧状态把自己关掉。
        val dir = activity.filesDir
        File(dir, StudyOverlayService.STATE_FILE).delete()
        File(dir, StudyOverlayService.STOP_FILE).delete()

        val intent = Intent(activity, StudyOverlayService::class.java)
        // 用 applicationContext 而不是 activity：服务跑在 `:core` 进程，
        // 生命周期比 Activity 长得多，不能依赖 Activity 一直存在。
        activity.applicationContext.startForegroundService(intent)

        val result = JSObject()
        result.put("dir", dir.absolutePath)
        invoke.resolve(result)
    }

    /**
     * 应用私有目录（`filesDir`）的绝对路径。
     *
     * 复活链要在进程重启后跨语言传信号：Kotlin 落请求文件、Rust 读请求。
     * Rust 侧的 `app_data_dir()` 不等于 `filesDir`（见 `study_overlay.rs` 的注释），
     * 两边各自按约定拼路径必然对不上，所以目录统一由 Android 这边给出。
     */
    @Command
    fun filesDir(invoke: Invoke) {
        val result = JSObject()
        result.put("dir", activity.filesDir.absolutePath)
        invoke.resolve(result)
    }

    /**
     * 隐藏 / 恢复最近任务列表里的本应用。
     *
     * 这是保活的关键一环：Tauri 的 Rust 事件循环绑在 WryActivity 上，
     * 用户从最近任务划掉应用会直接 onDestroy。没有这张卡片，用户就没有这个入口。
     */
    @Command
    fun lockTask(invoke: Invoke) {
        val args = invoke.parseArgs(LockTaskArgs::class.java)
        val manager = activity.getSystemService(ActivityManager::class.java)
        // appTasks 的顺序不保证第一个就是宿主 Activity 所在的 task：分屏 / 多窗口
        // 下本应用可能有多个 task，取错就会去改另一个 task 的 flag，主任务照样
        // 留在最近任务里被 RecentTasks trim。按 baseIntent 的包名精确挑出来。
        val task = manager?.appTasks?.firstOrNull {
            it.taskInfo?.baseIntent?.component?.packageName == activity.packageName
        }
        task?.setExcludeFromRecents(args.exclude)
        invoke.resolve(JSObject())
    }
}
