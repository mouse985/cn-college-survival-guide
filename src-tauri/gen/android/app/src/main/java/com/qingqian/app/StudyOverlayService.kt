package com.qingqian.app

import android.animation.ObjectAnimator
import android.animation.PropertyValuesHolder
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.RectF
import android.graphics.Shader
import android.graphics.drawable.ClipDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.LayerDrawable
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.TextUtils
import android.text.style.ForegroundColorSpan
import android.text.style.RelativeSizeSpan
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ScrollView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import android.widget.Toast
import java.io.File
import java.io.FileNotFoundException
import org.json.JSONException
import org.json.JSONObject

/**
 * 刷课保活服务：前台服务 + 由 Service 持有的系统级悬浮窗。
 *
 * ## 跑在 `:core` 进程里（Manifest 的 `android:process`）
 *
 * 这是路线 B 的核心：Tauri 的 Rust runtime 是 activity 驱动的
 * （`WryActivity.onDestroy()` → `Rust.onDestroy`），主进程被
 * `removeTask(killProcess=true)` 划掉就等于整个 runtime 消失。所以刷课队列
 * 搬到这个独立进程：本服务 `onCreate` 时经 [CoreBridge] 用 JNI 起一份属于
 * `:core` 的 Rust runtime（自带 tokio，不依赖 WebView），主进程死后它继续跑。
 * 唤醒链也归本服务所有——`onCreate` 排第一发闹钟、`onDestroy` 取消，
 * 与「刷课是否在跑」同寿。
 *
 * 为什么由 Service 持有悬浮窗：悬浮窗挂在 Service 的 `WindowManager` 上，
 * Activity 销毁/重建都不牵连它，息屏再亮屏也依旧存在。
 *
 * ## 这是唯一的悬浮窗
 *
 * 软件内那个 DOM 悬浮窗（`WatchFloat.tsx`）只在桌面端保留；Android 端它不渲染，
 * 进度一律由这里的系统悬浮窗承担。否则退到桌面后会出现「一个跟着 WebView 走、
 * 一个跟 Service 走」的两个窗口，数据还可能对不上。
 *
 * ## 三种形态
 *
 * - CARD：完整卡片（本段已看 / 本段总长 + 视频进度条 + 剩余 + 停止）
 * - MINI：胶囊「◔ 12:34」，18dp 细环 + 本段时长，点开回到 CARD
 * - EDGE：贴边的一条细条，宽 10dp，进度用自下而上的高度表示
 *
 * 卡片只表达「当前这条视频看到哪了」，不画任务点完成率，也不显示任务点名称。
 *
 * 把卡片/胶囊拖到屏幕左右边缘（[EDGE_DP] 以内）就吸附成 EDGE，点一下还原成 CARD。
 *
 * ## 与 Rust 的两条通道都走文件（原因见 `study_overlay.rs` 顶部注释）
 *
 * Rust 每秒原子写 [STATE_FILE]，本服务也每秒读一次并插值成「秒」级动画；
 * 「停止」按钮只往 [STOP_FILE] 落一个标志，由 Rust 消费。
 *
 * 而「窗口在 ⇔ 任务在」是硬链接，不允许用任何兜底去打破它：
 *
 * - **窗口消失只发生在任务真正收尾时**：Rust 明确写 `state=finished` 才撤窗；
 *   掉帧（长模型调用、大文件解析）一律不管——拿帧的新鲜度猜活死只会让
 *   「还在做题」被误判成「崩了」；
 * - **反过来也成立**：窗口连续挂不上（权限被收、ROM 禁止 overlay）时，
 *   任务随窗口一起停（见 [stopBecauseOverlayGone]），绝不留下
 *   「窗口没了、任务还在」的无声后台；
 * - 唯一的「窗口不可见但任务在跑」是用户主动收进托盘/收起窗口，这是主观行为，
 *   不是系统替用户做的兜底。
 */
class StudyOverlayService : Service() {

    companion object {
        private const val TAG = "StudyOverlay"
        private const val CHANNEL_ID = "study_overlay"
        private const val NOTIFICATION_ID = 2

        /** Rust 每 1 秒原子写一次：`{"seq":N,"state":"running"|"finished",…}` */
        const val STATE_FILE = "study_overlay_state.json"

        /** `:core` 发布的智能体动作流（与状态文件分开写，避免被每秒覆盖） */
        private const val ACTIVITY_FILE = "agent_activity.json"

        /** 用户点了「停止」就在这里落一个文件，Rust 读到即删 */
        const val STOP_FILE = "study_overlay_stop"

        /**
         * 用户点了「提交」：有跳过题时队列停在收口处，看到这个文件才真正交卷。
         *
         * 与停止同样是文件通道：按钮在 `:core` 的 Service 里，队列在 `:core` 的 Rust 里，
         * 同进程但跨了语言边界，文件是最稳的方式。
         */
        const val SUBMIT_FILE = "study_overlay_submit"

        private const val TICK_MS = 1000L

        /** 点「停止」后留给 Rust 收尾的时间，到点无论它是否响应都彻底结束进程 */
        private const val STOP_GRACE_MS = 1000L

        /**
         * 启动后多久还没见到第一帧状态就撤窗。
         *
         * 只用于「任务到底有没有起来」：`:core` 起不来时窗口不该凭空挂着，
         * 否则「窗口在」就不再等于「任务在」。一旦读到过首帧，就不再拿
         * 帧的新鲜度判活死——那是猜测，会破坏强链接。
         */
        private const val FIRST_FRAME_MS = 20_000L

        /**
         * tick 间隔超过它就认为「我自己刚被冻结过」。
         *
         * 这是区分「Rust 死了」和「整进程被冻」的唯一可靠信号：
         *
         * - Rust 死了 → 我这边 tick 照常每秒跑，只有 seq 不动；
         * - 整进程被冻（HyperOS 的 Greeze、Doze freezer）→ 我连 tick 都跑不了，
         *   醒来时这一轮的间隔会是一个很大的值，而 seq 正好也停在同一段时间前。
         *
         * 不区分这两者，用户划掉后台 12 秒后窗口就会被我们自己撤掉，
         * 表现就是「划掉后台就死」——而进程其实只是被冻住了。
         */
        private const val FROZEN_GAP_MS = 3_000L

        /** 悬浮窗挂载失败后的重试间隔：窗口只是展示层，不能因为它挂不上就中断队列 */
        private const val ATTACH_RETRY_MS = 5_000L

        /** 前台通知文案刷新间隔（窗口被隐藏时用它显示进度） */
        private const val NOTIFY_INTERVAL_MS = 5_000L

        /**
         * 动作流读取间隔：比状态帧快得多。
         *
         * 模型分片是按毫秒到达的，若等每秒那次 poll 才读一次，
         * 打字机永远只能把「一秒的量」在下一秒里补完——看起来就是一秒蹦一段。
         */
        private const val ACTIVITY_MS = 250L

        /** 拖到距屏幕边缘多少 dp 以内就吸附成细条 */
        private const val EDGE_DP = 48

        // 配色照抄软件内悬浮窗（styles.css 的 --jade / --text / --cinnabar / --line-strong …），
        // 保证「应用内看到的」和「退到桌面看到的」是同一套视觉语言
        // 白纸 + 玉绿：悬浮窗是「一张压在题面上的纸」，不是一块系统弹窗。
        // 朱砂只留给「停止」这种不可逆动作，其余一律玉绿。
        private val COLOR_CARD = 0xFFFBFCF8.toInt()
        private val COLOR_LINE_STRONG = 0x3D2E7D5F.toInt()
        private val COLOR_JADE = 0xFF2E7D5F.toInt()
        private val COLOR_JADE_BRIGHT = 0xFF57A987.toInt()
        private val COLOR_JADE_DEEP = 0xFF1F5C45.toInt()
        private val COLOR_JADE_WASH = 0xFFE3EFE7.toInt()
        private val COLOR_TRACK = 0x1F2E7D5F.toInt()
        private val COLOR_TEXT = 0xFF1B2A22.toInt()
        private val COLOR_DIM = 0xFF50645A.toInt()
        private val COLOR_FAINT = 0xFF8B9B91.toInt()
        private val COLOR_CINNABAR = 0xFFA8443A.toInt()
        /** 停止按钮：10% 朱砂底 + 45% 朱砂边，鲜明但不刺眼 */
        private val COLOR_STOP_BG = 0x0FA8443A.toInt()
        private val COLOR_STOP_LINE = 0x4DA8443A.toInt()
        /** 提交按钮：玉色，和停止区分开 */
        private val COLOR_SUBMIT_BG = 0x142E7D5F.toInt()
        private val COLOR_SUBMIT_LINE = 0x4D2E7D5F.toInt()

        /** 竖轴最多显示几行：正文区已经占了一块，动作只留最近 3 条 */
        private const val AXIS_MAX_ROWS = 3
    }

    private enum class Mode { CARD, MINI, EDGE }

    private lateinit var windowManager: WindowManager
    private lateinit var stateFile: File
    private var root: FrameLayout? = null
    private var params: WindowManager.LayoutParams? = null

    /**
     * 1×1 透明锚点（对齐夸克解题大师的第二个窗口）。
     *
     * 它不显示任何东西，只保证 WMS 里始终有一个 active 的 overlay 窗口，
     * 从而让 `SYSTEM_ALERT_WINDOW` 这个 appop 持续处于 running 状态。
     * 尺寸 1×1 + NOT_TOUCHABLE，视觉与触摸都不可感知。
     */
    private var anchor: View? = null

    /** 最近一次尝试挂载窗口的 uptime，见 [maybeReattachOverlay] */
    private var lastAttachAttemptAt = 0L

    /** 连续挂载失败次数：达到阈值说明窗口确实回不来了，任务随之停止 */
    private var attachFailCount = 0

    /** 前台通知最近一次刷新的 uptime 与文案，避免每秒 notify */
    private var lastNotifyAt = 0L
    private var notifyText = ""

    private var cardView: View? = null
    private var miniView: View? = null
    private var edgeView: EdgeBarView? = null

    private var miniRing: RingView? = null
    private var barView: ProgressBar? = null
    private var headTitle: TextView? = null
    /** 右上角百分比：进度只做配角，不再占用 25sp 的大数字位 */
    private var pctText: TextView? = null
    /** 顶部条里的「当前对象」：课程名 / 当前题面 */
    private var headName: TextView? = null
    /** 「类型 · 对象」中间那个圆点，没有对象名时一起隐藏 */
    private var headSep: TextView? = null
    /** 停止印章：不再推进时显示 */
    private var stampView: TextView? = null

    /** 打字机的目标文本与已吐出字数：快照是按秒批量到达的，直接赋值就是「一整段蹦出」 */
    private var typeTarget = ""
    private var typeShown = 0
    private var typeRunning = false
    private val typeTick = object : Runnable {
        override fun run() {
            val view = liveTextView
            if (view == null || typeShown >= typeTarget.length) {
                typeRunning = false
                return
            }
            val backlog = typeTarget.length - typeShown
            // 积压越多走得越快：既连续滚动，又不会越落越远
            typeShown = minOf(typeTarget.length, typeShown + maxOf(1, (backlog + 9) / 10))
            view.text = typeTarget.substring(0, typeShown)
            if (streamStick) streamScroll?.fullScroll(View.FOCUS_DOWN)
            main.postDelayed(this, 24)
        }
    }

    /** 设定下一个要打出来的目标；`reset` 表示换了一块，从头开始打 */
    private fun setTypeTarget(text: String, reset: Boolean) {
        typeTarget = text
        if (reset) {
            typeShown = 0
            typeRunning = false
            liveTextView?.text = ""
        } else if (typeShown > text.length) {
            typeShown = 0
        }
        if (!typeRunning && typeShown < typeTarget.length) {
            typeRunning = true
            main.postDelayed(typeTick, 16)
        }
    }

    private fun stopTyping() {
        typeRunning = false
        typeTarget = ""
        typeShown = 0
        main.removeCallbacks(typeTick)
    }
    
    /** 顶部条右侧的「已答 / 总数」：数字放大提亮，总数退成灰（设计稿 .count） */
    private fun setHeadCount(now: Int, total: Int) {
        val view = pctText ?: return
        if (total <= 0) {
            view.text = "—"
            return
        }
        val span = SpannableStringBuilder(now.toString())
        span.setSpan(
            RelativeSizeSpan(1.25f),
            0,
            span.length,
            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
        )
        span.setSpan(
            ForegroundColorSpan(COLOR_JADE_DEEP),
            0,
            span.length,
            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
        )
        span.append("/$total")
        view.text = span
    }

    /** 顶部条里的当前对象；空串表示这一类队列没有可展示的名字（如刷课不带课程名） */
    private fun setHeadName(text: String) {
        headName?.text = text
        headSep?.visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
    }
    private var footLeft: TextView? = null
    private var footRight: TextView? = null
    private var miniText: TextView? = null
    private var stopBtn: TextView? = null
    /** 有跳过题时才出现的「交」按钮 */
    private var submitBtn: TextView? = null

    /** 刷课「大字播报」：当前动作 / 细节 / 历史摘要，三行构成主视觉 */
    private var leadText: TextView? = null
    private var leadSub: TextView? = null
    private var historyText: TextView? = null

    /** 刷题「竖轴播报」：一条竖线 + 每行一个节点，节点随动作推进向下走 */
    private var axisWrap: View? = null
    private var axisList: LinearLayout? = null
    private val axisRows = ArrayList<Pair<View, TextView>>()
    /** 上一次读到的动作文件原文，内容没变就不重排 */
    private var lastActivityRaw = ""
    /** 答题卡片的来源行与流式对话区（transcript） */
    private var agentRow: View? = null
    private var agentMeta: TextView? = null
    /** 对话流容器：ScrollView + 块列表 + 顶部渐隐 + 「回到最新」浮签 */
    private var streamWrap: View? = null
    private var streamScroll: ScrollView? = null
    private var streamList: LinearLayout? = null
    private var streamTopFade: View? = null
    private var jumpChip: TextView? = null
    /** 正在生长的正文行里的光标视图与其呼吸动画 */
    private var caretView: View? = null
    private var caretAnim: ObjectAnimator? = null
    private var liveTextView: TextView? = null
    /** 用户是否停在底部（贴底跟随）；向上翻走就暂停自动滚动 */
    private var streamStick = true
    /** 已渲染的对话流块数：数量不变只刷新正文，变了才整体重建 */
    private var renderedBlocks = -1

    /**
     * 当前渲染的是哪类队列：`study` 刷课 / `answer` 答题。
     *
     * 两类队列共用同一个 Service、同一个窗口、同一条停止通道（互斥只保证不会同时推进），
     * 所以这里只需要按 `mode` 换文案与数字来源，不需要第二套视图。
     */
    private var currentMode = "study"

    /** 吸附在哪一侧：-1 左边，1 右边，0 未吸附 */
    private var edgeSide = 0
    private var pulse: ObjectAnimator? = null

    private var lastSeq = -1L
    private var stopping = false

    /** 上一次 tick 的时刻：用来判断「我自己是不是刚被冻结过」 */
    private var lastTickAt = 0L

    /** 连续多少次正常节奏的 tick 没等到新 seq */
    private var stallTicks = 0

    /** 服务起来后连续多少次正常 tick 还没读到状态文件 */
    private var missingTicks = 0

    /** 最近一帧状态与它到达时的 uptime，用来把 1 秒一跳的进度插值成秒级 */
    private var lastState: JSONObject? = null
    private var lastStateAt = 0L

    private val main = Handler(Looper.getMainLooper())
    private val tick = object : Runnable {
        override fun run() {
            poll()
            if (!stopping) {
                main.postDelayed(this, TICK_MS)
            }
        }
    }

    /** 动作流专用高频循环：只在答题/作业模式下跑，刷课不需要 */
    private val activityTick = object : Runnable {
        override fun run() {
            refreshActivity()
            if (!stopping && (currentMode == "answer" || currentMode == "homework")) {
                main.postDelayed(this, ACTIVITY_MS)
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        stateFile = File(filesDir, STATE_FILE)

        startForeground(NOTIFICATION_ID, buildNotification())

        // 本进程没有 Activity，Rust runtime 只能从 Service 起来：
        // 主进程（WebView）被划掉后，这里的 tokio worker 仍会按队列继续上报。
        // 唤醒链跟着服务生命周期走，服务在就排下一发，服务销毁就取消。
        CoreBridge.start(this)
        // 智能体跑工具时要由 :core 拉起 :agent：Rust 侧没有 Context，
        // 这里把 applicationContext 交给 AgentLauncher 保管
        AgentLauncher.init(this)
        // 统一停止入口：悬浮窗按钮与 Rust 队列命令都经它彻底结束后台
        StopController.init(this)
        StudyAlarm.schedule(this, ALARM_INTERVAL_SECS)

        windowManager = applicationContext.getSystemService(WindowManager::class.java)
        val view = buildRoot()
        val layout = overlayParams()
        root = view
        params = layout
        attachOverlayView(view, layout, "onCreate")

        val pin = View(this)
        anchor = pin
        attachOverlayView(pin, anchorParams(), "onCreate-anchor")

        main.postDelayed(tick, 300)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // 不用 START_STICKY 的空 intent 重启来保活：进程被系统杀掉时闹钟（见
        // [StudyAlarmReceiver]）会把本服务重新拉起，而 `onCreate` 又会启动 runtime 并
        // 由 Rust 读 `study_queue.json` 续跑——那是有队列依据的复活，不是拉一个空壳。
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    /**
     * 横竖屏 / 折叠屏形态切换后立刻补挂。
     *
     * 部分 ROM 会在配置变化时把 overlay 从 WindowManager 摘掉。等 [poll]
     * 的 5 秒重试间隔会让用户看到一段空白，这里直接补一次；窗口内容与队列
     * 状态都不变，只是把展示层重新挂回去。
     */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        val view = root ?: return
        val layout = params ?: return
        if (view.parent == null) {
            attachOverlayView(view, layout, "configurationChanged")
        }
        val pin = anchor
        if (pin != null && pin.parent == null) {
            attachOverlayView(pin, anchorParams(), "configurationChanged-anchor")
        }
    }

    /**
     * 最近任务里的卡片被移除时的自救。
     *
     * `android:stopWithTask="false"` 的 AOSP 语义不是「进程受保护」，而是「不直接停服务，
     * 改为回调这里」。之前没有实现它，等于把这个唯一的自救时机浪费掉了。
     *
     * 这里只做两件几毫秒内能做完的事——因为 HyperOS 常常紧随其后直接 SIGKILL 整个进程
     * （取证：`wm_destroy_activity` 之后 129ms 就是 `am_proc_died`）：
     *
     * 1. 重新声明前台通知：有的 ROM 会随 task 一起把 FGS 通知撤掉；
     * 2. 重新挂载悬浮窗：有的 ROM 会把 overlay 从 WindowManager 里摘掉，
     *    `parent == null` 就是被摘掉的判据（还挂着时 parent 是真正的 ViewGroup）。
     *
     * 不做「捕获异常后当作成功」：重新挂载失败就让它抛出去，崩溃日志比静默失效诚实。
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        Log.w(TAG, "onTaskRemoved：悬浮窗服务收到最近任务移除回调")
        startForeground(NOTIFICATION_ID, buildNotification())
        val view = root
        val layout = params
        if (view != null && layout != null && view.parent == null) {
            Log.w(TAG, "onTaskRemoved：悬浮窗已被系统摘掉，重新挂载")
            attachOverlayView(view, layout, "onTaskRemoved")
        }
        val pin = anchor
        if (pin != null && pin.parent == null) {
            Log.w(TAG, "onTaskRemoved：1×1 锚点已被摘掉，重新挂载")
            attachOverlayView(pin, anchorParams(), "onTaskRemoved-anchor")
        }
        super.onTaskRemoved(rootIntent)
    }

    override fun onDestroy() {
        // 服务没了就不该再有唤醒源：否则闹钟会把一个已经收工的队列反复拉起来
        StudyAlarm.cancel(this)
        main.removeCallbacks(tick)
        main.removeCallbacks(activityTick)
        stopTyping()
        pulse?.cancel()
        pulse = null
        root?.let { view ->
            // 权限被用户在设置里收回时 removeView 会抛异常，这里吞掉：
            // 服务已经在销毁路径上，抛出去只会变成一次无意义的崩溃
            runCatching { windowManager.removeView(view) }
        }
        root = null
        anchor?.let { view ->
            runCatching { windowManager.removeView(view) }
        }
        anchor = null
        super.onDestroy()
    }

    /** 每秒一轮：刷新文案与进度 + 判活 */
    private fun poll() {
        val now = SystemClock.uptimeMillis()
        val gap = if (lastTickAt == 0L) 0L else now - lastTickAt
        lastTickAt = now

        // 先判断「我这一轮是不是刚睡醒」。Greeze / Doze 冻的是整个进程：
        // 这段时间 tick 不跑、Rust 也不跑，seq 当然不变。如果把它记成「Rust 死了」，
        // 用户划掉后台 12 秒后窗口就会被我们自己撤掉——表现就是「划掉后台就死」。
        val justThawed = gap > FROZEN_GAP_MS
        if (justThawed) {
            stallTicks = 0
            missingTicks = 0
            // 冻结时长不进插值基准，否则醒来后进度条会一口气跳到最新值
            lastStateAt = now
        }

        val state = readState()

        if (state != null) {
            if (state.optString("state") == "finished") {
                // Rust 主动收尾（队列跑完 / 用户停止）：正常退出，不弹提示
                closeOverlay(toast = null, reason = "Rust 已收尾")
                return
            }
            val seq = state.optLong("seq", -1L)
            if (seq != lastSeq) {
                lastSeq = seq
                lastState = state
                lastStateAt = now
                stallTicks = 0
                applyState(state, now, smooth = !justThawed)
            } else {
                stallTicks += 1
                // 掉帧只做诊断，绝不当成「任务结束」：窗口必须留着，
                // 撤窗只认 Rust 写的 state=finished。
                if (stallTicks == 60) {
                    Log.i(TAG, "状态帧已停 60 秒，窗口保持（强链接：只有 finished 才撤窗）")
                }
                // 两帧之间按秒插值，进度条才不会「2 秒一格一格地跳」。
                // 刚从冻结里醒来时不插值，直接用 Rust 上报的原值。
                lastState?.let { applyState(it, now, smooth = !justThawed) }
            }
        } else if (!justThawed) {
            missingTicks += 1
        }

        refreshActivity()
        maybeReattachOverlay(now)
        maybeUpdateNotification(now, state)

        when {
            // 只有一种「窗口该消失」的情形：任务根本没起来。
            // 掉帧一律不管——帧是否新颖是猜测，强链接只看任务是否收尾（finished）。
            state == null && missingTicks * TICK_MS >= FIRST_FRAME_MS -> closeOverlay(
                "后台任务没有启动，悬浮窗已关闭",
                "启动后 ${FIRST_FRAME_MS / 1000}s 内没有读到状态文件",
            )
        }
    }

    /**
     * 挂载一个系统悬浮窗窗口。
     *
     * 窗口挂不上时**不能把服务带崩**：本服务同时是 `:core` 进程里 Rust 队列的保活外壳，
     * 窗口只是展示层。监考/考试类应用启用「隐藏其他应用悬浮窗」策略、部分 ROM 在
     * 切换到受保护界面时摘掉 overlay、锁屏与设置页切换，都可能让 addView 抛
     * BadTokenException / SecurityException；一旦异常冒出 onCreate，进程连同刷课队列
     * 一起死，用户看到的就是「悬浮窗消失、任务中断」。
     *
     * 所以这里只捕获窗口类异常：记录原因、保留前台服务与 Rust runtime，
     * 由 [poll] 每 5 秒重试；通知栏继续显示进度，用户仍能确认任务在跑。
     * 这不是把功能降级成别的东西——队列仍在原路径推进，只是展示层暂时缺席。
     */
    private fun attachOverlayView(
        view: View,
        layout: WindowManager.LayoutParams,
        label: String,
    ): Boolean {
        if (view.parent != null) return true
        return try {
            windowManager.addView(view, layout)
            Log.i(TAG, "悬浮窗已挂载（$label）")
            true
        } catch (e: WindowManager.BadTokenException) {
            Log.w(TAG, "悬浮窗挂载被系统拒绝（$label）：${e.message}")
            false
        } catch (e: WindowManager.InvalidDisplayException) {
            Log.w(TAG, "悬浮窗所在显示无效（$label）：${e.message}")
            false
        } catch (e: SecurityException) {
            Log.w(TAG, "悬浮窗权限不足（$label）：${e.message}")
            false
        } catch (e: IllegalStateException) {
            Log.w(TAG, "悬浮窗状态非法（$label）：${e.message}")
            false
        }
    }

    /**
     * 窗口被系统摘掉后自动重挂。
     *
     * 只处理「parent == null」：窗口仍挂在 WMS 里、只是被别的应用用
     * `HIDE_OVERLAY_WINDOWS` 临时隐藏时，parent 不为 null，这里不会做任何
     * 对抗性动作——队列照常推进，用户回到本应用就能重新看到窗口。
     */
    private fun maybeReattachOverlay(now: Long) {
        if (stopping) return
        val view = root ?: return
        val layout = params ?: return
        if (view.parent != null) return
        if (now - lastAttachAttemptAt < ATTACH_RETRY_MS) return
        lastAttachAttemptAt = now
        val ok = attachOverlayView(view, layout, "retry")
        val pin = anchor
        if (pin != null && pin.parent == null) {
            attachOverlayView(pin, anchorParams(), "retry-anchor")
        }
        // 强链接的另一半：窗口无法存在时，任务不能继续在后台无声运行。
        // 「窗口在 ⇔ 任务在」必须双向成立，否则用户看到窗口没了会认为任务崩了，
        // 而任务其实还在跑——这正是要消灭的错觉。
        if (ok) {
            attachFailCount = 0
        } else {
            attachFailCount += 1
            if (attachFailCount >= 3) {
                stopBecauseOverlayGone()
            }
        }
    }

    /**
     * 悬浮窗彻底挂不上（权限被收回 / ROM 禁止 overlay）时，随窗口一起停掉任务。
     *
     * 先往停止标志文件里落一笔，让 `:core` 的 publish_loop 读到后执行 `stop_all`，
     * 再撤窗退出服务——两边都停，用户看到的「窗口消失」才等于「任务结束」。
     */
    private fun stopBecauseOverlayGone() {
        Log.w(TAG, "悬浮窗连续挂载失败，停止任务并退出")
        runCatching { File(filesDir, STOP_FILE).writeText("overlay-gone") }
        closeOverlay(
            "悬浮窗无法显示，任务已停止",
            "连续 $attachFailCount 次挂载失败",
        )
    }

    /**
     * 前台通知文案。
     *
     * 通知是前台服务的系统要求，不是「窗口没了也照样跑」的兜底入口：
     * 窗口真挂不回来时，[stopBecauseOverlayGone] 会把任务一起停掉，
     * 所以这里只描述「正在恢复」这类短暂的过渡态。
     */
    private fun maybeUpdateNotification(now: Long, state: JSONObject?) {
        if (now - lastNotifyAt < NOTIFY_INTERVAL_MS) return
        lastNotifyAt = now
        val text = when {
            root?.parent == null -> {
                val duration = state?.optLong("duration", 0L) ?: 0L
                val progress = state?.optLong("progress", 0L) ?: 0L
                if (currentMode == "study" && duration > 0) {
                    "悬浮窗恢复中 · 已看 ${formatSec(progress)}/${formatSec(duration)}"
                } else {
                    "悬浮窗恢复中 · 任务继续"
                }
            }
            currentMode == "answer" || currentMode == "homework" -> "正在答题 · 点击返回应用"
            else -> "点击返回应用，可在悬浮窗上停止"
        }
        if (text == notifyText) return
        notifyText = text
        val manager = getSystemService(NotificationManager::class.java) ?: return
        manager.notify(NOTIFICATION_ID, buildNotification(text))
    }

    /**
     * 读一次状态文件。
     *
     * Rust 用「写临时文件 + rename」保证原子替换，所以这里不会读到半截 JSON；
     * 文件不存在只发生在第一次写入之前。
     */
    private fun readState(): JSONObject? {
        return try {
            JSONObject(stateFile.readText())
        } catch (notReady: FileNotFoundException) {
            null
        } catch (broken: JSONException) {
            null
        }
    }

    /**
     * 把状态刷进视图。
     *
     * `progress` 是 Rust 写文件那一刻的已看秒数；两帧之间用本地时钟补差值，
     * 这样 1 秒一次的写文件在界面上会表现为连续的秒进。
     *
     * `smooth=false` 用于「刚从冻结里醒来」这一轮：此时 `now - lastStateAt`
     * 可能是冻结的整段时间（几十秒到几分钟），补差值会让进度条瞬间跳满。
     *
     * `stalled=true` 表示 Rust 进程还活着、但上报已经停了：这时候数字必须停住，
     * 并在副标题说明「上报已停 N 秒」。窗口显示什么，只由上报证据决定。
     */
    private fun applyState(state: JSONObject, nowMs: Long, smooth: Boolean) {
        // 刷课帧与答题帧共用一条状态文件；先按 mode 分流，避免把答题的数字
        // 塞进刷课的插值逻辑里（答题没有「已看秒数」这个概念）
        val mode = state.optString("mode", "study")
        if (mode != currentMode) {
            currentMode = mode
            applyModeChrome()
        }
        if (mode == "answer") {
            applyAnswer(state)
            return
        }
        if (mode == "homework") {
            applyHomework(state)
            return
        }

        val running = state.optBoolean("running", false)
        val duration = state.optLong("duration", 0L)
        val ticking = state.optBoolean("ticking", false)
        val stalled = state.optBoolean("stalled", false)
        val stalledSecs = state.optLong("stalled_secs", 0L)
        // Rust 的进度外推已经乘过倍速，这里插值也要乘，否则 1.5/2 倍速会越走越落后
        val speed = state.optDouble("speed", 1.0).coerceIn(1.0, 2.0)

        // 只有「真的在推进」的条目才插值；暂停/休息/停滞时保持最后上报的秒数
        var shown = state.optLong("progress", 0L)
        if (running && ticking && smooth) {
            shown += ((nowMs - lastStateAt) / 1000.0 * speed).toLong()
        }
        if (duration > 0) shown = shown.coerceAtMost(duration)

        // 百分比只对本段有意义：duration 是当前视频的总长，不是队列总和
        val barPct = if (duration > 0) {
            ((shown * 100L) / duration).toInt().coerceIn(0, 100)
        } else {
            0
        }

        val restLeft = restLeft(state)
        val done = state.optInt("done", 0)
        val total = state.optInt("total", 0)
        // 不再推进就落印：与设计稿的 .is-stopped 同义
        stampView?.visibility = if (running) View.GONE else View.VISIBLE
        if (restLeft != null) {
            // 强制休息：进度线归零，避免「线在走但视频没动」的错觉
            pctText?.text = "休息"
            leadText?.text = "休息中"
            leadText?.setTextColor(COLOR_DIM)
            leadSub?.text = "倒计时 ${formatSec(restLeft)} 后自动继续"
            barView?.progress = 0
            miniRing?.percent = 0
            miniText?.text = "休息"
            edgeView?.percent = 0
            setFootRight("恢复后继续", "")
        } else {
            setHeadCount(done, total)
            setHeadName("")
            when {
                stalled -> {
                    // 上报停了：数字停在最后一次被服务端接受的进度上，用红字说明原因，
                    // 不让窗口继续显示一个自己会爬的时间
                    leadText?.text = "上报已停 ${stalledSecs}s"
                    leadText?.setTextColor(COLOR_CINNABAR)
                    leadSub?.text = "进度停在 ${formatSec(shown)}，正在重试"
                }
                !running -> {
                    leadText?.text = "已暂停"
                    leadText?.setTextColor(COLOR_DIM)
                    leadSub?.text = "本段 ${formatSec(shown)} / ${formatSec(duration)}"
                }
                duration <= 0L -> {
                    leadText?.text = "等待任务点"
                    leadText?.setTextColor(COLOR_DIM)
                    leadSub?.text = "正在获取下一段视频"
                }
                else -> {
                    leadText?.text = "正在播放"
                    leadText?.setTextColor(COLOR_TEXT)
                    leadSub?.text = "本段 ${formatSec(shown)} / ${formatSec(duration)}"
                }
            }
            barView?.progress = barPct
            miniRing?.percent = barPct
            miniText?.text = if (shown > 0 || duration > 0) formatSec(shown) else "刷课"
            edgeView?.percent = barPct
            if (duration > 0) {
                setFootRight("剩余 ", formatSec(duration - shown))
            } else {
                setFootRight("等待任务点", "")
            }
        }
        // 历史摘要：刷课没有智能体动作，这一行承担「队列走到哪了」
        historyText?.text = if (total > 0) {
            "已完成 $done / $total 个任务点"
        } else {
            "正在获取课程任务点"
        }

        stopBtn?.visibility = if (state.optBoolean("live", false)) {
            View.VISIBLE
        } else {
            View.GONE
        }
        // 刷课不会跳过题目，提交按钮在这里永远不出现
        submitBtn?.visibility = View.GONE
    }

    /** 切换队列类型时只换形态与文案，不重建视图 */
    private fun applyModeChrome() {
        // 刷题与作业都是「答题」，共用同一套标题与竖轴形态
        val answering = currentMode == "answer" || currentMode == "homework"
        headTitle?.text = if (answering) "答题助手" else "自动刷课"

        // 两种形态互斥：刷课看大字播报，刷题看竖轴播报。
        // 靠 visibility 切换而不是重建视图，避免每秒一次的帧刷新把窗口闪一下。
        leadText?.visibility = if (answering) View.GONE else View.VISIBLE
        leadSub?.visibility = if (answering) View.GONE else View.VISIBLE
        historyText?.visibility = if (answering) View.GONE else View.VISIBLE
        axisWrap?.visibility = if (answering) View.VISIBLE else View.GONE
        agentRow?.visibility = if (answering) View.VISIBLE else View.GONE
        streamWrap?.visibility = if (answering) View.VISIBLE else View.GONE
        // 答题才需要 250ms 一次的动作流读取；刷课把这条循环停掉
        main.removeCallbacks(activityTick)
        if (answering) {
            main.postDelayed(activityTick, ACTIVITY_MS)
        }
        if (!answering) {
            // 切回刷课：清掉上一轮的动作行与对话流，避免残影留在卡片里
            resetTranscript()
            axisRows.forEach { (node, text) ->
                node.visibility = View.GONE
                text.visibility = View.GONE
            }
            lastActivityRaw = ""
        }
        // 前台通知与窗口标题必须一致：用户从通知栏和悬浮窗看到的应该是同一件事
        startForeground(NOTIFICATION_ID, buildNotification())
    }

    /**
     * 答题帧：主视觉交给竖轴动作流，这里只更新顶栏百分比与脚注两个事实。
     *
     * 答题没有可插值的连续量，所以不补差值——数字只随 Rust 每秒发布的快照变化。
     */
    private fun applyAnswer(state: JSONObject) {
        val done = state.optInt("done", 0)
        val total = state.optInt("total", 0)
        val answered = state.optInt("answered", 0)
        val questions = state.optInt("questions", 0)
        val pct = if (questions > 0) answered * 100 / questions else 0

        setHeadCount(answered, questions)
        setHeadName(state.optString("title", ""))
        stampView?.visibility = if (state.optBoolean("running", false)) View.GONE else View.VISIBLE
        barView?.progress = pct
        miniRing?.percent = pct
        edgeView?.percent = pct
        miniText?.text = when {
            questions > 0 -> "答题中 · $answered/$questions"
            total > 0 -> "答题中 · $done/$total"
            else -> "答题中"
        }
        footLeft?.text = if (questions > 0) "已答 $answered / $questions" else "答题进度"
        setFootRight("已交卷 ", "$done / $total")
        applySubmit(state)
        stopBtn?.visibility = if (state.optBoolean("live", false)) {
            View.VISIBLE
        } else {
            View.GONE
        }
    }

    /**
     * 作业帧：与刷题同构，但作业是一次性任务。
     *
     * 主视觉同样是竖轴动作流，这里只更新顶栏百分比与脚注；
     * 数字只随 Rust 每秒发布的快照变化，没有可插值的连续量。
     */
    private fun applyHomework(state: JSONObject) {
        val answered = state.optInt("answered", 0)
        val questions = state.optInt("questions", 0)
        val submitted = state.optBoolean("submitted", false)
        val pct = if (questions > 0) answered * 100 / questions else 0

        setHeadCount(answered, questions)
        setHeadName(state.optString("title", ""))
        stampView?.visibility = if (state.optBoolean("running", false)) View.GONE else View.VISIBLE
        barView?.progress = pct
        miniRing?.percent = pct
        edgeView?.percent = pct
        miniText?.text = if (questions > 0) "作业 · $answered/$questions" else "作业中"
        footLeft?.text = if (questions > 0) "已答 $answered / $questions" else "作业进度"
        setFootRight("提交 ", if (submitted) "已提交" else "待提交")
        applySubmit(state)
        stopBtn?.visibility = if (state.optBoolean("live", false)) {
            View.VISIBLE
        } else {
            View.GONE
        }
    }

    /**
     * 「交」按钮的显隐：只有 Rust 明确说「有跳过题、可以提交」时才出现。
     *
     * 提交完成后 Rust 会把 skipped 归零，下一帧这里自动收起并复位文案，
     * 所以按钮不需要自己维护「已点过」状态。
     */
    private fun applySubmit(state: JSONObject) {
        val can = state.optBoolean("can_submit", false)
        val button = submitBtn ?: return
        if (can) {
            button.isEnabled = true
            button.text = "交"
            button.visibility = View.VISIBLE
            val skipped = state.optInt("skipped", 0)
            footLeft?.text = "$skipped 题未完成，点「交」提交"
        } else {
            button.isEnabled = true
            button.text = "交"
            button.visibility = View.GONE
        }
    }

    /**
     * 刷新竖轴动作流。
     *
     * 只有答题/作业模式显示：刷课走「大字播报」，不需要动作流。
     * 内容没变时也继续刷新——最后一条是「执行中」时要持续累加秒数，
     * 这是用户判断「它是不是卡住了」的唯一依据。
     */
    private fun refreshActivity() {
        if (currentMode != "answer" && currentMode != "homework") {
            lastActivityRaw = ""
            return
        }
        val file = File(filesDir, ACTIVITY_FILE)
        val raw = try {
            if (file.isFile) file.readText() else ""
        } catch (t: Throwable) {
            ""
        }
        if (raw.isEmpty()) {
            if (renderedBlocks != 0) resetTranscript()
            axisRows.forEach { (node, text) ->
                node.visibility = View.GONE
                text.visibility = View.GONE
            }
            return
        }
        val json = try {
            JSONObject(raw)
        } catch (t: Throwable) {
            null
        } ?: return
        // 来源行的轮次：与对话流的正文块同步推进；客观题没有 Token 流，
        // round 恒为 0，这时退回纯「流式输出」文案，不虚报轮数
        val round = json.optInt("round", 0)
        val meta = agentMeta
        if (meta != null) {
            meta.text = if (round > 0) "第 $round 轮 · 流式输出" else "流式输出"
        }
        val blocks = json.optJSONArray("blocks")
        val count = blocks?.length() ?: 0
        // 卡片高度固定，对话流区常驻（weight 撑满），不能临时隐藏——
        // 隐藏会让剩余空间变成卡片底部一块空白
        streamWrap?.visibility = View.VISIBLE
        if (count != renderedBlocks) {
            // 块数变化（新段落 / 新工具签）：整体重建
            renderedBlocks = count
            rebuildTranscript(blocks)
        } else if (count > 0) {
            // 数量没变：只把「目标文本」换成最新的，由打字机逐字吐出来，
            // 不再一次性赋值（那是「一整段蹦出」的来源）
            val last = blocks?.optJSONObject(count - 1)
            val streaming = last?.optBoolean("stream", false) ?: false
            val kind = last?.optString("kind") ?: ""
            if (kind == "text" || kind == "think") {
                setTypeTarget(last?.optString("text") ?: "", reset = false)
            } else {
                stopTyping()
            }
            caretView?.visibility = if (streaming) View.VISIBLE else View.GONE
        }
        // 停在底部才跟随；用户翻上去看历史时不打扰
        if (streamStick) {
            streamScroll?.post { streamScroll?.fullScroll(View.FOCUS_DOWN) }
        }
        renderAxis(raw, System.currentTimeMillis())
    }

    /** 清空对话流：新题目 / 切回刷课时调用，避免上一题的段落留在列表里 */
    private fun resetTranscript() {
        renderedBlocks = 0
        liveTextView = null
        caretView = null
        caretAnim?.cancel()
        caretAnim = null
        stopTyping()
        streamList?.removeAllViews()
        streamStick = true
        jumpChip?.visibility = View.GONE
        streamTopFade?.visibility = View.GONE
    }

    /**
     * 按块重建对话流：正文段落（宋体）/ 工具签（胶囊）/ 提示（弱化小字）。
     *
     * 块数很少（Rust 侧最多留 30），整体重建只在块数变化时发生，
     * 每秒轮询的稳态只更新最后一行文字，不会反复 requestLayout。
     */
    private fun rebuildTranscript(blocks: org.json.JSONArray?) {
        val list = streamList ?: return
        list.removeAllViews()
        liveTextView = null
        caretView = null
        caretAnim?.cancel()
        caretAnim = null
        val total = blocks?.length() ?: 0
        if (total == 0) {
            // 空对话流不渲染占位：外层 wrap 已经隐藏，没有可展示的内容
            return
        }
        for (index in 0 until total) {
            val item = blocks?.optJSONObject(index) ?: continue
            val streaming = item.optBoolean("stream", false) && index == total - 1
            val kind = item.optString("kind")
            // 正在生长的正文/思考从空字开始，交给打字机逐字填；
            // 直接塞全文就会先闪一下整段
            val body = if (streaming && (kind == "text" || kind == "think")) {
                ""
            } else {
                item.optString("text")
            }
            val child = when (kind) {
                "round" -> makeRoundRow(item.optString("text"), item.optString("meta"))
                "tool" -> makeToolChip(
                    item.optString("text"),
                    item.optString("meta"),
                    item.optBoolean("ok", true),
                )
                "args" -> makeCodeBlock(
                    item.optString("meta"),
                    item.optString("text"),
                    code = true,
                )
                "result" -> makeCodeBlock(
                    item.optString("meta"),
                    item.optString("text"),
                    code = false,
                )
                "note" -> makeNoteBlock(item.optString("text"))
                "think" -> makeThinkRow(body, streaming)
                else -> makeTextRow(body, streaming)
            }
            if (index > 0) {
                (child.layoutParams as? LinearLayout.LayoutParams)?.topMargin = dp(9)
            }
            list.addView(child)
        }
        // 重建后最后一块若是流式正文/思考，交给打字机从 0 开始打
        val last = blocks?.optJSONObject(total - 1)
        val lastKind = last?.optString("kind") ?: ""
        if (last != null && last.optBoolean("stream", false) &&
            (lastKind == "text" || lastKind == "think")
        ) {
            setTypeTarget(last.optString("text"), reset = true)
        } else {
            stopTyping()
        }
    }

    /** 轮次分隔：一行小字 + 一条细线 */
    private fun makeRoundRow(step: String, meta: String): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }
        val label = TextView(this).apply {
            text = if (meta.isEmpty()) step else "$step  $meta"
            setTextColor(0xFFA3B1A8.toInt())
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f)
            letterSpacing = 0.14f
        }
        val line = View(this).apply {
            setBackgroundColor(0x1A2E7D5F.toInt())
            layoutParams = LinearLayout.LayoutParams(0, dp(1), 1f).apply { marginStart = dp(7) }
        }
        row.addView(label)
        row.addView(line)
        return row
    }

    /** 代码块：抬头是工具名，正文等宽小字（参数 / 回执两种底色） */
    private fun makeCodeBlock(head: String, body: String, code: Boolean): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = GradientDrawable().apply {
                cornerRadius = dp(8).toFloat()
                setColor(if (code) 0x99FFFFFF.toInt() else 0x80E3EFE7.toInt())
                setStroke(dp(1), 0x1A2E7D5F.toInt())
            }
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }
        if (head.isNotEmpty()) {
            box.addView(
                TextView(this).apply {
                    text = head
                    setTextColor(COLOR_FAINT)
                    setTextSize(TypedValue.COMPLEX_UNIT_SP, 9f)
                    letterSpacing = 0.12f
                    setPadding(dp(9), dp(4), dp(9), dp(2))
                },
            )
        }
        box.addView(
            TextView(this).apply {
                text = body
                setTextColor(if (code) 0xFF2B4438.toInt() else 0xFF4D6B5C.toInt())
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f)
                typeface = android.graphics.Typeface.MONOSPACE
                setLineSpacing(dp(2).toFloat(), 1f)
                maxLines = 8
                ellipsize = TextUtils.TruncateAt.END
                setPadding(dp(9), 0, dp(9), dp(6))
            },
        )
        return box
    }

    /** 思考段：斜体灰字 + 浅玉底，和正文明确区分 */
    private fun makeThinkRow(text: String, streaming: Boolean): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.BOTTOM
            setPadding(dp(9), dp(6), dp(6), dp(6))
            background = GradientDrawable().apply {
                cornerRadius = dp(6).toFloat()
                setColor(0x0B2E7D5F)
            }
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }
        val label = TextView(this).apply {
            this.text = text
            setTextColor(0xFF7A8C81.toInt())
            typeface = android.graphics.Typeface.create(
                android.graphics.Typeface.SERIF,
                android.graphics.Typeface.ITALIC,
            )
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            setLineSpacing(dp(2).toFloat(), 1f)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        row.addView(label)
        if (streaming) {
            liveTextView = label
            val caret = View(this).apply {
                layoutParams = LinearLayout.LayoutParams(dp(3), dp(11)).apply {
                    marginStart = dp(3)
                }
                background = GradientDrawable().apply {
                    cornerRadius = dp(1).toFloat()
                    setColor(0xFF8B9B91.toInt())
                }
            }
            caretAnim = ObjectAnimator.ofFloat(caret, View.ALPHA, 1f, 0f).apply {
                duration = 575
                repeatCount = ObjectAnimator.INFINITE
                repeatMode = ObjectAnimator.REVERSE
                start()
            }
            caretView = caret
            row.addView(caret)
        }
        return row
    }

    /** 正文段：宋体 14sp，行高 1.85（dp(3) 行距）；流式中带一枚玉色光标 */
    private fun makeTextRow(text: String, streaming: Boolean): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }
        val label = TextView(this).apply {
            this.text = text
            setTextColor(COLOR_TEXT)
            typeface = android.graphics.Typeface.SERIF
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            setLineSpacing(dp(3).toFloat(), 1f)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        row.addView(label)
        if (streaming) {
            liveTextView = label
            val caret = View(this).apply {
                layoutParams = LinearLayout.LayoutParams(dp(3), dp(13)).apply {
                    marginStart = dp(3)
                }
                background = GradientDrawable().apply {
                    cornerRadius = dp(1).toFloat()
                    setColor(COLOR_JADE_BRIGHT)
                }
            }
            caretAnim = ObjectAnimator.ofFloat(caret, View.ALPHA, 1f, 0f).apply {
                duration = 575
                repeatCount = ObjectAnimator.INFINITE
                repeatMode = ObjectAnimator.REVERSE
                start()
            }
            caretView = caret
            row.addView(caret)
        }
        return row
    }

    /** 工具签：胶囊 + 圆点 + 工具名（玉深加粗）+ 耗时元信息；失败签朱砂点 */
    private fun makeToolChip(name: String, meta: String, ok: Boolean): View {
        val chip = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(9), dp(4), dp(9), dp(4))
            background = GradientDrawable().apply {
                cornerRadius = dp(999).toFloat()
                setColor(0xA6FFFFFF.toInt())
                setStroke(dp(1), 0x172E7D5F.toInt())
            }
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }
        chip.addView(
            View(this).apply {
                layoutParams = LinearLayout.LayoutParams(dp(5), dp(5)).apply {
                    marginEnd = dp(6)
                }
                background = GradientDrawable().apply {
                    shape = GradientDrawable.OVAL
                    setColor(if (ok) COLOR_JADE else COLOR_CINNABAR)
                }
            },
        )
        chip.addView(
            TextView(this).apply {
                text = name
                setTextColor(COLOR_JADE_DEEP)
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
                letterSpacing = 0.05f
                setTypeface(typeface, android.graphics.Typeface.BOLD)
            },
        )
        if (meta.isNotEmpty()) {
            chip.addView(
                TextView(this).apply {
                    text = meta
                    setTextColor(COLOR_JADE)
                    setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f)
                    layoutParams = LinearLayout.LayoutParams(
                        ViewGroup.LayoutParams.WRAP_CONTENT,
                        ViewGroup.LayoutParams.WRAP_CONTENT,
                    ).apply { marginStart = dp(6) }
                },
            )
        }
        return chip
    }

    /** 过程提示：弱化小字（工具连续失败、熔断这类说明） */
    private fun makeNoteBlock(text: String): TextView =
        TextView(this).apply {
            this.text = text
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            )
        }

    /**
     * 把动作 JSON 渲染成一行行小胶囊（设计稿 .act）：最多 3 条，最新一条提亮。
     *
     * 行视图在 `buildCard` 里一次建好复用，这里只改可见性/文字/颜色——
     * 每秒重建 View 会让布局反复 requestLayout，悬浮窗上能看出抖动。
     */
    private fun renderAxis(raw: String, nowMs: Long) {
        val lines = try {
            JSONObject(raw).optJSONArray("lines")
        } catch (t: Throwable) {
            null
        }
        val total = lines?.length() ?: 0
        val from = maxOf(0, total - axisRows.size)
        var used = 0
        for (index in from until total) {
            val item = lines?.optJSONObject(index) ?: continue
            val pair = axisRows.getOrNull(used) ?: continue
            val text = pair.second
            val kind = item.optString("kind")
            var label = item.optString("text")
            if (kind == "tool") {
                val at = item.optLong("at", 0L)
                if (at > 0L) {
                    val secs = ((nowMs - at) / 1000L).coerceAtLeast(0L)
                    label = "$label ${secs}s"
                }
            }
            val color = when (kind) {
                "ok", "done" -> COLOR_JADE
                "fail" -> COLOR_CINNABAR
                "tool" -> COLOR_TEXT
                else -> COLOR_DIM
            }
            // 最新一条：底色提亮 + 字重更实，其余签保持纸白
            val latest = index == total - 1
            text.visibility = View.VISIBLE
            text.text = label
            text.setTextColor(if (latest) COLOR_JADE_DEEP else color)
            text.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
            text.setTypeface(
                text.typeface,
                if (latest) android.graphics.Typeface.BOLD else android.graphics.Typeface.NORMAL,
            )
            text.background = GradientDrawable().apply {
                cornerRadius = dp(999).toFloat()
                setColor(if (latest) COLOR_JADE_WASH else 0x8CFFFFFF.toInt())
                setStroke(dp(1), if (latest) COLOR_LINE_STRONG else 0x172E7D5F.toInt())
            }
            used++
        }
        for (index in used until axisRows.size) {
            val (node, text) = axisRows[index]
            node.visibility = View.GONE
            text.visibility = View.GONE
        }
    }

    /** 脚注右半：标签统一 faint，「剩余 mm:ss」的数字用 dim 提一层 */
    private fun setFootRight(label: String, value: String) {
        val span = SpannableStringBuilder(label)
        if (value.isNotEmpty()) {
            val start = span.length
            span.append(value)
            span.setSpan(
                ForegroundColorSpan(COLOR_DIM),
                start,
                span.length,
                Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
            )
        }
        footRight?.text = span
    }

    /** 强制休息还剩多少秒；没有休息或已到点就返回 null */
    private fun restLeft(state: JSONObject): Long? {
        val restUntil = state.optLong("rest_until", 0L)
        if (restUntil <= 0L) return null
        val left = restUntil - System.currentTimeMillis() / 1000L
        return if (left > 0L) left else null
    }

    /**
     * 竖轴背景：左侧 1dp 竖线，自上而下渐隐。
     *
     * 为什么不用子 View 画这条线：整张卡是 WRAP_CONTENT，子 View 只要写
     * `height = MATCH_PARENT`，测量阶段就会拿到窗口可用的最大高度（整屏），
     * 卡片跟着被撑到屏幕底部。画在背景 Drawable 里，bounds 永远等于容器自身高度。
     */
    private inner class AxisLineDrawable : Drawable() {
        private val paint = Paint().apply { isAntiAlias = true }

        override fun draw(canvas: Canvas) {
            val h = bounds.height().toFloat()
            if (h <= 0f) return
            val x = dp(2).toFloat()
            paint.shader = LinearGradient(
                x,
                0f,
                x,
                h,
                COLOR_LINE_STRONG,
                Color.TRANSPARENT,
                Shader.TileMode.CLAMP,
            )
            canvas.drawRect(x, 0f, x + dp(1).toFloat(), h, paint)
        }

        override fun setAlpha(alpha: Int) {}

        override fun setColorFilter(colorFilter: ColorFilter?) {}

        @Deprecated("Deprecated in Java")
        override fun getOpacity(): Int = PixelFormat.TRANSLUCENT
    }

    private fun formatSec(total: Long): String {
        val s = total.coerceAtLeast(0L)
        val h = s / 3600
        val m = (s % 3600) / 60
        val sec = s % 60
        val mm = if (h > 0) m.toString().padStart(2, '0') else m.toString()
        val prefix = if (h > 0) "$h:" else ""
        return "$prefix$mm:${sec.toString().padStart(2, '0')}"
    }

    /**
     * 撤窗并结束服务。
     *
     * 这是窗口唯一的退出口：不管是刷课正常结束、还是看门狗判定 worker 已死，
     * 都走这里，保证「窗口消失」与「刷课停下」是同一件事。
     */
    private fun closeOverlay(toast: String?, reason: String) {
        if (stopping) return
        stopping = true
        main.removeCallbacks(tick)
        main.removeCallbacks(activityTick)
        stopTyping()
        pulse?.cancel()
        pulse = null
        Log.i(TAG, "关闭悬浮窗：$reason")
        if (toast != null) {
            Toast.makeText(this, toast, Toast.LENGTH_LONG).show()
        }
        root?.let { view ->
            runCatching { windowManager.removeView(view) }
        }
        root = null
        // 锚点必须在这里一起摘：closeOverlay 之后紧接着就 stopSelf，
        // 只靠 onDestroy 兜底会留下一段时间的孤立 1×1 窗口
        anchor?.let { view ->
            runCatching { windowManager.removeView(view) }
        }
        anchor = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()

    private fun overlayParams(): WindowManager.LayoutParams {
        return WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            x = dp(12)
            y = dp(320)
        }
    }

    /**
     * 1×1 隐形锚点参数，逐项对齐夸克解题大师的第二个窗口：
     * `(0,0)(1x1) alpha=0.8 ty=APPLICATION_OVERLAY fl=NOT_FOCUSABLE NOT_TOUCHABLE NOT_TOUCH_MODAL`
     */
    private fun anchorParams(): WindowManager.LayoutParams {
        return WindowManager.LayoutParams(
            1,
            1,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            x = 0
            y = 0
            alpha = 0.8f
        }
    }

    // ---------- 视图 ----------

    private fun buildRoot(): FrameLayout {
        val container = FrameLayout(this).apply {
            // 根容器也接一次点击：任何没被子控件消费的可见区域都回到应用，
            // 避免卡片边缘/内边距看起来能点、实际是死区。
            setOnClickListener { openApp() }
        }
        container.addView(buildCard())
        container.addView(buildMini())
        container.addView(buildEdgeBar())
        setMode(Mode.CARD, reposition = false)
        return container
    }

    /**
     * 完整卡片：只回答一件事——当前这条视频看到哪了。
     *
     * 刻意不画任务点完成率（旧版那个环形总进度），也不显示任务点名称：
     * 两者都是队列层面的信息，而用户瞄一眼悬浮窗，想要的只是「还要多久」。
     */
    private fun buildCard(): View {
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(14), dp(12), dp(14), dp(12))
            background = GradientDrawable().apply {
                cornerRadius = dp(22).toFloat()
                setColor(COLOR_CARD)
                setStroke(dp(1), COLOR_LINE_STRONG)
            }
            // 固定尺寸：卡片外形不随内容变化，只有内部对话流滚动
            layoutParams = FrameLayout.LayoutParams(dp(288), dp(402))
            // 卡片本体（空白、进度线、脚注空白）也可点：不再出现「看着在卡片里但没反应」
            setOnClickListener { openApp() }
        }

        // 顶部条（设计稿 .card-top）：脉冲点 + 类型 + 「·」+ 当前对象 + 已答/总数
        val head = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val dot = View(this).apply {
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(COLOR_JADE)
            }
            layoutParams = LinearLayout.LayoutParams(dp(7), dp(7)).apply {
                marginEnd = dp(8)
            }
        }
        val title = TextView(this).apply {
            text = "自动刷课"
            setTextColor(COLOR_TEXT)
            typeface = android.graphics.Typeface.create(
                android.graphics.Typeface.SERIF,
                android.graphics.Typeface.BOLD,
            )
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
            letterSpacing = 0.14f
        }
        headTitle = title
        val sep = TextView(this).apply {
            text = "·"
            setTextColor(0x4D2E7D5F)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            setPadding(dp(7), 0, dp(7), 0)
        }
        headSep = sep
        // 当前对象（课程名 / 题面）：定宽卡片里超长一律截断，卡片宽度不跟着抖
        val name = TextView(this).apply {
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            letterSpacing = 0.10f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        headName = name
        val spacer = View(this).apply {
            layoutParams = LinearLayout.LayoutParams(0, 0, 1f)
        }
        // 右上角「已答 / 总数」：数字是主角，总数退成灰
        val pct = TextView(this).apply {
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            letterSpacing = 0.04f
            setPadding(dp(4), 0, dp(2), 0)
        }
        pctText = pct
        head.addView(dot)
        head.addView(title)
        head.addView(sep)
        head.addView(name)
        head.addView(spacer)
        head.addView(pct)
        // 头部就是拖动把手。收起改到底部的「缩小」按钮，头部不再放第二个入口。
        //
        // 为什么不挂在 title/dot 上：子 View 会先消费触摸，父 View 的 OnTouchListener 才轮到；
        // 挂在 head 本身，空白处、标题和百分比区域都能拖，又不会抢子按钮的点击。
        head.setOnTouchListener(dragListener())
        head.setOnClickListener { openApp() }

        // 停止：底部动作行里的一枚文字按钮。朱砂只出现在这里，
        // 常驻浮层不做整块红底，避免持续制造紧张感。
        val stop = TextView(this).apply {
            text = "停止"
            setTextColor(COLOR_CINNABAR)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            letterSpacing = 0.22f
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            minHeight = dp(44)
            layoutParams = LinearLayout.LayoutParams(0, dp(44), 1f)
            setOnClickListener { requestStop() }
        }
        stopBtn = stop

        // 提交：只在「有题目手机端做不完」时出现，点一下才真正交卷
        val submit = TextView(this).apply {
            text = "交"
            setTextColor(COLOR_JADE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 9f)
            gravity = Gravity.CENTER
            background = GradientDrawable().apply {
                cornerRadius = dp(8).toFloat()
                setColor(COLOR_SUBMIT_BG)
                setStroke(dp(1), COLOR_SUBMIT_LINE)
            }
            minWidth = dp(40)
            minHeight = dp(32)
            isClickable = true
            isFocusable = true
            setPadding(dp(2), 0, dp(2), 0)
            layoutParams = LinearLayout.LayoutParams(dp(40), dp(32)).apply {
                marginStart = dp(8)
            }
            visibility = View.GONE
            setOnClickListener { requestSubmit() }
        }
        submitBtn = submit

        // 本段进度：1dp 发丝线。进度是配角，不再配粗条和大数字
        val bar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progress = 0
            // ProgressBar 有主题自带的最小高度，不显式压下去这条会变成 4dp 以上
            minimumHeight = dp(1)
            progressDrawable = LayerDrawable(
                arrayOf(
                    GradientDrawable().apply {
                        cornerRadius = dp(1).toFloat()
                        setColor(COLOR_TRACK)
                    },
                    ClipDrawable(
                        GradientDrawable().apply {
                            cornerRadius = dp(1).toFloat()
                            setColor(COLOR_JADE)
                        },
                        Gravity.LEFT,
                        ClipDrawable.HORIZONTAL,
                    ),
                ),
            )
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                dp(1),
            ).apply { topMargin = dp(9) }
        }
        barView = bar

        // 脚注：左边是本轮进度，右边是队列摘要，停止按钮收在这一行最右
        val foot = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) }
        }
        val footLabel = TextView(this).apply {
            text = "本段进度"
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f)
            letterSpacing = 0.14f
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        val footValue = TextView(this).apply {
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            maxWidth = dp(72)
        }
        footLeft = footLabel
        footRight = footValue
        foot.addView(footLabel)
        foot.addView(footValue)
        foot.addView(submit)

        // ---- 刷课形态：大字播报 ----
        // 主视觉是「现在在做什么」，14sp 独占一行；进度已经缩到顶栏与发丝线里。
        val lead = TextView(this).apply {
            setTextColor(COLOR_TEXT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            setLineSpacing(dp(2).toFloat(), 1f)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(9) }
            setOnClickListener { openApp() }
        }
        val leadSubView = TextView(this).apply {
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
            setLineSpacing(dp(1).toFloat(), 1f)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(3) }
        }
        val history = TextView(this).apply {
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(6) }
        }
        leadText = lead
        leadSub = leadSubView
        historyText = history

        // ---- 刷题形态：竖轴播报 ----
        // 行数固定 5：每秒重排时只改文字/颜色，不增删 View，避免布局抖动。
        //
        // 竖线画在容器背景上，而不是塞一个高 MATCH_PARENT 的 1dp 子 View：
        // 外层高度是 WRAP_CONTENT，测量时 MATCH_PARENT 会取到窗口可用的最大高度
        // （整屏），卡片会被直接撑到屏幕底部——这就是「答题时向下无限拉长」。
        // 动作签（设计稿 .act）：一行小胶囊，最新一条加粗提亮。
        // 不再画竖轴与节点——设计稿里动作是「签」，不是时间轴。
        val axisRowsLayout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        repeat(AXIS_MAX_ROWS) { index ->
            val node = View(this).apply {
                layoutParams = LinearLayout.LayoutParams(0, 0)
                visibility = View.GONE
            }
            val text = TextView(this).apply {
                setTextColor(COLOR_DIM)
                setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
                letterSpacing = 0.06f
                maxLines = 1
                ellipsize = TextUtils.TruncateAt.END
                setPadding(dp(9), dp(4), dp(9), dp(4))
                background = GradientDrawable().apply {
                    cornerRadius = dp(999).toFloat()
                    setColor(0x8CFFFFFF.toInt())
                    setStroke(dp(1), 0x172E7D5F.toInt())
                }
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                )
                visibility = View.GONE
            }
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply { if (index > 0) topMargin = dp(6) }
                addView(node)
                addView(text)
            }
            axisRows.add(node to text)
            axisRowsLayout.addView(row)
        }
        val axis = LinearLayout(this).apply {
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(9) }
            addView(axisRowsLayout)
        }
        axisWrap = axis
        axisList = axisRowsLayout

        // ---- 答题形态：来源行 + 流式正文 ----
        // 这段字只来自做题智能体；主控只做取题、分批、回填，不产出正文。
        val agent = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply { topMargin = dp(8) }
        }
        val badge = TextView(this).apply {
            text = "答"
            setTextColor(0xFFF7FBF8.toInt())
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 9f)
            gravity = Gravity.CENTER
            background = GradientDrawable().apply {
                cornerRadius = dp(4).toFloat()
                setColor(COLOR_JADE)
            }
            layoutParams = LinearLayout.LayoutParams(dp(16), dp(16)).apply { marginEnd = dp(6) }
        }
        val agentName = TextView(this).apply {
            text = "做题智能体"
            setTextColor(COLOR_JADE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
            letterSpacing = 0.12f
            setPadding(dp(6), dp(2), dp(7), dp(2))
            background = GradientDrawable().apply {
                cornerRadius = dp(6).toFloat()
                setColor(COLOR_JADE_WASH)
                setStroke(dp(1), COLOR_LINE_STRONG)
            }
        }
        val agentSpacer = View(this).apply {
            layoutParams = LinearLayout.LayoutParams(0, 0, 1f)
        }
        val agentMeta = TextView(this).apply {
            text = "流式输出"
            setTextColor(COLOR_FAINT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f)
            letterSpacing = 0.10f
        }
        // 元信息前的小圆点：呼吸闪烁，与设计稿的 .agent-meta::before 同构
        val metaDot = View(this).apply {
            layoutParams = LinearLayout.LayoutParams(dp(4), dp(4)).apply { marginEnd = dp(4) }
            background = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(COLOR_JADE_BRIGHT)
            }
        }
        ObjectAnimator.ofFloat(metaDot, View.ALPHA, 1f, 0.15f).apply {
            duration = 800
            repeatCount = ObjectAnimator.INFINITE
            repeatMode = ObjectAnimator.REVERSE
            start()
        }
        agent.addView(badge)
        agent.addView(agentName)
        agent.addView(agentSpacer)
        agent.addView(metaDot)
        agent.addView(agentMeta)
        this.agentMeta = agentMeta
        agentRow = agent

        // ---- 流式对话区（transcript）：ScrollView + 块列表 + 顶部渐隐 + 浮签 ----
        // 1:1 复刻设计稿：正文段落与工具签在固定高度里往下长，
        // 历史全部保留、可向上翻阅；停在底部时自动贴底跟随，
        // 翻走后右下角浮出「回到最新」。左侧一条发丝线，正文从线上生长。
        val topFade = View(this).apply {
            visibility = View.GONE
            background = GradientDrawable().apply {
                orientation = GradientDrawable.Orientation.TOP_BOTTOM
                colors = intArrayOf(0xFFF9FCF5.toInt(), 0x00F9FCF5)
            }
        }
        streamTopFade = topFade
        val jump = TextView(this).apply {
            text = "↓ 回到最新"
            setTextColor(COLOR_JADE_DEEP)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f)
            letterSpacing = 0.12f
            setPadding(dp(10), dp(5), dp(10), dp(5))
            background = GradientDrawable().apply {
                cornerRadius = dp(999).toFloat()
                setColor(0xEBFDFEFA.toInt())
                setStroke(dp(1), COLOR_LINE_STRONG)
            }
            elevation = dp(4).toFloat()
            visibility = View.GONE
            setOnClickListener {
                streamStick = true
                streamScroll?.smoothScrollTo(0, (streamList?.height ?: 0))
                visibility = View.GONE
            }
        }
        jumpChip = jump
        val list = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(13), dp(2), dp(8), dp(6))
        }
        streamList = list
        val scroll = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            // 位置感知：不在底部就暂停贴底跟随并浮出浮签；不在顶时显示渐隐提示
            setOnScrollChangeListener { _, _, scrollY, _, _ ->
                val inner = streamList ?: return@setOnScrollChangeListener
                // apply 块里不能引用还在初始化的局部变量 scroll，直接用 receiver 的属性
                val page = height - paddingTop - paddingBottom
                val canScroll = inner.height > page + dp(2)
                val atBottom = scrollY + page >= inner.height - dp(14)
                streamStick = !canScroll || atBottom
                jump.visibility = if (canScroll && !atBottom) View.VISIBLE else View.GONE
                topFade.visibility =
                    if (canScroll && scrollY > dp(4)) View.VISIBLE else View.GONE
            }
        }
        scroll.addView(
            list,
            ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ),
        )
        streamScroll = scroll
        val frame = FrameLayout(this)
        frame.addView(
            scroll,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )
        frame.addView(
            topFade,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                dp(24),
                Gravity.TOP,
            ),
        )
        frame.addView(
            jump,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.END,
            ).apply {
                marginEnd = dp(8)
                bottomMargin = dp(8)
            },
        )
        val wrap = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            visibility = View.GONE
            setOnClickListener { openApp() }
            // 0dp + weight=1：卡片固定高度，对话流吃掉所有剩余空间
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            ).apply { topMargin = dp(10) }
        }
        // 发丝线与正文区同高：容器已经是 weight 撑开的确定高度，
        // 子项一律 MATCH_PARENT，不再写死 dp(172)
        val hairline = View(this).apply {
            setBackgroundColor(COLOR_LINE_STRONG)
            layoutParams = LinearLayout.LayoutParams(dp(1), ViewGroup.LayoutParams.MATCH_PARENT)
        }
        wrap.addView(hairline)
        wrap.addView(
            frame,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f),
        )
        streamWrap = wrap

        // 底部动作：缩小 / 停止，等宽两枚，中间一条发丝线
        val actionDivider = View(this).apply {
            setBackgroundColor(COLOR_LINE_STRONG)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                dp(1),
            ).apply { topMargin = dp(10) }
        }
        val actions = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        val foldBtn = TextView(this).apply {
            text = "缩小"
            setTextColor(COLOR_JADE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            letterSpacing = 0.22f
            gravity = Gravity.CENTER
            isClickable = true
            isFocusable = true
            minHeight = dp(44)
            layoutParams = LinearLayout.LayoutParams(0, dp(44), 1f)
            setOnClickListener { setMode(Mode.MINI) }
        }
        val vline = View(this).apply {
            setBackgroundColor(COLOR_LINE_STRONG)
            layoutParams = LinearLayout.LayoutParams(dp(1), dp(18))
        }
        actions.addView(foldBtn)
        actions.addView(vline)
        actions.addView(stop)

        // 停止印章（设计稿 .stamp）：只在「不再推进」时落一枚朱砂小印
        val stamp = TextView(this).apply {
            text = "已停止"
            setTextColor(COLOR_CINNABAR)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f)
            letterSpacing = 0.26f
            setTypeface(typeface, android.graphics.Typeface.BOLD)
            setPadding(dp(9), dp(4), dp(9), dp(4))
            background = GradientDrawable().apply {
                cornerRadius = dp(4).toFloat()
                setColor(0xB8FDFEFA.toInt())
                setStroke(dp(1), COLOR_CINNABAR)
            }
            rotation = -7f
            visibility = View.GONE
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                gravity = Gravity.END
                topMargin = dp(8)
                marginEnd = dp(4)
            }
        }
        stampView = stamp

        card.addView(head)
        card.addView(bar)
        card.addView(lead)
        card.addView(leadSubView)
        card.addView(history)
        card.addView(axis)
        card.addView(agent)
        card.addView(wrap)
        card.addView(stamp)
        card.addView(foot)
        card.addView(actionDivider)
        card.addView(actions)

        startPulse(dot)
        cardView = card
        return card
    }

    /**
     * 胶囊：18dp 细环 + 本段已看时长。
     *
     * 环只表达「这一段」的完成比例，不是队列总进度；数字与卡片上的主数字同源，
     * 所以两种形态切换时不会出现两个对不上的数值。
     */
    private fun buildMini(): View {
        val mini = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(9), dp(8), dp(15), dp(8))
            background = GradientDrawable().apply {
                cornerRadius = dp(999).toFloat()
                setColor(COLOR_CARD)
                setStroke(dp(1), COLOR_LINE_STRONG)
            }
            elevation = dp(8).toFloat()
            setOnClickListener { setMode(Mode.CARD) }
            setOnTouchListener(dragListener())
        }
        val ring = RingView(this, compact = true)
        ring.layoutParams = LinearLayout.LayoutParams(dp(24), dp(24)).apply {
            marginEnd = dp(9)
        }
        miniRing = ring
        val text = TextView(this).apply {
            text = "刷课"
            setTextColor(COLOR_TEXT)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            letterSpacing = 0.04f
        }
        miniText = text
        mini.addView(ring)
        mini.addView(text)
        miniView = mini
        return mini
    }

    /**
     * 贴边细条：宽 10dp、高 110dp。
     *
     * 宽度就是触摸热区，再细就点不中了；10dp 贴着边放，既不会挡住内容，
     * 也不容易和系统的边缘手势抢——点一下还原成卡片，拖走就离开边缘。
     */
    private fun buildEdgeBar(): View {
        val bar = EdgeBarView(this)
        bar.layoutParams = FrameLayout.LayoutParams(dp(10), dp(110))
        bar.setOnClickListener { setMode(Mode.CARD) }
        bar.setOnTouchListener(dragListener())
        edgeView = bar
        return bar
    }

    private fun startPulse(dot: View) {
        pulse?.cancel()
        pulse = ObjectAnimator.ofPropertyValuesHolder(
            dot,
            PropertyValuesHolder.ofFloat(View.ALPHA, 0.4f, 1f),
            PropertyValuesHolder.ofFloat(View.SCALE_X, 0.82f, 1f),
            PropertyValuesHolder.ofFloat(View.SCALE_Y, 0.82f, 1f),
        ).apply {
            duration = 950
            repeatCount = ObjectAnimator.INFINITE
            repeatMode = ObjectAnimator.REVERSE
            start()
        }
    }

    /**
     * 切形态。
     *
     * 三种视图都挂在同一个 `WRAP_CONTENT` 窗口里，靠可见性切换大小——
     * 这样不需要为每种形态重建窗口，也就不会出现「换形态时窗口闪一下」。
     */
    private fun setMode(next: Mode, reposition: Boolean = true) {
        // 先记下「是不是刚从贴边细条展开」：下面的重置会把 edgeSide 清掉，
        // 展开时的贴边对齐就靠这个快照。
        val fromEdge = if (next == Mode.CARD) edgeSide else 0
        cardView?.visibility = if (next == Mode.CARD) View.VISIBLE else View.GONE
        miniView?.visibility = if (next == Mode.MINI) View.VISIBLE else View.GONE
        edgeView?.visibility = if (next == Mode.EDGE) View.VISIBLE else View.GONE
        if (next != Mode.EDGE) edgeSide = 0
        val rootView = root ?: return
        val layout = params ?: return
        windowManager.updateViewLayout(rootView, layout)
        if (!reposition) return
        // 三种形态宽度差别很大（240dp / 胶囊 / 10dp），换完必须重新量一次再摆位置，
        // 否则从细条展开的卡片会有一半留在屏幕外
        rootView.post {
            val screenW = resources.displayMetrics.widthPixels
            val screenH = resources.displayMetrics.heightPixels
            val w = rootView.width
            val h = rootView.height
            layout.x = if (fromEdge < 0) {
                dp(4)
            } else if (fromEdge > 0) {
                (screenW - w - dp(4)).coerceAtLeast(0)
            } else {
                layout.x.coerceIn(0, (screenW - w).coerceAtLeast(0))
            }
            layout.y = layout.y.coerceIn(0, (screenH - h).coerceAtLeast(0))
            runCatching { windowManager.updateViewLayout(rootView, layout) }
        }
    }

    /**
     * 拖动：按下记起点，移动改坐标，松手时判断是否要吸附到边缘。
     *
     * 没拖动（位移小于 6dp）时转成一次点击事件：触摸被这个 listener 消费掉后，
     * `OnClickListener` 不会自己触发，必须显式 `performClick()`。
     */
    private fun dragListener(): View.OnTouchListener {
        var downRawX = 0f
        var downRawY = 0f
        var startX = 0
        var startY = 0
        var moved = false
        return View.OnTouchListener { view, event ->
            val layout = params ?: return@OnTouchListener false
            val rootView = root ?: return@OnTouchListener false
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    downRawX = event.rawX
                    downRawY = event.rawY
                    startX = layout.x
                    startY = layout.y
                    moved = false
                    true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downRawX
                    val dy = event.rawY - downRawY
                    if (!moved && (Math.abs(dx) > dp(6) || Math.abs(dy) > dp(6))) moved = true
                    if (moved) {
                        layout.x = startX + dx.toInt()
                        layout.y = startY + dy.toInt()
                        runCatching { windowManager.updateViewLayout(rootView, layout) }
                    }
                    true
                }
                MotionEvent.ACTION_UP -> {
                    if (!moved) {
                        view.performClick()
                    } else {
                        settle(layout)
                    }
                    true
                }
                MotionEvent.ACTION_CANCEL -> {
                    if (moved) settle(layout)
                    true
                }
                else -> true
            }
        }
    }

    /** 松手后：靠边就吸附成细条，否则把窗口夹回屏幕内 */
    private fun settle(layout: WindowManager.LayoutParams) {
        val rootView = root ?: return
        val screenW = resources.displayMetrics.widthPixels
        val screenH = resources.displayMetrics.heightPixels
        val w = rootView.width
        val h = rootView.height
        layout.y = layout.y.coerceIn(0, (screenH - h).coerceAtLeast(0))

        val edge = dp(EDGE_DP)
        val side = when {
            layout.x <= edge -> -1
            layout.x + w >= screenW - edge -> 1
            else -> 0
        }
        if (side == 0) {
            layout.x = layout.x.coerceIn(0, (screenW - w).coerceAtLeast(0))
            runCatching { windowManager.updateViewLayout(rootView, layout) }
            return
        }
        edgeSide = side
        setMode(Mode.EDGE, reposition = false)
        rootView.post {
            val barW = rootView.width
            layout.x = if (side < 0) 0 else (screenW - barW)
            layout.y = layout.y.coerceIn(0, (screenH - rootView.height).coerceAtLeast(0))
            runCatching { windowManager.updateViewLayout(rootView, layout) }
        }
    }

    private fun openApp() {
        if (stopping) return
        val intent = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        startActivity(intent)
    }

    /**
     * 悬浮窗「停止」。
     *
     * 与 UI 上的停止按钮语义一致：先给 Rust 一个很短的收尾窗口（写断点、队列置停止），
     * 然后无论它有没有响应，都走 [StopController.hardStop] 真正结束后台。
     *
     * 不能只落 STOP_FILE 等 Rust 收尾：worker 可能正卡在一次模型请求或工具调用里，
     * 用户点了停止却几分钟没反应，正是这次要解决的问题。
     */
    private fun requestStop() {
        if (stopping) return
        runCatching { File(filesDir, STOP_FILE).createNewFile() }
        footLeft?.text = "正在停止…"
        footRight?.text = ""
        main.postDelayed(
            { StopController.hardStop("悬浮窗停止") },
            STOP_GRACE_MS,
        )
    }

    /**
     * 悬浮窗「提交」：有跳过题时队列停在收口处等这一步。
     *
     * 只落标志文件，不直接交卷：交卷要用 Rust 侧的会话与页面数据，
     * 按钮这边除了一个文件什么都不该碰。队列处理完会把 skipped 归零，
     * 下一帧按钮自己收起，用户能看到「已提交」的结果。
     */
    private fun requestSubmit() {
        if (stopping) return
        runCatching { File(filesDir, SUBMIT_FILE).createNewFile() }
        submitBtn?.isEnabled = false
        submitBtn?.text = "…"
        footLeft?.text = "已点提交，正在交卷"
    }

    private fun buildNotification(
        text: String = "点击返回应用，可在悬浮窗上停止",
    ): Notification {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_ID,
                "刷课助手",
                NotificationManager.IMPORTANCE_LOW,
            ).apply { description = "刷课期间常驻前台并显示进度悬浮窗" },
        )

        val contentIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            },
            PendingIntent.FLAG_IMMUTABLE,
        )

        val answering = currentMode == "answer" || currentMode == "homework"
        return Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_qingqian)
            .setContentTitle(if (answering) "青签正在答题" else "青签正在刷课")
            .setContentText(text)
            .setContentIntent(contentIntent)
            .setOngoing(true)
            .build()
    }

    // ---------- 自绘控件 ----------

    /**
     * 环形完成度：外圈轨道 + 玉色弧（+ 非紧凑模式下挖空内圈与百分比文字）。
     *
     * 卡片上不再有总进度环，这个控件只服务胶囊：`compact` 时细描边、无文字，
     * 18dp 也能看清弧长。
     */
    private class RingView(context: Context, private val compact: Boolean = false) : View(context) {
        private val density = context.resources.displayMetrics.density
        private var percentValue = 0

        var percent: Int
            get() = percentValue
            set(value) {
                percentValue = value.coerceIn(0, 100)
                invalidate()
            }

        private val strokeDp = if (compact) 1.6f else 4f

        private val trackPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0x1F2E7D5F
            style = Paint.Style.STROKE
            strokeWidth = dp(strokeDp)
        }
        private val arcPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xFF2E7D5F.toInt()
            style = Paint.Style.STROKE
            strokeWidth = dp(strokeDp)
        }
        private val innerPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xFFFBFCF8.toInt()
            style = Paint.Style.FILL
        }
        private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xFF1B2A22.toInt()
            textSize = dp(10.5f)
            textAlign = Paint.Align.CENTER
        }

        private fun dp(v: Float) = v * density

        override fun onDraw(canvas: Canvas) {
            super.onDraw(canvas)
            val w = width.toFloat()
            val h = height.toFloat()
            val half = trackPaint.strokeWidth / 2f
            val rect = RectF(half, half, w - half, h - half)
            canvas.drawArc(rect, 0f, 360f, false, trackPaint)
            canvas.drawArc(rect, -90f, 360f * percentValue / 100f, false, arcPaint)
            if (compact) return
            canvas.drawCircle(w / 2f, h / 2f, (w / 2f) - dp(4f), innerPaint)
            val baseline = h / 2f - (textPaint.descent() + textPaint.ascent()) / 2f
            canvas.drawText("$percentValue%", w / 2f, baseline, textPaint)
        }
    }

    /** 贴边细条：整条圆角底 + 自下而上的玉色进度填充 */
    private class EdgeBarView(context: Context) : View(context) {
        private val density = context.resources.displayMetrics.density
        private var percentValue = 0
        private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xFF2E7D5F.toInt()
        }

        var percent: Int
            get() = percentValue
            set(value) {
                percentValue = value.coerceIn(0, 100)
                invalidate()
            }

        private fun dp(v: Float) = v * density

        override fun onDraw(canvas: Canvas) {
            super.onDraw(canvas)
            val w = width.toFloat()
            val h = height.toFloat()
            val radius = dp(5f)
            val path = Path().apply {
                addRoundRect(RectF(0f, 0f, w, h), radius, radius, Path.Direction.CW)
            }
            canvas.save()
            canvas.clipPath(path)
            canvas.drawColor(0xFFFBFCF8.toInt())
            val fillH = h * percentValue / 100f
            canvas.drawRect(0f, h - fillH, w, h, fillPaint)
            canvas.restore()
        }
    }
}
