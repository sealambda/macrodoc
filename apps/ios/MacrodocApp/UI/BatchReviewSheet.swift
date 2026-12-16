// SPDX-License-Identifier: MPL-2.0
import SwiftUI

/// Page reorder, non-destructive `Profile A <-> Profile B` toggle,
/// `NEEDS_REVIEW` amber badge, and inert barcode confirmation.
public struct BatchReviewSheet: View {
    @ObservedObject var camera: CameraSessionController
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var syncScheduler: SyncScheduler
    @Environment(\.dismiss) private var dismiss

    @State private var pendingHttpsURL: URL?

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
                        HStack(spacing: 12) {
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

                            VStack(alignment: .leading, spacing: 4) {
                                HStack(spacing: 6) {
                                    Text("Page \(page.pageIndex)")
                                        .font(.headline)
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

                            Button(page.profile == .profileAMrc ? "Switch B" : "Switch A") {
                                camera.toggleProfileForPage(page.id)
                            }
                            .buttonStyle(.bordered)
                            .font(.caption.weight(.semibold))
                        }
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
                    Button("Save PDF/A-2b") {
                        let target = syncScheduler.preferredOutboxTarget()
                        Task {
                            if await camera.saveCurrentBatchAsPdfA(
                                keystore: keystore,
                                targetId: target.targetId,
                                targetKind: target.targetKind
                            ) != nil {
                                syncScheduler.kickImmediateBackgroundFlush()
                            }
                        }
                        dismiss()
                    }
                    .disabled(camera.capturedPages.isEmpty)
                }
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
}
