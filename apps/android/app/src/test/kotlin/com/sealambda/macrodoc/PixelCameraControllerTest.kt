// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import com.sealambda.macrodoc.camera.PixelCameraController
import com.sealambda.macrodoc.camera.PixelCameraController.RoiRect

class PixelCameraControllerTest {
    private fun assertEquals(expected: Any?, actual: Any?, label: String) {
        if (expected != actual) {
            throw AssertionError("$label: expected <$expected>, actual <$actual>")
        }
    }

    @MacrodocTest
    fun yuvStillWithScalerCropActiveDoesNotDoubleCrop() {
        // SCALER_CROP_REGION already cropped a 50 MP (8160x6144) sensor down to 1.5x ROI
        // (5440x4096).
        val crop =
            PixelCameraController.resolveStillFrameCropRect(
                imageWidth = 5440,
                imageHeight = 4096,
                scalerCropApplied = true,
            )
        assertEquals(
            RoiRect(x = 0, y = 0, width = 5440, height = 4096),
            crop,
            "no 2.25x double-crop",
        )
    }

    @MacrodocTest
    fun yuvStillWithoutScalerCropApplies15xCenterRoi() {
        val crop =
            PixelCameraController.resolveStillFrameCropRect(
                imageWidth = 8160,
                imageHeight = 6144,
                scalerCropApplied = false,
            )
        assertEquals(
            RoiRect(x = 1360, y = 1024, width = 5440, height = 4096),
            crop,
            "1.5x center ROI",
        )
    }

    @MacrodocTest
    fun stillRoiSizeSelectionAvoids50MpIspUpscale() {
        val roi = PixelCameraController.computeCenter15xRoi(8160, 6144) // 5440x4096
        val chosen =
            PixelCameraController.pickStillRoiDimensions(
                listOf(8160 to 6144, 4080 to 3072, 1920 to 1440),
                roi,
            )
        assertEquals(4080 to 3072, chosen, "must not upscale 1.5x ROI back to 50 MP")
    }
}
