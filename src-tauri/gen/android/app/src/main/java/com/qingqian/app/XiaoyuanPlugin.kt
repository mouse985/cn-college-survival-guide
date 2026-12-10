package com.qingqian.app

import android.app.Activity
import android.content.pm.ActivityInfo
import android.os.StatFs
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.util.zip.ZipInputStream

/** 运行期只认这三个加密字库，和桌面端完全一致 */
private val BIN_NAMES = listOf("synth.bin", "synth2.bin", "dirt.bin")

/** 三个 bin 约 66.5 MiB；预留余量，空间不足时直接报错，不写半份数据 */
private const val REQUIRED_FREE_BYTES = 96L * 1024 * 1024

/** 流式复制缓冲区：不把 60 多 MB 的包读进内存 */
private const val COPY_BUFFER_SIZE = 64 * 1024

/** 字库包头部：magic "QXYG" + u16 LE version=1，与 Rust `glyph/pack.rs` 一致 */
private const val PACK_HEADER_LEN = 32
private const val PACK_VERSION = 1

/** setOrientation 入参："landscape" = 锁横屏，"portrait" = 交还系统自动旋转 */
@InvokeArg
class OrientationArgs {
    var orientation: String = "portrait"
}

/**
 * 校园撰写（手写稿）的数据目录。
 *
 * 和桌面端一致：转换器只认加密字库 bin（synth.bin / synth2.bin / dirt.bin）。
 * Gradle 构建时把三个 bin 打成 assets/xiaoyuan-data.zip；安卓首次使用时由这里
 * 解压到 filesDir/xiaoyuan-data，之后 Rust 就像桌面端一样直接读目录里的 bin。
 *
 * ## 解压策略
 *
 * 1. 先解到临时目录 xiaoyuan-data.tmp，正式目录此时不存在；
 * 2. 逐个校验 bin 的存在、长度、magic 与版本号；
 * 3. 全部通过后才把临时目录改名为正式目录（同盘 rename，原子替换）。
 * 任何一步失败都删掉临时目录，正式目录保持"没有数据"，下次进入自动重试，
 * 绝不会把半份数据交给转换器。解压是流式的，不把 60 多 MB 读进内存；
 * 成功后应用存储里只有三个 bin，不会留下 zip。
 */
@TauriPlugin
class XiaoyuanPlugin(private val activity: Activity) : Plugin(activity) {

    private val lock = Any()

    private fun binsReady(dir: File): Boolean = BIN_NAMES.all { File(dir, it).isFile }

    /** filesDir 剩余空间；取不到返回 -1，按"未知"处理，不阻断解压 */
    private fun freeBytes(): Long = try {
        val stat = StatFs(activity.filesDir.absolutePath)
        stat.availableBlocksLong * stat.blockSizeLong
    } catch (_: Exception) {
        -1L
    }

    /**
     * 校验一个 bin 是否像 Rust 端认识的字库包。
     *
     * 只做低成本的结构检查（长度 + magic + version）；索引/载荷的完整解析
     * 仍由 Rust 的 GlyphPack 负责。这里的目标是拦住截断、写坏或不是本格式的
     * 文件，避免把不可用的数据交给转换器。
     */
    private fun looksLikePack(file: File, expectedSize: Long): Boolean {
        if (!file.isFile) return false
        val length = file.length()
        if (length < PACK_HEADER_LEN) return false
        if (expectedSize >= 0 && length != expectedSize) return false
        val header = ByteArray(6)
        file.inputStream().use { input ->
            var offset = 0
            while (offset < header.size) {
                val read = input.read(header, offset, header.size - offset)
                if (read < 0) return false
                offset += read
            }
        }
        if (header[0] != 'Q'.code.toByte() ||
            header[1] != 'X'.code.toByte() ||
            header[2] != 'Y'.code.toByte() ||
            header[3] != 'G'.code.toByte()
        ) {
            return false
        }
        val version = (header[4].toInt() and 0xff) or ((header[5].toInt() and 0xff) shl 8)
        return version == PACK_VERSION
    }

    /** 把包内的 zip 流式解到 staging；只接受三个已知文件名，杜绝 zip-slip 与夹带 */
    private fun extractTo(staging: File) {
        val seen = HashSet<String>()
        activity.assets.open("xiaoyuan-data.zip").use { raw ->
            ZipInputStream(raw).use { zip ->
                val buffer = ByteArray(COPY_BUFFER_SIZE)
                while (true) {
                    val entry = zip.nextEntry ?: break
                    if (entry.isDirectory) continue
                    if (entry.name !in BIN_NAMES) {
                        throw IllegalStateException("字库包含未知文件: ${entry.name}")
                    }
                    if (!seen.add(entry.name)) {
                        throw IllegalStateException("字库包条目重复: ${entry.name}")
                    }
                    val out = File(staging, entry.name)
                    out.outputStream().use { sink ->
                        while (true) {
                            val read = zip.read(buffer)
                            if (read < 0) break
                            sink.write(buffer, 0, read)
                        }
                    }
                    if (entry.size >= 0 && out.length() != entry.size) {
                        throw IllegalStateException("字库文件长度不符: ${entry.name}")
                    }
                }
            }
        }
        val missing = BIN_NAMES.filter { it !in seen }
        if (missing.isNotEmpty()) {
            throw IllegalStateException("字库包不完整，缺少 ${missing.joinToString()}")
        }
    }

    @Command
    fun extractData(invoke: Invoke) {
        val target = File(activity.filesDir, "xiaoyuan-data")
        if (binsReady(target)) {
            val out = JSObject()
            out.put("path", target.absolutePath)
            invoke.resolve(out)
            return
        }

        Thread {
            try {
                synchronized(lock) {
                    if (!binsReady(target)) {
                        // 旧内容（旧明文数据、半截文件）一律不要，先彻底清掉
                        if (target.exists() && !target.deleteRecursively()) {
                            throw IllegalStateException("无法清理旧字库目录")
                        }
                        val staging = File(activity.filesDir, "xiaoyuan-data.tmp")
                        if (staging.exists() && !staging.deleteRecursively()) {
                            throw IllegalStateException("无法清理临时目录")
                        }
                        val free = freeBytes()
                        if (free >= 0 && free < REQUIRED_FREE_BYTES) {
                            throw IllegalStateException(
                                "存储空间不足：需要 ${REQUIRED_FREE_BYTES / 1024 / 1024} MB，" +
                                    "可用 ${free / 1024 / 1024} MB"
                            )
                        }
                        if (!staging.mkdirs()) {
                            throw IllegalStateException("无法创建临时目录")
                        }
                        try {
                            extractTo(staging)
                            for (name in BIN_NAMES) {
                                if (!looksLikePack(File(staging, name), -1L)) {
                                    throw IllegalStateException("字库文件校验失败: $name")
                                }
                            }
                            if (!staging.renameTo(target)) {
                                throw IllegalStateException("字库目录替换失败")
                            }
                        } catch (error: Exception) {
                            staging.deleteRecursively()
                            throw error
                        }
                        // 成功：应用存储里只保留 bin，清掉可能残留的 zip
                        File(activity.filesDir, "xiaoyuan-data.zip")
                            .takeIf { it.isFile }
                            ?.delete()
                    }
                }
                activity.runOnUiThread {
                    val out = JSObject()
                    out.put("path", target.absolutePath)
                    invoke.resolve(out)
                }
            } catch (error: Exception) {
                activity.runOnUiThread {
                    invoke.reject("解压手写数据失败: ${error.message}")
                }
            }
        }.start()
    }

    /**
     * 窗口方向：校园撰写页是左右两栏布局，竖屏会把画布压扁，
     * 进入页面锁横屏（SENSOR_LANDSCAPE，横持左右方向跟随传感器），
     * 离开时回 UNSPECIFIED 交还系统自动旋转。清单不锁方向。
     */
    @Command
    fun setOrientation(invoke: Invoke) {
        val args = invoke.parseArgs(OrientationArgs::class.java)
        activity.runOnUiThread {
            activity.requestedOrientation = if (args.orientation == "landscape") {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
                ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
            invoke.resolve()
        }
    }
}
