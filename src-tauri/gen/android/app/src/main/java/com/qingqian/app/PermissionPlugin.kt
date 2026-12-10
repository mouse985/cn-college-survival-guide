package com.qingqian.app

import android.app.Activity
import android.app.AppOpsManager
import android.app.NotificationManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.PowerManager
import android.os.Process
import android.provider.Settings
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class PermissionRequestArgs {
    var kind: String = ""
}

/**
 * 启动自检用的权限探针。
 *
 * ## 为什么单独一个插件
 *
 * `StudyOverlayPlugin` 只管悬浮窗服务本身，它的 `status` 是「能不能开刷课」的硬闸门。
 * 这里问的是「能不能活得久」——电池优化豁免、通知、MIUI 自启动，这些缺失不会让
 * 刷课当场失败，但会在后台十来分钟后让整个进程被系统收走（见 2026-11-06 的
 * `recent-task-trimmed` 取证）。两类问题的处置时机不同，不能混在一个命令里。
 *
 * ## 只能返回三态，不能返回布尔
 *
 * - `granted`：系统 API 明确答复已授予；
 * - `denied`：系统 API 明确答复未授予；
 * - `unknown`：**系统根本不提供查询接口**（MIUI 的自启动、后台弹出界面）。
 *
 * 把 `unknown` 硬塞成 `denied` 会让每次启动都弹一个永远消不掉的窗口，
 * 塞成 `granted` 又等于骗用户。前端因此只在首次运行时引导一次，之后以用户自己的
 * 选择为准。
 */
@TauriPlugin
class PermissionPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun snapshot(invoke: Invoke) {
        val out = JSObject()
        out.put("overlay", if (hasOverlayPermission()) "granted" else "denied")
        out.put("notification", if (notificationsEnabled()) "granted" else "denied")
        out.put("battery", if (ignoringBattery()) "granted" else "denied")
        out.put("autostart", "unknown")
        out.put("backgroundPopup", "unknown")
        invoke.resolve(out)
    }

    /**
     * 按要求打开对应的系统设置页。
     *
     * 打不开一律 reject 并给出**手动路径**，不做「这个页打不开就换一个近似页」的降级：
     * 近似页会把用户丢到一个改不了目标权限的地方，比直接告诉他从手机管家哪里点更糟。
     *
     * 同一功能的多个入口（MIUI 12~16 的组件改名）会依次尝试：它们指向的是同一个
     * 设置页，不是「A 不行换 B 功能」。
     */
    @Command
    fun request(invoke: Invoke) {
        val kind = invoke.parseArgs(PermissionRequestArgs::class.java).kind
        val candidates = buildIntents(kind)
        if (candidates.isEmpty()) {
            invoke.reject("${manualPath(kind)}（系统里没有对应的设置页，请手动操作）")
            return
        }
        var last: Exception? = null
        for (intent in candidates) {
            // 先按组件真实存在性过滤，再真正启动
            if (!isLaunchable(intent)) continue
            try {
                activity.startActivity(intent)
                invoke.resolve(JSObject())
                return
            } catch (e: Exception) {
                // 实测 MIUI 上 resolveActivity 能解析、startActivity 仍抛
                // ActivityNotFoundException（组件声明了但对当前用户不可启动），
                // 所以这里只能以「真的启动成功」为准，失败就试下一个入口。
                last = e
            }
        }
        val detail = last?.message?.let { "：$it" } ?: ""
        invoke.reject("${manualPath(kind)}（系统里没有可用的设置页，请手动操作）$detail")
    }

    /** 构建目标设置页的全部候选入口；空列表表示这个 ROM 上没有这个功能 */
    private fun buildIntents(kind: String): List<Intent> = when (kind) {
        "overlay" -> listOf(
            Intent(
                Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                Uri.parse("package:${activity.packageName}"),
            ),
        )

        "battery" -> listOf(
            Intent(
                Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                Uri.parse("package:${activity.packageName}"),
            ),
        )

        "notification" -> listOf(
            Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                .putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName),
        )

        // HyperOS / MIUI 的自启动管理页。组件名与 action 覆盖 12~16 的差异，
        // 两者指向的都是「用户真的能改自启动」的同一个页面，不是换一个近似功能。
        "autostart" -> listOf(
            Intent().setComponent(
                ComponentName(
                    "com.miui.securitycenter",
                    "com.miui.permcenter.autostart.AutoStartManagementActivity",
                ),
            ),
            Intent("miui.intent.action.OP_AUTO_START"),
        )

        // 「后台弹出界面」是 MIUI 对悬浮窗的第二道额外开关：不开的话窗口还在，
        // 但退到后台就被隐藏，用户看不见。
        // 新版把权限编辑页换成了 AppPermissionsEditorActivity（老机型仍是
        // PermissionsEditorActivity），两个都带 extra_pkgname 直接落到本应用。
        "backgroundPopup" -> listOf(
            permissionEditor("com.miui.permcenter.permissions.PermissionsEditorActivity"),
            permissionEditor("com.miui.permcenter.permissions.AppPermissionsEditorActivity"),
        )

        else -> emptyList()
    }

    private fun permissionEditor(className: String): Intent =
        Intent()
            .setComponent(ComponentName("com.miui.securitycenter", className))
            .putExtra("extra_pkgname", activity.packageName)

    /** 打不开时给用户的手动路径 */
    private fun manualPath(kind: String): String = when (kind) {
        "overlay" -> "设置 → 应用管理 → 青签 → 显示其他应用上层，开启后返回"
        "battery" -> "设置 → 应用管理 → 青签 → 省电策略，选择「无限制」"
        "notification" -> "设置 → 应用管理 → 青签 → 通知，允许通知"
        "autostart" -> "手机管家 → 应用管理 → 权限 → 自启动，把「青签」设为允许"
        "backgroundPopup" -> "手机管家 → 应用管理 → 权限 → 后台弹出界面，允许「青签」"
        else -> "请升级到最新版本的青签"
    }

    /**
     * 悬浮窗权限判定与 StudyOverlayPlugin 保持一致。
     *
     * 部分 ROM 的 `canDrawOverlays` 与实际 app op 不同步，只认前者会让
     * 启动自检误报「未授权」，反复弹授权引导。两个来源取并集。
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

    private fun notificationsEnabled(): Boolean {
        val manager = activity.getSystemService(NotificationManager::class.java) ?: return false
        return manager.areNotificationsEnabled()
    }

    private fun ignoringBattery(): Boolean {
        val power = activity.getSystemService(PowerManager::class.java) ?: return false
        return power.isIgnoringBatteryOptimizations(activity.packageName)
    }

    /**
     * 这个组件/入口真的能启动吗。
     *
     * 不能只信 `resolveActivity`：MIUI 上实测它能解析到「声明了但启动时 404」的组件，
     * 于是 `startActivity` 抛 ActivityNotFoundException——用户看到的就是那句
     * 「Unable to find explicit activity class {com.miui.securitycenter/...}」。
     * 显式组件必须走 `getActivityInfo`，并且要求 exported + enabled：
     * 声明存在但对当前用户关闭的组件，同样不能拿去启动。
     *
     * 注：Android 11+ 这里能查到别的包，靠的是 AndroidManifest 里的 `<queries>`。
     */
    private fun isLaunchable(intent: Intent): Boolean {
        val component = intent.component
            ?: return intent.resolveActivity(activity.packageManager) != null
        val info = try {
            activity.packageManager.getActivityInfo(component, 0)
        } catch (_: PackageManager.NameNotFoundException) {
            return false
        }
        return info.exported && info.enabled
    }
}
