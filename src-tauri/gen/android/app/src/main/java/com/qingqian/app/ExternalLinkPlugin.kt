package com.qingqian.app

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@InvokeArg
class OpenLinkArgs {
    var url: String = ""
}

/**
 * external-link 插件：把链接交给用户自己的浏览器打开。
 *
 * 不复用 PlatformWebActivity：那个是应用内 WebView，专门承载需要注入 Cookie 的
 * 平台登录页；备案、公告这类展示型页面应该在用户熟悉的浏览器里打开——地址栏可见、
 * 能收藏、按返回键回到青签。
 */
@TauriPlugin
class ExternalLinkPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun open(invoke: Invoke) {
        val args = invoke.parseArgs(OpenLinkArgs::class.java)
        val uri = Uri.parse(args.url)
        // 只接受 http/https：intent://、file:// 之流会把「打开网页」变成
        // 「启动任意组件」，这里没有理由开口子。
        val scheme = uri.scheme?.lowercase()
        if (scheme != "http" && scheme != "https") {
            invoke.reject("只能打开 http/https 链接：${args.url}")
            return
        }
        val intent = Intent(Intent.ACTION_VIEW, uri).addCategory(Intent.CATEGORY_BROWSABLE)
        try {
            activity.startActivity(intent)
        } catch (e: ActivityNotFoundException) {
            invoke.reject("手机上没有任何浏览器可以打开这个链接")
            return
        }
        invoke.resolve()
    }
}
