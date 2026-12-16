// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.sync

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.job.JobParameters
import android.app.job.JobService
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/**
 * Android 14-17 User-Initiated Data Transfer (UIDT) JobService for > 5 MiB unmetered outbox sync.
 * Runs in-process via Rust rustls AFU outbox engine without foregroundServiceType="dataSync".
 */
class MacrodocUidtSyncJobService : JobService() {
    private companion object {
        const val CHANNEL_ID = "com.sealambda.macrodoc.outbox_sync"
        const val NOTIFICATION_ID = 0x4D44_5550
    }

    private val serviceScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var activeJob: Job? = null

    override fun onStartJob(params: JobParameters): Boolean {
        val vaultRoot =
            params.extras.getString(MacrodocSyncWorker.KEY_VAULT_ROOT)
                ?: File(applicationContext.filesDir, "vault").absolutePath
        val outboxRoot =
            params.extras.getString(MacrodocSyncWorker.KEY_OUTBOX_ROOT)
                ?: File(applicationContext.filesDir, "outbox_spool").absolutePath

        // User-initiated data transfer jobs must post a notification before the job runs.
        getSystemService(NotificationManager::class.java)
            .createNotificationChannel(
                NotificationChannel(CHANNEL_ID, "Outbox sync", NotificationManager.IMPORTANCE_LOW)
            )
        val notification =
            Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(android.R.drawable.stat_sys_upload)
                .setContentTitle("Macrodoc")
                .setContentText("Uploading scans")
                .setOngoing(true)
                .build()
        setNotification(
            params,
            NOTIFICATION_ID,
            notification,
            JobService.JOB_END_NOTIFICATION_POLICY_REMOVE,
        )

        activeJob = serviceScope.launch {
            val outcome = runCatching {
                MacrodocSyncWorker.executeOutboxFlush(
                    context = applicationContext,
                    vaultRoot = vaultRoot,
                    outboxRoot = outboxRoot,
                )
            }
            val needsReschedule =
                outcome.fold(
                    onSuccess = { summary -> summary.deferredCount > 0u },
                    onFailure = { true },
                )
            jobFinished(params, needsReschedule)
        }
        return true
    }

    override fun onStopJob(params: JobParameters): Boolean {
        activeJob?.cancel()
        activeJob = null
        return true
    }
}
