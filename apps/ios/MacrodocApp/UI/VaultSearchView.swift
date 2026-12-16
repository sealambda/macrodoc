// SPDX-License-Identifier: MPL-2.0
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// Encrypted vault search, 60s local-only clipboard, POSIX FD PDF export,
/// and `KEK_recovery` `.mdocbackup` onboarding / `-25300` restore.
/// Zero Spotlight search indexing or `NSUserActivity` linkage.
public struct VaultSearchView: View {
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var camera: CameraSessionController

    @State private var query: String = ""
    @State private var vaultStatus: FfiVaultStatus?
    @State private var hits: [FfiSearchHit] = []
    @State private var statusMessage: String?

    @State private var generatedRecoveryHex: String = ""
    @State private var restoreRecoveryHex: String = ""
    @State private var showRestoreFilePicker = false
    @State private var showBackupExporter = false
    @State private var exportBackupArchive: BackupArchiveTransferable?
    @State private var exportedPdfURL: URL?
    @State private var showShareExport = false

    public init(keystore: IosKeystoreBridge, camera: CameraSessionController) {
        self.keystore = keystore
        self.camera = camera
    }

    public var body: some View {
        NavigationStack {
            List {
                if keystore.needsRecoveryPrompt
                    || (keystore.environment.isSideloadBuild && !keystore.recoveryConfigured)
                {
                    Section("Emergency Recovery (KEK_recovery)") {
                        if keystore.needsRecoveryPrompt {
                            Label(
                                "Keychain item missing (errSecItemNotFound -25300). Restore from .mdocbackup.",
                                systemImage: "key.slash.fill"
                            )
                            .foregroundStyle(.orange)
                            .font(.caption)
                        } else {
                            Text(
                                "Sideloaded apps lose Keychain keys on 7-day expiry or Apple ID rotation. Export KEK_recovery + .mdocbackup now."
                            )
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        }

                        if !generatedRecoveryHex.isEmpty {
                            VStack(alignment: .leading, spacing: 6) {
                                Text(generatedRecoveryHex)
                                    .font(.caption2.monospaced())
                                    .textSelection(.enabled)
                                Button("Copy Key (60s Local-Only)") {
                                    copySensitiveString(generatedRecoveryHex)
                                }
                                .font(.caption.weight(.semibold))
                            }
                        }

                        HStack {
                            Button("Generate & Export .mdocbackup") {
                                exportNewBackup()
                            }
                            .buttonStyle(.borderedProminent)
                            .font(.caption)

                            Spacer()

                            Button("Restore .mdocbackup") {
                                showRestoreFilePicker = true
                            }
                            .buttonStyle(.bordered)
                            .font(.caption)
                        }

                        if !restoreRecoveryHex.isEmpty || keystore.needsRecoveryPrompt {
                            TextField("64-hex KEK_recovery to restore", text: $restoreRecoveryHex)
                                .font(.caption.monospaced())
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                        }
                    }
                }

                Section("Vault Status") {
                    HStack {
                        Label(
                            keystore.isUnlocked ? "Unlocked (WhenUnlocked)" : "Locked (0s Zeroized)",
                            systemImage: keystore.isUnlocked ? "lock.open.fill" : "lock.fill"
                        )
                        .foregroundStyle(keystore.isUnlocked ? .green : .secondary)

                        Spacer()

                        Button(keystore.isUnlocked ? "Lock Now" : "Unlock") {
                            if keystore.isUnlocked {
                                keystore.lockVaultImmediately()
                                hits.removeAll()
                            } else {
                                keystore.unlockOrProvisionVault()
                                refreshVault()
                            }
                        }
                        .buttonStyle(.bordered)
                    }

                    if let status = vaultStatus {
                        HStack {
                            Text("Docs: \(status.documentCount)")
                            Spacer()
                            Text("Evicted: \(status.evictedCount)")
                            Spacer()
                            Text(
                                "CAS: \(ByteCountFormatter.string(fromByteCount: Int64(status.residentBlobBytes), countStyle: .file))"
                            )
                        }
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                    }

                    if let msg = statusMessage ?? keystore.lastKeystoreNotice {
                        Text(msg)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }

                Section("Vault Search (FTS5 + Metadata)") {
                    HStack {
                        TextField("Search documents, totals, IBANs...", text: $query)
                            .textFieldStyle(.roundedBorder)
                            .onSubmit { runSearch() }
                        Button("Search") { runSearch() }
                            .buttonStyle(.bordered)
                    }

                    ForEach(hits, id: \.docId) { hit in
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Text(hit.title)
                                    .font(.headline)
                                Spacer()
                                if hit.needsReview {
                                    Text("NEEDS_REVIEW")
                                        .font(.caption2.weight(.bold))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(Color.orange.opacity(0.22), in: Capsule())
                                        .foregroundStyle(.orange)
                                }
                                if !hit.localPdfResident {
                                    Text("EVICTED")
                                        .font(.caption2.weight(.bold))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(Color.blue.opacity(0.18), in: Capsule())
                                        .foregroundStyle(.blue)
                                }
                            }
                            Text("\(hit.docDate) · \(hit.snippet)")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            HStack(spacing: 12) {
                                Button("Copy Snippet (60s)") {
                                    copySensitiveString(hit.snippet)
                                }
                                .font(.caption2)

                                Button("Export PDF (FD)") {
                                    exportDocumentViaFd(docId: hit.docId)
                                }
                                .font(.caption2)
                            }
                        }
                        .padding(.vertical, 2)
                    }
                }
            }
            .navigationTitle("Encrypted Vault")
            .onAppear {
                refreshVault()
            }
            .fileImporter(
                isPresented: $showRestoreFilePicker,
                allowedContentTypes: [.data],
                allowsMultipleSelection: false
            ) { result in
                if case .success(let urls) = result, let url = urls.first {
                    let scoped = url.startAccessingSecurityScopedResource()
                    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                    do {
                        try keystore.restoreFromRecoveryBackup(at: url, recoveryKeyHex: restoreRecoveryHex)
                        statusMessage = "Restored vault keys from .mdocbackup."
                        refreshVault()
                    } catch {
                        statusMessage = error.localizedDescription
                    }
                }
            }
            .fileExporter(
                isPresented: $showBackupExporter,
                item: exportBackupArchive,
                contentTypes: [.data],
                defaultFilename: "macrodoc-recovery.mdocbackup"
            ) { result in
                if let url = exportBackupArchive?.fileURL {
                    try? FileManager.default.removeItem(at: url)
                }
                exportBackupArchive = nil
                if case .success = result {
                    statusMessage = "Exported encrypted .mdocbackup."
                }
            }
            .sheet(
                isPresented: $showShareExport,
                onDismiss: {
                    if let url = exportedPdfURL {
                        try? FileManager.default.removeItem(at: url)
                        exportedPdfURL = nil
                    }
                }
            ) {
                if let url = exportedPdfURL {
                    ActivityShareSheet(items: [url])
                }
            }
        }
    }

    private func refreshVault() {
        vaultStatus = try? macrodocControlVaultStatus(vaultRoot: keystore.roots.vaultRoot.path)
    }

    private func runSearch() {
        do {
            hits = try macrodocControlSearchVault(
                vaultRoot: keystore.roots.vaultRoot.path,
                query: query,
                limit: 25
            )
            statusMessage = hits.isEmpty ? "No matches." : nil
        } catch {
            statusMessage = error.localizedDescription
        }
    }

    /// 60-second local-only clipboard blocking Universal Clipboard relay.
    private func copySensitiveString(_ text: String) {
        UIPasteboard.general.setItems(
            [["public.utf8-plain-text": text]],
            options: [
                .localOnly: true,
                .expirationDate: Date().addingTimeInterval(60),
            ]
        )
        statusMessage = "Copied locally (auto-expires in 60s, Universal Clipboard disabled)."
    }

    private func exportDocumentViaFd(docId: String) {
        if let prev = exportedPdfURL {
            try? FileManager.default.removeItem(at: prev)
            exportedPdfURL = nil
        }
        let destURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("export_\(docId).pdf")
        do {
            let byteCount = try macrodocControlExportVaultPdf(
                vaultRoot: keystore.roots.vaultRoot.path,
                docId: docId,
                outPath: destURL.path
            )
            exportedPdfURL = destURL
            showShareExport = true
            statusMessage =
                "Exported decrypted PDF (\(ByteCountFormatter.string(fromByteCount: Int64(byteCount), countStyle: .file)))."
        } catch {
            try? FileManager.default.removeItem(at: destURL)
            statusMessage = "Export failed: \(error.localizedDescription)"
        }
    }

    private func exportNewBackup() {
        do {
            let hex = try keystore.generateRecoveryKeyHex()
            generatedRecoveryHex = hex
            let tmp = FileManager.default.temporaryDirectory
                .appendingPathComponent("macrodoc-recovery-\(UUID().uuidString.prefix(8)).mdocbackup")
            try keystore.exportEncryptedBackup(to: tmp, recoveryKeyHex: hex)
            exportBackupArchive = BackupArchiveTransferable(fileURL: tmp)
            showBackupExporter = true
        } catch {
            statusMessage = error.localizedDescription
        }
    }
}

/// URL-backed `Transferable` streaming `.mdocbackup` archives without loading full-file `Data` onto the Swift heap.
public struct BackupArchiveTransferable: Transferable, Sendable {
    public let fileURL: URL

    public init(fileURL: URL) {
        self.fileURL = fileURL
    }

    public static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(exportedContentType: .data) { archive in
            SentTransferredFile(archive.fileURL)
        }
    }
}

private struct ActivityShareSheet: UIViewControllerRepresentable {
    let items: [Any]
    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: items, applicationActivities: nil)
    }
    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
