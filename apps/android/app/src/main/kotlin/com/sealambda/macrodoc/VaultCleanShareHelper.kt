// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.content.ClipData
import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.util.Log
import androidx.core.content.FileProvider
import com.sealambda.macrodoc.ui.ScannerUiState
import java.io.File
import java.security.SecureRandom
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiDocumentDetail
import uniffi.macrodoc_ffi.FfiDocumentOrigin
import uniffi.macrodoc_ffi.macrodocControlSuggestShareFilename

private const val TAG = "VaultCleanShareHelper"
private const val CLEAN_SHARE_DIR_NAME = "clean_share"
private const val LEGACY_VAULT_EXPORT_DIR_NAME = "vault_export"
private const val RANDOM_TOKEN_BYTES = 16

internal data class VaultShareRequest(
    val docId: String,
    val title: String,
    val docDate: String,
    val origin: FfiDocumentOrigin,
    val stripMetadata: Boolean,
)

internal class VaultShareCoordinator(
    private val context: Context,
    private val paths: AppStoragePaths,
    private val scope: CoroutineScope,
    private val readState: () -> ScannerUiState,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    private data class PendingSafPdfExport(
        val docId: String,
        val scrubMode: Int,
        val filename: String,
    )

    private var pendingSafExport: PendingSafPdfExport? = null

    fun shareCleanPdf(detail: FfiDocumentDetail, stripMetadata: Boolean) {
        if (!readState().vaultUnlocked) {
            setStatus("Unlock vault before sharing.", isError = true)
            return
        }
        scope.launch {
            val res =
                shareVaultPdfViaFileProvider(
                    context = context,
                    paths = paths,
                    request =
                        VaultShareRequest(
                            docId = detail.docId,
                            title = detail.title,
                            docDate = detail.docDate,
                            origin = detail.origin,
                            stripMetadata = stripMetadata,
                        ),
                )
            res.onSuccess { cleanName -> setStatus("Sharing $cleanName.", isError = false) }
                .onFailure { err ->
                    setStatus(
                        "Clean share failed: ${err.message ?: err.javaClass.simpleName}",
                        isError = true,
                    )
                }
        }
    }

    fun startSafCopyExport(
        detail: FfiDocumentDetail,
        stripMetadata: Boolean,
        launchCreateDocument: (suggestedFilename: String) -> Unit,
    ) {
        if (!readState().vaultUnlocked) {
            setStatus("Unlock vault before exporting PDF.", isError = true)
            return
        }
        val scrubMode = resolveEffectiveScrubMode(detail.origin, stripMetadata)
        val cleanName = suggestSafeShareFilename(detail.title, detail.docDate)
        pendingSafExport = PendingSafPdfExport(detail.docId, scrubMode, cleanName)
        launchCreateDocument(cleanName)
    }

    fun finishSafPdfExport(destUri: Uri?) {
        val pending = pendingSafExport
        pendingSafExport = null
        if (pending == null || destUri == null) return
        scope.launch {
            val res =
                streamVaultPdfToSafUri(
                    contentResolver = context.contentResolver,
                    vaultRoot = paths.vaultRoot,
                    docId = pending.docId,
                    destUri = destUri,
                    scrubMode = pending.scrubMode,
                )
            res.onSuccess {
                    setStatus("Saved '${pending.filename}' directly via SAF.", isError = false)
                }
                .onFailure { err ->
                    setStatus(
                        "SAF PDF export failed: ${err.message ?: err.javaClass.simpleName}",
                        isError = true,
                    )
                }
        }
    }

    private fun setStatus(msg: String, isError: Boolean) {
        updateState { it.copy(statusMessage = msg, isErrorStatus = isError) }
    }
}

internal fun resolveEffectiveScrubMode(
    origin: FfiDocumentOrigin,
    stripMetadataEnabled: Boolean,
): Int =
    when (origin) {
        FfiDocumentOrigin.IMPORT_PDF -> NativeFrameBridge.SCRUB_MODE_ORIGINAL
        FfiDocumentOrigin.SCAN,
        FfiDocumentOrigin.IMPORT_IMAGE ->
            if (stripMetadataEnabled) {
                NativeFrameBridge.SCRUB_MODE_CLEAN_SHARE_2U
            } else {
                NativeFrameBridge.SCRUB_MODE_ORIGINAL
            }
    }

internal fun sanitizeShareFilename(rawName: String): String {
    val base =
        rawName
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .trim()
            .replace(Regex("[^A-Za-z0-9._-]"), "_")
            .trim('.')
    val stem = base.ifEmpty { "Document.pdf" }
    return if (stem.lowercase().endsWith(".pdf")) stem else "$stem.pdf"
}

internal fun suggestSafeShareFilename(title: String, docDate: String): String {
    val suggested =
        runCatching { macrodocControlSuggestShareFilename(title, docDate) }.getOrNull().orEmpty()
    return sanitizeShareFilename(suggested)
}

internal fun sweepCleanShareCache(cacheDir: File) {
    wipeDirectoryRecursively(File(cacheDir, CLEAN_SHARE_DIR_NAME))
    wipeDirectoryRecursively(File(cacheDir, LEGACY_VAULT_EXPORT_DIR_NAME))
}

internal fun buildCleanShareTempFile(cacheDir: File, suggestedFilename: String): File {
    val tokenBytes = ByteArray(RANDOM_TOKEN_BYTES).also { SecureRandom().nextBytes(it) }
    val tokenHex =
        buildString(tokenBytes.size * 2) {
            for (b in tokenBytes) {
                append("%02x".format(java.util.Locale.US, b))
            }
        }
    val dir = File(File(cacheDir, CLEAN_SHARE_DIR_NAME), tokenHex).apply { mkdirs() }
    return File(dir, sanitizeShareFilename(suggestedFilename))
}

internal suspend fun shareVaultPdfViaFileProvider(
    context: Context,
    paths: AppStoragePaths,
    request: VaultShareRequest,
): Result<String> =
    withContext(Dispatchers.IO) {
        val scrubMode = resolveEffectiveScrubMode(request.origin, request.stripMetadata)
        val cleanName = suggestSafeShareFilename(request.title, request.docDate)
        val outFile = buildCleanShareTempFile(paths.cacheDir, cleanName)
        val streamResult = streamVaultPdfToFile(paths.vaultRoot, request.docId, outFile, scrubMode)
        val err = streamResult.exceptionOrNull()
        if (err != null) {
            wipeAndDeleteFile(outFile)
            outFile.parentFile?.delete()
            return@withContext Result.failure(err)
        }
        val shareUri =
            runCatching {
                    FileProvider.getUriForFile(
                        context,
                        "${context.packageName}.fileprovider",
                        outFile,
                    )
                }
                .getOrElse { uriErr ->
                    wipeAndDeleteFile(outFile)
                    outFile.parentFile?.delete()
                    return@withContext Result.failure(uriErr)
                }

        withContext(Dispatchers.Main) {
            runCatching {
                val sendIntent =
                    Intent(Intent.ACTION_SEND).apply {
                        type = "application/pdf"
                        putExtra(Intent.EXTRA_STREAM, shareUri)
                        putExtra(Intent.EXTRA_TITLE, cleanName)
                        clipData = ClipData.newRawUri(cleanName, shareUri)
                        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    }
                val chooser =
                    Intent.createChooser(sendIntent, "Share $cleanName").apply {
                        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    }
                context.startActivity(chooser)
                cleanName
            }
        }
    }

internal suspend fun streamVaultPdfToSafUri(
    contentResolver: ContentResolver,
    vaultRoot: String,
    docId: String,
    destUri: Uri,
    scrubMode: Int,
): Result<Unit> =
    withContext(Dispatchers.IO) {
        runCatching {
            val destPfd =
                contentResolver.openFileDescriptor(destUri, "w")
                    ?: error("Failed to open SAF destination descriptor.")
            val rc = destPfd.use { pfd ->
                NativeFrameBridge.streamVaultPdfToFd(vaultRoot, docId, pfd.fd, scrubMode)
            }
            if (rc != 0) {
                error("Vault PDF streaming failed (rc=$rc).")
            }
        }
    }

private fun streamVaultPdfToFile(
    vaultRoot: String,
    docId: String,
    destFile: File,
    scrubMode: Int,
): Result<Unit> = runCatching {
    val pfd =
        ParcelFileDescriptor.open(
            destFile,
            ParcelFileDescriptor.MODE_WRITE_ONLY or
                ParcelFileDescriptor.MODE_CREATE or
                ParcelFileDescriptor.MODE_TRUNCATE,
        )
    val rc = pfd.use { fd ->
        NativeFrameBridge.streamVaultPdfToFd(vaultRoot, docId, fd.fd, scrubMode)
    }
    if (rc != 0) {
        error("Vault PDF clean-share stream failed (rc=$rc).")
    }
}

private fun wipeDirectoryRecursively(dir: File) {
    if (!dir.exists()) return
    try {
        val children = dir.listFiles().orEmpty()
        for (child in children) {
            if (child.isDirectory) {
                wipeDirectoryRecursively(child)
            } else {
                wipeAndDeleteFile(child)
            }
        }
        dir.delete()
    } catch (err: Throwable) {
        Log.w(TAG, "Clean-share sweep warning for ${dir.name}: ${err.message}")
    }
}
