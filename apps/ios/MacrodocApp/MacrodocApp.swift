// SPDX-License-Identifier: MPL-2.0
import SwiftUI
import UIKit

@main
struct MacrodocApp: App {
    @StateObject private var appModel = AppCoordinator()

    var body: some Scene {
        WindowGroup {
            ScannerView(
                camera: appModel.camera,
                keystore: appModel.keystore,
                syncScheduler: appModel.syncScheduler
            )
            .onOpenURL { url in
                if url.scheme?.lowercased() == "macrodoc-packs" {
                    appModel.handlePackPairingURL(url)
                } else {
                    appModel.handleIncomingDocumentURL(url)
                }
            }
            .alert(
                "Trust this model pack source?",
                isPresented: Binding(
                    get: { appModel.pendingPackPairing != nil },
                    set: { if !$0 { appModel.pendingPackPairing = nil } }
                ),
                presenting: appModel.pendingPackPairing
            ) { info in
                Button("Cancel", role: .cancel) {}
                Button("Pair") { appModel.confirmPackPairing(info) }
            } message: { info in
                Text(
                    "A link asked to pair \(info.catalogUrl) with Minisign key \(info.pubkeyMinisign). Packs signed by this key will be installable."
                )
            }
        }
    }
}

@MainActor
final class AppCoordinator: ObservableObject {
    let keystore: IosKeystoreBridge
    let camera: CameraSessionController
    let syncScheduler: SyncScheduler
    @Published var pendingPackPairing: FfiPackPairingInfo?
    private var privacyShieldWindow: UIWindow?

    init() {
        uniffiEnsureMacrodocFfiInitialized()
        _ = macrodocControlMetadata()

        let roots: VaultStorageRoots
        do {
            roots = try VaultStorageRoots.initialize()
        } catch {
            fatalError("Failed to initialize excluded-from-backup Application Support root: \(error)")
        }

        let env = SideloadEnvironment.detect()
        try? macrodocControlSetModelsRoot(modelsRoot: roots.modelsRoot.path)
        Self.hydrateBundledPacksIfPresent(modelsRoot: roots.modelsRoot)
        let ks = IosKeystoreBridge(roots: roots, environment: env)
        ks.sweepEphemeralViewAndShareFiles()
        let cam = CameraSessionController(
            spoolRootURL: roots.vaultRoot.appendingPathComponent("staging", isDirectory: true))
        let sync = SyncScheduler(roots: roots, environment: env, keystore: ks)

        self.keystore = ks
        self.camera = cam
        self.syncScheduler = sync

        sync.registerPermittedBackgroundTasks()
        registerAppSwitcherShieldObservers()
        let vPath = roots.vaultRoot.path
        let oPath = roots.outboxRoot.path
        Task.detached(priority: .utility) {
            _ = try? macrodocControlSweepOrphans(vaultRoot: vPath, outboxRoot: oPath, minAgeSecs: 60)
        }
    }

    func handleIncomingDocumentURL(_ url: URL) {
        if isImageImportURL(url) {
            if camera.ingestImportedImageURL(url), url.path.contains("/Documents/Inbox/") {
                try? FileManager.default.removeItem(at: url)
            }
            return
        }
        // Seal immediately to HPKE ingress before any unlock prompt.
        guard sealSecurityScopedImport(url: url, roots: keystore.roots) != nil else {
            // Keep the OS copy: it is the only one left when sealing fails.
            camera.statusBanner = "Could not seal incoming document; the original was left in place."
            return
        }
        let drained = keystore.drainHpkeIngressIfUnlocked()
        camera.statusBanner =
            drained > 0
            ? "Sealed & ingested incoming document (\(drained)) into vault."
            : "Sealed incoming document to HPKE ingress."
        // Unlink the OS fallback copy under `Documents/Inbox/` now that it is sealed.
        if url.path.contains("/Documents/Inbox/") {
            try? FileManager.default.removeItem(at: url)
        }
    }

    /// Any app or web page can open a `macrodoc-packs://` link, so the catalog URL and Minisign
    /// trust anchor it carries are only parsed here and persisted after the user confirms them.
    func handlePackPairingURL(_ url: URL) {
        do {
            pendingPackPairing = try macrodocControlParsePackPairingUri(uri: url.absoluteString)
        } catch {
            syncScheduler.packStatusNotice = "Invalid pack pairing URI: \(error.localizedDescription)"
            camera.statusBanner = "Pack pairing failed: \(error.localizedDescription)"
        }
    }

    func confirmPackPairing(_ info: FfiPackPairingInfo) {
        do {
            try keystore.savePackPairingConfig(
                catalogUrl: info.catalogUrl,
                pubkeyMinisign: info.pubkeyMinisign
            )
            syncScheduler.applyPackPairingInfo(info)
            camera.statusBanner =
                "Paired LAN pack catalog (\(info.host):\(info.port)). Open Sync & Models to install."
        } catch {
            camera.statusBanner = "Pack pairing failed: \(error.localizedDescription)"
        }
    }

    private func registerAppSwitcherShieldObservers() {
        let nc = NotificationCenter.default
        nc.addObserver(
            forName: UIScene.willDeactivateNotification,
            object: nil,
            queue: .main
        ) { [weak self] notification in
            let scene = notification.object as? UIWindowScene
            Task { @MainActor [weak self] in
                self?.mountOpaquePrivacyShield(in: scene)
            }
        }
        nc.addObserver(
            forName: UIScene.didActivateNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.removeOpaquePrivacyShield()
            }
        }
        nc.addObserver(
            forName: UIScene.willEnterForegroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                if self.syncScheduler.pendingOutboxCount > 0 {
                    self.syncScheduler.kickImmediateBackgroundFlush()
                }
            }
        }
    }

    /// Opaque solid `UIWindow` (`windowLevel = .alert + 1`, zero invertible blur) on `willResignActive` (`§6.2(1)`).
    private func mountOpaquePrivacyShield(in scene: UIWindowScene?) {
        guard privacyShieldWindow == nil else { return }
        let targetScene =
            scene
            ?? UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .first
        guard let targetScene else { return }

        let shield = UIWindow(windowScene: targetScene)
        shield.windowLevel = .alert + 1
        shield.backgroundColor = .systemBackground
        let vc = UIViewController()
        vc.view.backgroundColor = .systemBackground
        shield.rootViewController = vc
        shield.isHidden = false
        privacyShieldWindow = shield
    }

    private func removeOpaquePrivacyShield() {
        privacyShieldWindow?.isHidden = true
        privacyShieldWindow = nil
    }

    private static func hydrateBundledPacksIfPresent(modelsRoot: URL) {
        let bundledPacks: [(slug: String, manifest: String, files: [String])] = [
            (
                "core-cv",
                "core-cv-models.sha256",
                ["core-cv-models.sha256", "mobilenetv4_docseg_320.onnx", "uvdoc_crease_65x45.onnx"]
            ),
            (
                "ppocrv5-base",
                "ppocrv5-base-models.sha256",
                [
                    "ppocrv5-base-models.sha256", "ppocrv5_mobile_det.onnx", "ppocrv5_mobile_rec.onnx",
                    "ppocrv5_keys.txt", "pp_doclayout_s.onnx",
                ]
            ),
        ]
        for pack in bundledPacks {
            hydrateBundledPack(
                modelsRoot: modelsRoot,
                slug: pack.slug,
                manifestFile: pack.manifest,
                requiredFiles: pack.files
            )
        }
    }

    private static func hydrateBundledPack(
        modelsRoot: URL,
        slug: String,
        manifestFile: String,
        requiredFiles: [String]
    ) {
        let fm = FileManager.default
        let bundlePack = Bundle.main.bundleURL.appendingPathComponent(slug, isDirectory: true)
        for fname in requiredFiles {
            var isDir: ObjCBool = false
            let srcPath = bundlePack.appendingPathComponent(fname).path
            guard fm.fileExists(atPath: srcPath, isDirectory: &isDir), !isDir.boolValue else {
                return
            }
        }

        let destPack = modelsRoot.appendingPathComponent(slug, isDirectory: true)
        let signedReceipt = destPack.appendingPathComponent("pack.installed.json")
        guard !fm.fileExists(atPath: signedReceipt.path) else {
            return
        }

        let bundledManifestURL = bundlePack.appendingPathComponent(manifestFile)
        guard let bundledManifestData = try? Data(contentsOf: bundledManifestURL) else {
            return
        }
        let destManifestData = try? Data(contentsOf: destPack.appendingPathComponent(manifestFile))
        let allPresent = requiredFiles.allSatisfy { fname in
            fm.fileExists(atPath: destPack.appendingPathComponent(fname).path)
        }
        if destManifestData == bundledManifestData && allPresent {
            return
        }

        do {
            try fm.createDirectory(at: modelsRoot, withIntermediateDirectories: true)
            let tmpRoot = modelsRoot.appendingPathComponent(".tmp", isDirectory: true)
            try fm.createDirectory(at: tmpRoot, withIntermediateDirectories: true)
            let stageDir = tmpRoot.appendingPathComponent("\(slug)-\(UUID().uuidString)", isDirectory: true)
            try fm.createDirectory(at: stageDir, withIntermediateDirectories: true)
            defer {
                try? fm.removeItem(at: stageDir)
                if (try? fm.contentsOfDirectory(atPath: tmpRoot.path).isEmpty) == true {
                    try? fm.removeItem(at: tmpRoot)
                }
            }

            for fname in requiredFiles {
                try fm.copyItem(
                    at: bundlePack.appendingPathComponent(fname),
                    to: stageDir.appendingPathComponent(fname)
                )
            }

            if fm.fileExists(atPath: destPack.path) {
                let backupDir = tmpRoot.appendingPathComponent(
                    "\(slug)-backup-\(UUID().uuidString)", isDirectory: true)
                defer { try? fm.removeItem(at: backupDir) }
                try fm.moveItem(at: destPack, to: backupDir)
                do {
                    try fm.moveItem(at: stageDir, to: destPack)
                } catch {
                    try? fm.moveItem(at: backupDir, to: destPack)
                    throw error
                }
            } else {
                try fm.moveItem(at: stageDir, to: destPack)
            }
        } catch {
            // Non-fatal: missing/unwritable bundle hydration leaves modelsRoot untouched.
        }
    }
}
