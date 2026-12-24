// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import com.sealambda.macrodoc.camera.PixelCameraController
import com.sealambda.macrodoc.ui.ScannerUiState
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiCaptureProfile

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

    fun handleCapturedPageResult(res: Result<Long>) {
        res.onSuccess { pageHandle ->
                synchronized(activePageHandles) { activePageHandles.add(pageHandle) }
                val glareOccluded = readState().hud.glareClippedRatio > 0.10f
                updateState { st ->
                    st.copy(
                        batchPageCount = st.batchPageCount + 1,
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
