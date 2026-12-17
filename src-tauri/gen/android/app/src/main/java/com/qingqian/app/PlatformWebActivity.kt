package com.qingqian.app

import android.annotation.SuppressLint
import android.Manifest
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.net.Uri
import android.net.http.SslError
import android.os.Bundle
import android.os.Environment
import android.text.InputType
import android.text.TextUtils
import android.util.Base64
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.webkit.ConsoleMessage
import android.webkit.CookieManager
import android.webkit.PermissionRequest
import android.webkit.SslErrorHandler
import android.webkit.WebChromeClient
import android.webkit.WebChromeClient.CustomViewCallback
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.appcompat.app.AppCompatActivity
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.webkit.WebViewCompat
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * 平台网页容器（博思登录 + 学习通验证码）。
 *
 * 登录模式（MODE_LOGIN）：
 * 1. 打开前先清空本 WebView 的 Cookie，保证是干净的一次登录；
 * 2. 用户在网页里自己输入账号密码 + 验证码；
 * 3. 页面每次加载/路由变化都检查一次 CookieManager，一旦出现 token 就立刻
 *    把整串 Cookie 回传给插件并结束 Activity —— 登录完成后继续停留在网页没有意义；
 * 4. 用户中途返回 = 取消（RESULT_CANCELED），由 Rust 侧报错，不做静默兜底。
 *
 * 验证码模式（MODE_CAPTCHA）：
 * 1. 先把该账号当前 Cookie 注入 CookieManager，再打开触发验证码的页面，
 *    保证验证码校验作用在同一条学习通会话上；
 * 2. 用户手动输入验证码；
 * 3. 用户返回时把 CookieManager 里的最新 Cookie 回传，Rust 侧合并回会话与账号库。
 *
 * 页面结构：原生顶部栏 + 细进度条 + WebView。
 * 顶部栏必须存在——只有裸 WebView 时用户唯一的出路是系统返回键，而登录站点会
 * 连续重定向、把 WebView 历史栈撑满，`canGoBack()` 长期为 true，按十几次都退不出去。
 * 因此右上角的「关闭」不判断网页历史，无条件结束本页回到 APP。
 *
 * 浏览模式（MODE_BROWSE）：
 * 1. 只负责把外部网页放在独立 Activity 里打开，不注入、不抓取、不回传任何 Cookie；
 * 2. 退出时不清理 Cookie，用户在该站点上的登录态可以保留；
 * 3. 主界面那个唯一的 WebView 因此不会被外部站点顶掉，返回键永远能回到青签。
 */
class PlatformWebActivity : AppCompatActivity() {

    private var webView: WebView? = null
    private var titleView: TextView? = null
    /** 地址栏：与桌面内置浏览器一致，可输入网址、搜索词或平台关键字 */
    private var addressView: EditText? = null
    private var progressBar: ProgressBar? = null
    private var captured = false
    private var finished = false
    private var mode = MODE_LOGIN
    private var targetUrl = ""
    /** 网页发起的摄像头请求：系统权限弹窗期间先挂起，授权回来后再放行 */
    private var pendingPermission: PermissionRequest? = null
    /** 是否已把 token 写进页面 localStorage（只写一次，避免 reload 循环） */
    private var tokenSynced = false
    /** 该账号的博思 token（由 Rust 侧传入，只用于写 localStorage） */
    private var injectedToken = ""
    /** JS 报错可能成百上千条，只记前若干条，避免刷爆诊断日志 */
    private var consoleErrors = 0
    /** UA 补丁是否已经挂到「文档起始」注入点上（false 时退回 onPageStarted 兜底） */
    private var uaPatchAtStart = false
    /** 摄像头替身脚本（Rust 侧读底片、压好、base64 成 data URL 后随 Intent 传进来） */
    private var facecamScript = ""
    /** 替身脚本是否挂到了文档起始注入点（false 时退回 onPageStarted 兜底） */
    private var facecamAtStart = false
    /** 直通播放悬浮按钮脚本（只有腾讯视频 / B 站番剧页非空） */
    private var boostScript = ""
    /** 直通播放脚本是否挂到了文档起始注入点 */
    private var boostAtStart = false
    /** 页内答题小点是否挂到了文档起始注入点（false 时退回 onPageStarted 兜底） */
    private var dotAtStart = false
    /** HTML5 视频全屏时承载画面的视图与回调（WebChromeClient.onShowCustomView） */
    private var customView: View? = null
    private var customViewCallback: CustomViewCallback? = null

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // 网页会盖在系统栏下面：跟主界面保持一致，深色底 + 浅色图标
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        // 允许窗口铺到挖孔区域：否则横屏时系统会在顶部/侧边留一条黑边，
        // 表现为导航栏上方一大块空白，页面可用高度被硬生生压掉
        window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }

        val url = intent.getStringExtra(EXTRA_URL)
        if (url.isNullOrEmpty()) {
            finish()
            return
        }
        targetUrl = url
        mode = intent.getStringExtra(EXTRA_MODE) ?: MODE_LOGIN
        // 手机竖屏下桌面版网页会被挤扁，开到这一页就先转横屏；
        // 清单里已经声明了 orientation|screenSize，旋转不会重建 Activity
        applyPhoneLandscape()
        val clearCookies = intent.getBooleanExtra(EXTRA_CLEAR_COOKIES, false)
        val injected = intent.getStringExtra(EXTRA_INJECT_COOKIES)
        injectedToken = intent.getStringExtra(EXTRA_TOKEN).orEmpty()
        facecamScript = intent.getStringExtra(EXTRA_FACECAM).orEmpty()
        boostScript = intent.getStringExtra(EXTRA_BOOST).orEmpty()

        setContentView(buildContent())
        setupWebView()
        // 手机打开内置浏览器会被强制横屏：直接进入沉浸式全屏，
        // 页面从顶部工具栏开始，不再被系统状态栏挤出一条空隙
        applyImmersiveByOrientation()

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                goBackOrExit()
            }
        })

        val wv = webView ?: return
        if (mode == MODE_CAPTCHA || !injected.isNullOrEmpty()) {
            injectCookies(injected.orEmpty(), url)
            wv.loadUrl(url)
        } else if (clearCookies) {
            // 安卓整机只有一份网页存储：除 Cookie 外，站点还可能在 localStorage
            // 里记住上一个账号。只清 Cookie 不够，两样一起清才是干净的登录
            WebStorage.getInstance().deleteAllData()
            CookieManager.getInstance().removeAllCookies {
                runOnUiThread { webView?.loadUrl(url) }
            }
        } else {
            wv.loadUrl(url)
        }
    }

    /** 原生顶部栏 + 进度条 + WebView 的垂直容器 */
    private fun buildContent(): ViewGroup {
        val density = resources.displayMetrics.density
        fun dp(value: Int) = (value * density).toInt()

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(BG)
        }

        val bar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(BG)
            setPadding(dp(4), 0, dp(4), 0)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(TOOLBAR_HEIGHT_DP)
            )
        }

        val back = barButton(getString(R.string.platform_web_back), TEXT).apply {
            setOnClickListener { goBackOrExit() }
        }
        bar.addView(back)

        titleView = TextView(this).apply {
            setTextColor(TEXT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            gravity = Gravity.CENTER
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            text = defaultTitle()
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        bar.addView(titleView)

        bar.addView(barButton(getString(R.string.platform_web_refresh), TEXT_DIM).apply {
            setOnClickListener { webView?.reload() }
        })
        // 「关闭」不参与网页历史判断：无论网页退到哪一层，点了立刻回到 APP
        bar.addView(barButton(getString(R.string.platform_web_close), ACCENT).apply {
            setOnClickListener { finishWithResult() }
        })

        // 地址栏：与桌面 bar.html 同一套输入规则（网址 / 裸域名 / 必应搜索 / 平台关键字）
        val addressRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(BG)
            setPadding(dp(8), 0, dp(8), dp(4))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, dp(ADDRESS_HEIGHT_DP)
            )
        }
        val address = EditText(this).apply {
            setSingleLine(true)
            setTextColor(TEXT)
            setHintTextColor(TEXT_DIM)
            hint = "输入网址或搜索词"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            setBackgroundColor(ADDRESS_BG)
            setPadding(dp(10), 0, dp(10), 0)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            imeOptions = EditorInfo.IME_ACTION_GO
            // 不让系统自动填充托管这个输入框：部分 ROM 的安全键盘会与 autofill
            // 抢焦点，出现「键盘弹出但按键无效」
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            setText(targetUrl)
            layoutParams = LinearLayout.LayoutParams(0, dp(34), 1f)
            setOnEditorActionListener { _, actionId, _ ->
                if (actionId == EditorInfo.IME_ACTION_GO) {
                    submitAddress()
                    true
                } else {
                    false
                }
            }
        }
        addressView = address
        addressRow.addView(address)

        val progress = ProgressBar(
            this, null, android.R.attr.progressBarStyleHorizontal
        ).apply {
            max = 100
            progressTintList = ColorStateList.valueOf(ACCENT)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(2))
            visibility = ProgressBar.GONE
        }
        progressBar = progress

        // 系统「安全键盘 / 加密键盘」在 WebView 里经常收不到按键，改用子类把
        // IME 看到的密码类型改写成普通文本，页面显示与提交逻辑不变
        webView = NoSecureKeyboardWebView(this).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f
            )
            // 安全键盘/加密键盘在部分 ROM 上会与 autofill 抢焦点，
            // 关掉托管并保证可获取焦点，按键才会落到页面的 input 上
            isFocusable = true
            isFocusableInTouchMode = true
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        }

        root.addView(bar)
        root.addView(addressRow)
        root.addView(progress)
        root.addView(webView)

        // 边到边：顶部给状态栏让位，底部同时吃掉系统栏、手势条和软键盘，
        // 页面从原生导航栏下方开始，和普通浏览器的可视区一致。
        ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or
                    WindowInsetsCompat.Type.displayCutout() or
                    WindowInsetsCompat.Type.ime() or
                    // 手势导航下 navigationBars 可能是 0，只取 systemBars 会让页面底部
                    // 压在手势条下面（表现为网页自己那条底栏点不到）
                    WindowInsetsCompat.Type.mandatorySystemGestures()
            )
            // 横屏沉浸式下系统栏已经隐藏：剩下的顶部 inset 只可能是状态栏残影
            // 或长边挖孔。继续按 padding 处理会在导航栏上方留一条空白，
            // 所以横屏顶部归零；左右和底部仍按安全区避让。
            val landscape =
                resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
            val top = if (landscape) 0 else bars.top
            view.setPadding(bars.left, top, bars.right, bars.bottom)
            insets
        }
        ViewCompat.requestApplyInsets(root)
        return root
    }

    private fun barButton(label: String, color: Int): TextView = TextView(this).apply {
        text = label
        setTextColor(color)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
        gravity = Gravity.CENTER
        // 点击区保证 44dp 以上，三键导航机型上也好按
        minWidth = (44 * resources.displayMetrics.density).toInt()
        setPadding(
            (12 * resources.displayMetrics.density).toInt(),
            (10 * resources.displayMetrics.density).toInt(),
            (12 * resources.displayMetrics.density).toInt(),
            (10 * resources.displayMetrics.density).toInt(),
        )
    }

    private fun defaultTitle(): String = when (mode) {
        MODE_CAPTCHA -> getString(R.string.platform_web_captcha_title)
        MODE_BROWSE -> getString(R.string.platform_web_browse_title)
        else -> getString(R.string.platform_web_title)
    }

    /**
     * 页内 UA 补丁：`settings.userAgentString` 只改 HTTP 头，
     * `navigator.userAgent` 还是真机值，站点交叉验证一下就能看出这是手机。
     *
     * 优先用 `addDocumentStartJavaScript`（WebView 105+），它在文档创建后、
     * 页面脚本之前执行，正好卡在设备嗅探之前；老机型没有这个接口时退回
     * `onPageStarted` 里的 `evaluateJavascript` 兜底。
     */
    private fun installUaPatch(wv: WebView) {
        try {
            WebViewCompat.addDocumentStartJavaScript(wv, DESKTOP_UA_JS, setOf("*"))
            uaPatchAtStart = true
        } catch (e: Throwable) {
            uaPatchAtStart = false
            diagLog("webview", "文档起始注入不可用，退回页面开始注入：${e.message}")
        }
    }

    /**
     * 摄像头替身：Rust 侧读底片、压成 data URL、拼成完整脚本随 Intent 传进来，
     * 这里必须在「文档起始」注入——页面自己会先探 navigator.mediaDevices，
     * 我们的 getUserMedia 覆写要抢在它之前生效。
     *
     * 安卓端此前完全没有这一步：`facecam.rs` 整段只编译在 Windows 上，
     * 于是人才呀的人脸核验在手机上一律弹真摄像头，替身照片根本用不上。
     * 没有底片时脚本是空串，这里直接跳过（页面照常走真摄像头）。
     */
    private fun installFacecam(wv: WebView) {
        val js = facecamScript
        if (js.isEmpty()) {
            diagLog("webview", "没有底片，跳过摄像头替身注入")
            return
        }
        try {
            WebViewCompat.addDocumentStartJavaScript(wv, js, setOf("*"))
            facecamAtStart = true
            diagLog("webview", "摄像头替身已注入：文档起始，${js.length} 字符")
        } catch (e: Throwable) {
            facecamAtStart = false
            diagLog("webview", "替身文档起始注入不可用，退回页面开始注入：${e.message}")
        }
    }

    /**
     * 把页内答题小点挂到「文档起始」注入点。
     *
     * 与 UA 补丁、摄像头替身同一时机：页面上任何脚本运行之前就把点建好，
     * 不会因为页面自绘的 z-index 覆盖层而看不见。老机型没有文档起始注入
     * 接口时置 `dotAtStart = false`，由 `onPageStarted` 兜底。
     */
    private fun installPageDot(wv: WebView) {
        try {
            WebViewCompat.addDocumentStartJavaScript(wv, PAGE_DOT_JS, setOf("*"))
            dotAtStart = true
            diagLog("webview", "页内答题小点已注入：文档起始，触区 34px / 圆点 16px")
        } catch (e: Throwable) {
            dotAtStart = false
            diagLog("webview", "小点文档起始注入不可用，退回页面开始注入：${e.message}")
        }
    }

    /**
     * 直通播放悬浮按钮：浏览模式统一带进来（腾讯视频 + B 站两段拼在一起）。
     *
     * 两段脚本各自在开头判断域名与播放页路径，不在目标页直接返回，所以注入到
     * 任意页面都不会产生副作用；这样用户从站点首页、搜索结果页点进播放页时
     * 按钮依然在。脚本自己的定时器负责站内 SPA 切集后的补挂。
     */
    private fun installBoost(wv: WebView) {
        val js = boostScript
        if (js.isEmpty()) return
        try {
            WebViewCompat.addDocumentStartJavaScript(wv, js, setOf("*"))
            boostAtStart = true
            diagLog("webview", "直通播放按钮已注入：文档起始，${js.length} 字符")
        } catch (e: Throwable) {
            boostAtStart = false
            diagLog("webview", "直通播放文档起始注入不可用，退回页面开始注入：${e.message}")
        }
    }

    /**
     * 手机竖屏打开内置浏览器时自动转横屏。     *
     * 桌面版网页在竖屏手机上是「一条竖线」：导航栏挤没、表格横向滚动、
     * 选项被压成两三行。横屏是最省事的解法——不用改站点、不用缩放页面。
     *
     * 判定用 `smallestScreenWidthDp < 600`：600dp 是 Android 上平板的分界线，
     * 折叠屏展开态也在 600 以上，那些设备竖屏本来就够宽，不需要强制旋转。
     */
    private fun applyPhoneLandscape() {
        val smallest = resources.configuration.smallestScreenWidthDp
        if (smallest >= PHONE_SMALLEST_WIDTH_DP) return
        if (requestedOrientation == ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE) return
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
        diagLog("webview", "手机竖屏打开内置浏览器，自动转横屏 smallestWidthDp=$smallest")
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun setupWebView() {
        val wv = webView ?: return
        wv.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            // 登录页里有账号密码：不允许 WebView 记住表单与密码
            saveFormData = false
            savePassword = false
            // 接近 Chrome 的默认视口行为，避免桌面版登录页被放大到只能看到局部
            useWideViewPort = true
            loadWithOverviewMode = true
            builtInZoomControls = false
            displayZoomControls = false
            // 无论什么设备，都按「电脑上的 Chrome」对外报身份：
            // 不少站点会直接把手机 UA 挡在「请用电脑打开」的页面上
            userAgentString = DESKTOP_UA
            // 视频页普遍靠自动播放（多为静音）启动播放器；WebView 默认要求
            // 用户手势，页面自己调用 play() 会被直接拒绝，表现为「点了没反应」。
            mediaPlaybackRequiresUserGesture = false
        }
        installUaPatch(wv)
        // 摄像头替身要跟 UA 补丁同一时机挂上：都在页面脚本之前
        installFacecam(wv)
        // 页内答题小点同理：早于页面脚本，才不会被页面自己的覆盖层压住
        installPageDot(wv)
        // 腾讯视频 / B 站番剧：直通播放悬浮按钮
        installBoost(wv)
        CookieManager.getInstance().setAcceptCookie(true)
        CookieManager.getInstance().setAcceptThirdPartyCookies(wv, true)

        wv.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(
                view: WebView,
                request: WebResourceRequest
            ): Boolean {
                val uri = request.url
                // 直通播放深链：页面脚本把端口与页面地址交给宿主，由宿主带登录态开播放页
                if (uri.scheme == BOOST_SCHEME) {
                    handleBoostLink(uri)
                    return true
                }
                if (uri.scheme == "http" || uri.scheme == "https") {
                    // 重定向回当前地址会产生一条什么也不改变的历史记录，
                    // 这正是 canGoBack() 永远为 true 的来源，直接拦掉
                    if (request.isForMainFrame && uri.toString() == view.url) return true
                    return false
                }
                // 非 http(s) 跳转（拨号、第三方 App 深链）不在内置浏览器里处理
                runCatching { startActivity(Intent(Intent.ACTION_VIEW, uri)) }
                return true
            }

            override fun onPageStarted(view: WebView, url: String, favicon: android.graphics.Bitmap?) {
                super.onPageStarted(view, url, favicon)
                progressBar?.visibility = ProgressBar.VISIBLE
                // 本地播放页要一直亮屏，退回普通页面时撤掉标志
                syncWakeLock(url)
                // 老机型没有文档起始注入接口时在这里兜底（可能晚于页面的嗅探脚本，
                // 但 SPA 二次渲染时仍然管用）
                if (!uaPatchAtStart) {
                    runCatching { view.evaluateJavascript(DESKTOP_UA_JS, null) }
                }
                // 替身同样兜底：老机型没有文档起始注入接口时，页面刚开始加载就补一次
                // （SPA 二次取流时仍然管用；一次性取流可能已经错过，日志里能看出走的是哪条路）
                if (!facecamAtStart && facecamScript.isNotEmpty()) {
                    runCatching { view.evaluateJavascript(facecamScript, null) }
                }
                // 小点同样兜底：老机型没有文档起始注入接口时，页面刚开始加载就补一次
                if (!dotAtStart) {
                    runCatching { view.evaluateJavascript(PAGE_DOT_JS, null) }
                }
                // 直通播放同样兜底：脚本自带域名判断，非目标页什么都不做
                if (!boostAtStart && boostScript.isNotEmpty()) {
                    runCatching { view.evaluateJavascript(boostScript, null) }
                }
                // 文档已建立、页面脚本还没跑，这是写 localStorage 的最佳时机
                syncTokenOnStart(view, url)
            }

            override fun onPageFinished(view: WebView, url: String) {
                super.onPageFinished(view, url)
                progressBar?.visibility = ProgressBar.GONE
                // 地址栏跟随页面跳转；用户正在输入时不打断
                if (url.startsWith("http://") || url.startsWith("https://")) {
                    addressView?.let { if (!it.hasFocus()) it.setText(url) }
                }
                // 老机型没有文档起始注入时，onPageStarted 那次可能落空（文档还没建好）。
                // 页面加载完再补一次：认证页的人脸通常是用户点击后才开始取流，这一枪能赶上。
                if (!facecamAtStart && facecamScript.isNotEmpty()) {
                    runCatching { view.evaluateJavascript(facecamScript, null) }
                }
                // 直通播放在页面加载完再补一次：SPA 首屏可能晚于 onPageStarted
                if (!boostAtStart && boostScript.isNotEmpty()) {
                    runCatching { view.evaluateJavascript(boostScript, null) }
                }
                captureIfLoggedIn(url)
                // 早期注入没成功时再补一次，写完需要重新加载让 SPA 读到
                syncTokenAfterLoad(view, url)
            }

            /** 单页应用的客户端路由不会触发 onPageFinished，这里再补一次检查 */
            override fun doUpdateVisitedHistory(view: WebView, url: String, isReload: Boolean) {
                super.doUpdateVisitedHistory(view, url, isReload)
                captureIfLoggedIn(url)
            }

            /**
             * 主页面加载失败（网络、协议被拦、地址不可达）落一条诊断日志。
             *
             * 只记主框架：子资源 404 不影响登录，记下来只会淹没真正的原因。
             * URL 去掉查询串，避免把 redirect / token 之类的东西写进外部日志。
             */
            override fun onReceivedError(
                view: WebView,
                request: WebResourceRequest,
                error: WebResourceError
            ) {
                if (!request.isForMainFrame) return
                diagLog(
                    "webview",
                    "主页面加载失败 code=${error.errorCode} desc=${error.description} " +
                        "url=${request.url.toString().substringBefore('?')}"
                )
            }

            /**
             * 证书校验失败：默认行为就是取消加载，这里额外留证。
             *
             * 华为 WebView 可能把 http 跳转强制升级成 https，而 sso 的 443 证书不可用，
             * 这类失败在页面上表现为一直加载，只有日志能看出是证书问题。
             */
            override fun onReceivedSslError(
                view: WebView,
                handler: SslErrorHandler,
                error: SslError
            ) {
                diagLog(
                    "webview",
                    "证书校验失败 primary=${error.primaryError} url=${error.url.substringBefore('?')}"
                )
                handler.cancel()
            }
        }

        wv.webChromeClient = object : WebChromeClient() {
            override fun onProgressChanged(view: WebView, newProgress: Int) {
                val bar = progressBar ?: return
                bar.progress = newProgress
                bar.visibility = if (newProgress >= 100) ProgressBar.GONE
                else ProgressBar.VISIBLE
            }

            override fun onReceivedTitle(view: WebView, title: String?) {
                // 站点标题为空时保留默认文案，避免顶部栏变成空白
                if (!title.isNullOrBlank()) titleView?.text = title
            }

            /**
             * HTML5 视频进入全屏。
             *
             * WebView 默认不实现这个回调：播放器点「全屏」后会没有反应，
             * 或者画面停在页面内一小块。这里把播放器提供的视图铺满整页，
             * 同时隐藏 WebView 与顶部栏，并保持屏幕常亮。
             */
            override fun onShowCustomView(view: View, callback: CustomViewCallback) {
                if (customView != null) {
                    callback.onCustomViewHidden()
                    return
                }
                customView = view
                customViewCallback = callback
                window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                val root = findViewById<ViewGroup>(android.R.id.content)
                root.addView(
                    view,
                    ViewGroup.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT,
                    ),
                )
                webView?.visibility = View.GONE
                // 视频全屏时同样收起系统栏，画面才是真正的整屏
                applyImmersiveByOrientation()
            }

            /** 退出全屏：移除播放器视图，恢复 WebView 与顶部栏 */
            override fun onHideCustomView() {
                hideCustomView()
            }

            /** 页面脚本报错：登录页卡在 loading 时，这里通常能看到真正原因 */
            override fun onConsoleMessage(msg: ConsoleMessage): Boolean {
                if (msg.messageLevel() == ConsoleMessage.MessageLevel.ERROR && consoleErrors < 20) {
                    consoleErrors++
                    diagLog(
                        "webview-js",
                        "${redact(msg.message())} @${msg.sourceId()}:${msg.lineNumber()}"
                    )
                }
                return true
            }

            /**
             * 网页申请摄像头（`getUserMedia`）。
             *
             * WebView 默认拒绝所有资源请求，不覆盖这个回调的话，认证页的
             * 人脸核验会直接停在校验环节。这里只放行视频采集，音频一律拒绝：
             * 需要的是画面，多给一个麦克风权限没有意义。
             */
            override fun onPermissionRequest(request: PermissionRequest) {
                val wantsVideo = request.resources.contains(PermissionRequest.RESOURCE_VIDEO_CAPTURE)
                if (!wantsVideo) {
                    request.deny()
                    return
                }
                runOnUiThread {
                    if (ContextCompat.checkSelfPermission(
                            this@PlatformWebActivity,
                            Manifest.permission.CAMERA,
                        ) == PackageManager.PERMISSION_GRANTED
                    ) {
                        request.grant(request.resources)
                        return@runOnUiThread
                    }
                    // 系统权限还没给：先挂起网页请求，等用户点完授权再放行
                    pendingPermission = request
                    ActivityCompat.requestPermissions(
                        this@PlatformWebActivity,
                        arrayOf(Manifest.permission.CAMERA),
                        REQ_CAMERA,
                    )
                }
            }
        }
    }

    /**
     * 直通播放深链（`qqboost://bili?p=<回环端口>&u=<base64url 页面地址>`）。
     *
     * 页面脚本读不到 HttpOnly 的 SESSDATA，只有宿主的 CookieManager 拿得到整份
     * Cookie。这里在后台线程先把 Cookie 同步给回环代理的 `/ski`，再回 UI 线程打开
     * 本地播放页；同步失败也照常打开——未登录就是 3 分钟试看，不能因此卡住。
     */
    private fun handleBoostLink(uri: Uri) {
        val port = uri.getQueryParameter("p").orEmpty()
        val page = uri.getQueryParameter("u").orEmpty()
        if (port.isEmpty() || page.isEmpty()) {
            diagLog("webview", "直通播放深链参数不完整 host=${uri.host}")
            return
        }
        val target = "http://127.0.0.1:$port/player?p=$port&u=$page"
        val site = uri.host.orEmpty()
        Thread {
            // CookieManager 读盘会阻塞，不能放在 UI 线程
            if (site == "bili") syncBiliCookie(port)
            runOnUiThread { webView?.loadUrl(target) }
        }.start()
    }

    /** 把 CookieManager 里的 B 站登录态（含 HttpOnly SESSDATA）同步给回环代理 */
    private fun syncBiliCookie(port: String) {
        val cookie = CookieManager.getInstance()
            .getCookie("https://www.bilibili.com").orEmpty()
        if (!cookie.contains("SESSDATA=")) {
            diagLog("webview", "B 站未登录，按匿名取流（会员集试看 3 分钟）")
            return
        }
        // 与 Rust 侧 URL_SAFE_NO_PAD 对齐：'-'、'_'，且不带 '=' 填充
        val token = Base64.encodeToString(
            cookie.toByteArray(Charsets.UTF_8),
            Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING,
        )
        val code = runCatching {
            val conn = URL("http://127.0.0.1:$port/ski/$token")
                .openConnection() as HttpURLConnection
            conn.connectTimeout = 3000
            conn.readTimeout = 5000
            try {
                conn.inputStream.use { it.readBytes() }
                conn.responseCode
            } finally {
                conn.disconnect()
            }
        }.getOrElse {
            diagLog("webview", "B 站登录态同步失败：${it.message}")
            return
        }
        if (code !in 200..299) diagLog("webview", "B 站登录态同步返回 $code")
    }

    /**
     * 本地播放页保持常亮。
     *
     * WebView 只在自己原生全屏（onShowCustomView）时保常亮；直通播放页是页面内的
     * `<video>`，系统超时一到就黑屏，长剧看不到一半。进 /player 加标志，退回站点撤掉。
     */
    private fun syncWakeLock(url: String) {
        val player = url.startsWith("http://127.0.0.1:") && url.contains("/player")
        if (player) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else if (customView == null) {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    /**
     * 退出 HTML5 视频全屏：Activity 与 WebChromeClient 共用一份收尾逻辑。
     * 返回键、顶部栏关闭、页面销毁都走这里。
     */
    private fun hideCustomView() {
        val view = customView ?: return
        customView = null
        (view.parent as? ViewGroup)?.removeView(view)
        customViewCallback?.onCustomViewHidden()
        customViewCallback = null
        // 全屏退出后按当前页面重新判定：还停在本地播放页就继续亮屏
        syncWakeLock(webView?.url.orEmpty())
        webView?.visibility = View.VISIBLE
        // 退出视频全屏后恢复与方向匹配的系统栏状态
        applyImmersiveByOrientation()
    }

    /**
     * 返回语义：优先退网页历史，退到底再离开本页。
     * 网页历史异常膨胀时用户也不必按几十次——顶部栏「关闭」可以随时直接退出。
     */
    private fun goBackOrExit() {
        // 视频全屏时返回键先退出全屏，而不是直接把整个浏览器关掉
        if (customView != null) {
            hideCustomView()
            return
        }
        val wv = webView
        if (wv != null && wv.canGoBack()) {
            wv.goBack()
            return
        }
        finishWithResult()
    }

    /** 结束本页并回传结果：验证码模式必须带上最新 Cookie */
    private fun finishWithResult() {
        if (finished) return
        finished = true
        if (mode == MODE_CAPTCHA) {
            val cookie = collectCookies(targetUrl)
            // 一进来就关闭、页面还没写入任何 Cookie 时当作取消，
            // 而不是回传空串让 Rust 侧报「未返回 Cookie」
            if (cookie.isEmpty()) {
                setResult(RESULT_CANCELED)
            } else {
                setResult(RESULT_OK, Intent().putExtra(EXTRA_COOKIES, cookie))
            }
        }
        finish()
    }

    /**
     * 登录成功的判定标准 = CookieManager 里出现 token。
     * 打开前已清空 Cookie，因此 token 只可能来自这次真实登录。
     * 验证码模式不适用该判定。
     */
    private fun captureIfLoggedIn(url: String) {
        if (mode != MODE_LOGIN || captured) return
        val cookie = CookieManager.getInstance().getCookie(url) ?: return
        val hasToken = cookie.split(';').any { it.trim().startsWith("token=") }
        if (!hasToken) return

        captured = true
        finishWithCookies(cookie)
    }

    private fun finishWithCookies(cookie: String) {
        if (finished) return
        finished = true
        setResult(RESULT_OK, Intent().putExtra(EXTRA_COOKIES, cookie))
        finish()
    }

    /**
     * 把账号当前 Cookie 注入对应域名。
     *
     * 注入目标必须跟着页面走：验证码页在学习通两个域之间跳，博思详情页在
     * ims.rencaiya.vip 上。把学习通 Cookie 写到博思域、或反过来，都只是
     * 往别人的站点里塞同名脏数据。
     */
    private fun injectCookies(raw: String, url: String) {
        if (raw.isEmpty()) return
        val cm = CookieManager.getInstance()
        val hosts = injectHosts(url)
        for (part in raw.split(";")) {
            val item = part.trim()
            val eq = item.indexOf('=')
            if (eq <= 0) continue
            val name = item.substring(0, eq).trim()
            val value = item.substring(eq + 1).trim()
            if (name.isEmpty()) continue
            for (host in hosts) {
                cm.setCookie(host, "$name=$value; Path=/")
            }
        }
        cm.flush()
    }

    /** 注入目标域：博思用自己的域，其余（验证码）用学习通两个域 */
    private fun injectHosts(url: String): List<String> =
        if (url.contains("rencaiya.vip")) listOf(RENCAIYA_HOST) else CHAOXING_HOSTS

    /** 汇总验证码相关域名的 Cookie（同名以后写入的为准） */
    private fun collectCookies(url: String): String {
        val cm = CookieManager.getInstance()
        val merged = LinkedHashMap<String, String>()
        for (host in listOf(url) + injectHosts(url)) {
            val raw = cm.getCookie(host) ?: continue
            for (part in raw.split(";")) {
                val item = part.trim()
                val eq = item.indexOf('=')
                if (eq <= 0) continue
                merged[item.substring(0, eq).trim()] = item.substring(eq + 1).trim()
            }
        }
        return merged.entries.joinToString("; ") { "${it.key}=${it.value}" }
    }

    /**
     * 写一条诊断日志：logcat 给现场调试，文件给用户反馈。
     *
     * 文件路径与 Rust 侧 diag 一致（`Android/data/<包名>/files/Documents/study_diag.log`），
     * 每行立即落盘——用户直接关掉登录容器时也能留下失败现场。
     */
    private fun diagLog(tag: String, message: String) {
        val stamp = SimpleDateFormat("yyyy-MM-dd HH:mm:ss.SSS", Locale.US).format(Date())
        val line = "$stamp [$tag] ${redact(message)}"
        Log.e(TAG, line)
        val dir = getExternalFilesDir(Environment.DIRECTORY_DOCUMENTS) ?: return
        runCatching { File(dir, "study_diag.log").appendText(line + "\n") }
    }

    /** 与 Rust 侧 diag 相同的脱敏口径：Key、Bearer、查询参数里的凭证 */
    private fun redact(text: String): String {
        var out = SECRET_KEY.replace(text, "sk-****")
        out = BEARER.replace(out, "Bearer ***")
        out = QUERY_SECRET.replace(out, "${'$'}1=***")
        return out
    }

    /**
     * 写 token 的 JS：把登录态放进博思页面的 localStorage。
     *
     * 博思 SPA 判断登录态读的是 localStorage 里的 token（CookieManager 那份是 SSO 留下的），
     * 只注入 Cookie 时页面仍会认为未登录。启动阶段先写一次，失败再在加载完成后补一次。
     * 页面若已跳到 SSO，`location.origin` 就不再匹配，脚本返回 skip，
     * 避免把 token 写进别的站点；`ok` 才算真正写入成功。
     */
    private fun writeTokenScript(): String? {
        if (injectedToken.isEmpty()) return null
        // token 只保留 JWT 合法字符，避免拼进 JS 时被引号截断
        val safe = injectedToken.filter { it.isLetterOrDigit() || it in "-._" }
        if (safe.isEmpty()) return null
        return "(function(){try{if(location.origin!=='https://ims.rencaiya.vip')return 'skip';" +
            "localStorage.setItem('token','$safe');return 'ok'}catch(e){return 'err'}})()"
    }

    /** 页面开始加载时注入：此时 SPA 的脚本还没执行，读到 token 就不会跳 SSO */
    private fun syncTokenOnStart(view: WebView, url: String) {
        if (tokenSynced || !url.startsWith(RENCAIYA_HOST)) return
        val script = writeTokenScript() ?: return
        view.evaluateJavascript(script) { result ->
            if (result.contains("ok")) tokenSynced = true
        }
    }

    /** 加载完成后的兜底：早期注入失败时写完再重新加载一次 */
    private fun syncTokenAfterLoad(view: WebView, url: String) {
        if (tokenSynced || !url.startsWith(RENCAIYA_HOST)) return
        val script = writeTokenScript() ?: return
        view.evaluateJavascript(script) { result ->
            if (!result.contains("ok")) return@evaluateJavascript
            tokenSynced = true
            view.loadUrl(targetUrl)
        }
    }

    /** 系统摄像头授权结果：授权则放行挂起的网页请求，否则明确拒绝 */
    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQ_CAMERA) return
        val request = pendingPermission ?: return
        pendingPermission = null
        if (grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) {
            request.grant(request.resources)
        } else {
            request.deny()
        }
    }

    /**
     * 横屏沉浸式全屏。
     *
     * 内置浏览器在手机上会自动转横屏；状态栏再占一条，页面可用高度会被压掉
     * 几十 dp，桌面版网页的顶部导航也被挤。横屏时隐藏系统栏，竖屏恢复；
     * HTML5 视频全屏时无论方向都保持隐藏。
     */
    private fun applyImmersiveByOrientation() {
        val landscape =
            resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        if (customView != null || landscape) {
            controller.systemBarsBehavior =
                WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        } else {
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
        // 系统栏显隐本身就是一次 inset 变化：立刻重算一次，让顶部 padding
        // 在横屏隐藏状态栏后马上归零，不会留下一条空白
        findViewById<ViewGroup>(android.R.id.content)?.let { ViewCompat.requestApplyInsets(it) }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyImmersiveByOrientation()
        // 系统栏显隐改变 WindowInsets：重新量一次，页面仍然从导航栏下方开始
        findViewById<ViewGroup>(android.R.id.content)?.let { ViewCompat.requestApplyInsets(it) }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // 输入法、系统弹窗、通知栏下拉都会让系统栏重新出现，回前台再收一次
        if (hasFocus) applyImmersiveByOrientation()
    }

    override fun onResume() {
        super.onResume()
        webView?.onResume()
    }

    override fun onPause() {
        webView?.onPause()
        super.onPause()
    }

    override fun onDestroy() {
        // 全屏播放中直接关闭页面时，先把播放器视图摘掉，避免 WindowLeaked
        if (customView != null) {
            hideCustomView()
        }
        // 登录/验证码容器里可能残留表单、缓存与 token Cookie：销毁前清干净，
        // 避免在 WebView 的持久化目录里留下可被 root 或备份带走的会话痕迹。
        // 回传的 Cookie 已由 Rust 写入加密后的 store.json，这里清理不影响后续。
        // 浏览模式例外：那是用户自己的站点登录态，清掉等于每次打开都要重新登录；
        // 磁盘缓存同样保留——每次关闭都清掉，下次打开所有图片/脚本/视频分片
        // 都要重新下载，页面看起来就是「一直很慢」。
        val wv = webView
        webView = null
        wv?.apply {
            clearFormData()
            clearHistory()
            if (mode != MODE_BROWSE) clearCache(true)
            destroy()
        }
        if (mode != MODE_BROWSE) {
            CookieManager.getInstance().removeAllCookies(null)
            CookieManager.getInstance().flush()
        }
        super.onDestroy()
    }

    /**
     * 地址栏提交：与桌面 bar.html 完全相同的优先级——
     * 平台关键字 → 带协议网址 → 裸域名 → 必应搜索。
     */
    private fun submitAddress() {
        val raw = addressView?.text?.toString().orEmpty()
        val platform = appAlias(raw)
        if (platform != null) {
            // 关键字不开网页：记下平台并结束浏览页，主界面回到前台后轮询取走
            PlatformWebPlugin.pendingPlatform = platform
            finish()
            return
        }
        val target = normalizeAddress(raw)
        addressView?.clearFocus()
        (getSystemService(INPUT_METHOD_SERVICE) as? InputMethodManager)
            ?.hideSoftInputFromWindow(addressView?.windowToken, 0)
        webView?.loadUrl(target)
    }

    private fun normalizeAddress(raw: String): String {
        val text = raw.trim()
        if (text.isEmpty()) return "https://www.bing.com/"
        if (text.startsWith("http://") || text.startsWith("https://")) return text
        if (!text.contains(Regex("\\s")) && text.contains('.')) return "https://$text"
        return "https://www.bing.com/search?q=" + URLEncoder.encode(text, "UTF-8")
    }

    private fun appAlias(raw: String): String? {
        val key = raw.filterNot { it.isWhitespace() }.lowercase()
        return when (key) {
            "qq学习通" -> "chaoxing"
            "qq博思", "qq人才呀" -> "rencaiya"
            else -> null
        }
    }

    companion object {
        const val EXTRA_URL = "url"
        /** 摄像头运行时权限的请求码 */
        private const val REQ_CAMERA = 4101
        const val EXTRA_CLEAR_COOKIES = "clearCookies"
        const val EXTRA_COOKIES = "cookies"
        const val EXTRA_MODE = "mode"
        const val EXTRA_INJECT_COOKIES = "injectCookies"
        const val EXTRA_TOKEN = "token"
        /** 摄像头替身脚本（Rust 侧生成；空串表示没有底片） */
        const val EXTRA_FACECAM = "facecam"
        /** 直通播放注入脚本（腾讯视频 / B 站番剧；空串表示这一页不需要） */
        const val EXTRA_BOOST = "boost"
        /** 页面脚本把「端口 + 当前页面地址」交给宿主的深链协议 */
        private const val BOOST_SCHEME = "qqboost"

        const val MODE_LOGIN = "login"
        const val MODE_CAPTCHA = "captcha"
        const val MODE_BROWSE = "browse"

        private const val TOOLBAR_HEIGHT_DP = 48
        /** 地址栏高度：桌面那条地址行是 38px，手机上按触控加到 40dp */
        private const val ADDRESS_HEIGHT_DP = 40

        /**
         * 内置浏览器统一对外声称的「设备身份」：一台 Windows 10 上的 Chrome 131。
         *
         * 有些站点（题库、文档站、网校后台）直接按 UA 分流，手机 UA 会被顶到
         * 「请用电脑打开」的空页面上，页面根本进不去。内置浏览器存在的意义就是
         * 「拿桌面页面干活」，所以不管手里是什么设备，UA 一律报电脑。
         */
        private const val DESKTOP_UA =
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
                "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"

        /**
         * 页内 UA 补丁：`userAgentString` 只改 HTTP 头里的 UA，
         * 脚本体里 `navigator.userAgent` 仍是真机值，站点会用
         * `userAgentData.mobile` / `platform` / `maxTouchPoints` 交叉验证。
         *
         * 用 `addDocumentStartJavaScript` 注入，保证赶在页面自己的嗅探脚本之前。
         */
        private const val DESKTOP_UA_JS = """
(function () {
  if (window.__qqUaPatch) return;
  window.__qqUaPatch = true;
  var UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
  function def(obj, key, value) {
    try { Object.defineProperty(obj, key, { get: function () { return value; }, configurable: true }); } catch (e) {}
  }
  def(navigator, "userAgent", UA);
  def(navigator, "appVersion", UA.replace("Mozilla/", ""));
  def(navigator, "platform", "Win32");
  def(navigator, "vendor", "Google Inc.");
  def(navigator, "maxTouchPoints", 0);
  def(navigator, "oscpu", "Windows NT 10.0; Win64; x64");
  def(navigator, "userAgentData", {
    brands: [{ brand: "Chromium", version: "131" }, { brand: "Google Chrome", version: "131" }],
    mobile: false,
    platform: "Windows"
  });
  try {
    var mm = window.matchMedia;
    window.matchMedia = function (q) {
      if (/pointer:\s*coarse|hover:\s*none/.test(String(q))) {
        return { matches: false, media: q, onchange: null, addListener: function () {}, removeListener: function () {}, addEventListener: function () {}, removeEventListener: function () {}, dispatchEvent: function () { return false; } };
      }
      return mm.apply(window, arguments);
    };
  } catch (e) {}
})();
"""

        /**
         * 页内答题小点（安卓版）。
         *
         * 桌面内置浏览器右下角那个小圆点来自 Rust 侧 `INJECT_BOOT_JS`；安卓端
         * 以前一条注入都没有，于是同一个页面在手机上「没有这个点」。这里补上
         * 同样形态的入口，并按手机重做了三件事：
         *
         * 1. 尺寸按触屏放大（34px 触区 + 16px 圆点），桌面的 15/9 在手机上
         *    手指根本点不到，视觉上也就「看不到」；
         * 2. 位置一律用 `visualViewport`（窗口实际可视区）夹取，而不是
         *    `innerWidth/innerHeight`（布局视口）。手机横屏 + 桌面像素视口时
         *    两者差得很多，按页面边缘算会把点摆到屏幕外面去；键盘弹出、
         *    缩放、旋转都会重新夹一次；
         * 3. 点按先置 `__qqFillReq`（与桌面同一握手标记），1.2 秒内没人消费
         *    就提示「安卓端暂不支持页内自动答题」——安卓侧没有
         *    `install_page_bridge`，不能假装点了会答题。
         */
        private const val PAGE_DOT_JS = """
(function () {
  if (window.top !== window) return;
  if (window.__qqDotReady) return;
  window.__qqDotReady = true;
  var KEY = "qqHotPosAndroid";
  var BOX = 34, DOT = 16, EDGE = 8;
  function vb() {
    var vv = window.visualViewport;
    var l = 0, t = 0, w = 0, h = 0;
    if (vv) { l = vv.offsetLeft || 0; t = vv.offsetTop || 0; w = vv.width || 0; h = vv.height || 0; }
    if (!(w > 0) || !(h > 0)) {
      var d = document.documentElement || {};
      w = d.clientWidth || window.innerWidth || 0;
      h = d.clientHeight || window.innerHeight || 0;
      l = 0; t = 0;
    }
    if (!(w > 0) || !(h > 0)) { w = 360; h = 640; }
    return { left: l, top: t, w: w, h: h, right: l + w, bottom: t + h };
  }
  function clamp(x, y) {
    var b = vb();
    var minX = b.left + EDGE, minY = b.top + EDGE;
    var maxX = b.right - BOX - EDGE, maxY = b.bottom - BOX - EDGE;
    if (maxX < minX) maxX = minX;
    if (maxY < minY) maxY = minY;
    return { x: Math.min(Math.max(x, minX), maxX), y: Math.min(Math.max(y, minY), maxY) };
  }
  function load() {
    try {
      var r = JSON.parse(localStorage.getItem(KEY) || "null");
      if (r && typeof r.x === "number" && typeof r.y === "number") return r;
    } catch (e) {}
    return null;
  }
  function save(x, y) { try { localStorage.setItem(KEY, JSON.stringify({ x: x, y: y })); } catch (e) {} }

  var hot = null, dot = null, toast = null, timer = 0;
  function style(el, obj) { for (var k in obj) { try { el.style.setProperty(k, obj[k]); } catch (e) {} } }

  function say(text) {
    try {
      if (!toast) {
        toast = document.createElement("div");
        toast.id = "__qqDotToast";
        style(toast, {
          position: "fixed", left: "50%", bottom: "24px", transform: "translateX(-50%)",
          "max-width": "86vw", padding: "8px 14px", "border-radius": "18px",
          background: "rgba(12,32,26,0.92)", color: "#E9F3ED", "font-size": "13px",
          "line-height": "1.4", "z-index": "2147483647", "pointer-events": "none",
          "box-shadow": "0 4px 16px rgba(0,0,0,0.35)", "text-align": "center"
        });
        document.body.appendChild(toast);
      }
      toast.textContent = text;
      toast.style.setProperty("display", "block");
      clearTimeout(timer);
      timer = setTimeout(function () { if (toast) toast.style.setProperty("display", "none"); }, 2200);
    } catch (e) {}
  }

  function place(x, y) {
    var p = clamp(x, y);
    if (hot) { hot.style.setProperty("left", p.x + "px"); hot.style.setProperty("top", p.y + "px"); }
    return p;
  }

  function ensure() {
    if (hot) return hot;
    if (!document.body) return null;
    hot = document.createElement("div");
    hot.id = "__qqHot";
    hot.setAttribute("data-qq-android", "1");
    style(hot, {
      position: "fixed", left: "0px", top: "0px", width: BOX + "px", height: BOX + "px",
      "border-radius": "50%", "z-index": "2147483643", "touch-action": "none",
      display: "flex", "align-items": "center", "justify-content": "center",
      background: "rgba(16,110,80,0.14)", border: "1px solid rgba(24,160,112,0.6)",
      "box-shadow": "0 2px 10px rgba(0,0,0,0.28)", "user-select": "none", opacity: "0.9"
    });
    dot = document.createElement("div");
    style(dot, {
      width: DOT + "px", height: DOT + "px", "border-radius": "50%",
      background: "#18a070", "box-shadow": "0 0 8px rgba(24,160,112,0.95)",
      "pointer-events": "none"
    });
    hot.appendChild(dot);
    document.body.appendChild(hot);

    var start = null, moved = 0;
    hot.addEventListener("pointerdown", function (e) {
      start = { x: e.clientX, y: e.clientY, left: parseFloat(hot.style.left) || 0, top: parseFloat(hot.style.top) || 0 };
      moved = 0;
      try { hot.setPointerCapture(e.pointerId); } catch (err) {}
      e.preventDefault();
    }, { passive: false });
    hot.addEventListener("pointermove", function (e) {
      if (!start) return;
      var dx = e.clientX - start.x, dy = e.clientY - start.y;
      moved = Math.max(moved, Math.abs(dx) + Math.abs(dy));
      place(start.left + dx, start.top + dy);
      e.preventDefault();
    }, { passive: false });
    hot.addEventListener("pointerup", function (e) {
      if (!start) return;
      var dx = e.clientX - start.x, dy = e.clientY - start.y;
      var p = place(start.left + dx, start.top + dy);
      save(p.x, p.y);
      var tapped = Math.abs(dx) + Math.abs(dy) < 12;
      start = null;
      if (!tapped) return;
      window.__qqFillReq = true;
      setTimeout(function () {
        if (window.__qqFillReq) {
          window.__qqFillReq = false;
          say("安卓端暂不支持页内自动答题，请在电脑端青签里作答");
        }
      }, 1200);
      e.preventDefault();
    }, { passive: false });
    hot.addEventListener("pointercancel", function () { start = null; });

    var pos = load();
    var b = vb();
    if (pos) place(pos.x, pos.y);
    else place(b.right - BOX - 14, b.top + Math.round(b.h * 0.5));
    return hot;
  }

  function boot() {
    if (!ensure()) return false;
    return true;
  }
  var tries = 0;
  var waiter = setInterval(function () {
    tries += 1;
    if (boot() || tries > 60) clearInterval(waiter);
  }, 120);

  function keep() {
    if (!hot) { boot(); return; }
    var x = parseFloat(hot.style.left) || 0;
    var y = parseFloat(hot.style.top) || 0;
    place(x, y);
  }
  window.addEventListener("resize", keep);
  window.addEventListener("orientationchange", function () { setTimeout(keep, 240); });
  try {
    if (window.visualViewport) {
      window.visualViewport.addEventListener("resize", keep);
      window.visualViewport.addEventListener("scroll", keep);
    }
  } catch (e) {}
  window.__qqDotInfo = function () {
    var b = vb();
    return {
      box: hot ? { left: hot.style.left, top: hot.style.top, w: BOX, h: DOT } : null,
      view: { left: b.left, top: b.top, w: b.w, h: b.h },
      inner: { w: window.innerWidth, h: window.innerHeight }
    };
  };
})();
"""

        /**
         * 窄屏设备（手机）判定：`smallestScreenWidthDp < 600` 就是手机尺寸，
         * 平板与折叠屏展开态都在这条线上。这类设备上竖屏打开内置浏览器，
         * 桌面版网页会被挤成一条，必须自动转横屏。
         */
        private const val PHONE_SMALLEST_WIDTH_DP = 600

        private const val TAG = "QingqianWeb"

        /** 诊断日志脱敏规则，与 diag.rs 保持一致 */
        private val SECRET_KEY = Regex("sk-[A-Za-z0-9]{16,}")
        private val BEARER = Regex("(?i)bearer\\s+[A-Za-z0-9._\\-]+")
        private val QUERY_SECRET = Regex("(?i)\\b(token|ak|access_token)=[^&\\s\"']+")

        private val BG = Color.parseColor("#0F1512")
        private val ADDRESS_BG = Color.parseColor("#16201B")
        private val TEXT = Color.parseColor("#E9F3ED")
        private val TEXT_DIM = Color.parseColor("#93AC9F")
        private val ACCENT = Color.parseColor("#3DDC97")

        /** 学习通验证码相关域名：验证码页与后续跳转都在这两个域之间 */
        private val CHAOXING_HOSTS = listOf(
            "https://mooc1-api.chaoxing.com",
            "https://mooc1.chaoxing.com"
        )

        /** 博思主站：认证详情页与 SPA 的 localStorage token 都在这一个域下 */
        private const val RENCAIYA_HOST = "https://ims.rencaiya.vip"
    }
}
