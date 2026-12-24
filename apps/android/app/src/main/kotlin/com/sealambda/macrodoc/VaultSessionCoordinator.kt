// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.util.Log
import androidx.activity.ComponentActivity
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.sync.MacrodocSyncWorker
import com.sealambda.macrodoc.ui.ScannerUiState
import com.sealambda.macrodoc.ui.SyncTargetDraft
import java.io.File
import java.text.DateFormat
import java.text.SimpleDateFormat
import java.util.Currency
import java.util.Locale
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import uniffi.macrodoc_ffi.FfiCommitSummary
import uniffi.macrodoc_ffi.FfiDocumentOrigin
import uniffi.macrodoc_ffi.FfiSaveBatchSpec
import uniffi.macrodoc_ffi.FfiSyncJobState
import uniffi.macrodoc_ffi.FfiSyncJobSummary
import uniffi.macrodoc_ffi.FfiSyncTargetKind
import uniffi.macrodoc_ffi.FfiSyncTargetRef
import uniffi.macrodoc_ffi.FfiVaultStatus
import uniffi.macrodoc_ffi.macrodocControlCancelLegacyPlaceholderOutboxJobs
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

internal data class LocaleExtractionHints(
    val currencyCode: String?,
    val hintDmy: Boolean?,
)

internal fun resolveConfiguredSyncTarget(draft: SyncTargetDraft): FfiSyncTargetRef? {
    val cleanId = draft.targetId.trim()
    if (cleanId.isEmpty()) return null
    val hasRealEndpoint =
        when (draft.kind) {
            FfiSyncTargetKind.PAPERLESS_NGX -> draft.baseUrl.trim().isNotEmpty()
            FfiSyncTargetKind.GIT_INBOX -> draft.repoUrl.trim().isNotEmpty()
        }
    return if (hasRealEndpoint) FfiSyncTargetRef(cleanId, draft.kind) else null
}

/**
 * A configured target can keep the default ID `paperless-default`, so its jobs look like
 * placeholders. An unreadable config counts as configured.
 */
internal fun mayCancelPlaceholderJobs(
    hasSealedConfig: Boolean,
    sealedDraft: SyncTargetDraft?,
): Boolean =
    !hasSealedConfig || (sealedDraft != null && resolveConfiguredSyncTarget(sealedDraft) == null)

internal fun resolveLocaleDateCurrencyHints(locale: Locale): LocaleExtractionHints {
    val currency =
        runCatching { Currency.getInstance(locale).currencyCode }
            .getOrNull()
            ?.trim()
            ?.uppercase(Locale.US)
            ?.takeIf { code -> code.length == 3 && code.all { it in 'A'..'Z' } }
    val dmy =
        runCatching {
                val pattern =
                    (DateFormat.getDateInstance(DateFormat.SHORT, locale) as? SimpleDateFormat)
                        ?.toPattern() ?: return@runCatching null
                detectDmyFromDatePattern(pattern)
            }
            .getOrNull()
    return LocaleExtractionHints(currencyCode = currency, hintDmy = dmy)
}

internal fun detectDmyFromDatePattern(pattern: String): Boolean? {
    var inLiteral = false
    var dayIdx = -1
    var monthIdx = -1
    for ((idx, ch) in pattern.withIndex()) {
        if (ch == '\'') {
            inLiteral = !inLiteral
            continue
        }
        if (inLiteral) continue
        if (ch == 'd' && dayIdx < 0) dayIdx = idx
        if ((ch == 'M' || ch == 'L') && monthIdx < 0) monthIdx = idx
    }
    return if (dayIdx >= 0 && monthIdx >= 0) dayIdx < monthIdx else null
}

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
            sweepCleanShareCache(paths.cacheDir)
            sweepOrphansBestEffort()
            strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
            val fp =
                strongBoxBridge.readCachedIngressPublicKey(paths.vaultRoot)?.let {
                    strongBoxBridge.ingressPublicKeyFingerprintHex(it)
                }
            val sealedJson = strongBoxBridge.loadSealedTargetConfigsJson()
            val sealedDraft = sealedJson?.let(::parseFirstTargetDraft)
            if (mayCancelPlaceholderJobs(sealedJson != null, sealedDraft)) {
                cancelLegacyPlaceholderJobsBestEffort()
            }
            val draft = sealedDraft ?: readState().targetDraft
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

    fun saveCurrentBatch(
        enginePtr: Long,
        onBatchCommitted: () -> Unit,
    ) {
        if (enginePtr == 0L) {
            setStatus("Native engine is not initialized.", isError = true)
            return
        }
        val state = readState()
        if (state.batchPageCount <= 0) {
            setStatus("Capture or import at least one page before saving.", isError = true)
            return
        }
        if (!state.vaultUnlocked) {
            unlockVaultFlow { saveCurrentBatch(enginePtr, onBatchCommitted) }
            return
        }

        val syncTarget = resolveConfiguredSyncTarget(state.targetDraft)
        val localeHints = resolveLocaleDateCurrencyHints(Locale.getDefault())
        val existingUuid = currentBatchUuid

        scope.launch(Dispatchers.IO) {
            val result = runCatching {
                commitBatchBlocking(enginePtr, state, syncTarget, localeHints, existingUuid)
            }
            withContext(Dispatchers.Main) {
                result
                    .onSuccess { (summary, jobs, vStatus) ->
                        applyBatchCommitSuccess(summary, jobs, vStatus, onBatchCommitted)
                    }
                    .onFailure { err ->
                        setStatus(
                            "Save batch failed: ${err.message ?: err.javaClass.simpleName}",
                            isError = true,
                        )
                    }
            }
        }
    }

    private fun commitBatchBlocking(
        enginePtr: Long,
        state: ScannerUiState,
        syncTarget: FfiSyncTargetRef?,
        localeHints: LocaleExtractionHints,
        existingUuid: String?,
    ): Triple<FfiCommitSummary, List<FfiSyncJobSummary>, FfiVaultStatus> {
        if (syncTarget != null) {
            strongBoxBridge.ensureAndOpenOutbox(paths.outboxRoot)
        }
        val count = state.batchPageCount.coerceAtLeast(1).toUInt()
        val batchUuid =
            existingUuid
                ?: macrodocControlNewBatchManifest(state.profile, count).sessionUlid.also {
                    currentBatchUuid = it
                }
        val spec =
            FfiSaveBatchSpec(
                batchUuid = batchUuid,
                title = state.batchTitle.trim(),
                docDateIso = state.batchDateIso.trim(),
                syncTarget = syncTarget,
                localeCurrency = localeHints.currencyCode,
                localeHintDmy = localeHints.hintDmy,
                origin = state.activeBatchOrigin,
            )
        val summary =
            macrodocControlSaveBatch(
                engineHandle = enginePtr.toULong(),
                vaultRoot = paths.vaultRoot,
                outboxRoot = if (syncTarget != null) paths.outboxRoot else null,
                spec = spec,
            )
        val jobs =
            runCatching { macrodocControlListOutboxJobs(paths.outboxRoot) }
                .getOrDefault(emptyList())
        val vStatus = macrodocControlVaultStatus(paths.vaultRoot)
        return Triple(summary, jobs, vStatus)
    }

    private fun applyBatchCommitSuccess(
        summary: FfiCommitSummary,
        jobs: List<FfiSyncJobSummary>,
        vStatus: FfiVaultStatus,
        onBatchCommitted: () -> Unit,
    ) {
        currentBatchUuid = null
        onBatchCommitted()
        if (summary.jobId != null) {
            MacrodocSyncWorker.enqueueOutboxFlush(
                context = activity,
                vaultRoot = paths.vaultRoot,
                outboxRoot = paths.outboxRoot,
                payloadBytes = summary.plaintextBytes.toLong(),
                userInitiated = true,
            )
        }
        val pending = countPendingJobs(jobs)
        val syncNote = if (summary.jobId != null) " + queued sync" else " (local vault)"
        updateState {
            it.copy(
                batchPageCount = 0,
                activeBatchPages = emptyList(),
                activeBatchOrigin = FfiDocumentOrigin.SCAN,
                needsReviewCount = 0,
                batchTitle = "",
                batchDateIso = "",
                outboxJobs = jobs,
                outboxPendingCount = pending,
                vaultStatus = vStatus,
                statusMessage =
                    "Saved ${summary.docId} (${summary.plaintextBytes} B PDF/A-3u$syncNote).",
                isErrorStatus = false,
            )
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
                                    "Vault unlocked (${refreshed.documentCount} docs, drained $totalDrained HPKE ingress item(s)).",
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
        sweepCleanShareCache(paths.cacheDir)
        try {
            macrodocControlLockVault(paths.vaultRoot)
        } catch (err: Throwable) {
            Log.w(TAG, "Vault lock warning ($reason): ${err.message}")
        }
        updateState { state ->
            state.copy(
                vaultUnlocked = false,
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
                                statusMessage =
                                    "Saved StrongBox AFU sealed target config '${draft.targetId}'.",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        setStatus("Failed to seal target config: ${err.message}", isError = true)
                    }
            }
        }
    }

    fun createApprovedPaperlessTag(tagName: String) {
        val cleanTag = tagName.trim()
        if (cleanTag.isEmpty()) {
            setStatus("Tag name must not be empty.", isError = true)
            return
        }
        val draft = readState().targetDraft
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                macrodocControlCreatePaperlessTagApproved(buildTargetConfigsJson(draft), cleanTag)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { tagId ->
                        updateState {
                            it.copy(
                                newTagName = "",
                                statusMessage =
                                    "Created approved Paperless tag '$cleanTag' (id=$tagId).",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        setStatus("Tag creation failed: ${err.message}", isError = true)
                    }
            }
        }
    }

    fun executeVaultSearch(query: String) {
        val trimmed = query.trim()
        if (trimmed.isEmpty()) {
            updateState { it.copy(searchHits = emptyList()) }
            return
        }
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
                                    "Found ${hits.size} vault match(es) for '$trimmed'.",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                searchBusy = false,
                                statusMessage = "Vault search failed: ${err.message}",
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
                        setStatus("Outbox refresh failed: ${err.message}", isError = true)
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
                if (draft.baseUrl.isNotBlank() || draft.repoUrl.isNotBlank()) {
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
                                    "Flush complete: ${summary.succeededCount} succeeded, ${summary.deferredCount} deferred, ${summary.failedCount} failed.",
                                isErrorStatus = summary.failedCount > 0u,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                outboxBusy = false,
                                statusMessage = "Outbox flush failed: ${err.message}",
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

    private fun cancelLegacyPlaceholderJobsBestEffort() {
        try {
            val cancelled = macrodocControlCancelLegacyPlaceholderOutboxJobs(paths.outboxRoot)
            if (cancelled > 0u) {
                Log.i(TAG, "Cancelled $cancelled legacy placeholder outbox job(s).")
            }
        } catch (err: Throwable) {
            Log.w(TAG, "Legacy placeholder outbox cleanup skipped: ${err.message}")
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
