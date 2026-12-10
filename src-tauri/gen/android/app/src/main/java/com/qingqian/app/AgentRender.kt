package com.qingqian.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Rect
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.webkit.WebView
import android.webkit.WebViewClient
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * HTML → PNG：借系统 WebView 排版，画进 Bitmap 再存 PNG。
 *
 * 关键点：**离屏 WebView 必须先挂到一个窗口**，否则 `onPageFinished` 永远不回调
 * （2026-11-09 实测：不挂窗口时三次渲染全部 10s 超时，process 也不报错）。
 * 所以这里用应用已申请的悬浮窗权限，在屏幕外挂一个宽度等于目标宽度的透明窗口，
 * 加载完成后再按真实内容高度 layout + draw，最后移除窗口并 destroy。
 *
 * 只在 `:agent` 这次进程里存在，用完即销毁。
 */
object AgentRender {

    /** 页面加载完成后的稳定时间：字体/图片解码常常晚于 onPageFinished */
    private const val SETTLE_MS = 150L
    /** 冷启动时 WebView 初始化本身就要 1-3s，给足时间 */
    private const val TIMEOUT_MS = 20_000L
    /** 离屏窗口的高度上限，足够覆盖常规题目截图 */
    private const val MAX_WINDOW_HEIGHT = 8_000
    /** 末页底部留白：紧贴内容会被误伤 */
    private const val BOTTOM_PADDING = 24
    /** 切点吸附半径：在这一行范围内找整行同色的位置，避免拦腰截断文字 */
    private const val SNAP_RADIUS = 24

    /**
     * @param pageHeightDp 大于 0 时按这个高度分页截图（模拟真实屏幕一屏一张），
     *                     为 0 时输出整张长图
     */
    fun render(
        context: Context,
        html: String,
        outPath: String,
        widthDp: Int,
        pageHeightDp: Int,
        onDone: (Boolean, String?, String?) -> Unit,
    ) {
        Handler(Looper.getMainLooper()).post {
            if (html.isBlank() || outPath.isBlank()) {
                onDone(false, null, "渲染参数为空")
                return@post
            }
            val app = context.applicationContext
            val density = app.resources.displayMetrics.density
            val widthPx = (widthDp * density).toInt().coerceAtLeast(1)
            val windowHeight = MAX_WINDOW_HEIGHT

            val web = WebView(app)
            var done = false
            val finish: (Boolean, String?, String?) -> Unit = { ok, content, error ->
                if (!done) {
                    done = true
                    onDone(ok, content, error)
                }
            }

            web.setLayerType(View.LAYER_TYPE_SOFTWARE, null)
            web.settings.javaScriptEnabled = false
            web.settings.loadsImagesAutomatically = true

            // 屏幕外的透明窗口：WebView 只有被 attach 才会真正开始加载页面
            val wm = app.getSystemService(Context.WINDOW_SERVICE) as WindowManager
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
            } else {
                @Suppress("DEPRECATION")
                WindowManager.LayoutParams.TYPE_PHONE
            }
            val params = WindowManager.LayoutParams(
                widthPx,
                windowHeight,
                type,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                    WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                    WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
                PixelFormat.TRANSLUCENT,
            ).apply {
                gravity = Gravity.TOP or Gravity.START
                // 移到屏幕左侧之外，用户看不到
                x = -widthPx - 10
                y = 0
            }
            val attached = try {
                wm.addView(web, params)
                true
            } catch (t: Throwable) {
                // 没有悬浮窗权限时明确报错，不做「假装渲染成功」的降级
                finish(false, null, "无法挂载离屏渲染窗口（需要悬浮窗权限）: ${t.message}")
                web.destroy()
                false
            }
            if (!attached) {
                return@post
            }

            web.webViewClient = object : WebViewClient() {
                override fun onPageFinished(view: WebView, url: String?) {
                    view.postDelayed({
                        capture(view, wm, widthPx, density, outPath, pageHeightDp, finish)
                    }, SETTLE_MS)
                }
            }
            Handler(Looper.getMainLooper()).postDelayed({
                if (!done) {
                    runCatching { wm.removeView(web) }
                    web.destroy()
                    finish(false, null, "渲染超时")
                }
            }, TIMEOUT_MS)
            web.loadDataWithBaseURL(null, html, "text/html", "utf-8", null)
        }
    }

    private fun capture(
        view: WebView,
        wm: WindowManager,
        widthPx: Int,
        density: Float,
        outPath: String,
        pageHeightDp: Int,
        finish: (Boolean, String?, String?) -> Unit,
    ) {
        try {
            val heightPx = (view.contentHeight * density).toInt().coerceAtLeast(1)
            view.layout(0, 0, widthPx, heightPx)
            val full = Bitmap.createBitmap(widthPx, heightPx, Bitmap.Config.ARGB_8888)
            val canvas = Canvas(full)
            // 透明底在阅卷系统里可能显示成黑色，统一刷白
            canvas.drawColor(Color.WHITE)
            view.draw(canvas)

            // 分页截图：一张长图不符合真实屏幕尺寸，按桌面窗口高度切成一屏一张
            val pagePx = if (pageHeightDp > 0) (pageHeightDp * density).toInt().coerceAtLeast(1) else 0
            val total = if (pagePx > 0) minOf(heightPx, contentBottom(full) + 1 + BOTTOM_PADDING) else heightPx
            val files = ArrayList<String>()
            var top = 0
            while (top < total) {
                var end = minOf(top + (if (pagePx > 0) pagePx else total), total)
                if (pagePx > 0 && end < total) {
                    end = snapToBlankRow(full, end, top + pagePx / 3)
                }
                val page = Bitmap.createBitmap(widthPx, end - top, Bitmap.Config.ARGB_8888)
                Canvas(page).drawBitmap(
                    full,
                    Rect(0, top, widthPx, end),
                    Rect(0, 0, widthPx, end - top),
                    null
                )
                val path = if (pagePx == 0) outPath else pagePath(outPath, files.size + 1)
                File(path).outputStream().use { page.compress(Bitmap.CompressFormat.PNG, 100, it) }
                page.recycle()
                files.add(path)
                top = end
            }
            val bytes = files.sumOf { File(it).length() }
            val content = JSONObject()
                .put("ok", true)
                .put("files", JSONArray(files))
                .put("pages", files.size)
                .put("width", widthPx)
                .put("height", if (pagePx > 0) pagePx else total)
                .put("bytes", bytes)
                .toString()
            full.recycle()
            runCatching { wm.removeView(view) }
            view.destroy()
            finish(true, content, null)
        } catch (t: Throwable) {
            runCatching { wm.removeView(view) }
            view.destroy()
            finish(false, null, "渲染失败: ${t.message}")
        }
    }

    /** 第 n 页的文件名：`img-123.png` → `img-123-p1.png` */
    private fun pagePath(base: String, index: Int): String =
        base.removeSuffix(".png") + "-p" + index + ".png"

    /** 整行同色即视为空白行：代码行之间必然有空行，切在这里不会拦腰截断文字 */
    private fun rowUniform(bitmap: Bitmap, y: Int): Boolean {
        val row = IntArray(bitmap.width)
        bitmap.getPixels(row, 0, bitmap.width, 0, y, bitmap.width, 1)
        return row.all { it == row[0] }
    }

    private fun contentBottom(bitmap: Bitmap): Int {
        for (y in bitmap.height - 1 downTo 0) {
            if (!rowUniform(bitmap, y)) return y
        }
        return 0
    }

    private fun snapToBlankRow(bitmap: Bitmap, target: Int, floor: Int): Int {
        for (d in 0..SNAP_RADIUS) {
            for (y in intArrayOf(target - d, target + d)) {
                if (y <= floor || y >= bitmap.height) continue
                if (rowUniform(bitmap, y)) return y
            }
        }
        return target
    }
}
