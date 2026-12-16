// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.sealambda.macrodoc.camera.PixelCameraController
import java.util.Locale
import uniffi.macrodoc_ffi.FfiCaptureProfile

@Composable
fun ScannerCameraPane(
    modifier: Modifier,
    isDualPaneFoldable: Boolean,
    uiState: ScannerUiState,
    captureActions: ScannerCaptureActions,
    onOpenReview: () -> Unit,
) {
    Column(modifier = modifier.fillMaxWidth()) {
        Box(modifier = Modifier.weight(1f).fillMaxWidth().padding(horizontal = 12.dp)) {
            if (isDualPaneFoldable) {
                Row(
                    modifier = Modifier.fillMaxSize(),
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    ViewfinderCanvas(
                        modifier = Modifier.weight(1f).fillMaxHeight(),
                        uiState = uiState,
                        onSurfaceReady = captureActions.onSurfaceReady,
                        onSurfaceDestroyed = captureActions.onSurfaceDestroyed,
                    )
                    DualPaneDewarpedPreview(
                        modifier = Modifier.weight(1f).fillMaxHeight(),
                        uiState = uiState,
                        onOpenReview = onOpenReview,
                    )
                }
            } else {
                ViewfinderCanvas(
                    modifier = Modifier.fillMaxSize(),
                    uiState = uiState,
                    onSurfaceReady = captureActions.onSurfaceReady,
                    onSurfaceDestroyed = captureActions.onSurfaceDestroyed,
                )
            }
        }

        BottomThumbDeck(
            uiState = uiState,
            onToggleAutoShutter = captureActions.onToggleAutoShutter,
            onManualShutter = captureActions.onManualShutter,
            onToggleProfile = captureActions.onToggleProfile,
            onSaveBatch = captureActions.onSaveBatch,
            onOpenReview = onOpenReview,
        )
    }
}

@Composable
private fun ViewfinderCanvas(
    modifier: Modifier,
    uiState: ScannerUiState,
    onSurfaceReady: (Surface) -> Unit,
    onSurfaceDestroyed: () -> Unit,
) {
    val borderColor =
        when {
            uiState.hud.thumbTouchesInkMoat -> Color(0xFFFFB300)
            uiState.hud.autoShutterGreen -> Color(0xFF00C853)
            else -> MaterialTheme.colorScheme.outline
        }
    Box(
        modifier =
            modifier
                .clip(RoundedCornerShape(24.dp))
                .border(2.dp, borderColor, RoundedCornerShape(24.dp))
                .background(Color(0xFF101318), RoundedCornerShape(24.dp))
    ) {
        CameraPreviewSurface(
            modifier = Modifier.fillMaxSize(),
            onSurfaceReady = onSurfaceReady,
            onSurfaceDestroyed = onSurfaceDestroyed,
        )
        ViewfinderMeshOverlay(modifier = Modifier.fillMaxSize(), hud = uiState.hud)
        ViewfinderTelemetryOverlay(modifier = Modifier.align(Alignment.TopStart), uiState = uiState)
        if (uiState.autoShutterEnabled && uiState.hud.autoShutterDwellProgress > 0f) {
            LinearProgressIndicator(
                progress = { uiState.hud.autoShutterDwellProgress },
                modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(16.dp),
            )
        }
    }
}

@Composable
private fun CameraPreviewSurface(
    modifier: Modifier,
    onSurfaceReady: (Surface) -> Unit,
    onSurfaceDestroyed: () -> Unit,
) {
    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            SurfaceView(ctx).apply {
                holder.addCallback(
                    object : SurfaceHolder.Callback {
                        override fun surfaceCreated(holder: SurfaceHolder) {
                            onSurfaceReady(holder.surface)
                        }

                        override fun surfaceChanged(
                            holder: SurfaceHolder,
                            format: Int,
                            width: Int,
                            height: Int,
                        ) {
                            onSurfaceReady(holder.surface)
                        }

                        override fun surfaceDestroyed(holder: SurfaceHolder) {
                            onSurfaceDestroyed()
                        }
                    }
                )
            }
        },
    )
}

@Composable
private fun ViewfinderMeshOverlay(
    modifier: Modifier,
    hud: PixelCameraController.HudState,
) {
    Canvas(modifier = modifier) {
        val mesh = hud.meshVerticesUv
        if (mesh.size < 16 * 12 * 2 || hud.docConfidence < 0.25f) return@Canvas
        val wireColor = if (hud.autoShutterGreen) Color(0xCC00E676) else Color(0xAA40C4FF)
        val cols = 16
        val rows = 12
        for (r in 0 until rows) {
            for (c in 0 until cols) {
                val idx = (r * cols + c) * 2
                val p = Offset(mesh[idx] * size.width, mesh[idx + 1] * size.height)
                if (c + 1 < cols) {
                    val rIdx = (r * cols + (c + 1)) * 2
                    val pr = Offset(mesh[rIdx] * size.width, mesh[rIdx + 1] * size.height)
                    drawLine(wireColor, p, pr, strokeWidth = 2f)
                }
                if (r + 1 < rows) {
                    val dIdx = ((r + 1) * cols + c) * 2
                    val pd = Offset(mesh[dIdx] * size.width, mesh[dIdx + 1] * size.height)
                    drawLine(wireColor, p, pd, strokeWidth = 2f)
                }
            }
        }
    }
}

@Composable
private fun ViewfinderTelemetryOverlay(
    modifier: Modifier,
    uiState: ScannerUiState,
) {
    val hud = uiState.hud
    Column(
        modifier =
            modifier
                .background(Color(0x88000000), RoundedCornerShape(12.dp))
                .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text =
                if (hud.autoShutterGreen) {
                    "POST-OIS GATE GREEN (${"%.2f".format(Locale.US, hud.focusMtfCenter)} cy/px · conf=${"%.2f".format(Locale.US, hud.docConfidence)})"
                } else {
                    "HOLD STEADY · omega=${"%.3f".format(Locale.US, hud.postOisOmegaRadS)} rad/s · tilt=${"%.1f".format(Locale.US, hud.tiltDeg)}°"
                },
            color = Color.White,
            style = MaterialTheme.typography.labelMedium,
        )
        hud.cameraError?.let { errorText ->
            Text(
                text = errorText,
                color = Color(0xFFFF8A80),
                style = MaterialTheme.typography.labelSmall,
            )
        }
        val warningBanner =
            when {
                hud.thumbTouchesInkMoat ->
                    "Finger overlaps text — move thumb off ink to capture" to Color(0xFFFFB300)
                hud.glareClippedRatio > 0.10f ->
                    "Glare detected — tilt or tap shutter to capture anyway (NEEDS_REVIEW)" to
                        Color(0xFFFFD54F)
                hud.marginThumbWarning ->
                    "Thumb on page margin — tap shutter to capture anyway" to Color(0xFFFFD54F)
                else -> null
            }
        warningBanner?.let { (text, color) ->
            Text(text = text, color = color, style = MaterialTheme.typography.labelSmall)
        }
        if (uiState.mrzDetectedAutoProfileB) {
            Text(
                text = "ID/MRZ detected -> auto-switched to Profile B Forensic",
                color = Color(0xFFFFD54F),
                style = MaterialTheme.typography.labelSmall,
            )
        }
        if (uiState.preOcrBackfillQueued > 0) {
            Text(
                text = "${uiState.preOcrBackfillQueued} scan(s) queued for local OCR backfill",
                color = Color(0xFF90CAF9),
                style = MaterialTheme.typography.labelSmall,
            )
        }
    }
}

@Composable
private fun DualPaneDewarpedPreview(
    modifier: Modifier,
    uiState: ScannerUiState,
    onOpenReview: () -> Unit,
) {
    Card(
        modifier = modifier,
        shape = RoundedCornerShape(24.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
    ) {
        Column(
            modifier = Modifier.fillMaxSize().padding(16.dp),
            verticalArrangement = Arrangement.SpaceBetween,
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Foldable Dual-Pane · Dewarped 400 DPI",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "Piecewise-ARAP det(J) >= 0.15 · Segment Type 39 Lossless MRC",
                    style = MaterialTheme.typography.bodySmall,
                )
                Text(
                    text = "Pages in active K_spool batch: ${uiState.batchPageCount}",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Text(
                    text =
                        "Glare=${"%.1f".format(Locale.US, uiState.hud.glareClippedRatio * 100f)}% · Shadow=${"%.2f".format(Locale.US, uiState.hud.shadowRangeRatio)}",
                    style = MaterialTheme.typography.labelMedium,
                )
                if (uiState.needsReviewCount > 0) {
                    Text(
                        text =
                            "Abstaining fields tagged macrodoc:ocr-review-needed (${uiState.needsReviewCount})",
                        color = Color(0xFFE65100),
                        style = MaterialTheme.typography.labelMedium,
                    )
                }
            }
            OutlinedButton(onClick = onOpenReview, modifier = Modifier.fillMaxWidth()) {
                Text("Inspect Batch, Compare & Profile A/B")
            }
        }
    }
}

@Composable
private fun BottomThumbDeck(
    uiState: ScannerUiState,
    onToggleAutoShutter: (Boolean) -> Unit,
    onManualShutter: () -> Unit,
    onToggleProfile: (FfiCaptureProfile) -> Unit,
    onSaveBatch: () -> Unit,
    onOpenReview: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Auto", style = MaterialTheme.typography.labelLarge)
                Spacer(modifier = Modifier.width(6.dp))
                Switch(
                    checked = uiState.autoShutterEnabled,
                    onCheckedChange = onToggleAutoShutter,
                )
            }

            Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                FilterChip(
                    selected = uiState.profile == FfiCaptureProfile.PROFILE_A_MRC,
                    onClick = { onToggleProfile(FfiCaptureProfile.PROFILE_A_MRC) },
                    label = { Text("A") },
                )
                FilterChip(
                    selected = uiState.profile == FfiCaptureProfile.PROFILE_B_FORENSIC,
                    onClick = { onToggleProfile(FfiCaptureProfile.PROFILE_B_FORENSIC) },
                    label = { Text("B") },
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedButton(onClick = onOpenReview) { Text("Batch: ${uiState.batchPageCount} pg") }

            Button(onClick = onManualShutter, shape = CircleShape) { Text("Capture") }

            Button(
                onClick = onSaveBatch,
                enabled = uiState.batchPageCount > 0,
                colors =
                    ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.primary),
            ) {
                Text("Save")
            }
        }
    }
}
