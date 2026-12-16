// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.util.Log
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.ui.ScannerUiState
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiSearchHit
import uniffi.macrodoc_ffi.FfiVaultStatus
import uniffi.macrodoc_ffi.macrodocControlDrainHpkeIngressDir
import uniffi.macrodoc_ffi.macrodocControlExportVaultPdf
import uniffi.macrodoc_ffi.macrodocControlVaultStatus

internal class PdfShareIngressHandler(
    private val contentResolver: ContentResolver,
    private val paths: AppStoragePaths,
    private val strongBoxBridge: StrongBoxKeystoreBridge,
    private val scope: CoroutineScope,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    private companion object {
        const val TAG = "PdfShareIngressHandler"
    }

    fun extractSharedPdfUris(intent: Intent): List<Uri> =
        when (intent.action) {
            Intent.ACTION_SEND -> {
                val uri =
                    intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
                        ?: intent.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.uri
                listOfNotNull(uri)
            }
            Intent.ACTION_SEND_MULTIPLE -> {
                intent
                    .getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
                    ?.filterNotNull()
                    ?.takeIf { it.isNotEmpty() } ?: extractClipDataUris(intent)
            }
            else -> emptyList()
        }

    fun sealSharedPdfUrisToHpkeIngress(uris: List<Uri>) {
        scope.launch(Dispatchers.IO) {
            val pkIngress = strongBoxBridge.readCachedIngressPublicKey(paths.vaultRoot)
            if (pkIngress == null || pkIngress.size != 32) {
                setStatusOnMain(
                    "Unlock vault once to provision HPKE ingress key before importing shared PDFs.",
                    isError = true,
                )
                return@launch
            }
            val ingressDir = File(paths.filesDir, "shared_ingress").apply { mkdirs() }
            val (sealedCount, firstError) = sealAllUris(uris, ingressDir, pkIngress)
            val (drained, refreshedStatus) = drainIngressIfUnlocked(sealedCount, ingressDir)
            publishIngressOutcome(sealedCount, drained, refreshedStatus, firstError)
        }
    }

    fun exportVaultPdfToSafUri(hit: FfiSearchHit, destUri: Uri) {
        scope.launch(Dispatchers.IO) {
            val exportDir = File(paths.cacheDir, "vault_export").apply { mkdirs() }
            val tmpPdf = File(exportDir, "${hit.docId}.pdf")
            val res = runCatching {
                val bytesWritten =
                    macrodocControlExportVaultPdf(
                        vaultRoot = paths.vaultRoot,
                        docId = hit.docId,
                        outPath = tmpPdf.absolutePath,
                    )
                val out =
                    contentResolver.openOutputStream(destUri)
                        ?: error("Failed to open SAF destination stream.")
                out.use { sink ->
                    tmpPdf.inputStream().use { input -> copyStream64KiB(input, sink) }
                }
                bytesWritten
            }
            wipeAndDeleteFile(tmpPdf)
            withContext(Dispatchers.Main) {
                res.onSuccess { bytes ->
                        setStatus(
                            "Exported ${hit.docId} ($bytes B PDF/A-2b) via SAF.",
                            isError = false,
                        )
                    }
                    .onFailure { err ->
                        setStatus("Vault PDF export failed: ${err.message}", isError = true)
                    }
            }
        }
    }

    private fun extractClipDataUris(intent: Intent): List<Uri> {
        val clip = intent.clipData ?: return emptyList()
        return buildList {
            for (i in 0 until clip.itemCount) {
                clip.getItemAt(i).uri?.let(::add)
            }
        }
    }

    private fun sealAllUris(
        uris: List<Uri>,
        ingressDir: File,
        pkIngress: ByteArray,
    ): Pair<Int, String?> {
        var sealedCount = 0
        var firstError: String? = null
        for ((idx, uri) in uris.withIndex()) {
            val errorMsg = sealSingleUri(uri, idx, ingressDir, pkIngress)
            if (errorMsg == null) {
                sealedCount++
            } else if (firstError == null) {
                firstError = errorMsg
            }
        }
        return sealedCount to firstError
    }

    private fun sealSingleUri(
        uri: Uri,
        idx: Int,
        ingressDir: File,
        pkIngress: ByteArray,
    ): String? {
        val stamp = "${System.currentTimeMillis()}_${idx}_${System.nanoTime() and 0xffffL}"
        val tmpFile = File(ingressDir, ".import_$stamp.hpke.part")
        val finalFile = File(ingressDir, "import_$stamp.hpke")
        val rcRes = runCatching {
            val srcPfd =
                contentResolver.openFileDescriptor(uri, "r")
                    ?: error("Unable to open shared PDF descriptor.")
            srcPfd.use { src ->
                val dstPfd =
                    ParcelFileDescriptor.open(
                        tmpFile,
                        ParcelFileDescriptor.MODE_CREATE or
                            ParcelFileDescriptor.MODE_TRUNCATE or
                            ParcelFileDescriptor.MODE_WRITE_ONLY,
                    )
                dstPfd.use { dst -> NativeFrameBridge.sealImportFdHpke(src.fd, dst.fd, pkIngress) }
            }
        }
        val err = rcRes.exceptionOrNull()
        if (err != null) {
            tmpFile.delete()
            return err.message ?: err.javaClass.simpleName
        }
        val rc = rcRes.getOrDefault(-1)
        if (rc == 0 && tmpFile.renameTo(finalFile)) {
            return null
        }
        tmpFile.delete()
        return if (rc != 0) "HPKE seal failed (rc=$rc)" else "Failed to finalize HPKE ingress file"
    }

    private fun drainIngressIfUnlocked(
        sealedCount: Int,
        ingressDir: File,
    ): Pair<UInt, FfiVaultStatus?> {
        val currentStatus = runCatching { macrodocControlVaultStatus(paths.vaultRoot) }.getOrNull()
        if (sealedCount <= 0 || currentStatus?.unlocked != true) {
            return 0u to currentStatus
        }
        try {
            strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
        } catch (err: Throwable) {
            Log.w(TAG, "Outbox open before HPKE drain failed: ${err.message}")
        }
        val drained =
            runCatching {
                    macrodocControlDrainHpkeIngressDir(
                        paths.vaultRoot,
                        paths.outboxRoot,
                        ingressDir.absolutePath,
                    )
                }
                .getOrDefault(0u)
        val refreshedStatus =
            runCatching { macrodocControlVaultStatus(paths.vaultRoot) }.getOrNull() ?: currentStatus
        return drained to refreshedStatus
    }

    private suspend fun publishIngressOutcome(
        sealedCount: Int,
        drained: UInt,
        refreshedStatus: FfiVaultStatus?,
        firstError: String?,
    ) {
        withContext(Dispatchers.Main) {
            if (sealedCount > 0) {
                val statusMsg =
                    if (drained > 0u) {
                        "Imported $drained shared PDF(s) into vault via HPKE ingress."
                    } else {
                        "Sealed $sealedCount shared PDF(s) into HPKE ingress (unlock vault to import)."
                    }
                updateState { state ->
                    state.copy(
                        vaultStatus = refreshedStatus ?: state.vaultStatus,
                        statusMessage = statusMsg,
                        isErrorStatus = false,
                    )
                }
            } else {
                setStatus(
                    "Shared PDF import failed: ${firstError ?: "unknown error"}",
                    isError = true,
                )
            }
        }
    }

    private suspend fun setStatusOnMain(msg: String, isError: Boolean) {
        withContext(Dispatchers.Main) { setStatus(msg, isError) }
    }

    private fun setStatus(msg: String, isError: Boolean) {
        updateState { it.copy(statusMessage = msg, isErrorStatus = isError) }
    }
}
