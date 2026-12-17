package com.qingqian.app

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import android.util.Log
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityServiceInfo
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONObject

@InvokeArg
class SetEnabledArgs {
    var enabled: Boolean = false
}

@InvokeArg
class RequestArgs {
    var kind: String = ""
}

/**
 * 防广告守卫的主进程侧插件：读写设置、查询系统绑定状态、打开设置页、清空统计。
 *
 * 真正的识别与点击全在 `:guard` 进程的 [AdGuardService] 里；这里不碰节点树，
 * 也不持有任何屏幕内容。设置与统计通过 [AdGuardStore] 的文件通道交换。
 */
@TauriPlugin
class AdGuardPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun snapshot(invoke: Invoke) {
        val settings = AdGuardStore.settings(activity)
        val stats = AdGuardStore.loadStats(activity)

        val byPackage = JSObject()
        for ((pkg, item) in stats.byPackage) {
            val row = JSObject()
            row.put("clicked", item.clicked)
            row.put("failed", item.failed)
            byPackage.put(pkg, row)
        }
        val statsObj = JSObject()
        statsObj.put("clicked", stats.clicked)
        statsObj.put("failed", stats.failed)
        statsObj.put("emptyTree", stats.emptyTree)
        statsObj.put("jumpBack", stats.jumpBack)
        statsObj.put("lastAt", stats.lastAt)
        statsObj.put("byPackage", byPackage)

        val out = JSObject()
        out.put("enabled", settings.enabled)
        out.put("serviceEnabled", isServiceEnabled())
        out.put("shakeGuard", settings.shakeGuard)
        out.put("rulesVersion", rulesVersion)
        out.put("stats", statsObj)
        invoke.resolve(out)
    }

    @Command
    fun setEnabled(invoke: Invoke) {
        val enabled = invoke.parseArgs(SetEnabledArgs::class.java).enabled
        val current = AdGuardStore.settings(activity)
        AdGuardStore.saveSettings(activity, current.copy(enabled = enabled))
        val out = JSObject()
        out.put("enabled", enabled)
        invoke.resolve(out)
    }

    /**
     * 打开系统设置页。
     *
     * `accessibility`：无障碍服务列表；`appDetails`：本应用详情页，
     * 用于 Android 13+ 的「受限设置」（侧载应用要先允许受限设置，才能打开无障碍）。
     * 打不开一律 reject，不做「换一个近似页」的降级。
     */
    @Command
    fun request(invoke: Invoke) {
        val kind = invoke.parseArgs(RequestArgs::class.java).kind
        val intent = when (kind) {
            "accessibility" -> Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)
            "appDetails" -> Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:${activity.packageName}"),
            )

            else -> {
                invoke.reject("未知的设置入口: $kind")
                return
            }
        }
        try {
            activity.startActivity(intent)
            invoke.resolve(JSObject())
        } catch (e: Exception) {
            invoke.reject("打开系统设置页失败：${e.message}")
        }
    }

    @Command
    fun clearStats(invoke: Invoke) {
        AdGuardStore.clearStats(activity)
        invoke.resolve(JSObject())
    }

    /**
     * 系统是否真的绑定了本服务。
     *
     * 两个来源取并集：`AccessibilityManager` 反映「正在运行」，安全设置里的字符串
     * 反映「用户已经勾选」。部分 ROM 在服务刚被杀时会短暂对不上，只看一个会误报。
     */
    private fun isServiceEnabled(): Boolean {
        val manager = activity.getSystemService(AccessibilityManager::class.java)
        val bound = manager
            ?.getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK)
            ?.any {
                val info = it.resolveInfo.serviceInfo
                info.packageName == activity.packageName &&
                    info.name == AdGuardService::class.java.name
            } == true
        if (bound) return true

        val raw = Settings.Secure.getString(
            activity.contentResolver,
            Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES,
        ) ?: return false
        val full = "${activity.packageName}/${AdGuardService::class.java.name}"
        val short = "${activity.packageName}/.${AdGuardService::class.java.simpleName}"
        return raw.split(':').any { it == full || it == short }
    }

    /** 内置规则版本：只读一次，用于设置页排查规则是否随包更新 */
    private val rulesVersion: String by lazy {
        try {
            val raw = activity.assets.open("ad_guard/rules.json")
                .bufferedReader()
                .use { it.readText() }
            JSONObject(raw).optString("version", "unknown")
        } catch (e: Exception) {
            Log.w(TAG, "读取规则版本失败", e)
            "unknown"
        }
    }

    private companion object {
        const val TAG = "QingqianAdGuard"
    }
}
