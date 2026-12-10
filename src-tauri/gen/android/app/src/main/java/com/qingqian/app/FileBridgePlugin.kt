package com.qingqian.app

import android.app.Activity
import android.content.ContentValues
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import androidx.activity.result.ActivityResult
import java.io.File
import java.util.UUID

/**
 * 文件桥：Rust 侧经 run_mobile_plugin 调用。
 *
 * - pickFiles：系统文件选择器（可多选），选中项复制到应用缓存后返回真实路径；
 * - saveToDownloads：写入公共「下载/青签」（Android 10+ 走 MediaStore）。
 */

/** saveToDownloads 入参：临时文件路径 + 展示用文件名 */
@InvokeArg
class SaveToDownloadsArgs {
    var path: String = ""
    var name: String = "file"
}

@TauriPlugin
class FileBridgePlugin(private val activity: Activity) : Plugin(activity) {

    /** 系统文件选择器（可多选）。选中项复制到应用缓存，返回真实路径给 Rust 读。 */
    @Command
    fun pickFiles(invoke: Invoke) {
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            type = "*/*"
            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        }
        startActivityForResult(invoke, intent, "onPickFiles")
    }

    @ActivityCallback
    fun onPickFiles(invoke: Invoke, result: ActivityResult) {
        val arr = JSArray()
        if (result.resultCode != Activity.RESULT_OK) {
            // 用户取消：仍返回 { files: [] }，让 Rust 侧拿到的类型保持一致
            val empty = JSObject()
            empty.put("files", arr)
            invoke.resolve(empty)
            return
        }
        val data = result.data
        val uris = mutableListOf<Uri>()
        data?.clipData?.let { clip ->
            for (i in 0 until clip.itemCount) {
                uris.add(clip.getItemAt(i).uri)
            }
        }
        if (uris.isEmpty() && data?.data != null) {
            data.data?.let { uris.add(it) }
        }
        try {
            for (uri in uris) {
                val name = queryName(uri) ?: "file"
                val dir = File(activity.cacheDir, "picked-files")
                dir.mkdirs()
                val dest = File(dir, "${UUID.randomUUID()}_$name")
                activity.contentResolver.openInputStream(uri)?.use { input ->
                    dest.outputStream().use { output -> input.copyTo(output) }
                } ?: throw IllegalStateException("无法读取所选文件")
                val obj = JSObject()
                obj.put("name", name)
                obj.put("path", dest.absolutePath)
                obj.put("size", dest.length())
                arr.put(obj)
            }
            // Tauri 的 invoke.resolve 只接受 JSObject：数组要挂在 "files" 字段下
            val out = JSObject()
            out.put("files", arr)
            invoke.resolve(out)
        } catch (e: Throwable) {
            invoke.reject("读取所选文件失败：${e.message}")
        }
    }

    /** 把 Rust 已下载到缓存的临时文件写入公共「下载/青签」，返回展示路径。 */
    @Command
    fun saveToDownloads(invoke: Invoke) {
        val args = invoke.parseArgs(SaveToDownloadsArgs::class.java)
        val path = args.path
        val name = args.name
        if (path.isBlank()) {
            invoke.reject("缺少文件路径")
            return
        }
        val src = File(path)
        if (!src.isFile) {
            invoke.reject("临时文件不存在：$path")
            return
        }
        try {
            val display = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                saveViaMediaStore(src, name)
                "下载/青签"
            } else {
                // Android 9 及以下没有分区存储：写应用外部下载目录（无需权限）
                val dir = File(
                    activity.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS),
                    "青签",
                )
                dir.mkdirs()
                src.copyTo(File(dir, name), overwrite = true)
                dir.absolutePath
            }
            val obj = JSObject()
            obj.put("dir", display)
            invoke.resolve(obj)
        } catch (e: Throwable) {
            invoke.reject("保存到下载目录失败：${e.message}")
        }
    }

    private fun saveViaMediaStore(src: File, name: String) {
        val resolver = activity.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, guessMime(name))
            put(
                MediaStore.MediaColumns.RELATIVE_PATH,
                "${Environment.DIRECTORY_DOWNLOADS}/青签",
            )
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw IllegalStateException("无法创建下载条目")
        try {
            resolver.openOutputStream(uri)?.use { out ->
                src.inputStream().use { input -> input.copyTo(out) }
            } ?: throw IllegalStateException("无法打开下载输出流")
            values.clear()
            values.put(MediaStore.MediaColumns.IS_PENDING, 0)
            resolver.update(uri, values, null, null)
        } catch (e: Throwable) {
            resolver.delete(uri, null, null)
            throw e
        }
    }

    private fun queryName(uri: Uri): String? {
        activity.contentResolver.query(uri, null, null, null, null)?.use { cursor ->
            val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (idx >= 0 && cursor.moveToFirst()) {
                return cursor.getString(idx)
            }
        }
        return uri.lastPathSegment
    }

    private fun guessMime(name: String): String {
        val ext = name.substringAfterLast('.', "").lowercase()
        return when (ext) {
            "jpg", "jpeg" -> "image/jpeg"
            "png" -> "image/png"
            "gif" -> "image/gif"
            "mp4" -> "video/mp4"
            "mp3" -> "audio/mpeg"
            "pdf" -> "application/pdf"
            "zip" -> "application/zip"
            "txt" -> "text/plain"
            "apk" -> "application/vnd.android.package-archive"
            else -> "application/octet-stream"
        }
    }
}
