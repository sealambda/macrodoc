// SPDX-License-Identifier: MPL-2.0
import Foundation

extension SyncScheduler {
    public var effectivePackPubkey: String {
        packPubkeyMinisign.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    public func loadSavedPackPairing() {
        if let saved = keystore.loadPackPairingConfig() {
            packCatalogUrl = saved.catalogUrl
            packPubkeyMinisign = saved.pubkeyMinisign
        }
    }

    public func applyPackPairingInfo(_ info: FfiPackPairingInfo) {
        packCatalogUrl = info.catalogUrl
        packPubkeyMinisign = info.pubkeyMinisign
        packStatusNotice = "Paired LAN catalog at \(info.host):\(info.port)."
    }

    public func pairFromUri(_ rawUri: String) {
        let cleaned = rawUri.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleaned.isEmpty else { return }
        do {
            let info = try macrodocControlParsePackPairingUri(uri: cleaned)
            try keystore.savePackPairingConfig(
                catalogUrl: info.catalogUrl,
                pubkeyMinisign: info.pubkeyMinisign
            )
            applyPackPairingInfo(info)
        } catch {
            packStatusNotice = "Pairing failed: \(error.localizedDescription)"
        }
    }

    public func fetchLanCatalog() {
        guard isOnWifiUnmetered else {
            packStatusNotice = "Wi-Fi only: connect to un-metered Wi-Fi before fetching LAN packs."
            return
        }
        let catalogUrl = packCatalogUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let pubkey = effectivePackPubkey
        guard !catalogUrl.isEmpty, !pubkey.isEmpty else {
            packStatusNotice = "Pair a macrodoc-packs:// URI first."
            return
        }
        isPackBusy = true
        packStatusNotice = "Fetching LAN pack catalog..."
        Task {
            let result: Result<[FfiLanPackCatalogEntry], Error> = await Task.detached(
                priority: .userInitiated
            ) {
                do {
                    return .success(
                        try macrodocControlFetchLanPackCatalog(
                            catalogUrl: catalogUrl,
                            pubkeyMinisign: pubkey
                        ))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                self.isPackBusy = false
                switch result {
                case .success(let entries):
                    self.lanCatalogEntries = entries
                    self.packStatusNotice = "Fetched \(entries.count) LAN model pack(s)."
                    self.refreshLists()
                case .failure(let err):
                    self.packStatusNotice = "Catalog fetch failed: \(err.localizedDescription)"
                }
            }
        }
    }

    public func installPackFromLan(packId: String) {
        guard isOnWifiUnmetered else {
            packStatusNotice = "Wi-Fi only: connect to un-metered Wi-Fi before downloading model packs."
            return
        }
        let catalogUrl = packCatalogUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let pubkey = effectivePackPubkey
        let modelsPath = roots.modelsRoot.path
        guard !catalogUrl.isEmpty, !pubkey.isEmpty else {
            packStatusNotice = "Missing LAN catalog URL or Minisign public key."
            return
        }
        isPackBusy = true
        packStatusNotice = "Downloading & verifying \(packId)..."
        Task {
            let result: Result<FfiPackInstallResult, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(
                        try macrodocControlInstallPackFromLan(
                            modelsRoot: modelsPath,
                            catalogUrl: catalogUrl,
                            packId: packId,
                            pubkeyMinisign: pubkey
                        ))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                self.isPackBusy = false
                switch result {
                case .success(let installed):
                    self.packStatusNotice =
                        "Installed \(installed.packId) (\(installed.fileCount) files, \(installed.totalBytes) B)."
                    self.refreshLists()
                case .failure(let err):
                    self.packStatusNotice = "Install failed for \(packId): \(err.localizedDescription)"
                }
            }
        }
    }

    public func reverifyPack(packId: String) {
        let modelsPath = roots.modelsRoot.path
        isPackBusy = true
        packStatusNotice = "Verifying SHA-256 digests for \(packId)..."
        Task {
            let result: Result<FfiModelPackStatus, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(
                        try macrodocControlVerifyModelPack(
                            modelsRoot: modelsPath,
                            packId: packId
                        ))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                self.isPackBusy = false
                switch result {
                case .success(let status):
                    self.packStatusNotice =
                        "Verified \(status.packId) on disk (\(status.totalBytes) B, SHA-256 OK)."
                case .failure(let err):
                    self.packStatusNotice = "Verification failed for \(packId): \(err.localizedDescription)"
                }
                self.refreshLists()
            }
        }
    }

    public func removeModelPack(packId: String) {
        let modelsPath = roots.modelsRoot.path
        isPackBusy = true
        Task {
            let result: Result<Bool, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(
                        try macrodocControlRemoveModelPack(modelsRoot: modelsPath, packId: packId))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                self.isPackBusy = false
                switch result {
                case .success(let removed):
                    self.packStatusNotice = removed ? "Removed \(packId)." : "\(packId) was not installed."
                    self.refreshLists()
                case .failure(let err):
                    self.packStatusNotice = "Remove failed: \(err.localizedDescription)"
                }
            }
        }
    }

    public func scanUsbPackStaging() {
        let fm = FileManager.default
        guard let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first else {
            stagedUsbPackBundles = []
            return
        }
        let stagingDir = docs.appendingPathComponent("PackStaging", isDirectory: true)
        try? fm.createDirectory(at: stagingDir, withIntermediateDirectories: true)
        guard
            let files = try? fm.contentsOfDirectory(
                at: stagingDir,
                includingPropertiesForKeys: [.fileSizeKey],
                options: [.skipsHiddenFiles]
            )
        else {
            stagedUsbPackBundles = []
            return
        }

        let defaultPub =
            files.first(where: { $0.lastPathComponent == "pack-verifying.pub" })
            ?? files.first(where: { $0.pathExtension == "pub" })
        var found: [StagedPackBundle] = []
        for archive in files where archive.lastPathComponent.hasSuffix(".tar.zst") {
            let stem = String(archive.lastPathComponent.dropLast(".tar.zst".count))
            let manifest1 = stagingDir.appendingPathComponent("\(archive.lastPathComponent).manifest.json")
            let manifest2 = stagingDir.appendingPathComponent("\(stem).manifest.json")
            let manifestURL: URL? =
                fm.fileExists(atPath: manifest1.path)
                ? manifest1
                : (fm.fileExists(atPath: manifest2.path) ? manifest2 : nil)
            guard let manifestURL else { continue }
            let packPub = stagingDir.appendingPathComponent("\(stem).pub")
            let pubURL = fm.fileExists(atPath: packPub.path) ? packPub : defaultPub
            let size =
                (try? archive.resourceValues(forKeys: [.fileSizeKey]).fileSize).map { UInt64(max(0, $0)) }
                ?? 0
            found.append(
                StagedPackBundle(
                    packId: stem,
                    archiveURL: archive,
                    manifestURL: manifestURL,
                    pubkeyURL: pubURL,
                    sizeBytes: size
                ))
        }
        stagedUsbPackBundles = found.sorted { $0.packId < $1.packId }
        if found.isEmpty {
            packStatusNotice = "No .tar.zst + .manifest.json pairs in Documents/PackStaging/."
        } else {
            packStatusNotice = "Found \(found.count) staged USB-C bundle(s) in Documents/PackStaging/."
        }
    }

    public func installStagedBundle(_ bundle: StagedPackBundle) {
        let pubkey = readPubkeyFromFile(bundle.pubkeyURL) ?? effectivePackPubkey
        installLocalPack(
            archiveURL: bundle.archiveURL,
            manifestURL: bundle.manifestURL,
            pubkey: pubkey,
            securityScoped: false
        )
    }

    public func installPackFromImportedURLs(_ urls: [URL]) {
        let archives = urls.filter { $0.lastPathComponent.hasSuffix(".tar.zst") }
        let manifests = urls.filter {
            $0.lastPathComponent.hasSuffix(".manifest.json") || $0.pathExtension == "json"
        }
        let pubFile = urls.first { $0.pathExtension == "pub" }

        guard let archiveURL = archives.first, let manifestURL = manifests.first else {
            packStatusNotice = "Select both a .tar.zst archive and its .manifest.json file."
            return
        }

        var pubFromFile: String?
        if let pubFile {
            let access = pubFile.startAccessingSecurityScopedResource()
            defer { if access { pubFile.stopAccessingSecurityScopedResource() } }
            pubFromFile = readPubkeyFromFile(pubFile)
        }
        let pubkey = pubFromFile ?? effectivePackPubkey
        installLocalPack(
            archiveURL: archiveURL,
            manifestURL: manifestURL,
            pubkey: pubkey,
            securityScoped: true
        )
    }

    private func installLocalPack(
        archiveURL: URL,
        manifestURL: URL,
        pubkey: String,
        securityScoped: Bool
    ) {
        guard !pubkey.isEmpty else {
            packStatusNotice = "Missing Minisign public key (pair via URI/QR or include a .pub file)."
            return
        }
        let modelsPath = roots.modelsRoot.path
        isPackBusy = true
        packStatusNotice = "Verifying & installing \(archiveURL.lastPathComponent)..."
        Task {
            let result: Result<FfiPackInstallResult, Error> = await Task.detached(priority: .userInitiated) {
                let archiveScoped = securityScoped ? archiveURL.startAccessingSecurityScopedResource() : false
                let manifestScoped =
                    securityScoped ? manifestURL.startAccessingSecurityScopedResource() : false
                defer {
                    if archiveScoped { archiveURL.stopAccessingSecurityScopedResource() }
                    if manifestScoped { manifestURL.stopAccessingSecurityScopedResource() }
                }
                do {
                    return .success(
                        try macrodocControlInstallPackFromFile(
                            modelsRoot: modelsPath,
                            archivePath: archiveURL.path,
                            manifestPath: manifestURL.path,
                            pubkeyMinisign: pubkey
                        ))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                self.isPackBusy = false
                switch result {
                case .success(let installed):
                    self.packStatusNotice =
                        "Installed \(installed.packId) (\(installed.fileCount) files, \(installed.totalBytes) B)."
                    self.refreshLists()
                case .failure(let err):
                    self.packStatusNotice = "Local pack install failed: \(err.localizedDescription)"
                }
            }
        }
    }

    private func readPubkeyFromFile(_ url: URL?) -> String? {
        guard let url else { return nil }
        if let fileSize = (try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize), fileSize > 65_536 {
            return nil
        }
        guard let text = try? String(contentsOf: url, encoding: .utf8) else {
            return nil
        }
        let lines =
            text
            .split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && !$0.hasPrefix("untrusted comment:") }
        return lines.last
    }
}
