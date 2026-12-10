package com.qingqian.app

import android.app.Activity
import android.content.Intent
import androidx.activity.result.ActivityResult
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class LoginArgs {
    var url: String = ""
}

@InvokeArg
class CaptchaArgs {
    var url: String = ""
    var cookies: String = ""
}

@InvokeArg
class BrowseArgs {
    var url: String = ""
    /** 摄像头替身脚本（Rust 侧已压好、base64 成 data URL）；空串表示没底片 */
    var facecam: String = ""
    /** 直通播放注入脚本（腾讯视频 / B 站番剧）；空串表示这一页不需要 */
    var boost: String = ""
}

@InvokeArg
class CertArgs {
    var url: String = ""
    var cookies: String = ""
    var token: String = ""
    /** 摄像头替身脚本（人脸核验的主战场）；空串表示没底片，页面走真摄像头 */
    var facecam: String = ""
}

/**
 * platform-web 插件：打开平台原始网页完成登录，并回传登录 Cookie。
 *
 * 登录页有强制图形验证码，客户端无法静默登录，所以这里只负责
 * 「拉起网页 → 等用户登录 → 拿 Cookie → 关闭网页」，不注入任何凭证。
 */
@TauriPlugin
class PlatformWebPlugin(private val activity: Activity) : Plugin(activity) {

    /**
     * 用内置浏览器打开任意网页（不回传结果）。
     *
     * 必须走独立 Activity：主界面只有一个 WebView，外部站点一旦在它里面打开，
     * 青签的页面就被替换掉，而返回键监听器随页面一起失效，用户会被困在网页里。
     */
    @Command
    fun browse(invoke: Invoke) {
        val args = invoke.parseArgs(BrowseArgs::class.java)
        if (args.url.isEmpty()) {
            invoke.reject("网页地址为空")
            return
        }
        val intent = Intent(activity, PlatformWebActivity::class.java)
            .putExtra(PlatformWebActivity.EXTRA_URL, args.url)
            .putExtra(PlatformWebActivity.EXTRA_MODE, PlatformWebActivity.MODE_BROWSE)
            .putExtra(PlatformWebActivity.EXTRA_FACECAM, args.facecam)
            .putExtra(PlatformWebActivity.EXTRA_BOOST, args.boost)
        activity.runOnUiThread { activity.startActivity(intent) }
        invoke.resolve()
    }

    /**
     * 带登录态打开认证答题页（不等待返回）。
     *
     * 与人脸相关的采集全部交给页面自己的脚本，宿主只做两件事：
     * 注入账号 Cookie，让页面认得登录态；放行摄像头权限（见 PlatformWebActivity）。
     */
    @Command
    fun cert(invoke: Invoke) {
        val args = invoke.parseArgs(CertArgs::class.java)
        if (args.url.isEmpty()) {
            invoke.reject("网页地址为空")
            return
        }
        val intent = Intent(activity, PlatformWebActivity::class.java)
            .putExtra(PlatformWebActivity.EXTRA_URL, args.url)
            .putExtra(PlatformWebActivity.EXTRA_MODE, PlatformWebActivity.MODE_BROWSE)
            .putExtra(PlatformWebActivity.EXTRA_INJECT_COOKIES, args.cookies)
            .putExtra(PlatformWebActivity.EXTRA_TOKEN, args.token)
            .putExtra(PlatformWebActivity.EXTRA_FACECAM, args.facecam)
        activity.runOnUiThread { activity.startActivity(intent) }
        invoke.resolve()
    }

    @Command
    fun login(invoke: Invoke) {
        val args = invoke.parseArgs(LoginArgs::class.java)
        if (args.url.isEmpty()) {
            invoke.reject("网页地址为空")
            return
        }
        val intent = Intent(activity, PlatformWebActivity::class.java)
            .putExtra(PlatformWebActivity.EXTRA_URL, args.url)
            // 每次添加账号都从干净会话开始，避免直接复用上一次的登录态
            .putExtra(PlatformWebActivity.EXTRA_CLEAR_COOKIES, true)
        startActivityForResult(invoke, intent, "webLoginCallback")
    }

    /** 网页登录结束：成功回传整串 Cookie，用户返回则明确报「已取消」 */
    @ActivityCallback
    fun webLoginCallback(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode != Activity.RESULT_OK) {
            invoke.reject("已取消网页登录")
            return
        }
        val cookies = result.data?.getStringExtra(PlatformWebActivity.EXTRA_COOKIES)
        if (cookies.isNullOrEmpty()) {
            invoke.reject("网页登录未取到登录信息")
            return
        }
        val ret = JSObject()
        ret.put("cookies", cookies)
        invoke.resolve(ret)
    }

    /**
     * 打开学习通验证码页，用户手动验证后回传最新 Cookie。
     *
     * 必须注入账号当前 Cookie：验证码校验绑定服务端会话，
     * 没有会话的网页只会退回登录页，验证也不会作用到我们自己的请求上。
     */
    @Command
    fun captcha(invoke: Invoke) {
        val args = invoke.parseArgs(CaptchaArgs::class.java)
        if (args.url.isEmpty()) {
            invoke.reject("验证码地址为空")
            return
        }
        if (args.cookies.isEmpty()) {
            invoke.reject("账号登录信息为空，无法打开验证码页")
            return
        }
        val intent = Intent(activity, PlatformWebActivity::class.java)
            .putExtra(PlatformWebActivity.EXTRA_URL, args.url)
            .putExtra(PlatformWebActivity.EXTRA_MODE, PlatformWebActivity.MODE_CAPTCHA)
            .putExtra(PlatformWebActivity.EXTRA_INJECT_COOKIES, args.cookies)
        startActivityForResult(invoke, intent, "captchaCallback")
    }

    @ActivityCallback
    fun captchaCallback(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode != Activity.RESULT_OK) {
            invoke.reject("已取消验证码验证")
            return
        }
        val cookies = result.data?.getStringExtra(PlatformWebActivity.EXTRA_COOKIES)
        if (cookies.isNullOrEmpty()) {
            invoke.reject("验证码验证未取到登录信息")
            return
        }
        val ret = JSObject()
        ret.put("cookies", cookies)
        invoke.resolve(ret)
    }

    /** 取走地址栏关键字留下的平台；没有则返回空串 */
    @Command
    fun takePendingPlatform(invoke: Invoke) {
        val ret = JSObject()
        ret.put("platform", pendingPlatform ?: "")
        pendingPlatform = null
        invoke.resolve(ret)
    }

    companion object {
        /**
         * 地址栏本地导航关键字留下的平台（chaoxing / rencaiya）。
         *
         * 浏览页是独立 Activity，不能直接回调 Tauri 前端；这里留一个一次性标记，
         * 主界面回到前台后由前端轮询取走，与通知栏签到 key 的做法一致。
         */
        @Volatile
        var pendingPlatform: String? = null
    }
}
