// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.view.Surface
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AssistChip
import androidx.compose.material3.AssistChipDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialExpressiveTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.window.layout.FoldingFeature
import androidx.window.layout.WindowInfoTracker
import kotlinx.coroutines.CancellationException
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiSearchHit
import uniffi.macrodoc_ffi.FfiSyncTargetKind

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
            Column(modifier = Modifier.fillMaxSize()) {
                TopTelemetryBar(
                    uiState = uiState,
                    activeRoute = activeRoute,
                    onSelectRoute = { activeRoute = it },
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
        Text("Batch Review, Re-Dewarp & Target", style = MaterialTheme.typography.titleLarge)
        Text(
            text =
                "Active K_spool pages: ${uiState.batchPageCount} · NEEDS_REVIEW=${uiState.needsReviewCount}. Switching profile runs non-destructive re-dewarp.",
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
            enabled = uiState.batchPageCount > 0,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Text("Stream PDF/A-3u & Commit to Vault + Outbox")
        }

        Text(
            "Sync Target Configuration (StrongBox AFU Sealed)",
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
            Text("Save Sealed Target Config")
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
    Column(
        modifier = modifier.fillMaxWidth().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Encrypted Vault FTS5 Search", style = MaterialTheme.typography.titleLarge)
            if (uiState.vaultUnlocked) {
                OutlinedButton(onClick = onLockVault) { Text("Lock") }
            } else {
                Button(onClick = onUnlockVault) { Text("Unlock Vault") }
            }
        }

        uiState.vaultStatus?.let { st ->
            Text(
                text =
                    "Unlocked=${st.unlocked} · Docs=${st.documentCount} · Evicted=${st.evictedCount} · CAS=${st.residentBlobBytes} B",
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
                label = { Text("FTS5 / Trigram Query") },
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
                    onSearchQueryChange("scan")
                    onExecuteVaultSearch("scan")
                },
                enabled = uiState.vaultUnlocked,
                label = { Text("Recent Scans") },
            )
            AssistChip(
                onClick = {
                    onSearchQueryChange("macrodoc:ocr-pending")
                    onExecuteVaultSearch("macrodoc:ocr-pending")
                },
                enabled = uiState.vaultUnlocked,
                label = { Text("OCR Pending") },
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
                            Text(hit.title, fontWeight = FontWeight.SemiBold)
                            Text(hit.docDate, style = MaterialTheme.typography.labelMedium)
                        }
                        Text(
                            text =
                                "ID=${hit.docId} · RRF=${"%.4f".format(hit.rrfScore)} · Resident=${hit.localPdfResident}",
                            style = MaterialTheme.typography.labelSmall,
                        )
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
                                    text = "NEEDS_REVIEW",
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
