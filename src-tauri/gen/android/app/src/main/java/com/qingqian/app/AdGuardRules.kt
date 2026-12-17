package com.qingqian.app

import android.graphics.Rect
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONArray
import org.json.JSONObject

/** 节点在屏幕上的矩形（纯数据，便于单测构造，不依赖 Android）。 */
data class NodeBounds(val left: Int, val top: Int, val right: Int, val bottom: Int) {
    val width: Int get() = (right - left).coerceAtLeast(0)
    val height: Int get() = (bottom - top).coerceAtLeast(0)
    val area: Int get() = width * height
    val centerX: Int get() = left + width / 2
    val centerY: Int get() = top + height / 2
    val valid: Boolean get() = width > 0 && height > 0
}

/**
 * 无障碍节点树的浅拷贝。
 *
 * [source] 是原始 `AccessibilityNodeInfo` 的引用，只有 `:guard` 进程执行点击时
 * 才会用到；匹配逻辑本身不碰任何 Android API，P1 的纯 JVM 单测可以直接构造
 * 这棵树来验证命中与假阳性。
 */
data class UiNode(
    val idSuffix: String?,
    val text: String?,
    val clickable: Boolean,
    val bounds: NodeBounds,
    val children: List<UiNode>,
    val source: Any? = null,
)

enum class MatchKind {
    /** 已知广告 SDK 的跳过按钮控件 id */
    SKIP_BY_ID,

    /** 文案命中「跳过 3s」之类 */
    SKIP_BY_TEXT,

    /** 摇一摇广告但整棵树没有跳过按钮，执行层按返回键 */
    SHAKE,
}

data class RuleMatch(val kind: MatchKind, val ruleId: String, val node: UiNode)

/**
 * 防广告规则：解析 `assets/ad_guard/rules.json` 并做纯函数匹配。
 *
 * 优先级是精度顺序，不是降级链：
 * 控件 id → 文案（要求近全屏与广告上下文）→ 摇一摇提示。
 * 没有任何一条命中就返回 null，由服务记录未命中并停止扫描；**不猜坐标**。
 */
class AdGuardRules private constructor(
    val version: String,
    val budget: Budget,
    val blacklist: Set<String>,
    val watch: Set<String>,
    val activityTriggers: List<String>,
    val viewIdSkip: Set<String>,
    val skipTexts: List<Regex>,
    val shakeTexts: List<String>,
    val genericSkipNeedsAdContext: Boolean,
) {
    data class Budget(
        val scanIntervalMs: Long,
        val maxScanPerWindow: Int,
        val scanWindowMs: Long,
        val maxNodes: Int,
        val maxDepth: Int,
    )

    fun isBlacklisted(pkg: String, extra: List<String>): Boolean =
        pkg in blacklist || pkg in extra

    /** Activity 类名前缀命中广告 SDK，建立本次窗口的广告上下文 */
    fun isAdActivity(activity: String?): Boolean =
        activity != null && activityTriggers.any { activity.startsWith(it) }

    /** 观察名单：整包视为广告上下文（用于没有 SDK 类名特征的 App） */
    fun isWatchPackage(pkg: String): Boolean = pkg in watch

    fun match(roots: List<UiNode>, adContext: Boolean, screenArea: Int): RuleMatch? {
        // 1. 控件 id：最便宜也最准，不需要看文案
        val byId = first(roots) {
            it.idSuffix != null && it.bounds.valid && it.idSuffix in viewIdSkip
        }
        if (byId != null) return RuleMatch(MatchKind.SKIP_BY_ID, byId.idSuffix!!, byId)

        // 2. 文案：只对近全屏窗口生效，避免点到横幅广告的「×」或视频里的「跳过片头」
        val rootArea = roots.firstOrNull()?.bounds?.area ?: 0
        val nearFullScreen = screenArea <= 0 || rootArea * 100 >= screenArea * 85
        val textAllowed = nearFullScreen && (adContext || !genericSkipNeedsAdContext)
        if (textAllowed) {
            val byText = first(roots) { node ->
                val text = node.text
                text != null && node.bounds.valid && skipTexts.any { it.containsMatchIn(text) }
            }
            if (byText != null) return RuleMatch(MatchKind.SKIP_BY_TEXT, "skip-text", byText)
        }

        // 3. 摇一摇提示：有跳过就先点跳过，没有才交给执行层返回
        val shake = first(roots) { node ->
            val text = node.text
            text != null && shakeTexts.any { text.contains(it) }
        } ?: return null

        val skip = first(roots) { node ->
            val text = node.text
            nearFullScreen && text != null && node.bounds.valid &&
                skipTexts.any { it.containsMatchIn(text) }
        }
        return if (skip != null) {
            RuleMatch(MatchKind.SKIP_BY_TEXT, "shake-skip", skip)
        } else {
            RuleMatch(MatchKind.SHAKE, "shake", shake)
        }
    }

    private fun first(nodes: List<UiNode>, predicate: (UiNode) -> Boolean): UiNode? {
        for (node in nodes) {
            if (predicate(node)) return node
            first(node.children, predicate)?.let { return it }
        }
        return null
    }

    companion object {
        /** 规则资产解析失败时的空规则：不匹配任何窗口，服务不崩溃 */
        fun empty(): AdGuardRules = AdGuardRules(
            version = "none",
            budget = Budget(150, 8, 3000, 600, 12),
            blacklist = emptySet(),
            watch = emptySet(),
            activityTriggers = emptyList(),
            viewIdSkip = emptySet(),
            skipTexts = emptyList(),
            shakeTexts = emptyList(),
            genericSkipNeedsAdContext = true,
        )

        /**
         * 把系统节点树浅拷贝成 [UiNode]，同时施加节点数与深度上限。
         * 超限直接截断：宁可少看，不能为了看全把主线程拖住。
         */
        fun build(root: AccessibilityNodeInfo, maxNodes: Int, maxDepth: Int): List<UiNode> {
            var budget = maxNodes
            val rect = Rect()

            fun walk(node: AccessibilityNodeInfo, depth: Int): UiNode? {
                if (budget <= 0) return null
                budget--
                node.getBoundsInScreen(rect)
                val children = if (depth >= maxDepth) {
                    emptyList()
                } else {
                    val list = ArrayList<UiNode>()
                    for (i in 0 until node.childCount) {
                        if (budget <= 0) break
                        val child = node.getChild(i) ?: continue
                        walk(child, depth + 1)?.let { list.add(it) }
                    }
                    list
                }
                return UiNode(
                    idSuffix = node.viewIdResourceName?.substringAfterLast('/'),
                    text = node.text?.toString()?.trim()?.takeIf { it.isNotEmpty() },
                    clickable = node.isClickable,
                    bounds = NodeBounds(rect.left, rect.top, rect.right, rect.bottom),
                    children = children,
                    source = node,
                )
            }

            return listOfNotNull(walk(root, 0))
        }

        fun parse(raw: String): AdGuardRules {
            val root = JSONObject(raw)
            val budget = root.optJSONObject("budget") ?: JSONObject()
            val packages = root.optJSONObject("packages") ?: JSONObject()
            return AdGuardRules(
                version = root.optString("version", "unknown"),
                budget = Budget(
                    scanIntervalMs = budget.optLong("scanIntervalMs", 150),
                    maxScanPerWindow = budget.optInt("maxScanPerWindow", 8),
                    scanWindowMs = budget.optLong("scanWindowMs", 3000),
                    maxNodes = budget.optInt("maxNodes", 600),
                    maxDepth = budget.optInt("maxDepth", 12),
                ),
                blacklist = packages.optJSONArray("blacklist").toStringSet(),
                watch = packages.optJSONArray("watch").toStringSet(),
                activityTriggers = root.optJSONArray("activityTriggers").toStringList(),
                viewIdSkip = root.optJSONArray("viewIdSkip").toStringSet(),
                skipTexts = root.optJSONArray("skipTexts").toStringList().map { Regex(it) },
                shakeTexts = root.optJSONArray("shakeTexts").toStringList(),
                genericSkipNeedsAdContext = root.optBoolean("genericSkipNeedsAdContext", true),
            )
        }

        private fun JSONArray?.toStringList(): List<String> {
            if (this == null) return emptyList()
            val out = ArrayList<String>(length())
            for (i in 0 until length()) {
                optString(i).takeIf { it.isNotEmpty() }?.let { out.add(it) }
            }
            return out
        }

        private fun JSONArray?.toStringSet(): Set<String> = toStringList().toSet()
    }
}
