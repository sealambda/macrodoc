// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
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
