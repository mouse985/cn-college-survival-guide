package com.qingqian.mocklocation

import android.content.Context
import android.content.SharedPreferences
import android.content.SharedPreferences.Editor

/** 注入模式：校园跑沿折线推进，静态模式固定在一个签到点 */
internal enum class MockMode { ROUTE, STATIC }

/**
 * 注入会话快照：进程被系统回收后，服务靠它从断点恢复。
 *
 * 两种模式共用一份快照，因为「划掉最近任务 / 进程被回收后要不要复活」这件事
 * 对两种模式是同一个问题：
 *
 * - ROUTE：points 是扁平化的 [lat,lng,...]（WGS84），还带里程与暂停位；
 * - STATIC：只记最后一次注入的经纬度，复活后原地继续推，不需要速度。
 *
 * 缺失或损坏一律返回 null（调用方据此停掉自己），不做「缺字段取默认值」的猜测——
 * 那会复活出一个错误的坐标。
 */
internal data class MockSnapshot(
    val mode: MockMode,
    /** 最后一次写入的墙钟时间；用于判定「闹钟复活链是否已经失效」 */
    val updatedAt: Long,
    // ROUTE
    val points: DoubleArray = DoubleArray(0),
    val minSpeed: Double = 0.0,
    val maxSpeed: Double = 0.0,
    val traveled: Double = 0.0,
    val lap: Int = 0,
    val paused: Boolean = false,
    // STATIC
    val lat: Double = 0.0,
    val lng: Double = 0.0,
)

/**
 * 注入会话的持久化。
 *
 * 为什么需要它：服务是 START_NOT_STICKY + 精确闹钟的设计——进程被回收后由闹钟
 * 重新 startForegroundService 拉起来。新进程里没有任何内存状态，必须有一份落盘的
 * 「用户是否仍在注入 + 在哪」，否则「复活」只能从头开始，等于撒谎。
 *
 * 用 SharedPreferences 而不是数据库/文件：数据量小、写入频繁（校园跑每 3 秒一次进度），
 * 内存缓存 + apply() 异步落盘正好匹配——同进程读立刻可见，磁盘写不阻塞注入线程。
 */
internal object MockSessionStore {

    private const val PREFS_NAME = "mock_session"
    private const val KEY_ENABLED = "enabled"
    private const val KEY_MODE = "mode"
    private const val KEY_POINTS = "points"
    private const val KEY_MIN_SPEED = "min_speed"
    private const val KEY_MAX_SPEED = "max_speed"
    private const val KEY_TRAVELED = "traveled"
    private const val KEY_LAP = "lap"
    private const val KEY_PAUSED = "paused"
    private const val KEY_LAT = "lat"
    private const val KEY_LNG = "lng"
    private const val KEY_UPDATED_AT = "updated_at"

    private const val MODE_ROUTE = "route"
    private const val MODE_STATIC = "static"

    private fun prefs(ctx: Context) =
        ctx.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    /*
     * SharedPreferences 只有 putInt/putLong/putFloat/putBoolean/putString，
     * 没有 putDouble —— 这是 Java API 的历史遗留，Kotlin 标准库也没给 Android 补扩展，
     * 直接写 putDouble 是编译不过的。
     *
     * 这里用 IEEE-754 的原始位模式做无损编解码：double 的 64 位内存布局原样塞进
     * putLong 的 long，读出来再按同一套规则还原。往返零精度损失，比 toString()
     * 少一次格式化开销，也比存 Float 安全（Float 只有 7 位有效数字，经度纬度
     * 的小数位会被截断成米级误差）。
     */
    private fun Editor.putDouble(key: String, value: Double): Editor =
        putLong(key, java.lang.Double.doubleToRawLongBits(value))

    private fun SharedPreferences.getDouble(key: String, defValue: Double): Double =
        java.lang.Double.longBitsToDouble(getLong(key, java.lang.Double.doubleToRawLongBits(defValue)))

    /** 用户是否仍处于「运行中」（false = 已显式停止，闹钟不得复活） */
    fun isEnabled(ctx: Context): Boolean = prefs(ctx).getBoolean(KEY_ENABLED, false)

    /** 静态注入开始：记下坐标，供进程被回收后原样恢复 */
    fun saveStatic(ctx: Context, lat: Double, lng: Double) {
        prefs(ctx).edit()
            // 先清干净：从校园跑切到静态时必须抹掉折线与里程，否则恢复时读到半新半旧的状态
            .clear()
            .putBoolean(KEY_ENABLED, true)
            .putString(KEY_MODE, MODE_STATIC)
            .putDouble(KEY_LAT, lat)
            .putDouble(KEY_LNG, lng)
            .putLong(KEY_UPDATED_AT, System.currentTimeMillis())
            .apply()
    }

    /**
     * 写入一条新路线（开始校园跑时调用）。
     * 折线用逗号拼接：Double.toString 在 Kotlin 里可无损往返，比 JSON 少一层解析。
     */
    fun saveRoute(ctx: Context, points: DoubleArray, minSpeed: Double, maxSpeed: Double) {
        prefs(ctx).edit()
            .clear()
            .putBoolean(KEY_ENABLED, true)
            .putString(KEY_MODE, MODE_ROUTE)
            .putString(KEY_POINTS, points.joinToString(","))
            .putDouble(KEY_MIN_SPEED, minSpeed)
            .putDouble(KEY_MAX_SPEED, maxSpeed)
            .putDouble(KEY_TRAVELED, 0.0)
            .putInt(KEY_LAP, 0)
            .putBoolean(KEY_PAUSED, false)
            .putLong(KEY_UPDATED_AT, System.currentTimeMillis())
            .apply()
    }

    /**
     * 静态注入心跳：只刷新坐标与时间戳，不改模式。
     *
     * updatedAt 是「闹钟复活链是否还活着」的判据：长时间运行中服务被回收时，
     * 不能让一条几小时前的启动时间被误判成「复活失败」。模式不匹配直接忽略，
     * 避免校园跑会话被静态心跳写坏。
     */
    fun touchStatic(ctx: Context, lat: Double, lng: Double) {
        val p = prefs(ctx)
        if (p.getString(KEY_MODE, null) != MODE_STATIC) return
        p.edit()
            .putDouble(KEY_LAT, lat)
            .putDouble(KEY_LNG, lng)
            .putLong(KEY_UPDATED_AT, System.currentTimeMillis())
            .apply()
    }

    /**
     * 刷新校园跑进度（运行中每 3 秒一次 + 暂停/继续时立即一次）。
     * 不改 enabled：只有用户显式停止才会清会话。
     */
    fun saveProgress(ctx: Context, traveled: Double, lap: Int, paused: Boolean) {
        prefs(ctx).edit()
            .putDouble(KEY_TRAVELED, traveled)
            .putInt(KEY_LAP, lap)
            .putBoolean(KEY_PAUSED, paused)
            .putLong(KEY_UPDATED_AT, System.currentTimeMillis())
            .apply()
    }

    /** 读快照；模式字段缺失、数据损坏一律 null */
    fun load(ctx: Context): MockSnapshot? {
        val p = prefs(ctx)
        if (!p.getBoolean(KEY_ENABLED, false)) return null
        val updatedAt = p.getLong(KEY_UPDATED_AT, 0L)
        return when (p.getString(KEY_MODE, null)) {
            MODE_STATIC -> {
                if (!p.contains(KEY_LAT) || !p.contains(KEY_LNG)) return null
                MockSnapshot(
                    mode = MockMode.STATIC,
                    updatedAt = updatedAt,
                    lat = p.getDouble(KEY_LAT, 0.0),
                    lng = p.getDouble(KEY_LNG, 0.0),
                )
            }
            MODE_ROUTE -> {
                val raw = p.getString(KEY_POINTS, null) ?: return null
                val points = try {
                    raw.split(",").map { it.trim().toDouble() }.toDoubleArray()
                } catch (e: NumberFormatException) {
                    return null
                }
                if (points.size < 4 || points.size % 2 != 0) return null
                if (!p.contains(KEY_MIN_SPEED) || !p.contains(KEY_MAX_SPEED)) return null
                MockSnapshot(
                    mode = MockMode.ROUTE,
                    updatedAt = updatedAt,
                    points = points,
                    minSpeed = p.getDouble(KEY_MIN_SPEED, 0.0),
                    maxSpeed = p.getDouble(KEY_MAX_SPEED, 0.0),
                    traveled = p.getDouble(KEY_TRAVELED, 0.0),
                    lap = p.getInt(KEY_LAP, 0),
                    paused = p.getBoolean(KEY_PAUSED, false),
                )
            }
            else -> null
        }
    }

    /** 用户显式停止：一次性抹掉 enabled 与全部进度，任何并发闹钟都会因此自己退出 */
    fun clear(ctx: Context) {
        prefs(ctx).edit().clear().apply()
    }
}
