// SPDX-License-Identifier: MPL-2.0
import AVFoundation
import AVKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

public struct ScannerView: View {
    @ObservedObject var camera: CameraSessionController
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var syncScheduler: SyncScheduler

    @State private var showBatchReview = false
    @State private var showVaultSheet = false
    @State private var showSyncSheet = false
    @State private var showDocumentImporter = false
    @State private var openBatchReviewAfterVault = false

    private var hasActiveOverlay: Bool {
        showBatchReview || showVaultSheet || showSyncSheet
    }

    public init(
        camera: CameraSessionController,
        keystore: IosKeystoreBridge,
        syncScheduler: SyncScheduler
    ) {
        self.camera = camera
        self.keystore = keystore
        self.syncScheduler = syncScheduler
    }

    public var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let h = geo.size.height

            ZStack {
                Color.black.ignoresSafeArea()

                // 4:3 clear optical viewfinder canvas (`0.08 H - 0.72 H`).
                VStack(spacing: 0) {
                    Spacer().frame(height: h * 0.08)
                    ZStack {
                        CameraPreviewSurface(
                            session: camera.session,
                            interaction: camera.makeCameraControlInteraction()
                        )
                        .aspectRatio(3.0 / 4.0, contentMode: .fit)
                        // Show exactly the 1.5x center ROI that `buildExternalFrame` crops for the engine.
                        .scaleEffect(1.5)
                        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .overlay {
                            MeshWireframeOverlay(
                                points: camera.hud.meshPointsUV, isGreen: camera.hud.autoShutterGreen)
                        }
                        .overlay(alignment: .bottom) {
                            if camera.hud.thumbTouchesInkMoat {
                                Label(
                                    "Finger overlaps text — move thumb off ink",
                                    systemImage: "hand.raised.fill"
                                )
                                .font(.caption.weight(.semibold))
                                .padding(.horizontal, 12)
                                .padding(.vertical, 6)
                                .glassEffect(.regular, in: Capsule())
                                .padding(.bottom, 10)
                            } else if camera.hud.glareClippedRatio > 0.10 {
                                Label(
                                    "Glare detected — tilt or tap shutter to capture anyway",
                                    systemImage: "sun.max.trianglebadge.exclamationmark"
                                )
                                .font(.caption.weight(.semibold))
                                .padding(.horizontal, 12)
                                .padding(.vertical, 6)
                                .glassEffect(.regular, in: Capsule())
                                .padding(.bottom, 10)
                            } else if camera.hud.marginThumbWarning {
                                Label(
                                    "Thumb on page margin — tap shutter to capture anyway",
                                    systemImage: "hand.raised"
                                )
                                .font(.caption.weight(.semibold))
                                .padding(.horizontal, 12)
                                .padding(.vertical, 6)
                                .glassEffect(.regular, in: Capsule())
                                .padding(.bottom, 10)
                            }
                        }
                    }
                    .frame(maxHeight: h * 0.62)
                    Spacer()
                }

                // Top non-modal telemetry bar (`y <= 0.08 H`)
                VStack {
                    topTelemetryBar
                        .padding(.horizontal, 14)
                        .padding(.top, 6)
                    Spacer()
                }

                // Bottom 32% one-handed thumb arc (`y >= 0.68 H`)
                VStack {
                    Spacer()
                    bottomThumbDeck(height: h * 0.30, width: w)
                }
            }
        }
        .onAppear {
            if !hasActiveOverlay {
                camera.resumeCaptureAfterOverlay()
            }
        }
        .onDisappear {
            camera.pauseCaptureForOverlay()
        }
        .onChange(of: hasActiveOverlay) { _, active in
            if active {
                camera.pauseCaptureForOverlay()
            } else {
                camera.resumeCaptureAfterOverlay()
            }
        }
        .sheet(isPresented: $showBatchReview) {
            BatchReviewSheet(camera: camera, keystore: keystore, syncScheduler: syncScheduler)
        }
        .sheet(
            isPresented: $showVaultSheet,
            onDismiss: {
                if openBatchReviewAfterVault {
                    openBatchReviewAfterVault = false
                    showBatchReview = true
                }
            }
        ) {
            VaultGalleryView(
                keystore: keystore,
                camera: camera,
                syncScheduler: syncScheduler,
                onOpenBatchReview: {
                    openBatchReviewAfterVault = true
                    showVaultSheet = false
                }
            )
        }
        .sheet(isPresented: $showSyncSheet) {
            SyncSettingsView(keystore: keystore, camera: camera, syncScheduler: syncScheduler)
        }
        .fileImporter(
            isPresented: $showDocumentImporter,
            allowedContentTypes: [.pdf, .image],
            allowsMultipleSelection: true
        ) { result in
            if case .success(let urls) = result {
                handleImportedURLs(urls)
            }
        }
    }

    private var topTelemetryBar: some View {
        GlassEffectContainer(spacing: 8) {
            HStack(spacing: 8) {
                Button {
                    showSyncSheet = true
                } label: {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(syncScheduler.pendingOutboxCount > 0 ? Color.orange : Color.green)
                            .frame(width: 7, height: 7)
                        Text(
                            syncScheduler.pendingOutboxCount > 0
                                ? "Outbox \(syncScheduler.pendingOutboxCount)"
                                : (syncScheduler.hasConfiguredSyncTarget ? "Synced" : "Local Vault")
                        )
                        .font(.caption.weight(.semibold))
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                }
                .glassEffect(.regular, in: Capsule())

                Button {
                    camera.activeProfile =
                        (camera.activeProfile == .profileAMrc) ? .profileBForensic : .profileAMrc
                } label: {
                    Text("\(camera.activeProfile.label) · 400 DPI")
                        .font(.caption.weight(.semibold))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                }
                .glassEffect(.regular, in: Capsule())

                Spacer()

                Text(String(format: "f/%.1f", camera.recommendedStopFNumber))
                    .font(.caption2.monospacedDigit())
                    .padding(.horizontal, 9)
                    .padding(.vertical, 6)
                    .glassEffect(.regular, in: Capsule())
            }
        }
        .foregroundStyle(.white)
    }

    private func bottomThumbDeck(height: CGFloat, width: CGFloat) -> some View {
        GlassEffectContainer(spacing: 12) {
            VStack(spacing: 12) {
                if let banner = camera.statusBanner {
                    Text(banner)
                        .font(.caption)
                        .foregroundStyle(.white)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 5)
                        .glassEffect(.regular, in: Capsule())
                }

                captureModeStrip

                // Primary Shutter & One-Tap Save Arc
                HStack(spacing: 18) {
                    Button {
                        showVaultSheet = true
                    } label: {
                        Image(systemName: keystore.isUnlocked ? "lock.open.doc" : "lock.doc")
                            .font(.title3)
                            .frame(width: 48, height: 48)
                    }
                    .glassEffect(.regular, in: Circle())

                    Button {
                        showDocumentImporter = true
                    } label: {
                        Image(systemName: "square.and.arrow.down")
                            .font(.title3)
                            .frame(width: 44, height: 44)
                    }
                    .accessibilityLabel("Import PDF or Image")
                    .glassEffect(.regular, in: Circle())

                    // Shutter Button (post-OIS gated indicator)
                    Button {
                        camera.triggerShutterIfStable(forceManual: true)
                    } label: {
                        ZStack {
                            Circle()
                                .strokeBorder(
                                    camera.hud.autoShutterGreen ? Color.green : Color.white, lineWidth: 4
                                )
                                .frame(width: 72, height: 72)
                            Circle()
                                .fill(camera.hud.autoShutterGreen ? Color.green.opacity(0.9) : Color.white)
                                .frame(width: 58, height: 58)
                        }
                    }

                    // Batch Counter / Review Morph Pill
                    Button {
                        showBatchReview = true
                    } label: {
                        HStack(spacing: 4) {
                            Text("\(camera.capturedPages.count)")
                                .font(.headline.monospacedDigit())
                            if camera.capturedPages.contains(where: \.needsReview) {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .foregroundStyle(.orange)
                                    .font(.caption)
                            }
                        }
                        .frame(minWidth: 48, minHeight: 48)
                        .padding(.horizontal, 8)
                    }
                    .glassEffect(.regular, in: Capsule())

                    // One-Tap Local-First "Save"
                    Button {
                        let target = syncScheduler.configuredSyncTarget()
                        Task {
                            if let summary = await camera.saveCurrentBatchAsPdfA(
                                keystore: keystore,
                                syncTarget: target
                            ), summary.jobId != nil {
                                syncScheduler.kickImmediateBackgroundFlush()
                            }
                        }
                    } label: {
                        Text("Save")
                            .font(.subheadline.weight(.bold))
                            .padding(.horizontal, 14)
                            .frame(height: 48)
                    }
                    .disabled(camera.capturedPages.isEmpty)
                    .glassEffect(.regular, in: Capsule())
                }
                .foregroundStyle(.white)

                HStack(spacing: 14) {
                    Toggle("Auto-Shutter", isOn: $camera.autoShutterEnabled)
                        .toggleStyle(.button)
                        .font(.caption.weight(.semibold))
                        .tint(camera.autoShutterEnabled ? .green : .gray)
                        .glassEffect(.regular, in: Capsule())
                }
                .foregroundStyle(.white)
            }
            .frame(maxWidth: width)
            .padding(.bottom, 14)
        }
        .frame(minHeight: height * 0.85, alignment: .bottom)
    }

    private var captureModeStrip: some View {
        // Capture Mode Strip (`Auto`, `Book 2-Page`, `2-Side ID`)
        HStack(spacing: 6) {
            ForEach(CaptureModePreset.allCases) { preset in
                Button {
                    camera.applyCaptureMode(preset)
                } label: {
                    Text(preset.title)
                        .font(.caption2.weight(camera.captureMode == preset ? .bold : .medium))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                }
                .foregroundStyle(camera.captureMode == preset ? .yellow : .white.opacity(0.85))
                .glassEffect(.regular, in: Capsule())
            }
        }
    }

    private func handleImportedURLs(_ urls: [URL]) {
        var sealedPdfs = 0
        var importedImages = 0
        for url in urls {
            if isImageImportURL(url) {
                if camera.ingestImportedImageURL(url) {
                    importedImages += 1
                }
            } else if sealSecurityScopedImport(url: url, roots: keystore.roots) != nil {
                sealedPdfs += 1
            }
        }
        if sealedPdfs > 0 {
            let drained = keystore.drainHpkeIngressIfUnlocked()
            camera.statusBanner =
                drained > 0
                ? "Sealed \(sealedPdfs) PDF(s) and ingested \(drained) into vault."
                : "Sealed \(sealedPdfs) PDF(s) to HPKE ingress."
        }
        if importedImages > 0 {
            showBatchReview = true
        }
    }
}

private struct CameraPreviewSurface: UIViewRepresentable {
    let session: AVCaptureSession
    let interaction: AVCaptureEventInteraction

    func makeUIView(context: Context) -> PreviewUIView {
        let view = PreviewUIView()
        view.previewLayer?.session = session
        view.previewLayer?.videoGravity = .resizeAspectFill
        view.addInteraction(interaction)
        return view
    }

    func updateUIView(_ uiView: PreviewUIView, context: Context) {
        if uiView.previewLayer?.session !== session {
            uiView.previewLayer?.session = session
        }
    }

    final class PreviewUIView: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var previewLayer: AVCaptureVideoPreviewLayer? { layer as? AVCaptureVideoPreviewLayer }
    }
}

private struct MeshWireframeOverlay: View {
    let points: [CGPoint]
    let isGreen: Bool

    var body: some View {
        Canvas { ctx, size in
            guard points.count == 16 * 12 else { return }
            var path = Path()
            let cols = 16
            let rows = 12
            for r in 0..<rows {
                for c in 0..<cols {
                    let pt = points[r * cols + c]
                    let mapped = CGPoint(x: pt.x * size.width, y: pt.y * size.height)
                    if c < cols - 1 {
                        let right = points[r * cols + (c + 1)]
                        path.move(to: mapped)
                        path.addLine(to: CGPoint(x: right.x * size.width, y: right.y * size.height))
                    }
                    if r < rows - 1 {
                        let down = points[(r + 1) * cols + c]
                        path.move(to: mapped)
                        path.addLine(to: CGPoint(x: down.x * size.width, y: down.y * size.height))
                    }
                }
            }
            ctx.stroke(path, with: .color((isGreen ? Color.green : Color.cyan).opacity(0.65)), lineWidth: 1.0)
        }
        .allowsHitTesting(false)
    }
}

/// Returns `true` when `url` resolves to an image UTType (and not a PDF).
public func isImageImportURL(_ url: URL) -> Bool {
    let scoped = url.startAccessingSecurityScopedResource()
    defer {
        if scoped { url.stopAccessingSecurityScopedResource() }
    }
    if let contentType = try? url.resourceValues(forKeys: [.contentTypeKey]).contentType {
        if contentType.conforms(to: .pdf) { return false }
        if contentType.conforms(to: .image) { return true }
    }
    if let extType = UTType(filenameExtension: url.pathExtension) {
        if extType.conforms(to: .pdf) { return false }
        return extType.conforms(to: .image)
    }
    return false
}

/// Seals a security-scoped file descriptor directly to `staged_ingress/*.hpke` *before* vault unlock.
@discardableResult
public func sealSecurityScopedImport(url: URL, roots: VaultStorageRoots) -> URL? {
    let scoped = url.startAccessingSecurityScopedResource()
    defer {
        if scoped { url.stopAccessingSecurityScopedResource() }
    }
    guard let pkData = try? Data(contentsOf: roots.ingressPublicKeyURL), pkData.count == 32 else {
        return nil
    }
    let srcFd = open(url.path, O_RDONLY)
    guard srcFd >= 0 else { return nil }
    defer { close(srcFd) }

    let destURL = roots.stagedIngressRoot.appendingPathComponent(
        "import_\(UUID().uuidString.lowercased()).hpke")
    let dstFd = open(destURL.path, O_WRONLY | O_CREAT | O_TRUNC, 0o600)
    guard dstFd >= 0 else { return nil }
    defer { close(dstFd) }

    let rc = pkData.withUnsafeBytes { raw in
        macrodoc_frame_plane_seal_import_fd_hpke(srcFd, raw.bindMemory(to: UInt8.self).baseAddress, dstFd)
    }
    if rc == 0 {
        return destURL
    }
    try? FileManager.default.removeItem(at: destURL)
    return nil
}
