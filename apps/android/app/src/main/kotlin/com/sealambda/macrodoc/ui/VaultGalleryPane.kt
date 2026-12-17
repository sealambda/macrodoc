// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiDocumentListItem
import uniffi.macrodoc_ffi.FfiDocumentOrigin

@Composable
fun VaultGalleryPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    vaultActions: VaultSyncActions,
    curationActions: VaultCurationActions,
    onOpenSecuritySettings: () -> Unit,
    onBack: () -> Unit,
) {
    if (uiState.selectedDocId != null && uiState.vaultUnlocked) {
        VaultDocumentDetailPane(
            modifier = modifier,
            uiState = uiState,
            vaultActions = vaultActions,
            curationActions = curationActions,
        )
        return
    }

    Column(
        modifier = modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        VaultGalleryHeader(
            uiState = uiState,
            vaultActions = vaultActions,
            onImportClick = curationActions.onImportDocumentOrImage,
            onOpenRestore = onOpenSecuritySettings,
        )

        if (!uiState.vaultUnlocked) {
            LockedVaultPlaceholder(
                onUnlockVault = vaultActions.onUnlockVault,
                onOpenRestore = onOpenSecuritySettings,
            )
            Spacer(modifier = Modifier.weight(1f))
            OutlinedButton(onClick = onBack) { Text("Back to Scanner") }
            return
        }

        GallerySearchBar(
            query = uiState.galleryFilter.query,
            busy = uiState.galleryBusy,
            onQueryChange = { q ->
                curationActions.onUpdateGalleryFilter(uiState.galleryFilter.copy(query = q))
            },
            onSubmit = curationActions.onRefreshGallery,
        )

        GalleryFilterChipRow(
            filter = uiState.galleryFilter,
            vaultTags = uiState.vaultTags,
            onSelectFilter = curationActions.onUpdateGalleryFilter,
        )

        if (uiState.galleryBusy) {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
        }

        if (uiState.galleryItems.isEmpty() && !uiState.galleryBusy) {
            EmptyGalleryCard(
                hasFilter =
                    !uiState.galleryFilter.isAllSelected ||
                        uiState.galleryFilter.query.isNotBlank(),
                onImportClick = curationActions.onImportDocumentOrImage,
                onClearFilters = { curationActions.onUpdateGalleryFilter(GalleryFilterState()) },
            )
            Spacer(modifier = Modifier.weight(1f))
        } else {
            LazyVerticalGrid(
                columns = GridCells.Adaptive(160.dp),
                modifier = Modifier.weight(1f),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                items(uiState.galleryItems, key = { it.docId }) { item ->
                    VaultDocumentCard(
                        item = item,
                        previewCacheEpoch = uiState.previewCacheEpoch,
                        onReadPreviewWebp = curationActions.onReadPagePreviewWebp,
                        onClick = { curationActions.onOpenDocument(item.docId) },
                    )
                }
                if (uiState.galleryHasMore) {
                    item(span = { GridItemSpan(maxLineSpan) }) {
                        OutlinedButton(
                            onClick = curationActions.onLoadMoreGallery,
                            enabled = !uiState.galleryBusy,
                            modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
                        ) {
                            Text(if (uiState.galleryBusy) "Loading..." else "Load More")
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun VaultGalleryHeader(
    uiState: ScannerUiState,
    vaultActions: VaultSyncActions,
    onImportClick: () -> Unit,
    onOpenRestore: () -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(modifier = Modifier.weight(1f)) {
                Text("Encrypted Vault", style = MaterialTheme.typography.titleLarge)
                val statusLine =
                    uiState.vaultStatus?.let { st ->
                        if (st.unlocked) {
                            "${st.documentCount} doc(s) · ${formatVaultBytes(st.residentBlobBytes)}"
                        } else {
                            "Locked · StrongBox protected"
                        }
                    } ?: "StrongBox vault"
                Text(statusLine, style = MaterialTheme.typography.labelMedium)
            }
            if (uiState.vaultUnlocked) {
                OutlinedButton(onClick = vaultActions.onLockVault) { Text("Lock") }
            } else {
                Button(onClick = vaultActions.onUnlockVault) { Text("Unlock") }
            }
        }
        Row(
            modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Button(onClick = onImportClick) { Text("+ Import") }
            OutlinedButton(onClick = vaultActions.onGenerateRecoveryKey) { Text("Backup") }
            OutlinedButton(onClick = onOpenRestore) { Text("Restore") }
        }
    }
}

@Composable
private fun LockedVaultPlaceholder(
    onUnlockVault: () -> Unit,
    onOpenRestore: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text("Vault Locked", style = MaterialTheme.typography.titleMedium)
            Text(
                text =
                    "Authenticate with StrongBox biometrics or device credential to browse encrypted documents, view PDFs in RAM, or search locally.",
                style = MaterialTheme.typography.bodySmall,
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = onUnlockVault) { Text("Unlock Vault") }
                OutlinedButton(onClick = onOpenRestore) { Text("Restore Backup") }
            }
        }
    }
}

@Composable
private fun GallerySearchBar(
    query: String,
    busy: Boolean,
    onQueryChange: (String) -> Unit,
    onSubmit: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OutlinedTextField(
            value = query,
            onValueChange = onQueryChange,
            label = { Text("Search text, dates, amounts, tags") },
            modifier = Modifier.weight(1f),
            singleLine = true,
        )
        Button(onClick = onSubmit, enabled = !busy) { Text("Go") }
    }
}

@Composable
private fun GalleryFilterChipRow(
    filter: GalleryFilterState,
    vaultTags: List<String>,
    onSelectFilter: (GalleryFilterState) -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        FilterChip(
            selected = filter.isAllSelected,
            onClick = { onSelectFilter(GalleryFilterState(query = filter.query)) },
            label = { Text("All") },
        )
        FilterChip(
            selected = filter.needsReviewOnly,
            onClick = {
                onSelectFilter(filter.copy(needsReviewOnly = !filter.needsReviewOnly))
            },
            label = { Text("Needs Review") },
        )
        FilterChip(
            selected = filter.hasBarcodeOnly,
            onClick = {
                onSelectFilter(filter.copy(hasBarcodeOnly = !filter.hasBarcodeOnly))
            },
            label = { Text("Has Barcode") },
        )
        FilterChip(
            selected = filter.selectedOrigin == FfiDocumentOrigin.SCAN,
            onClick = {
                val next =
                    if (filter.selectedOrigin == FfiDocumentOrigin.SCAN) {
                        null
                    } else {
                        FfiDocumentOrigin.SCAN
                    }
                onSelectFilter(filter.copy(selectedOrigin = next))
            },
            label = { Text("Scans") },
        )
        FilterChip(
            selected = filter.selectedOrigin == FfiDocumentOrigin.IMPORT_PDF,
            onClick = {
                val next =
                    if (filter.selectedOrigin == FfiDocumentOrigin.IMPORT_PDF) {
                        null
                    } else {
                        FfiDocumentOrigin.IMPORT_PDF
                    }
                onSelectFilter(filter.copy(selectedOrigin = next))
            },
            label = { Text("Imported PDFs") },
        )
        for (tag in vaultTags) {
            val selected = filter.selectedTag == tag
            FilterChip(
                selected = selected,
                onClick = {
                    onSelectFilter(filter.copy(selectedTag = if (selected) null else tag))
                },
                label = { Text("#$tag") },
            )
        }
    }
}

@Composable
private fun VaultDocumentCard(
    item: FfiDocumentListItem,
    previewCacheEpoch: Int,
    onReadPreviewWebp: suspend (docId: String, pageNum: Int) -> ByteArray?,
    onClick: () -> Unit,
) {
    var thumbnail by
        remember(item.docId, item.hasPage1Preview, previewCacheEpoch) {
            mutableStateOf<Bitmap?>(null)
        }

    LaunchedEffect(item.docId, item.hasPage1Preview, previewCacheEpoch) {
        if (!item.hasPage1Preview) {
            thumbnail = null
            return@LaunchedEffect
        }
        val webpBytes = onReadPreviewWebp(item.docId, 1)
        thumbnail =
            if (webpBytes != null && webpBytes.isNotEmpty()) {
                withContext(Dispatchers.Default) {
                    BitmapFactory.decodeByteArray(webpBytes, 0, webpBytes.size)
                }
            } else {
                null
            }
    }

    Card(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onClick),
        shape = RoundedCornerShape(16.dp),
    ) {
        Column(
            modifier = Modifier.padding(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            DocumentThumbnailBox(item = item, thumbnail = thumbnail)
            Text(
                text = item.title,
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                maxLines = 2,
                overflow = TextOverflow.Ellipsis,
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(item.docDate, style = MaterialTheme.typography.labelSmall)
                Text("${item.pageCount} pg", style = MaterialTheme.typography.labelSmall)
            }
            item.primaryTotalDisplay?.let { total ->
                Text(
                    text = total,
                    style = MaterialTheme.typography.labelMedium,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.primary,
                )
            }
            DocumentCardBadges(item = item)
            if (item.snippet.isNotBlank()) {
                Text(
                    text = item.snippet,
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun DocumentThumbnailBox(
    item: FfiDocumentListItem,
    thumbnail: Bitmap?,
) {
    Box(
        modifier =
            Modifier.fillMaxWidth()
                .height(148.dp)
                .clip(RoundedCornerShape(10.dp))
                .background(MaterialTheme.colorScheme.surfaceVariant),
        contentAlignment = Alignment.Center,
    ) {
        if (thumbnail != null) {
            Image(
                bitmap = thumbnail.asImageBitmap(),
                contentDescription = "${item.title} page 1 preview",
                modifier = Modifier.fillMaxSize(),
                contentScale = ContentScale.Crop,
            )
        } else {
            val label =
                when (item.origin) {
                    FfiDocumentOrigin.IMPORT_PDF -> "PDF · ${item.pageCount} pg"
                    FfiDocumentOrigin.IMPORT_IMAGE -> "Image · ${item.pageCount} pg"
                    FfiDocumentOrigin.SCAN -> "Scan · ${item.pageCount} pg"
                }
            Text(label, style = MaterialTheme.typography.labelMedium)
        }
    }
}

@Composable
private fun DocumentCardBadges(item: FfiDocumentListItem) {
    if (!item.needsReview && item.origin != FfiDocumentOrigin.IMPORT_PDF) return
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        if (item.needsReview) {
            Text(
                text = "NEEDS_REVIEW",
                color = Color(0xFFE65100),
                style = MaterialTheme.typography.labelSmall,
                fontWeight = FontWeight.Bold,
            )
        }
        if (item.origin == FfiDocumentOrigin.IMPORT_PDF) {
            Text(
                text = "Imported PDF",
                color = MaterialTheme.colorScheme.tertiary,
                style = MaterialTheme.typography.labelSmall,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@Composable
private fun EmptyGalleryCard(
    hasFilter: Boolean,
    onImportClick: () -> Unit,
    onClearFilters: () -> Unit,
) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.surfaceVariant),
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text(
                text = if (hasFilter) "No matching documents" else "Your encrypted vault is empty",
                style = MaterialTheme.typography.titleMedium,
            )
            Text(
                text =
                    if (hasFilter) {
                        "Try clearing filters or broadening your search."
                    } else {
                        "Scan a document or import an existing PDF or image to store it locally."
                    },
                style = MaterialTheme.typography.bodySmall,
            )
            if (hasFilter) {
                OutlinedButton(onClick = onClearFilters) { Text("Clear Filters") }
            } else {
                Button(onClick = onImportClick) { Text("+ Import PDF or Image") }
            }
        }
    }
}

private fun formatVaultBytes(bytes: ULong): String {
    val b = bytes.toDouble()
    return when {
        b >= 1024.0 * 1024.0 -> "%.1f MB".format(Locale.US, b / (1024.0 * 1024.0))
        b >= 1024.0 -> "%.1f KB".format(Locale.US, b / 1024.0)
        else -> "$bytes B"
    }
}
