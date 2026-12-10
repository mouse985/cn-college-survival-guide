package com.qingqian.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.location.LocationManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import android.webkit.WebView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.qingqian.mocklocation.MockLocationService

class MainActivity : TauriActivity() {

  private val main = Handler(Looper.getMainLooper())
  private var injectInsetsTask: Runnable? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    // 强制浅色系统栏图标 + 透明背景：App 只有深色主题，
    // 跟随系统会在三键导航机型上画出白色导航栏，和页面底色割裂。
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)
    // 允许窗口铺到挖孔区域，避免横屏时系统在顶部留黑边
    window.attributes = window.attributes.apply {
      layoutInDisplayCutoutMode =
        WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
    }
    // 远程调试只对 debug 包与「测试版」开启（测试版由 QINGQIAN_DATA_BUILD=1 构建，
    // 版本名带 -data 后缀，不开这个开关就没法在测试手机上查问题）。
    // 正式版一旦打开这个开关，任何能连上 adb 的设备都可以用 chrome://inspect
    // 读取页面内容、并调用 `__TAURI_INTERNALS__.invoke` 执行任意命令——
    // 等于把整个后端接口暴露给外部，与「软件安全」直接冲突。
    if (BuildConfig.DEBUG || BuildConfig.WEBVIEW_DEBUG) {
      WebView.setWebContentsDebuggingEnabled(true)
    }
    // 这里不再登记 RuntimeState：刷课 runtime 已经搬去 `:core` 进程（见 CoreBridge），
    // 主进程里的 Tauri runtime 只在 Activity 存活期间存在，与刷课是否在跑无关。

    // 点击签到通知会带 sign_key 进来，交给前端去跳转
    handleSignIntent(intent)
    requestNotifyPermission()
    startMonitorService()
    applySafeAreaInsets()
    applyImmersiveByOrientation()

    // 进程被杀时服务的 onDestroy 不会执行，上一次注入的 test provider 可能仍覆盖着
    // gps/network。新进程启动时先撤销残留，避免整个系统的定位都停留在旧坐标。
    if (!MockLocationService.isRunning) {
      // revokeProviders 除了撤销 provider，还会立刻拉一次真实定位刷新系统缓存
      MockLocationService.revokeProviders(getSystemService(LocationManager::class.java))
    }
  }

  /**
   * 横屏时进入沉浸式全屏：隐藏状态栏与系统导航栏，页面从屏幕顶端开始。
   *
   * 竖屏恢复系统栏。manifest 已声明 orientation|screenSize，转屏不会重建
   * Activity，所以必须在 onConfigurationChanged 里补一次，否则转横屏后
   * 状态栏仍然占着一条，页面永远差一个顶栏的高度。
   */
  private fun applyImmersiveByOrientation() {
    val landscape =
      resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    if (landscape) {
      controller.systemBarsBehavior =
        WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
      controller.hide(WindowInsetsCompat.Type.systemBars())
    } else {
      controller.show(WindowInsetsCompat.Type.systemBars())
    }
  }

  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    applyImmersiveByOrientation()
    // 系统栏显隐会改变 WindowInsets，重新量一次并刷新 --safe-top/--safe-bottom
    findViewById<ViewGroup>(android.R.id.content)?.requestApplyInsets()
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    // 弹窗、输入法、通知栏下拉都会让系统栏重新出现，回到前台时再收一次
    if (hasFocus) applyImmersiveByOrientation()
  }

  override fun onDestroy() {
    // 只有用户主动退出（finish，例如返回键结束界面）才停注入服务。
    // 华为/联想等 ROM 在内存紧张时会销毁后台 Activity，此时 isFinishing 为 false，
    // 服务必须留着继续注入，否则用户在别的 App 里签到会被打断。
    if (isFinishing) {
      // 走服务自己的 stop：统一入口。它先停注入线程，再在 onDestroy 里逐 provider
      // 撤销 test provider，最后把真实定位拉回来覆盖系统缓存。
      MockLocationService.stop(this) {}
    }
    super.onDestroy()
  }

  /** 前台服务保活：Rust 的签到轮询依赖进程存活 */
  private fun startMonitorService() {
    val intent = Intent(this, SignMonitorService::class.java)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      startForegroundService(intent)
    } else {
      startService(intent)
    }
  }

  /**
   * 把真实系统栏高度注入 WebView 的 CSS 变量。
   *
   * 为什么不直接用 `env(safe-area-inset-*)`：安卓 WebView 只有在较新内核下才返回非 0，
   * 底部三键导航的机型会拿到 0，`.tabbar` 就直接压在导航键下面。
   * 这里读 WindowInsets 的真实值，按 dp 写进 `--safe-top` / `--safe-bottom`。
   */
  private fun applySafeAreaInsets() {
    val root = findViewById<ViewGroup>(android.R.id.content) ?: return
    root.setOnApplyWindowInsetsListener { view, insets ->
      val bars = insets.getInsets(
        WindowInsets.Type.systemBars() or
          WindowInsets.Type.displayCutout() or
          // 手势导航下 navigationBars 可能是 0，只取 systemBars 会把底栏压在手势条下面
          WindowInsets.Type.mandatorySystemGestures()
      )
      val ime = insets.getInsets(WindowInsets.Type.ime()).bottom
      // Android 15 起 targetSdk>=35 强制 edge-to-edge，manifest 的 adjustResize
      // 不再自动缩小窗口。键盘弹出时给内容区底部让出 IME 高度：WebView 随之变矮，
      // Chromium 会把焦点输入框滚进可视区，输入法才真正打得进去。
      view.setPadding(0, 0, 0, ime)
      val density = resources.displayMetrics.density
      // 横屏沉浸式下系统栏已隐藏：顶部 inset 只剩状态栏残影/长边挖孔，
      // 继续塞给 CSS 会在页面顶部留一条空白
      val landscape =
        resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
      val safeTop = if (landscape) 0f else bars.top / density
      // 键盘已经盖住系统底栏，此时 CSS 的 safe-bottom 归零，避免双倍留白
      pushSafeArea(safeTop, if (ime > 0) 0f else bars.bottom / density)
      configureInputCompat()
      insets
    }
    root.requestApplyInsets()
    configureInputCompat()
  }

  /**
   * WebView 输入兼容。
   *
   * 部分 ROM 的「安全键盘 / 加密键盘」会与系统自动填充抢焦点，表现为键盘弹出来
   * 但按键没有任何效果。这里关掉 WebView 的 autofill 托管，并显式保证 WebView
   * 可获取焦点，让按键走正常的 IME 通道。
   */
  private fun configureInputCompat() {
    val wv = findWebView(findViewById(android.R.id.content)) ?: return
    wv.isFocusable = true
    wv.isFocusableInTouchMode = true
    wv.importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
  }

  private fun pushSafeArea(topDp: Float, bottomDp: Float) {
    val webView = findWebView(findViewById(android.R.id.content)) ?: return
    // 首次 insets 回调可能早于 Tauri 的 WebView 创建，这里补一次输入兼容设置
    configureInputCompat()
    val js = "document.documentElement.style.setProperty('--safe-top','${topDp}px');" +
      "document.documentElement.style.setProperty('--safe-bottom','${bottomDp}px');"
    // 首次 insets 回调通常早于页面 ready，此时 evaluateJavascript 会被丢弃；
    // 每秒补一次、共 10 次，覆盖冷启动的加载空窗（重复设置同一个值无副作用）。
    injectInsetsTask?.let { main.removeCallbacks(it) }
    var attempts = 0
    val task = object : Runnable {
      override fun run() {
        webView.evaluateJavascript(js, null)
        if (++attempts < 10) main.postDelayed(this, 1000)
      }
    }
    injectInsetsTask = task
    main.post(task)
  }

  private fun findWebView(view: View?): WebView? {
    if (view is WebView) return view
    if (view is ViewGroup) {
      for (index in 0 until view.childCount) {
        findWebView(view.getChildAt(index))?.let { return it }
      }
    }
    return null
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    handleSignIntent(intent)
  }

  private fun handleSignIntent(intent: Intent?) {
    val key = intent?.getStringExtra("sign_key") ?: return
    SignNotifyPlugin.pendingKey = key
    intent.removeExtra("sign_key")
  }

  /** Android 13+ 才需要运行时申请通知权限 */
  private fun requestNotifyPermission() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
    if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
      PackageManager.PERMISSION_GRANTED
    ) {
      requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1001)
    }
  }
}
