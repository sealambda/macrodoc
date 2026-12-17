// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.camera

import android.graphics.ImageFormat
import android.graphics.Rect
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.util.Size
import kotlin.math.abs

internal data class CameraSensorProfile(
    val supportsUltraHighRes: Boolean = false,
    val sensorActiveArray: Rect = Rect(0, 0, 4080, 3072),
    val sensorMaxResArray: Rect = Rect(0, 0, 8160, 6144),
    val sensorPhysicalWidthMm: Float = 7.0f,
    val defaultFocalLengthMm: Float = 6.7f,
    val defaultFocalPx: Float = 3200f,
    val intrinsicFxBinned: Float = 0f,
    val intrinsicFxMaxRes: Float = 0f,
    val viewfinderSize: Size = Size(1280, 960),
    val stillImageSize: Size = Size(4080, 3072),
) {
    fun stillCaptureArray(): Rect =
        if (supportsUltraHighRes) sensorMaxResArray else sensorActiveArray

    fun resolveOutputFocalPx(
        isMaxResStill: Boolean,
        cropWidthPx: Float,
        outputWidthPx: Float,
        latestFocalLengthMm: Float,
        latestFocalPx: Float,
    ): Float {
        val baseArray = if (isMaxResStill) sensorMaxResArray else sensorActiveArray
        val activeW = baseArray.width().coerceAtLeast(2).toFloat()
        val fullFx =
            when {
                isMaxResStill && intrinsicFxMaxRes > 10f -> intrinsicFxMaxRes
                !isMaxResStill && intrinsicFxBinned > 10f -> intrinsicFxBinned
                sensorPhysicalWidthMm > 0f ->
                    (latestFocalLengthMm / sensorPhysicalWidthMm) * activeW
                else -> latestFocalPx
            }
        val cropW = cropWidthPx.coerceAtLeast(2f)
        val outW = outputWidthPx.coerceAtLeast(2f)
        return fullFx * (outW / cropW)
    }

    companion object {
        fun fromCharacteristics(chars: CameraCharacteristics): CameraSensorProfile {
            val caps =
                chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
            val supportsUltra =
                caps.contains(
                    CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_ULTRA_HIGH_RESOLUTION_SENSOR
                )
            val baseActive =
                chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
                    ?: Rect(0, 0, 4080, 3072)
            val maxResArray =
                if (supportsUltra) {
                    chars.get(
                        CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE_MAXIMUM_RESOLUTION
                    ) ?: baseActive
                } else {
                    baseActive
                }
            val physicalWidthMm =
                chars.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)?.width ?: 7.0f
            val focalLengths = chars.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
            val focalMm = focalLengths?.firstOrNull() ?: 6.7f
            val focalPx =
                if (focalLengths != null && focalLengths.isNotEmpty() && physicalWidthMm > 0f) {
                    (focalMm / physicalWidthMm) * baseActive.width().toFloat()
                } else {
                    3200f
                }

            val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val yuvSizes = (map?.getOutputSizes(ImageFormat.YUV_420_888) ?: emptyArray()).toList()
            val highResSizes =
                (map?.getHighResolutionOutputSizes(ImageFormat.YUV_420_888) ?: emptyArray())
                    .toList()
            val activeRect = if (supportsUltra) maxResArray else baseActive

            return CameraSensorProfile(
                supportsUltraHighRes = supportsUltra,
                sensorActiveArray = baseActive,
                sensorMaxResArray = maxResArray,
                sensorPhysicalWidthMm = physicalWidthMm,
                defaultFocalLengthMm = focalMm,
                defaultFocalPx = focalPx,
                intrinsicFxBinned = readFirstIntrinsic(chars, isMaxRes = false),
                intrinsicFxMaxRes = readFirstIntrinsic(chars, isMaxRes = true),
                viewfinderSize = pickPreviewAnalysisSize(yuvSizes),
                stillImageSize = resolveStillSize(yuvSizes, highResSizes, activeRect),
            )
        }
    }
}

private fun readFirstIntrinsic(chars: CameraCharacteristics, isMaxRes: Boolean): Float {
    val key =
        if (isMaxRes) {
            CameraCharacteristics.LENS_INTRINSIC_CALIBRATION_MAXIMUM_RESOLUTION
        } else {
            CameraCharacteristics.LENS_INTRINSIC_CALIBRATION
        }
    return chars.get(key)?.firstOrNull() ?: 0f
}

private fun resolveStillSize(
    yuvSizes: List<Size>,
    highResSizes: List<Size>,
    activeRect: Rect,
): Size {
    val targetRoi =
        PixelCameraController.computeCenter15xRoi(activeRect.width(), activeRect.height())
    val combined = (highResSizes + yuvSizes).distinct()
    return PixelCameraController.pickStillRoiSize(combined, targetRoi)
        ?: yuvSizes.maxByOrNull { it.width.toLong() * it.height.toLong() }
        ?: Size(targetRoi.width, targetRoi.height)
}

internal fun selectBackCameraId(mgr: CameraManager): String? {
    for (id in mgr.cameraIdList) {
        val chars = mgr.getCameraCharacteristics(id)
        if (
            chars.get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
        ) {
            return id
        }
    }
    return mgr.cameraIdList.firstOrNull()
}

private fun pickPreviewAnalysisSize(sizes: List<Size>): Size {
    val candidates = sizes.filter { it.width <= 1440 && it.height <= 1080 }
    return candidates.maxByOrNull { s ->
        val ratioPenalty = abs((s.width.toFloat() / s.height.coerceAtLeast(1)) - (4f / 3f))
        (s.width * s.height) - (ratioPenalty * 500_000f).toInt()
    } ?: sizes.minByOrNull { it.width * it.height } ?: Size(1280, 960)
}
