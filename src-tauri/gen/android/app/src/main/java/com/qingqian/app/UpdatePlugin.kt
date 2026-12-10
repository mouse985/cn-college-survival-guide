package com.qingqian.app

import android.app.Activity
import android.app.DownloadManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Environment
import android.provider.Settings
import android.util.Log
import android.widget.Toast
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.security.MessageDigest

@InvokeArg
class InstallApkArgs {
    var url: String = ""
    var version: String = ""
}

/**
 * update 插件：下载更新包并调起系统安装器。
 *
 * 为什么用 DownloadManager 而不是自己开线程下载：
 * - 它会以系统服务身份继续下载，应用被划掉 / 进程被杀也不中断；
 * - 下载过程有系统通知与进度，用户切到别处也能看到；
 * - 完成后由系统广播通知，不需要 WebView / Activity 一直活着。
 *
 * 安装包落在应用的外部私有目录（`Android/data/<包名>/files/Download/`）：
 * 该目录从 API 19 起写入不需要存储权限，卸载应用时随包清理，不会在用户相册 /
 * 下载目录里留下垃圾。
 *
 * 「安装未知应用」在 Android 8 起是**按应用授权**的：没有授权时系统安装器会直接
 * 拒绝，所以先检查 `canRequestPackageInstalls()`，未授权就跳授权页并明确告知用户
 * 回来后再点一次——不假装下载成功，也不偷偷把用户丢到浏览器。
 */
@TauriPlugin
class UpdatePlugin(private val activity: Activity) : Plugin(activity) {

    /** 正在等待完成的那次下载；为空表示当前没有监听 */
    private var pendingReceiver: BroadcastReceiver? = null

    /**
     * 最近一次入队的下载 id 与安装包文件名。
     *
     * Tauri 插件实例随 Activity 重建而重建（转屏、深杀进程再回来），这两个字段
     * 只存内存的话进度查询会永远 idle，用户只能重新点「立即更新」再下一遍。
     * 所以同步写进 SharedPreferences，实例重建后先从这里恢复。
     */
    @Volatile
    private var activeDownloadId: Long = -1

    @Volatile
    private var activeApkName: String? = null

    /** 下载完成后「复制 → 校验 → 拉安装器」的失败原因；非空时前端把它当失败展示 */
    @Volatile
    private var finalizeError: String = ""

    /** 安装器已成功调起；前端见到 ready 就停止轮询 */
    @Volatile
    private var installReady: Boolean = false

    /** 已进入 finalize 的下载单：完成广播与进度轮询都会触发，这里保证只跑一次 */
    @Volatile
    private var finalizingId: Long = -1

    private val prefs: SharedPreferences by lazy {
        activity.getSharedPreferences("qingqian_update", Context.MODE_PRIVATE)
    }

    private fun rememberActive(downloadId: Long, name: String) {
        prefs.edit().putLong(KEY_DOWNLOAD_ID, downloadId).putString(KEY_APK_NAME, name).apply()
    }

    private fun clearActive() {
        activeDownloadId = -1
        activeApkName = null
        finalizingId = -1
        prefs.edit().clear().apply()
    }

    /** 插件实例重建后从 SharedPreferences 恢复上一次的下载单 */
    private fun restoreActiveDownload() {
        if (activeDownloadId > 0 || installReady || finalizeError.isNotEmpty()) return
        val id = prefs.getLong(KEY_DOWNLOAD_ID, -1L)
        val name = prefs.getString(KEY_APK_NAME, null)
        if (id <= 0 || name.isNullOrEmpty()) return
        activeDownloadId = id
        activeApkName = name
    }

    /** 当前活动下载对应的私有目录安装包；恢复不出就返回 null */
    private fun activeFile(): File? {
        val name = activeApkName ?: return null
        val dir = activity.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
            ?: return null
        return File(dir, name)
    }

    @Command
    fun install(invoke: Invoke) {
        val args = invoke.parseArgs(InstallApkArgs::class.java)

        if (args.url.isEmpty()) {
            invoke.reject("更新包地址为空")
            return
        }

        // 系统级开关：未允许本应用安装 APK 时，后面调起安装器只会被拦下
        if (!activity.packageManager.canRequestPackageInstalls()) {
            openUnknownSourcesSettings()
            invoke.reject("请先允许「青签」安装未知应用，返回后再次点击「立即更新」")
            return
        }

        val file = apkFile(args.version)

        // 已经下载过完整安装包：直接进安装器，不再重复消耗流量。
        // 文件存在但解析不出 APK（上次下载中断 / 被截断）时删掉重新下载。
        if (file.exists()) {
            if (isValidApk(file)) {
                clearActive()
                launchInstaller(file)
                invoke.resolve(JSObject())
                return
            }
            file.delete()
        }

        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
        if (manager == null) {
            invoke.reject("系统下载服务不可用")
            return
        }

        // 上一次失败可能留下同名的半截文件；DownloadManager 遇到已存在目标会直接失败
        runCatching {
            File(
                Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS),
                file.name,
            ).delete()
        }

        // 必须落到公共 Downloads：MIUI 的 xunlei DownloadManager 对
        // setDestinationInExternalFilesDir 会在 startTask 里 new File(null) 直接 NPE
        // （日志：Exception for id ...: null → UNKNOWN_ERROR）。
        // 下载完成后统一复制回应用私有目录，再交给 FileProvider 安装。
        val request = DownloadManager.Request(Uri.parse(args.url))
            .setTitle("青签 ${args.version}")
            .setDescription("正在下载更新包")
            .setMimeType("application/vnd.android.package-archive")
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
            .setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, file.name)

        val downloadId = try {
            manager.enqueue(request)
        } catch (e: Exception) {
            Log.w("UpdatePlugin", "enqueue failed", e)
            invoke.reject("启动下载失败: ${e.message}")
            return
        }
        activeDownloadId = downloadId
        activeApkName = file.name
        // 新的一单开始：清掉上一单的 finalize 残留状态
        finalizeError = ""
        installReady = false
        finalizingId = -1
        rememberActive(downloadId, file.name)
        Log.d("UpdatePlugin", "download enqueued id=$downloadId file=${file.name}")
        watchDownload(downloadId, file)

        val result = JSObject()
        result.put("status", "downloading")
        result.put("downloadId", downloadId)
        invoke.resolve(result)
    }

    /**
     * 进度查询：前端每 500ms 拉一次，避免为了一个进度条引入 WebView 事件通道。
     *
     * 除进度外，这里还是「下载完成 → 安装」的第二触发点：完成广播可能在状态
     * 还没落库时到达而被忽略（那是一条广播，错过就没了），轮询在 500ms 内看到
     * STATUS_SUCCESSFUL 就把 finalize 补上——广播与轮询谁先确认成功都行，
     * [finalizeDownload] 幂等。finalize 的结果也通过这里的 status/error 带回：
     * ready = 安装器已调起，failed + error = 复制/校验/调起失败，前端据此恢复按钮。
     */
    @Command
    fun progress(invoke: Invoke) {
        val result = JSObject()
        restoreActiveDownload()
        if (finalizeError.isNotEmpty()) {
            result.put("status", "failed")
            result.put("downloaded", 0L)
            result.put("total", 0L)
            result.put("percent", 0)
            result.put("error", finalizeError)
            invoke.resolve(result)
            return
        }
        if (installReady) {
            result.put("status", "ready")
            result.put("downloaded", 0L)
            result.put("total", 0L)
            result.put("percent", 100)
            result.put("error", "")
            invoke.resolve(result)
            return
        }
        if (activeDownloadId <= 0) {
            result.put("status", "idle")
            result.put("downloaded", 0L)
            result.put("total", 0L)
            result.put("percent", 0)
            result.put("error", "")
            invoke.resolve(result)
            return
        }
        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
        if (manager == null) {
            invoke.reject("系统下载服务不可用")
            return
        }
        manager.query(DownloadManager.Query().setFilterById(activeDownloadId)).use { cursor ->
            if (!cursor.moveToFirst()) {
                // 这一单已从 DownloadManager 消失（被清理）：恢复出来的 id 已无意义
                clearActive()
                result.put("status", "idle")
                result.put("downloaded", 0L)
                result.put("total", 0L)
                result.put("percent", 0)
                result.put("error", "")
                invoke.resolve(result)
                return
            }
            val status = cursor.getInt(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_STATUS),
            )
            val downloaded = cursor.getLong(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR),
            )
            val total = cursor.getLong(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_TOTAL_SIZE_BYTES),
            )
            val reason = cursor.getInt(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_REASON),
            )
            val percent = if (total > 0) (downloaded * 100 / total).toInt() else 0
            when (status) {
                DownloadManager.STATUS_SUCCESSFUL -> {
                    // 广播竞态的自愈：看到成功就补上「复制 → 校验 → 拉安装器」，
                    // finalizingId 保证广播路径已经触发过时不重跑
                    if (finalizingId != activeDownloadId) {
                        val file = activeFile()
                        val id = activeDownloadId
                        if (file != null && id > 0) {
                            finalizingId = id
                            // 捕获快照而不是属性本身：finalize 里 clearActive 会改写它
                            Thread { finalizeDownload(id, file) }.start()
                        } else {
                            finalizeError = "更新包文件信息丢失，请重新下载"
                            clearActive()
                        }
                    }
                    result.put("status", "installing")
                    result.put("downloaded", downloaded)
                    result.put("total", total)
                    result.put("percent", 100)
                    result.put("error", "")
                }
                DownloadManager.STATUS_FAILED -> {
                    clearActive()
                    result.put("status", "failed")
                    result.put("downloaded", downloaded)
                    result.put("total", total)
                    result.put("percent", percent)
                    result.put("error", reasonText(reason))
                }
                else -> {
                    result.put("status", statusName(status))
                    result.put("downloaded", downloaded)
                    result.put("total", total)
                    result.put("percent", percent)
                    result.put("error", "")
                }
            }
            invoke.resolve(result)
        }
    }

    /**
     * 监听这一次下载的完成广播。
     *
     * 只按 `EXTRA_DOWNLOAD_ID` 匹配自己那一单：同一时间系统里可能有别人的下载，
     * 收到别人的完成广播就弹安装器会把用户吓一跳。
     */
    private fun watchDownload(downloadId: Long, file: File) {
        unregisterWatch()

        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.action != DownloadManager.ACTION_DOWNLOAD_COMPLETE) return
                if (intent.getLongExtra(DownloadManager.EXTRA_DOWNLOAD_ID, -1L) != downloadId) return

                // 广播是可伪造的（接收器必须是 EXPORTED，见下面的注册说明）：
                // 先向 DownloadManager 核实这一单的真实状态，只有真正成功才进安装器。
                when (downloadStatus(downloadId)) {
                    DownloadManager.STATUS_SUCCESSFUL -> {
                        unregisterWatch()
                        // 复制 30MB+ 的 APK 不能放在广播主线程里，否则直接 ANR。
                        // 这里只负责触发，成败通过 progress 的 status/error 回给前端
                        Thread { finalizeDownload(downloadId, file) }.start()
                    }
                    DownloadManager.STATUS_FAILED -> {
                        unregisterWatch()
                        file.delete()
                        finalizeError = reasonText(downloadReason(downloadId))
                        runCatching {
                            (activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager)
                                ?.remove(downloadId)
                        }
                        clearActive()
                        Log.w("UpdatePlugin", "download failed id=$downloadId reason=$finalizeError")
                        Toast.makeText(activity, "更新包下载失败：$finalizeError", Toast.LENGTH_LONG).show()
                    }
                    // 还在下载 / 状态还没落库（广播与 DB 更新有竞态）：等下一轮
                    // progress 轮询（500ms）看到 STATUS_SUCCESSFUL 时补上 finalize，
                    // 这条广播错过了也没关系——那是广播本身的一次性特性决定的
                    else -> Unit
                }
            }
        }

        // 必须用 EXPORTED：DownloadManager 的完成广播由「下载管理器」这个独立的高权限
        // 系统应用发出，NOT_EXPORTED 的接收器收不到高权限应用的广播（Android 官方
        // 广播概览对此有明确说明）。代价是别的应用也能发同名广播，所以上面用下载
        // 状态查询做校验，伪造的广播会被识别成「还在下载」而忽略。
        ContextCompat.registerReceiver(
            activity.applicationContext,
            receiver,
            IntentFilter(DownloadManager.ACTION_DOWNLOAD_COMPLETE),
            ContextCompat.RECEIVER_EXPORTED,
        )
        pendingReceiver = receiver
    }

    /**
     * 「下载完成」后的收尾：复制回私有目录 → 校验 → 清理下载条目 → 调起安装器。
     *
     * 完成广播与进度轮询两条路径都会进到这里，全程幂等：
     * - 失败：把原因写进 [finalizeError]（前端通过 progress 读到，界面恢复按钮），
     *   并清掉这一单——否则轮询看到的永远是 SUCCESSFUL，界面卡死；
     * - 成功：置 [installReady]，前端见到 ready 停止轮询。
     * 必须在后台线程调用（复制 30MB+），内部需要 UI 线程的部分自己切换。
     */
    private fun finalizeDownload(downloadId: Long, file: File) {
        val copied = copyDownloadedApk(downloadId, file)
        val valid = copied != null && isValidApk(file)
        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
        if (!valid) {
            file.delete()
            runCatching { manager?.remove(downloadId) }
            Log.w("UpdatePlugin", "downloaded file invalid id=$downloadId")
            finalizeError = "更新包下载失败，请重试"
            clearActive()
            return
        }
        // 公共 Downloads 里的副本已经复制回私有目录，删掉这一单避免重复占用
        runCatching { manager?.remove(downloadId) }
        clearActive()
        activity.runOnUiThread {
            // 不用 toast 静默吞掉失败：调起失败要让前端界面看到原因
            if (launchInstaller(file)) {
                installReady = true
            } else {
                finalizeError = "无法打开系统安装界面，请重试"
            }
        }
    }

    /** 查询某一单下载的真实状态；查不到返回 -1 */
    private fun downloadStatus(downloadId: Long): Int {
        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
            ?: return -1
        manager.query(DownloadManager.Query().setFilterById(downloadId)).use { cursor ->
            if (!cursor.moveToFirst()) return -1
            return cursor.getInt(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_STATUS),
            )
        }
    }

    /** 失败原因码（DownloadManager.COLUMN_REASON）；查不到返回 -1 */
    private fun downloadReason(downloadId: Long): Int {
        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
            ?: return -1
        manager.query(DownloadManager.Query().setFilterById(downloadId)).use { cursor ->
            if (!cursor.moveToFirst()) return -1
            return cursor.getInt(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_REASON),
            )
        }
    }

    /**
     * 把公共 Downloads 里的下载结果复制到应用私有目录。
     *
     * 公共目录的 `file://` 路径在 Android 11+ 不一定能直接读，优先用
     * `getUriForDownloadedFile` 拿 content://；两者都拿不到就返回 null。
     */
    private fun copyDownloadedApk(downloadId: Long, dest: File): File? {
        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
            ?: return null
        // 依次尝试：系统给的 content://、DB 里的 local_uri、my_downloads 兜底。
        // MIUI 的 local_uri 有时是 file:///storage/emulated/0/Download/...，
        // Android 11+ 直接按路径读会被 scoped storage 拒绝，所以 content 优先。
        val candidates = listOfNotNull(
            manager.getUriForDownloadedFile(downloadId),
            localUri(downloadId),
            Uri.parse("content://downloads/my_downloads/$downloadId"),
        )
        dest.parentFile?.mkdirs()
        for (uri in candidates) {
            try {
                val input = if (uri.scheme == "file") {
                    val source = uri.path?.let(::File) ?: continue
                    if (!source.isFile) continue
                    FileInputStream(source)
                } else {
                    activity.contentResolver.openInputStream(uri) ?: continue
                }
                input.use { from -> FileOutputStream(dest).use { to -> from.copyTo(to) } }
                if (dest.length() > 0) return dest
            } catch (e: Exception) {
                Log.w("UpdatePlugin", "copy downloaded apk failed uri=$uri", e)
            }
        }
        return null
    }

    private fun localUri(downloadId: Long): Uri? {
        val manager = activity.getSystemService(Context.DOWNLOAD_SERVICE) as? DownloadManager
            ?: return null
        manager.query(DownloadManager.Query().setFilterById(downloadId)).use { cursor ->
            if (!cursor.moveToFirst()) return null
            val value = cursor.getString(
                cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_LOCAL_URI),
            )
            return value?.takeIf { it.isNotEmpty() }?.let(Uri::parse)
        }
    }

    private fun statusName(status: Int): String = when (status) {
        DownloadManager.STATUS_PENDING -> "pending"
        DownloadManager.STATUS_RUNNING -> "downloading"
        DownloadManager.STATUS_PAUSED -> "paused"
        DownloadManager.STATUS_SUCCESSFUL -> "successful"
        DownloadManager.STATUS_FAILED -> "failed"
        else -> "unknown"
    }

    private fun reasonText(reason: Int): String = when (reason) {
        DownloadManager.ERROR_INSUFFICIENT_SPACE -> "存储空间不足"
        DownloadManager.ERROR_FILE_ERROR -> "文件写入失败"
        DownloadManager.ERROR_HTTP_DATA_ERROR -> "网络中断"
        DownloadManager.ERROR_UNHANDLED_HTTP_CODE -> "服务器返回异常"
        DownloadManager.ERROR_CANNOT_RESUME -> "无法续传"
        DownloadManager.ERROR_TOO_MANY_REDIRECTS -> "重定向过多"
        DownloadManager.ERROR_FILE_ALREADY_EXISTS -> "文件已存在"
        else -> "错误码 $reason"
    }

    private fun unregisterWatch() {
        val receiver = pendingReceiver ?: return
        pendingReceiver = null
        activity.applicationContext.unregisterReceiver(receiver)
    }

    /** 交给系统安装器；APK 通过 FileProvider 以 content:// 暴露，不能直接传 file:// */
    private fun launchInstaller(file: File): Boolean {
        // 系统安装器本身也会拒绝跨签名覆盖安装；这里先拦一次，
        // 是为了给出明确提示，并且不把一个来路不明的 APK 留在用户目录里
        val mismatch = signatureMismatch(file)
        if (mismatch != null) {
            file.delete()
            Toast.makeText(activity, mismatch, Toast.LENGTH_LONG).show()
            return false
        }
        val uri = try {
            FileProvider.getUriForFile(
                activity,
                "${activity.packageName}.fileprovider",
                file,
            )
        } catch (e: Exception) {
            Log.w("UpdatePlugin", "fileprovider uri failed for ${file.name}", e)
            return false
        }
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            // 接收方是系统安装器（另一个任务），必须有 NEW_TASK
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        return try {
            activity.startActivity(intent)
            true
        } catch (e: Exception) {
            Log.w("UpdatePlugin", "start installer failed", e)
            false
        }
    }

    private fun openUnknownSourcesSettings() {
        val intent = Intent(
            Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
            Uri.parse("package:${activity.packageName}"),
        )
        activity.startActivity(intent)
    }

    /**
     * 下载落点。文件名带版本号：不同版本的包互不覆盖，升级到又回退时也不会拿错包。
     */
    private fun apkFile(version: String): File {
        val safe = version.replace(Regex("[^0-9A-Za-z._-]"), "_")
        if (safe.isEmpty()) {
            throw IllegalArgumentException("版本号为空，无法确定安装包文件名")
        }
        val dir = activity.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
            ?: throw IllegalStateException("外部私有目录不可用，无法保存更新包")
        return File(dir, "qingqian-$safe.apk")
    }

    /** 更新包与当前应用的签名是否一致；一致返回 null */
    @Suppress("DEPRECATION")
    private fun signatureMismatch(file: File): String? {
        val archive = activity.packageManager.getPackageArchiveInfo(
            file.absolutePath,
            PackageManager.GET_SIGNING_CERTIFICATES,
        ) ?: return "更新包无法解析"
        val candidate = archive.signingInfo?.apkContentsSigners?.firstOrNull()
            ?: return "更新包没有签名信息"
        val current = activity.packageManager.getPackageInfo(
            activity.packageName,
            PackageManager.GET_SIGNING_CERTIFICATES,
        ).signingInfo?.apkContentsSigners?.firstOrNull()
            ?: return "无法读取当前安装包签名"
        return if (sha256(candidate.toByteArray()) == sha256(current.toByteArray())) {
            null
        } else {
            "更新包签名与当前应用不一致，已删除"
        }
    }

    private fun sha256(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256")
            .digest(bytes)
            .joinToString("") { "%02x".format(it) }

    /**
     * 能不能按 APK 解析出来，是判断「下载完整」最直接的依据：
     * 只看文件存在会把半截包当成成品交给安装器。
     *
     * 这里用 `getPackageArchiveInfo(String, Int)`；API 33 起推荐 File 重载，
     * 但本项目 minSdk 26，且这个重载在所有目标版本上都可用，不需要版本分支。
     */
    @Suppress("DEPRECATION")
    private fun isValidApk(file: File): Boolean =
        file.isFile &&
            file.length() > 0 &&
            activity.packageManager.getPackageArchiveInfo(file.absolutePath, 0) != null

    private companion object {
        private const val KEY_DOWNLOAD_ID = "downloadId"
        private const val KEY_APK_NAME = "apkName"
    }
}
