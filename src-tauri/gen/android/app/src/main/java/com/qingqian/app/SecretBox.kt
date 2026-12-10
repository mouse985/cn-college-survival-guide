package com.qingqian.app

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * 本地凭证的数据密钥（DEK）。
 *
 * 主密钥由 AndroidKeyStore 生成，**不可导出**：它只在 TEE/StrongBox 里参与运算，
 * 应用进程拿到的只是密钥句柄。真正用来加密文件的是这里生成并包裹的 32 字节 DEK。
 *
 * 两个进程（主进程与 `:core`）都调用同一个方法：Keystore 别名属于应用 UID，
 * 两边解出来的是同一把 DEK，不需要任何跨进程传钥匙的通道。
 *
 * 文件 `.qq_dek` 的结构是 `12 字节 GCM IV || 密文`。即使被拷走，
 * 离开这台设备（或这个应用 UID）也无法用 Keystore 解开。
 *
 * 失败策略：任何异常直接抛出，绝不回退到「生成新 DEK 覆盖旧文件」或明文——
 * 前者会让已有凭证永久无法解密，后者等于没有加密。由调用方决定如何提示用户。
 */
object SecretBox {
    private const val KEYSTORE = "AndroidKeyStore"
    private const val ALIAS = "qq.master.v1"
    private const val DEK_FILE = ".qq_dek"
    private const val DEK_BYTES = 32
    private const val IV_BYTES = 12
    private const val TAG_BITS = 128
    private const val TRANSFORMATION = "AES/GCM/NoPadding"

    @Synchronized
    fun getOrCreateDek(context: Context): ByteArray {
        val master = masterKey()
        val file = File(context.filesDir, DEK_FILE)
        if (file.exists()) {
            return unwrap(master, file.readBytes())
        }
        val dek = ByteArray(DEK_BYTES).also { SecureRandom().nextBytes(it) }
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, master)
        val iv = cipher.iv
        require(iv.size == IV_BYTES) { "Keystore 返回了异常长度的 IV: ${iv.size}" }
        val wrapped = iv + cipher.doFinal(dek)

        val tmp = File(context.filesDir, "$DEK_FILE.tmp")
        tmp.writeBytes(wrapped)
        check(tmp.renameTo(file)) { "写入 DEK 文件失败" }
        return dek
    }

    private fun unwrap(master: SecretKey, raw: ByteArray): ByteArray {
        require(raw.size > IV_BYTES) { "DEK 文件损坏（长度 ${raw.size}）" }
        val iv = raw.copyOfRange(0, IV_BYTES)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, master, GCMParameterSpec(TAG_BITS, iv))
        return cipher.doFinal(raw, IV_BYTES, raw.size - IV_BYTES)
    }

    private fun masterKey(): SecretKey {
        val keyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        (keyStore.getKey(ALIAS, null) as? SecretKey)?.let { return it }

        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(
                ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
        )
        return generator.generateKey()
    }
}
