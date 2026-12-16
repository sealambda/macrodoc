// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.sync

import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.ComponentName
import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.PersistableBundle
import androidx.work.BackoffPolicy
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import java.io.File
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiFlushSummary
import uniffi.macrodoc_ffi.FfiNetworkPolicy
import uniffi.macrodoc_ffi.macrodocControlEvaluateSyncNetworkPolicy
import uniffi.macrodoc_ffi.macrodocControlFlushOutbox
import uniffi.macrodoc_ffi.macrodocControlListOutboxJobs

/**
 * WorkManager + Android 17 UIDT (JobScheduler setUserInitiated) outbox flush worker:
 * - Jobs <= 5 MiB permit NetworkType.CONNECTED (Wi-Fi + Cellular immediate flush via WorkManager).
 * - Jobs > 5 MiB user-initiated require NetworkType.UNMETERED via JobScheduler UIDT (even beneath
 *   tun0 VPN).
 * - Runs completely in-process via Rust macrodocControlFlushOutbox (rustls); zero
 *   foregroundServiceType="dataSync".
 */
class MacrodocSyncWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    override suspend fun doWork(): Result {
        val vaultRoot =
            inputData.getString(KEY_VAULT_ROOT)
                ?: File(applicationContext.filesDir, "vault").absolutePath
        val outboxRoot =
            inputData.getString(KEY_OUTBOX_ROOT)
                ?: File(applicationContext.filesDir, "outbox_spool").absolutePath
        val payloadBytes = inputData.getLong(KEY_PAYLOAD_BYTES, 0L).coerceAtLeast(0L).toULong()

        val tun0Active = isTun0VpnActive(applicationContext)
        val policy = macrodocControlEvaluateSyncNetworkPolicy(payloadBytes, tun0Active)

        if (policy.requiresUnmeteredWifi && !isUnmeteredNetworkActive(applicationContext)) {
            return retryOrFail()
        }

        val summary =
            runCatching {
                    executeOutboxFlush(
                        context = applicationContext,
                        vaultRoot = vaultRoot,
                        outboxRoot = outboxRoot,
                    )
                }
                .getOrElse {
                    return retryOrFail()
                }

        return if (summary.deferredCount > 0u) {
            retryOrFail()
        } else {
            Result.success()
        }
    }

    private fun retryOrFail(): Result =
        if (runAttemptCount >= MAX_ATTEMPTS) Result.failure() else Result.retry()

    companion object {
        private const val MAX_ATTEMPTS = 5
        const val KEY_VAULT_ROOT = "vault_root"
        const val KEY_OUTBOX_ROOT = "outbox_root"
        const val KEY_PAYLOAD_BYTES = "payload_bytes"
        const val KEY_USER_INITIATED = "user_initiated"
        const val FIVE_MIB_BYTES: Long = 5L * 1024L * 1024L
        private const val UNIQUE_OUTBOX_WORK = "com.sealambda.macrodoc.outbox_flush"
        private const val UIDT_JOB_ID = 0x4D44_5549 // "MDUI"

        suspend fun executeOutboxFlush(
            context: Context,
            vaultRoot: String,
            outboxRoot: String,
        ): FfiFlushSummary =
            withContext(Dispatchers.IO) {
                val keystore = StrongBoxKeystoreBridge(context)
                keystore.ensureAndOpenOutbox(outboxRoot)

                val pendingJobs = macrodocControlListOutboxJobs(outboxRoot)
                if (pendingJobs.isEmpty()) {
                    return@withContext FfiFlushSummary(
                        attemptedCount = 0u,
                        succeededCount = 0u,
                        deferredCount = 0u,
                        failedCount = 0u,
                    )
                }

                val targetConfigsJson = keystore.loadSealedTargetConfigsJson() ?: "[]"
                // Any active network counts: LAN-only and Tailscale targets have no validated
                // internet.
                val connected =
                    context.getSystemService(ConnectivityManager::class.java)?.activeNetwork != null
                val unmetered = isUnmeteredNetworkActive(context)
                val tun0 = isTun0VpnActive(context)
                macrodocControlFlushOutbox(
                    vaultRoot = vaultRoot,
                    outboxRoot = outboxRoot,
                    targetConfigsJson = targetConfigsJson,
                    connected = connected,
                    unmeteredWifi = unmetered,
                    isTun0Vpn = tun0,
                )
            }

        fun evaluatePolicy(
            context: Context,
            payloadBytes: Long,
        ): FfiNetworkPolicy {
            val tun0 = isTun0VpnActive(context)
            return macrodocControlEvaluateSyncNetworkPolicy(
                payloadBytes = payloadBytes.coerceAtLeast(0L).toULong(),
                isTun0Vpn = tun0,
            )
        }

        fun isTun0VpnActive(context: Context): Boolean {
            val cm = context.getSystemService(ConnectivityManager::class.java) ?: return false
            val active = cm.activeNetwork ?: return false
            val caps = cm.getNetworkCapabilities(active) ?: return false
            val link = cm.getLinkProperties(active)
            val ifName = link?.interfaceName ?: ""
            return caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) || ifName.startsWith("tun0")
        }

        fun isUnmeteredNetworkActive(context: Context): Boolean {
            val cm = context.getSystemService(ConnectivityManager::class.java) ?: return false
            val active = cm.activeNetwork ?: return false
            val caps = cm.getNetworkCapabilities(active) ?: return false
            return caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) &&
                !cm.isActiveNetworkMetered
        }

        fun enqueueOutboxFlush(
            context: Context,
            vaultRoot: String,
            outboxRoot: String,
            payloadBytes: Long,
            userInitiated: Boolean = true,
        ) {
            val safeBytes = payloadBytes.coerceAtLeast(1024L)
            val policy = evaluatePolicy(context, safeBytes)

            if (userInitiated && (safeBytes > FIVE_MIB_BYTES || policy.requiresUnmeteredWifi)) {
                // Large (> 5 MiB) user-initiated unmetered transfers use Android 14-17 JobScheduler
                // UIDT.
                val scheduler = context.getSystemService(JobScheduler::class.java)
                if (scheduler != null) {
                    val extras =
                        PersistableBundle().apply {
                            putString(KEY_VAULT_ROOT, vaultRoot)
                            putString(KEY_OUTBOX_ROOT, outboxRoot)
                            putLong(KEY_PAYLOAD_BYTES, safeBytes)
                        }
                    val jobInfo =
                        JobInfo.Builder(
                                UIDT_JOB_ID,
                                ComponentName(context, MacrodocUidtSyncJobService::class.java),
                            )
                            .setUserInitiated(true)
                            .setRequiredNetworkType(JobInfo.NETWORK_TYPE_UNMETERED)
                            .setEstimatedNetworkBytes(0L, safeBytes)
                            .setExtras(extras)
                            .build()
                    val scheduled = scheduler.schedule(jobInfo)
                    if (scheduled == JobScheduler.RESULT_SUCCESS) {
                        return
                    }
                }
            }

            val networkType =
                if (policy.requiresUnmeteredWifi) {
                    NetworkType.UNMETERED
                } else {
                    NetworkType.CONNECTED
                }

            val constraints =
                Constraints.Builder()
                    .setRequiredNetworkType(networkType)
                    .setRequiresBatteryNotLow(policy.requiresUnmeteredWifi)
                    .build()

            val request =
                OneTimeWorkRequestBuilder<MacrodocSyncWorker>()
                    .setConstraints(constraints)
                    .setInputData(
                        workDataOf(
                            KEY_VAULT_ROOT to vaultRoot,
                            KEY_OUTBOX_ROOT to outboxRoot,
                            KEY_PAYLOAD_BYTES to safeBytes,
                            KEY_USER_INITIATED to userInitiated,
                        )
                    )
                    .setBackoffCriteria(BackoffPolicy.EXPONENTIAL, 15, TimeUnit.SECONDS)
                    .build()

            WorkManager.getInstance(context)
                .enqueueUniqueWork(
                    UNIQUE_OUTBOX_WORK,
                    ExistingWorkPolicy.APPEND_OR_REPLACE,
                    request,
                )
        }
    }
}
