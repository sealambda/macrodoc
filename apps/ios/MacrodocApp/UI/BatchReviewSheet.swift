// SPDX-License-Identifier: MPL-2.0
import SwiftUI

/// Page reorder, non-destructive `Profile A <-> Profile B` toggle,
/// pixel-aligned Hold-to-Compare preview, `NEEDS_REVIEW` amber badge, and inert barcode confirmation.
public struct BatchReviewSheet: View {
    @ObservedObject var camera: CameraSessionController
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var syncScheduler: SyncScheduler
    @Environment(\.dismiss) private var dismiss

    @State private var pendingHttpsURL: URL?
    @State private var comparingPage: CapturedPageItem?
    @State private var croppingPage: CapturedPageItem?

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
        NavigationStack {
            List {
                if !camera.hasOcrPackInstalled {
                    Section {
                        Label(
                            "No OCR pack installed — saved PDF will have no searchable text layer.",
                            systemImage: "text.magnifyingglass"
                        )
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    }
                }
                if camera.capturedPages.contains(where: \.needsReview) {
                    Section {
                        HStack(spacing: 10) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundStyle(.orange)
                            VStack(alignment: .leading, spacing: 2) {
                                Text("NEEDS_REVIEW · Unverified OCR Tokens")
                                    .font(.subheadline.weight(.semibold))
                                Text(
                                    "Tagged macrodoc:ocr-review-needed. Verify amounts and digits before copying 3 Tr PDF text."
                                )
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            }
                        }
                        .padding(.vertical, 4)
                    }
                }

                Section("Pages (\(camera.capturedPages.count))") {
                    ForEach(camera.capturedPages) { page in
                        pageRow(page)
                    }
                    .onMove { src, dst in
                        camera.reorderPages(from: src, to: dst)
                    }
                }
            }
            .navigationTitle("Batch Review")
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    EditButton()
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Save") {
                        let target = syncScheduler.configuredSyncTarget()
                        Task {
                            if let summary = await camera.saveCurrentBatchAsPdfA(
                                keystore: keystore,
                                syncTarget: target
                            ), summary.jobId != nil {
                                syncScheduler.kickImmediateBackgroundFlush()
                            }
                        }
                        dismiss()
                    }
                    .disabled(camera.capturedPages.isEmpty)
                }
            }
            .sheet(item: $comparingPage) { page in
                PageCompareSheet(page: page, camera: camera)
            }
            .sheet(item: $croppingPage) { page in
                PageCropSheet(page: page, camera: camera)
            }
            .alert(
                "Open External HTTPS Barcode?",
                isPresented: Binding(
                    get: { pendingHttpsURL != nil },
                    set: { if !$0 { pendingHttpsURL = nil } }
                )
            ) {
                Button("Cancel", role: .cancel) { pendingHttpsURL = nil }
                Button("Open Host") {
                    if let url = pendingHttpsURL {
                        UIApplication.shared.open(url)
                    }
                    pendingHttpsURL = nil
                }
            } message: {
                if let url = pendingHttpsURL {
                    Text("Decoded ASCII/Punycode host: \(url.host ?? "unknown")\n\n\(url.absoluteString)")
                }
            }
        }
    }

    @ViewBuilder
    private func barcodeRow(_ barcode: InertBarcodeResult) -> some View {
        if let safeHttps = barcode.isSafeHttpsURL {
            Button {
                pendingHttpsURL = safeHttps
            } label: {
                Label(
                    "\(barcode.symbology): \(safeHttps.host ?? safeHttps.absoluteString)",
                    systemImage: "qrcode"
                )
                .font(.caption2)
            }
        } else {
            // Non-HTTPS schemes (`javascript:`, `file:`, `tel:`, etc.) render strictly inert (`§6.2(3)`).
            Text("[\(barcode.symbology) · Inert] \(barcode.rawPayload)")
                .font(.caption2.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(2)
        }
    }

    private func pageRow(_ page: CapturedPageItem) -> some View {
        HStack(spacing: 12) {
            Button {
                comparingPage = page
            } label: {
                ZStack(alignment: .bottomTrailing) {
                    if let thumb = page.thumbnail {
                        Image(uiImage: thumb)
                            .resizable()
                            .scaledToFill()
                            .frame(width: 52, height: 68)
                            .clipShape(RoundedRectangle(cornerRadius: 6))
                    } else {
                        RoundedRectangle(cornerRadius: 6)
                            .fill(.secondary.opacity(0.2))
                            .frame(width: 52, height: 68)
                    }
                    Image(systemName: "rectangle.on.rectangle")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(3)
                        .background(.black.opacity(0.65), in: RoundedRectangle(cornerRadius: 4))
                        .padding(3)
                }
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Compare Page \(page.pageIndex) Original vs Processed")

            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 6) {
                    Text("Page \(page.pageIndex)")
                        .font(.headline)
                    if !page.isCropped {
                        Text("Not Cropped")
                            .font(.caption2.weight(.bold))
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color.yellow.opacity(0.24), in: Capsule())
                            .foregroundStyle(.orange)
                    }
                    if page.needsReview {
                        Text("NEEDS_REVIEW")
                            .font(.caption2.weight(.bold))
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(Color.orange.opacity(0.22), in: Capsule())
                            .foregroundStyle(.orange)
                    }
                }
                Text(page.profile.label)
                    .font(.caption)
                    .foregroundStyle(.secondary)

                ForEach(page.detectedBarcodes) { barcode in
                    barcodeRow(barcode)
                }
            }

            Spacer()

            VStack(alignment: .trailing, spacing: 6) {
                HStack(spacing: 6) {
                    Button("Crop") {
                        croppingPage = page
                    }
                    .buttonStyle(.bordered)
                    .font(.caption2.weight(.semibold))

                    Button("Compare") {
                        comparingPage = page
                    }
                    .buttonStyle(.bordered)
                    .font(.caption2.weight(.semibold))
                }

                Button(page.profile == .profileAMrc ? "Original" : "Scan") {
                    camera.toggleProfileForPage(page.id)
                }
                .buttonStyle(.bordered)
                .font(.caption2.weight(.semibold))
            }
        }
    }
}

/// Full-bleed pixel-aligned Hold-to-Compare preview (`Before` vs `After` sampled through the
/// page's backward displacement grid) releasing pinned Rust buffers immediately on dismiss.
private struct PageCompareSheet: View {
    let page: CapturedPageItem
    @ObservedObject var camera: CameraSessionController
    @Environment(\.dismiss) private var dismiss

    @State private var originalImage: UIImage?
    @State private var processedImage: UIImage?
    @State private var isHoldingOriginal = false
    @State private var isLoading = true

    var body: some View {
        NavigationStack {
            ZStack {
                Color.black.ignoresSafeArea()

                if isLoading {
                    ProgressView("Rendering aligned comparison...")
                        .tint(.white)
                        .foregroundStyle(.white)
                } else if let active = (isHoldingOriginal ? originalImage : processedImage)
                    ?? processedImage ?? originalImage
                {
                    Image(uiImage: active)
                        .resizable()
                        .scaledToFit()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .contentShape(Rectangle())
                        .gesture(
                            DragGesture(minimumDistance: 0)
                                .onChanged { _ in
                                    if !isHoldingOriginal {
                                        isHoldingOriginal = true
                                    }
                                }
                                .onEnded { _ in
                                    isHoldingOriginal = false
                                }
                        )
                } else {
                    Text("Comparison preview unavailable for this page.")
                        .foregroundStyle(.secondary)
                }

                VStack {
                    HStack(spacing: 8) {
                        Text(isHoldingOriginal ? "Original" : page.profile.label)
                            .font(.caption.weight(.bold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 6)
                            .background(
                                (isHoldingOriginal ? Color.orange : Color.green).opacity(0.85),
                                in: Capsule()
                            )
                        if !page.isCropped {
                            Text("Not Cropped")
                                .font(.caption.weight(.bold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 6)
                                .background(Color.orange.opacity(0.85), in: Capsule())
                        }
                    }
                    .padding(.top, 12)

                    Spacer()

                    Text("Press and hold anywhere on the page to view Original")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.white.opacity(0.9))
                        .padding(.horizontal, 14)
                        .padding(.vertical, 7)
                        .background(.black.opacity(0.6), in: Capsule())
                        .padding(.bottom, 20)
                }
                .allowsHitTesting(false)
            }
            .navigationTitle("Page \(page.pageIndex) Compare")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .task {
                isLoading = true
                let pair = await camera.loadComparePair(pageHandle: page.id)
                originalImage = pair.before
                processedImage = pair.after
                isLoading = false
            }
            .onDisappear {
                originalImage = nil
                processedImage = nil
                camera.releaseCompareCache(pageHandle: page.id)
            }
        }
    }
}

/// Interactive 4-corner display-space crop editor over the upright uncropped source proxy.
private struct PageCropSheet: View {
    let page: CapturedPageItem
    @ObservedObject var camera: CameraSessionController
    @Environment(\.dismiss) private var dismiss

    @State private var proxyImage: UIImage?
    @State private var corners: [CGPoint] = [
        CGPoint(x: 0.05, y: 0.05),
        CGPoint(x: 0.95, y: 0.05),
        CGPoint(x: 0.05, y: 0.95),
        CGPoint(x: 0.95, y: 0.95),
    ]
    @State private var isLoading = true
    @State private var isApplying = false
    @State private var errorNotice: String?

    var body: some View {
        NavigationStack {
            ZStack {
                Color.black.ignoresSafeArea()
                if isLoading {
                    ProgressView("Loading page...")
                        .tint(.white)
                        .foregroundStyle(.white)
                } else if let image = proxyImage {
                    cropCanvas(image: image)
                } else {
                    Text("Source preview unavailable for this page.")
                        .foregroundStyle(.secondary)
                }
                if let errorNotice {
                    VStack {
                        Spacer()
                        Text(errorNotice)
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(Color.red.opacity(0.85), in: Capsule())
                            .padding(.bottom, 20)
                    }
                }
            }
            .navigationTitle("Crop Page \(page.pageIndex)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .bottomBar) {
                    Button("Reset Full Frame") {
                        corners = [
                            CGPoint(x: 0.02, y: 0.02),
                            CGPoint(x: 0.98, y: 0.02),
                            CGPoint(x: 0.02, y: 0.98),
                            CGPoint(x: 0.98, y: 0.98),
                        ]
                    }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Apply") {
                        Task {
                            isApplying = true
                            errorNotice = nil
                            let ok = await camera.applyCornerOverride(
                                pageHandle: page.id, cornersDisplayUV: corners)
                            isApplying = false
                            if ok {
                                dismiss()
                            } else {
                                errorNotice = "Corners must form a valid non-overlapping quad."
                            }
                        }
                    }
                    .disabled(isLoading || isApplying || proxyImage == nil)
                }
            }
            .task {
                isLoading = true
                let loaded = await camera.loadSourceProxyAndQuad(pageHandle: page.id)
                proxyImage = loaded.image
                if loaded.cornersDisplayUV.count == 4 {
                    corners = loaded.cornersDisplayUV
                }
                isLoading = false
            }
        }
    }

    private func cropCanvas(image: UIImage) -> some View {
        GeometryReader { geo in
            let iw = max(image.size.width, 1)
            let ih = max(image.size.height, 1)
            let scale = min(geo.size.width / iw, geo.size.height / ih)
            let drawW = iw * scale
            let drawH = ih * scale
            let originX = (geo.size.width - drawW) * 0.5
            let originY = (geo.size.height - drawH) * 0.5

            ZStack(alignment: .topLeading) {
                Image(uiImage: image)
                    .resizable()
                    .frame(width: drawW, height: drawH)
                    .position(x: originX + drawW * 0.5, y: originY + drawH * 0.5)

                Path { path in
                    guard corners.count == 4 else { return }
                    let order = [0, 1, 3, 2]
                    for (step, idx) in order.enumerated() {
                        let pt = CGPoint(
                            x: originX + corners[idx].x * drawW,
                            y: originY + corners[idx].y * drawH
                        )
                        if step == 0 {
                            path.move(to: pt)
                        } else {
                            path.addLine(to: pt)
                        }
                    }
                    path.closeSubpath()
                }
                .stroke(Color.cyan, style: StrokeStyle(lineWidth: 2.5, lineJoin: .round))

                ForEach(0..<4, id: \.self) { idx in
                    let pos = CGPoint(
                        x: originX + corners[idx].x * drawW,
                        y: originY + corners[idx].y * drawH
                    )
                    Circle()
                        .fill(Color.cyan.opacity(0.35))
                        .overlay(Circle().stroke(Color.white, lineWidth: 2.5))
                        .frame(width: 36, height: 36)
                        .position(pos)
                        .gesture(
                            DragGesture(minimumDistance: 0)
                                .onChanged { value in
                                    let u = min(max((value.location.x - originX) / drawW, 0.0), 1.0)
                                    let v = min(max((value.location.y - originY) / drawH, 0.0), 1.0)
                                    corners[idx] = CGPoint(x: u, y: v)
                                }
                        )
                }
            }
        }
        .padding(16)
    }
}
