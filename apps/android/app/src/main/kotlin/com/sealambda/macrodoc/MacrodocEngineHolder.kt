// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import java.util.concurrent.atomic.AtomicLong

/**
 * Process-lifetime native engine. It is never destroyed: Activity recreation and in-flight IO
 * coroutines must not see a freed handle or lose the pages held by the engine's capture batch.
 */
object MacrodocEngineHolder {
    private var enginePtr: Long = 0L

    /**
     * Process-wide like the engine, so a recreated Activity never reuses a batch id that still
     * holds pages.
     */
    val batchSessionCounter = AtomicLong(1L)

    /** Returns the engine handle, creating it on first use; 0 when native creation failed. */
    @Synchronized
    fun get(spoolRoot: String): Long {
        if (enginePtr == 0L) {
            enginePtr = NativeFrameBridge.createEngine(spoolRoot)
        }
        return enginePtr
    }
}
