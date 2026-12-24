// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.sealambda.macrodoc.resolveConfiguredSyncTarget
import uniffi.macrodoc_ffi.FfiBarcodeView
import uniffi.macrodoc_ffi.FfiDocumentDetail
import uniffi.macrodoc_ffi.FfiExtractedFieldView
import uniffi.macrodoc_ffi.FfiExtractionStatus
import uniffi.macrodoc_ffi.FfiFieldReviewAction
import uniffi.macrodoc_ffi.FfiMetadataUpdateRequest

@Composable
fun VaultInspectorTab(
    modifier: Modifier,
    detail: FfiDocumentDetail,
    targetDraft: SyncTargetDraft,
    busy: Boolean,
    onUpdateMetadata: (FfiMetadataUpdateRequest) -> Unit,
    onReviewField: (fieldId: Long, action: FfiFieldReviewAction) -> Unit,
    onCopySensitiveValue: (String) -> Unit,
    onEnqueueSync: () -> Unit,
    onDeleteDocument: () -> Unit,
) {
    // Each input resets only when its own saved value changes, so a field review keeps other edits.
    val savedCorrespondent = detail.correspondentName.orEmpty()
    val savedDocType = detail.docTypeName.orEmpty()
    val savedTags = detail.tags.joinToString(", ")
    var titleInput by remember(detail.docId, detail.title) { mutableStateOf(detail.title) }
    var dateInput by remember(detail.docId, detail.docDate) { mutableStateOf(detail.docDate) }
    var correspondentInput by
        remember(detail.docId, savedCorrespondent) { mutableStateOf(savedCorrespondent) }
    var docTypeInput by remember(detail.docId, savedDocType) { mutableStateOf(savedDocType) }
    var tagsInput by remember(detail.docId, savedTags) { mutableStateOf(savedTags) }
    var confirmDeleteVisible by remember(detail.docId) { mutableStateOf(false) }

    val configuredSync = resolveConfiguredSyncTarget(targetDraft)

    Column(
        modifier = modifier.verticalScroll(rememberScrollState()),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Metadata", style = MaterialTheme.typography.titleMedium)
        Text(
            text =
                "Origin=${detail.origin.name} · Pages=${detail.pageCount} · Size=${detail.pdfBytesLen} B · AF=${detail.hasEmbeddedAf}",
            style = MaterialTheme.typography.labelSmall,
        )
        OutlinedTextField(
            value = titleInput,
            onValueChange = { titleInput = it },
            label = { Text("Title") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        OutlinedTextField(
            value = dateInput,
            onValueChange = { dateInput = it },
            label = { Text("Document Date (YYYY-MM-DD)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        OutlinedTextField(
            value = correspondentInput,
            onValueChange = { correspondentInput = it },
            label = { Text("Correspondent") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        OutlinedTextField(
            value = docTypeInput,
            onValueChange = { docTypeInput = it },
            label = { Text("Document Type") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        OutlinedTextField(
            value = tagsInput,
            onValueChange = { tagsInput = it },
            label = { Text("Tags (comma-separated)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
        )
        Button(
            onClick = {
                val parsedTags =
                    tagsInput.split(',').map { it.trim() }.filter { it.isNotEmpty() }.distinct()
                onUpdateMetadata(
                    FfiMetadataUpdateRequest(
                        title = titleInput.trim(),
                        docDate = dateInput.trim(),
                        correspondentName = correspondentInput.trim(),
                        docTypeName = docTypeInput.trim(),
                        tags = parsedTags,
                    )
                )
            },
            enabled = !busy && titleInput.isNotBlank() && dateInput.isNotBlank(),
            modifier = Modifier.fillMaxWidth(),
        ) {
            Text("Save Metadata")
        }

        HorizontalDivider()
        ExtractedFieldsSection(
            fields = detail.fields,
            busy = busy,
            onReviewField = onReviewField,
        )

        HorizontalDivider()
        InertBarcodesSection(
            barcodes = detail.barcodes,
            onCopySensitiveValue = onCopySensitiveValue,
        )

        HorizontalDivider()
        if (configuredSync != null) {
            OutlinedButton(
                onClick = onEnqueueSync,
                enabled = !busy && detail.localPdfResident,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text("Send to Sync Target (${configuredSync.targetId})")
            }
        }

        Button(
            onClick = { confirmDeleteVisible = true },
            enabled = !busy,
            modifier = Modifier.fillMaxWidth(),
            colors =
                ButtonDefaults.buttonColors(
                    containerColor = MaterialTheme.colorScheme.error,
                    contentColor = MaterialTheme.colorScheme.onError,
                ),
        ) {
            Text("Delete Document")
        }
    }

    if (confirmDeleteVisible) {
        AlertDialog(
            onDismissRequest = { confirmDeleteVisible = false },
            title = { Text("Delete Document Permanently?") },
            text = {
                Text(
                    "Erases '${detail.title}', removes its FTS5 search entries, and tombstones its encrypted CAS blobs."
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmDeleteVisible = false
                        onDeleteDocument()
                    }
                ) {
                    Text("Delete", color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmDeleteVisible = false }) { Text("Cancel") }
            },
        )
    }
}

@Composable
private fun ExtractedFieldsSection(
    fields: List<FfiExtractedFieldView>,
    busy: Boolean,
    onReviewField: (fieldId: Long, action: FfiFieldReviewAction) -> Unit,
) {
    Text("Extracted Fields (${fields.size})", style = MaterialTheme.typography.titleMedium)
    if (fields.isEmpty()) {
        Text("No grounded extracted fields recorded.", style = MaterialTheme.typography.bodySmall)
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (field in fields) {
            ExtractedFieldCard(field = field, busy = busy, onReviewField = onReviewField)
        }
    }
}

@Composable
private fun ExtractedFieldCard(
    field: FfiExtractedFieldView,
    busy: Boolean,
    onReviewField: (fieldId: Long, action: FfiFieldReviewAction) -> Unit,
) {
    var editing by remember(field.fieldId) { mutableStateOf(false) }
    var editDraft by
        remember(field.fieldId, field.userOverrideValue, field.verbatimOcrSpan) {
            mutableStateOf(field.userOverrideValue ?: field.verbatimOcrSpan)
        }
    val statusColor =
        when (field.status) {
            FfiExtractionStatus.VERIFIED -> Color(0xFF2E7D32)
            FfiExtractionStatus.CANDIDATE_PREFILL -> MaterialTheme.colorScheme.primary
            FfiExtractionStatus.NEEDS_REVIEW -> Color(0xFFE65100)
        }

    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = "${field.fieldKind} (p.${field.pageNum})",
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                )
                Text(
                    text = "${field.status.name} · ${field.reviewState.name}",
                    color = statusColor,
                    style = MaterialTheme.typography.labelSmall,
                    fontWeight = FontWeight.Bold,
                )
            }
            Text(
                text = field.userOverrideValue ?: field.verbatimOcrSpan,
                style = MaterialTheme.typography.bodyMedium,
            )
            if (field.validatorPassed.isNotBlank()) {
                Text(
                    text = "Witness: ${field.validatorPassed}",
                    style = MaterialTheme.typography.labelSmall,
                )
            }
            if (editing) {
                OutlinedTextField(
                    value = editDraft,
                    onValueChange = { editDraft = it },
                    label = { Text("Override Value") },
                    modifier = Modifier.fillMaxWidth(),
                    singleLine = true,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(
                        onClick = {
                            editing = false
                            onReviewField(
                                field.fieldId,
                                FfiFieldReviewAction.Edit(editDraft.trim()),
                            )
                        },
                        enabled = !busy && editDraft.isNotBlank(),
                    ) {
                        Text("Apply")
                    }
                    OutlinedButton(onClick = { editing = false }) { Text("Cancel") }
                }
            } else {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(
                        onClick = { onReviewField(field.fieldId, FfiFieldReviewAction.Confirm) },
                        enabled = !busy,
                    ) {
                        Text("Confirm")
                    }
                    OutlinedButton(onClick = { editing = true }, enabled = !busy) { Text("Edit") }
                    OutlinedButton(
                        onClick = { onReviewField(field.fieldId, FfiFieldReviewAction.Dismiss) },
                        enabled = !busy,
                    ) {
                        Text("Dismiss")
                    }
                }
            }
        }
    }
}

@Composable
private fun InertBarcodesSection(
    barcodes: List<FfiBarcodeView>,
    onCopySensitiveValue: (String) -> Unit,
) {
    Text("Barcodes (${barcodes.size})", style = MaterialTheme.typography.titleMedium)
    Text(
        text = "Payloads are kept strictly inert and are never auto-launched.",
        style = MaterialTheme.typography.labelSmall,
    )
    if (barcodes.isEmpty()) {
        Text("No barcodes detected on this document.", style = MaterialTheme.typography.bodySmall)
        return
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (barcode in barcodes) {
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(10.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "${barcode.symbology} (p.${barcode.pageNum})",
                            style = MaterialTheme.typography.labelLarge,
                            fontWeight = FontWeight.SemiBold,
                        )
                        val proof = if (barcode.parityVerified) "Verified" else "Unverified"
                        Text(proof, style = MaterialTheme.typography.labelSmall)
                    }
                    Text(barcode.rawPayload, style = MaterialTheme.typography.bodySmall)
                    OutlinedButton(onClick = { onCopySensitiveValue(barcode.rawPayload) }) {
                        Text("Copy Payload (Sensitive · 60s Wipe)")
                    }
                }
            }
        }
    }
}
