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
import android.net.Uri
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
import com.sealambda.macrodoc.ui.VaultSyncActions
import java.io.File
import java.time.LocalDate
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.FfiCaptureProfile
import uniffi.macrodoc_ffi.FfiSearchHit
import uniffi.macrodoc_ffi.macrodocControlSetModelsRoot

/**
 * Pixel Android 17 (API 37) MainActivity:
 * - Unconditional setRecentsScreenshotEnabled(false).
 * - FLAG_SECURE on credential/recovery screens and vault-wide when Strict Screen Shield is enabled
 *   on screen lock and after 15 s unlocked app-switch grace.
 * - 0 s immediate K_vault lock on screen lock + 15 s grace on unlocked app-switch.
 * - 60 s EXTRA_IS_SENSITIVE clipboard auto-wipe.
 * - Real Camera2 HardwareBuffer pipeline, StrongBox Vault/Outbox/HPKE/MDOCBAK1, FTS5 Search & UIDT
 *   Sync.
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
            finishSafPdfExport(uri)
        }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var enginePtr: Long = 0L
    private lateinit var paths: AppStoragePaths
    private lateinit var cameraController: PixelCameraController
    private lateinit var strongBoxBridge: StrongBoxKeystoreBridge
    private lateinit var vaultCoordinator: VaultSessionCoordinator
    private lateinit var backupCoordinator: VaultBackupCoordinator
    private lateinit var packCoordinator: ModelPackCoordinator
    private lateinit var pdfIngressHandler: PdfShareIngressHandler

    private val batchSessionCounter = MacrodocEngineHolder.batchSessionCounter
    private val activeBatchPageHandles = mutableListOf<Long>()

    private var uiState by mutableStateOf(ScannerUiState(batchDateIso = LocalDate.now().toString()))
    private var credentialScreenVisible: Boolean = false
    private var unlockedBackgroundedAtMs: Long = 0L
    private var pendingExportHit: FfiSearchHit? = null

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

        // Unconditionally mask task-switcher thumbnail.
        setRecentsScreenshotEnabled(false)

        initializeRuntimeAndCoordinators()
        registerSystemCallbacks()
        handleIncomingIntent(intent)

        val captureActions = buildCaptureActions()
        val vaultActions = buildVaultSyncActions()
        val packActions = buildModelPackActions()
        setContent {
            ScannerScreen(
                uiState = uiState,
                captureActions = captureActions,
                vaultActions = vaultActions,
                packActions = packActions,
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

        enginePtr = MacrodocEngineHolder.get(spoolDir.absolutePath)
        // The engine outlives this Activity; drop any uncommitted pages from a prior instance.
        if (enginePtr != 0L) {
            NativeFrameBridge.clearBatch(enginePtr, batchSessionCounter.getAndIncrement())
        }

        cameraController =
            PixelCameraController(this, enginePtr).apply {
                setAutoShutterConfig(uiState.autoShutterEnabled, batchSessionCounter.get())
                onHudUpdated = { hud -> mainHandler.post { uiState = uiState.copy(hud = hud) } }
                onAutoShutterCaptured = { res ->
                    mainHandler.post { handleCapturedPageResult(res) }
                }
            }
        strongBoxBridge = StrongBoxKeystoreBridge(this)

        val readState: () -> ScannerUiState = { uiState }
        val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit = { transform ->
            uiState = transform(uiState)
        }
        vaultCoordinator =
            VaultSessionCoordinator(
                this,
                paths,
                strongBoxBridge,
                lifecycleScope,
                readState,
                updateState,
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
                    batchSessionId = batchSessionCounter.get(),
                )
            },
            onManualShutter = {
                val sessionId = batchSessionCounter.get()
                cameraController.captureStill(sessionId) { res ->
                    mainHandler.post { handleCapturedPageResult(res) }
                }
            },
            onToggleProfile = { profile ->
                uiState = uiState.copy(profile = profile)
                redewarpActiveBatch(profile)
            },
            onSaveBatch = {
                vaultCoordinator.saveActiveBatchToVaultAndOutbox(enginePtr) {
                    synchronized(activeBatchPageHandles) { activeBatchPageHandles.clear() }
                    val nextSession = batchSessionCounter.incrementAndGet()
                    cameraController.setAutoShutterConfig(
                        enabled = uiState.autoShutterEnabled,
                        batchSessionId = nextSession,
                    )
                }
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
                setStatus(
                    "Copied sensitive value to clipboard (60s auto-wipe).",
                    isError = false,
                )
            },
            onUpdateBatchMeta = { title, dateIso ->
                uiState = uiState.copy(batchTitle = title, batchDateIso = dateIso)
            },
            onUpdateTargetDraft = { draft -> uiState = uiState.copy(targetDraft = draft) },
            onSaveTargetConfig = { draft -> vaultCoordinator.saveTargetConfig(draft) },
            onNewTagNameChange = { tag -> uiState = uiState.copy(newTagName = tag) },
            onConfirmCreateServerTag = { tag -> vaultCoordinator.createApprovedPaperlessTag(tag) },
            onSearchQueryChange = { q -> uiState = uiState.copy(searchQuery = q) },
            onExecuteVaultSearch = { q -> vaultCoordinator.executeVaultSearch(q) },
            onExportVaultPdf = { hit -> startSafPdfExport(hit) },
            onRefreshOutbox = { vaultCoordinator.refreshOutboxJobs() },
            onFlushOutboxNow = { vaultCoordinator.flushOutboxImmediately() },
            onTriggerSyncNow = { triggerUserInitiatedSyncNow() },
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
        val sharedUris = pdfIngressHandler.extractSharedPdfUris(intent)
        if (sharedUris.isNotEmpty()) {
            pdfIngressHandler.sealSharedPdfUrisToHpkeIngress(sharedUris)
        }
    }

    private fun triggerUserInitiatedSyncNow() {
        // The UIDT job's mandatory notification stays hidden until this runtime grant.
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

    private fun startSafPdfExport(hit: FfiSearchHit) {
        if (!uiState.vaultUnlocked) {
            setStatus("Unlock vault before exporting PDF/A-2b.", isError = true)
            return
        }
        pendingExportHit = hit
        val safeName = hit.title.trim().ifEmpty { hit.docId }.replace(Regex("[^A-Za-z0-9._-]"), "_")
        createExportPdfLauncher.launch("$safeName.pdf")
    }

    private fun finishSafPdfExport(destUri: Uri?) {
        val hit = pendingExportHit
        pendingExportHit = null
        if (hit == null || destUri == null) return
        pdfIngressHandler.exportVaultPdfToSafUri(hit, destUri)
    }

    private fun handleCapturedPageResult(res: Result<Long>) {
        res.onSuccess { pageHandle ->
                synchronized(activeBatchPageHandles) { activeBatchPageHandles.add(pageHandle) }
                val glareOverride = uiState.hud.glareClippedRatio > 0.10f
                uiState =
                    uiState.copy(
                        batchPageCount = uiState.batchPageCount + 1,
                        needsReviewCount = uiState.needsReviewCount + if (glareOverride) 1 else 0,
                        statusMessage =
                            if (glareOverride) {
                                "Captured page #$pageHandle with glare override (tagged NEEDS_REVIEW)."
                            } else {
                                "Captured page #$pageHandle into encrypted K_spool."
                            },
                        isErrorStatus = false,
                    )
            }
            .onFailure { err ->
                setStatus(
                    "Capture failed: ${err.message ?: err.javaClass.simpleName}",
                    isError = true,
                )
            }
    }

    private fun redewarpActiveBatch(profile: FfiCaptureProfile) {
        val handles = synchronized(activeBatchPageHandles) { activeBatchPageHandles.toList() }
        if (handles.isEmpty() || enginePtr == 0L) return
        val mode =
            if (profile == FfiCaptureProfile.PROFILE_B_FORENSIC) {
                NativeFrameBridge.PROFILE_B_FORENSIC
            } else {
                NativeFrameBridge.PROFILE_A_MRC
            }
        lifecycleScope.launch(Dispatchers.IO) {
            var errors = 0
            for (h in handles) {
                if (NativeFrameBridge.redewarpPage(enginePtr, h, mode) != 0) {
                    errors++
                }
            }
            withContext(Dispatchers.Main) {
                if (errors == 0) {
                    setStatus(
                        "Re-dewarped ${handles.size} page(s) for ${profile.name}.",
                        isError = false,
                    )
                } else {
                    setStatus("Re-dewarp reported $errors error(s).", isError = true)
                }
            }
        }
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
