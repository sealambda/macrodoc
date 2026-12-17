// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.app.Application
import androidx.work.Configuration

/**
 * Configures a dedicated WorkManager JobScheduler ID range disjoint from
 * [com.sealambda.macrodoc.sync.MacrodocSyncWorker]'s direct UIDT JobScheduler ID (`0x4D44_5549`).
 */
class MacrodocApplication : Application(), Configuration.Provider {
    override val workManagerConfiguration: Configuration
        get() =
            Configuration.Builder()
                .setJobSchedulerJobIdRange(WORK_MANAGER_MIN_JOB_ID, WORK_MANAGER_MAX_JOB_ID)
                .build()

    private companion object {
        const val WORK_MANAGER_MIN_JOB_ID = 1_000
        const val WORK_MANAGER_MAX_JOB_ID = 100_000
    }
}
