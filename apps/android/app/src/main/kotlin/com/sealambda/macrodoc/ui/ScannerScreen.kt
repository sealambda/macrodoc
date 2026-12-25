// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.content.res.Configuration
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AssistChip
import androidx.compose.material3.AssistChipDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.FilterChip
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import com.sealambda.macrodoc.camera.PixelCameraController
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import kotlinx.coroutines.CancellationException
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiFlushSummary
import uniffi.macrodoc_ffi.FfiLanPackCatalogEntry
import uniffi.macrodoc_ffi.FfiModelPackStatus
import uniffi.macrodoc_ffi.FfiSearchHit
import uniffi.macrodoc_ffi.FfiSyncJobSummary
import uniffi.macrodoc_ffi.FfiSyncTargetKind
import uniffi.macrodoc_ffi.FfiVaultStatus

private const val PREVIEW_WIDTH_PX = 1440
private const val PREVIEW_HEIGHT_PX = 1080

/** Mirrors the tilt limit of the Rust shutter gate. */
private const val MAX_TILT_DEG = 22f

enum class ScannerRoute {
    SCANNER,
    REVIEW_SHEET,
    VAULT_SEARCH,
    OUTBOX_JOBS,
    MODEL_PACKS,
    SECURITY_SETTINGS,
}

data class SyncTargetDraft(
    val targetId: String = "paperless-default",
    val kind: FfiSyncTargetKind = FfiSyncTargetKind.PAPERLESS_NGX,
    val baseUrl: String = "",
    val authToken: String = "",
    val repoUrl: String = "",
    val gitTransport: String = "smart_http",
    val gitBranchRef: String = "refs/heads/main",
    val gitAuthHeader: String = "",
) {
    val hasServer: Boolean
        get() = baseUrl.isNotBlank() || repoUrl.isNotBlank()
}

internal const val NO_SERVER_MESSAGE =
    "No upload server set up. Documents are safe on this phone and wait here until you add one."

internal fun countOf(n: Number, noun: String): String =
    if (n.toLong() == 1L) "1 $noun" else "$n ${noun}s"

data class ScannerUiState(
    val autoShutterEnabled: Boolean = true,
    val batchPageCount: Int = 0,
    val saving: Boolean = false,
    val profile: FfiCaptureProfile = FfiCaptureProfile.PROFILE_A_MRC,
    val mrzDetectedAutoProfileB: Boolean = false,
    val needsReviewCount: Int = 0,
    val preOcrBackfillQueued: Int = 0,
    val strictScreenShield: Boolean = false,
    val vaultUnlocked: Boolean = false,
    val recoveryKeyConfigured: Boolean = false,
    val outboxPendingCount: Int = 0,
    val hud: PixelCameraController.HudState = PixelCameraController.HudState(),
    val diagnostics: StrongBoxKeystoreBridge.UpdateSecurityDiagnostics? = null,
    val vaultStatus: FfiVaultStatus? = null,
    val searchQuery: String = "",
    val searchHits: List<FfiSearchHit> = emptyList(),
    val searchBusy: Boolean = false,
    val outboxJobs: List<FfiSyncJobSummary> = emptyList(),
    val outboxBusy: Boolean = false,
    val lastFlushSummary: FfiFlushSummary? = null,
    val ingressFingerprint: String? = null,
    val targetDraft: SyncTargetDraft = SyncTargetDraft(),
    val batchTitle: String = "",
    val batchDateIso: String = "2026-12-12",
    val newTagName: String = "",
    val restoreRecoveryHex: String = "",
    val recoveryKeyHex: String? = null,
    val statusMessage: String? = null,
    val isErrorStatus: Boolean = false,
    val packPairingUriInput: String = "",
    val packCatalogUrl: String = "",
    val packPubkeyMinisign: String = "",
    val isUnmeteredWifi: Boolean = true,
    val packBusy: Boolean = false,
    val modelPacks: List<FfiModelPackStatus> = emptyList(),
    val lanPackCatalog: List<FfiLanPackCatalogEntry> = emptyList(),
)

@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun ScannerScreen(
    uiState: ScannerUiState,
    captureActions: ScannerCaptureActions,
    vaultActions: VaultSyncActions,
    packActions: ModelPackActions,
    onDismissStatus: () -> Unit,
    onCredentialScreenActive: (Boolean) -> Unit,
) {
    val isDualPaneFoldable = rememberIsDualPaneFoldable()
    var activeRoute by remember { mutableStateOf(ScannerRoute.SCANNER) }
    var backProgress by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(activeRoute) {
        onCredentialScreenActive(activeRoute == ScannerRoute.SECURITY_SETTINGS)
        when (activeRoute) {
            ScannerRoute.OUTBOX_JOBS -> vaultActions.onRefreshOutbox()
            ScannerRoute.MODEL_PACKS -> packActions.onRefreshPacks()
            else -> Unit
        }
    }

    PredictiveBackHandler(enabled = activeRoute != ScannerRoute.SCANNER) { progress ->
        try {
            progress.collect { event -> backProgress = event.progress }
            backProgress = 0f
            activeRoute = ScannerRoute.SCANNER
        } catch (_: CancellationException) {
            backProgress = 0f
        }
    }

    MaterialExpressiveTheme {
        Surface(
            modifier =
                Modifier.fillMaxSize().graphicsLayer {
                    val scale = 1f - (backProgress * 0.06f)
                    scaleX = scale
                    scaleY = scale
                },
            color = MaterialTheme.colorScheme.background,
        ) {
            Column(modifier = Modifier.fillMaxSize().safeDrawingPadding()) {
                TopTelemetryBar(
                    uiState = uiState,
                    activeRoute = activeRoute,
                    onSelectRoute = { activeRoute = it },
                )

                if (uiState.saving) {
                    SavingBanner(uiState.batchPageCount)
                } else
                    uiState.statusMessage?.let { msg ->
                        StatusBannerCard(
                            message = msg,
                            isError = uiState.isErrorStatus,
                            onDismiss = onDismissStatus,
                        )
                    }

                ScannerRouteContent(
                    modifier = Modifier.weight(1f),
                    activeRoute = activeRoute,
                    isDualPaneFoldable = isDualPaneFoldable,
                    uiState = uiState,
                    captureActions = captureActions,
                    vaultActions = vaultActions,
                    packActions = packActions,
                    onNavigate = { activeRoute = it },
                )
            }
        }
    }
}

@Composable
private fun rememberIsDualPaneFoldable(): Boolean {
    val activity = LocalActivity.current
    var isDualPane by remember { mutableStateOf(false) }
    LaunchedEffect(activity) {
        if (activity != null) {
            WindowInfoTracker.getOrCreate(activity).windowLayoutInfo(activity).collect { layoutInfo
                ->
                isDualPane =
                    layoutInfo.displayFeatures.filterIsInstance<FoldingFeature>().any {
                        it.isSeparating && it.orientation == FoldingFeature.Orientation.VERTICAL
                    }
            }
        }
    }
    return isDualPane
}

@Composable
private fun StatusBannerCard(
    message: String,
    isError: Boolean,
    onDismiss: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 4.dp),
        colors =
            CardDefaults.cardColors(
                containerColor =
                    if (isError) {
                        MaterialTheme.colorScheme.errorContainer
                    } else {
                        MaterialTheme.colorScheme.secondaryContainer
                    }
            ),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = message,
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.bodySmall,
                color =
                    if (isError) {
                        MaterialTheme.colorScheme.onErrorContainer
                    } else {
                        MaterialTheme.colorScheme.onSecondaryContainer
                    },
            )
            OutlinedButton(onClick = onDismiss) { Text("OK") }
        }
    }
}

@Composable
private fun SavingBanner(pageCount: Int) {
    val view = LocalView.current
    DisposableEffect(view) {
        view.keepScreenOn = true
        onDispose { view.keepScreenOn = false }
    }
    Column(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text("Saving ${countOf(pageCount, "page")}. Keep the app open.")
        LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
    }
}

@Composable
private fun ScannerRouteContent(
    modifier: Modifier,
    activeRoute: ScannerRoute,
    isDualPaneFoldable: Boolean,
    uiState: ScannerUiState,
    captureActions: ScannerCaptureActions,
    vaultActions: VaultSyncActions,
    packActions: ModelPackActions,
    onNavigate: (ScannerRoute) -> Unit,
) {
    when (activeRoute) {
        ScannerRoute.SCANNER ->
            ScannerCameraPane(
                modifier = modifier,
                isDualPaneFoldable = isDualPaneFoldable,
                uiState = uiState,
                captureActions = captureActions,
                onOpenReview = { onNavigate(ScannerRoute.REVIEW_SHEET) },
            )
        ScannerRoute.REVIEW_SHEET ->
            ReviewBatchPane(
                modifier = modifier,
                uiState = uiState,
                onToggleProfile = captureActions.onToggleProfile,
                onUpdateBatchMeta = vaultActions.onUpdateBatchMeta,
                onUpdateTargetDraft = vaultActions.onUpdateTargetDraft,
                onSaveTargetConfig = vaultActions.onSaveTargetConfig,
                onNewTagNameChange = vaultActions.onNewTagNameChange,
                onConfirmCreateServerTag = vaultActions.onConfirmCreateServerTag,
                onSaveBatch = captureActions.onSaveBatch,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
            )
        ScannerRoute.VAULT_SEARCH ->
            VaultSearchPane(
                modifier = modifier,
                uiState = uiState,
                onUnlockVault = vaultActions.onUnlockVault,
                onLockVault = vaultActions.onLockVault,
                onSearchQueryChange = vaultActions.onSearchQueryChange,
                onExecuteVaultSearch = vaultActions.onExecuteVaultSearch,
                onExportVaultPdf = vaultActions.onExportVaultPdf,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
            )
        ScannerRoute.OUTBOX_JOBS ->
            OutboxJobsPane(
                modifier = modifier,
                uiState = uiState,
                onRefreshOutbox = vaultActions.onRefreshOutbox,
                onFlushOutboxNow = vaultActions.onFlushOutboxNow,
                onScheduleBackgroundSync = vaultActions.onTriggerSyncNow,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
            )
        ScannerRoute.MODEL_PACKS ->
            ModelPacksPane(
                modifier = modifier,
                uiState = uiState,
                actions = packActions,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
            )
        ScannerRoute.SECURITY_SETTINGS ->
            SecurityShieldPane(
                modifier = modifier,
                uiState = uiState,
                onToggleStrictScreenShield = vaultActions.onToggleStrictScreenShield,
                onUnlockVault = vaultActions.onUnlockVault,
                onGenerateRecoveryKey = vaultActions.onGenerateRecoveryKey,
                onRestoreRecoveryKeyChange = vaultActions.onRestoreRecoveryKeyChange,
                onRestoreRecoveryBackup = vaultActions.onRestoreRecoveryBackup,
                onCopySensitiveValue = vaultActions.onCopySensitiveValue,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
            )
    }
}

@Composable
private fun ScannerCameraPane(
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
private fun TopTelemetryBar(
    uiState: ScannerUiState,
    activeRoute: ScannerRoute,
    onSelectRoute: (ScannerRoute) -> Unit,
) {
    Row(
        modifier =
            Modifier.fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = 12.dp, vertical = 8.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        FilterChip(
            selected = activeRoute == ScannerRoute.SCANNER,
            onClick = { onSelectRoute(ScannerRoute.SCANNER) },
            label = { Text("Scan") },
        )
        FilterChip(
            selected = activeRoute == ScannerRoute.VAULT_SEARCH,
            onClick = { onSelectRoute(ScannerRoute.VAULT_SEARCH) },
            label = {
                val count = uiState.vaultStatus?.documentCount ?: 0uL
                Text(if (uiState.vaultUnlocked) "Vault ($count)" else "Vault (Locked)")
            },
        )
        FilterChip(
            selected = activeRoute == ScannerRoute.OUTBOX_JOBS,
            onClick = { onSelectRoute(ScannerRoute.OUTBOX_JOBS) },
            label = {
                Text(
                    if (uiState.outboxPendingCount > 0) {
                        "Outbox (${uiState.outboxPendingCount})"
                    } else {
                        "Outbox"
                    }
                )
            },
        )
        FilterChip(
            selected = activeRoute == ScannerRoute.MODEL_PACKS,
            onClick = { onSelectRoute(ScannerRoute.MODEL_PACKS) },
            label = {
                val installedCount = uiState.modelPacks.count { it.installed }
                Text(if (installedCount > 0) "Packs ($installedCount)" else "Packs")
            },
        )
        if (uiState.needsReviewCount > 0 || uiState.batchPageCount > 0) {
            AssistChip(
                onClick = { onSelectRoute(ScannerRoute.REVIEW_SHEET) },
                label = {
                    Text(
                        if (uiState.needsReviewCount > 0) {
                            "Review (${uiState.needsReviewCount})"
                        } else {
                            "Batch (${uiState.batchPageCount})"
                        }
                    )
                },
                colors =
                    if (uiState.needsReviewCount > 0) {
                        AssistChipDefaults.assistChipColors(
                            containerColor = Color(0xFFFFB300),
                            labelColor = Color.Black,
                        )
                    } else {
                        AssistChipDefaults.assistChipColors()
                    },
            )
        }
        FilterChip(
            selected = activeRoute == ScannerRoute.SECURITY_SETTINGS,
            onClick = { onSelectRoute(ScannerRoute.SECURITY_SETTINGS) },
            label = {
                val label =
                    if (uiState.profile == FfiCaptureProfile.PROFILE_B_FORENSIC) {
                        "Shield · B"
                    } else {
                        "Shield · A"
                    }
                Text(label)
            },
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
    // The 4:3 sensor stream is shown rotated in portrait; any other box shape stretches it.
    val portrait = LocalConfiguration.current.orientation == Configuration.ORIENTATION_PORTRAIT
    Box(modifier = modifier, contentAlignment = Alignment.Center) {
        Box(
            modifier =
                Modifier.aspectRatio(if (portrait) 3f / 4f else 4f / 3f)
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
            ViewfinderTelemetryOverlay(
                modifier = Modifier.align(Alignment.TopStart),
                uiState = uiState,
            )
            if (uiState.autoShutterEnabled && uiState.hud.autoShutterDwellProgress > 0f) {
                LinearProgressIndicator(
                    progress = { uiState.hud.autoShutterDwellProgress },
                    modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(16.dp),
                )
            }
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
                holder.setFixedSize(PREVIEW_WIDTH_PX, PREVIEW_HEIGHT_PX)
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
    // Live 16x12 IMU-propagated 3D HUD wireframe overlay from MacrodocHudTelemetry.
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
                    "Ready, keep still"
                } else if (uiState.autoShutterEnabled && hud.waitingForNextPage) {
                    "Page captured. Move to the next page"
                } else if (hud.tiltDeg > MAX_TILT_DEG) {
                    "Hold the phone flat above the page (tilt ${"%.0f".format(hud.tiltDeg)}°, max ${MAX_TILT_DEG.toInt()}°)"
                } else {
                    "Hold steady"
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
                    "Your finger covers text. Move it to take the photo" to Color(0xFFFFB300)
                hud.glareClippedRatio > 0.10f ->
                    "Glare on the page. Change the angle, or tap Capture anyway" to
                        Color(0xFFFFD54F)
                hud.marginThumbWarning ->
                    "Finger on the page edge. Tap Capture to take it anyway" to Color(0xFFFFD54F)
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
                        "Glare=${"%.1f".format(uiState.hud.glareClippedRatio * 100f)}% · Shadow=${"%.2f".format(uiState.hud.shadowRangeRatio)}",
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
                Text("Inspect Batch, Target & Profile A/B")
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
                    enabled = !uiState.saving,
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
            OutlinedButton(onClick = onOpenReview) {
                Text("Batch: ${uiState.batchPageCount} pg")
            }

            Button(
                onClick = onManualShutter,
                enabled = !uiState.saving,
                shape = CircleShape,
            ) {
                Text("Capture")
            }

            Button(
                onClick = onSaveBatch,
                enabled = uiState.batchPageCount > 0 && !uiState.saving,
                colors =
                    ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.primary),
            ) {
                Text("Save")
            }
        }
    }
}

@Composable
private fun ReviewBatchPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    onToggleProfile: (FfiCaptureProfile) -> Unit,
    onUpdateBatchMeta: (title: String, dateIso: String) -> Unit,
    onUpdateTargetDraft: (SyncTargetDraft) -> Unit,
    onSaveTargetConfig: (SyncTargetDraft) -> Unit,
    onNewTagNameChange: (String) -> Unit,
    onConfirmCreateServerTag: (String) -> Unit,
    onSaveBatch: () -> Unit,
    onBack: () -> Unit,
) {
    Column(
        modifier = modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Review pages", style = MaterialTheme.typography.titleLarge)
        Text(
            text =
                "${countOf(uiState.batchPageCount, "page")} not saved yet, ${uiState.needsReviewCount} to check. You can switch between A and B at any time.",
            style = MaterialTheme.typography.bodyMedium,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(
                selected = uiState.profile == FfiCaptureProfile.PROFILE_A_MRC,
                onClick = { onToggleProfile(FfiCaptureProfile.PROFILE_A_MRC) },
                label = { Text("Profile A (MRC)") },
            )
            FilterChip(
                selected = uiState.profile == FfiCaptureProfile.PROFILE_B_FORENSIC,
                onClick = { onToggleProfile(FfiCaptureProfile.PROFILE_B_FORENSIC) },
                label = { Text("Profile B (Forensic)") },
            )
        }

        OutlinedTextField(
            value = uiState.batchTitle,
            onValueChange = { onUpdateBatchMeta(it, uiState.batchDateIso) },
            label = { Text("Document Title") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        OutlinedTextField(
            value = uiState.batchDateIso,
            onValueChange = { onUpdateBatchMeta(uiState.batchTitle, it) },
            label = { Text("Document Date (YYYY-MM-DD)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )

        Button(
            onClick = onSaveBatch,
            enabled = uiState.batchPageCount > 0 && !uiState.saving,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Text("Save")
        }

        Text(
            "Upload server (optional)",
            style = MaterialTheme.typography.titleMedium,
        )
        val draft = uiState.targetDraft
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(
                selected = draft.kind == FfiSyncTargetKind.PAPERLESS_NGX,
                onClick = {
                    onUpdateTargetDraft(draft.copy(kind = FfiSyncTargetKind.PAPERLESS_NGX))
                },
                label = { Text("Paperless-ngx") },
            )
            FilterChip(
                selected = draft.kind == FfiSyncTargetKind.GIT_INBOX,
                onClick = { onUpdateTargetDraft(draft.copy(kind = FfiSyncTargetKind.GIT_INBOX)) },
                label = { Text("Git Inbox") },
            )
        }
        OutlinedTextField(
            value = draft.targetId,
            onValueChange = { onUpdateTargetDraft(draft.copy(targetId = it)) },
            label = { Text("Target ID") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        if (draft.kind == FfiSyncTargetKind.PAPERLESS_NGX) {
            OutlinedTextField(
                value = draft.baseUrl,
                onValueChange = { onUpdateTargetDraft(draft.copy(baseUrl = it)) },
                label = { Text("Paperless Base URL (https://...)") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
            )
            OutlinedTextField(
                value = draft.authToken,
                onValueChange = { onUpdateTargetDraft(draft.copy(authToken = it)) },
                label = { Text("Paperless API Token") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                OutlinedTextField(
                    value = uiState.newTagName,
                    onValueChange = onNewTagNameChange,
                    label = { Text("Approved Tag Name") },
                    modifier = Modifier.weight(1f),
                    singleLine = true,
                )
                OutlinedButton(
                    onClick = { onConfirmCreateServerTag(uiState.newTagName) },
                    enabled = uiState.newTagName.isNotBlank() && draft.baseUrl.isNotBlank(),
                ) {
                    Text("+ Create Tag")
                }
            }
        } else {
            OutlinedTextField(
                value = draft.repoUrl,
                onValueChange = { onUpdateTargetDraft(draft.copy(repoUrl = it)) },
                label = { Text("Git Smart-HTTP Repo URL (https://...)") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
            )
            OutlinedTextField(
                value = draft.gitBranchRef,
                onValueChange = { onUpdateTargetDraft(draft.copy(gitBranchRef = it)) },
                label = { Text("Branch Ref (refs/heads/main)") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
            )
            OutlinedTextField(
                value = draft.gitAuthHeader,
                onValueChange = { onUpdateTargetDraft(draft.copy(gitAuthHeader = it)) },
                label = { Text("Authorization Header (optional)") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
            )
        }

        OutlinedButton(
            onClick = { onSaveTargetConfig(draft) },
            modifier = Modifier.fillMaxWidth(),
        ) {
            Text("Save server settings")
        }

        Button(onClick = onBack) {
            Text("Back to Scanner")
        }
    }
}

@Composable
private fun VaultSearchPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    onUnlockVault: () -> Unit,
    onLockVault: () -> Unit,
    onSearchQueryChange: (String) -> Unit,
    onExecuteVaultSearch: (String) -> Unit,
    onExportVaultPdf: (FfiSearchHit) -> Unit,
    onBack: () -> Unit,
) {
    LaunchedEffect(uiState.vaultUnlocked, uiState.vaultStatus?.documentCount) {
        if (uiState.vaultUnlocked) onExecuteVaultSearch(uiState.searchQuery)
    }
    Column(
        modifier = modifier.fillMaxWidth().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Your documents", style = MaterialTheme.typography.titleLarge)
            if (uiState.vaultUnlocked) {
                OutlinedButton(onClick = onLockVault) { Text("Lock") }
            } else {
                Button(onClick = onUnlockVault) { Text("Unlock") }
            }
        }

        uiState.vaultStatus?.let { st ->
            Text(
                text = countOf(st.documentCount.toLong(), "document"),
                style = MaterialTheme.typography.labelMedium,
            )
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            OutlinedTextField(
                value = uiState.searchQuery,
                onValueChange = onSearchQueryChange,
                label = { Text("Search titles and text") },
                modifier = Modifier.weight(1f),
                singleLine = true,
            )
            Button(
                onClick = { onExecuteVaultSearch(uiState.searchQuery) },
                enabled = uiState.vaultUnlocked && !uiState.searchBusy,
            ) {
                Text("Search")
            }
        }

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            AssistChip(
                onClick = {
                    onSearchQueryChange("")
                    onExecuteVaultSearch("")
                },
                enabled = uiState.vaultUnlocked,
                label = { Text("Recent") },
            )
            AssistChip(
                onClick = {
                    onSearchQueryChange("macrodoc:ocr-pending")
                    onExecuteVaultSearch("macrodoc:ocr-pending")
                },
                enabled = uiState.vaultUnlocked,
                label = { Text("No text yet") },
            )
        }

        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(uiState.searchHits, key = { it.docId }) { hit ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                hit.title,
                                modifier = Modifier.weight(1f),
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(hit.docDate, style = MaterialTheme.typography.labelMedium)
                        }
                        if (hit.snippet.isNotBlank()) {
                            Text(hit.snippet, style = MaterialTheme.typography.bodySmall)
                        }
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            if (hit.needsReview) {
                                Text(
                                    text = "Needs review",
                                    color = Color(0xFFE65100),
                                    style = MaterialTheme.typography.labelSmall,
                                    fontWeight = FontWeight.Bold,
                                )
                            } else {
                                Spacer(modifier = Modifier.width(1.dp))
                            }
                            OutlinedButton(
                                onClick = { onExportVaultPdf(hit) },
                                enabled = uiState.vaultUnlocked && hit.localPdfResident,
                            ) {
                                Text("Export PDF")
                            }
                        }
                    }
                }
            }
        }

        Button(onClick = onBack) { Text("Back to Scanner") }
    }
}

@Composable
private fun OutboxJobsPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    onRefreshOutbox: () -> Unit,
    onFlushOutboxNow: () -> Unit,
    onScheduleBackgroundSync: () -> Unit,
    onBack: () -> Unit,
) {
    Column(
        modifier = modifier.fillMaxWidth().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text("Uploads", style = MaterialTheme.typography.titleLarge)
        if (!uiState.targetDraft.hasServer) {
            Text(NO_SERVER_MESSAGE, style = MaterialTheme.typography.bodyMedium)
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Button(
                onClick = onFlushOutboxNow,
                enabled = !uiState.outboxBusy,
            ) {
                Text(if (uiState.outboxBusy) "Uploading..." else "Upload now")
            }
            OutlinedButton(onClick = onScheduleBackgroundSync) {
                Text("In background")
            }
            OutlinedButton(onClick = onRefreshOutbox) {
                Text("Refresh")
            }
        }

        uiState.lastFlushSummary?.let { fs ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Text(
                    text =
                        "Last upload: ${fs.succeededCount} sent, ${fs.deferredCount} waiting, ${fs.failedCount} failed",
                    modifier = Modifier.padding(10.dp),
                    style = MaterialTheme.typography.labelMedium,
                )
            }
        }

        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(uiState.outboxJobs, key = { it.jobId }) { job ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(job.deterministicFilename, fontWeight = FontWeight.SemiBold)
                        Text(
                            text = job.state.name.lowercase().replace('_', ' '),
                            style = MaterialTheme.typography.labelMedium,
                        )
                        job.lastError?.let { err ->
                            Text(
                                text = "Error: $err",
                                color = MaterialTheme.colorScheme.error,
                                style = MaterialTheme.typography.labelSmall,
                            )
                        }
                    }
                }
            }
        }

        Button(onClick = onBack) { Text("Back to Scanner") }
    }
}

@Composable
private fun SecurityShieldPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    onToggleStrictScreenShield: (Boolean) -> Unit,
    onUnlockVault: () -> Unit,
    onGenerateRecoveryKey: () -> Unit,
    onRestoreRecoveryKeyChange: (String) -> Unit,
    onRestoreRecoveryBackup: (String) -> Unit,
    onCopySensitiveValue: (String) -> Unit,
    onBack: () -> Unit,
) {
    Column(
        modifier = modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Security", style = MaterialTheme.typography.titleLarge)
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Block screenshots everywhere")
            Switch(
                checked = uiState.strictScreenShield,
                onCheckedChange = onToggleStrictScreenShield,
            )
        }
        Button(onClick = onUnlockVault) {
            Text(if (uiState.vaultUnlocked) "Import shared PDFs" else "Unlock vault")
        }
        Button(onClick = onGenerateRecoveryKey) {
            Text(
                if (uiState.recoveryKeyConfigured) {
                    "New recovery key and backup"
                } else {
                    "Create recovery key and backup"
                }
            )
        }
        OutlinedTextField(
            value = uiState.restoreRecoveryHex,
            onValueChange = onRestoreRecoveryKeyChange,
            label = { Text("Recovery key (64 characters)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
        )
        OutlinedButton(
            onClick = { onRestoreRecoveryBackup(uiState.restoreRecoveryHex) },
            enabled = uiState.restoreRecoveryHex.trim().length == 64,
        ) {
            Text("Restore from backup")
        }
        uiState.recoveryKeyHex?.let { hex ->
            Text(
                "Recovery key (shown once, needed to restore): $hex",
                style = MaterialTheme.typography.labelMedium,
            )
            OutlinedButton(onClick = { onCopySensitiveValue(hex) }) {
                Text("Copy recovery key (cleared after 60 s)")
            }
        }
        OutlinedButton(
            onClick = {
                val fp = uiState.ingressFingerprint ?: "StrongBox-Ingress-Unprovisioned"
                onCopySensitiveValue(fp)
            }
        ) {
            Text("Copy Ingress PK Fingerprint (60s Wipe)")
        }
        uiState.ingressFingerprint?.let { fp ->
            Text("PK_ingress SHA-256: $fp", style = MaterialTheme.typography.labelMedium)
        }
        uiState.diagnostics?.let { diag ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text =
                            "StrongBox=${diag.hasStrongBox} · Biometric=${diag.biometricReady} · AAPM=${diag.advancedProtectionEnabled}",
                        style = MaterialTheme.typography.labelMedium,
                    )
                    Text(diag.diagnosticMessage, style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        Button(onClick = onBack) {
            Text("Done")
        }
    }
}
