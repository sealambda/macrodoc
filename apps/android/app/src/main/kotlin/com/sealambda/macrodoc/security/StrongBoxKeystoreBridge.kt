// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.security

import android.content.Context
import android.content.pm.PackageManager
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import android.os.CancellationSignal
import android.security.advancedprotection.AdvancedProtectionManager
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import androidx.activity.ComponentActivity
import androidx.core.content.edit
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.macrodoc_ffi.FfiVaultStatus
import uniffi.macrodoc_ffi.macrodocControlDrainHpkeIngress
import uniffi.macrodoc_ffi.macrodocControlIngressPublicKey
import uniffi.macrodoc_ffi.macrodocControlOpenOutbox
import uniffi.macrodoc_ffi.macrodocControlUnlockVault

/**
 * Titan StrongBox hardware keystore bridge for Pixel Android 17 (API 37):
 * - StrongBox-backed AES-256-GCM wrapping keys for K_vault (WhenUnlocked) & K_outbox (AFU).
 * - SK_ingress / PK_ingress derived deterministically in Rust from unlocked K_vault.
 * - 256-bit KEK_recovery generation & MDOCBAK1 encrypted backup/restore.
 * - Android 17 AdvancedProtectionManager diagnostics.
 */
class StrongBoxKeystoreBridge(private val context: Context) {
    companion object {
        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val PREFS_NAME = "com.sealambda.macrodoc.keystore.meta"
        private const val PREF_VAULT_UUID_HEX = "vault_uuid_hex"
        private const val PREF_PACK_CATALOG_URL = "pack_catalog_url"
        private const val PREF_PACK_PUBKEY_MINISIGN = "pack_pubkey_minisign"
        private const val BLOB_DIR_NAME = "keystore_blobs"
        private const val K_VAULT_BLOB = "k_vault.bin"
        private const val K_OUTBOX_BLOB = "k_outbox.bin"
        private const val TARGET_CONFIGS_BLOB = "target_configs.bin"

        const val VAULT_KEK_ALIAS = "com.sealambda.macrodoc.vault.kek.v1"
        const val OUTBOX_KEK_ALIAS = "com.sealambda.macrodoc.outbox.kek.v1"
        private const val GCM_TAG_BITS = 128
    }

    class SealedKeyBlob(
        val iv: ByteArray,
        val ciphertext: ByteArray,
    )

    data class UpdateSecurityDiagnostics(
        val hasStrongBox: Boolean,
        val biometricReady: Boolean,
        val advancedProtectionEnabled: Boolean,
        val diagnosticMessage: String,
    )

    private val keyStore: KeyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private val blobDir = File(context.filesDir, BLOB_DIR_NAME).apply { mkdirs() }

    fun hasStrongBoxFeature(): Boolean =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)

    fun ensureVaultUuidHex(): String {
        val existing = prefs.getString(PREF_VAULT_UUID_HEX, null)
        if (!existing.isNullOrBlank() && existing.length == 32) {
            return existing
        }
        val raw = ByteArray(16)
        SecureRandom().nextBytes(raw)
        val hex = bytesToHex(raw)
        prefs.edit { putString(PREF_VAULT_UUID_HEX, hex) }
        return hex
    }

    fun setVaultUuidHex(uuidHex: String) {
        val clean = uuidHex.trim().lowercase().replace("-", "")
        require(clean.length == 32) { "vaultUuidHex must be 32 hex chars" }
        prefs.edit { putString(PREF_VAULT_UUID_HEX, clean) }
    }

    fun savePackPairingConfig(catalogUrl: String, pubkeyMinisign: String) {
        prefs.edit {
            putString(PREF_PACK_CATALOG_URL, catalogUrl.trim())
            putString(PREF_PACK_PUBKEY_MINISIGN, pubkeyMinisign.trim())
        }
    }

    fun loadPackPairingConfig(): Pair<String, String>? {
        val url = prefs.getString(PREF_PACK_CATALOG_URL, null)?.trim().orEmpty()
        val key = prefs.getString(PREF_PACK_PUBKEY_MINISIGN, null)?.trim().orEmpty()
        if (url.isEmpty() && key.isEmpty()) return null
        return url to key
    }

    fun ensureVaultKek(): SecretKey {
        (keyStore.getKey(VAULT_KEK_ALIAS, null) as? SecretKey)?.let {
            return it
        }
        val keyGenerator =
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val specBuilder =
            KeyGenParameterSpec.Builder(
                    VAULT_KEK_ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                )
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUnlockedDeviceRequired(true)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(
                    0,
                    KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL,
                )
                .setIsStrongBoxBacked(true)
        keyGenerator.init(specBuilder.build())
        return keyGenerator.generateKey()
    }

    fun ensureOutboxAfuKek(): SecretKey {
        (keyStore.getKey(OUTBOX_KEK_ALIAS, null) as? SecretKey)?.let {
            return it
        }
        val keyGenerator =
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        val specBuilder =
            KeyGenParameterSpec.Builder(
                    OUTBOX_KEK_ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                )
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUnlockedDeviceRequired(false)
                .setIsStrongBoxBacked(true)
        keyGenerator.init(specBuilder.build())
        return keyGenerator.generateKey()
    }

    fun wrapWithStrongBoxAesGcm(alias: String, plaintextKeyMaterial: ByteArray): SealedKeyBlob {
        val key =
            when (alias) {
                VAULT_KEK_ALIAS -> ensureVaultKek()
                OUTBOX_KEK_ALIAS -> ensureOutboxAfuKek()
                else -> error("Unknown keystore alias: $alias")
            }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val ct = cipher.doFinal(plaintextKeyMaterial)
        return SealedKeyBlob(iv = cipher.iv.copyOf(), ciphertext = ct)
    }

    fun unwrapWithStrongBoxAesGcm(alias: String, blob: SealedKeyBlob): ByteArray {
        val key =
            keyStore.getKey(alias, null) as? SecretKey
                ?: error("Missing StrongBox key for alias: $alias")
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, blob.iv))
        return cipher.doFinal(blob.ciphertext)
    }

    fun ensureAndOpenOutbox(outboxRoot: String) {
        val blobFile = File(blobDir, K_OUTBOX_BLOB)
        val kOutbox =
            if (blobFile.isFile) {
                unwrapWithStrongBoxAesGcm(OUTBOX_KEK_ALIAS, readSealedKeyBlob(blobFile))
            } else {
                val fresh = ByteArray(32).also { SecureRandom().nextBytes(it) }
                try {
                    val sealed = wrapWithStrongBoxAesGcm(OUTBOX_KEK_ALIAS, fresh)
                    writeSealedKeyBlob(blobFile, sealed)
                    fresh.copyOf()
                } finally {
                    fresh.fill(0)
                }
            }
        try {
            macrodocControlOpenOutbox(outboxRoot, kOutbox)
        } finally {
            kOutbox.fill(0)
        }
    }

    fun cacheIngressPublicKey(vaultRoot: String): ByteArray {
        val pk = macrodocControlIngressPublicKey(vaultRoot)
        val dir = File(vaultRoot, "staged_ingress").apply { mkdirs() }
        File(dir, "pk_ingress.pub").writeBytes(pk)
        return pk
    }

    fun readCachedIngressPublicKey(vaultRoot: String): ByteArray? {
        val file = File(vaultRoot, "staged_ingress/pk_ingress.pub")
        if (!file.isFile) return null
        val bytes = file.readBytes()
        return if (bytes.size == 32) bytes else null
    }

    fun ingressPublicKeyFingerprintHex(pkIngress32: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(pkIngress32)
        return bytesToHex(digest).take(24)
    }

    fun saveSealedTargetConfigsJson(json: String) {
        val plain = json.toByteArray(Charsets.UTF_8)
        try {
            val sealed = wrapWithStrongBoxAesGcm(OUTBOX_KEK_ALIAS, plain)
            writeSealedKeyBlob(File(blobDir, TARGET_CONFIGS_BLOB), sealed)
        } finally {
            plain.fill(0)
        }
    }

    fun loadSealedTargetConfigsJson(): String? {
        val file = File(blobDir, TARGET_CONFIGS_BLOB)
        if (!file.isFile) return null
        val plain = unwrapWithStrongBoxAesGcm(OUTBOX_KEK_ALIAS, readSealedKeyBlob(file))
        return try {
            plain.toString(Charsets.UTF_8)
        } finally {
            plain.fill(0)
        }
    }

    fun unlockOrProvisionVault(
        activity: ComponentActivity,
        vaultRoot: String,
        outboxRoot: String,
        onUnlocked:
            (status: FfiVaultStatus, drainedIngressCount: UInt, pkIngress32: ByteArray) -> Unit,
        onError: (String) -> Unit,
    ) {
        runCatching {
                ensureAndOpenOutbox(outboxRoot)
            }
            .getOrElse { err ->
                onError("Outbox key init failed: ${err.message ?: err.javaClass.simpleName}")
                return
            }

        val vaultBlobFile = File(blobDir, K_VAULT_BLOB)
        val existingBlob = if (vaultBlobFile.isFile) readSealedKeyBlob(vaultBlobFile) else null

        val cipher =
            runCatching {
                    val vaultKek = ensureVaultKek()
                    Cipher.getInstance("AES/GCM/NoPadding").apply {
                        if (existingBlob != null) {
                            init(
                                Cipher.DECRYPT_MODE,
                                vaultKek,
                                GCMParameterSpec(GCM_TAG_BITS, existingBlob.iv),
                            )
                        } else {
                            init(Cipher.ENCRYPT_MODE, vaultKek)
                        }
                    }
                }
                .getOrElse { err ->
                    onError(
                        "StrongBox vault cipher init failed: ${err.message ?: err.javaClass.simpleName}"
                    )
                    return
                }

        promptBiometricWithCrypto(
            activity = activity,
            title =
                if (existingBlob != null) "Unlock Macrodoc Vault" else "Provision Macrodoc Vault",
            subtitle = "Authenticate with Titan StrongBox biometric or device credential",
            cryptoObject = BiometricPrompt.CryptoObject(cipher),
            onAuthenticated = { authCipher ->
                val mainExecutor = activity.mainExecutor
                val unwrapped = runCatching {
                    val activeCipher = authCipher ?: cipher
                    if (existingBlob != null) {
                        activeCipher.doFinal(existingBlob.ciphertext)
                    } else {
                        val fresh = ByteArray(32).also { SecureRandom().nextBytes(it) }
                        val ct = activeCipher.doFinal(fresh)
                        writeSealedKeyBlob(
                            vaultBlobFile,
                            SealedKeyBlob(activeCipher.iv.copyOf(), ct),
                        )
                        fresh
                    }
                }
                val kVault = unwrapped.getOrElse { err ->
                    onError("Vault unlock failed: ${err.message ?: err.javaClass.simpleName}")
                    return@promptBiometricWithCrypto
                }
                // Offload SQLCipher open, CAS startup sweep, and HPKE PDF ingress drain off the UI
                // thread.
                Thread(
                        {
                            val result = runCatching {
                                try {
                                    val uuidHex = ensureVaultUuidHex()
                                    val status =
                                        macrodocControlUnlockVault(vaultRoot, uuidHex, kVault)
                                    val pkIngress = cacheIngressPublicKey(vaultRoot)
                                    val drained =
                                        macrodocControlDrainHpkeIngress(vaultRoot, outboxRoot)
                                    Triple(status, drained, pkIngress)
                                } finally {
                                    kVault.fill(0)
                                }
                            }
                            mainExecutor.execute {
                                result
                                    .onSuccess { (status, drained, pkIngress) ->
                                        onUnlocked(status, drained, pkIngress)
                                    }
                                    .onFailure { err ->
                                        onError(
                                            "Vault unlock failed: ${err.message ?: err.javaClass.simpleName}"
                                        )
                                    }
                            }
                        },
                        "macrodoc-vault-unlock",
                    )
                    .start()
            },
            onError = onError,
        )
    }

    fun sealRestoredVaultKey(
        activity: ComponentActivity,
        vaultUuidHex: String,
        kVaultBytes: ByteArray,
        onSealed: () -> Unit,
        onError: (String) -> Unit,
    ) {
        val cipher =
            runCatching {
                    val vaultKek = ensureVaultKek()
                    Cipher.getInstance("AES/GCM/NoPadding").apply {
                        init(Cipher.ENCRYPT_MODE, vaultKek)
                    }
                }
                .getOrElse { err ->
                    kVaultBytes.fill(0)
                    onError(
                        "StrongBox cipher init failed: ${err.message ?: err.javaClass.simpleName}"
                    )
                    return
                }

        promptBiometricWithCrypto(
            activity = activity,
            title = "Seal Restored Vault Key",
            subtitle = "Authenticate to seal recovered K_vault into Titan StrongBox",
            cryptoObject = BiometricPrompt.CryptoObject(cipher),
            onAuthenticated = { authCipher ->
                val res = runCatching {
                    val activeCipher = authCipher ?: cipher
                    val ct = activeCipher.doFinal(kVaultBytes)
                    writeSealedKeyBlob(
                        File(blobDir, K_VAULT_BLOB),
                        SealedKeyBlob(activeCipher.iv.copyOf(), ct),
                    )
                    setVaultUuidHex(vaultUuidHex)
                }
                kVaultBytes.fill(0)
                res.onSuccess { onSealed() }
                    .onFailure { err ->
                        onError(
                            "Failed to seal restored vault key: ${err.message ?: err.javaClass.simpleName}"
                        )
                    }
            },
            onError = { err ->
                kVaultBytes.fill(0)
                onError(err)
            },
        )
    }

    fun generateRecoveryKey256(): ByteArray {
        val key = ByteArray(32)
        SecureRandom().nextBytes(key)
        return key
    }

    fun formatRecoveryKeyHex(raw32: ByteArray): String {
        require(raw32.size == 32) { "KEK_recovery must be 32 bytes (256 bits)" }
        return bytesToHex(raw32)
    }

    fun promptBiometricUnlock(
        activity: ComponentActivity,
        title: String = "Unlock Macrodoc Vault",
        subtitle: String = "Authenticate with Titan StrongBox biometric or device credential",
        onAuthenticated: () -> Unit,
        onError: (String) -> Unit,
    ) {
        promptBiometricWithCrypto(
            activity = activity,
            title = title,
            subtitle = subtitle,
            cryptoObject = null,
            onAuthenticated = { onAuthenticated() },
            onError = onError,
        )
    }

    private fun promptBiometricWithCrypto(
        activity: ComponentActivity,
        title: String,
        subtitle: String,
        cryptoObject: BiometricPrompt.CryptoObject?,
        onAuthenticated: (Cipher?) -> Unit,
        onError: (String) -> Unit,
    ) {
        val executor = activity.mainExecutor
        val callback =
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(
                    result: BiometricPrompt.AuthenticationResult
                ) {
                    onAuthenticated(result.cryptoObject?.cipher)
                }

                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    onError(errString.toString())
                }
            }
        val prompt =
            BiometricPrompt.Builder(activity)
                .setTitle(title)
                .setSubtitle(subtitle)
                .setAllowedAuthenticators(
                    BiometricManager.Authenticators.BIOMETRIC_STRONG or
                        BiometricManager.Authenticators.DEVICE_CREDENTIAL
                )
                .build()
        val cancelSignal = CancellationSignal()
        if (cryptoObject != null) {
            prompt.authenticate(cryptoObject, cancelSignal, executor, callback)
        } else {
            prompt.authenticate(cancelSignal, executor, callback)
        }
    }

    fun readUpdateSecurityDiagnostics(): UpdateSecurityDiagnostics {
        val biometricManager = context.getSystemService(BiometricManager::class.java)
        val bioStatus =
            biometricManager?.canAuthenticate(
                BiometricManager.Authenticators.BIOMETRIC_STRONG or
                    BiometricManager.Authenticators.DEVICE_CREDENTIAL
            ) ?: BiometricManager.BIOMETRIC_ERROR_NO_HARDWARE
        val bioReady = bioStatus == BiometricManager.BIOMETRIC_SUCCESS

        val aapmEnabled =
            runCatching {
                    val mgr = context.getSystemService(AdvancedProtectionManager::class.java)
                    mgr?.isAdvancedProtectionEnabled == true
                }
                .getOrDefault(false)

        val msg =
            if (aapmEnabled) {
                "Android Advanced Protection Mode is active: side-loaded updates require adb install or pausing AAPM during Obtainium/F-Droid updates."
            } else {
                "Standard Android 17 developer verification active; StrongBox and Obtainium/F-Droid reproducible updates ready."
            }
        return UpdateSecurityDiagnostics(
            hasStrongBox = hasStrongBoxFeature(),
            biometricReady = bioReady,
            advancedProtectionEnabled = aapmEnabled,
            diagnosticMessage = msg,
        )
    }
}

private fun writeSealedKeyBlob(target: File, blob: StrongBoxKeystoreBridge.SealedKeyBlob) {
    val baos = ByteArrayOutputStream()
    DataOutputStream(baos).use { dos ->
        dos.writeInt(blob.iv.size)
        dos.write(blob.iv)
        dos.writeInt(blob.ciphertext.size)
        dos.write(blob.ciphertext)
    }
    val tmp = File(target.parentFile, "${target.name}.tmp")
    FileOutputStream(tmp).use { fos ->
        fos.write(baos.toByteArray())
        fos.fd.sync()
    }
    if (!tmp.renameTo(target)) {
        target.writeBytes(baos.toByteArray())
        tmp.delete()
    }
}

private fun readSealedKeyBlob(source: File): StrongBoxKeystoreBridge.SealedKeyBlob {
    DataInputStream(FileInputStream(source)).use { dis ->
        val ivLen = dis.readInt()
        require(ivLen in 12..32) { "corrupt blob iv length: $ivLen" }
        val iv = ByteArray(ivLen)
        dis.readFully(iv)
        val ctLen = dis.readInt()
        require(ctLen in 16..1_048_576) { "corrupt blob ciphertext length: $ctLen" }
        val ct = ByteArray(ctLen)
        dis.readFully(ct)
        return StrongBoxKeystoreBridge.SealedKeyBlob(iv = iv, ciphertext = ct)
    }
}

private fun bytesToHex(bytes: ByteArray): String {
    val sb = StringBuilder(bytes.size * 2)
    for (b in bytes) {
        sb.append("%02x".format(b))
    }
    return sb.toString()
}
