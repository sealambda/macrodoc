// SPDX-License-Identifier: MPL-2.0
@preconcurrency import AVFoundation
import SwiftUI
import UIKit
import UniformTypeIdentifiers

public struct StagedPackBundle: Identifiable, Equatable, Sendable {
    public var id: String { archiveURL.path }
    public let packId: String
    public let archiveURL: URL
    public let manifestURL: URL
    public let pubkeyURL: URL?
    public let sizeBytes: UInt64
}

/// Canonical Model Pack IDs (`core-cv` + `ppocrv5-base`).
public enum KnownModelPackId: String, CaseIterable, Identifiable {
    case coreCv = "core-cv"
    case ppocrv5Base = "ppocrv5-base"

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .coreCv: return "Core CV (DocSeg-320 + UVDoc-65x45)"
        case .ppocrv5Base: return "PP-OCRv5 Base + DocLayout"
        }
    }
}

public struct ModelPacksSection: View {
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var camera: CameraSessionController
    @ObservedObject var syncScheduler: SyncScheduler

    @State private var pairingUriInput: String = ""
    @State private var showQrScanner: Bool = false
    @State private var showPackFileImporter: Bool = false

    public init(
        keystore: IosKeystoreBridge,
        camera: CameraSessionController,
        syncScheduler: SyncScheduler
    ) {
        self.keystore = keystore
        self.camera = camera
        self.syncScheduler = syncScheduler
    }

    public var body: some View {
        Section {
            GlassEffectContainer(spacing: 10) {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Label("Model Packs (Signed Offline/LAN)", systemImage: "shippingbox.fill")
                            .font(.subheadline.weight(.semibold))
                        Spacer()
                        Text(syncScheduler.isOnWifiUnmetered ? "Wi-Fi Unmetered" : "Metered (Wi-Fi required)")
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .foregroundStyle(syncScheduler.isOnWifiUnmetered ? .green : .orange)
                            .glassEffect(.regular, in: Capsule())
                    }

                    HStack(spacing: 8) {
                        TextField("macrodoc-packs://http://...", text: $pairingUriInput)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .keyboardType(.URL)
                            .font(.caption.monospaced())
                            .textFieldStyle(.roundedBorder)

                        Button("Pair") {
                            syncScheduler.pairFromUri(pairingUriInput)
                        }
                        .buttonStyle(.bordered)
                        .disabled(
                            pairingUriInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                                || syncScheduler.isPackBusy)

                        Button {
                            camera.stopCamera()
                            showQrScanner = true
                        } label: {
                            Image(systemName: "qrcode.viewfinder")
                                .font(.body)
                                .padding(6)
                        }
                        .glassEffect(.regular, in: Circle())
                    }

                    if !syncScheduler.packCatalogUrl.isEmpty {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("Catalog: \(syncScheduler.packCatalogUrl)")
                                .font(.caption2.monospaced())
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Text(
                                "Key: \(syncScheduler.effectivePackPubkey.isEmpty ? "<unset>" : String(syncScheduler.effectivePackPubkey.prefix(24)) + "...")"
                            )
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                        }
                    }

                    HStack(spacing: 8) {
                        Button("Fetch LAN Catalog") {
                            syncScheduler.fetchLanCatalog()
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(
                            syncScheduler.isPackBusy || syncScheduler.packCatalogUrl.isEmpty
                                || !syncScheduler.isOnWifiUnmetered)

                        Button("Import Files") {
                            showPackFileImporter = true
                        }
                        .buttonStyle(.bordered)
                        .disabled(syncScheduler.isPackBusy)

                        Button("USB-C Scan") {
                            syncScheduler.scanUsbPackStaging()
                        }
                        .buttonStyle(.bordered)
                        .disabled(syncScheduler.isPackBusy)
                    }
                    .font(.caption)

                    if !syncScheduler.stagedUsbPackBundles.isEmpty {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("USB-C PackStaging (\(syncScheduler.stagedUsbPackBundles.count))")
                                .font(.caption.weight(.semibold))
                            ForEach(syncScheduler.stagedUsbPackBundles) { bundle in
                                HStack {
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(bundle.packId)
                                            .font(.caption.monospaced())
                                        Text(
                                            ByteCountFormatter.string(
                                                fromByteCount: Int64(bundle.sizeBytes), countStyle: .file)
                                        )
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    Button("Install") {
                                        syncScheduler.installStagedBundle(bundle)
                                    }
                                    .buttonStyle(.bordered)
                                    .font(.caption2)
                                    .disabled(syncScheduler.isPackBusy)
                                }
                            }
                        }
                        .padding(8)
                        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if !syncScheduler.packStatusNotice.isEmpty {
                        Text(syncScheduler.packStatusNotice)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(.vertical, 4)
            }

            ForEach(KnownModelPackId.allCases) { known in
                let installed = syncScheduler.modelPacks.first(where: { $0.packId == known.rawValue })
                let lanEntry = syncScheduler.lanCatalogEntries.first(where: { $0.packId == known.rawValue })
                let isInstalled = (installed?.installed == true) || (lanEntry?.installed == true)

                VStack(alignment: .leading, spacing: 6) {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(known.displayName)
                                .font(.subheadline.weight(.medium))
                            Text(known.rawValue)
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        if isInstalled {
                            Text(
                                ByteCountFormatter.string(
                                    fromByteCount: Int64(
                                        installed?.totalBytes ?? lanEntry?.archiveBytes ?? 0),
                                    countStyle: .file)
                            )
                            .font(.caption2.weight(.semibold))
                            .foregroundStyle(.green)
                        } else if let lanEntry {
                            Text(
                                ByteCountFormatter.string(
                                    fromByteCount: Int64(lanEntry.archiveBytes), countStyle: .file)
                            )
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                        } else {
                            Text("Air-Gapped")
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }

                    HStack(spacing: 8) {
                        Button(isInstalled ? "Re-verify" : "Install LAN") {
                            if isInstalled {
                                syncScheduler.reverifyPack(packId: known.rawValue)
                            } else {
                                syncScheduler.installPackFromLan(packId: known.rawValue)
                            }
                        }
                        .buttonStyle(.bordered)
                        .disabled(
                            syncScheduler.isPackBusy
                                || (!isInstalled && (!syncScheduler.isOnWifiUnmetered || lanEntry == nil)))

                        if isInstalled {
                            Button("Remove", role: .destructive) {
                                syncScheduler.removeModelPack(packId: known.rawValue)
                            }
                            .buttonStyle(.bordered)
                            .disabled(syncScheduler.isPackBusy)
                        }

                        Spacer()
                        if let lanEntry {
                            Text(lanEntry.spdxLicense)
                                .font(.caption2)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .font(.caption2)
                }
                .padding(.vertical, 2)
            }
        } header: {
            Text("Model Packs")
        }
        .sheet(
            isPresented: $showQrScanner,
            onDismiss: {
                camera.startCameraIfAuthorized()
            }
        ) {
            PackQrScannerSheet { scannedValue in
                showQrScanner = false
                pairingUriInput = scannedValue
                syncScheduler.pairFromUri(scannedValue)
            } onCancel: {
                showQrScanner = false
            }
        }
        .fileImporter(
            isPresented: $showPackFileImporter,
            allowedContentTypes: [.item],
            allowsMultipleSelection: true
        ) { result in
            switch result {
            case .success(let urls):
                syncScheduler.installPackFromImportedURLs(urls)
            case .failure(let err):
                syncScheduler.packStatusNotice = "File import failed: \(err.localizedDescription)"
            }
        }
        .onAppear {
            syncScheduler.loadSavedPackPairing()
            syncScheduler.scanUsbPackStaging()
        }
    }
}

private struct PackQrScannerSheet: View {
    let onScanned: (String) -> Void
    let onCancel: () -> Void

    var body: some View {
        NavigationStack {
            ZStack {
                PackQrCameraPreview(onScanned: onScanned)
                    .ignoresSafeArea()

                VStack {
                    Spacer()
                    Text("Point camera at `m-services packs-up` QR code")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .glassEffect(.regular, in: Capsule())
                        .padding(.bottom, 28)
                }
            }
            .navigationTitle("Scan Pack Pairing QR")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: onCancel)
                }
            }
        }
    }
}

private struct PackQrCameraPreview: UIViewRepresentable {
    let onScanned: (String) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onScanned: onScanned)
    }

    func makeUIView(context: Context) -> QrPreviewContainerView {
        let view = QrPreviewContainerView()
        context.coordinator.startSession(in: view)
        return view
    }

    func updateUIView(_ uiView: QrPreviewContainerView, context: Context) {}

    static func dismantleUIView(_ uiView: QrPreviewContainerView, coordinator: Coordinator) {
        coordinator.stopSession()
    }

    final class QrPreviewContainerView: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var previewLayer: AVCaptureVideoPreviewLayer? { layer as? AVCaptureVideoPreviewLayer }
    }

    // SAFETY: Mutable `didEmit`/`session` are confined to serial `queue`; callback runs on `@MainActor`.
    final class Coordinator: NSObject, AVCaptureMetadataOutputObjectsDelegate, @unchecked Sendable {
        private let onScanned: (String) -> Void
        private let session = AVCaptureSession()
        private let queue = DispatchQueue(label: "com.sealambda.macrodoc.pack.qr")
        private var didEmit = false

        init(onScanned: @escaping (String) -> Void) {
            self.onScanned = onScanned
        }

        @MainActor
        func startSession(in view: QrPreviewContainerView) {
            view.previewLayer?.session = session
            view.previewLayer?.videoGravity = .resizeAspectFill
            let status = AVCaptureDevice.authorizationStatus(for: .video)
            guard status == .authorized || status == .notDetermined else { return }

            queue.async { [session] in
                guard session.inputs.isEmpty,
                    let device = AVCaptureDevice.default(for: .video),
                    let input = try? AVCaptureDeviceInput(device: device),
                    session.canAddInput(input)
                else {
                    return
                }
                session.beginConfiguration()
                session.addInput(input)
                let output = AVCaptureMetadataOutput()
                if session.canAddOutput(output) {
                    session.addOutput(output)
                    output.setMetadataObjectsDelegate(self, queue: self.queue)
                    if output.availableMetadataObjectTypes.contains(.qr) {
                        output.metadataObjectTypes = [.qr]
                    }
                }
                session.commitConfiguration()
                session.startRunning()
            }
        }

        func stopSession() {
            queue.async { [session] in
                if session.isRunning {
                    session.stopRunning()
                }
            }
        }

        nonisolated func metadataOutput(
            _ output: AVCaptureMetadataOutput,
            didOutput metadataObjects: [AVMetadataObject],
            from connection: AVCaptureConnection
        ) {
            guard !didEmit,
                let readable = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
                readable.type == .qr,
                let text = readable.stringValue?.trimmingCharacters(in: .whitespacesAndNewlines),
                !text.isEmpty
            else {
                return
            }
            didEmit = true
            session.stopRunning()
            let callback = onScanned
            Task { @MainActor in
                callback(text)
            }
        }
    }
}
