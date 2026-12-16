// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.graphics.Bitmap
import com.sealambda.macrodoc.camera.PixelCameraController
import com.sealambda.macrodoc.ui.BatchPageItem
import com.sealambda.macrodoc.ui.ScannerRoute
import com.sealambda.macrodoc.ui.ScannerUiState
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiDocumentOrigin

internal class BatchCaptureCoordinator(
    private val enginePtr: Long,
    private val batchSessionCounter: AtomicLong,
    private val cameraController: PixelCameraController,
    private val scope: CoroutineScope,
    private val readState: () -> ScannerUiState,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    private val activePageHandles = mutableListOf<Long>()

    fun currentSessionId(): Long = batchSessionCounter.get()

    fun onBatchCommitted() {
        synchronized(activePageHandles) { activePageHandles.clear() }
        val nextSession = batchSessionCounter.incrementAndGet()
        cameraController.setAutoShutterConfig(
            enabled = readState().autoShutterEnabled,
            batchSessionId = nextSession,
        )
    }

    suspend fun loadPageThumbnail(pageHandle: Long): Bitmap? =
        withContext(Dispatchers.IO) {
            NativeFrameBridge.copyThumbnailBitmap(enginePtr, pageHandle)
        }

    suspend fun loadPageCompare(pageHandle: Long, showOriginal: Boolean): Bitmap? =
        withContext(Dispatchers.IO) {
            NativeFrameBridge.copyCompareBitmap(enginePtr, pageHandle, showOriginal)
        }

    fun handleCapturedPageResult(res: Result<Long>) {
        res.onSuccess { pageHandle ->
                val rawFlags =
                    if (enginePtr != 0L) NativeFrameBridge.getPageFlags(enginePtr, pageHandle)
                    else 0
                val hud = readState().hud
                val glareOccluded =
                    (rawFlags >= 0 &&
                        (rawFlags and NativeFrameBridge.PAGE_FLAG_GLARE_OCCLUDED) != 0) ||
                        hud.glareClippedRatio > 0.10f
                val marginThumb =
                    (rawFlags >= 0 &&
                        (rawFlags and NativeFrameBridge.PAGE_FLAG_MARGIN_THUMB_WARNING) != 0) ||
                        hud.marginThumbWarning
                val item = BatchPageItem(pageHandle, glareOccluded, marginThumb)
                synchronized(activePageHandles) { activePageHandles.add(pageHandle) }
                updateState { st ->
                    st.copy(
                        batchPageCount = st.batchPageCount + 1,
                        activeBatchPages = st.activeBatchPages + item,
                        needsReviewCount = st.needsReviewCount + if (glareOccluded) 1 else 0,
                        statusMessage =
                            if (glareOccluded) {
                                "Captured page #$pageHandle with glare override (tagged NEEDS_REVIEW)."
                            } else {
                                "Captured page #$pageHandle into encrypted K_spool."
                            },
                        isErrorStatus = false,
                    )
                }
            }
            .onFailure { err ->
                setStatus(
                    "Capture failed: ${err.message ?: err.javaClass.simpleName}",
                    isError = true,
                )
            }
    }

    fun handleImportedImagePage(pageHandle: Long) {
        val wasEmpty = synchronized(activePageHandles) { activePageHandles.isEmpty() }
        synchronized(activePageHandles) { activePageHandles.add(pageHandle) }
        val item = BatchPageItem(pageHandle = pageHandle)
        updateState { st ->
            st.copy(
                batchPageCount = st.batchPageCount + 1,
                activeBatchPages = st.activeBatchPages + item,
                activeBatchOrigin =
                    if (wasEmpty) FfiDocumentOrigin.IMPORT_IMAGE else st.activeBatchOrigin,
                navigateToRouteRequest = ScannerRoute.REVIEW_SHEET,
                statusMessage = "Imported EXIF-stripped image into active batch for review.",
                isErrorStatus = false,
            )
        }
    }

    fun moveBatchPage(fromIndex: Int, toIndex: Int) {
        val current = readState().activeBatchPages
        if (
            fromIndex !in current.indices ||
                toIndex !in current.indices ||
                fromIndex == toIndex ||
                enginePtr == 0L
        ) {
            return
        }
        val reordered = current.toMutableList()
        val moved = reordered.removeAt(fromIndex)
        reordered.add(toIndex, moved)
        val orderedHandles = LongArray(reordered.size) { idx -> reordered[idx].pageHandle }
        synchronized(activePageHandles) {
            activePageHandles.clear()
            for (h in orderedHandles) activePageHandles.add(h)
        }
        updateState { it.copy(activeBatchPages = reordered) }
        val sessionId = batchSessionCounter.get()
        scope.launch(Dispatchers.IO) {
            val rc = NativeFrameBridge.reorderPages(enginePtr, sessionId, orderedHandles)
            if (rc != 0) {
                withContext(Dispatchers.Main) {
                    setStatus("Page reorder failed (rc=$rc).", isError = true)
                }
            }
        }
    }

    fun redewarpActiveBatch(profile: FfiCaptureProfile) {
        val handles = synchronized(activePageHandles) { activePageHandles.toList() }
        if (handles.isEmpty() || enginePtr == 0L) return
        val mode =
            if (profile == FfiCaptureProfile.PROFILE_B_FORENSIC) {
                NativeFrameBridge.PROFILE_B_FORENSIC
            } else {
                NativeFrameBridge.PROFILE_A_MRC
            }
        scope.launch(Dispatchers.IO) {
            var errors = 0
            for (h in handles) {
                if (NativeFrameBridge.redewarpPage(enginePtr, h, mode) != 0) {
                    errors++
                }
            }
            withContext(Dispatchers.Main) {
                updateState { it.copy(batchPreviewVersion = it.batchPreviewVersion + 1) }
                if (errors == 0) {
                    setStatus(
                        "Re-dewarped ${handles.size} page(s) for ${profile.name}.",
                        isError = false,
                    )
                } else {
                    setStatus("Re-dewarp reported $errors error(s).", isError = true)
                }
            }
        }
    }

    private fun setStatus(msg: String, isError: Boolean) {
        updateState { it.copy(statusMessage = msg, isErrorStatus = isError) }
    }
}
