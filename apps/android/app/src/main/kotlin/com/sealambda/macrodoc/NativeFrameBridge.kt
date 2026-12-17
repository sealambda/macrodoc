// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.graphics.Bitmap
import android.hardware.HardwareBuffer
import android.os.ParcelFileDescriptor
import androidx.core.graphics.createBitmap
import java.nio.ByteBuffer

/**
 * Zero-copy data-plane JNI bridge for Pixel Android 17 (API 37):
 * - Direct Rust JNI exports inside `libmacrodoc_ffi.so`
 *   (`Java_com_sealambda_macrodoc_NativeFrameBridge_*`).
 * - Bulk frames, previews, and PDFs cross strictly via `HardwareBuffer`, sealed `memfd`, or POSIX
 *   `int fd`.
 * - Control-plane calls (< 10 Hz, <= 64 KiB) invoke `uniffi.macrodoc_ffi.macrodocControl*`
 *   directly.
 */
object NativeFrameBridge {
    const val PIXFMT_NV12_FULLRANGE: Int = 1

    const val PROFILE_A_MRC: Int = 0
    const val PROFILE_B_FORENSIC: Int = 1

    const val PAGE_FLAG_GLARE_OCCLUDED: Int = 1
    const val PAGE_FLAG_MARGIN_THUMB_WARNING: Int = 2

    const val SCRUB_MODE_ORIGINAL: Int = 0
    const val SCRUB_MODE_CLEAN_SHARE_2U: Int = 1

    init {
        System.loadLibrary("macrodoc_ffi")
    }

    external fun createEngine(spoolRoot: String): Long

    external fun pushImuSample(
        enginePtr: Long,
        timestampNs: Long,
        gx: Float,
        gy: Float,
        gz: Float,
        ax: Float,
        ay: Float,
        az: Float,
    )

    external fun analyzeViewfinderHardwareBuffer(
        enginePtr: Long,
        hwBuffer: HardwareBuffer,
        cropX: Int,
        cropY: Int,
        cropW: Int,
        cropH: Int,
        pixelFormat: Int,
        timestampNs: Long,
        focalPx: Float,
        exposureS: Float,
        workingDistMm: Float,
        outHudScalars: FloatArray,
        outHudFlags: BooleanArray,
        outHudMeshUv: FloatArray?,
    ): Int

    external fun submitStillHardwareBuffer(
        enginePtr: Long,
        batchSessionId: Long,
        hwBuffer: HardwareBuffer,
        cropX: Int,
        cropY: Int,
        cropW: Int,
        cropH: Int,
        pixelFormat: Int,
        timestampNs: Long,
        focalPx: Float,
        exposureS: Float,
        workingDistMm: Float,
    ): Long

    external fun clearBatch(enginePtr: Long, batchSessionId: Long): Int

    external fun redewarpPage(enginePtr: Long, pageHandle: Long, profileMode: Int): Int

    external fun exportActiveBatchPdfToFd(enginePtr: Long, docUlid: String, destFd: Int): Int

    external fun reorderPages(
        enginePtr: Long,
        batchSessionId: Long,
        orderedPageHandles: LongArray,
    ): Int

    external fun getPageFlags(enginePtr: Long, pageHandle: Long): Int

    external fun setPageBarcodeHint(
        enginePtr: Long,
        pageHandle: Long,
        symbology: String,
        payload: String,
        hasMandatoryChecksum: Boolean,
        bboxNorm4: FloatArray,
    ): Int

    external fun copyPageThumbnailRgba8(
        enginePtr: Long,
        pageHandle: Long,
        outDims2: IntArray,
    ): ByteArray?

    external fun copyPageCompareRgba8(
        enginePtr: Long,
        pageHandle: Long,
        showOriginal: Boolean,
        outDims2: IntArray,
    ): ByteArray?

    external fun ingestImportedRgba8(
        enginePtr: Long,
        batchSessionId: Long,
        rgba8: ByteArray,
        width: Int,
        height: Int,
    ): Long

    external fun sealImportFdHpke(srcFd: Int, dstFd: Int, pkIngress32: ByteArray): Int

    external fun notifySystemPressure(enginePtr: Long, osAvailBytes: Long, thermalTier: Int)

    external fun openVaultPdfMemfd(vaultRoot: String, docId: String): Int

    external fun streamVaultPdfToFd(
        vaultRoot: String,
        docId: String,
        destFd: Int,
        scrubMode: Int,
    ): Int

    external fun readVaultPagePreviewWebp(
        vaultRoot: String,
        docId: String,
        pageNum: Int,
    ): ByteArray?

    external fun storeVaultPagePreviewRgba8(
        vaultRoot: String,
        docId: String,
        pageNum: Int,
        rgbaBytes: ByteArray,
        width: Int,
        height: Int,
    ): Int
}

fun NativeFrameBridge.exportDecryptedPdfToParcelFd(
    enginePtr: Long,
    docUlid: String,
    destPfd: ParcelFileDescriptor,
): Int = destPfd.use { pfd -> exportActiveBatchPdfToFd(enginePtr, docUlid, pfd.fd) }

fun NativeFrameBridge.copyThumbnailBitmap(enginePtr: Long, pageHandle: Long): Bitmap? {
    if (enginePtr == 0L || pageHandle <= 0L) return null
    val dims = IntArray(2)
    val rgba = copyPageThumbnailRgba8(enginePtr, pageHandle, dims)
    return rgba8BytesToBitmap(rgba, dims[0], dims[1])
}

fun NativeFrameBridge.copyCompareBitmap(
    enginePtr: Long,
    pageHandle: Long,
    showOriginal: Boolean,
): Bitmap? {
    if (enginePtr == 0L || pageHandle <= 0L) return null
    val dims = IntArray(2)
    val rgba = copyPageCompareRgba8(enginePtr, pageHandle, showOriginal, dims)
    return rgba8BytesToBitmap(rgba, dims[0], dims[1])
}

fun NativeFrameBridge.openVaultPdfParcelFd(
    vaultRoot: String,
    docId: String,
): ParcelFileDescriptor? {
    val fd = openVaultPdfMemfd(vaultRoot, docId)
    return if (fd >= 0) ParcelFileDescriptor.adoptFd(fd) else null
}

private fun rgba8BytesToBitmap(rgba: ByteArray?, width: Int, height: Int): Bitmap? {
    if (rgba == null || width <= 0 || height <= 0) return null
    val expectedBytesLong = width.toLong() * height.toLong() * 4L
    if (expectedBytesLong <= 0L || expectedBytesLong > rgba.size.toLong()) return null
    val bitmap = createBitmap(width, height)
    bitmap.copyPixelsFromBuffer(ByteBuffer.wrap(rgba, 0, expectedBytesLong.toInt()))
    return bitmap
}
