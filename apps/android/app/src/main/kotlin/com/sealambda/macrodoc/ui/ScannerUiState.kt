// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import com.sealambda.macrodoc.camera.PixelCameraController
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiDocumentDetail
import uniffi.macrodoc_ffi.FfiDocumentListItem
import uniffi.macrodoc_ffi.FfiDocumentOrigin
import uniffi.macrodoc_ffi.FfiFlushSummary
import uniffi.macrodoc_ffi.FfiLanPackCatalogEntry
import uniffi.macrodoc_ffi.FfiModelPackStatus
import uniffi.macrodoc_ffi.FfiSearchHit
import uniffi.macrodoc_ffi.FfiSyncJobSummary
import uniffi.macrodoc_ffi.FfiSyncTargetKind
import uniffi.macrodoc_ffi.FfiVaultStatus

enum class ScannerRoute {
    SCANNER,
    REVIEW_SHEET,
    VAULT_SEARCH,
    OUTBOX_JOBS,
    MODEL_PACKS,
    SECURITY_SETTINGS,
}

data class SyncTargetDraft(
    val targetId: String = "paperless-default",
    val kind: FfiSyncTargetKind = FfiSyncTargetKind.PAPERLESS_NGX,
    val baseUrl: String = "",
    val authToken: String = "",
    val repoUrl: String = "",
    val gitTransport: String = "smart_http",
    val gitBranchRef: String = "refs/heads/main",
    val gitAuthHeader: String = "",
)

data class BatchPageItem(
    val pageHandle: Long,
    val glareOccluded: Boolean = false,
    val marginThumbWarning: Boolean = false,
)

data class GalleryFilterState(
    val query: String = "",
    val needsReviewOnly: Boolean = false,
    val hasBarcodeOnly: Boolean = false,
    val selectedOrigin: FfiDocumentOrigin? = null,
    val selectedTag: String? = null,
) {
    val isAllSelected: Boolean
        get() = !needsReviewOnly && !hasBarcodeOnly && selectedOrigin == null && selectedTag == null
}

data class ScannerUiState(
    val autoShutterEnabled: Boolean = true,
    val batchPageCount: Int = 0,
    val activeBatchPages: List<BatchPageItem> = emptyList(),
    val activeBatchOrigin: FfiDocumentOrigin = FfiDocumentOrigin.SCAN,
    val batchPreviewVersion: Int = 0,
    val profile: FfiCaptureProfile = FfiCaptureProfile.PROFILE_A_MRC,
    val mrzDetectedAutoProfileB: Boolean = false,
    val needsReviewCount: Int = 0,
    val preOcrBackfillQueued: Int = 0,
    val strictScreenShield: Boolean = false,
    val vaultUnlocked: Boolean = false,
    val recoveryKeyConfigured: Boolean = false,
    val outboxPendingCount: Int = 0,
    val hud: PixelCameraController.HudState = PixelCameraController.HudState(),
    val diagnostics: StrongBoxKeystoreBridge.UpdateSecurityDiagnostics? = null,
    val vaultStatus: FfiVaultStatus? = null,
    val galleryFilter: GalleryFilterState = GalleryFilterState(),
    val galleryItems: List<FfiDocumentListItem> = emptyList(),
    val galleryHasMore: Boolean = false,
    val galleryNextCursorDate: String? = null,
    val galleryNextCursorRowid: Long? = null,
    val galleryBusy: Boolean = false,
    val vaultTags: List<String> = emptyList(),
    val selectedDocId: String? = null,
    val selectedDocumentDetail: FfiDocumentDetail? = null,
    val detailBusy: Boolean = false,
    val previewCacheEpoch: Int = 0,
    val searchQuery: String = "",
    val searchHits: List<FfiSearchHit> = emptyList(),
    val searchBusy: Boolean = false,
    val navigateToRouteRequest: ScannerRoute? = null,
    val outboxJobs: List<FfiSyncJobSummary> = emptyList(),
    val outboxBusy: Boolean = false,
    val lastFlushSummary: FfiFlushSummary? = null,
    val ingressFingerprint: String? = null,
    val targetDraft: SyncTargetDraft = SyncTargetDraft(),
    val batchTitle: String = "",
    val batchDateIso: String = "",
    val newTagName: String = "",
    val restoreRecoveryHex: String = "",
    val recoveryKeyHex: String? = null,
    val statusMessage: String? = null,
    val isErrorStatus: Boolean = false,
    val packPairingUriInput: String = "",
    val packCatalogUrl: String = "",
    val packPubkeyMinisign: String = "",
    val isUnmeteredWifi: Boolean = true,
    val packBusy: Boolean = false,
    val modelPacks: List<FfiModelPackStatus> = emptyList(),
    val lanPackCatalog: List<FfiLanPackCatalogEntry> = emptyList(),
)
