// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.graphics.Bitmap
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.view.Surface
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiDocumentDetail
import uniffi.macrodoc_ffi.FfiFieldReviewAction
import uniffi.macrodoc_ffi.FfiMetadataUpdateRequest
import uniffi.macrodoc_ffi.FfiSearchHit

data class ScannerCaptureActions(
    val onSurfaceReady: (Surface) -> Unit,
    val onSurfaceDestroyed: () -> Unit,
    val onToggleAutoShutter: (Boolean) -> Unit,
    val onManualShutter: () -> Unit,
    val onToggleProfile: (FfiCaptureProfile) -> Unit,
    val onMoveBatchPage: (fromIndex: Int, toIndex: Int) -> Unit,
    val onLoadPageThumbnail: suspend (pageHandle: Long) -> Bitmap?,
    val onLoadPageCompare: suspend (pageHandle: Long, showOriginal: Boolean) -> Bitmap?,
    val onSaveBatch: () -> Unit,
)

data class VaultSyncActions(
    val onToggleStrictScreenShield: (Boolean) -> Unit,
    val onUnlockVault: () -> Unit,
    val onLockVault: () -> Unit,
    val onGenerateRecoveryKey: () -> Unit,
    val onRestoreRecoveryKeyChange: (String) -> Unit,
    val onRestoreRecoveryBackup: (String) -> Unit,
    val onCopySensitiveValue: (String) -> Unit,
    val onUpdateBatchMeta: (title: String, dateIso: String) -> Unit,
    val onUpdateTargetDraft: (SyncTargetDraft) -> Unit,
    val onSaveTargetConfig: (SyncTargetDraft) -> Unit,
    val onNewTagNameChange: (String) -> Unit,
    val onConfirmCreateServerTag: (String) -> Unit,
    val onSearchQueryChange: (String) -> Unit,
    val onExecuteVaultSearch: (String) -> Unit,
    val onExportVaultPdf: (FfiSearchHit) -> Unit,
    val onRefreshOutbox: () -> Unit,
    val onFlushOutboxNow: () -> Unit,
    val onTriggerSyncNow: () -> Unit,
)

data class VaultCurationActions(
    val onUpdateGalleryFilter: (GalleryFilterState) -> Unit,
    val onRefreshGallery: () -> Unit,
    val onLoadMoreGallery: () -> Unit,
    val onImportDocumentOrImage: () -> Unit,
    val onOpenDocument: (docId: String) -> Unit,
    val onCloseDocument: () -> Unit,
    val onReadPagePreviewWebp: suspend (docId: String, pageNum: Int) -> ByteArray?,
    val onOpenVaultPdfParcelFd: (docId: String) -> ParcelFileDescriptor?,
    val onStorePagePreviewRgba8:
        suspend (docId: String, pageNum: Int, rgba: ByteArray, width: Int, height: Int) -> Unit,
    val onUpdateDocumentMetadata: (docId: String, request: FfiMetadataUpdateRequest) -> Unit,
    val onReviewExtractedField:
        (docId: String, fieldId: Long, action: FfiFieldReviewAction) -> Unit,
    val onDeleteDocument: (docId: String) -> Unit,
    val onEnqueueDocumentSync: (docId: String) -> Unit,
    val onShareDocumentClean: (detail: FfiDocumentDetail, stripMetadata: Boolean) -> Unit,
    val onSaveDocumentCopySaf: (detail: FfiDocumentDetail, stripMetadata: Boolean) -> Unit,
)

data class ModelPackActions(
    val onPairingUriChange: (String) -> Unit,
    val onParsePackPairingUri: (String) -> Unit,
    val onFetchLanPackCatalog: () -> Unit,
    val onInstallPackFromLan: (String) -> Unit,
    val onReverifyPack: (String) -> Unit,
    val onRemoveModelPack: (String) -> Unit,
    val onImportPackSafUris: (List<Uri>) -> Unit,
    val onRefreshPacks: () -> Unit,
)
