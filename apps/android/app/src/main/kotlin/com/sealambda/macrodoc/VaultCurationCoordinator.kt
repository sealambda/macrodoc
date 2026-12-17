// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.content.Context
import android.os.ParcelFileDescriptor
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.sync.MacrodocSyncWorker
import com.sealambda.macrodoc.ui.GalleryFilterState
import com.sealambda.macrodoc.ui.ScannerUiState
import java.time.LocalDate
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiDocumentListItem
import uniffi.macrodoc_ffi.FfiDocumentQueryFilter
import uniffi.macrodoc_ffi.FfiFieldReviewAction
import uniffi.macrodoc_ffi.FfiMetadataUpdateRequest
import uniffi.macrodoc_ffi.FfiSyncJobState
import uniffi.macrodoc_ffi.macrodocControlDeleteDocument
import uniffi.macrodoc_ffi.macrodocControlEnqueueDocumentSync
import uniffi.macrodoc_ffi.macrodocControlGetDocumentDetail
import uniffi.macrodoc_ffi.macrodocControlListOutboxJobs
import uniffi.macrodoc_ffi.macrodocControlListVaultTags
import uniffi.macrodoc_ffi.macrodocControlQueryDocuments
import uniffi.macrodoc_ffi.macrodocControlReviewExtractedField
import uniffi.macrodoc_ffi.macrodocControlUpdateDocumentMetadata
import uniffi.macrodoc_ffi.macrodocControlVaultStatus

/**
 * Applies a decrypted result only while the vault is unlocked, so a late one cannot undo a lock.
 */
internal fun ScannerUiState.withDecrypted(
    transform: (ScannerUiState) -> ScannerUiState
): ScannerUiState =
    if (vaultUnlocked) transform(this) else copy(galleryBusy = false, detailBusy = false)

internal class VaultCurationCoordinator(
    private val context: Context,
    private val paths: AppStoragePaths,
    private val strongBoxBridge: StrongBoxKeystoreBridge,
    private val scope: CoroutineScope,
    private val readState: () -> ScannerUiState,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    private companion object {
        const val GALLERY_PAGE_LIMIT: UInt = 24u
        const val TYPING_DEBOUNCE_MS = 250L
    }

    /** The query for the current filter; canceled on the main thread before the next one starts. */
    private var galleryJob: Job? = null

    fun updateFilterAndRefresh(filter: GalleryFilterState) {
        val old = readState().galleryFilter
        val onlyQueryChanged = filter.copy(query = old.query) == old
        updateState { it.copy(galleryFilter = filter) }
        if (readState().vaultUnlocked) {
            refreshGallery(debounceMs = if (onlyQueryChanged) TYPING_DEBOUNCE_MS else 0L)
        }
    }

    fun refreshGallery(resetPagination: Boolean = true, debounceMs: Long = 0L) {
        val state = readState()
        if (!state.vaultUnlocked) {
            updateState {
                it.copy(
                    galleryBusy = false,
                    galleryItems = emptyList(),
                    galleryHasMore = false,
                    galleryNextCursorDate = null,
                    galleryNextCursorRowid = null,
                    vaultTags = emptyList(),
                )
            }
            return
        }
        if (!resetPagination && (!state.galleryHasMore || state.galleryBusy)) return

        val filter = state.galleryFilter
        val cursorDate = if (resetPagination) null else state.galleryNextCursorDate
        val cursorRowid = if (resetPagination) null else state.galleryNextCursorRowid
        updateState { it.copy(galleryBusy = true) }

        galleryJob?.cancel()
        galleryJob =
            scope.launch(Dispatchers.IO) {
                delay(debounceMs)
                val res = runCatching {
                    val ffiFilter =
                        FfiDocumentQueryFilter(
                            query = filter.query.trim(),
                            needsReviewOnly = filter.needsReviewOnly,
                            hasBarcodeOnly = filter.hasBarcodeOnly,
                            tag = filter.selectedTag,
                            origin = filter.selectedOrigin,
                            dateFrom = null,
                            dateTo = null,
                            minAmountMinor = null,
                            maxAmountMinor = null,
                            currency = null,
                            referenceDateIso = LocalDate.now().toString(),
                            cursorDocDate = cursorDate,
                            cursorDocRowid = cursorRowid,
                            limit = GALLERY_PAGE_LIMIT,
                        )
                    val page = macrodocControlQueryDocuments(paths.vaultRoot, ffiFilter)
                    val tags =
                        if (resetPagination) {
                            runCatching { macrodocControlListVaultTags(paths.vaultRoot) }
                                .getOrDefault(emptyList())
                        } else {
                            null
                        }
                    val vStatus =
                        if (resetPagination) {
                            runCatching { macrodocControlVaultStatus(paths.vaultRoot) }.getOrNull()
                        } else {
                            null
                        }
                    Triple(page, tags, vStatus)
                }

                withContext(Dispatchers.Main) {
                    res.onSuccess { (page, tags, vStatus) ->
                            updateDecrypted { current ->
                                val merged =
                                    if (resetPagination) {
                                        page.items
                                    } else {
                                        mergeUniqueItems(current.galleryItems, page.items)
                                    }
                                current.copy(
                                    galleryBusy = false,
                                    galleryItems = merged,
                                    galleryHasMore = page.hasMore,
                                    galleryNextCursorDate = page.nextCursorDocDate,
                                    galleryNextCursorRowid = page.nextCursorDocRowid,
                                    vaultTags = tags ?: current.vaultTags,
                                    vaultStatus = vStatus ?: current.vaultStatus,
                                )
                            }
                        }
                        .onFailure { err ->
                            updateState {
                                it.copy(
                                    galleryBusy = false,
                                    statusMessage = "Vault query failed: ${err.message}",
                                    isErrorStatus = true,
                                )
                            }
                        }
                }
            }
    }

    fun openDocument(docId: String) {
        if (!readState().vaultUnlocked) {
            setStatus("Unlock vault before inspecting documents.", isError = true)
            return
        }
        updateState { it.copy(selectedDocId = docId, detailBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching { macrodocControlGetDocumentDetail(paths.vaultRoot, docId) }
            withContext(Dispatchers.Main) {
                res.onSuccess { detail ->
                        if (detail == null) {
                            updateState {
                                it.copy(
                                    selectedDocId = null,
                                    selectedDocumentDetail = null,
                                    detailBusy = false,
                                    statusMessage = "Document no longer exists in vault.",
                                    isErrorStatus = true,
                                )
                            }
                        } else {
                            updateDecrypted {
                                it.copy(selectedDocumentDetail = detail, detailBusy = false)
                            }
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                detailBusy = false,
                                statusMessage = "Load document detail failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun closeDocument() {
        updateState {
            it.copy(selectedDocId = null, selectedDocumentDetail = null, detailBusy = false)
        }
    }

    suspend fun readPagePreviewWebp(docId: String, pageNum: Int): ByteArray? =
        withContext(Dispatchers.IO) {
            if (!readState().vaultUnlocked) return@withContext null
            NativeFrameBridge.readVaultPagePreviewWebp(paths.vaultRoot, docId, pageNum)
        }

    fun openVaultPdfParcelFd(docId: String): ParcelFileDescriptor? {
        if (!readState().vaultUnlocked) return null
        return NativeFrameBridge.openVaultPdfParcelFd(paths.vaultRoot, docId)
    }

    suspend fun storePagePreviewRgba8(
        docId: String,
        pageNum: Int,
        rgba: ByteArray,
        width: Int,
        height: Int,
    ) {
        withContext(Dispatchers.IO) {
            if (!readState().vaultUnlocked) return@withContext
            val rc =
                NativeFrameBridge.storeVaultPagePreviewRgba8(
                    paths.vaultRoot,
                    docId,
                    pageNum,
                    rgba,
                    width,
                    height,
                )
            if (rc != 0) return@withContext
            val refreshed =
                runCatching { macrodocControlGetDocumentDetail(paths.vaultRoot, docId) }.getOrNull()
            withContext(Dispatchers.Main) {
                updateDecrypted { st ->
                    st.copy(
                        previewCacheEpoch = st.previewCacheEpoch + 1,
                        selectedDocumentDetail =
                            if (st.selectedDocId == docId && refreshed != null) {
                                refreshed
                            } else {
                                st.selectedDocumentDetail
                            },
                    )
                }
            }
        }
    }

    fun updateDocumentMetadata(docId: String, request: FfiMetadataUpdateRequest) {
        updateState { it.copy(detailBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                macrodocControlUpdateDocumentMetadata(paths.vaultRoot, docId, request)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { updated ->
                        updateDecrypted {
                            it.copy(
                                selectedDocumentDetail = updated,
                                detailBusy = false,
                                statusMessage = "Saved metadata for '${updated.title}'.",
                                isErrorStatus = false,
                            )
                        }
                        refreshGallery(resetPagination = true)
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                detailBusy = false,
                                statusMessage = "Metadata update failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun reviewExtractedField(docId: String, fieldId: Long, action: FfiFieldReviewAction) {
        updateState { it.copy(detailBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                macrodocControlReviewExtractedField(paths.vaultRoot, docId, fieldId, action)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { updated ->
                        updateDecrypted {
                            it.copy(
                                selectedDocumentDetail = updated,
                                detailBusy = false,
                                statusMessage = "Updated extracted field review.",
                                isErrorStatus = false,
                            )
                        }
                        refreshGallery(resetPagination = true)
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                detailBusy = false,
                                statusMessage = "Field review update failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun deleteDocument(docId: String) {
        updateState { it.copy(detailBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val outcome = macrodocControlDeleteDocument(paths.vaultRoot, docId)
                val vStatus = macrodocControlVaultStatus(paths.vaultRoot)
                outcome to vStatus
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (outcome, vStatus) ->
                        updateState {
                            it.copy(
                                selectedDocId = null,
                                selectedDocumentDetail = null,
                                detailBusy = false,
                                vaultStatus = vStatus,
                                statusMessage =
                                    if (outcome.deleted) {
                                        "Securely erased document (${outcome.tombstonedBlobs} blob(s), ${outcome.reclaimedBytes} B)."
                                    } else {
                                        "Document was already removed."
                                    },
                                isErrorStatus = false,
                            )
                        }
                        refreshGallery(resetPagination = true)
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                detailBusy = false,
                                statusMessage = "Delete document failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun enqueueDocumentSync(docId: String) {
        val target = resolveConfiguredSyncTarget(readState().targetDraft)
        if (target == null) {
            setStatus("Configure a Paperless or Git sync target in Review first.", isError = true)
            return
        }
        updateState { it.copy(detailBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
                val job =
                    macrodocControlEnqueueDocumentSync(
                        paths.vaultRoot,
                        paths.outboxRoot,
                        docId,
                        target,
                    )
                val jobs = macrodocControlListOutboxJobs(paths.outboxRoot)
                job to jobs
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (job, jobs) ->
                        val pending = jobs.count {
                            it.state != FfiSyncJobState.SUCCEEDED &&
                                it.state != FfiSyncJobState.CANCELLED
                        }
                        MacrodocSyncWorker.enqueueOutboxFlush(
                            context = context,
                            vaultRoot = paths.vaultRoot,
                            outboxRoot = paths.outboxRoot,
                            payloadBytes = 512L * 1024L,
                            userInitiated = true,
                        )
                        updateState {
                            it.copy(
                                detailBusy = false,
                                outboxJobs = jobs,
                                outboxPendingCount = pending,
                                statusMessage =
                                    "Queued '${job.deterministicFilename}' for ${job.targetId}.",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                detailBusy = false,
                                statusMessage = "Enqueue sync failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    private fun mergeUniqueItems(
        existing: List<FfiDocumentListItem>,
        incoming: List<FfiDocumentListItem>,
    ): List<FfiDocumentListItem> {
        val seen = HashSet<String>(existing.size + incoming.size)
        val out = ArrayList<FfiDocumentListItem>(existing.size + incoming.size)
        for (item in existing) {
            if (seen.add(item.docId)) out.add(item)
        }
        for (item in incoming) {
            if (seen.add(item.docId)) out.add(item)
        }
        return out
    }

    private fun updateDecrypted(transform: (ScannerUiState) -> ScannerUiState) = updateState {
        it.withDecrypted(transform)
    }

    private fun setStatus(msg: String, isError: Boolean) {
        updateState { it.copy(statusMessage = msg, isErrorStatus = isError) }
    }
}
