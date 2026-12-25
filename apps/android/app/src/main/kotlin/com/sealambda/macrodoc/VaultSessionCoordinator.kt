// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.util.Log
import androidx.activity.ComponentActivity
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.sync.MacrodocSyncWorker
import com.sealambda.macrodoc.ui.NO_SERVER_MESSAGE
import com.sealambda.macrodoc.ui.ScannerUiState
import com.sealambda.macrodoc.ui.SyncTargetDraft
import com.sealambda.macrodoc.ui.countOf
import java.io.File
import java.time.LocalDate
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import uniffi.macrodoc_ffi.FfiSaveBatchSpec
import uniffi.macrodoc_ffi.FfiSyncJobState
import uniffi.macrodoc_ffi.FfiSyncJobSummary
import uniffi.macrodoc_ffi.FfiSyncTargetKind
import uniffi.macrodoc_ffi.macrodocControlCreatePaperlessTagApproved
import uniffi.macrodoc_ffi.macrodocControlDrainHpkeIngress
import uniffi.macrodoc_ffi.macrodocControlDrainHpkeIngressDir
import uniffi.macrodoc_ffi.macrodocControlListModelPacks
import uniffi.macrodoc_ffi.macrodocControlListOutboxJobs
import uniffi.macrodoc_ffi.macrodocControlLockVault
import uniffi.macrodoc_ffi.macrodocControlNewBatchManifest
import uniffi.macrodoc_ffi.macrodocControlSaveBatch
import uniffi.macrodoc_ffi.macrodocControlSearchVault
import uniffi.macrodoc_ffi.macrodocControlSweepOrphans
import uniffi.macrodoc_ffi.macrodocControlVaultStatus

internal class VaultSessionCoordinator(
    private val activity: ComponentActivity,
    private val paths: AppStoragePaths,
    private val strongBoxBridge: StrongBoxKeystoreBridge,
    private val scope: CoroutineScope,
    private val readState: () -> ScannerUiState,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    private companion object {
        const val TAG = "VaultSessionCoordinator"
    }

    private var currentBatchUuid: String? = null

    suspend fun initializeOutboxAndIngress() {
        val initRes = runCatching {
            sweepOrphansBestEffort()
            strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
            val fp =
                strongBoxBridge.readCachedIngressPublicKey(paths.vaultRoot)?.let {
                    strongBoxBridge.ingressPublicKeyFingerprintHex(it)
                }
            val sealedJson = strongBoxBridge.loadSealedTargetConfigsJson()
            val draft = sealedJson?.let(::parseFirstTargetDraft) ?: readState().targetDraft
            val jobs = macrodocControlListOutboxJobs(paths.outboxRoot)
            val vStatus = macrodocControlVaultStatus(paths.vaultRoot)
            val packs =
                runCatching { macrodocControlListModelPacks(paths.modelsRoot) }
                    .getOrDefault(emptyList())
            Triple(fp, draft, Triple(jobs, vStatus, packs))
        }
        withContext(Dispatchers.Main) {
            initRes
                .onSuccess { (fp, draft, jobsStatusPacks) ->
                    val (jobs, vStatus, packs) = jobsStatusPacks
                    val pending = countPendingJobs(jobs)
                    updateState {
                        it.copy(
                            ingressFingerprint = fp,
                            targetDraft = draft,
                            outboxJobs = jobs,
                            outboxPendingCount = pending,
                            vaultStatus = vStatus,
                            vaultUnlocked = vStatus.unlocked,
                            recoveryKeyConfigured = vStatus.recoveryConfigured,
                            modelPacks = packs,
                            isUnmeteredWifi = MacrodocSyncWorker.isUnmeteredNetworkActive(activity),
                        )
                    }
                }
                .onFailure { err ->
                    setStatus("Outbox/StrongBox init warning: ${err.message}", isError = true)
                }
        }
    }

    fun saveActiveBatchToVaultAndOutbox(
        enginePtr: Long,
        onBatchCommitted: () -> Unit,
    ) {
        if (enginePtr == 0L) {
            setStatus("The scanner is still starting. Try again.", isError = true)
            return
        }
        val state = readState()
        if (state.saving) return
        if (state.batchPageCount <= 0) {
            setStatus("Take a photo of at least one page first.", isError = true)
            return
        }
        if (!state.vaultUnlocked) {
            unlockVaultFlow { saveActiveBatchToVaultAndOutbox(enginePtr, onBatchCommitted) }
            return
        }

        val count = state.batchPageCount.coerceAtLeast(1).toUInt()
        val profile = state.profile
        val title = state.batchTitle.trim().ifEmpty { "Scan ${state.batchDateIso}" }
        val dateIso = state.batchDateIso.trim().ifEmpty { LocalDate.now().toString() }
        val draft = state.targetDraft
        val existingUuid = currentBatchUuid
        updateState { it.copy(saving = true) }

        scope.launch(Dispatchers.IO) {
            val result = runCatching {
                strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
                val batchUuid =
                    existingUuid
                        ?: macrodocControlNewBatchManifest(profile, count).sessionUlid.also {
                            currentBatchUuid = it
                        }
                val spec =
                    FfiSaveBatchSpec(
                        batchUuid = batchUuid,
                        title = title,
                        docDateIso = dateIso,
                        targetId = draft.targetId.trim().ifEmpty { "paperless-default" },
                        targetKind = draft.kind,
                    )
                val summary =
                    macrodocControlSaveBatch(
                        engineHandle = enginePtr.toULong(),
                        vaultRoot = paths.vaultRoot,
                        outboxRoot = paths.outboxRoot,
                        spec = spec,
                    )
                val jobs = macrodocControlListOutboxJobs(paths.outboxRoot)
                val vStatus = macrodocControlVaultStatus(paths.vaultRoot)
                Triple(summary, jobs, vStatus)
            }

            withContext(Dispatchers.Main) {
                updateState { it.copy(saving = false) }
                result
                    .onSuccess { (summary, jobs, vStatus) ->
                        currentBatchUuid = null
                        onBatchCommitted()
                        MacrodocSyncWorker.enqueueOutboxFlush(
                            context = activity,
                            vaultRoot = paths.vaultRoot,
                            outboxRoot = paths.outboxRoot,
                            payloadBytes = summary.plaintextBytes.toLong(),
                            userInitiated = true,
                        )
                        val pending = countPendingJobs(jobs)
                        updateState {
                            it.copy(
                                batchPageCount = 0,
                                needsReviewCount = 0,
                                batchTitle = "",
                                outboxJobs = jobs,
                                outboxPendingCount = pending,
                                vaultStatus = vStatus,
                                statusMessage = "Saved: ${countOf(count.toLong(), "page")}.",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        setStatus(
                            "Could not save: ${err.message ?: err.javaClass.simpleName}",
                            isError = true,
                        )
                    }
            }
        }
    }

    fun unlockVaultFlow(onDone: (() -> Unit)? = null) {
        strongBoxBridge.unlockOrProvisionVault(
            activity = activity,
            vaultRoot = paths.vaultRoot,
            outboxRoot = paths.outboxRoot,
            onUnlocked = { status, drained, pkIngress ->
                val fp = strongBoxBridge.ingressPublicKeyFingerprintHex(pkIngress)
                scope.launch(Dispatchers.IO) {
                    val sharedIngressDir =
                        File(paths.filesDir, "shared_ingress").apply { mkdirs() }.absolutePath
                    val dirDrained =
                        runCatching {
                                macrodocControlDrainHpkeIngressDir(
                                    paths.vaultRoot,
                                    paths.outboxRoot,
                                    sharedIngressDir,
                                )
                            }
                            .getOrDefault(0u)
                    val totalDrained = drained + dirDrained
                    val refreshed =
                        runCatching { macrodocControlVaultStatus(paths.vaultRoot) }
                            .getOrDefault(status)
                    withContext(Dispatchers.Main) {
                        updateState {
                            it.copy(
                                vaultUnlocked = refreshed.unlocked,
                                vaultStatus = refreshed,
                                recoveryKeyConfigured = refreshed.recoveryConfigured,
                                ingressFingerprint = fp,
                                statusMessage =
                                    if (totalDrained > 0u) {
                                        "Vault unlocked. ${countOf(totalDrained.toLong(), "shared PDF")} imported."
                                    } else {
                                        "Vault unlocked."
                                    },
                                isErrorStatus = false,
                            )
                        }
                        onDone?.invoke()
                    }
                }
            },
            onError = { errMsg -> setStatus(errMsg, isError = true) },
        )
    }

    fun lockVaultImmediately(reason: String) {
        try {
            macrodocControlLockVault(paths.vaultRoot)
        } catch (err: Throwable) {
            Log.w(TAG, "Vault lock warning ($reason): ${err.message}")
        }
        updateState { state ->
            state.copy(
                vaultUnlocked = false,
                searchHits = emptyList(),
                vaultStatus = state.vaultStatus?.copy(unlocked = false),
                statusMessage =
                    if (reason.contains("user")) "Vault locked." else state.statusMessage,
            )
        }
    }

    fun saveTargetConfig(draft: SyncTargetDraft) {
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                strongBoxBridge.saveSealedTargetConfigsJson(buildTargetConfigsJson(draft))
            }
            withContext(Dispatchers.Main) {
                res.onSuccess {
                        updateState {
                            it.copy(
                                targetDraft = draft,
                                statusMessage = "Server settings saved.",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        setStatus(
                            "Could not save the server settings: ${err.message}",
                            isError = true,
                        )
                    }
            }
        }
    }

    fun createApprovedPaperlessTag(tagName: String) {
        val cleanTag = tagName.trim()
        if (cleanTag.isEmpty()) {
            setStatus("Type a tag name first.", isError = true)
            return
        }
        val draft = readState().targetDraft
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                macrodocControlCreatePaperlessTagApproved(buildTargetConfigsJson(draft), cleanTag)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess {
                        updateState {
                            it.copy(
                                newTagName = "",
                                statusMessage = "Tag '$cleanTag' created.",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        setStatus("Could not create the tag: ${err.message}", isError = true)
                    }
            }
        }
    }

    fun executeVaultSearch(query: String) {
        val trimmed = query.trim()
        updateState { it.copy(searchBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val hits = macrodocControlSearchVault(paths.vaultRoot, trimmed, 25u)
                val vStatus = macrodocControlVaultStatus(paths.vaultRoot)
                hits to vStatus
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (hits, vStatus) ->
                        updateState {
                            it.copy(
                                searchBusy = false,
                                searchHits = hits,
                                vaultStatus = vStatus,
                                statusMessage =
                                    if (trimmed.isEmpty()) {
                                        it.statusMessage
                                    } else {
                                        "${countOf(hits.size, "document")} found."
                                    },
                                isErrorStatus = trimmed.isEmpty() && it.isErrorStatus,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                searchBusy = false,
                                statusMessage = "Search failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun refreshOutboxJobs() {
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
                macrodocControlListOutboxJobs(paths.outboxRoot)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { jobs ->
                        updateState {
                            it.copy(outboxJobs = jobs, outboxPendingCount = countPendingJobs(jobs))
                        }
                    }
                    .onFailure { err ->
                        setStatus("Could not read the uploads: ${err.message}", isError = true)
                    }
            }
        }
    }

    fun flushOutboxImmediately() {
        updateState { it.copy(outboxBusy = true) }
        val draft = readState().targetDraft
        val vaultUnlocked = readState().vaultUnlocked
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                if (draft.hasServer) {
                    strongBoxBridge.saveSealedTargetConfigsJson(buildTargetConfigsJson(draft))
                }
                val summary =
                    MacrodocSyncWorker.executeOutboxFlush(
                        context = activity,
                        vaultRoot = paths.vaultRoot,
                        outboxRoot = paths.outboxRoot,
                    )
                if (vaultUnlocked) {
                    macrodocControlDrainHpkeIngress(paths.vaultRoot, paths.outboxRoot)
                }
                summary to macrodocControlListOutboxJobs(paths.outboxRoot)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (summary, jobs) ->
                        updateState {
                            it.copy(
                                outboxBusy = false,
                                lastFlushSummary = summary,
                                outboxJobs = jobs,
                                outboxPendingCount = countPendingJobs(jobs),
                                statusMessage =
                                    if (draft.hasServer) {
                                        "Upload finished: ${summary.succeededCount} sent, ${summary.deferredCount} waiting, ${summary.failedCount} failed."
                                    } else {
                                        NO_SERVER_MESSAGE
                                    },
                                isErrorStatus = summary.failedCount > 0u,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                outboxBusy = false,
                                statusMessage = "Upload failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    private fun sweepOrphansBestEffort() {
        try {
            macrodocControlSweepOrphans(paths.vaultRoot, paths.outboxRoot, 60u)
        } catch (err: Throwable) {
            Log.w(TAG, "Startup orphan sweep skipped: ${err.message}")
        }
    }

    private fun countPendingJobs(jobs: List<FfiSyncJobSummary>): Int = jobs.count {
        it.state != FfiSyncJobState.SUCCEEDED && it.state != FfiSyncJobState.CANCELLED
    }

    private fun setStatus(msg: String, isError: Boolean) {
        updateState { it.copy(statusMessage = msg, isErrorStatus = isError) }
    }
}

private fun buildTargetConfigsJson(draft: SyncTargetDraft): String {
    val obj =
        JSONObject().apply {
            put("target_id", draft.targetId.trim().ifEmpty { "paperless-default" })
            put(
                "kind",
                if (draft.kind == FfiSyncTargetKind.GIT_INBOX) "git_inbox" else "paperless_ngx",
            )
            put("base_url", draft.baseUrl.trim())
            put("auth_token", draft.authToken.trim())
            put("repo_url", draft.repoUrl.trim())
            put("transport", draft.gitTransport)
            put("branch_ref", draft.gitBranchRef.trim().ifEmpty { "refs/heads/main" })
            if (draft.gitAuthHeader.isNotBlank()) {
                put("auth_header", draft.gitAuthHeader.trim())
            }
            put("allow_private_rfc1918", true)
            put("allow_tailscale_cgnat", true)
        }
    return JSONArray().put(obj).toString()
}

private fun parseFirstTargetDraft(rawJson: String): SyncTargetDraft? =
    runCatching {
            val arr = JSONArray(rawJson)
            if (arr.length() == 0) return null
            val obj = arr.getJSONObject(0)
            val kind =
                if (obj.optString("kind") == "git_inbox") {
                    FfiSyncTargetKind.GIT_INBOX
                } else {
                    FfiSyncTargetKind.PAPERLESS_NGX
                }
            SyncTargetDraft(
                targetId = obj.optString("target_id", "paperless-default"),
                kind = kind,
                baseUrl = obj.optString("base_url", ""),
                authToken = obj.optString("auth_token", ""),
                repoUrl = obj.optString("repo_url", ""),
                gitTransport = obj.optString("transport", "smart_http"),
                gitBranchRef = obj.optString("branch_ref", "refs/heads/main"),
                gitAuthHeader = obj.optString("auth_header", ""),
            )
        }
        .getOrNull()
