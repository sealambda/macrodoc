// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.sealambda.macrodoc.suggestSafeShareFilename
import uniffi.macrodoc_ffi.FfiDocumentDetail
import uniffi.macrodoc_ffi.FfiDocumentOrigin

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun VaultPreShareSheet(
    detail: FfiDocumentDetail,
    onShareCleanPdf: (stripMetadata: Boolean) -> Unit,
    onSaveCopySaf: (stripMetadata: Boolean) -> Unit,
    onDismiss: () -> Unit,
) {
    val isImportedPdf = detail.origin == FfiDocumentOrigin.IMPORT_PDF
    var stripMetadata by remember(detail.docId) { mutableStateOf(!isImportedPdf) }
    val suggestedName =
        remember(detail.docId, detail.title, detail.docDate) {
            suggestSafeShareFilename(detail.title, detail.docDate)
        }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text("Share & Export Privacy", style = MaterialTheme.typography.titleLarge)
            Text(
                text = "Filename: $suggestedName",
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Medium,
            )

            if (isImportedPdf) {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    colors =
                        CardDefaults.cardColors(
                            containerColor = MaterialTheme.colorScheme.secondaryContainer
                        ),
                ) {
                    Text(
                        text =
                            "Imported PDF — shared unmodified (preserves original bytes and any signatures).",
                        modifier = Modifier.padding(12.dp),
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            } else {
                Card(
                    modifier = Modifier.fillMaxWidth(),
                    colors =
                        CardDefaults.cardColors(
                            containerColor = MaterialTheme.colorScheme.surfaceVariant
                        ),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth().padding(12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(
                            modifier = Modifier.weight(1f).padding(end = 12.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            Text(
                                text = "Strip Metadata & JSON (PDF/A-2u)",
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text =
                                    if (stripMetadata) {
                                        "Removes embedded macrodoc.json before sharing."
                                    } else {
                                        "Includes full archival PDF/A-3u with embedded metadata."
                                    },
                                style = MaterialTheme.typography.bodySmall,
                            )
                        }
                        Switch(
                            checked = stripMetadata,
                            onCheckedChange = { stripMetadata = it },
                        )
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth().padding(bottom = 16.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Button(
                    onClick = {
                        onDismiss()
                        onShareCleanPdf(if (isImportedPdf) false else stripMetadata)
                    },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("Share")
                }
                OutlinedButton(
                    onClick = {
                        onDismiss()
                        onSaveCopySaf(if (isImportedPdf) false else stripMetadata)
                    },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("Save Copy (SAF)")
                }
            }
        }
    }
}
