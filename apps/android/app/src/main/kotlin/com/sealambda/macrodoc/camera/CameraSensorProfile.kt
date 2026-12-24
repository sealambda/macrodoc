// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.camera

import android.graphics.ImageFormat
import android.graphics.Rect
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.util.Size
import kotlin.math.abs

internal data class CameraSensorProfile(
    val sensorActiveArray: Rect = Rect(0, 0, 4080, 3072),
    val sensorPhysicalWidthMm: Float = 7.0f,
    val defaultFocalLengthMm: Float = 6.7f,
    val defaultFocalPx: Float = 3200f,
    val intrinsicFx: Float = 0f,
    val viewfinderSize: Size = Size(1280, 960),
    val stillImageSize: Size = Size(4080, 3072),
) {
    /** Focal length in pixels of an output image that covers the whole active array. */
    fun resolveOutputFocalPx(
        outputWidthPx: Float,
        latestFocalLengthMm: Float,
        latestFocalPx: Float,
    ): Float {
        val activeW = sensorActiveArray.width().coerceAtLeast(2).toFloat()
        val fullFx =
            when {
                intrinsicFx > 10f -> intrinsicFx
                sensorPhysicalWidthMm > 0f ->
                    (latestFocalLengthMm / sensorPhysicalWidthMm) * activeW
                else -> latestFocalPx
            }
        return fullFx * (outputWidthPx.coerceAtLeast(2f) / activeW)
    }

    companion object {
        fun fromCharacteristics(chars: CameraCharacteristics): CameraSensorProfile {
            val baseActive =
                chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
                    ?: Rect(0, 0, 4080, 3072)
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

            return CameraSensorProfile(
                sensorActiveArray = baseActive,
                sensorPhysicalWidthMm = physicalWidthMm,
                defaultFocalLengthMm = focalMm,
                defaultFocalPx = focalPx,
                intrinsicFx =
                    chars.get(CameraCharacteristics.LENS_INTRINSIC_CALIBRATION)?.firstOrNull()
                        ?: 0f,
                viewfinderSize = pickPreviewAnalysisSize(yuvSizes),
                stillImageSize =
                    pickLargestSize(yuvSizes + highResSizes)
                        ?: Size(baseActive.width(), baseActive.height()),
            )
        }
    }
}

/** The largest size keeps the full field of view, and Rust decides on the center crop. */
internal fun pickLargestSize(sizes: List<Size>): Size? = sizes.maxByOrNull {
    it.width.toLong() * it.height.toLong()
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
