package com.qingqian.app

import android.app.Activity
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

/**
 * integrity 插件：只回答「当前安装包是不是正式签名」。
 *
 * 真正的拦截在 Rust 的 `ensure_feature_access` 里：签名不一致时
 * 刷课/刷题/校园跑/模拟定位/取码/作业六个入口全部拒绝启动。
 */
@TauriPlugin
class IntegrityPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun status(invoke: Invoke) {
        val (trusted, reason) = Integrity.status(activity)
        val result = JSObject()
        result.put("trusted", trusted)
        result.put("reason", reason)
        invoke.resolve(result)
    }
}
