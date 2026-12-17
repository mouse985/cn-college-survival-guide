package com.qingqian.app

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.pm.ApplicationInfo
import android.graphics.Path
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONObject

/**
 * 防广告守卫：无障碍服务，跑在独立的 `:guard` 进程。
 *
 * ## 为什么不是 `:core`
 *
 * `StopController.hardStop`（停止刷课）会 `Process.killProcess(myPid())` 结束整个
 * `:core`；防广告必须比刷课活得久，所以放进独立进程。反过来，刷课队列的崩溃/
 * OOM 也不会连坐这里。
 *
 * ## 生命周期
 *
 * 无障碍服务由系统绑定：用户开启后，重启手机、进程被杀，系统都会在解锁后自动
 * 重绑，不依赖 `BOOT_COMPLETED` 或精确闹钟。本服务不挂常驻定时器，只在
 * 「窗口变化 + 命中广告上下文」时做有限次扫描（预算来自 rules.json）。
 *
 * ## 行为边界
 *
 * - 只处理 `TYPE_WINDOW_STATE_CHANGED` / `TYPE_WINDOWS_CHANGED`；
 * - 息屏、黑名单、青签自身、用户关掉的 App 直接返回；
 * - 每次窗口变化只允许一个扫描会话，最多 8 次 / 3 秒；
 * - 节点树为空（Flutter/游戏）只记 `empty_tree`，**不猜坐标**；
 * - 统计与日志只记包名/类名/规则 id/节点数/耗时，不记屏幕文字。
 */
class AdGuardService : AccessibilityService() {

    private val scanHandler = Handler(Looper.getMainLooper())

    /**
     * 点击后 600ms 的复核必须与扫描分开：`finishScan` 会清空扫描队列，
     * 如果共用一个 Handler，刚排上的复核会被自己一并取消。
     */
    private val verifyHandler = Handler(Looper.getMainLooper())

    private var rules: AdGuardRules = AdGuardRules.empty()

    private var scanToken = 0
    private var scanAttempt = 0
    private var scanDeadline = 0L
    private var scanIndex = 0
    private var emptyTreeNoted = false

    private var currentPackage = ""
    private var currentActivity = ""
    private var adContext = false

    private var lastActionPackage = ""
    private var lastPackageActionAt = 0L
    private var lastActionKey = ""
    private var lastActionKeyAt = 0L

    /** 只有 debuggable 包才写事件日志；正式包不产生任何屏幕相关文件 */
    private val verbose: Boolean
        get() = (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

    override fun onServiceConnected() {
        super.onServiceConnected()
        rules = try {
            val raw = assets.open("ad_guard/rules.json").bufferedReader().use { it.readText() }
            AdGuardRules.parse(raw)
        } catch (e: Exception) {
            // 规则是随包分发的静态资产，解析失败说明打包出错。记下现场，
            // 但不要让系统因为服务启动即崩溃而反复重绑刷日志。
            Log.e(TAG, "内置规则加载失败，本次不处理任何窗口", e)
            AdGuardRules.empty()
        }
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event == null) return
        val type = event.eventType
        if (type != AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED &&
            type != AccessibilityEvent.TYPE_WINDOWS_CHANGED
        ) return

        val settings = AdGuardStore.settings(this)
        if (!settings.enabled) return

        val pkg = event.packageName?.toString()?.takeIf { it.isNotEmpty() }
            ?: activePackage()
            ?: return
        if (pkg == packageName) return
        if (rules.isBlacklisted(pkg, settings.blacklistExtra)) return
        if (settings.apps[pkg] == false) return
        if (!screenOn()) return

        if (pkg != currentPackage) {
            stopScan()
            currentPackage = pkg
            currentActivity = ""
            adContext = false
        }

        if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            val activity = event.className?.toString().orEmpty()
            if (activity.isNotEmpty()) {
                currentActivity = activity
                adContext = rules.isAdActivity(activity)
            }
        }

        // 只有命中 SDK 类名，或整包在观察名单里，才值得读节点树
        if (!adContext && !rules.isWatchPackage(pkg)) return
        if (!adContext) adContext = true
        startScan()
    }

    override fun onInterrupt() {
        stopScan()
        verifyHandler.removeCallbacksAndMessages(null)
    }

    override fun onDestroy() {
        stopScan()
        verifyHandler.removeCallbacksAndMessages(null)
        super.onDestroy()
    }

    // ---------- 扫描会话 ----------

    private fun startScan() {
        stopScan()
        scanIndex++
        emptyTreeNoted = false
        scanAttempt = 0
        scanDeadline = System.currentTimeMillis() + rules.budget.scanWindowMs
        logEvent { put("evt", "window") }
        attemptScan(scanToken)
    }

    private fun attemptScan(token: Int) {
        if (token != scanToken) return
        if (scanAttempt >= rules.budget.maxScanPerWindow ||
            System.currentTimeMillis() > scanDeadline
        ) {
            finishScan()
            return
        }
        scanAttempt++

        val root = try {
            rootInActiveWindow
        } catch (e: Exception) {
            null
        }
        // 根节点可能已经换成别的窗口：拿错窗口的树去点比不点更糟
        if (root == null || root.packageName?.toString() != currentPackage) {
            scheduleNext(token)
            return
        }

        val tree = AdGuardRules.build(root, rules.budget.maxNodes, rules.budget.maxDepth)
        val rootNode = tree.firstOrNull()
        if (rootNode != null && countNodes(tree) <= 1 &&
            rootNode.text == null && rootNode.idSuffix == null
        ) {
            // Flutter / 游戏引擎：整棵树只有一个空根。
            // 如实记一次 empty_tree，然后停；不启用「屏幕中心盲点」之类的兜底。
            if (!emptyTreeNoted) {
                emptyTreeNoted = true
                bump(empty = true)
                logEvent { put("evt", "empty") }
            }
            finishScan()
            return
        }

        val match = rules.match(tree, adContext, screenArea())
        if (match == null) {
            scheduleNext(token)
            return
        }
        if (shouldSkip(match)) {
            scheduleNext(token)
            return
        }
        execute(match)
    }

    private fun scheduleNext(token: Int) {
        if (token != scanToken) return
        scanHandler.postDelayed({ attemptScan(token) }, rules.budget.scanIntervalMs)
    }

    private fun finishScan() {
        stopScan()
    }

    private fun stopScan() {
        scanToken++
        scanHandler.removeCallbacksAndMessages(null)
    }

    // ---------- 执行 ----------

    private fun execute(match: RuleMatch) {
        val started = System.currentTimeMillis()
        val node = match.node.source as? AccessibilityNodeInfo
        val ok = when {
            match.kind == MatchKind.SHAKE -> performGlobalAction(GLOBAL_ACTION_BACK)
            node != null -> clickNode(node, match.node.bounds)
            else -> false
        }
        val elapsed = System.currentTimeMillis() - started

        bump(clicked = ok, failed = !ok)
        logEvent {
            put("evt", "action")
            put("rule", match.ruleId)
            put("src", match.kind.name)
            put("action", if (match.kind == MatchKind.SHAKE) "back" else "click")
            put("dispatchMs", elapsed)
            put("result", if (ok) "ok" else "failed")
        }

        // 点击成功不等于窗口真的关了：600ms 后同一个目标还在，就再点一次。
        // 不连续追点，只补一次。
        if (ok && match.kind != MatchKind.SHAKE) confirmGone(match)
        finishScan()
    }

    /**
     * 点击节点：自身可点就点，否则向上最多找 3 层可点祖先；
     * 仍然不可点才用 [dispatchGesture] 点节点中心。**不允许点固定坐标**。
     */
    private fun clickNode(node: AccessibilityNodeInfo, bounds: NodeBounds): Boolean {
        var current: AccessibilityNodeInfo? = node
        var depth = 0
        while (current != null && depth <= 3) {
            if (current.isClickable && current.isEnabled &&
                current.performAction(AccessibilityNodeInfo.ACTION_CLICK)
            ) {
                return true
            }
            current = current.parent
            depth++
        }
        return if (bounds.valid) gestureTap(bounds.centerX, bounds.centerY) else false
    }

    private fun gestureTap(x: Int, y: Int): Boolean {
        val path = Path().apply { moveTo(x.toFloat(), y.toFloat()) }
        val stroke = GestureDescription.StrokeDescription(path, 0L, 40L)
        return dispatchGesture(
            GestureDescription.Builder().addStroke(stroke).build(),
            null,
            null,
        )
    }

    private fun confirmGone(before: RuleMatch) {
        verifyHandler.postDelayed({
            if (currentPackage.isEmpty()) return@postDelayed
            val root = try {
                rootInActiveWindow
            } catch (e: Exception) {
                null
            } ?: return@postDelayed
            if (root.packageName?.toString() != currentPackage) return@postDelayed

            val tree = AdGuardRules.build(root, rules.budget.maxNodes, rules.budget.maxDepth)
            val again = rules.match(tree, adContext, screenArea()) ?: return@postDelayed
            if (!sameTarget(before, again)) return@postDelayed

            val node = again.node.source as? AccessibilityNodeInfo ?: return@postDelayed
            val started = System.currentTimeMillis()
            val ok = clickNode(node, again.node.bounds)
            val elapsed = System.currentTimeMillis() - started
            bump(clicked = ok, failed = !ok)
            logEvent {
                put("evt", "action")
                put("rule", again.ruleId)
                put("src", "RETRY")
                put("action", "click")
                put("dispatchMs", elapsed)
                put("result", if (ok) "ok" else "failed")
            }
        }, 600L)
    }

    private fun sameTarget(before: RuleMatch, after: RuleMatch): Boolean {
        if (before.kind != after.kind) return false
        val a = before.node
        val b = after.node
        return a.idSuffix == b.idSuffix && a.text == b.text && a.bounds == b.bounds
    }

    // ---------- 去重与限速 ----------

    private fun shouldSkip(match: RuleMatch): Boolean {
        val now = System.currentTimeMillis()
        val key = "${match.kind}:${match.ruleId}:${match.node.bounds}"
        if (key == lastActionKey && now - lastActionKeyAt < 1500) return true
        if (currentPackage == lastActionPackage && now - lastPackageActionAt < 500) return true
        lastActionKey = key
        lastActionKeyAt = now
        lastActionPackage = currentPackage
        lastPackageActionAt = now
        return false
    }

    // ---------- 统计与日志 ----------

    private fun bump(clicked: Boolean = false, failed: Boolean = false, empty: Boolean = false) {
        // 每次动作前重新读文件：主进程「清空统计」后，服务不能拿旧内存覆盖回去
        val stats = AdGuardStore.loadStats(this)
        if (clicked) {
            stats.clicked++
            packageStats(stats).clicked++
        }
        if (failed) {
            stats.failed++
            packageStats(stats).failed++
        }
        if (empty) stats.emptyTree++
        stats.lastAt = System.currentTimeMillis()
        AdGuardStore.saveStats(this, stats)
    }

    private fun packageStats(stats: AdGuardStore.Stats): AdGuardStore.PackageStats =
        stats.byPackage.getOrPut(currentPackage) { AdGuardStore.PackageStats() }

    private fun logEvent(build: JSONObject.() -> Unit) {
        if (!verbose) return
        val obj = JSONObject()
            .put("ts", System.currentTimeMillis())
            .put("pkg", currentPackage)
            .put("act", currentActivity)
            .put("scan", scanIndex)
        obj.build()
        AdGuardStore.appendEvent(this, obj)
    }

    // ---------- 环境查询 ----------

    private fun screenOn(): Boolean =
        getSystemService(PowerManager::class.java)?.isInteractive == true

    private fun activePackage(): String? = try {
        rootInActiveWindow?.packageName?.toString()?.takeIf { it.isNotEmpty() }
    } catch (e: Exception) {
        null
    }

    private fun screenArea(): Int {
        val dm = resources.displayMetrics
        return dm.widthPixels * dm.heightPixels
    }

    private fun countNodes(nodes: List<UiNode>): Int {
        var count = 0
        val stack = ArrayDeque<UiNode>()
        nodes.forEach { stack.addLast(it) }
        while (stack.isNotEmpty()) {
            val node = stack.removeLast()
            count++
            node.children.forEach { stack.addLast(it) }
        }
        return count
    }

    private companion object {
        const val TAG = "QingqianAdGuard"
    }
}
