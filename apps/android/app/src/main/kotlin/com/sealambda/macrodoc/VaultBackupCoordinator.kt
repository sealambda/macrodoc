// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.net.Uri
import androidx.activity.ComponentActivity
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.ui.ScannerUiState
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.macrodocControlExportRecoveryBackup
import uniffi.macrodoc_ffi.macrodocControlRestoreRecoveryBackup
import uniffi.macrodoc_ffi.macrodocControlVaultStatus

internal class VaultBackupCoordinator(
    private val activity: ComponentActivity,
    private val paths: AppStoragePaths,
    private val strongBoxBridge: StrongBoxKeystoreBridge,
    private val scope: CoroutineScope,
    private val readState: () -> ScannerUiState,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    companion object {
        const val BACKUP_CACHE_FILE_NAME = "vault.mdocbackup"
    }

    private fun backupCacheFile() = File(paths.cacheDir, BACKUP_CACHE_FILE_NAME)

    fun generateAndExportRecoveryBackup(
        unlockThenRun: (() -> Unit) -> Unit,
        onReadyForSafExport: (suggestedFilename: String) -> Unit,
    ) {
        val exportAction: () -> Unit = {
            scope.launch(Dispatchers.IO) {
                val res = runCatching {
                    val raw = strongBoxBridge.generateRecoveryKey256()
                    val kekHex = strongBoxBridge.formatRecoveryKeyHex(raw)
                    raw.fill(0)
                    macrodocControlExportRecoveryBackup(
                        paths.vaultRoot,
                        kekHex,
                        backupCacheFile().absolutePath,
                    )
                    kekHex to macrodocControlVaultStatus(paths.vaultRoot)
                }
                withContext(Dispatchers.Main) {
                    res.onSuccess { (kekHex, vStatus) ->
                            updateState {
                                it.copy(
                                    recoveryKeyConfigured = true,
                                    recoveryKeyHex = kekHex,
                                    vaultUnlocked = vStatus.unlocked,
                                    vaultStatus = vStatus,
                                    statusMessage =
                                        "Choose where to save the encrypted MDOCBAK1 backup, then write down KEK_recovery.",
                                    isErrorStatus = false,
                                )
                            }
                            onReadyForSafExport(BACKUP_CACHE_FILE_NAME)
                        }
                        .onFailure { err ->
                            backupCacheFile().delete()
                            setStatus("Recovery export failed: ${err.message}", isError = true)
                        }
                }
            }
        }

        if (!readState().vaultUnlocked) {
            unlockThenRun(exportAction)
        } else {
            strongBoxBridge.promptBiometricUnlock(
                activity = activity,
                title = "Export Encrypted MDOCBAK1 Backup",
                onAuthenticated = exportAction,
                onError = { err -> setStatus(err, isError = true) },
            )
        }
    }

    fun finishRecoveryBackupExport(destUri: Uri?) {
        if (destUri == null) {
            backupCacheFile().delete()
            setStatus(
                "Backup not saved. Rotate KEK_recovery again to export a new backup.",
                isError = true,
            )
            return
        }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                try {
                    val out =
                        activity.contentResolver.openOutputStream(destUri, "wt")
                            ?: error("Failed to open SAF destination stream.")
                    out.use { sink ->
                        backupCacheFile().inputStream().use { input ->
                            copyStream64KiB(input, sink)
                        }
                    }
                } finally {
                    backupCacheFile().delete()
                }
            }
            withContext(Dispatchers.Main) {
                res.onSuccess {
                        setStatus("Saved encrypted MDOCBAK1 backup via SAF.", isError = false)
                    }
                    .onFailure { err ->
                        setStatus("Backup save failed: ${err.message}", isError = true)
                    }
            }
        }
    }

    fun startRestoreRecoveryBackup(
        kekRecoveryHex: String,
        launchOpenDocument: () -> Unit,
    ) {
        if (kekRecoveryHex.trim().length != 64) {
            setStatus("KEK_recovery must be 64 hex characters.", isError = true)
            return
        }
        launchOpenDocument()
    }

    fun finishRecoveryBackupRestore(srcUri: Uri?) {
        if (srcUri == null) return
        val trimmed = readState().restoreRecoveryHex.trim()
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                try {
                    copySafUriChunked64KiB(activity.contentResolver, srcUri, backupCacheFile())
                    macrodocControlRestoreRecoveryBackup(
                        paths.vaultRoot,
                        trimmed,
                        backupCacheFile().absolutePath,
                    )
                } finally {
                    backupCacheFile().delete()
                }
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { meta ->
                        strongBoxBridge.sealRestoredVaultKey(
                            activity = activity,
                            vaultUuidHex = meta.vaultUuidHex,
                            kVaultBytes = meta.kVaultBytes,
                            onSealed = { finishRestoredVaultRefresh(meta.casBlobCount) },
                            onError = { err -> setStatus(err, isError = true) },
                        )
                    }
                    .onFailure { err ->
                        setStatus("MDOCBAK1 restore failed: ${err.message}", isError = true)
                    }
            }
        }
    }

    private fun finishRestoredVaultRefresh(casBlobCount: ULong) {
        scope.launch(Dispatchers.IO) {
            strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
            val pk = strongBoxBridge.cacheIngressPublicKey(paths.vaultRoot)
            val fp = strongBoxBridge.ingressPublicKeyFingerprintHex(pk)
            val vStatus = macrodocControlVaultStatus(paths.vaultRoot)
            withContext(Dispatchers.Main) {
                updateState {
                    it.copy(
                        vaultUnlocked = vStatus.unlocked,
                        vaultStatus = vStatus,
                        recoveryKeyConfigured = true,
                        restoreRecoveryHex = "",
                        ingressFingerprint = fp,
                        statusMessage = "Restored $casBlobCount CAS blob(s) from MDOCBAK1.",
                        isErrorStatus = false,
                    )
                }
            }
        }
    }

    private fun setStatus(msg: String, isError: Boolean) {
        updateState { it.copy(statusMessage = msg, isErrorStatus = isError) }
    }
}
