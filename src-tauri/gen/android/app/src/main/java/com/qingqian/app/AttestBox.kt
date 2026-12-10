package com.qingqian.app

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.Signature
import java.security.spec.MGF1ParameterSpec
import javax.crypto.Cipher
import javax.crypto.spec.OAEPParameterSpec
import javax.crypto.spec.PSource

/**
 * 设备密钥：一把 RSA-2048，用于签名与解密。
 *
 * 私钥由 AndroidKeyStore 生成并保管，不导出到应用进程。
 *
 * 加解密使用 `RSA/ECB/OAEPPadding`。OAEP 与 MGF1 摘要统一取 SHA-1：
 * KeyMint 要求 MGF1 摘要落在密钥授权的 digest 集合内，SHA-1 是各实现都支持的组合。
 */
object AttestBox {
    private const val KEYSTORE = "AndroidKeyStore"
    private const val ALIAS = "qq.attest.v2"
    private const val KEY_SIZE = 2048
    private const val SIGN_ALGORITHM = "SHA256withRSA"
    private const val CIPHER = "RSA/ECB/OAEPPadding"

    private fun keyPair(): KeyPair {
        val keyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        val entry = keyStore.getEntry(ALIAS, null) as? KeyStore.PrivateKeyEntry

        if (entry != null) {
            return KeyPair(entry.certificate.publicKey, entry.privateKey)
        }

        val generator = KeyPairGenerator.getInstance(
            KeyProperties.KEY_ALGORITHM_RSA,
            KEYSTORE,
        )
        generator.initialize(
            KeyGenParameterSpec.Builder(
                ALIAS,
                KeyProperties.PURPOSE_SIGN or
                    KeyProperties.PURPOSE_VERIFY or
                    KeyProperties.PURPOSE_ENCRYPT or
                    KeyProperties.PURPOSE_DECRYPT,
            )
                .setKeySize(KEY_SIZE)
                .setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_SHA1)
                .setSignaturePaddings(KeyProperties.SIGNATURE_PADDING_RSA_PKCS1)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_RSA_OAEP)
                .build()
        )
        return generator.generateKeyPair()
    }

    /** X.509 SubjectPublicKeyInfo（DER） */
    @Synchronized
    fun publicKeyDer(): ByteArray = keyPair().public.encoded

    @Synchronized
    fun sign(data: ByteArray): ByteArray {
        val signature = Signature.getInstance(SIGN_ALGORITHM)
        signature.initSign(keyPair().private)
        signature.update(data)
        return signature.sign()
    }

    @Synchronized
    fun decrypt(ciphertext: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(CIPHER)
        val spec = OAEPParameterSpec(
            "SHA-1",
            "MGF1",
            MGF1ParameterSpec.SHA1,
            PSource.PSpecified.DEFAULT,
        )
        cipher.init(Cipher.DECRYPT_MODE, keyPair().private, spec)
        return cipher.doFinal(ciphertext)
    }
}
