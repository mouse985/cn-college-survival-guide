package com.qingqian.app

import android.content.Context
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * 防广告的跨进程存储（主进程 [AdGuardPlugin] ↔ `:guard` 进程 [AdGuardService]）。
 *
 * 两个进程没有共享内存，也没有可用的 Binder 通道，所以约定落在应用私有目录：
 *
 * - `settings.json`：主进程写、`:guard` 读（500ms 内可见，用户关开关不用等重启）；
 * - `stats.json`：`:guard` 写、主进程读（每次动作后立即落盘，动作本身很稀疏）；
 * - `events.jsonl`：仅 debuggable 包写入，单文件 512KB 轮转一次。
 *
 * 所有写入都遵循项目既有约定：先写 `.tmp` 再 rename。读方永远只会看到旧文件
 * 或完整的新文件，不会读到半截 JSON。
 */
object AdGuardStore {
    private const val TAG = "QingqianAdGuard"
    private const val DIR = "ad_guard"
    private const val SETTINGS = "settings.json"
    private const val STATS = "stats.json"
    private const val EVENTS = "events.jsonl"
    private const val EVENTS_OLD = "events.1.jsonl"
    private const val EVENT_MAX_BYTES = 512L * 1024L

    /** 设置缓存：每次窗口事件都读文件太浪费，500ms 足够让开关快速生效 */
    private const val SETTINGS_CACHE_MS = 500L

    data class Settings(
        val enabled: Boolean = false,
        val shakeGuard: Boolean = true,
        val jumpBack: Boolean = false,
        /** 例外表：默认全量生效，值为 false 表示对这个 App 关闭 */
        val apps: Map<String, Boolean> = emptyMap(),
        val blacklistExtra: List<String> = emptyList(),
    )

    data class PackageStats(var clicked: Long = 0, var failed: Long = 0)

    data class Stats(
        var clicked: Long = 0,
        var failed: Long = 0,
        var emptyTree: Long = 0,
        var jumpBack: Long = 0,
        /** 最近一次动作时间（unix 毫秒），0 表示还没有动作 */
        var lastAt: Long = 0,
        val byPackage: MutableMap<String, PackageStats> = mutableMapOf(),
    )

    private var cachedSettings: Settings? = null
    private var cachedAt = 0L

    private fun dir(context: Context): File = File(context.filesDir, DIR).apply { mkdirs() }

    @Synchronized
    fun settings(context: Context): Settings {
        val now = System.currentTimeMillis()
        val cached = cachedSettings
        if (cached != null && now - cachedAt < SETTINGS_CACHE_MS) return cached

        val file = File(dir(context), SETTINGS)
        val loaded = if (!file.isFile) {
            Settings()
        } else {
            try {
                parseSettings(file.readText())
            } catch (e: Exception) {
                // 设置文件损坏时按「未开启」处理：守卫必须默认不动作，
                // 但把原因留在日志里，不能悄悄当成用户关了功能。
                Log.w(TAG, "settings.json 解析失败，按未开启处理", e)
                Settings()
            }
        }
        cachedSettings = loaded
        cachedAt = now
        return loaded
    }

    @Synchronized
    fun saveSettings(context: Context, settings: Settings) {
        val apps = JSONObject()
        for ((pkg, on) in settings.apps) apps.put(pkg, on)
        val extra = JSONArray()
        for (pkg in settings.blacklistExtra) extra.put(pkg)
        val root = JSONObject()
            .put("schema", 1)
            .put("enabled", settings.enabled)
            .put("shakeGuard", settings.shakeGuard)
            .put("jumpBack", settings.jumpBack)
            .put("apps", apps)
            .put("blacklistExtra", extra)
        writeAtomic(File(dir(context), SETTINGS), root.toString())
        cachedSettings = settings
        cachedAt = System.currentTimeMillis()
    }

    @Synchronized
    fun loadStats(context: Context): Stats {
        val file = File(dir(context), STATS)
        if (!file.isFile) return Stats()
        return try {
            val root = JSONObject(file.readText())
            val stats = Stats(
                clicked = root.optLong("clicked"),
                failed = root.optLong("failed"),
                emptyTree = root.optLong("emptyTree"),
                jumpBack = root.optLong("jumpBack"),
                lastAt = root.optLong("lastAt"),
            )
            val byPackage = root.optJSONObject("byPackage")
            if (byPackage != null) {
                for (pkg in byPackage.keys()) {
                    val item = byPackage.optJSONObject(pkg) ?: continue
                    stats.byPackage[pkg] =
                        PackageStats(item.optLong("clicked"), item.optLong("failed"))
                }
            }
            stats
        } catch (e: Exception) {
            Log.w(TAG, "stats.json 解析失败，从零重新计数", e)
            Stats()
        }
    }

    @Synchronized
    fun saveStats(context: Context, stats: Stats) {
        val byPackage = JSONObject()
        for ((pkg, item) in stats.byPackage) {
            byPackage.put(
                pkg,
                JSONObject().put("clicked", item.clicked).put("failed", item.failed),
            )
        }
        val root = JSONObject()
            .put("clicked", stats.clicked)
            .put("failed", stats.failed)
            .put("emptyTree", stats.emptyTree)
            .put("jumpBack", stats.jumpBack)
            .put("lastAt", stats.lastAt)
            .put("byPackage", byPackage)
        writeAtomic(File(dir(context), STATS), root.toString())
    }

    @Synchronized
    fun clearStats(context: Context) {
        File(dir(context), STATS).delete()
    }

    /** 事件日志：只记包名/类名/规则/节点数/耗时，不记屏幕文字与坐标 */
    @Synchronized
    fun appendEvent(context: Context, event: JSONObject) {
        val file = File(dir(context), EVENTS)
        if (file.isFile && file.length() >= EVENT_MAX_BYTES) {
            val old = File(dir(context), EVENTS_OLD)
            old.delete()
            file.renameTo(old)
        }
        file.appendText(event.toString() + "\n")
    }

    private fun parseSettings(raw: String): Settings {
        val root = JSONObject(raw)
        val apps = LinkedHashMap<String, Boolean>()
        val appsObj = root.optJSONObject("apps")
        if (appsObj != null) {
            for (pkg in appsObj.keys()) apps[pkg] = appsObj.optBoolean(pkg, true)
        }
        val extra = ArrayList<String>()
        val extraArr = root.optJSONArray("blacklistExtra")
        if (extraArr != null) {
            for (i in 0 until extraArr.length()) {
                extraArr.optString(i).takeIf { it.isNotEmpty() }?.let { extra.add(it) }
            }
        }
        return Settings(
            enabled = root.optBoolean("enabled", false),
            shakeGuard = root.optBoolean("shakeGuard", true),
            jumpBack = root.optBoolean("jumpBack", false),
            apps = apps,
            blacklistExtra = extra,
        )
    }

    private fun writeAtomic(target: File, text: String) {
        val tmp = File(target.parentFile, target.name + ".tmp")
        tmp.writeText(text)
        if (!tmp.renameTo(target)) {
            // rename 在目标已存在且文件系统拒绝覆盖时失败；删掉旧文件再试一次，
            // 仍然失败就抛出，不能留下「设置看似保存成功、实际没落盘」的状态。
            target.delete()
            if (!tmp.renameTo(target)) {
                throw IllegalStateException("写入 ${target.name} 失败")
            }
        }
    }
}
