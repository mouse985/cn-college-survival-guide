package com.qingqian.app

import android.app.Activity
import android.util.Base64
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

/**
 * secret 插件：只把 DEK 交给 Rust 主进程，不暴露任何文件内容。
 *
 * Rust 侧在 setup 阶段调用一次，之后所有 `store.json` / `auth.json` / `ai_key.bin`
 * 的加解密都在 Rust 里完成。插件通道走的是 Activity 的 JNI 代理，
 * 所以只在主进程可用；`:core` 进程由 [CoreBridge] 直接把 DEK 作为 JNI 参数传进去。
 */
@TauriPlugin
class SecretPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun dek(invoke: Invoke) {
        try {
            val dek = SecretBox.getOrCreateDek(activity)
            val result = JSObject()
            result.put("dek", Base64.encodeToString(dek, Base64.NO_WRAP))
            invoke.resolve(result)
        } catch (e: Exception) {
            // 不吞异常：Rust 侧拿到 reject 后会记录并让凭证功能报错
            invoke.reject("本地密钥初始化失败: ${e.message}")
        }
    }
}
