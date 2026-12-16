// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc

import android.content.ContentResolver
import android.content.res.AssetManager
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Log
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.io.RandomAccessFile

private const val TAG = "PackHydrationHelper"
private const val STREAM_CHUNK_BYTES = 64 * 1024
private const val MAX_MANIFEST_BYTES = 65_536
private const val WIPE_CHUNK_BYTES = 16 * 1024

internal data class AppStoragePaths(
    val vaultRoot: String,
    val outboxRoot: String,
    val modelsRoot: String,
    val cacheDir: File,
    val filesDir: File,
)

internal fun hydrateBundledPacksIfNeeded(assets: AssetManager, modelsRoot: String) {
    if (BuildConfig.MACRODOC_BUNDLE_CORE_CV) {
        hydrateBundledPack(
            assets = assets,
            modelsRoot = modelsRoot,
            slug = "core-cv",
            manifestFile = "core-cv-models.sha256",
            requiredFiles =
                listOf(
                    "core-cv-models.sha256",
                    "mobilenetv4_docseg_320.onnx",
                    "uvdoc_crease_65x45.onnx",
                ),
        )
    }
    hydrateBundledPack(
        assets = assets,
        modelsRoot = modelsRoot,
        slug = "ppocrv5-base",
        manifestFile = "ppocrv5-base-models.sha256",
        requiredFiles =
            listOf(
                "ppocrv5-base-models.sha256",
                "ppocrv5_mobile_det.onnx",
                "ppocrv5_mobile_rec.onnx",
                "ppocrv5_keys.txt",
                "pp_doclayout_s.onnx",
            ),
    )
}

internal fun resolveSafDisplayName(contentResolver: ContentResolver, uri: Uri): String? {
    contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
        cursor ->
        if (cursor.moveToFirst()) {
            val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (idx >= 0) {
                return cursor.getString(idx)
            }
        }
    }
    return uri.lastPathSegment?.substringAfterLast('/')
}

internal fun copySafUriChunked64KiB(contentResolver: ContentResolver, uri: Uri, dest: File) {
    val input = contentResolver.openInputStream(uri) ?: error("Failed to open SAF stream for $uri")
    input.use { src ->
        dest.outputStream().use { output ->
            copyStream64KiB(src, output)
            output.fd.sync()
        }
    }
}

internal fun copyStream64KiB(input: InputStream, output: OutputStream) {
    val buf = ByteArray(STREAM_CHUNK_BYTES)
    while (true) {
        val read = input.read(buf)
        if (read <= 0) break
        output.write(buf, 0, read)
    }
}

internal fun wipeAndDeleteFile(target: File) {
    if (!target.exists()) return
    try {
        val len = target.length()
        if (len > 0L) {
            zeroFileContents(target, len)
        }
    } catch (err: IOException) {
        Log.w(TAG, "Best-effort file wipe failed for ${target.name}: ${err.message}")
    }
    target.delete()
}

private fun zeroFileContents(target: File, len: Long) {
    RandomAccessFile(target, "rw").use { raf ->
        val zeros = ByteArray(WIPE_CHUNK_BYTES)
        var rem = len
        while (rem > 0L) {
            val chunk = minOf(rem, zeros.size.toLong()).toInt()
            raf.write(zeros, 0, chunk)
            rem -= chunk.toLong()
        }
        raf.fd.sync()
    }
}

private fun hydrateBundledPack(
    assets: AssetManager,
    modelsRoot: String,
    slug: String,
    manifestFile: String,
    requiredFiles: List<String>,
) {
    val packDir = File(modelsRoot, slug)
    if (File(packDir, "pack.installed.json").exists()) return

    val bundledManifestBytes = readBundledManifestBytes(assets, "$slug/$manifestFile") ?: return
    if (isPackAlreadyHydrated(packDir, manifestFile, requiredFiles, bundledManifestBytes)) return

    val rootDir = File(modelsRoot).apply { mkdirs() }
    val tmpDir = File(rootDir, ".tmp-$slug-${System.nanoTime()}")
    val backupDir = File(rootDir, ".tmp-$slug-backup-${System.nanoTime()}")
    try {
        if (!tmpDir.mkdirs()) return
        copyPackAssetsToStaging(assets, slug, requiredFiles, tmpDir)
        atomicSwapPackDirectory(slug, tmpDir, packDir, backupDir)
    } finally {
        tmpDir.deleteRecursively()
        backupDir.deleteRecursively()
    }
}

private fun readBundledManifestBytes(assets: AssetManager, assetPath: String): ByteArray? =
    try {
        assets.open(assetPath).use { input -> readBoundedBytes(input, MAX_MANIFEST_BYTES) }
    } catch (err: IOException) {
        Log.d(TAG, "No bundled asset manifest at $assetPath: ${err.message}")
        null
    }

private fun readBoundedBytes(input: InputStream, maxBytes: Int): ByteArray? {
    val out = ByteArrayOutputStream()
    val buf = ByteArray(STREAM_CHUNK_BYTES)
    var total = 0
    while (true) {
        val read = input.read(buf)
        if (read <= 0) break
        total += read
        if (total > maxBytes) return null
        out.write(buf, 0, read)
    }
    return out.toByteArray()
}

private fun isPackAlreadyHydrated(
    packDir: File,
    manifestFile: String,
    requiredFiles: List<String>,
    bundledManifestBytes: ByteArray,
): Boolean {
    val destManifest = File(packDir, manifestFile)
    return destManifest.isFile &&
        destManifest.length() <= MAX_MANIFEST_BYTES.toLong() &&
        requiredFiles.all { File(packDir, it).isFile } &&
        destManifest.readBytes().contentEquals(bundledManifestBytes)
}

private fun copyPackAssetsToStaging(
    assets: AssetManager,
    slug: String,
    requiredFiles: List<String>,
    tmpDir: File,
) {
    for (name in requiredFiles) {
        assets.open("$slug/$name").use { input ->
            File(tmpDir, name).outputStream().use { output ->
                copyStream64KiB(input, output)
                output.fd.sync()
            }
        }
    }
}

private fun atomicSwapPackDirectory(
    slug: String,
    tmpDir: File,
    packDir: File,
    backupDir: File,
) {
    if (packDir.exists()) {
        if (!packDir.renameTo(backupDir)) {
            throw IOException("Failed to move existing $slug aside")
        }
        if (!tmpDir.renameTo(packDir)) {
            backupDir.renameTo(packDir)
            throw IOException("Failed to swap staged $slug into place")
        }
        return
    }
    if (!tmpDir.renameTo(packDir)) {
        throw IOException("Failed to commit staged $slug directory")
    }
}
