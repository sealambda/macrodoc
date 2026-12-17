// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import com.sealambda.macrodoc.ui.ScannerUiState
import com.sealambda.macrodoc.ui.SyncTargetDraft
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.file.Files
import java.util.Locale
import uniffi.macrodoc_ffi.FfiDocumentOrigin
import uniffi.macrodoc_ffi.FfiSyncTargetKind

class VaultLocalFirstHelpersTest {
    private fun assertEquals(expected: Any?, actual: Any?, label: String) {
        if (expected != actual) {
            throw AssertionError("$label: expected <$expected>, actual <$actual>")
        }
    }

    private fun assertTrue(condition: Boolean, label: String) {
        if (!condition) {
            throw AssertionError("Assertion failed: $label")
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
    fun lateDecryptedResultIsDroppedAfterLock() {
        val busy = ScannerUiState(vaultUnlocked = true, galleryBusy = true, detailBusy = true)
        val load = { st: ScannerUiState -> st.copy(vaultTags = listOf("tax")) }
        assertEquals(listOf("tax"), busy.withDecrypted(load).vaultTags, "unlocked")
        val locked = busy.copy(vaultUnlocked = false).withDecrypted(load)
        assertEquals(emptyList<String>(), locked.vaultTags, "locked")
        assertEquals(false, locked.galleryBusy || locked.detailBusy, "busy flags")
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

    @MacrodocTest
    fun effectiveScrubModeProtectsImportedPdfsAndDefaultsCleanForScans() {
        assertEquals(
            NativeFrameBridge.SCRUB_MODE_CLEAN_SHARE_2U,
            resolveEffectiveScrubMode(FfiDocumentOrigin.SCAN, stripMetadataEnabled = true),
            "scan default ON -> 2u scrub",
        )
        assertEquals(
            NativeFrameBridge.SCRUB_MODE_ORIGINAL,
            resolveEffectiveScrubMode(FfiDocumentOrigin.SCAN, stripMetadataEnabled = false),
            "scan opt-out -> verbatim",
        )
        assertEquals(
            NativeFrameBridge.SCRUB_MODE_CLEAN_SHARE_2U,
            resolveEffectiveScrubMode(FfiDocumentOrigin.IMPORT_IMAGE, stripMetadataEnabled = true),
            "imported image default ON -> 2u scrub",
        )
        assertEquals(
            NativeFrameBridge.SCRUB_MODE_ORIGINAL,
            resolveEffectiveScrubMode(FfiDocumentOrigin.IMPORT_PDF, stripMetadataEnabled = true),
            "imported PDF always unmodified",
        )
    }

    @MacrodocTest
    fun shareFilenameSanitizerPreventsTraversalAndEnforcesPdfSuffix() {
        assertEquals(
            "2026-12-16_Invoice.pdf",
            sanitizeShareFilename("2026-12-16_Invoice.pdf"),
            "valid filename preserved",
        )
        assertEquals(
            "secret.pdf",
            sanitizeShareFilename("../../etc/secret"),
            "path traversal stripped",
        )
        assertEquals("Document.pdf", sanitizeShareFilename("   "), "blank fallback")
    }

    @MacrodocTest
    fun mdocImg1EncodingAndDownscaleRespectBounds() {
        val (w, h) = computeScaledEdgeDimensions(4096, 3072, maxEdgePx = 2048)
        assertEquals(2048, w, "long edge clamped to 2048")
        assertEquals(1536, h, "aspect preserved")

        val header = encodeMdocImg1Header(32, 24)
        assertEquals(16, header.size, "MDOCIMG1 header length")
        assertEquals("MDOCIMG1", String(header, 0, 8, Charsets.US_ASCII), "magic bytes")
        val bb = ByteBuffer.wrap(header, 8, 8).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(32, bb.int, "width LE u32")
        assertEquals(24, bb.int, "height LE u32")

        val rgba = byteArrayOf(10, 20, 30, -1, 40, 50, 60, 127)
        val rgb = rgba8ToRgb8(rgba, pixelCount = 2)
        assertEquals(6, rgb.size, "RGB8 length")
        assertEquals(10.toByte(), rgb[0], "p0 R")
        assertEquals(20.toByte(), rgb[1], "p0 G")
        assertEquals(30.toByte(), rgb[2], "p0 B")
        assertEquals(40.toByte(), rgb[3], "p1 R")
        assertEquals(50.toByte(), rgb[4], "p1 G")
        assertEquals(60.toByte(), rgb[5], "p1 B")
    }

    @MacrodocTest
    fun sweepCleanShareCacheWipesCleanShareAndLegacyVaultExport() {
        val tmpRoot = Files.createTempDirectory("macrodoc-share-sweep").toFile()
        try {
            val cleanFile = buildCleanShareTempFile(tmpRoot, "2026-12-16_Receipt.pdf")
            cleanFile.writeBytes(byteArrayOf(0x25, 0x50, 0x44, 0x46))
            val legacyDir = File(tmpRoot, "vault_export").apply { mkdirs() }
            val legacyFile = File(legacyDir, "old.pdf").apply { writeBytes(byteArrayOf(1, 2, 3)) }
            assertTrue(cleanFile.isFile, "clean_share file created")
            assertTrue(legacyFile.isFile, "legacy vault_export file created")

            sweepCleanShareCache(tmpRoot)
            assertTrue(!File(tmpRoot, "clean_share").exists(), "clean_share removed")
            assertTrue(!legacyDir.exists(), "legacy vault_export removed")
        } finally {
            tmpRoot.deleteRecursively()
        }
    }
}
