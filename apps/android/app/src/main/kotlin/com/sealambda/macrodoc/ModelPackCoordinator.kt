// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.content.Context
import android.net.Uri
import com.sealambda.macrodoc.security.StrongBoxKeystoreBridge
import com.sealambda.macrodoc.sync.MacrodocSyncWorker
import com.sealambda.macrodoc.ui.ScannerUiState
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.macrodoc_ffi.macrodocControlFetchLanPackCatalog
import uniffi.macrodoc_ffi.macrodocControlInstallPackFromFile
import uniffi.macrodoc_ffi.macrodocControlInstallPackFromLan
import uniffi.macrodoc_ffi.macrodocControlListModelPacks
import uniffi.macrodoc_ffi.macrodocControlParsePackPairingUri
import uniffi.macrodoc_ffi.macrodocControlRemoveModelPack
import uniffi.macrodoc_ffi.macrodocControlVerifyModelPack

internal class ModelPackCoordinator(
    private val context: Context,
    private val paths: AppStoragePaths,
    private val strongBoxBridge: StrongBoxKeystoreBridge,
    private val scope: CoroutineScope,
    private val readState: () -> ScannerUiState,
    private val updateState: ((ScannerUiState) -> ScannerUiState) -> Unit,
) {
    private data class StagedSafPack(
        val archiveFile: File,
        val manifestFile: File,
        val pubkeyFile: File?,
    )

    fun refreshModelPacks() {
        val unmetered = MacrodocSyncWorker.isUnmeteredNetworkActive(context)
        scope.launch(Dispatchers.IO) {
            val packs =
                runCatching { macrodocControlListModelPacks(paths.modelsRoot) }
                    .getOrDefault(emptyList())
            withContext(Dispatchers.Main) {
                updateState { it.copy(modelPacks = packs, isUnmeteredWifi = unmetered) }
            }
        }
    }

    fun parseAndSavePairingUri(rawUri: String) {
        val cleaned = rawUri.trim()
        if (cleaned.isEmpty()) return
        updateState { it.copy(packBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val info = macrodocControlParsePackPairingUri(cleaned)
                strongBoxBridge.savePackPairingConfig(info.catalogUrl, info.pubkeyMinisign)
                info
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { info ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                packCatalogUrl = info.catalogUrl,
                                packPubkeyMinisign = info.pubkeyMinisign,
                                isUnmeteredWifi =
                                    MacrodocSyncWorker.isUnmeteredNetworkActive(context),
                                statusMessage =
                                    "Paired LAN pack catalog (${info.host}:${info.port}).",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                statusMessage = "Pack pairing URI invalid: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun fetchLanPackCatalog() {
        val (catalogUrl, pubkey) =
            requireLanPairingConfig(
                unmeteredError =
                    "Wi-Fi only: connect to un-metered Wi-Fi before fetching LAN pack catalog.",
                missingError = "Pair a macrodoc-packs:// URI first.",
            ) ?: return
        updateState { it.copy(packBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val catalog = macrodocControlFetchLanPackCatalog(catalogUrl, pubkey)
                val packs = macrodocControlListModelPacks(paths.modelsRoot)
                catalog to packs
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (catalog, packs) ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                lanPackCatalog = catalog,
                                modelPacks = packs,
                                statusMessage = "Fetched ${catalog.size} LAN model pack(s).",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                statusMessage = "LAN catalog fetch failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun installPackFromLan(packId: String) {
        val (catalogUrl, pubkey) =
            requireLanPairingConfig(
                unmeteredError =
                    "Wi-Fi only: connect to un-metered Wi-Fi before downloading model packs.",
                missingError = "Missing LAN catalog URL or Minisign public key.",
            ) ?: return
        updateState { it.copy(packBusy = true) }
        val fallbackCatalog = readState().lanPackCatalog
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val installed =
                    macrodocControlInstallPackFromLan(paths.modelsRoot, catalogUrl, packId, pubkey)
                val packs = macrodocControlListModelPacks(paths.modelsRoot)
                val catalog =
                    runCatching { macrodocControlFetchLanPackCatalog(catalogUrl, pubkey) }
                        .getOrDefault(fallbackCatalog)
                Triple(installed, packs, catalog)
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (installed, packs, catalog) ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                modelPacks = packs,
                                lanPackCatalog = catalog,
                                statusMessage =
                                    "Installed ${installed.packId} (${installed.fileCount} files, ${installed.totalBytes} B).",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                statusMessage =
                                    "LAN pack install failed for $packId: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun reverifyModelPack(packId: String) {
        updateState { it.copy(packBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching { macrodocControlVerifyModelPack(paths.modelsRoot, packId) }
            val packs = runCatching { macrodocControlListModelPacks(paths.modelsRoot) }.getOrNull()
            withContext(Dispatchers.Main) {
                res.onSuccess { verified ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                modelPacks = packs ?: it.modelPacks,
                                statusMessage =
                                    "Verified ${verified.packId} on disk (${verified.totalBytes} B, SHA-256 OK).",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                modelPacks = packs ?: it.modelPacks,
                                statusMessage = "Verification failed for $packId: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun removeModelPack(packId: String) {
        updateState { it.copy(packBusy = true) }
        scope.launch(Dispatchers.IO) {
            val res = runCatching {
                val removed = macrodocControlRemoveModelPack(paths.modelsRoot, packId)
                val packs = macrodocControlListModelPacks(paths.modelsRoot)
                removed to packs
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (removed, packs) ->
                        val msg =
                            if (removed) "Removed model pack $packId."
                            else "$packId was not installed."
                        updateState {
                            it.copy(
                                packBusy = false,
                                modelPacks = packs,
                                statusMessage = msg,
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                statusMessage = "Remove pack failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    fun installPackFromSafUris(uris: List<Uri>) {
        updateState { it.copy(packBusy = true) }
        val configuredPubkey = readState().packPubkeyMinisign.trim()
        scope.launch(Dispatchers.IO) {
            val tmpDir =
                File(paths.cacheDir, "pack_import_tmp_${System.nanoTime()}").apply { mkdirs() }
            val res = runCatching {
                try {
                    val staged = stageSafPackFiles(uris, tmpDir)
                    val pubkey = resolveSafPubkey(staged.pubkeyFile, configuredPubkey)
                    val installed =
                        macrodocControlInstallPackFromFile(
                            modelsRoot = paths.modelsRoot,
                            archivePath = staged.archiveFile.absolutePath,
                            manifestPath = staged.manifestFile.absolutePath,
                            pubkeyMinisign = pubkey,
                        )
                    installed to macrodocControlListModelPacks(paths.modelsRoot)
                } finally {
                    tmpDir.deleteRecursively()
                }
            }
            withContext(Dispatchers.Main) {
                res.onSuccess { (installed, packs) ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                modelPacks = packs,
                                statusMessage =
                                    "Installed ${installed.packId} from SAF (${installed.fileCount} files, ${installed.totalBytes} B).",
                                isErrorStatus = false,
                            )
                        }
                    }
                    .onFailure { err ->
                        updateState {
                            it.copy(
                                packBusy = false,
                                statusMessage = "SAF pack import failed: ${err.message}",
                                isErrorStatus = true,
                            )
                        }
                    }
            }
        }
    }

    private fun requireLanPairingConfig(
        unmeteredError: String,
        missingError: String,
    ): Pair<String, String>? {
        val unmetered = MacrodocSyncWorker.isUnmeteredNetworkActive(context)
        updateState { it.copy(isUnmeteredWifi = unmetered) }
        if (!unmetered) {
            updateState { it.copy(statusMessage = unmeteredError, isErrorStatus = true) }
            return null
        }
        val state = readState()
        val catalogUrl = state.packCatalogUrl.trim()
        val pubkey = state.packPubkeyMinisign.trim()
        if (catalogUrl.isEmpty() || pubkey.isEmpty()) {
            updateState { it.copy(statusMessage = missingError, isErrorStatus = true) }
            return null
        }
        return catalogUrl to pubkey
    }

    private fun stageSafPackFiles(uris: List<Uri>, tmpDir: File): StagedSafPack {
        var archiveTmp: File? = null
        var manifestTmp: File? = null
        var pubTmp: File? = null
        for ((idx, uri) in uris.withIndex()) {
            val name = resolveSafDisplayName(context.contentResolver, uri) ?: "item_$idx"
            val lower = name.lowercase()
            val sanitized = name.replace(Regex("[^A-Za-z0-9._-]"), "_")
            when {
                lower.endsWith(".tar.zst") -> {
                    val target = File(tmpDir, sanitized)
                    copySafUriChunked64KiB(context.contentResolver, uri, target)
                    archiveTmp = target
                }
                lower.endsWith(".manifest.json") || lower.endsWith(".json") -> {
                    val target = File(tmpDir, sanitized)
                    copySafUriChunked64KiB(context.contentResolver, uri, target)
                    manifestTmp = target
                }
                lower.endsWith(".pub") -> {
                    val target = File(tmpDir, sanitized)
                    copySafUriChunked64KiB(context.contentResolver, uri, target)
                    pubTmp = target
                }
            }
        }
        val archive =
            archiveTmp ?: error("Select a .tar.zst pack archive alongside its .manifest.json.")
        val manifest =
            manifestTmp
                ?: error("Select the matching .manifest.json alongside the .tar.zst archive.")
        return StagedSafPack(archive, manifest, pubTmp)
    }

    private fun resolveSafPubkey(pubFile: File?, fallbackPubkey: String): String {
        val pubFromFile = pubFile?.let { file ->
            require(file.length() <= 65_536L) {
                "Minisign public key file '${file.name}' exceeds 65536 bytes."
            }
            file
                .readText(Charsets.UTF_8)
                .lineSequence()
                .map { it.trim() }
                .firstOrNull { it.isNotEmpty() && !it.startsWith("untrusted comment:") }
        }
        val pubkey = (pubFromFile ?: fallbackPubkey).trim()
        require(pubkey.isNotEmpty()) {
            "Missing Minisign public key (pair via URI or include a .pub file)."
        }
        return pubkey
    }
}
