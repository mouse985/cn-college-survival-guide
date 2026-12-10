package com.qingqian.mocklocation

import android.Manifest
import android.app.Activity
import android.app.AppOpsManager
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.location.Location
import android.location.LocationManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.provider.Settings
import android.util.Log
import android.widget.Toast
import androidx.activity.result.ActivityResult
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.util.Locale

@InvokeArg
class StartArgs {
    var lat: Double = 0.0
    var lng: Double = 0.0
}

/**
 * 校园跑启动参数。
 * path 是扁平化的经纬度数组 [lat,lng,lat,lng,...]：跨 JNI 传嵌套数组要过
 * 两遍反序列化，扁平结构更稳，服务端按 2 个一组还原。
 */
@InvokeArg
class RouteArgs {
    var path: List<Double> = emptyList()
    var minSpeed: Double = 0.0
    var maxSpeed: Double = 0.0
}

/** 权限链走完之后真正要启动的注入模式 */
private sealed class Pending {
    class Static(val args: StartArgs) : Pending()
    class Route(val args: RouteArgs) : Pending()
}

/**
 * mock-location 插件入口（Rust 侧经 run_mobile_plugin 调用）。
 *
 * 权限链全部走系统公开接口，不依赖任何提权：
 * 1. 定位运行时权限由系统弹窗授予（Tauri 的 requestPermissionForAlias）。
 * 2. 「模拟位置信息应用」资格 = app op android:mock_location，由用户在
 *    开发者选项里选中本应用；插件用 AppOpsManager 校验，未选中就跳转设置页。
 * 3. 前台服务在应用可见时启动，无需额外系统授权。
 */
@TauriPlugin(
    permissions = [
        Permission(
            // 运行时弹窗只申请前景定位这两项。
            //
            // Android 11+ 明确禁止把 ACCESS_BACKGROUND_LOCATION 与前景定位放在同一次
            // 运行时请求里：部分 ROM 会把整组请求当成非法参数直接拒绝，表现就是
            // 「点了开启，系统弹窗根本不出现」。后台定位本来也只能跳设置页授予，
            // 所以这里拆开，由 ensureBackgroundLocation 单独处理。
            //
            // POST_NOTIFICATIONS 同样不放进这一组：它和定位是两个权限组，
            // 部分厂商 ROM 在一次请求里同时弹多个组时会只弹第一个甚至一个都不弹。
            strings = [
                android.Manifest.permission.ACCESS_FINE_LOCATION,
                android.Manifest.permission.ACCESS_COARSE_LOCATION,
            ],
            alias = "location"
        ),
    ]
)
class MockLocationPlugin(private val activity: Activity) : Plugin(activity) {

    /** 权限弹窗 / 开发者选项回来时要用原始参数，命令参数先存这里 */
    private var pending: Pending? = null

    /** 提示文案里「被冻结后谁拿不到坐标」的目标应用名，随启动模式变化 */
    private val targetApp: String
        get() = if (pending is Pending.Route) "校园跑 App" else "学习通"

    /** 主线程 Handler：权限页跳转、关于手机页停留期间的轮询都挂在它上面 */
    private val handler = Handler(Looper.getMainLooper())

    /** 关于手机页停留期间的开发者选项轮询器；同一时刻只允许一个 */
    private var devWatch: Runnable? = null

    @Command
    fun start(invoke: Invoke) {
        val args = invoke.parseArgs(StartArgs::class.java)
        pending = Pending.Static(args)
        // 权限弹窗与设置跳转必须走主线程（Activity Result API 的要求）
        activity.runOnUiThread {
            ensureLocationPermission(invoke)
        }
    }

    /**
     * 启动校园跑路线模拟。
     *
     * 参数校验全部前置：路线/配速非法时直接 reject，绝不带着坏参数去启动
     * 一个会跑飞的服务（服务端只做增量推进，不替用户猜意图）。
     */
    @Command
    fun startRoute(invoke: Invoke) {
        val args = invoke.parseArgs(RouteArgs::class.java)
        if (args.path.size < 4 || args.path.size % 2 != 0) {
            invoke.reject("路线至少需要 2 个点（当前收到 ${args.path.size / 2} 个），请在地图上继续打点")
            return
        }
        if (args.minSpeed <= 0.0) {
            invoke.reject("配速定义域下界必须大于 0 m/s（当前 ${args.minSpeed}）")
            return
        }
        if (args.maxSpeed < args.minSpeed) {
            invoke.reject("配速定义域上界不得小于下界（当前 ${args.minSpeed} ~ ${args.maxSpeed} m/s）")
            return
        }
        val total = routeLength(args.path)
        if (total < 1.0) {
            invoke.reject("路线总长不足 1 米（当前 ${"%.1f".format(total)} 米），请拉开折点重新绘制")
            return
        }
        pending = Pending.Route(args)
        activity.runOnUiThread {
            ensureLocationPermission(invoke)
        }
    }

    /** 折线总长（haversine 累加，米），仅用于启动前的合理性校验 */
    private fun routeLength(path: List<Double>): Double {
        var total = 0.0
        val n = path.size / 2
        for (i in 1 until n) {
            val lat1 = Math.toRadians(path[(i - 1) * 2])
            val lat2 = Math.toRadians(path[i * 2])
            val dl = Math.toRadians(path[i * 2 + 1] - path[(i - 1) * 2 + 1])
            val dp = lat2 - lat1
            val a = kotlin.math.sin(dp / 2) * kotlin.math.sin(dp / 2) +
                kotlin.math.cos(lat1) * kotlin.math.cos(lat2) *
                kotlin.math.sin(dl / 2) * kotlin.math.sin(dl / 2)
            total += 2 * 6_371_000.0 * kotlin.math.asin(kotlin.math.sqrt(a))
        }
        return total
    }

    /**
     * 申请前景定位权限。
     *
     * 分三种情况，避免「点了开启但系统弹窗不出现」：
     * 1. 已授予：直接进入后台定位校验；
     * 2. 还没问过 / 系统仍允许再问：走标准运行时弹窗；
     * 3. 已经问过且 `shouldShowRequestPermissionRationale` 为 false：
     *    说明用户选了「不再询问」，或厂商 ROM 把权限弹窗关掉了——这时再调
     *    requestPermission 不会有任何反应，直接落到应用详情页让用户手动开。
     *
     * `shouldShowRequestPermissionRationale` 在「从未申请过」时同样返回 false，
     * 所以必须用本地标记区分这两种情况，不能只凭它判断永久拒绝。
     */
    private fun ensureLocationPermission(invoke: Invoke) {
        if (hasLocationPermission()) {
            ensureBackgroundLocation(invoke)
            return
        }
        val prefs = activity.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
        val asked = prefs.getBoolean(KEY_LOCATION_ASKED, false)
        val canAskAgain = !asked ||
            activity.shouldShowRequestPermissionRationale(Manifest.permission.ACCESS_FINE_LOCATION)
        prefs.edit().putBoolean(KEY_LOCATION_ASKED, true).apply()

        if (!canAskAgain) {
            openAppDetailsForLocation(invoke)
            return
        }
        requestPermissionForAlias(PERMISSION_ALIAS, invoke, "startPermissionCallback")
    }

    /** 定位权限弹窗返回 */
    @PermissionCallback
    fun startPermissionCallback(invoke: Invoke) {
        if (hasLocationPermission()) {
            ensureBackgroundLocation(invoke)
            return
        }
        // 还能再次弹窗说明用户只是这次拒绝，按普通失败处理；
        // 已经弹不出来（永久拒绝 / ROM 关闭了权限弹窗）则直接给可操作的设置入口。
        if (activity.shouldShowRequestPermissionRationale(Manifest.permission.ACCESS_FINE_LOCATION)) {
            invoke.reject("未获得定位权限：请在系统弹窗中允许青签使用「位置信息」后重试")
            return
        }
        openAppDetailsForLocation(invoke)
    }

    /** 跳应用详情页手动开定位权限，返回后继续原来的启动流程 */
    private fun openAppDetailsForLocation(invoke: Invoke) {
        Toast.makeText(
            activity,
            "当前系统不会弹出定位授权弹窗，请在本页开启「位置信息」权限，返回后自动继续",
            Toast.LENGTH_LONG
        ).show()
        try {
            startActivityForResult(
                invoke,
                Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.fromParts("package", activity.packageName, null)
                ),
                "locationSettingsCallback"
            )
        } catch (e: ActivityNotFoundException) {
            invoke.reject(
                "无法打开应用详情页：请手动进入 系统设置 → 应用 → 青签 → 权限 → 位置信息 → 允许"
            )
        }
    }

    /** 应用详情页返回：仍未授权就报错，授权则继续后台定位校验 */
    @ActivityCallback
    fun locationSettingsCallback(invoke: Invoke, result: ActivityResult) {
        if (!hasLocationPermission()) {
            invoke.reject(
                "仍未获得定位权限：请在 应用详情 → 权限 → 位置信息 中选择允许后重试"
            )
            return
        }
        ensureBackgroundLocation(invoke)
    }

    /**
     * 校验「始终允许」定位权限。
     *
     * ColorOS 16 用 LocationFreezeProc 冻结后台进程来强制执行「仅使用时允许」，
     * 冻结后注入线程停摆、系统里只剩最后一次假坐标。Android 11+ 的
     * ACCESS_BACKGROUND_LOCATION 不能通过运行时弹窗授予，只能跳应用详情页。
     */
    private fun ensureBackgroundLocation(invoke: Invoke) {
        if (hasBackgroundLocationPermission()) {
            ensureBatteryExemption(invoke)
            return
        }
        Toast.makeText(
            activity,
            "请进入「权限 → 位置信息」，把青签改为「始终允许」，否则切到${targetApp}后注入会被系统冻结",
            Toast.LENGTH_LONG
        ).show()
        try {
            startActivityForResult(
                invoke,
                Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.fromParts("package", activity.packageName, null)
                ),
                "backgroundLocationCallback"
            )
        } catch (e: ActivityNotFoundException) {
            invoke.reject(
                "无法打开应用详情页：请手动进入 系统设置 → 应用 → 青签 → 权限 → 位置信息 → 始终允许，再重新开启位置同步"
            )
        }
    }

    /** 应用详情页返回：仍是「仅使用时允许」就报错，不带着会被冻结的状态继续注入 */
    @ActivityCallback
    fun backgroundLocationCallback(invoke: Invoke, result: ActivityResult) {
        if (!hasBackgroundLocationPermission()) {
            invoke.reject(
                "位置权限仍是「仅使用时允许」：切到${targetApp}后 ColorOS 会冻结青签进程导致注入停止，请在 应用 → 青签 → 权限 → 位置信息 中选择「始终允许」后重试"
            )
            return
        }
        ensureBatteryExemption(invoke)
    }

    /**
     * 申请电池优化豁免。
     *
     * ColorOS / MIUI 等厂商在应用切到后台后会冻结进程（连 location 类型的前台服务
     * 也一并冻结），冻结后注入线程停摆、目标应用拿不到新的 mock fix。
     * 系统提供的一次性授权弹窗是 ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS，
     * 用户点「允许」后应用进入电池优化白名单，厂商才允许其在后台持续运行。
     * 该弹窗必须由应用主动发起，没有对应的运行时权限可以静默获取。
     */
    private fun ensureBatteryExemption(invoke: Invoke) {
        if (isBatteryExempt()) {
            ensureMockLocationOp(invoke)
            return
        }
        Toast.makeText(
            activity,
            "请在弹窗中允许青签忽略电池优化，否则切到${targetApp}后系统会冻结青签、位置注入会中断",
            Toast.LENGTH_LONG
        ).show()
        try {
            startActivityForResult(
                invoke,
                Intent(
                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    Uri.fromParts("package", activity.packageName, null)
                ),
                "batteryExemptionCallback"
            )
        } catch (e: ActivityNotFoundException) {
            invoke.reject(
                "无法打开电池优化豁免弹窗：请手动进入 系统设置 → 应用 → 青签 → 耗电管理 → 选择「允许后台活动」后重试"
            )
        }
    }

    /** 电池优化弹窗返回：用户没点允许就直接报错，不带着会被冻结的状态继续注入 */
    @ActivityCallback
    fun batteryExemptionCallback(invoke: Invoke, result: ActivityResult) {
        if (!isBatteryExempt()) {
            invoke.reject(
                "未允许忽略电池优化：切到${targetApp}后系统会冻结青签导致位置注入停止，请允许后重新开启位置同步"
            )
            return
        }
        ensureMockLocationOp(invoke)
    }

    /** 是否已在电池优化白名单（系统弹窗允许后即为 true） */
    private fun isBatteryExempt(): Boolean =
        (activity.getSystemService(Context.POWER_SERVICE) as PowerManager)
            .isIgnoringBatteryOptimizations(activity.packageName)

    /**
     * 校验「模拟位置信息应用」资格。
     *
     * 该资格是 app op android:mock_location，没有对应运行时权限接口，
     * 只能由用户在 开发者选项 → 选择模拟位置信息应用 里手动选中本应用。
     *
     * 两条分支：
     * - 开发者选项已开：直接进开发者选项页，让用户选中青签；
     * - 开发者选项没开：先落到能看到版本号的「关于手机」页（没有这个开关就没有
     *   开发者选项入口，直接跳开发者选项等于把用户丢进一个空白/降级页），
     *   停留期间轮询 [Settings.Global.DEVELOPMENT_SETTINGS_ENABLED]，
     *   一旦被打开就立刻跳到开发者选项。
     */
    private fun ensureMockLocationOp(invoke: Invoke) {
        if (hasMockLocationOp()) {
            launchPending(invoke)
            return
        }
        if (isDeveloperOptionsEnabled()) {
            Toast.makeText(
                activity,
                "请在「开发者选项 → 选择模拟位置信息应用」中选中青签，返回后自动继续",
                Toast.LENGTH_LONG
            ).show()
            openDeveloperOptions(invoke)
            return
        }
        // 开发者选项没开：先落到能看到版本号的「关于手机」，期间轮询，开了就自动跳走
        val entry = aboutPhoneEntry()
        Toast.makeText(activity, "${entry.hint}，开启后会自动跳到开发者选项", Toast.LENGTH_LONG).show()
        try {
            startActivityForResult(invoke, entry.intent, "aboutPhoneCallback")
            startDevOptionsWatch()
        } catch (e: ActivityNotFoundException) {
            invoke.reject(
                "无法打开「关于手机」页面：请手动进入 系统设置 → 关于手机 → 连续点击「版本号」7 次，" +
                    "再进入 开发者选项 → 选择模拟位置信息应用 → 青签，然后重新开启位置同步"
            )
        }
    }

    /** 关于手机页返回：开发者选项多半已开，能跳就立刻补跳，仍未开则给出准确路径 */
    @ActivityCallback
    fun aboutPhoneCallback(invoke: Invoke, result: ActivityResult) {
        stopDevOptionsWatch()
        if (pending == null) {
            invoke.reject("位置参数丢失，请重新开启位置同步")
            return
        }
        if (hasMockLocationOp()) {
            launchPending(invoke)
            return
        }
        if (isDeveloperOptionsEnabled()) {
            Toast.makeText(
                activity,
                "开发者选项已开启：请在「选择模拟位置信息应用」中选中青签",
                Toast.LENGTH_LONG
            ).show()
            openDeveloperOptions(invoke)
            return
        }
        invoke.reject(
            "开发者选项仍未开启：请在「关于手机」里连续点击「版本号」7 次（部分机型叫「MIUI 版本」或「软件版本号」），" +
                "再重新开启位置同步"
        )
    }

    /** 开发者选项返回：重新校验 app op，仍未选中则报错并给出具体路径 */
    @ActivityCallback
    fun developerOptionsCallback(invoke: Invoke, result: ActivityResult) {
        if (hasMockLocationOp()) {
            launchPending(invoke)
            return
        }
        invoke.reject(
            "尚未把青签设为模拟位置信息应用：" +
                "系统设置 → 开发者选项 → 选择模拟位置信息应用 → 青签，然后重新开启位置同步"
        )
    }

    /** 拉起开发者选项（统一入口，两个回调都走这里） */
    private fun openDeveloperOptions(invoke: Invoke) {
        try {
            startActivityForResult(
                invoke,
                Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS),
                "developerOptionsCallback"
            )
        } catch (e: ActivityNotFoundException) {
            invoke.reject(
                "无法打开开发者选项：请手动进入 系统设置 → 开发者选项 → 选择模拟位置信息应用 → 青签，再重新开启位置同步"
            )
        }
    }

    /** 开发者选项是否已开启（Settings.Global 是系统级开关，读它不需要任何权限） */
    private fun isDeveloperOptionsEnabled(): Boolean =
        Settings.Global.getInt(
            activity.contentResolver,
            Settings.Global.DEVELOPMENT_SETTINGS_ENABLED,
            0
        ) == 1

    private fun startDevOptionsWatch() {
        stopDevOptionsWatch()
        val startedAt = System.currentTimeMillis()
        val tick = object : Runnable {
            override fun run() {
                if (devWatch !== this) return
                if (hasMockLocationOp()) { stopDevOptionsWatch(); return }
                if (System.currentTimeMillis() - startedAt > DEV_WATCH_MAX_MS) { stopDevOptionsWatch(); return }
                if (!isDeveloperOptionsEnabled()) { handler.postDelayed(this, DEV_WATCH_INTERVAL_MS); return }

                stopDevOptionsWatch()
                Toast.makeText(
                    activity,
                    "开发者选项已开启，正在打开「选择模拟位置信息应用」，请选中青签",
                    Toast.LENGTH_LONG
                ).show()
                // 此刻应用在后台，Android 10+ 可能拦截这次拉起；拦截了也不抛异常，
                // 由 aboutPhoneCallback 在用户返回时补跳，不静默吞掉状态
                try {
                    activity.startActivity(
                        Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS)
                            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    )
                } catch (e: ActivityNotFoundException) {
                    Log.w(TAG, "开发者选项页不存在，等待返回青签时补跳", e)
                }
            }
        }
        devWatch = tick
        handler.postDelayed(tick, DEV_WATCH_INTERVAL_MS)
    }

    private fun stopDevOptionsWatch() {
        devWatch?.let { handler.removeCallbacks(it) }
        devWatch = null
    }

    /** 「关于手机」入口：要拉的页面 + 该厂商上「版本号」叫什么 */
    private class AboutPhoneEntry(val intent: Intent, val hint: String)

    private fun aboutPhoneEntry(): AboutPhoneEntry {
        val brand = (Build.MANUFACTURER + " " + Build.BRAND).lowercase(Locale.ROOT)
        val standard = Intent(Settings.ACTION_DEVICE_INFO_SETTINGS)
        return when {
            brand.contains("xiaomi") || brand.contains("redmi") || brand.contains("poco") ->
                AboutPhoneEntry(
                    firstResolvable(
                        Intent().setComponent(ComponentName("com.android.settings", "com.android.settings.MiuiAboutPhoneActivity")),
                        standard
                    ),
                    "请在「我的设备 → 全部参数与信息」里连续点击「版本号」7 次"
                )
            brand.contains("oppo") || brand.contains("realme") || brand.contains("oneplus") ->
                AboutPhoneEntry(
                    firstResolvable(
                        Intent().setComponent(ComponentName("com.coloros.settings", "com.coloros.settings.OPPOAboutPhoneActivity")),
                        standard
                    ),
                    "请在「关于本机 → 版本信息」里连续点击「版本号」7 次"
                )
            brand.contains("vivo") || brand.contains("iqoo") ->
                AboutPhoneEntry(
                    firstResolvable(
                        Intent().setComponent(ComponentName("com.vivo.settings", "com.vivo.settings.activity.AboutPhoneActivity")),
                        standard
                    ),
                    "请在「关于手机」里连续点击「软件版本号」7 次"
                )
            brand.contains("huawei") || brand.contains("honor") ->
                AboutPhoneEntry(
                    firstResolvable(
                        Intent().setComponent(ComponentName("com.huawei.android.settings", "com.huawei.android.settings.deviceinfo.DeviceInfoActivity")),
                        standard
                    ),
                    "请在「关于手机」里连续点击「版本号」7 次"
                )
            brand.contains("samsung") ->
                AboutPhoneEntry(
                    firstResolvable(
                        Intent().setComponent(ComponentName("com.samsung.android.settings", "com.samsung.android.settings.deviceinfo.aboutphone.MyDeviceInfoScreenActivity")),
                        standard
                    ),
                    "请在「关于手机 → 软件信息」里连续点击「版本号」7 次"
                )
            else ->
                AboutPhoneEntry(standard, "请在「关于手机」里连续点击「版本号」7 次")
        }
    }

    /** 取第一个在本机真正可解析的入口，并把命中的组件写进日志，便于真机核对 */
    private fun firstResolvable(vararg intents: Intent): Intent {
        for (intent in intents) {
            if (activity.packageManager.resolveActivity(intent, 0) != null) {
                Log.i(TAG, "设置页入口命中：${intent.component ?: intent.action}")
                return intent
            }
        }
        return intents.last()
    }

    /**
     * 前置条件齐备：按 pending 的模式启动前台注入服务。
     *
     * 静态模式沿用旧时序：服务先就位，1 秒后拉起学习通（避免学习通定位 SDK
     * 先用缓存真实位置初始化）。校园跑模式不拉起任何第三方应用——用户自己
     * 切到校园跑 App，后台服务继续推进坐标。
     */
    private fun launchPending(invoke: Invoke) {
        val mode = pending
        if (mode == null) {
            invoke.reject("位置参数丢失，请重新开启位置同步")
            return
        }
        val intent = Intent(activity, MockLocationService::class.java)
            .putExtra(MockLocationService.EXTRA_SESSION, MockLocationService.newSession())
        when (mode) {
            is Pending.Static -> intent
                .putExtra("lat", mode.args.lat)
                .putExtra("lng", mode.args.lng)
            is Pending.Route -> intent
                .putExtra(MockLocationService.EXTRA_ROUTE_POINTS, mode.args.path.toDoubleArray())
                .putExtra(MockLocationService.EXTRA_MIN_SPEED, mode.args.minSpeed)
                .putExtra(MockLocationService.EXTRA_MAX_SPEED, mode.args.maxSpeed)
        }
        try {
            activity.startForegroundService(intent)
        } catch (e: Exception) {
            // Android 14+：location 类型前台服务要求启动时持有定位权限且应用可见，
            // 系统拒绝时把真实原因抛回前端，不静默
            invoke.reject("启动位置注入服务失败：${e.javaClass.simpleName}: ${e.message}")
            return
        }
        pending = null
        if (mode is Pending.Static) {
            handler.postDelayed({ launchChaoxing() }, 1000L)
        }
        val ret = JSObject()
        ret.put("mocking", true)
        invoke.resolve(ret)
    }

    /**
     * 拉起学习通主界面。manifest 的 <queries> 保证 Android 11+ 能查到包；
     * 取不到 launcher intent 视为未安装，直接提示不静默。
     */
    private fun launchChaoxing() {
        val intent = activity.packageManager.getLaunchIntentForPackage(CHAOXING_PACKAGE)
        if (intent == null) {
            Toast.makeText(activity, "未找到学习通（$CHAOXING_PACKAGE），请确认已安装", Toast.LENGTH_LONG).show()
            return
        }
        activity.startActivity(intent)
    }

    @Command
    fun stop(invoke: Invoke) {
        // 停在「关于手机」页等开发者选项的轮询必须一起收掉，
        // 否则用户停止后仍会在后台被弹出设置页
        stopDevOptionsWatch()
        // 收尾只走服务这一条路径：
        // - 服务在跑：stopService → onDestroy 逐 provider 撤销 → 回调里拉回真实定位；
        // - 服务本来没跑：stop() 内部先做兜底撤销再回调。
        // 以前这里在 stop() 返回后同步又调一次 revokeProviders，会和服务 onDestroy
        // 抢着操作同一批 provider：谁先谁后不确定，后到的那次 removeTestProvider
        // 抛异常又被吞掉，清没清干净全靠时序。
        MockLocationService.stop(activity) {
            val err = MockLocationService.takeTeardownError()
            if (err != null) {
                // 撤销失败必须让用户看到：此时系统定位仍被上一次注入的假坐标覆盖
                invoke.reject("位置注入已停止，但系统模拟位置回收失败：$err")
            } else {
                val ret = JSObject()
                ret.put("mocking", false)
                invoke.resolve(ret)
            }
        }
    }

    /** 暂停校园跑：坐标停在原地，但注入不中断 */
    @Command
    fun pauseRoute(invoke: Invoke) {
        if (!MockLocationService.pauseRoute()) {
            invoke.reject("校园跑没有在运行，无法暂停")
            return
        }
        val ret = JSObject()
        ret.put("paused", true)
        invoke.resolve(ret)
    }

    /** 继续校园跑：从暂停处接着推进 */
    @Command
    fun resumeRoute(invoke: Invoke) {
        if (!MockLocationService.resumeRoute()) {
            invoke.reject("校园跑没有在运行，无法继续")
            return
        }
        val ret = JSObject()
        ret.put("paused", false)
        invoke.resolve(ret)
    }

    /**
     * 校园跑运行状态。
     *
     * running 同时要求「服务实例存在」和「处于路由模式」：服务可能被别处
     * 用静态模式启动着，那种情况不能当成校园跑在跑。
     */
    @Command
    fun routeStatus(invoke: Invoke) {
        recoverStaleSession()
        // 进程被杀后 mock provider 不会自动还原：非注入状态时顺手清理残留。
        // 会话仍在（正在等闹钟复活）时不会清，否则会把待复活的覆盖撤掉
        cleanupStaleMock()
        val ret = JSObject()
        ret.put("running", MockLocationService.isRunning && MockLocationService.routeActive)
        ret.put("paused", MockLocationService.routePaused)
        // 会话是否仍然有效：running=false 但 enabled=true 表示「正在等闹钟复活」
        ret.put("enabled", MockSessionStore.isEnabled(activity))
        ret.put("lat", MockLocationService.lat)
        ret.put("lng", MockLocationService.lng)
        ret.put("traveled", MockLocationService.routeTraveled)
        ret.put("total", MockLocationService.routeTotal)
        ret.put("lap", MockLocationService.routeLap)
        ret.put("speed", MockLocationService.routeSpeed)
        // 两个错误源分开记录：lastError 会被下一次推送成功清空，alarmError 不会
        ret.put("lastError", MockLocationService.lastError ?: MockLocationService.alarmError)
        invoke.resolve(ret)
    }

    @Command
    fun status(invoke: Invoke) {
        recoverStaleSession()
        // 进程被杀后 mock provider 不会自动还原：非注入状态时顺手清理残留
        cleanupStaleMock()
        val ret = JSObject()
        // 真相是服务实例是否存在，不是任何手工维护的布尔量
        ret.put("mocking", MockLocationService.isRunning)
        ret.put("lat", MockLocationService.lat)
        ret.put("lng", MockLocationService.lng)
        // 推送循环最近一次异常；null = 正常
        ret.put("lastError", MockLocationService.lastError ?: MockLocationService.alarmError)
        invoke.resolve(ret)
    }

    /**
     * 复活窗口自愈：会话 enabled 但服务不在、且超过 60 秒（= 3 个闹钟周期）
     * 没有更新过，说明唤醒链已经失效（精确闹钟被 ROM 收回 / 接收器被禁止自启等）。
     * 这时必须清会话，否则前端会永远停在「恢复中」，用户也无法重新开始。
     *
     * 静态注入在 tick 里持续刷新 updatedAt，所以这条判据对它同样成立。
     */
    private fun recoverStaleSession() {
        if (MockLocationService.isRunning) return
        if (!MockSessionStore.isEnabled(activity)) return
        val snapshot = MockSessionStore.load(activity)
        val stale = snapshot == null ||
            System.currentTimeMillis() - snapshot.updatedAt > RECOVERY_TIMEOUT_MS
        if (!stale) return
        MockSessionStore.clear(activity)
        MockAlarm.cancel(activity)
        MockLocationService.alarmError = "后台复活失败（超过 60 秒没有恢复），已停止模拟"
    }

    /**
     * 取一次自身真实定位（WGS84，lastKnownLocation）。
     * 注入进行中会直接报错——test provider 已接管 gps/network，取到的是假位置。
     */
    @Command
    fun locate(invoke: Invoke) {
        if (MockLocationService.isRunning) {
            invoke.reject("位置同步进行中，系统 GPS 已被接管；请先关闭同步再获取真实位置")
            return
        }
        cleanupStaleMock()
        activity.runOnUiThread {
            if (hasLocationPermission()) {
                readLastLocation(invoke)
            } else {
                requestPermissionForAlias(PERMISSION_ALIAS, invoke, "locatePermissionCallback")
            }
        }
    }

    /** 定位权限弹窗返回（locate 路径）：仍未授予直接报错 */
    @PermissionCallback
    fun locatePermissionCallback(invoke: Invoke) {
        if (!hasLocationPermission()) {
            invoke.reject("未获得定位权限：请在系统弹窗中允许青签使用「位置信息」后重试")
            return
        }
        readLastLocation(invoke)
    }

    /** 三 provider 各取缓存位置，用最新的那个 */
    private fun readLastLocation(invoke: Invoke) {
        val lm = activity.getSystemService(LocationManager::class.java)
        var best: Location? = null
        for (provider in listOf(
            LocationManager.GPS_PROVIDER,
            LocationManager.NETWORK_PROVIDER,
            LocationManager.PASSIVE_PROVIDER
        )) {
            try {
                val l = lm.getLastKnownLocation(provider) ?: continue
                if (best == null || l.time > best.time) best = l
            } catch (e: SecurityException) {
                // 该 provider 无权限则跳过，由最终的空值判断统一报错
            }
        }
        if (best == null) {
            invoke.reject("设备暂无已知位置（lastKnownLocation 为空），请开启系统定位后重试")
            return
        }
        // 清理后仍拿到 mock 位置 = 残留覆盖不属于本应用（别的模拟定位 App 在接管）
        if (best.isMock) {
            invoke.reject(
                "系统定位仍被模拟坐标覆盖（${best.latitude}, ${best.longitude}），" +
                    "请关闭其它模拟定位应用后重试"
            )
            return
        }
        val ret = JSObject()
        ret.put("lat", best.latitude)
        ret.put("lng", best.longitude)
        invoke.resolve(ret)
    }

    /**
     * 清理本应用残留的 mock provider。
     * 注入运行中不清理，否则会把正在用的 provider 一起撤掉。
     *
     * 刻意不做「每个进程只清理一次」的一次性标记：首次清理可能因为时序
     * （服务刚销毁、app op 刚变更）失败，一次性标记会把后续所有清理永久挡住。
     * 清理本身是幂等且廉价的（三个 provider 各一次 binder 调用）。
     */
    private fun cleanupStaleMock() {
        // 会话仍 enabled = 服务刚被系统回收、闹钟待复活。此时撤销 provider 会让
        // 目标 App 立刻跳回真实位置，碰巧在复活前刷 status 就等于自己拆自己的台
        if (MockLocationService.isRunning || MockSessionStore.isEnabled(activity)) return
        MockLocationService.cleanupStaleProviders(activity.getSystemService(LocationManager::class.java))
    }

    /** 精确 + 粗略定位是否都已授予（粗略定位是 Android 12 起定位弹窗的必选项） */
    private fun hasLocationPermission(): Boolean {
        return activity.checkSelfPermission(android.Manifest.permission.ACCESS_FINE_LOCATION) ==
            PackageManager.PERMISSION_GRANTED &&
            activity.checkSelfPermission(android.Manifest.permission.ACCESS_COARSE_LOCATION) ==
            PackageManager.PERMISSION_GRANTED
    }

    /**
     * 是否已授予「始终允许」定位权限。
     *
     * 本项目 minSdk 31，后台定位权限一定存在，不再判断低版本。
     */
    private fun hasBackgroundLocationPermission(): Boolean {
        return activity.checkSelfPermission(Manifest.permission.ACCESS_BACKGROUND_LOCATION) ==
            PackageManager.PERMISSION_GRANTED
    }

    /** app op「模拟位置信息应用」是否已由用户在开发者选项里选中本应用 */
    private fun hasMockLocationOp(): Boolean {
        val ops = activity.getSystemService(AppOpsManager::class.java)
        val mode = ops.checkOpNoThrow(
            AppOpsManager.OPSTR_MOCK_LOCATION,
            Process.myUid(),
            activity.packageName
        )
        return mode == AppOpsManager.MODE_ALLOWED
    }

    companion object {
        private const val CHAOXING_PACKAGE = "com.chaoxing.mobile"
        /** @TauriPlugin 里定位权限组的别名，requestPermissionForAlias 用 */
        private const val PERMISSION_ALIAS = "location"
        /** 记录「是否已经申请过定位权限」，用于区分首次申请与永久拒绝 */
        private const val PREFS_NAME = "qingqian.mock_location"
        private const val KEY_LOCATION_ASKED = "location_asked"
        /**
         * 复活超时：会话 enabled 但服务不在、进度超过这个时间没更新，
         * 就判定唤醒链失效。取 3 个闹钟周期（20s × 3），给 ROM 的延迟留足余量。
         */
        private const val RECOVERY_TIMEOUT_MS = 60_000L

        private const val TAG = "QingQian/MockLoc"
        /** 关于手机页停留期间检测开发者选项的间隔 / 最长检测时长 */
        private const val DEV_WATCH_INTERVAL_MS = 600L
        private const val DEV_WATCH_MAX_MS = 5 * 60_000L
    }
}
