package com.qingqian.mocklocation

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * 注入唤醒闹钟的排期/取消。
 *
 * 设计直接对齐刷课的 StudyAlarm：
 * - 每次触发先把自己排进 20 秒后的下一发，形成自续链，不依赖任何常驻定时器；
 * - 用 setExactAndAllowWhileIdle + RTC_WAKEUP，息屏/Doze 下也能把被冻结或已被
 *   回收的进程唤醒；
 * - Android 12+ 后台启动前台服务的豁免之一就是「精确闹钟广播」，所以复活
 *   服务必须由这个广播驱动，而不是随便找个后台线程去 startForegroundService。
 *
 * 校园跑与静态注入共用这一条链：两者都需要「划掉最近任务、进程被回收后继续注入」。
 */
internal object MockAlarm {

    private const val TAG = "MockAlarmReceiver"

    /** 与刷课一致：20 秒一拍。太快没必要，太慢会导致复活延迟可感知 */
    private const val INTERVAL_SECS = 20L
    private const val REQUEST_CODE = 0x5252

    private fun pendingIntent(context: Context): PendingIntent =
        PendingIntent.getBroadcast(
            context,
            REQUEST_CODE,
            Intent(context, MockAlarmReceiver::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

    /**
     * 排下一发。
     * 失败（例如精确闹钟权限被系统收回）会抛异常，由调用方写进 alarmError
     * 让前端看到——不做「退化成 set()」的静默降级。
     */
    fun schedule(context: Context) {
        val app = context.applicationContext
        val am = app.getSystemService(Context.ALARM_SERVICE) as AlarmManager
        am.setExactAndAllowWhileIdle(
            AlarmManager.RTC_WAKEUP,
            System.currentTimeMillis() + INTERVAL_SECS * 1000,
            pendingIntent(app),
        )
        Log.i(TAG, "next wakeup in ${INTERVAL_SECS}s")
    }

    fun cancel(context: Context) {
        val app = context.applicationContext
        val am = app.getSystemService(Context.ALARM_SERVICE) as AlarmManager
        val pi = pendingIntent(app)
        am.cancel(pi)
        pi.cancel()
    }
}

/**
 * 注入唤醒看门狗：进程被系统回收后把注入服务拉起来，并续排下一次闹钟。
 *
 * 与刷课 StudyAlarmReceiver 的差异只有一处：这边判断的是
 * MockLocationService.isRunning（服务本身就是全部状态），
 * 刷课判断的是 :core 进程里的 Rust runtime。
 *
 * 校园跑与静态注入都走这里——位置模拟不能在应用切后台时单独死掉，
 * 而刷课/刷题在 `:core` 里本来就不受影响。
 */
class MockAlarmReceiver : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent) {
        val app = context.applicationContext

        // 1) 先续下一发：后面任何一步抛异常，唤醒链都不能断
        try {
            MockAlarm.schedule(app)
        } catch (e: Exception) {
            MockLocationService.alarmError =
                "续排唤醒闹钟失败：${e.javaClass.simpleName}: ${e.message}"
            Log.e("MockAlarmReceiver", MockLocationService.alarmError!!, e)
        }

        // 2) 用户已经显式停止：撤销闹钟，永不复活
        if (!MockSessionStore.isEnabled(app)) {
            MockAlarm.cancel(app)
            Log.i("MockAlarmReceiver", "session disabled, alarm cancelled")
            return
        }

        // 3) 服务还活着：这只是看门狗心跳，不重启、不重置进度
        if (MockLocationService.isRunning) {
            Log.i("MockAlarmReceiver", "service alive, watchdog tick")
            return
        }

        // 4) 进程被回收：用 ACTION_RESUME 让服务从持久化快照恢复
        try {
            app.startForegroundService(
                Intent(app, MockLocationService::class.java)
                    .setAction(MockLocationService.ACTION_RESUME)
            )
            Log.i("MockAlarmReceiver", "service revived from persistent session")
        } catch (e: Exception) {
            // 精确定时广播豁免被 ROM 额外限制时会走到这里，必须让用户看到
            MockLocationService.alarmError =
                "后台复活注入服务失败：${e.javaClass.simpleName}: ${e.message}"
            Log.e("MockAlarmReceiver", MockLocationService.alarmError!!, e)
        }
    }
}
