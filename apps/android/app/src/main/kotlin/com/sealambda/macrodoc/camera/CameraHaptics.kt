// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.camera

import android.os.VibrationEffect
import android.os.VibratorManager

internal fun VibratorManager?.triggerShutterPwleHaptic() {
    val vibrator = this?.defaultVibrator ?: return
    val effect =
        if (vibrator.areEnvelopeEffectsSupported()) {
            VibrationEffect.BasicEnvelopeBuilder()
                .setInitialSharpness(0.35f)
                .addControlPoint(0.25f, 0.55f, 12)
                .addControlPoint(0.92f, 0.95f, 18)
                .addControlPoint(0.0f, 0.40f, 14)
                .build()
        } else {
            VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK)
        }
    vibrator.vibrate(effect)
}

internal fun VibratorManager?.triggerGlareWarningPwleHaptic() {
    val vibrator = this?.defaultVibrator ?: return
    val effect =
        if (vibrator.areEnvelopeEffectsSupported()) {
            VibrationEffect.BasicEnvelopeBuilder()
                .setInitialSharpness(0.20f)
                .addControlPoint(0.45f, 0.25f, 20)
                .addControlPoint(0.0f, 0.20f, 15)
                .addControlPoint(0.45f, 0.25f, 20)
                .addControlPoint(0.0f, 0.20f, 15)
                .build()
        } else {
            VibrationEffect.createPredefined(VibrationEffect.EFFECT_DOUBLE_CLICK)
        }
    vibrator.vibrate(effect)
}
