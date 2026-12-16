// SPDX-License-Identifier: MPL-2.0
import Foundation
import UIKit
import UniformTypeIdentifiers
import os

/// Pure-Swift `<= 28 MiB` Jetsam-safe Share Extension (`AGENTS.md §6`).
/// Never links `libmacrodoc_ffi.a` or initializes CV, GPU, OCR, or `SQLCipher`.
/// Streams shared PDFs via `NSItemProvider.loadFileRepresentation` and seals `MDOCHPK1`
/// directly with Apple `CryptoKit.HPKE` using `PK_ingress`.
@objc(ShareViewController)
public final class ShareViewController: UIViewController {
    private let statusLabel = UILabel()

    public override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        statusLabel.text = "Sealing to Macrodoc encrypted ingress..."
        statusLabel.textAlignment = .center
        statusLabel.numberOfLines = 0
        statusLabel.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(statusLabel)
        NSLayoutConstraint.activate([
            statusLabel.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            statusLabel.centerYAnchor.constraint(equalTo: view.centerYAnchor),
            statusLabel.leadingAnchor.constraint(greaterThanOrEqualTo: view.leadingAnchor, constant: 24),
            statusLabel.trailingAnchor.constraint(lessThanOrEqualTo: view.trailingAnchor, constant: -24),
        ])
    }

    public override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        processExtensionItems()
    }

    private func processExtensionItems() {
        guard let groupId = Bundle.main.object(forInfoDictionaryKey: "MacrodocAppGroupIdentifier") as? String,
            let groupURL = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: groupId)
        else {
            finishExtension(success: false, message: "App Group container unavailable.")
            return
        }

        let ingressDir = groupURL.appendingPathComponent("staged_ingress", isDirectory: true)
        try? FileManager.default.createDirectory(at: ingressDir, withIntermediateDirectories: true)
        let pkURL = ingressDir.appendingPathComponent("pk_ingress.pub", isDirectory: false)
        guard let pkData = try? Data(contentsOf: pkURL), pkData.count == 32 else {
            finishExtension(success: false, message: "Open Macrodoc once to initialize PK_ingress.")
            return
        }

        let items = extensionContext?.inputItems as? [NSExtensionItem] ?? []
        let providers = items.flatMap { $0.attachments ?? [] }
        guard !providers.isEmpty else {
            finishExtension(success: false, message: "No attachments found.")
            return
        }

        let group = DispatchGroup()
        let sealedCount = OSAllocatedUnfairLock(initialState: 0)

        for provider in providers {
            // The vault ingress only imports PDFs; anything else would be sealed and then rejected.
            let typeId = UTType.pdf.identifier
            guard provider.hasItemConformingToTypeIdentifier(typeId) else { continue }

            group.enter()
            // Strictly streaming file representation (never `loadDataRepresentation` in 120 MiB Jetsam cap).
            provider.loadFileRepresentation(forTypeIdentifier: typeId) { url, _ in
                defer { group.leave() }
                guard let url else { return }

                let destURL = ingressDir.appendingPathComponent(
                    "import_\(UUID().uuidString.lowercased()).hpke")
                do {
                    try HpkeIngressSealer.sealFile(
                        sourceURL: url,
                        recipientPublicKey: pkData,
                        destinationURL: destURL
                    )
                    sealedCount.withLock { $0 += 1 }
                } catch {
                    try? FileManager.default.removeItem(at: destURL)
                }
            }
        }

        group.notify(queue: .main) { [weak self] in
            let count = sealedCount.withLock { $0 }
            if count > 0 {
                self?.finishExtension(success: true, message: "Sealed \(count) item(s) to Macrodoc.")
            } else {
                self?.finishExtension(success: false, message: "Failed to seal attachment(s).")
            }
        }
    }

    private func finishExtension(success: Bool, message: String) {
        statusLabel.text = message
        if success {
            extensionContext?.completeRequest(returningItems: nil)
        } else {
            let err = NSError(
                domain: "com.sealambda.macrodoc.share", code: -1,
                userInfo: [NSLocalizedDescriptionKey: message])
            extensionContext?.cancelRequest(withError: err)
        }
    }
}
