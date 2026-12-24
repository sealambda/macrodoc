// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.content.ContentResolver
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.util.Log
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.ui.ScannerUiState
import java.io.File
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiSearchHit
import uniffi.macrodoc_ffi.FfiVaultStatus
import uniffi.macrodoc_ffi.macrodocControlDrainHpkeIngress
import uniffi.macrodoc_ffi.macrodocControlExportVaultPdf
import uniffi.macrodoc_ffi.macrodocControlVaultStatus

private const val MAX_IMPORT_IMAGE_EDGE_PX = 2048
private const val MIN_IMPORT_IMAGE_EDGE_PX = 16
private const val MDOC_IMG1_MAGIC = "MDOCIMG1"
private const val MDOC_IMG1_HEADER_BYTES = 16

private val IMAGE_EXTENSIONS =
    setOf("jpg", "jpeg", "png", "webp", "heic", "heif", "gif", "bmp", "avif")

internal class DecodedRgbaImage(
    val width: Int,
    val height: Int,
    val rgba8: ByteArray,
)

internal fun computeScaledEdgeDimensions(
    width: Int,
    height: Int,
    maxEdgePx: Int = MAX_IMPORT_IMAGE_EDGE_PX,
): Pair<Int, Int> {
    if (width <= 0 || height <= 0) return MIN_IMPORT_IMAGE_EDGE_PX to MIN_IMPORT_IMAGE_EDGE_PX
    val longEdge = maxOf(width, height)
    if (longEdge <= maxEdgePx) return width to height
    val scale = maxEdgePx.toDouble() / longEdge.toDouble()
    val targetW = (width * scale).toInt().coerceAtLeast(MIN_IMPORT_IMAGE_EDGE_PX)
    val targetH = (height * scale).toInt().coerceAtLeast(MIN_IMPORT_IMAGE_EDGE_PX)
    return targetW to targetH
}

internal fun encodeMdocImg1Header(width: Int, height: Int): ByteArray {
    require(width >= MIN_IMPORT_IMAGE_EDGE_PX && height >= MIN_IMPORT_IMAGE_EDGE_PX) {
        "Image dimensions too small: ${width}x$height"
    }
    return ByteBuffer.allocate(MDOC_IMG1_HEADER_BYTES)
        .order(ByteOrder.LITTLE_ENDIAN)
        .put(MDOC_IMG1_MAGIC.toByteArray(Charsets.US_ASCII))
        .putInt(width)
        .putInt(height)
        .array()
}

internal fun rgba8ToRgb8(rgba: ByteArray, pixelCount: Int): ByteArray {
    val expectedRgba = pixelCount * 4
    require(pixelCount > 0 && rgba.size >= expectedRgba) {
        "RGBA8 buffer size ${rgba.size} < $expectedRgba"
    }
    val rgb = ByteArray(pixelCount * 3)
    var src = 0
    var dst = 0
    while (src < expectedRgba) {
        rgb[dst] = rgba[src]
        rgb[dst + 1] = rgba[src + 1]
        rgb[dst + 2] = rgba[src + 2]
        src += 4
        dst += 3
    }
    return rgb
}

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

    fun extractSharedUris(intent: Intent): List<Uri> =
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

    fun handleSharedIntent(intent: Intent, onGalleryChanged: () -> Unit) {
        val uris = extractSharedUris(intent)
        if (uris.isEmpty()) return
        val fallbackMime = intent.type
        val (images, pdfs) = uris.partition { uri -> isImageUri(uri, fallbackMime) }
        sealAndDrainIngressUris(pdfs, images, onGalleryChanged)
    }

    fun importPickedUri(
        uri: Uri,
        enginePtr: Long,
        batchSessionId: Long,
        onImageIngested: (pageHandle: Long) -> Unit,
        onGalleryChanged: () -> Unit,
    ) {
        if (isImageUri(uri, null)) {
            ingestPickedImageToActiveBatch(uri, enginePtr, batchSessionId, onImageIngested)
        } else {
            sealAndDrainIngressUris(listOf(uri), emptyList(), onGalleryChanged)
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
                            "Exported ${hit.docId} ($bytes B PDF) via SAF.",
                            isError = false,
                        )
                    }
                    .onFailure { err ->
                        setStatus("Vault PDF export failed: ${err.message}", isError = true)
                    }
            }
        }
    }

    private fun ingestPickedImageToActiveBatch(
        uri: Uri,
        enginePtr: Long,
        batchSessionId: Long,
        onImageIngested: (pageHandle: Long) -> Unit,
    ) {
        if (enginePtr == 0L) {
            setStatus("Native engine is not initialized.", isError = true)
            return
        }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val decoded = decodeExifStrippedRgba8(uri)
                val pageHandle =
                    NativeFrameBridge.ingestImportedRgba8(
                        enginePtr = enginePtr,
                        batchSessionId = batchSessionId,
                        rgba8 = decoded.rgba8,
                        width = decoded.width,
                        height = decoded.height,
                    )
                if (pageHandle <= 0L) {
                    error("Native image ingestion failed (rc=$pageHandle).")
                }
                pageHandle
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { pageHandle -> onImageIngested(pageHandle) }
                    .onFailure { err ->
                        setStatus(
                            "Image import failed: ${err.message ?: err.javaClass.simpleName}",
                            isError = true,
                        )
                    }
            }
        }
    }

    private fun sealAndDrainIngressUris(
        pdfUris: List<Uri>,
        imageUris: List<Uri>,
        onGalleryChanged: () -> Unit,
    ) {
        scope.launch(Dispatchers.IO) {
            val pkIngress = strongBoxBridge.readCachedIngressPublicKey(paths.vaultRoot)
            if (pkIngress == null || pkIngress.size != 32) {
                setStatusOnMain(
                    "Unlock vault once to provision HPKE ingress key before importing.",
                    isError = true,
                )
                return@launch
            }
            val ingressDir = File(paths.vaultRoot, "staged_ingress").apply { mkdirs() }
            val (pdfSealed, pdfErr) = sealPdfUris(pdfUris, ingressDir, pkIngress)
            val (imgSealed, imgErr) = sealImageUris(imageUris, ingressDir, pkIngress)
            val totalSealed = pdfSealed + imgSealed
            val firstError = pdfErr ?: imgErr
            val (drained, refreshedStatus) = drainIngressIfUnlocked(totalSealed)
            publishIngressOutcome(totalSealed, drained, refreshedStatus, firstError)
            if (drained > 0u) {
                withContext(Dispatchers.Main) { onGalleryChanged() }
            }
        }
    }

    private fun isImageUri(uri: Uri, fallbackMime: String?): Boolean {
        val resolvedMime = contentResolver.getType(uri)?.lowercase(Locale.US)
        if (resolvedMime != null) {
            return resolvedMime.startsWith("image/")
        }
        val fallback = fallbackMime?.lowercase(Locale.US)
        if (fallback != null && fallback.startsWith("image/")) {
            return true
        }
        val name = resolveSafDisplayName(contentResolver, uri)?.lowercase(Locale.US).orEmpty()
        val ext = name.substringAfterLast('.', missingDelimiterValue = "")
        return ext in IMAGE_EXTENSIONS
    }

    private fun decodeExifStrippedRgba8(uri: Uri): DecodedRgbaImage {
        val source = ImageDecoder.createSource(contentResolver, uri)
        val rawBitmap =
            ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                decoder.isMutableRequired = false
                val (tw, th) = computeScaledEdgeDimensions(info.size.width, info.size.height)
                if (tw != info.size.width || th != info.size.height) {
                    decoder.setTargetSize(tw, th)
                }
            }
        val bitmap =
            if (rawBitmap.config == Bitmap.Config.ARGB_8888) {
                rawBitmap
            } else {
                val copy =
                    rawBitmap.copy(Bitmap.Config.ARGB_8888, false)
                        ?: error("Failed to convert decoded image to ARGB_8888.")
                rawBitmap.recycle()
                copy
            }
        try {
            val w = bitmap.width
            val h = bitmap.height
            require(w >= MIN_IMPORT_IMAGE_EDGE_PX && h >= MIN_IMPORT_IMAGE_EDGE_PX) {
                "Imported image dimensions ${w}x$h are below minimum 16x16."
            }
            val rgba = ByteArray(w * h * 4)
            bitmap.copyPixelsToBuffer(ByteBuffer.wrap(rgba))
            return DecodedRgbaImage(width = w, height = h, rgba8 = rgba)
        } finally {
            bitmap.recycle()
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

    private fun sealPdfUris(
        uris: List<Uri>,
        ingressDir: File,
        pkIngress: ByteArray,
    ): Pair<Int, String?> {
        var sealedCount = 0
        var firstError: String? = null
        for (uri in uris) {
            val err = sealSinglePdfUri(uri, ingressDir, pkIngress)
            if (err == null) {
                sealedCount++
            } else if (firstError == null) {
                firstError = err
            }
        }
        return sealedCount to firstError
    }

    private fun sealImageUris(
        uris: List<Uri>,
        ingressDir: File,
        pkIngress: ByteArray,
    ): Pair<Int, String?> {
        var sealedCount = 0
        var firstError: String? = null
        for (uri in uris) {
            val err = sealSingleImageUri(uri, ingressDir, pkIngress)
            if (err == null) {
                sealedCount++
            } else if (firstError == null) {
                firstError = err
            }
        }
        return sealedCount to firstError
    }

    private fun sealSinglePdfUri(uri: Uri, ingressDir: File, pkIngress: ByteArray): String? {
        val id = UUID.randomUUID().toString()
        val tmpFile = File(ingressDir, ".import_$id.hpke.part")
        val finalFile = File(ingressDir, "import_$id.hpke")
        val rcRes = runCatching {
            val srcPfd =
                contentResolver.openFileDescriptor(uri, "r")
                    ?: error("Unable to open shared PDF descriptor.")
            srcPfd.use { src ->
                val dstPfd = openWritablePfd(tmpFile)
                dstPfd.use { dst -> NativeFrameBridge.sealImportFdHpke(src.fd, dst.fd, pkIngress) }
            }
        }
        return finalizeHpkePartFile(rcRes, tmpFile, finalFile)
    }

    private fun sealSingleImageUri(uri: Uri, ingressDir: File, pkIngress: ByteArray): String? {
        val id = UUID.randomUUID().toString()
        val tmpFile = File(ingressDir, ".import_img_$id.hpke.part")
        val finalFile = File(ingressDir, "import_img_$id.hpke")
        val rcRes = runCatching {
            val decoded = decodeExifStrippedRgba8(uri)
            val header = encodeMdocImg1Header(decoded.width, decoded.height)
            val rgb8 = rgba8ToRgb8(decoded.rgba8, decoded.width * decoded.height)
            sealBytesViaPipeToHpke(header, rgb8, tmpFile, pkIngress)
        }
        return finalizeHpkePartFile(rcRes, tmpFile, finalFile)
    }

    private fun sealBytesViaPipeToHpke(
        header: ByteArray,
        payload: ByteArray,
        dstFile: File,
        pkIngress: ByteArray,
    ): Int {
        val pipe = ParcelFileDescriptor.createPipe()
        val readEnd = pipe[0]
        val writeEnd = pipe[1]
        var writerError: Throwable? = null
        val writer =
            Thread(
                {
                    try {
                        ParcelFileDescriptor.AutoCloseOutputStream(writeEnd).use { out ->
                            out.write(header)
                            out.write(payload)
                            out.flush()
                        }
                    } catch (err: IOException) {
                        writerError = err
                    }
                },
                "macrodoc-img-hpke-pipe",
            )
        writer.start()
        val rc =
            try {
                readEnd.use { src ->
                    openWritablePfd(dstFile).use { dst ->
                        NativeFrameBridge.sealImportFdHpke(src.fd, dst.fd, pkIngress)
                    }
                }
            } finally {
                writer.join()
            }
        if (rc == 0 && writerError != null) {
            throw IOException("Image HPKE pipe write failed", writerError)
        }
        return rc
    }

    private fun openWritablePfd(file: File): ParcelFileDescriptor =
        ParcelFileDescriptor.open(
            file,
            ParcelFileDescriptor.MODE_CREATE or
                ParcelFileDescriptor.MODE_TRUNCATE or
                ParcelFileDescriptor.MODE_WRITE_ONLY,
        )

    private fun finalizeHpkePartFile(
        rcRes: Result<Int>,
        tmpFile: File,
        finalFile: File,
    ): String? {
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

    private fun drainIngressIfUnlocked(sealedCount: Int): Pair<UInt, FfiVaultStatus?> {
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
            runCatching { macrodocControlDrainHpkeIngress(paths.vaultRoot, paths.outboxRoot) }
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
                        "Imported $drained item(s) into encrypted vault via HPKE ingress."
                    } else {
                        "Sealed $sealedCount item(s) into HPKE ingress (unlock vault to import)."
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
                    "Import failed: ${firstError ?: "unknown error"}",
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
