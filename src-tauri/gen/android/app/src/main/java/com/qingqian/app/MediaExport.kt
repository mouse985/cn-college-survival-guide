package com.qingqian.app

import android.content.ContentValues
import android.content.Context
import android.os.Environment
import android.provider.MediaStore
import org.json.JSONObject
import java.io.File

/**
 * 把工具产物复制一份到系统「下载/青签」。
 *
 * 走 MediaStore 而不是直接写 `/sdcard`：从 Android 10 起直接写公共目录需要
 * 「所有文件访问权限」，那是商店审核的白名单用途（文件管理器、备份、杀毒等），
 * 青签不在其中；而 `Downloads` 集合允许应用免权限登记自己的文件，路径分配、
 * 重名去重都由系统负责。
 *
 * 只做副本：上传仍读应用内部的产物文件，导出失败不影响作答。
 */
object MediaExport {
    private const val SUB_DIR = "青签"

    /**
     * @param body 工具回执 JSON（`{ok, content, error}`）；只有带 `file` 字段才导出，
     *             docx 这类产文件的工具才需要；无产物回执天然跳过
     * @return 成功时返回相对路径（`青签/xxx.docx`），跳过或失败返回 null
     */
    fun export(context: Context, body: String): String? {
        val src = sourceFile(body) ?: return null
        return try {
            insert(context, src)
        } catch (t: Throwable) {
            AgentBridge.log("导出失败 path=${src.absolutePath} error=${t.message}")
            null
        }
    }

    /** 从回执里取产物路径；不成功或文件不存在都不导出 */
    private fun sourceFile(body: String): File? {
        val json = try {
            JSONObject(body)
        } catch (t: Throwable) {
            return null
        }
        if (!json.optBoolean("ok")) return null
        val path = json.optString("file")
        if (path.isEmpty()) return null
        val file = File(path)
        return if (file.isFile) file else null
    }

    private fun insert(context: Context, src: File): String {
        val resolver = context.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, src.name)
            put(MediaStore.Downloads.MIME_TYPE, mimeOf(src.name))
            // 用 DIRECTORY_DOWNLOADS 拼，不写死 /sdcard：不同 ROM 的挂载点并不一致
            put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/$SUB_DIR")
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw IllegalStateException("系统未分配下载目录条目")
        try {
            val out = resolver.openOutputStream(uri)
                ?: throw IllegalStateException("无法打开下载条目的写入流")
            out.use { stream -> src.inputStream().use { it.copyTo(stream) } }
            // 写完才把 IS_PENDING 置 0：在此之前文件对其它应用不可见，
            // 用户不会在文件管理器里看到半个文件
            val done = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
            resolver.update(uri, done, null, null)
        } catch (t: Throwable) {
            // 半成品留在下载目录里比没有更糟，删掉再往上抛
            resolver.delete(uri, null, null)
            throw t
        }
        return "$SUB_DIR/${src.name}"
    }

    private fun mimeOf(name: String): String = when {
        name.endsWith(".docx", true) ->
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document"

        name.endsWith(".png", true) -> "image/png"
        else -> "application/octet-stream"
    }
}
