package com.qingqian.app

import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.os.Build
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class NotifyArgs {
    var key: String = ""
    var title: String = ""
    var body: String = ""
}

/**
 * sign-notify 插件：把后台监控发现的签到活动弹到系统通知栏。
 *
 * 通知点击后由 MainActivity 把 key 存进 [pendingKey]，前端下次轮询取走并
 * 直接跳转到该签到的取码入口。
 */
@TauriPlugin
class SignNotifyPlugin(private val activity: Activity) : Plugin(activity) {

    companion object {
        private const val CHANNEL_ID = "sign_notice"

        /** 通知栏点击带过来的签到 key，前端取走后清空 */
        @Volatile
        var pendingKey: String? = null
    }

    @Command
    fun notify(invoke: Invoke) {
        val args = invoke.parseArgs(NotifyArgs::class.java)
        show(args.key, args.title, args.body)
        invoke.resolve(JSObject())
    }

    @Command
    fun takePendingKey(invoke: Invoke) {
        val ret = JSObject()
        ret.put("key", pendingKey ?: "")
        pendingKey = null
        invoke.resolve(ret)
    }

    private fun show(key: String, title: String, body: String) {
        val manager = activity.getSystemService(NotificationManager::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                "签到提醒",
                NotificationManager.IMPORTANCE_HIGH,
            ).apply { description = "有新的签到活动时提醒" }
            manager.createNotificationChannel(channel)
        }

        val open = Intent(activity, MainActivity::class.java).apply {
            putExtra("sign_key", key)
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pending = PendingIntent.getActivity(
            activity,
            key.hashCode(),
            open,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            android.app.Notification.Builder(activity, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            android.app.Notification.Builder(activity)
        }

        builder
            .setSmallIcon(R.drawable.ic_stat_qingqian)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(android.app.Notification.BigTextStyle().bigText(body))
            .setAutoCancel(true)
            .setContentIntent(pending)
            .build()
            .let { manager.notify(key.hashCode(), it) }
    }
}
