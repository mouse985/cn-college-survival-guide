package com.qingqian.mocklocation

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.location.Location
import android.location.LocationListener
import android.location.LocationManager
import android.location.provider.ProviderProperties
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat

/**
 * 前台服务：持续向 GPS + network 两个 provider 注入坐标。
 *
 * 关键设计：
 * 1. 注入循环跑在独立 HandlerThread，不占主线程——主线程被 WebView 或
 *    系统调用阻塞时注入不能跟着停（早期版本挂主线程导致推送中途静默死亡）。
 * 2. 「是否在注入」只认服务实例本身（instance != null），不认插件手工维护的布尔量：
 *    布尔量能被 stop 命令提前改写，服务却还活着，就会造成
 *    「前端开关已关、后台还在注入」的状态不一致。
 * 3. provider 注册幂等——切换注入源会二次 start，同名 test provider 重复
 *    addTestProvider 会抛 IllegalArgumentException。
 * 4. 推送失败不静默：记录 lastError，经 status 命令回传前端展示。
 */
class MockLocationService : Service() {

    companion object {
        private const val TAG = "MockLocationService"
        /** 启动 Intent 携带的批次号，见 session 字段 */
        const val EXTRA_SESSION = "session"
        /** 校园跑折线：DoubleArray [lat,lng,lat,lng,...]，WGS84 */
        const val EXTRA_ROUTE_POINTS = "route_points"
        /** 校园跑速度定义域下界（m/s） */
        const val EXTRA_MIN_SPEED = "min_speed"
        /** 校园跑速度定义域上界（m/s） */
        const val EXTRA_MAX_SPEED = "max_speed"
        /**
         * 闹钟复活用的启动 action。
         *
         * 它不带 EXTRA_SESSION：语义是「进程被系统回收了，请按持久化快照继续」，
         * 与用户点「开始」产生的批次无关，因此必须绕过批次校验。
         */
        const val ACTION_RESUME = "com.qingqian.mocklocation.action.RESUME"
        /** 进度落盘节流：每 3 秒一次，进程被回收最多丢 3 秒里程 */
        private const val PERSIST_INTERVAL_MS = 3_000L
        /** 速度平滑的时间常数（秒）：v 按指数曲线逼近目标值，越大越「肉」 */
        private const val SPEED_TAU_SECONDS = 1.2
        /** 目标速度的重抽间隔：每 2~4 秒在定义域内随机换一次目标 */
        private const val SPEED_RESAMPLE_BASE_MS = 2_000L
        private const val SPEED_RESAMPLE_SPREAD_MS = 2_000
        private const val CHANNEL_ID = "mock_location"
        private const val NOTIFICATION_ID = 1
        /**
         * 实际推送节拍：100ms。
         *
         * mock provider 只在 setTestProviderLocation 的瞬间把坐标分发给当前监听者，
         * 不会给新注册的监听者重放上一次坐标。学习通内嵌的百度定位 SDK 每次只注册
         * 约 90~250ms 的 passive+gps 短请求，1Hz 推送会大量落空，SDK 随即回退到
         * Wi-Fi/基站定位（真实位置）。10Hz 保证每个短窗口内都有新鲜 fix。
         */
        private const val PUSH_INTERVAL_MS = 100L
        /** 心跳按 30 秒打一次：100ms 一拍 × 300 拍 */
        private const val HEARTBEAT_TICKS = 300

        /**
         * 撤销 provider 后等真实定位的最长时间。
         *
         * 这个窗口只用来给系统 GNSS 一次重新定位的机会，超时就明确记失败；
         * 注入本身不会因此延长——停止流程不等它。
         */
        private const val REAL_FIX_TIMEOUT_MS = 10_000L
        /**
         * 需要接管的 provider。
         *
         * gps / network 只是「数据源」；现代应用（学习通、地图、微信小程序）
         * 实际读的是 fused。fused 由独立进程 com.android.location.fused 融合
         * GNSS 与网络原始数据，不会把 gps/network 的 test provider 结果当成自己的
         * 输入，所以只 mock 这两个 provider 时目标应用仍能拿到真实坐标。
         * 必须把 fused 本身也注册为 test provider，才能让 fused 直接返回假坐标。
         *
         * 本项目 minSdk 已抬到 31（Android 12），FUSED_PROVIDER 一定存在，
         * 不再做运行时版本判断。
         */
        private val PROVIDERS: List<String> = listOf(
            LocationManager.GPS_PROVIDER,
            LocationManager.NETWORK_PROVIDER,
            LocationManager.FUSED_PROVIDER,
        )

        /**
         * 当前存活的服务实例，null = 没有服务在跑。
         *
         * 这是「注入是否在运行」的唯一真相。以前用一个手工维护的 @Volatile running
         * 布尔量，它和真实 Service 生命周期是两条独立时间线：stop 命令先把它改成
         * false，服务却还没收到销毁，前端就以为关掉了，而后台仍在 10Hz 写 provider。
         */
        @Volatile private var instance: MockLocationService? = null

        /** 注入是否真的在运行：只认服务实例，不认任何手写标志位 */
        val isRunning: Boolean get() = instance != null

        /** 收到「停止」后立刻置位：注入线程下一次 tick 直接跳过，不再写 provider */
        @Volatile var stopping = false
        @Volatile var lat = 0.0
        @Volatile var lng = 0.0
        /** 推送循环最近一次异常（null = 正常）；前端据此提示 */
        @Volatile var lastError: String? = null
        /**
         * 保活链路（闹钟排期 / 后台复活）的失败原因。
         *
         * 不复用 lastError：pushLocation 成功一次就会把 lastError 置回 null，
         * 闹钟错误会在 100ms 内被抹掉，用户永远看不到。
         * routeStatus 把它与 lastError 合并后回传。
         */
        @Volatile var alarmError: String? = null

        /**
         * 路由模式（校园跑）：true 时坐标由折线推进算出，false 时沿用静态坐标。
         * 同一时间只跑一种模式——服务本身还是那个 10Hz 注入服务。
         */
        @Volatile var routeActive = false
        /** 暂停：不推进里程，但继续推送同一坐标，避免目标 App 回退真实定位 */
        @Volatile var routePaused = false
        /** 圈内已跑里程（米） */
        @Volatile var routeTraveled = 0.0
        /** 折线总长（米） */
        @Volatile var routeTotal = 0.0
        /** 已完成的整圈数 */
        @Volatile var routeLap = 0
        /** 当前瞬时速度（m/s），暂停时为 0 */
        @Volatile var routeSpeed = 0.0
        /** 当前航向（度） */
        @Volatile var routeBearing = 0.0
        /** 速度定义域（m/s） */
        @Volatile var routeMinSpeed = 0.0
        @Volatile var routeMaxSpeed = 0.0

        /**
         * 暂停推进。
         * 返回 false 表示当前没有在跑校园跑路线，调用方据此直接报错，不做静默兜底。
         */
        fun pauseRoute(): Boolean {
            val svc = instance ?: return false
            if (!routeActive) return false
            routePaused = true
            routeSpeed = 0.0
            // 暂停是用户可见的状态切换，不能等 3 秒节流：进程此刻被杀，
            // 复活后必须仍然是「暂停」，而不是继续跑
            svc.persistProgress()
            return true
        }

        /**
         * 继续推进。
         * 重置计时基准：否则暂停的那几分钟会被当成一次 tick 的时间差，
         * 一恢复就瞬移到路线前面去。
         */
        fun resumeRoute(): Boolean {
            val svc = instance ?: return false
            if (!routeActive) return false
            routePaused = false
            svc.resetRouteClock()
            svc.persistProgress()
            return true
        }

        /**
         * 启动批次号：每次「开始」和「停止」都 +1，启动 Intent 里带上启动时的批次。
         *
         * onStartCommand 拿到 Intent 时若批次已经落后，说明这条启动请求发出之后
         * 用户点过停止（stop() 会立刻 +1），而 startForegroundService 的
         * onCreate / onStartCommand 还在主线程消息队列里排队。这一次必须直接
         * stopSelf —— 否则它会把 stopping 重置回 false、重新注册 provider 并开
         * tick，于是前端开关关着、后台却在注入。
         */
        @Volatile private var session = 0L

        /** 开一个新批次，返回本次启动应携带的批次号（synchronized 保证并发 start 不撞号） */
        @Synchronized
        fun newSession(): Long {
            session += 1
            return session
        }

        /** 等 stopService 真正执行完 onDestroy 后再回调的等待者 */
        private val stopWaiters = mutableListOf<() -> Unit>()

        /**
         * 本次收尾（撤销 test provider）的失败原因，null = 干净。
         *
         * 撤销失败意味着系统定位还停在假坐标上，绝不能只写日志：
         * stop 命令据此 reject，把具体 provider 与异常抛给前端。
         */
        @Volatile private var teardownError: String? = null

        /** 取出并清空本次收尾的失败原因（null = 全部撤销成功） */
        fun takeTeardownError(): String? {
            val err = teardownError
            teardownError = null
            return err
        }

        /**
         * 停止注入服务，并在「系统定位已经恢复」之后才回调。
         *
         * 顺序是刻意固定的，任何一步提前都会让用户看到「已关闭」而系统仍是假坐标：
         * 1. stopping + 推进 session：注入线程立刻停写，排队的旧启动 Intent 全部作废；
         * 2. stopService：服务实例存在时 onDestroy 必然到达；
         * 3. onDestroy 里逐 provider 撤销 test provider（每个调用独立 try）；
         * 4. 回调里做兜底撤销（服务本来没跑时只有这里能清）+ 拉回真实定位；
         * 5. 最后才执行 onStopped —— 前端拿到 resolve 时覆盖已经撤销。
         *
         * 用 stopService 而不是往服务里发自定义 action：
         * - stopService 是系统级生命周期指令，不受 Android 8+ 后台启动限制；
         * - 它是无条件执行的，不会因为静态状态与服务实例脱节而漏停；
         * - 服务实例存在时 onDestroy 必然随之到达，回调时机就是「真的停了」。
         *
         * 以前插件在 stop() 之后同步又调一次 revokeProviders，会和服务 onDestroy
         * 抢着操作同一批 provider：谁先谁后不确定，后到的那次 removeTestProvider
         * 必然抛异常并被吞掉，清没清干净完全靠时序运气。
         */
        fun stop(context: Context, onStopped: () -> Unit) {
            // 回调可能会在服务销毁后才执行，这里只保留 Application 上下文，
            // 避免静态 waiter 列表里长期拎着 Activity
            val app = context.applicationContext
            // 先销会话、撤闹钟，再停服务：闹钟若在 stopService 之后才触发，
            // 会读到 enabled=false 自己退出，不会把已经停掉的服务又拉起来
            MockSessionStore.clear(app)
            MockAlarm.cancel(app)
            alarmError = null
            // 先把注入线程挡住：服务销毁是异步的，等它会让「关闭」到「恢复」之间
            // 还有一段假坐标窗口
            stopping = true
            // 推进批次：让所有还在排队的旧启动 Intent 失效
            newSession()
            teardownError = null
            if (instance == null) {
                // 本进程从未创建过服务实例，不会再有 onDestroy：调用 stopService 取消
                // 可能还在排队的启动请求（它的批次已过期，onStartCommand 会直接 stopSelf），
                // 然后自己完成兜底撤销，不留悬挂的 Promise
                app.stopService(Intent(app, MockLocationService::class.java))
                revokeProviders(app.getSystemService(Context.LOCATION_SERVICE) as LocationManager)
                onStopped()
                return
            }
            synchronized(stopWaiters) {
                stopWaiters += onStopped
            }
            app.stopService(Intent(app, MockLocationService::class.java))
        }

        /** 服务实例销毁后唤醒所有等待 stop 的调用方 */
        internal fun fireStopped() {
            val waiters = synchronized(stopWaiters) {
                val copy = stopWaiters.toList()
                stopWaiters.clear()
                copy
            }
            waiters.forEach { it() }
        }

        /**
         * 清理本应用残留的 test provider。
         *
         * 进程被系统杀掉 / 被用户上滑清理时 onDestroy 不会执行，但系统**不会**
         * 自动撤销 mock provider 覆盖，gps/network 会一直停留在上一次注入的坐标
         * （表现为整个系统连同本 App 自己都拿到旧坐标）。所以每个入口先清一次。
         *
         * 若当前是系统真实 provider（没有残留覆盖），removeTestProvider 会抛
         * IllegalArgumentException；若本应用还没被选为「模拟位置应用」，系统会抛
         * SecurityException（华为/联想等 ROM 上必现）。两种情况都说明没有需要
         * 撤销的覆盖，必须吞掉，否则 App 启动即崩溃。
         */
        fun cleanupStaleProviders(lm: LocationManager) {
            PROVIDERS.forEach { provider ->
                try {
                    lm.removeTestProvider(provider)
                } catch (e: IllegalArgumentException) {
                    // 该 provider 是系统真实 provider，没有残留需要清理
                } catch (e: SecurityException) {
                    // 尚未在开发者选项里把本应用选为模拟位置应用：系统禁止操作 provider
                    Log.i(TAG, "skip $provider: not selected as mock location app")
                }
            }
        }

        /**
         * 关闭注入的兜底收尾：撤销残留 provider + 拉回真实定位。
         *
         * 只删 provider 还不够「立刻恢复」：系统与各应用仍持有上一次的
         * lastKnownLocation（假坐标）。这里主动向真实 provider 订阅定位，
         * 让缓存被真实坐标覆盖，地图/学习通下一次取位置就是真的。
         */
        fun revokeProviders(lm: LocationManager) {
            cleanupStaleProviders(lm)
            requestRealFix(lm)
        }

        /**
         * 把真实定位拉回来，覆盖系统缓存里的假坐标。
         *
         * 必须以 isMock == false 的真实 fix 为准：
         * removeTestProvider 只撤掉 test provider，系统里 gps/network 的
         * lastKnownLocation 仍是最后一次 setTestProviderLocation 写进去的假坐标。
         *
         * 旧实现用 requestSingleUpdate，有两个致命问题：
         * 1. 单次请求常会立刻把缓存里那条假坐标当成「一次定位」回吐，
         *    日志写着「真实定位已刷新 39.9,116.4」，实际系统定位一动不动；
         * 2. 拿不到定位时监听器静默挂着，失败没有任何痕迹。
         * 所以这里持续订阅并按 isMock 过滤，拿到第一发真实坐标立刻注销；
         * 超时则明确记录，不再假装成功。
         */
        private fun requestRealFix(lm: LocationManager) {
            val provider = try {
                when {
                    lm.isProviderEnabled(LocationManager.GPS_PROVIDER) ->
                        LocationManager.GPS_PROVIDER
                    lm.isProviderEnabled(LocationManager.NETWORK_PROVIDER) ->
                        LocationManager.NETWORK_PROVIDER
                    else -> {
                        Log.w(TAG, "系统定位已关闭，无法刷新真实位置")
                        return
                    }
                }
            } catch (e: Exception) {
                // 定位权限被撤销：没有真实定位可用
                Log.w(TAG, "无法判断真实定位 provider", e)
                return
            }

            val main = Handler(Looper.getMainLooper())
            val timeoutToken = Any()
            var done = false
            val listener = object : LocationListener {
                override fun onLocationChanged(location: Location) {
                    // provider 刚恢复时，系统可能先把缓存里的假坐标当成一次更新发出来
                    if (location.isMock || done) return
                    done = true
                    main.removeCallbacksAndMessages(timeoutToken)
                    runCatching { lm.removeUpdates(this) }
                    Log.i(TAG, "真实定位已恢复 ${location.latitude}, ${location.longitude}")
                }
            }
            try {
                @Suppress("DEPRECATION")
                lm.requestLocationUpdates(provider, 1000L, 0f, listener, Looper.getMainLooper())
            } catch (e: Exception) {
                Log.w(TAG, "订阅真实定位失败", e)
                return
            }
            main.postAtTime(
                Runnable {
                    if (done) return@Runnable
                    done = true
                    runCatching { lm.removeUpdates(listener) }
                    Log.w(TAG, "${REAL_FIX_TIMEOUT_MS / 1000} 秒内没拿到真实定位（$provider），" +
                        "系统缓存可能仍是上一次注入的坐标")
                },
                timeoutToken,
                SystemClock.uptimeMillis() + REAL_FIX_TIMEOUT_MS
            )
        }
    }

    private lateinit var thread: HandlerThread
    private lateinit var handler: Handler
    private lateinit var locationManager: LocationManager
    /** 持有 PARTIAL_WAKE_LOCK：ColorOS 的 OplusHansManager 会把「不可见且无持锁」的进程冻结 */
    private lateinit var wakeLock: PowerManager.WakeLock
    /** 本服务实例已注册的 test provider（防重复 addTestProvider） */
    private val registered = mutableSetOf<String>()
    private var ticks = 0

    /**
     * 路由模式（校园跑）的折线与里程表。
     *
     * 只在 onStartCommand 里整体替换，routeActive 为 false 时不会被 tick 读到；
     * 写入顺序刻意是「先关路由 → 换数组 → 再开路由」，避免 tick 线程读到半个数组。
     */
    private val routeLock = Any()
    private var routeLat = DoubleArray(0)
    private var routeLng = DoubleArray(0)
    private var routeCum = DoubleArray(0)
    private var routeLen = 0.0
    /** 内部连续速度（m/s）：暂停时保留，恢复后从这里接着加速 */
    private var currentSpeed = 0.0
    private var targetSpeed = 0.0
    private var lastTickAt = 0L
    private var nextSpeedChangeAt = 0L
    private val random = java.util.Random()
    /** 上次进度落盘的 elapsedRealtime，见 maybePersist */
    private var lastPersistAt = 0L

    private val tick = object : Runnable {
        override fun run() {
            // stopping 由 stop 命令同步置位：撤销 provider 后不允许再写回去
            if (stopping) return
            val now = SystemClock.elapsedRealtime()
            if (routeActive) {
                advanceRoute(now)
            }
            maybePersist(now)
            pushLocation()
            handler.postDelayed(this, PUSH_INTERVAL_MS)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        locationManager = getSystemService(LOCATION_SERVICE) as LocationManager
        thread = HandlerThread("mock-inject").apply { start() }
        handler = Handler(thread.looper)
        wakeLock = (getSystemService(POWER_SERVICE) as PowerManager)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "qingqian:mock-inject")
            .apply { setReferenceCounted(false) }
        startForeground(NOTIFICATION_ID, buildNotification())
        // 服务实例一创建就登记：status 从这里读到 true，销毁时再置回 null
        instance = this
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // 闹钟复活：不走批次校验。这条 Intent 由 MockAlarmReceiver 发出，
        // 语义是「进程被回收了，按落盘快照继续」，与用户点开始时分配的批次无关。
        if (intent?.action == ACTION_RESUME) {
            return resumeFromPersisted()
        }
        // 批次校验：批次落后（含 intent == null，即系统在 NOT_STICKY 下仍递送了一次
        // 空 Intent）说明这次启动已经不是用户当前想要的那一次，绝不能重新开始注入。
        val intentSession = intent?.getLongExtra(EXTRA_SESSION, -1L) ?: -1L
        if (intent == null || intentSession != session) {
            Log.i(TAG, "stale start intent session=$intentSession current=$session, stop self")
            stopSelf()
            return START_NOT_STICKY
        }
        lat = intent.getDoubleExtra("lat", 0.0)
        lng = intent.getDoubleExtra("lng", 0.0)
        stopping = false
        lastError = null

        val points = intent.getDoubleArrayExtra(EXTRA_ROUTE_POINTS)
        if (points != null && points.size >= 4) {
            // 校园跑：折线 + 速度定义域。数组长度是「点数 × 2」的扁平结构，
            // 比嵌套 List<Double> 少一层反序列化，跨 JNI 传参更稳。
            val n = points.size / 2
            val lats = DoubleArray(n)
            val lngs = DoubleArray(n)
            for (i in 0 until n) {
                lats[i] = points[i * 2]
                lngs[i] = points[i * 2 + 1]
            }
            val cum = DoubleArray(n)
            var total = 0.0
            for (i in 1 until n) {
                total += distanceMeters(lats[i - 1], lngs[i - 1], lats[i], lngs[i])
                cum[i] = total
            }
            val minSpeed = intent.getDoubleExtra(EXTRA_MIN_SPEED, 0.0)
            val maxSpeed = intent.getDoubleExtra(EXTRA_MAX_SPEED, 0.0)
            synchronized(routeLock) {
                routeActive = false
                routeLat = lats
                routeLng = lngs
                routeCum = cum
                routeLen = total
                routeMinSpeed = minSpeed
                routeMaxSpeed = maxSpeed
                routeTotal = total
                routeTraveled = 0.0
                routeLap = 0
                routePaused = false
                // 初始速度取定义域中点，避免第一帧从 0 猛加速
                currentSpeed = (minSpeed + maxSpeed) / 2
                targetSpeed = currentSpeed
                routeSpeed = currentSpeed
                lastTickAt = 0L
                nextSpeedChangeAt = 0L
                lat = lats[0]
                lng = lngs[0]
                // 全部字段就位后才开路由：tick 线程在锁内读到的永远是一套完整状态
                routeActive = true
            }
            // 会话落盘 + 唤醒闹钟：这两步是「进程被回收后还能续跑」的全部前提。
            // 先写 enabled 再排闹钟：闹钟先到而会话未写会白白复活一次空路线。
            MockSessionStore.saveRoute(this, points, minSpeed, maxSpeed)
            lastPersistAt = 0L
            try {
                MockAlarm.schedule(this)
                alarmError = null
            } catch (e: Exception) {
                alarmError = "排期唤醒闹钟失败：${e.javaClass.simpleName}: ${e.message}"
                Log.e(TAG, alarmError!!, e)
            }
            Log.i(
                TAG,
                "start route points=$n total=${"%.1f".format(total)}m " +
                    "speed=[$minSpeed, $maxSpeed] session=$intentSession"
            )
        } else {
            routeActive = false
            routePaused = false
            routeSpeed = 0.0
            // 静态注入同样要落盘 + 排闹钟：
            // 用户在签到页把青签切到后台、或从最近任务划掉，注入不能就此停摆。
            // 闹钟复活后按这里的坐标原地继续推。
            MockSessionStore.saveStatic(this, lat, lng)
            try {
                MockAlarm.schedule(this)
                alarmError = null
            } catch (e: Exception) {
                alarmError = "排期唤醒闹钟失败：${e.javaClass.simpleName}: ${e.message}"
                Log.e(TAG, alarmError!!, e)
            }
            Log.i(TAG, "start inject lat=$lat lng=$lng session=$intentSession")
        }
        // 必须在注入线程启动前持锁：ColorOS 进程一旦被判为可冻结，
        // 之后即使再 acquire 也只能短暂解冻，1 秒一次的消息节拍仍会被打断
        if (!wakeLock.isHeld) wakeLock.acquire()
        ensureProviders()
        handler.removeCallbacks(tick)
        handler.post(tick)
        updateNotification()
        // 不用 START_STICKY：进程被杀时系统不能自动拉起本服务，
        // 否则「已退出 App」仍会持续注入坐标，污染系统定位
        return START_NOT_STICKY
    }

    /**
     * 用户从最近任务里划掉应用。
     *
     * 两种注入都必须继续：划掉的是青签的任务卡片，不等于「停止模拟」——用户此刻
     * 通常正切在学习通或跑步 App 里看结果。刷课与刷题跑在 `:core` 进程里，本来
     * 就不受这次操作影响；位置模拟同样不能单独死掉。是否真的停止只由用户点
     * 「停止」决定（stop 会先清会话，闹钟随之失效）。
     *
     * 系统的 task 被移除后前台通知可能被连带清掉，重挂一次避免服务被判为
     * 无通知而在后台被回收。
     */
    override fun onTaskRemoved(rootIntent: Intent?) {
        updateNotification()
        Log.i(TAG, "task removed, keep injection alive")
        super.onTaskRemoved(rootIntent)
    }

    /** 注册 test provider：先移除同名残留再注册（与旧项目一致，保证 provider 是干净的新实例） */
    private fun ensureProviders() {
        PROVIDERS.forEach { provider ->
            if (provider in registered) return@forEach
            try {
                locationManager.removeTestProvider(provider)
            } catch (e: IllegalArgumentException) {
                // 首次运行没有同名 provider，正常
            }
            // 能力声明等价于旧的 Criteria 写法：不需要网络/卫星/基站，
            // 支持海拔、速度、航向，低功耗 + 高精度。minSdk 31 起有非废弃重载。
            locationManager.addTestProvider(
                provider,
                ProviderProperties.Builder()
                    .setHasNetworkRequirement(false)
                    .setHasSatelliteRequirement(false)
                    .setHasCellRequirement(false)
                    .setHasMonetaryCost(false)
                    .setHasAltitudeSupport(true)
                    .setHasSpeedSupport(true)
                    .setHasBearingSupport(true)
                    .setPowerUsage(ProviderProperties.POWER_USAGE_LOW)
                    .setAccuracy(ProviderProperties.ACCURACY_FINE)
                    .build()
            )
            locationManager.setTestProviderEnabled(provider, true)
            registered.add(provider)
        }
    }

    override fun onDestroy() {
        stopping = true
        handler.removeCallbacks(tick)
        // 会话仍然 enabled = 这不是用户主动停止，而是系统回收 / ROM 停服务。
        // 此时绝不能撤销 test provider：撤销会让目标 App 立刻跳回真实位置，
        // 而闹钟最多 20 秒后才把服务复活——轨迹会断开一截。保留最后一次注入
        // 的坐标，由复活后的服务接着写。
        val keepProviders = MockSessionStore.isEnabled(this)
        // 路由状态必须复位：否则下一次静态注入会读到上一条路线的速度与里程
        routeActive = false
        routePaused = false
        routeSpeed = 0.0
        routeBearing = 0.0
        routeTraveled = 0.0
        routeTotal = 0.0
        routeLap = 0
        if (wakeLock.isHeld) wakeLock.release()

        // 逐 provider 撤销。setTestProviderEnabled 与 removeTestProvider 必须各自
        // 独立 try：部分 ROM 上前者会抛 SecurityException，两者共用一个 try 会让
        // removeTestProvider 直接被跳过，test provider 永久残留——这正是「关闭后
        // 模拟位置没被回收」的直接原因。
        val failures = mutableListOf<String>()
        if (!keepProviders) {
            PROVIDERS.forEach { provider ->
                try {
                    locationManager.setTestProviderEnabled(provider, false)
                } catch (e: Exception) {
                    failures += "$provider 关闭失败: ${e.javaClass.simpleName}: ${e.message}"
                }
                try {
                    locationManager.removeTestProvider(provider)
                } catch (e: IllegalArgumentException) {
                    // 已经不是本应用的 test provider（启动阶段就没注册成功），无需撤销
                } catch (e: Exception) {
                    failures += "$provider 撤销失败: ${e.javaClass.simpleName}: ${e.message}"
                }
            }
        }
        registered.clear()
        // 释放注入线程：每轮启停都会 new 一个 HandlerThread，不退出就会一直累积
        thread.quitSafely()
        teardownError = if (failures.isEmpty()) null else failures.joinToString("；")
        if (failures.isNotEmpty()) {
            Log.e(TAG, "撤销 test provider 失败：$teardownError")
        }

        // provider 全部处理完之后才置空实例引用：status 读到 false 时，
        // 系统里已经不存在本应用的 test provider
        instance = null
        // 拉回真实定位。放在 onDestroy 而不是只放在 stop 回调里：
        // 系统回收进程不会有 stop 回调，但这条路径同样会把系统缓存留在假坐标上。
        // 会话仍在时跳过：下一拍闹钟就会复活服务，此时拉真实定位等于主动暴露假坐标。
        if (!keepProviders) {
            requestRealFix(locationManager)
        }
        // 显式撤掉前台通知，不依赖系统在销毁时的回收时机
        stopForeground(STOP_FOREGROUND_REMOVE)
        Log.i(TAG, "stop inject (keepProviders=$keepProviders)")
        try {
            super.onDestroy()
        } finally {
            // 无论 super 是否抛异常都要唤醒 stop 命令：否则前端的 await 永久挂起，
            // 表现就是「开关关不掉」
            fireStopped()
        }
    }

    /**
     * 闹钟复活入口：进程被系统回收后，按落盘快照重建注入。
     *
     * 这条路径不接受任何 Intent 参数——新进程里没有旧批次，唯一的状态来源
     * 是 SharedPreferences。快照缺失/损坏就直接停掉自己，绝不「复活成一条空路线」。
     */
    private fun resumeFromPersisted(): Int {
        val snapshot = MockSessionStore.load(this)
        if (snapshot == null) {
            Log.w(TAG, "resume requested but no usable session, stop self")
            MockSessionStore.clear(this)
            MockAlarm.cancel(this)
            alarmError = "唤醒后没有可用的注入快照，已停止模拟"
            stopSelf()
            return START_NOT_STICKY
        }
        // 新进程里 session 还是 0，不存在排队的旧 Intent；这里开一个新批次，
        // 让之后 stop 的「批次推进」语义与正常启动保持一致
        newSession()
        stopping = false
        lastError = null

        when (snapshot.mode) {
            // 静态注入：坐标固定，原地继续推。不能在复活时清 providers ——
            // 那会让目标 App 在这几十秒里跳回真实位置。
            MockMode.STATIC -> {
                routeActive = false
                routePaused = false
                routeSpeed = 0.0
                routeBearing = 0.0
                lat = snapshot.lat
                lng = snapshot.lng
            }
            MockMode.ROUTE -> {
                if (!restoreRoute(snapshot)) {
                    MockSessionStore.clear(this)
                    MockAlarm.cancel(this)
                    alarmError = "唤醒后发现路线快照不可用（总长为 0），已停止模拟"
                    stopSelf()
                    return START_NOT_STICKY
                }
            }
        }
        if (!wakeLock.isHeld) wakeLock.acquire()
        ensureProviders()
        handler.removeCallbacks(tick)
        // 复活成功即清掉上一次保活失败的提示，否则前端会一直挂着旧错误
        alarmError = null
        // 首拍只对齐时间基准（advanceRoute 里 lastTickAt == 0 分支），不产生位移：
        // 否则「进程死亡到复活」的这几十秒会按 0.5s 上限乘进去，凭空前进一段
        handler.post(tick)
        updateNotification()
        Log.i(
            TAG,
            when (snapshot.mode) {
                MockMode.STATIC ->
                    "static injection revived lat=${snapshot.lat} lng=${snapshot.lng}"
                MockMode.ROUTE ->
                    "route revived traveled=${"%.1f".format(snapshot.traveled)}m " +
                        "lap=${snapshot.lap} paused=${snapshot.paused}"
            }
        )
        return START_NOT_STICKY
    }

    /**
     * 用快照重建折线与里程表（与 onStartCommand 的路由分支同一套重建逻辑，
     * 唯一差别是里程从快照继续而不是从 0 开始）。
     * 返回 false 表示快照不可用：路线总长为 0，无法推进。
     */
    private fun restoreRoute(snapshot: MockSnapshot): Boolean {
        val points = snapshot.points
        val n = points.size / 2
        val lats = DoubleArray(n)
        val lngs = DoubleArray(n)
        for (i in 0 until n) {
            lats[i] = points[i * 2]
            lngs[i] = points[i * 2 + 1]
        }
        val cum = DoubleArray(n)
        var total = 0.0
        for (i in 1 until n) {
            total += distanceMeters(lats[i - 1], lngs[i - 1], lats[i], lngs[i])
            cum[i] = total
        }
        if (total <= 0.0) return false
        synchronized(routeLock) {
            routeActive = false
            routeLat = lats
            routeLng = lngs
            routeCum = cum
            routeLen = total
            routeMinSpeed = snapshot.minSpeed
            routeMaxSpeed = snapshot.maxSpeed
            routeTotal = total
            // 取模一次：快照里的 traveled 理论上必落在 [0, total)，
            // 但跨版本残留的数据不能让它越界到 interpolate 的端点外
            val traveled = if (snapshot.traveled > 0.0) snapshot.traveled % total else 0.0
            routeTraveled = traveled
            routeLap = snapshot.lap
            routePaused = snapshot.paused
            // 暂停中复活：速度保持 0，恢复按钮按下后再从定义域中点重新加速
            currentSpeed = if (snapshot.paused) 0.0 else (snapshot.minSpeed + snapshot.maxSpeed) / 2
            targetSpeed = currentSpeed
            routeSpeed = currentSpeed
            lastTickAt = 0L
            nextSpeedChangeAt = 0L
            lastPersistAt = 0L
            val pos = interpolate(traveled)
            lat = pos[0]
            lng = pos[1]
            routeBearing = pos[2]
            routeActive = true
        }
        return true
    }

    /** 立即把当前进度落盘（暂停/继续这类状态切换不能等 3 秒节流） */
    internal fun persistProgress() {
        synchronized(routeLock) {
            MockSessionStore.saveProgress(this, routeTraveled, routeLap, routePaused)
        }
    }

    /**
     * 进度落盘节流：每 PERSIST_INTERVAL_MS 一次。
     * 每拍只有 100ms 预算，逐拍写 SharedPreferences 会把注入节拍拖偏。
     *
     * 静态模式也要写：快照里的 updatedAt 是「复活链是否还活着」的判据，
     * 只在开始时写一次的话，跑了几小时后服务被回收，前端会把这条会话判成
     * 过期直接清掉，闹钟就再也不会复活它。
     */
    private fun maybePersist(now: Long) {
        if (now - lastPersistAt < PERSIST_INTERVAL_MS) return
        lastPersistAt = now
        if (routeActive) {
            persistProgress()
        } else {
            MockSessionStore.touchStatic(this, lat, lng)
        }
    }

    /**
     * 推进一帧（路由模式）。
     *
     * 这里刻意用「真实时间差 dt」而不是固定的 0.1s：Handler.postDelayed 的间隔
     * 会被系统调度拉长，用固定步长会让「每秒多少米」和墙钟脱钩，跑一圈的实际
     * 用时与显示的总长对不上。
     */
    private fun advanceRoute(now: Long) {
        // 与 onStartCommand 的状态替换共用一把锁：数组、里程表、速度必须成套读取，
        // 否则换路线时可能读到「新里程表 + 旧坐标数组」这种拼接状态
        synchronized(routeLock) {
            if (!routeActive || routeLen <= 0.0) return
            if (lastTickAt == 0L) {
                // 首帧 / 恢复后的首帧：只对齐时间基准，不产生位移
                lastTickAt = now
                return
            }
            // 上限 0.5s：进程被短暂挂起后 dt 可能有好几秒，直接乘进去就是瞬移
            val dt = ((now - lastTickAt) / 1000.0).coerceIn(0.0, 0.5)
            lastTickAt = now
            if (routePaused) {
                routeSpeed = 0.0
                return
            }

            if (now >= nextSpeedChangeAt) {
                // 每 2~4 秒（均值 3s）在定义域内均匀重抽目标速度
                targetSpeed = routeMinSpeed +
                    random.nextDouble() * (routeMaxSpeed - routeMinSpeed)
                nextSpeedChangeAt = now + SPEED_RESAMPLE_BASE_MS +
                    random.nextInt(SPEED_RESAMPLE_SPREAD_MS).toLong()
            }
            // 一阶低通（RC 惯性）：速度按指数曲线逼近目标，不会阶跃跳变；
            // 之后再 clamp 一次，保证任何时刻都不越出用户设定的定义域
            currentSpeed += (targetSpeed - currentSpeed) *
                (1.0 - kotlin.math.exp(-dt / SPEED_TAU_SECONDS))
            currentSpeed = currentSpeed.coerceIn(routeMinSpeed, routeMaxSpeed)
            routeSpeed = currentSpeed

            var traveled = routeTraveled + currentSpeed * dt
            // 循环跑：走完一整圈就把里程减掉一圈、圈数 +1，等价于从起点继续
            while (traveled >= routeLen) {
                traveled -= routeLen
                routeLap += 1
            }
            routeTraveled = traveled

            val pos = interpolate(traveled)
            lat = pos[0]
            lng = pos[1]
            routeBearing = pos[2]
        }
    }

    /** 恢复推进时重置计时基准，避免把暂停时长算成一次位移 */
    internal fun resetRouteClock() {
        synchronized(routeLock) {
            lastTickAt = 0L
            nextSpeedChangeAt = 0L
        }
    }

    /**
     * 按累计里程在折线上插值出坐标与航向。
     * 返回 [lat, lng, bearingDeg]。
     */
    private fun interpolate(traveled: Double): DoubleArray {
        // routeCum 单调递增，二分找到 traveled 所在的那一段
        var lo = 0
        var hi = routeCum.size - 1
        while (lo + 1 < hi) {
            val mid = (lo + hi) / 2
            if (routeCum[mid] <= traveled) lo = mid else hi = mid
        }
        val segLen = routeCum[lo + 1] - routeCum[lo]
        val t = if (segLen <= 0.0) {
            0.0
        } else {
            ((traveled - routeCum[lo]) / segLen).coerceIn(0.0, 1.0)
        }
        val aLat = routeLat[lo]
        val aLng = routeLng[lo]
        val bLat = routeLat[lo + 1]
        val bLng = routeLng[lo + 1]
        return doubleArrayOf(
            aLat + (bLat - aLat) * t,
            aLng + (bLng - aLng) * t,
            bearingBetween(aLat, aLng, bLat, bLng).toDouble()
        )
    }

    /** 球面两点距离（haversine，米） */
    private fun distanceMeters(lat1: Double, lng1: Double, lat2: Double, lng2: Double): Double {
        val r = 6_371_000.0
        val p1 = Math.toRadians(lat1)
        val p2 = Math.toRadians(lat2)
        val dp = p2 - p1
        val dl = Math.toRadians(lng2 - lng1)
        val a = kotlin.math.sin(dp / 2) * kotlin.math.sin(dp / 2) +
            kotlin.math.cos(p1) * kotlin.math.cos(p2) *
            kotlin.math.sin(dl / 2) * kotlin.math.sin(dl / 2)
        return 2 * r * kotlin.math.asin(kotlin.math.sqrt(a))
    }

    /** 起点指向终点的方位角（度，0=正北，顺时针） */
    private fun bearingBetween(lat1: Double, lng1: Double, lat2: Double, lng2: Double): Double {
        val p1 = Math.toRadians(lat1)
        val p2 = Math.toRadians(lat2)
        val dl = Math.toRadians(lng2 - lng1)
        val y = kotlin.math.sin(dl) * kotlin.math.cos(p2)
        val x = kotlin.math.cos(p1) * kotlin.math.sin(p2) -
            kotlin.math.sin(p1) * kotlin.math.cos(p2) * kotlin.math.cos(dl)
        val deg = Math.toDegrees(kotlin.math.atan2(y, x))
        return ((deg % 360) + 360) % 360
    }

    private fun pushLocation() {
        try {
            val now = System.currentTimeMillis()
            val elapsed = SystemClock.elapsedRealtimeNanos()
            PROVIDERS.forEach { provider ->
                val location = Location(provider).apply {
                    latitude = lat
                    longitude = lng
                    // 精度不再写 5：5 米是「完美 GPS」，反而像伪造。
                    // 8 米落在真实手机在开阔地的正常区间（5~15 米）。
                    accuracy = 8.0f
                    altitude = 50.0
                    verticalAccuracyMeters = 3.0f
                    // 路由模式把真实速度/航向一起写进去：部分跑步 SDK 会拿
                    // Location.speed 做配速滤波，填 0 会被判定为「静止」而丢弃轨迹
                    speed = if (routeActive) routeSpeed.toFloat() else 0.0f
                    bearing = if (routeActive && routeSpeed > 0.0) {
                        routeBearing.toFloat()
                    } else {
                        0.0f
                    }
                    speedAccuracyMetersPerSecond = 0.5f
                    bearingAccuracyDegrees = 5.0f
                    time = now
                    elapsedRealtimeNanos = elapsed
                    // 腾讯/百度这类定位 SDK 判断「这是不是真卫星 fix」时会看这两个
                    // extras：缺失时这一帧会被降权，转而采用它自己算的网络定位。
                    extras = Bundle().apply {
                        putInt("satellites", 12)
                        putInt("meanCn0", 42)
                    }
                }
                locationManager.setTestProviderLocation(provider, location)
            }
            lastError = null
            ticks++
            if (ticks % HEARTBEAT_TICKS == 0) {
                Log.i(TAG, "heartbeat ticks=$ticks lat=$lat lng=$lng")
            }
        } catch (e: Exception) {
            // 不静默：错误留给 status 回传前端，同时打印堆栈
            lastError = "${e.javaClass.simpleName}: ${e.message}"
            Log.e(TAG, "pushLocation 失败：$lastError", e)
        }
    }

    private fun buildNotification(): Notification {
        val nm = getSystemService(NOTIFICATION_SERVICE) as NotificationManager
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_ID, "位置同步", NotificationManager.IMPORTANCE_LOW)
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle(if (routeActive) "校园跑模拟中" else "位置同步中")
            .setContentText(
                if (routeActive) "模拟点沿路线移动 · 动态配速" else "正在向系统注入位置"
            )
            .setSmallIcon(android.R.drawable.ic_menu_mylocation)
            .setOngoing(true)
            .build()
    }

    private fun updateNotification() {
        val nm = getSystemService(NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIFICATION_ID, buildNotification())
    }
}
