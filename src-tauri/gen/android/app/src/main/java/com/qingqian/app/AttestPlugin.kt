package com.qingqian.app

import android.app.Activity
import android.provider.Settings
import android.util.Base64
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

/** 签名/解密入参，统一用 base64 */
@InvokeArg
class AttestArgs {
    var data: String = ""
}

/** 把异常链展开成一行，便于定位底层原因 */
private fun describe(error: Throwable): String =
    generateSequence(error) { it.cause }
        .joinToString(" <- ") { "${it.javaClass.simpleName}: ${it.message}" }

/**
 * attest 插件：暴露设备公钥、签名、解密、系统设备标识四个动作。
 */
@TauriPlugin
class AttestPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun publicKey(invoke: Invoke) {
        try {
            val result = JSObject()
            result.put(
                "pubkey",
                Base64.encodeToString(AttestBox.publicKeyDer(), Base64.NO_WRAP),
            )
            invoke.resolve(result)
        } catch (e: Exception) {
            invoke.reject("读取设备公钥失败: ${e.message}")
        }
    }

    @Command
    fun androidId(invoke: Invoke) {
        try {
            val value = Settings.Secure.getString(
                activity.contentResolver,
                Settings.Secure.ANDROID_ID,
            )
            if (value.isNullOrEmpty()) {
                invoke.reject("系统未返回 ANDROID_ID")
                return
            }
            val result = JSObject()
            result.put("androidId", value)
            invoke.resolve(result)
        } catch (e: Exception) {
            invoke.reject("读取 ANDROID_ID 失败: ${describe(e)}")
        }
    }

    @Command
    fun sign(invoke: Invoke) {
        try {
            val data = Base64.decode(invoke.parseArgs(AttestArgs::class.java).data, Base64.NO_WRAP)
            val result = JSObject()
            result.put(
                "signature",
                Base64.encodeToString(AttestBox.sign(data), Base64.NO_WRAP),
            )
            invoke.resolve(result)
        } catch (e: Exception) {
            invoke.reject("设备签名失败: ${describe(e)}")
        }
    }

    @Command
    fun decrypt(invoke: Invoke) {
        try {
            val data = Base64.decode(invoke.parseArgs(AttestArgs::class.java).data, Base64.NO_WRAP)
            val result = JSObject()
            result.put(
                "plain",
                Base64.encodeToString(AttestBox.decrypt(data), Base64.NO_WRAP),
            )
            invoke.resolve(result)
        } catch (e: Exception) {
            invoke.reject("设备解密失败: ${describe(e)}")
        }
    }
}
