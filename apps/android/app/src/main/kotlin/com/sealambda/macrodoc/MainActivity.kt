// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.Manifest
import android.app.ActivityManager
import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.lifecycleScope
import com.sealambda.macrodoc.camera.PixelCameraController
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.sync.MacrodocSyncWorker
import com.sealambda.macrodoc.ui.ModelPackActions
import com.sealambda.macrodoc.ui.ScannerCaptureActions
import com.sealambda.macrodoc.ui.ScannerScreen
import com.sealambda.macrodoc.ui.ScannerUiState
import com.sealambda.macrodoc.ui.VaultCurationActions
import com.sealambda.macrodoc.ui.VaultSyncActions
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import uniffi.macrodoc_ffi.macrodocControlSetModelsRoot

/**
 * Pixel Android 17 (API 37) MainActivity:
 * - Unconditional setRecentsScreenshotEnabled(false) + FLAG_SECURE on credential/recovery screens.
 * - 0 s immediate K_vault lock on screen lock + 15 s grace on unlocked app-switch + clean_share
 *   sweep.
 * - Local-first Camera2 HardwareBuffer capture, Hold-to-Compare, image/PDF import, Compose M3
 *   Document Gallery, sealed-memfd PdfRenderer viewer, and default-ON clean share / direct-FD SAF.
 */
class MainActivity : ComponentActivity() {
    companion object {
        private const val TAG = "MainActivity"
        const val UNLOCKED_APP_SWITCH_GRACE_MS: Long = 15_000L
        const val SENSITIVE_CLIPBOARD_TTL_MS: Long = 60_000L
    }

    private val cameraPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                cameraController.openCameraIfReady()
            } else {
                setStatus(
                    "Camera permission denied; grant camera access to capture documents.",
                    isError = true,
                )
            }
        }

    private val notificationsPermissionLauncher =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { _ -> }

    private val createBackupDocumentLauncher =
        registerForActivityResult(
            ActivityResultContracts.CreateDocument("application/octet-stream")
        ) { uri ->
            backupCoordinator.finishRecoveryBackupExport(uri)
        }

    private val openBackupDocumentLauncher =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            backupCoordinator.finishRecoveryBackupRestore(uri)
        }

    private val createExportPdfLauncher =
        registerForActivityResult(ActivityResultContracts.CreateDocument("application/pdf")) { uri
            ->
            shareCoordinator.finishSafPdfExport(uri)
        }

    private val importDocumentOrImageLauncher =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) {
                pdfIngressHandler.importPickedUri(
                    uri = uri,
                    enginePtr = enginePtr,
                    batchSessionId = batchCoordinator.currentSessionId(),
                    onImageIngested = batchCoordinator::handleImportedImagePage,
                    onGalleryChanged = {
                        curationCoordinator.refreshGallery(resetPagination = true)
                    },
                )
            }
        }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var enginePtr: Long = 0L
    private lateinit var paths: AppStoragePaths
    private lateinit var cameraController: PixelCameraController
    private lateinit var strongBoxBridge: StrongBoxKeystoreBridge
    private lateinit var batchCoordinator: BatchCaptureCoordinator
    private lateinit var vaultCoordinator: VaultSessionCoordinator
    private lateinit var curationCoordinator: VaultCurationCoordinator
    private lateinit var shareCoordinator: VaultShareCoordinator
    private lateinit var backupCoordinator: VaultBackupCoordinator
    private lateinit var packCoordinator: ModelPackCoordinator
    private lateinit var pdfIngressHandler: PdfShareIngressHandler

    private var uiState by mutableStateOf(ScannerUiState())
    private var credentialScreenVisible: Boolean = false
    private var unlockedBackgroundedAtMs: Long = 0L

    private val delayedGraceLockRunnable = Runnable {
        vaultCoordinator.lockVaultImmediately("15s unlocked app-switch grace expired")
    }

    private val clearSensitiveClipboardRunnable = Runnable {
        getSystemService(ClipboardManager::class.java)?.clearPrimaryClip()
    }

    private val screenLockReceiver =
        object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                if (intent?.action == Intent.ACTION_SCREEN_OFF) {
                    mainHandler.removeCallbacks(delayedGraceLockRunnable)
                    vaultCoordinator.lockVaultImmediately("screen lock")
                }
            }
        }

    private val thermalListener = PowerManager.OnThermalStatusChangedListener { status ->
        reportSystemPressure(status)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        setRecentsScreenshotEnabled(false)
        sweepCleanShareCache(cacheDir)

        initializeRuntimeAndCoordinators()
        registerSystemCallbacks()
        handleIncomingIntent(intent)

        val captureActions = buildCaptureActions()
        val vaultActions = buildVaultSyncActions()
        val curationActions = buildVaultCurationActions()
        val packActions = buildModelPackActions()
        setContent {
            ScannerScreen(
                uiState = uiState,
                captureActions = captureActions,
                vaultActions = vaultActions,
                curationActions = curationActions,
                packActions = packActions,
                onConsumeRouteRequest = { uiState = uiState.copy(navigateToRouteRequest = null) },
                onDismissStatus = {
                    uiState = uiState.copy(statusMessage = null, isErrorStatus = false)
                },
                onCredentialScreenActive = { active ->
                    credentialScreenVisible = active
                    if (!active) {
                        uiState = uiState.copy(recoveryKeyHex = null)
                    }
                    applyScreenShieldFlag()
                },
            )
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIncomingIntent(intent)
    }

    override fun onStart() {
        super.onStart()
        mainHandler.removeCallbacks(delayedGraceLockRunnable)
        val keyguard = getSystemService(KeyguardManager::class.java)
        if (keyguard?.isDeviceLocked == true) {
            vaultCoordinator.lockVaultImmediately("device locked on resume")
        } else if (unlockedBackgroundedAtMs > 0L) {
            val elapsed = SystemClock.elapsedRealtime() - unlockedBackgroundedAtMs
            if (elapsed > UNLOCKED_APP_SWITCH_GRACE_MS) {
                vaultCoordinator.lockVaultImmediately("exceeded 15s app-switch grace")
            }
        }
        unlockedBackgroundedAtMs = 0L
        cameraController.startImu()
        if (cameraController.hasCameraPermission()) {
            cameraController.openCameraIfReady()
        }
    }

    override fun onStop() {
        super.onStop()
        cameraController.stopImu()
        cameraController.closeCamera()
        val keyguard = getSystemService(KeyguardManager::class.java)
        if (keyguard?.isDeviceLocked == true) {
            vaultCoordinator.lockVaultImmediately("0s lock on stop")
        } else {
            unlockedBackgroundedAtMs = SystemClock.elapsedRealtime()
            mainHandler.postDelayed(delayedGraceLockRunnable, UNLOCKED_APP_SWITCH_GRACE_MS)
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) {
            val pm = getSystemService(PowerManager::class.java)
            reportSystemPressure(pm?.currentThermalStatus ?: PowerManager.THERMAL_STATUS_NONE)
        }
    }

    override fun onDestroy() {
        super.onDestroy()
        mainHandler.removeCallbacks(delayedGraceLockRunnable)
        unregisterReceiver(screenLockReceiver)
        getSystemService(PowerManager::class.java)?.removeThermalStatusListener(thermalListener)
        cameraController.closeCamera()
    }

    private fun initializeRuntimeAndCoordinators() {
        val spoolDir = File(cacheDir, "k_spool").apply { mkdirs() }
        paths =
            AppStoragePaths(
                vaultRoot = File(filesDir, "vault").apply { mkdirs() }.absolutePath,
                outboxRoot = File(filesDir, "outbox_spool").apply { mkdirs() }.absolutePath,
                modelsRoot = File(filesDir, "models").apply { mkdirs() }.absolutePath,
                cacheDir = cacheDir,
                filesDir = filesDir,
            )
        try {
            macrodocControlSetModelsRoot(paths.modelsRoot)
        } catch (err: Throwable) {
            Log.w(TAG, "Failed to configure native models root: ${err.message}")
        }
        try {
            hydrateBundledPacksIfNeeded(assets, paths.modelsRoot)
        } catch (err: Throwable) {
            Log.w(TAG, "Bundled pack hydration skipped: ${err.message}")
        }

        val sessionCounter = MacrodocEngineHolder.batchSessionCounter
        enginePtr = MacrodocEngineHolder.get(spoolDir.absolutePath)
        if (enginePtr != 0L) {
            NativeFrameBridge.clearBatch(enginePtr, sessionCounter.getAndIncrement())
        }
        initializeCoordinators(sessionCounter)

        val diagnostics = strongBoxBridge.readUpdateSecurityDiagnostics()
        val savedPairing = strongBoxBridge.loadPackPairingConfig()
        uiState =
            uiState.copy(
                diagnostics = diagnostics,
                packCatalogUrl = savedPairing?.first.orEmpty(),
                packPubkeyMinisign = savedPairing?.second.orEmpty(),
                isUnmeteredWifi = MacrodocSyncWorker.isUnmeteredNetworkActive(this),
            )
    }

    private fun initializeCoordinators(sessionCounter: java.util.concurrent.atomic.AtomicLong) {
        val readState: () -> ScannerUiState = { uiState }
        val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit = { transform ->
            uiState = transform(uiState)
        }

        cameraController =
            PixelCameraController(this, enginePtr).apply {
                setAutoShutterConfig(uiState.autoShutterEnabled, sessionCounter.get())
                onHudUpdated = { hud -> mainHandler.post { uiState = uiState.copy(hud = hud) } }
                onAutoShutterCaptured = { res ->
                    mainHandler.post { batchCoordinator.handleCapturedPageResult(res) }
                }
            }
        batchCoordinator =
            BatchCaptureCoordinator(
                enginePtr,
                sessionCounter,
                cameraController,
                lifecycleScope,
                readState,
                updateState,
            )
        strongBoxBridge = StrongBoxKeystoreBridge(this)
        curationCoordinator =
            VaultCurationCoordinator(
                this,
                paths,
                strongBoxBridge,
                lifecycleScope,
                readState,
                updateState,
            )
        shareCoordinator =
            VaultShareCoordinator(this, paths, lifecycleScope, readState, updateState)
        vaultCoordinator =
            VaultSessionCoordinator(
                this,
                paths,
                strongBoxBridge,
                lifecycleScope,
                readState,
                updateState,
                onGalleryRefreshNeeded = {
                    curationCoordinator.refreshGallery(resetPagination = true)
                },
            )
        backupCoordinator =
            VaultBackupCoordinator(
                this,
                paths,
                strongBoxBridge,
                lifecycleScope,
                readState,
                updateState,
            )
        packCoordinator =
            ModelPackCoordinator(
                this,
                paths,
                strongBoxBridge,
                lifecycleScope,
                readState,
                updateState,
            )
        pdfIngressHandler =
            PdfShareIngressHandler(
                contentResolver,
                paths,
                strongBoxBridge,
                lifecycleScope,
                updateState,
            )
    }

    private fun registerSystemCallbacks() {
        registerReceiver(screenLockReceiver, IntentFilter(Intent.ACTION_SCREEN_OFF))
        getSystemService(PowerManager::class.java)?.addThermalStatusListener(thermalListener)
        applyScreenShieldFlag()

        if (!cameraController.hasCameraPermission()) {
            cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
        }
        lifecycleScope.launch(Dispatchers.IO) { vaultCoordinator.initializeOutboxAndIngress() }
    }

    private fun buildCaptureActions(): ScannerCaptureActions =
        ScannerCaptureActions(
            onSurfaceReady = { surface -> cameraController.attachPreviewSurface(surface) },
            onSurfaceDestroyed = { cameraController.detachPreviewSurface() },
            onToggleAutoShutter = { enabled ->
                uiState = uiState.copy(autoShutterEnabled = enabled)
                cameraController.setAutoShutterConfig(
                    enabled = enabled,
                    batchSessionId = batchCoordinator.currentSessionId(),
                )
            },
            onManualShutter = {
                cameraController.captureStill(batchCoordinator.currentSessionId()) { res ->
                    mainHandler.post { batchCoordinator.handleCapturedPageResult(res) }
                }
            },
            onToggleProfile = { profile ->
                uiState = uiState.copy(profile = profile)
                batchCoordinator.redewarpActiveBatch(profile)
            },
            onMoveBatchPage = batchCoordinator::moveBatchPage,
            onLoadPageThumbnail = batchCoordinator::loadPageThumbnail,
            onLoadPageCompare = batchCoordinator::loadPageCompare,
            onSaveBatch = {
                vaultCoordinator.saveCurrentBatch(enginePtr, batchCoordinator::onBatchCommitted)
            },
        )

    private fun buildVaultSyncActions(): VaultSyncActions =
        VaultSyncActions(
            onToggleStrictScreenShield = { strict ->
                uiState = uiState.copy(strictScreenShield = strict)
                applyScreenShieldFlag()
            },
            onUnlockVault = { vaultCoordinator.unlockVaultFlow() },
            onLockVault = { vaultCoordinator.lockVaultImmediately("user locked vault") },
            onGenerateRecoveryKey = {
                backupCoordinator.generateAndExportRecoveryBackup(
                    unlockThenRun = { action -> vaultCoordinator.unlockVaultFlow(action) },
                    onReadyForSafExport = { name -> createBackupDocumentLauncher.launch(name) },
                )
            },
            onRestoreRecoveryKeyChange = { hex ->
                uiState = uiState.copy(restoreRecoveryHex = hex)
            },
            onRestoreRecoveryBackup = { hex ->
                backupCoordinator.startRestoreRecoveryBackup(hex) {
                    openBackupDocumentLauncher.launch(arrayOf("*/*"))
                }
            },
            onCopySensitiveValue = { value ->
                copySensitiveWith60sWipe("Macrodoc sensitive value", value)
                setStatus("Copied sensitive value to clipboard (60s auto-wipe).", isError = false)
            },
            onUpdateBatchMeta = { title, dateIso ->
                uiState = uiState.copy(batchTitle = title, batchDateIso = dateIso)
            },
            onUpdateTargetDraft = { draft -> uiState = uiState.copy(targetDraft = draft) },
            onSaveTargetConfig = { draft -> vaultCoordinator.saveTargetConfig(draft) },
            onNewTagNameChange = { tag -> uiState = uiState.copy(newTagName = tag) },
            onConfirmCreateServerTag = { tag -> vaultCoordinator.createApprovedPaperlessTag(tag) },
            onRefreshOutbox = { vaultCoordinator.refreshOutboxJobs() },
            onFlushOutboxNow = { vaultCoordinator.flushOutboxImmediately() },
            onTriggerSyncNow = { triggerUserInitiatedSyncNow() },
        )

    private fun buildVaultCurationActions(): VaultCurationActions =
        VaultCurationActions(
            onUpdateGalleryFilter = { filter ->
                curationCoordinator.updateFilterAndRefresh(filter)
            },
            onRefreshGallery = { curationCoordinator.refreshGallery(resetPagination = true) },
            onLoadMoreGallery = { curationCoordinator.refreshGallery(resetPagination = false) },
            onImportDocumentOrImage = {
                importDocumentOrImageLauncher.launch(arrayOf("application/pdf", "image/*"))
            },
            onOpenDocument = curationCoordinator::openDocument,
            onCloseDocument = curationCoordinator::closeDocument,
            onReadPagePreviewWebp = curationCoordinator::readPagePreviewWebp,
            onOpenVaultPdfParcelFd = curationCoordinator::openVaultPdfParcelFd,
            onStorePagePreviewRgba8 = curationCoordinator::storePagePreviewRgba8,
            onUpdateDocumentMetadata = curationCoordinator::updateDocumentMetadata,
            onReviewExtractedField = curationCoordinator::reviewExtractedField,
            onDeleteDocument = curationCoordinator::deleteDocument,
            onEnqueueDocumentSync = curationCoordinator::enqueueDocumentSync,
            onShareDocumentClean = shareCoordinator::shareCleanPdf,
            onSaveDocumentCopySaf = { detail, strip ->
                shareCoordinator.startSafCopyExport(detail, strip) { name ->
                    createExportPdfLauncher.launch(name)
                }
            },
        )

    private fun buildModelPackActions(): ModelPackActions =
        ModelPackActions(
            onPairingUriChange = { uriText ->
                uiState = uiState.copy(packPairingUriInput = uriText)
            },
            onParsePackPairingUri = { uriText -> packCoordinator.parseAndSavePairingUri(uriText) },
            onFetchLanPackCatalog = { packCoordinator.fetchLanPackCatalog() },
            onInstallPackFromLan = { packId -> packCoordinator.installPackFromLan(packId) },
            onReverifyPack = { packId -> packCoordinator.reverifyModelPack(packId) },
            onRemoveModelPack = { packId -> packCoordinator.removeModelPack(packId) },
            onImportPackSafUris = { uris -> packCoordinator.installPackFromSafUris(uris) },
            onRefreshPacks = { packCoordinator.refreshModelPacks() },
        )

    private fun handleIncomingIntent(incoming: Intent?) {
        val intent = incoming ?: return
        if (intent.action == Intent.ACTION_VIEW) {
            val uri = intent.data
            if (uri != null && uri.scheme.equals("macrodoc-packs", ignoreCase = true)) {
                packCoordinator.parseAndSavePairingUri(uri.toString())
            }
            return
        }
        pdfIngressHandler.handleSharedIntent(intent) {
            curationCoordinator.refreshGallery(resetPagination = true)
        }
    }

    private fun triggerUserInitiatedSyncNow() {
        if (
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
                PackageManager.PERMISSION_GRANTED
        ) {
            notificationsPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        val pendingBytes = (uiState.outboxPendingCount.coerceAtLeast(1) * 512L * 1024L)
        MacrodocSyncWorker.enqueueOutboxFlush(
            context = this,
            vaultRoot = paths.vaultRoot,
            outboxRoot = paths.outboxRoot,
            payloadBytes = pendingBytes,
            userInitiated = true,
        )
        setStatus("Scheduled outbox flush via UIDT/WorkManager.", isError = false)
    }

    private fun setStatus(msg: String, isError: Boolean) {
        uiState = uiState.copy(statusMessage = msg, isErrorStatus = isError)
    }

    private fun applyScreenShieldFlag() {
        if (credentialScreenVisible || uiState.strictScreenShield) {
            window.setFlags(
                WindowManager.LayoutParams.FLAG_SECURE,
                WindowManager.LayoutParams.FLAG_SECURE,
            )
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
    }

    private fun copySensitiveWith60sWipe(label: String, secretText: String) {
        val clipboard = getSystemService(ClipboardManager::class.java) ?: return
        val clip =
            ClipData.newPlainText(label, secretText).apply {
                description.extras =
                    PersistableBundle().apply {
                        putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
                    }
            }
        clipboard.setPrimaryClip(clip)
        mainHandler.removeCallbacks(clearSensitiveClipboardRunnable)
        mainHandler.postDelayed(clearSensitiveClipboardRunnable, SENSITIVE_CLIPBOARD_TTL_MS)
    }

    private fun reportSystemPressure(thermalStatus: Int) {
        if (enginePtr == 0L) return
        val am = getSystemService(ActivityManager::class.java) ?: return
        val info = ActivityManager.MemoryInfo()
        am.getMemoryInfo(info)
        NativeFrameBridge.notifySystemPressure(
            enginePtr,
            info.availMem,
            thermalStatus.coerceIn(0, 3),
        )
    }
}
