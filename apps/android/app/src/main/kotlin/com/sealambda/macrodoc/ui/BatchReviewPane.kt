// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.graphics.Bitmap
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import com.sealambda.macrodoc.resolveConfiguredSyncTarget
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiDocumentOrigin
import uniffi.macrodoc_ffi.FfiSyncTargetKind

@Composable
fun ReviewBatchPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    captureActions: ScannerCaptureActions,
    vaultActions: VaultSyncActions,
    onBack: () -> Unit,
) {
    var selectedPageIndex by remember(uiState.activeBatchPages.size) { mutableIntStateOf(0) }
    val safeIndex =
        selectedPageIndex.coerceIn(0, (uiState.activeBatchPages.size - 1).coerceAtLeast(0))
    val selectedPage = uiState.activeBatchPages.getOrNull(safeIndex)
    val configuredSync = resolveConfiguredSyncTarget(uiState.targetDraft)

    Column(
        modifier = modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        BatchReviewHeader(uiState = uiState, onBack = onBack)

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(
                selected = uiState.profile == FfiCaptureProfile.PROFILE_A_MRC,
                onClick = { captureActions.onToggleProfile(FfiCaptureProfile.PROFILE_A_MRC) },
                label = { Text("Profile A (MRC)") },
            )
            FilterChip(
                selected = uiState.profile == FfiCaptureProfile.PROFILE_B_FORENSIC,
                onClick = { captureActions.onToggleProfile(FfiCaptureProfile.PROFILE_B_FORENSIC) },
                label = { Text("Profile B (Forensic)") },
            )
        }

        if (selectedPage != null) {
            HoldToCompareCard(
                page = selectedPage,
                pageIndex = safeIndex,
                previewVersion = uiState.batchPreviewVersion,
                onLoadPageCompare = captureActions.onLoadPageCompare,
            )
        }

        if (uiState.activeBatchPages.isNotEmpty()) {
            BatchThumbnailStrip(
                pages = uiState.activeBatchPages,
                selectedIndex = safeIndex,
                previewVersion = uiState.batchPreviewVersion,
                onSelectPage = { selectedPageIndex = it },
                onMovePage = { from, to ->
                    captureActions.onMoveBatchPage(from, to)
                    selectedPageIndex = to
                },
                onLoadPageThumbnail = captureActions.onLoadPageThumbnail,
            )
        }

        OutlinedTextField(
            value = uiState.batchTitle,
            onValueChange = { vaultActions.onUpdateBatchMeta(it, uiState.batchDateIso) },
            label = { Text("Document Title (optional)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        OutlinedTextField(
            value = uiState.batchDateIso,
            onValueChange = { vaultActions.onUpdateBatchMeta(uiState.batchTitle, it) },
            label = { Text("Date Override (YYYY-MM-DD, blank = auto)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )

        Button(
            onClick = captureActions.onSaveBatch,
            enabled = uiState.batchPageCount > 0,
            modifier = Modifier.fillMaxWidth(),
        ) {
            Text(
                if (configuredSync != null) {
                    "Save to Vault & Queue Sync (${configuredSync.targetId})"
                } else {
                    "Save to Encrypted Vault (Local-First)"
                }
            )
        }

        HorizontalDivider()
        SyncTargetConfigSection(uiState = uiState, vaultActions = vaultActions)
    }
}

@Composable
private fun BatchReviewHeader(
    uiState: ScannerUiState,
    onBack: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text("Batch Review & Compare", style = MaterialTheme.typography.titleLarge)
            val originLabel =
                if (uiState.activeBatchOrigin == FfiDocumentOrigin.IMPORT_IMAGE) {
                    "Imported Image"
                } else {
                    "Camera Scan"
                }
            Text(
                text =
                    "$originLabel · ${uiState.batchPageCount} page(s) · NEEDS_REVIEW=${uiState.needsReviewCount}",
                style = MaterialTheme.typography.bodySmall,
            )
        }
        OutlinedButton(onClick = onBack) { Text("Back") }
    }
}

@Composable
private fun HoldToCompareCard(
    page: BatchPageItem,
    pageIndex: Int,
    previewVersion: Int,
    onLoadPageCompare: suspend (pageHandle: Long, showOriginal: Boolean) -> Bitmap?,
) {
    var processedBitmap by
        remember(page.pageHandle, previewVersion) { mutableStateOf<Bitmap?>(null) }
    var originalBitmap by
        remember(page.pageHandle, previewVersion) { mutableStateOf<Bitmap?>(null) }
    var holdingOriginal by remember(page.pageHandle, previewVersion) { mutableStateOf(false) }

    LaunchedEffect(page.pageHandle, previewVersion) {
        processedBitmap = onLoadPageCompare(page.pageHandle, false)
        originalBitmap = onLoadPageCompare(page.pageHandle, true)
    }

    val activeBitmap = if (holdingOriginal) originalBitmap ?: processedBitmap else processedBitmap
    val modeLabel = if (holdingOriginal) "Original" else "Processed"
    val badgeBg = if (holdingOriginal) Color(0xFFE65100) else MaterialTheme.colorScheme.primary

    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier =
                    Modifier.fillMaxWidth()
                        .height(300.dp)
                        .clip(RoundedCornerShape(12.dp))
                        .background(Color(0xFF14181F))
                        .pointerInput(page.pageHandle, previewVersion) {
                            detectTapGestures(
                                onPress = {
                                    holdingOriginal = true
                                    try {
                                        tryAwaitRelease()
                                    } finally {
                                        holdingOriginal = false
                                    }
                                }
                            )
                        },
                contentAlignment = Alignment.Center,
            ) {
                if (activeBitmap != null) {
                    Image(
                        bitmap = activeBitmap.asImageBitmap(),
                        contentDescription = "Page ${pageIndex + 1} $modeLabel preview",
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Fit,
                    )
                } else {
                    Text(
                        text = "Rendering compare preview...",
                        color = Color.White,
                        style = MaterialTheme.typography.bodySmall,
                    )
                }

                Box(
                    modifier =
                        Modifier.align(Alignment.TopStart)
                            .padding(10.dp)
                            .clip(RoundedCornerShape(8.dp))
                            .background(badgeBg)
                            .padding(horizontal = 10.dp, vertical = 4.dp)
                ) {
                    Text(
                        text = modeLabel,
                        color = Color.White,
                        style = MaterialTheme.typography.labelMedium,
                        fontWeight = FontWeight.Bold,
                    )
                }
            }

            Text(
                text =
                    "Page ${pageIndex + 1} · Press and hold preview to toggle Original vs Processed.",
                style = MaterialTheme.typography.labelMedium,
            )
            if (page.glareOccluded || page.marginThumbWarning) {
                val flagsText =
                    buildList {
                            if (page.glareOccluded) add("Glare occluded (NEEDS_REVIEW)")
                            if (page.marginThumbWarning) add("Margin thumb detected")
                        }
                        .joinToString(" · ")
                Text(
                    text = flagsText,
                    color = Color(0xFFE65100),
                    style = MaterialTheme.typography.labelSmall,
                    fontWeight = FontWeight.SemiBold,
                )
            }
        }
    }
}

@Composable
private fun BatchThumbnailStrip(
    pages: List<BatchPageItem>,
    selectedIndex: Int,
    previewVersion: Int,
    onSelectPage: (Int) -> Unit,
    onMovePage: (fromIndex: Int, toIndex: Int) -> Unit,
    onLoadPageThumbnail: suspend (pageHandle: Long) -> Bitmap?,
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            "Pages (Tap to Compare · Arrows to Reorder)",
            style = MaterialTheme.typography.labelLarge,
        )
        LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            itemsIndexed(pages, key = { _, page -> page.pageHandle }) { index, page ->
                BatchThumbnailCard(
                    page = page,
                    index = index,
                    totalCount = pages.size,
                    selected = index == selectedIndex,
                    previewVersion = previewVersion,
                    onSelect = { onSelectPage(index) },
                    onMoveLeft = { onMovePage(index, index - 1) },
                    onMoveRight = { onMovePage(index, index + 1) },
                    onLoadPageThumbnail = onLoadPageThumbnail,
                )
            }
        }
    }
}

@Composable
private fun BatchThumbnailCard(
    page: BatchPageItem,
    index: Int,
    totalCount: Int,
    selected: Boolean,
    previewVersion: Int,
    onSelect: () -> Unit,
    onMoveLeft: () -> Unit,
    onMoveRight: () -> Unit,
    onLoadPageThumbnail: suspend (pageHandle: Long) -> Bitmap?,
) {
    var thumb by remember(page.pageHandle, previewVersion) { mutableStateOf<Bitmap?>(null) }
    LaunchedEffect(page.pageHandle, previewVersion) { thumb = onLoadPageThumbnail(page.pageHandle) }

    val borderColor =
        if (selected) MaterialTheme.colorScheme.primary
        else MaterialTheme.colorScheme.outlineVariant

    Card(
        modifier =
            Modifier.width(126.dp)
                .border(2.dp, borderColor, RoundedCornerShape(12.dp))
                .clickable(onClick = onSelect),
        shape = RoundedCornerShape(12.dp),
    ) {
        Column(
            modifier = Modifier.padding(6.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Box(
                modifier =
                    Modifier.size(width = 112.dp, height = 132.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(Color(0xFF1A1E26)),
                contentAlignment = Alignment.Center,
            ) {
                val bmp = thumb
                if (bmp != null) {
                    Image(
                        bitmap = bmp.asImageBitmap(),
                        contentDescription = "Batch page ${index + 1} thumbnail",
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Crop,
                    )
                } else {
                    Text(
                        "Pg ${index + 1}",
                        color = Color.White,
                        style = MaterialTheme.typography.labelSmall,
                    )
                }
            }
            Text(
                text = if (page.glareOccluded) "Pg ${index + 1} !" else "Page ${index + 1}",
                style = MaterialTheme.typography.labelSmall,
                fontWeight = if (selected) FontWeight.Bold else FontWeight.Normal,
            )
            if (totalCount > 1) {
                Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                    OutlinedButton(onClick = onMoveLeft, enabled = index > 0) { Text("<") }
                    OutlinedButton(onClick = onMoveRight, enabled = index + 1 < totalCount) {
                        Text(">")
                    }
                }
            }
        }
    }
}

@Composable
private fun SyncTargetConfigSection(
    uiState: ScannerUiState,
    vaultActions: VaultSyncActions,
) {
    val draft = uiState.targetDraft
    Text(
        "Optional Sync Target (StrongBox AFU Sealed)",
        style = MaterialTheme.typography.titleMedium,
    )
    Text(
        text =
            "Leave URL blank for local-first vault storage only. Configure Paperless-ngx or Git Inbox to sync.",
        style = MaterialTheme.typography.bodySmall,
    )
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        FilterChip(
            selected = draft.kind == FfiSyncTargetKind.PAPERLESS_NGX,
            onClick = {
                vaultActions.onUpdateTargetDraft(draft.copy(kind = FfiSyncTargetKind.PAPERLESS_NGX))
            },
            label = { Text("Paperless-ngx") },
        )
        FilterChip(
            selected = draft.kind == FfiSyncTargetKind.GIT_INBOX,
            onClick = {
                vaultActions.onUpdateTargetDraft(draft.copy(kind = FfiSyncTargetKind.GIT_INBOX))
            },
            label = { Text("Git Inbox") },
        )
    }
    OutlinedTextField(
        value = draft.targetId,
        onValueChange = { vaultActions.onUpdateTargetDraft(draft.copy(targetId = it)) },
        label = { Text("Target ID") },
        modifier = Modifier.fillMaxWidth(),
        singleLine = true,
    )
    if (draft.kind == FfiSyncTargetKind.PAPERLESS_NGX) {
        PaperlessTargetFields(uiState = uiState, draft = draft, vaultActions = vaultActions)
    } else {
        GitInboxTargetFields(draft = draft, vaultActions = vaultActions)
    }
    OutlinedButton(
        onClick = { vaultActions.onSaveTargetConfig(draft) },
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text("Save Sealed Target Config")
    }
}

@Composable
private fun PaperlessTargetFields(
    uiState: ScannerUiState,
    draft: SyncTargetDraft,
    vaultActions: VaultSyncActions,
) {
    OutlinedTextField(
        value = draft.baseUrl,
        onValueChange = { vaultActions.onUpdateTargetDraft(draft.copy(baseUrl = it)) },
        label = { Text("Paperless Base URL (https://...)") },
        modifier = Modifier.fillMaxWidth(),
        singleLine = true,
    )
    OutlinedTextField(
        value = draft.authToken,
        onValueChange = { vaultActions.onUpdateTargetDraft(draft.copy(authToken = it)) },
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
            onValueChange = vaultActions.onNewTagNameChange,
            label = { Text("Approved Tag Name") },
            modifier = Modifier.weight(1f),
            singleLine = true,
        )
        OutlinedButton(
            onClick = { vaultActions.onConfirmCreateServerTag(uiState.newTagName) },
            enabled = uiState.newTagName.isNotBlank() && draft.baseUrl.isNotBlank(),
        ) {
            Text("+ Tag")
        }
    }
}

@Composable
private fun GitInboxTargetFields(
    draft: SyncTargetDraft,
    vaultActions: VaultSyncActions,
) {
    OutlinedTextField(
        value = draft.repoUrl,
        onValueChange = { vaultActions.onUpdateTargetDraft(draft.copy(repoUrl = it)) },
        label = { Text("Git Smart-HTTP Repo URL (https://...)") },
        modifier = Modifier.fillMaxWidth(),
        singleLine = true,
    )
    OutlinedTextField(
        value = draft.gitBranchRef,
        onValueChange = { vaultActions.onUpdateTargetDraft(draft.copy(gitBranchRef = it)) },
        label = { Text("Branch Ref (refs/heads/main)") },
        modifier = Modifier.fillMaxWidth(),
        singleLine = true,
    )
    OutlinedTextField(
        value = draft.gitAuthHeader,
        onValueChange = { vaultActions.onUpdateTargetDraft(draft.copy(gitAuthHeader = it)) },
        label = { Text("Authorization Header (optional)") },
        modifier = Modifier.fillMaxWidth(),
        singleLine = true,
        visualTransformation = PasswordVisualTransformation(),
    )
}
