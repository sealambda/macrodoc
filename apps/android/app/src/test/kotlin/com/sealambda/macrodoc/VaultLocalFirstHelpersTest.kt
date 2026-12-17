// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import com.sealambda.macrodoc.ui.SyncTargetDraft
import java.util.Locale
import uniffi.macrodoc_ffi.FfiSyncTargetKind

class VaultLocalFirstHelpersTest {
    private fun assertEquals(expected: Any?, actual: Any?, label: String) {
        if (expected != actual) {
            throw AssertionError("$label: expected <$expected>, actual <$actual>")
        }
    }

    @MacrodocTest
    fun syncTargetIsNullByDefaultForLocalFirstSave() {
        val defaultDraft = SyncTargetDraft()
        assertEquals(null, resolveConfiguredSyncTarget(defaultDraft), "blank URL -> local-first")

        val paperlessDraft =
            defaultDraft.copy(
                targetId = "home-paperless",
                kind = FfiSyncTargetKind.PAPERLESS_NGX,
                baseUrl = "https://paperless.home.arpa",
            )
        val resolvedPaperless = resolveConfiguredSyncTarget(paperlessDraft)
        assertEquals("home-paperless", resolvedPaperless?.targetId, "configured Paperless ID")
        assertEquals(
            FfiSyncTargetKind.PAPERLESS_NGX,
            resolvedPaperless?.targetKind,
            "configured Paperless kind",
        )

        val gitDraft =
            defaultDraft.copy(
                targetId = "home-git",
                kind = FfiSyncTargetKind.GIT_INBOX,
                repoUrl = "https://git.home.arpa/inbox.git",
            )
        val resolvedGit = resolveConfiguredSyncTarget(gitDraft)
        assertEquals("home-git", resolvedGit?.targetId, "configured Git ID")
        assertEquals(FfiSyncTargetKind.GIT_INBOX, resolvedGit?.targetKind, "configured Git kind")
    }

    @MacrodocTest
    fun placeholderCleanupSparesConfiguredTargetWithDefaultId() {
        val blank = SyncTargetDraft()
        val configured = blank.copy(baseUrl = "https://paperless.home.arpa")
        assertEquals("paperless-default", configured.targetId, "default target ID")
        assertEquals(false, mayCancelPlaceholderJobs(true, configured), "configured target")
        assertEquals(false, mayCancelPlaceholderJobs(true, null), "unreadable config")
        assertEquals(true, mayCancelPlaceholderJobs(true, blank), "config without endpoint")
        assertEquals(true, mayCancelPlaceholderJobs(false, null), "no config")
    }

    @MacrodocTest
    fun localeCurrencyAndDmyHintsResolveSafely() {
        val us = resolveLocaleDateCurrencyHints(Locale.US)
        assertEquals("USD", us.currencyCode, "US currency")
        assertEquals(false, us.hintDmy, "US MDY")

        val uk = resolveLocaleDateCurrencyHints(Locale.UK)
        assertEquals("GBP", uk.currencyCode, "UK currency")
        assertEquals(true, uk.hintDmy, "UK DMY")

        assertEquals(true, detectDmyFromDatePattern("dd/MM/yyyy"), "EU slash DMY")
        assertEquals(false, detectDmyFromDatePattern("M/d/yy"), "US slash MDY")
        assertEquals(true, detectDmyFromDatePattern("'Month' d.M.y"), "quoted literal ignored")
    }
}
