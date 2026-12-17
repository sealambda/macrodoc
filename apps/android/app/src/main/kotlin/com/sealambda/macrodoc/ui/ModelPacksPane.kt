// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AssistChip
import androidx.compose.material3.AssistChipDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import uniffi.macrodoc_ffi.FfiLanPackCatalogEntry
import uniffi.macrodoc_ffi.FfiModelPackStatus

private data class KnownPackSpec(
    val packId: String,
    val title: String,
)

private val KNOWN_PACK_SPECS =
    listOf(
        KnownPackSpec("core-cv", "Core CV (DocSeg-320 + UVDoc-65x45)"),
        KnownPackSpec("ppocrv5-base", "PP-OCRv5 Base + DocLayout"),
    )

@Composable
fun ModelPacksPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    actions: ModelPackActions,
    onBack: () -> Unit,
) {
    val safPickerLauncher =
        rememberLauncherForActivityResult(
            contract = ActivityResultContracts.OpenMultipleDocuments()
        ) { uris ->
            if (uris.isNotEmpty()) {
                actions.onImportPackSafUris(uris)
            }
        }

    Column(
        modifier = modifier.fillMaxWidth().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        ModelPacksHeader(
            isUnmeteredWifi = uiState.isUnmeteredWifi,
            onRefreshPacks = actions.onRefreshPacks,
        )

        if (uiState.packBusy) {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
        }

        PackPairingCard(
            uiState = uiState,
            actions = actions,
            onLaunchSafPicker = { safPickerLauncher.launch(arrayOf("*/*")) },
        )

        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(KNOWN_PACK_SPECS, key = { it.packId }) { spec ->
                ModelPackCard(
                    spec = spec,
                    status = uiState.modelPacks.firstOrNull { it.packId == spec.packId },
                    catalogEntry = uiState.lanPackCatalog.firstOrNull { it.packId == spec.packId },
                    packBusy = uiState.packBusy,
                    isUnmeteredWifi = uiState.isUnmeteredWifi,
                    actions = actions,
                )
            }
        }

        Button(onClick = onBack) { Text("Back to Scanner") }
    }
}

@Composable
private fun ModelPacksHeader(
    isUnmeteredWifi: Boolean,
    onRefreshPacks: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text("Signed Model Packs", style = MaterialTheme.typography.titleLarge)
        AssistChip(
            onClick = onRefreshPacks,
            label = {
                Text(if (isUnmeteredWifi) "Wi-Fi Unmetered" else "Metered (Wi-Fi required)")
            },
            colors =
                AssistChipDefaults.assistChipColors(
                    containerColor =
                        if (isUnmeteredWifi) {
                            Color(0xFF1B5E20).copy(alpha = 0.20f)
                        } else {
                            MaterialTheme.colorScheme.errorContainer
                        }
                ),
        )
    }
}

@Composable
private fun PackPairingCard(
    uiState: ScannerUiState,
    actions: ModelPackActions,
    onLaunchSafPicker: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
    ) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text("LAN Pairing & Offline SAF Import", style = MaterialTheme.typography.titleSmall)
            OutlinedTextField(
                value = uiState.packPairingUriInput,
                onValueChange = actions.onPairingUriChange,
                label = { Text("macrodoc-packs://http://...") },
                modifier = Modifier.fillMaxWidth(),
                singleLine = true,
            )
            if (uiState.packCatalogUrl.isNotBlank()) {
                Text(
                    text = "Catalog: ${uiState.packCatalogUrl}",
                    style = MaterialTheme.typography.labelSmall,
                )
                Text(
                    text = "Pubkey: ${uiState.packPubkeyMinisign.take(28)}...",
                    style = MaterialTheme.typography.labelSmall,
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Button(
                    onClick = { actions.onParsePackPairingUri(uiState.packPairingUriInput) },
                    enabled = !uiState.packBusy && uiState.packPairingUriInput.isNotBlank(),
                ) {
                    Text("Pair URI")
                }
                OutlinedButton(
                    onClick = actions.onFetchLanPackCatalog,
                    enabled =
                        !uiState.packBusy &&
                            uiState.packCatalogUrl.isNotBlank() &&
                            uiState.isUnmeteredWifi,
                ) {
                    Text("Fetch LAN")
                }
                OutlinedButton(
                    onClick = onLaunchSafPicker,
                    enabled = !uiState.packBusy,
                ) {
                    Text("SAF Import")
                }
            }
        }
    }
}

@Composable
private fun ModelPackCard(
    spec: KnownPackSpec,
    status: FfiModelPackStatus?,
    catalogEntry: FfiLanPackCatalogEntry?,
    packBusy: Boolean,
    isUnmeteredWifi: Boolean,
    actions: ModelPackActions,
) {
    val installed = (status?.installed == true) || (catalogEntry?.installed == true)
    val displayBytes = status?.totalBytes?.takeIf { it > 0uL } ?: catalogEntry?.archiveBytes ?: 0uL

    Card(modifier = Modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(spec.title, fontWeight = FontWeight.SemiBold)
                    Text(spec.packId, style = MaterialTheme.typography.labelSmall)
                }
                Text(
                    text =
                        when {
                            installed -> "Installed (${formatPackBytes(displayBytes)})"
                            catalogEntry != null ->
                                "LAN (${formatPackBytes(catalogEntry.archiveBytes)})"
                            else -> "Air-Gapped"
                        },
                    style = MaterialTheme.typography.labelMedium,
                    color =
                        if (installed) {
                            Color(0xFF2E7D32)
                        } else {
                            MaterialTheme.colorScheme.onSurfaceVariant
                        },
                )
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (installed) {
                    OutlinedButton(
                        onClick = { actions.onReverifyPack(spec.packId) },
                        enabled = !packBusy,
                    ) {
                        Text("Re-verify")
                    }
                    OutlinedButton(
                        onClick = { actions.onRemoveModelPack(spec.packId) },
                        enabled = !packBusy,
                    ) {
                        Text("Remove")
                    }
                } else {
                    Button(
                        onClick = { actions.onInstallPackFromLan(spec.packId) },
                        enabled = !packBusy && catalogEntry != null && isUnmeteredWifi,
                    ) {
                        Text("Install LAN")
                    }
                }
                Spacer(modifier = Modifier.weight(1f))
                catalogEntry?.let { entry ->
                    Text(entry.spdxLicense, style = MaterialTheme.typography.labelSmall)
                }
            }
        }
    }
}

private fun formatPackBytes(bytes: ULong): String {
    val b = bytes.toDouble()
    return when {
        b >= 1024.0 * 1024.0 -> "%.1f MB".format(b / (1024.0 * 1024.0))
        b >= 1024.0 -> "%.1f KB".format(b / 1024.0)
        else -> "$bytes B"
    }
}
