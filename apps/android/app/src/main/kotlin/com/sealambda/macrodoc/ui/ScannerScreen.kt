// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import androidx.activity.compose.LocalActivity
import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.AssistChip
import androidx.compose.material3.AssistChipDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.unit.dp
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import kotlinx.coroutines.CancellationException
import uniffi.macrodoc_ffi.FfiCaptureProfile

@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun ScannerScreen(
    uiState: ScannerUiState,
    captureActions: ScannerCaptureActions,
    vaultActions: VaultSyncActions,
    curationActions: VaultCurationActions,
    packActions: ModelPackActions,
    onConsumeRouteRequest: () -> Unit,
    onDismissStatus: () -> Unit,
    onCredentialScreenActive: (Boolean) -> Unit,
) {
    val isDualPaneFoldable = rememberIsDualPaneFoldable()
    var activeRoute by remember { mutableStateOf(ScannerRoute.SCANNER) }
    var backProgress by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(uiState.navigateToRouteRequest) {
        val target = uiState.navigateToRouteRequest
        if (target != null) {
            activeRoute = target
            onConsumeRouteRequest()
        }
    }

    LaunchedEffect(activeRoute, uiState.vaultUnlocked) {
        onCredentialScreenActive(activeRoute == ScannerRoute.SECURITY_SETTINGS)
        when (activeRoute) {
            ScannerRoute.VAULT_GALLERY ->
                if (
                    uiState.vaultUnlocked && uiState.galleryItems.isEmpty() && !uiState.galleryBusy
                ) {
                    curationActions.onRefreshGallery()
                }
            ScannerRoute.OUTBOX_JOBS -> vaultActions.onRefreshOutbox()
            ScannerRoute.MODEL_PACKS -> packActions.onRefreshPacks()
            else -> Unit
        }
    }

    val backEnabled = activeRoute != ScannerRoute.SCANNER || uiState.selectedDocId != null
    PredictiveBackHandler(enabled = backEnabled) { progress ->
        try {
            progress.collect { event -> backProgress = event.progress }
            backProgress = 0f
            if (activeRoute == ScannerRoute.VAULT_GALLERY && uiState.selectedDocId != null) {
                curationActions.onCloseDocument()
            } else {
                activeRoute = ScannerRoute.SCANNER
            }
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
            Column(modifier = Modifier.fillMaxSize()) {
                TopTelemetryBar(
                    uiState = uiState,
                    activeRoute = activeRoute,
                    onSelectRoute = { route ->
                        if (route != ScannerRoute.VAULT_GALLERY && uiState.selectedDocId != null) {
                            curationActions.onCloseDocument()
                        }
                        activeRoute = route
                    },
                )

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
                    curationActions = curationActions,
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
private fun ScannerRouteContent(
    modifier: Modifier,
    activeRoute: ScannerRoute,
    isDualPaneFoldable: Boolean,
    uiState: ScannerUiState,
    captureActions: ScannerCaptureActions,
    vaultActions: VaultSyncActions,
    curationActions: VaultCurationActions,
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
                captureActions = captureActions,
                vaultActions = vaultActions,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
            )
        ScannerRoute.VAULT_GALLERY ->
            VaultGalleryPane(
                modifier = modifier,
                uiState = uiState,
                vaultActions = vaultActions,
                curationActions = curationActions,
                onOpenSecuritySettings = { onNavigate(ScannerRoute.SECURITY_SETTINGS) },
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
                vaultActions = vaultActions,
                onBack = { onNavigate(ScannerRoute.SCANNER) },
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
            selected = activeRoute == ScannerRoute.VAULT_GALLERY,
            onClick = { onSelectRoute(ScannerRoute.VAULT_GALLERY) },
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
