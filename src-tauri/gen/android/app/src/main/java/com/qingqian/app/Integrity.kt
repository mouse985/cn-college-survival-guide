package com.qingqian.app

import android.content.Context
import android.content.pm.PackageManager
import java.security.MessageDigest

/**
 * 安装包签名校验。
 *
 * 重打包者只能用自己的证书重新签名，指纹必然与这里不一致。
 * 这挡住的是「改包后重新分发」，挡不住 root 设备上对进程的注入——
 * 后者不在本轮范围（用户已确认不做反调试/反 Frida）。
 *
 * debug 包直接放行：开发签名与正式签名不同，而且 debug 包本来就是可调试的。
 */
object Integrity {
    /** 正式签名证书 SHA-256（小写十六进制，无冒号） */
    private const val EXPECTED =
        "9830587e2b3c168f4ba2e9c950d127c147e229bfe7d7b80c04805089eaba36c7"

    fun status(context: Context): Pair<Boolean, String> {
        if (BuildConfig.DEBUG) {
            return true to ""
        }
        return try {
            val info = context.packageManager.getPackageInfo(
                context.packageName,
                PackageManager.GET_SIGNING_CERTIFICATES,
            )
            val signature = info.signingInfo?.apkContentsSigners?.firstOrNull()
                ?: return false to "无法读取签名证书"
            val actual = MessageDigest.getInstance("SHA-256")
                .digest(signature.toByteArray())
                .joinToString("") { "%02x".format(it) }
            if (actual == EXPECTED) {
                true to ""
            } else {
                false to "签名指纹不一致"
            }
        } catch (e: Exception) {
            false to "读取签名证书失败: ${e.message}"
        }
    }
}
