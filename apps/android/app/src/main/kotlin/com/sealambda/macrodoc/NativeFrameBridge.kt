// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.hardware.HardwareBuffer
import android.os.ParcelFileDescriptor

/**
 * Zero-copy data-plane JNI bridge for Pixel Android 17 (API 37):
 * - Direct Rust JNI exports inside `libmacrodoc_ffi.so`
 *   (`Java_com_sealambda_macrodoc_NativeFrameBridge_*`).
 * - Bulk frames and PDFs cross strictly via `HardwareBuffer` or POSIX `int fd`.
 * - Control-plane calls (< 10 Hz, <= 64 KiB) invoke `uniffi.macrodoc_ffi.macrodocControl*`
 *   directly.
 */
object NativeFrameBridge {
    const val PIXFMT_NV12_FULLRANGE: Int = 1

    const val PROFILE_A_MRC: Int = 0
    const val PROFILE_B_FORENSIC: Int = 1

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

    external fun sealImportFdHpke(srcFd: Int, dstFd: Int, pkIngress32: ByteArray): Int

    external fun notifySystemPressure(enginePtr: Long, osAvailBytes: Long, thermalTier: Int)

    fun exportDecryptedPdfToParcelFd(
        enginePtr: Long,
        docUlid: String,
        destPfd: ParcelFileDescriptor,
    ): Int = destPfd.use { pfd -> exportActiveBatchPdfToFd(enginePtr, docUlid, pfd.fd) }
}
