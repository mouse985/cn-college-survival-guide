package com.qingqian.app

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.PowerManager
import android.util.Log

/** 闹钟 PendingIntent 里携带的唤醒间隔（秒），调度与接收两处共用 */
private const val EXTRA_INTERVAL_SECS = "interval_secs"

/**
 * 唤醒间隔。
 *
 * 必须大于 [WAKE_LOCK_MS]：闹钟比上一发的持锁时长还密的话，后一发在旧锁到期前
 * 就把新锁续上，CPU 整夜空转、耗电暴涨（`setReferenceCounted(false)` 下每发都是
 * 一次 acquire，超时不会叠加）。
 */
const val ALARM_INTERVAL_SECS = 20L

/** 单次唤醒后持锁时长：足够一次上报的 HTTP 往返，又留出 5s 给系统真正 suspend */
private const val WAKE_LOCK_MS = 15_000L

private const val REQUEST_CODE = 0x5157

private const val TAG = "QingqianAlarm"

/**
 * 刷课队列运行期间的唤醒源。
 *
 * HyperOS/MIUI 的 GreezeManager 会在息屏后冻结 uid 的 cgroup，前台服务也拦不住；
 * 系统仍允许 `setExactAndAllowWhileIdle` 把被冻结的进程 thaw 起来。这里用 RTC_WAKEUP
 * 精确闹钟维持一条自续的唤醒链：闹钟触发 → 立刻排下一发 → 短暂持 PARTIAL_WAKE_LOCK
 * 让 `:core` 里的 Rust worker 把该发的心跳发出去。
 *
 * 真正「该不该上报」由 Rust worker 按墙钟判断（见 api/video.rs 的 catchup 分支），
 * 闹钟只负责提供运行机会，所以间隔可以远小于上报间隔。
 *
 * 生命周期的归属变了：以前由 Rust 侧调用插件开关（引用计数挂在进程内静态量上），
 * 进程一重启计数就归零，`stop` 变成空操作，系统闹钟永远留着；现在由
 * [StudyOverlayService] 在 `onCreate` 排第一发、`onDestroy` 取消，与「刷课服务
 * 是否活着」严格同寿。
 */
object StudyAlarm {

    fun schedule(context: Context, intervalSecs: Long) {
        val manager = context.getSystemService(AlarmManager::class.java)
        val triggerAt = System.currentTimeMillis() + intervalSecs * 1000
        manager.setExactAndAllowWhileIdle(
            AlarmManager.RTC_WAKEUP,
            triggerAt,
            pending(context, intervalSecs),
        )
    }

    fun cancel(context: Context) {
        context.getSystemService(AlarmManager::class.java).cancel(pending(context, 0L))
    }

    private fun pending(context: Context, intervalSecs: Long): PendingIntent {
        val intent = Intent(context, StudyAlarmReceiver::class.java)
            .putExtra(EXTRA_INTERVAL_SECS, intervalSecs)
        return PendingIntent.getBroadcast(
            context,
            REQUEST_CODE,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }
}

/**
 * 闹钟到点回调（跑在 `:core` 进程里，见 Manifest 的 `android:process`）。
 *
 * 三件事，都是毫秒级：
 * 1. 续下一发——唤醒链不能自己断；
 * 2. 进程还活着（[RuntimeState.ready]）就持锁，让 tokio worker 把落后墙钟的上报补齐；
 * 3. 进程已被回收就 `startForegroundService` 把 `:core` 重新拉起来。Service 的
 *    `onCreate` 会经 [CoreBridge] 重启 Rust runtime，由它读 `study_queue.json`
 *    把没跑完的队列续上——不再需要拉起 Activity。
 *
 * 后台启动前台服务在 Android 12+ 受限，但这里有两条豁免同时成立：应用持有
 * `SYSTEM_ALERT_WINDOW`；且本广播由精确闹钟触发。若 OEM 仍然拦截，抛出的异常
 * 直接记日志，不做降级。
 */
class StudyAlarmReceiver : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent) {
        val intervalSecs = intent.getLongExtra(EXTRA_INTERVAL_SECS, 0L)
        if (intervalSecs <= 0L) {
            return
        }
        // 先续下一发：无论进程死不死，唤醒链都不能自己断
        StudyAlarm.schedule(context, intervalSecs)

        if (!RuntimeState.ready) {
            // 这个进程实例里 Rust runtime 不存在，说明进程刚被系统回收又被闹钟拉起来。
            // 交给 Service：它是唯一会调用 CoreBridge.start 的地方。
            Log.i(TAG, "进程已死，拉起刷课服务恢复 runtime")
            context.startForegroundService(Intent(context, StudyOverlayService::class.java))
        }

        val power = context.getSystemService(PowerManager::class.java)
        power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "qingqian:study-alarm").apply {
            setReferenceCounted(false)
            // 用超时自动释放，不显式 release：onReceive 返回后进程可能立刻又被冻住，
            // 显式释放反而会把还没跑完的上报掐断
            acquire(WAKE_LOCK_MS)
        }
    }
}
