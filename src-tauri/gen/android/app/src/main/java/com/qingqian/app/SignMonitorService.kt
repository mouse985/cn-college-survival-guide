package com.qingqian.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.os.Build
import android.os.IBinder

/**
 * 签到监控保活服务：只负责把进程挂在前台，真正的轮询逻辑在 Rust 侧运行。
 * 没有这个前台服务，App 退到后台后进程会被系统回收，签到提醒就断了。
 */
class SignMonitorService : Service() {

    companion object {
        private const val CHANNEL_ID = "sign_monitor"
        private const val NOTIFICATION_ID = 1
    }

    override fun onCreate() {
        super.onCreate()
        startForeground(NOTIFICATION_ID, buildNotification())
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun buildNotification(): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "签到监控",
                NotificationManager.IMPORTANCE_LOW,
            ).apply { description = "保持进程存活以持续检测签到活动" }
            manager.createNotificationChannel(channel)
        }

        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }

        return builder
            .setSmallIcon(R.drawable.ic_stat_qingqian)
            .setContentTitle("青签正在监控签到")
            .setContentText("有新的签到活动会立即提醒")
            .setOngoing(true)
            .build()
    }
}
