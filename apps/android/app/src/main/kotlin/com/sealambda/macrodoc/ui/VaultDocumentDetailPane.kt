// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import android.graphics.Bitmap
import android.graphics.Color as AndroidColor
import android.graphics.pdf.PdfRenderer
import android.os.ParcelFileDescriptor
import android.util.Log
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.FilterChip
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.graphics.createBitmap
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiDocumentDetail

private const val TAG = "VaultDocumentDetailPane"
private const val MAX_RENDER_WIDTH_PX = 1080
private const val LAZY_PREVIEW_MAX_EDGE_PX = 240

private enum class DetailTab {
    DOCUMENT,
    INSPECTOR,
}

@Composable
fun VaultDocumentDetailPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    vaultActions: VaultSyncActions,
    curationActions: VaultCurationActions,
) {
    val detail = uiState.selectedDocumentDetail
    var activeTab by remember(uiState.selectedDocId) { mutableStateOf(DetailTab.DOCUMENT) }
    var showPreShareSheet by remember(uiState.selectedDocId) { mutableStateOf(false) }

    Column(
        modifier = modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        DetailTopBar(
            title = detail?.title ?: "Loading Document...",
            canShare = detail != null && detail.localPdfResident && uiState.vaultUnlocked,
            onBack = curationActions.onCloseDocument,
            onShareClick = { showPreShareSheet = true },
        )

        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            FilterChip(
                selected = activeTab == DetailTab.DOCUMENT,
                onClick = { activeTab = DetailTab.DOCUMENT },
                label = { Text("Document") },
            )
            FilterChip(
                selected = activeTab == DetailTab.INSPECTOR,
                onClick = { activeTab = DetailTab.INSPECTOR },
                label = {
                    val fieldCount = detail?.fields?.size ?: 0
                    Text(if (fieldCount > 0) "Inspector ($fieldCount)" else "Inspector")
                },
            )
        }

        if (uiState.detailBusy) {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
        }

        if (detail == null) {
            Box(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                contentAlignment = Alignment.Center,
            ) {
                Text("Loading encrypted document...", style = MaterialTheme.typography.bodyMedium)
            }
        } else if (activeTab == DetailTab.DOCUMENT) {
            SealedMemfdPdfViewer(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                detail = detail,
                vaultUnlocked = uiState.vaultUnlocked,
                curationActions = curationActions,
            )
        } else {
            VaultInspectorTab(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                detail = detail,
                targetDraft = uiState.targetDraft,
                busy = uiState.detailBusy,
                onUpdateMetadata = { req ->
                    curationActions.onUpdateDocumentMetadata(detail.docId, req)
                },
                onReviewField = { fieldId, action ->
                    curationActions.onReviewExtractedField(detail.docId, fieldId, action)
                },
                onCopySensitiveValue = vaultActions.onCopySensitiveValue,
                onEnqueueSync = { curationActions.onEnqueueDocumentSync(detail.docId) },
                onDeleteDocument = { curationActions.onDeleteDocument(detail.docId) },
            )
        }
    }

    if (showPreShareSheet && detail != null) {
        VaultPreShareSheet(
            detail = detail,
            onShareCleanPdf = { strip -> curationActions.onShareDocumentClean(detail, strip) },
            onSaveCopySaf = { strip -> curationActions.onSaveDocumentCopySaf(detail, strip) },
            onDismiss = { showPreShareSheet = false },
        )
    }
}

@Composable
private fun DetailTopBar(
    title: String,
    canShare: Boolean,
    onBack: () -> Unit,
    onShareClick: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OutlinedButton(onClick = onBack) { Text("Back") }
        Text(
            text = title,
            modifier = Modifier.weight(1f),
            style = MaterialTheme.typography.titleMedium,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Button(onClick = onShareClick, enabled = canShare) { Text("Share") }
    }
}

@Composable
private fun SealedMemfdPdfViewer(
    modifier: Modifier,
    detail: FfiDocumentDetail,
    vaultUnlocked: Boolean,
    curationActions: VaultCurationActions,
) {
    if (!detail.localPdfResident) {
        Box(modifier = modifier, contentAlignment = Alignment.Center) {
            Text(
                "PDF payload is evicted from local cache.",
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        return
    }

    val (activeSession, loadError) =
        rememberSealedPdfSession(
            docId = detail.docId,
            vaultUnlocked = vaultUnlocked,
            openParcelFd = curationActions.onOpenVaultPdfParcelFd,
        )

    LazyPreviewBackfillEffect(
        session = activeSession,
        detail = detail,
        onStorePreview = curationActions.onStorePagePreviewRgba8,
    )

    when {
        loadError != null -> {
            Box(modifier = modifier, contentAlignment = Alignment.Center) {
                Text(
                    text = "PDF render error: $loadError",
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
        activeSession == null -> {
            Box(modifier = modifier, contentAlignment = Alignment.Center) {
                Text("Opening sealed RAM PDF...", style = MaterialTheme.typography.bodyMedium)
            }
        }
        else -> {
            LazyColumn(
                modifier = modifier,
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                items(count = activeSession.pageCount, key = { idx -> "${detail.docId}_p$idx" }) {
                    pageIdx ->
                    RenderedPdfPageCard(session = activeSession, pageIndex = pageIdx)
                }
            }
        }
    }
}

@Composable
private fun rememberSealedPdfSession(
    docId: String,
    vaultUnlocked: Boolean,
    openParcelFd: (String) -> ParcelFileDescriptor?,
): Pair<PdfMemfdSession?, String?> {
    val lifecycleOwner = LocalLifecycleOwner.current
    var lifecycleStarted by remember {
        mutableStateOf(lifecycleOwner.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED))
    }
    var sessionEpoch by remember { mutableIntStateOf(0) }
    val sessionRef = remember { AtomicReference<PdfMemfdSession?>(null) }
    var activeSession by remember { mutableStateOf<PdfMemfdSession?>(null) }
    var loadError by remember(docId) { mutableStateOf<String?>(null) }

    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_STOP) {
                lifecycleStarted = false
                sessionRef.getAndSet(null)?.close()
                activeSession = null
            } else if (event == Lifecycle.Event.ON_START) {
                lifecycleStarted = true
                sessionEpoch++
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            sessionRef.getAndSet(null)?.close()
            activeSession = null
        }
    }

    val disposedFlag = remember(docId, vaultUnlocked, sessionEpoch) { AtomicBoolean(false) }

    DisposableEffect(docId, vaultUnlocked, sessionEpoch) {
        onDispose {
            disposedFlag.set(true)
            sessionRef.getAndSet(null)?.close()
            activeSession = null
        }
    }

    LaunchedEffect(docId, vaultUnlocked, lifecycleStarted, sessionEpoch) {
        sessionRef.getAndSet(null)?.close()
        activeSession = null
        loadError = null
        if (!vaultUnlocked || !lifecycleStarted) return@LaunchedEffect

        val openRes = openPdfMemfdSessionOnIo(docId, openParcelFd)
        openRes
            .onSuccess { created ->
                if (disposedFlag.get() || !vaultUnlocked || !lifecycleStarted) {
                    created.close()
                } else {
                    sessionRef.getAndSet(created)?.close()
                    activeSession = created
                }
            }
            .onFailure { err -> loadError = err.message ?: err.javaClass.simpleName }
    }
    return activeSession to loadError
}

@Composable
private fun LazyPreviewBackfillEffect(
    session: PdfMemfdSession?,
    detail: FfiDocumentDetail,
    onStorePreview:
        suspend (docId: String, pageNum: Int, rgba: ByteArray, width: Int, height: Int) -> Unit,
) {
    LaunchedEffect(session, detail.pagePreviewAvailable.firstOrNull()) {
        if (session == null || detail.pagePreviewAvailable.firstOrNull() != false) {
            return@LaunchedEffect
        }
        val rendered =
            withContext(Dispatchers.IO) {
                session.renderThumbnailRgba8(pageIndex = 0, maxEdgePx = LAZY_PREVIEW_MAX_EDGE_PX)
            }
        if (rendered != null) {
            val (rgba, w, h) = rendered
            onStorePreview(detail.docId, 1, rgba, w, h)
        }
    }
}

private suspend fun openPdfMemfdSessionOnIo(
    docId: String,
    openParcelFd: (String) -> ParcelFileDescriptor?,
): Result<PdfMemfdSession> =
    withContext(Dispatchers.IO) {
        runCatching {
            val pfd = openParcelFd(docId) ?: error("Unable to open sealed memfd for PDF.")
            try {
                PdfMemfdSession(pfd, PdfRenderer(pfd))
            } catch (err: Throwable) {
                closeQuietly("memfd pfd") { pfd.close() }
                throw err
            }
        }
    }

@Composable
private fun RenderedPdfPageCard(
    session: PdfMemfdSession,
    pageIndex: Int,
) {
    var bitmap by remember(session, pageIndex) { mutableStateOf<Bitmap?>(null) }

    LaunchedEffect(session, pageIndex) {
        bitmap =
            withContext(Dispatchers.IO) {
                session.renderPageBitmap(pageIndex, MAX_RENDER_WIDTH_PX)
            }
    }

    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(12.dp),
    ) {
        Column(
            modifier = Modifier.padding(8.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(
                text = "Page ${pageIndex + 1} / ${session.pageCount}",
                style = MaterialTheme.typography.labelSmall,
            )
            Box(
                modifier =
                    Modifier.fillMaxWidth()
                        .heightIn(min = 240.dp)
                        .clip(RoundedCornerShape(8.dp))
                        .background(Color.White),
                contentAlignment = Alignment.Center,
            ) {
                val bmp = bitmap
                if (bmp != null) {
                    Image(
                        bitmap = bmp.asImageBitmap(),
                        contentDescription = "Document page ${pageIndex + 1}",
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.FillWidth,
                    )
                } else {
                    Text(
                        text = "Rendering page ${pageIndex + 1}...",
                        color = Color.DarkGray,
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
            }
        }
    }
}

private class PdfMemfdSession(
    private val pfd: ParcelFileDescriptor,
    private val renderer: PdfRenderer,
) {
    private val lock = Any()

    @Volatile private var closed: Boolean = false
    val pageCount: Int = renderer.pageCount

    fun renderPageBitmap(pageIndex: Int, maxWidthPx: Int): Bitmap? {
        synchronized(lock) {
            if (closed || pageIndex < 0 || pageIndex >= pageCount) return null
            renderer.openPage(pageIndex).use { page ->
                val (w, h) = computePageRenderDims(page.width, page.height, maxWidthPx)
                val bitmap = createBitmap(w, h)
                bitmap.eraseColor(AndroidColor.WHITE)
                page.render(bitmap, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                return bitmap
            }
        }
    }

    fun renderThumbnailRgba8(pageIndex: Int, maxEdgePx: Int): Triple<ByteArray, Int, Int>? {
        synchronized(lock) {
            if (closed || pageIndex < 0 || pageIndex >= pageCount) return null
            renderer.openPage(pageIndex).use { page ->
                val (w, h) = computeThumbnailDims(page.width, page.height, maxEdgePx)
                val bitmap = createBitmap(w, h)
                try {
                    bitmap.eraseColor(AndroidColor.WHITE)
                    page.render(bitmap, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY)
                    val rgba = ByteArray(w * h * 4)
                    bitmap.copyPixelsToBuffer(ByteBuffer.wrap(rgba))
                    return Triple(rgba, w, h)
                } finally {
                    bitmap.recycle()
                }
            }
        }
    }

    fun close() {
        synchronized(lock) {
            if (closed) return
            closed = true
            closeQuietly("PdfRenderer") { renderer.close() }
            closeQuietly("memfd pfd") { pfd.close() }
        }
    }
}

private fun closeQuietly(label: String, action: () -> Unit) {
    try {
        action()
    } catch (err: Throwable) {
        Log.w(TAG, "Close $label warning: ${err.message}")
    }
}

private fun computePageRenderDims(pageW: Int, pageH: Int, maxWidthPx: Int): Pair<Int, Int> {
    val safeW = pageW.coerceAtLeast(1)
    val safeH = pageH.coerceAtLeast(1)
    val scale = maxWidthPx.toDouble() / safeW.toDouble()
    val w = maxWidthPx.coerceAtLeast(1)
    val h = (safeH * scale).toInt().coerceIn(1, maxWidthPx * 4)
    return w to h
}

private fun computeThumbnailDims(pageW: Int, pageH: Int, maxEdgePx: Int): Pair<Int, Int> {
    val safeW = pageW.coerceAtLeast(1)
    val safeH = pageH.coerceAtLeast(1)
    val longEdge = maxOf(safeW, safeH)
    if (longEdge <= maxEdgePx) return safeW to safeH
    val scale = maxEdgePx.toDouble() / longEdge.toDouble()
    val w = (safeW * scale).toInt().coerceAtLeast(1)
    val h = (safeH * scale).toInt().coerceAtLeast(1)
    return w to h
}
