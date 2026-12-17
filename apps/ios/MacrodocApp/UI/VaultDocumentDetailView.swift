// SPDX-License-Identifier: MPL-2.0
import PDFKit
import SwiftUI
import UIKit

/// Document Viewer (`D1` RAM-first `PDFKit` + `> 16 MiB` protected `view_tmp/` fallback),
/// lazy `240 px` page-1 WebP preview caching, `D2` Default-ON Clean Share (`3u -> 2u`),
/// and Metadata & Fields Inspector with `0s` vault-lock teardown.
public struct VaultDocumentDetailView: View {
    enum DetailTab: String, CaseIterable, Identifiable {
        case document = "Document"
        case details = "Details & Fields"
        var id: String { rawValue }
    }

    let docId: String
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var syncScheduler: SyncScheduler
    let onDocumentMutated: () -> Void

    @Environment(\.dismiss) private var dismiss

    @State private var activeTab: DetailTab = .document
    @State private var detail: FfiDocumentDetail?
    @State private var pdfDocument: PDFDocument?
    @State private var viewTempFileURL: URL?
    @State private var isLoadingPdf: Bool = false
    @State private var statusBanner: String?

    @State private var preparedShare: PreparedShareFile?
    /// Same file as `preparedShare`, which SwiftUI already cleared when the sheet calls `onDismiss`.
    @State private var shareFileOnDisk: PreparedShareFile?
    @State private var showDeleteConfirm: Bool = false
    @State private var lockObserverToken: UUID?
    @State private var pdfViewBox = WeakPdfViewBox()

    public init(
        docId: String,
        keystore: IosKeystoreBridge,
        syncScheduler: SyncScheduler,
        onDocumentMutated: @escaping () -> Void
    ) {
        self.docId = docId
        self.keystore = keystore
        self.syncScheduler = syncScheduler
        self.onDocumentMutated = onDocumentMutated
    }

    public var body: some View {
        VStack(spacing: 0) {
            Picker("View", selection: $activeTab) {
                ForEach(DetailTab.allCases) { tab in
                    Text(tab.rawValue).tag(tab)
                }
            }
            .pickerStyle(.segmented)
            .padding(.horizontal, 14)
            .padding(.vertical, 8)

            if let banner = statusBanner {
                Text(banner)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 14)
                    .padding(.bottom, 6)
            }

            if !keystore.isUnlocked {
                lockedPlaceholder
            } else if activeTab == .document {
                documentViewerPane
            } else if let detail {
                VaultMetadataInspectorView(
                    detail: detail,
                    keystore: keystore,
                    syncScheduler: syncScheduler,
                    onDetailUpdated: { updated in
                        self.detail = updated
                        onDocumentMutated()
                    },
                    onStatusMessage: { msg in
                        statusBanner = msg
                    },
                    onRequestSync: {
                        enqueueSyncForDocument()
                    },
                    onRequestDelete: {
                        showDeleteConfirm = true
                    }
                )
            } else {
                ProgressView("Loading document metadata...")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .navigationTitle(detail?.title ?? "Document")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if let detail, keystore.isUnlocked {
                    sharePrivacyMenu(for: detail)
                }
            }
        }
        .onAppear {
            registerLockObserver()
            loadDetailAndPdf()
        }
        .onDisappear {
            teardownViewerAndShare()
            if let token = lockObserverToken {
                keystore.removeWillLockHandler(token)
                lockObserverToken = nil
            }
        }
        .onChange(of: keystore.isUnlocked) { _, unlocked in
            if !unlocked {
                teardownViewerAndShare()
                detail = nil
            }
        }
        .sheet(
            item: $preparedShare,
            onDismiss: discardShareFile
        ) { share in
            ActivityShareSheet(items: [share.fileURL]) {
                share.cleanup()
            }
        }
        .alert("Delete Document Permanently?", isPresented: $showDeleteConfirm) {
            Button("Cancel", role: .cancel) {}
            Button("Delete", role: .destructive) {
                performDeleteDocument()
            }
        } message: {
            Text(
                "This securely erases the encrypted document record, FTS5 index, and unreferenced CAS blobs."
            )
        }
    }

    @ViewBuilder
    private var documentViewerPane: some View {
        if isLoadingPdf {
            ProgressView("Decrypting PDF in RAM...")
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else if let pdfDocument {
            VaultPdfKitView(document: pdfDocument, viewBox: pdfViewBox)
                .ignoresSafeArea(edges: .bottom)
        } else if detail?.localPdfResident == false {
            ContentUnavailableView(
                "PDF Evicted Locally",
                systemImage: "externaldrive.badge.minus",
                description: Text("This document's local PDF blob was evicted after remote sync.")
            )
        } else {
            ContentUnavailableView(
                "PDF Unavailable",
                systemImage: "doc.questionmark",
                description: Text(statusBanner ?? "Could not decrypt PDF from encrypted vault.")
            )
        }
    }

    private var lockedPlaceholder: some View {
        ContentUnavailableView(
            "Vault Locked",
            systemImage: "lock.fill",
            description: Text("Document closed.")
        )
    }

    @ViewBuilder
    private func sharePrivacyMenu(for detail: FfiDocumentDetail) -> some View {
        Menu {
            if detail.origin == .importPdf {
                Section("Imported PDF — shared unmodified (original file)") {
                    Button {
                        prepareAndPresentShare(detail: detail, mode: .fullOriginal)
                    } label: {
                        Label("Share Original Imported PDF", systemImage: "square.and.arrow.up")
                    }
                }
            } else {
                Section("Pre-Share Privacy (Default Clean)") {
                    Button {
                        prepareAndPresentShare(detail: detail, mode: .cleanCopy2u)
                    } label: {
                        Label(
                            "Share Clean Copy (PDF/A-2u, Metadata Stripped)",
                            systemImage: "shield.checkered"
                        )
                    }
                    Button {
                        prepareAndPresentShare(detail: detail, mode: .fullOriginal)
                    } label: {
                        Label(
                            "Share Full Original (Include Metadata & JSON)",
                            systemImage: "doc.badge.gearshape"
                        )
                    }
                }
            }
            Divider()
            Button {
                enqueueSyncForDocument()
            } label: {
                Label("Send to Sync Target", systemImage: "arrow.triangle.2.circlepath")
            }
            .disabled(!syncScheduler.hasConfiguredSyncTarget)

            Button(role: .destructive) {
                showDeleteConfirm = true
            } label: {
                Label("Delete Document", systemImage: "trash")
            }
        } label: {
            Image(systemName: "square.and.arrow.up")
        }
        .accessibilityLabel("Share or Manage Document")
    }

    private func registerLockObserver() {
        guard lockObserverToken == nil else { return }
        lockObserverToken = keystore.addWillLockHandler {
            teardownViewerAndShare()
            detail = nil
        }
    }

    private func teardownViewerAndShare() {
        pdfViewBox.view?.document = nil
        pdfDocument = nil
        if let tmp = viewTempFileURL {
            try? FileManager.default.removeItem(at: tmp)
            viewTempFileURL = nil
        }
        discardShareFile()
    }

    private func discardShareFile() {
        shareFileOnDisk?.cleanup()
        shareFileOnDisk = nil
        preparedShare = nil
    }

    private func loadDetailAndPdf() {
        guard keystore.isUnlocked else { return }
        let vaultRoot = keystore.roots.vaultRoot.path
        let id = docId
        let roots = keystore.roots
        isLoadingPdf = true

        Task {
            let detailRes: Result<FfiDocumentDetail?, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(
                        try macrodocControlGetDocumentDetail(vaultRoot: vaultRoot, docId: id))
                } catch {
                    return .failure(error)
                }
            }.value

            await MainActor.run {
                guard self.keystore.isUnlocked else {
                    self.isLoadingPdf = false
                    return
                }
                switch detailRes {
                case .success(let loaded):
                    self.detail = loaded
                    guard let loaded, loaded.localPdfResident else {
                        self.isLoadingPdf = false
                        return
                    }
                    self.loadPdfPayloadAsync(roots: roots, detail: loaded)
                case .failure(let err):
                    self.isLoadingPdf = false
                    self.statusBanner = err.localizedDescription
                }
            }
        }
    }

    private func loadPdfPayloadAsync(roots: VaultStorageRoots, detail: FfiDocumentDetail) {
        let id = detail.docId
        Task {
            let payloadRes: Result<VaultPdfPayload, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(try VaultPdfLoader.loadPayload(roots: roots, docId: id))
                } catch {
                    return .failure(error)
                }
            }.value

            await MainActor.run {
                self.isLoadingPdf = false
                guard self.keystore.isUnlocked else {
                    if case .success(.tempFile(let url)) = payloadRes {
                        try? FileManager.default.removeItem(at: url)
                    }
                    return
                }
                switch payloadRes {
                case .success(.ramData(let data)):
                    self.viewTempFileURL = nil
                    let doc = PDFDocument(data: data)
                    self.pdfDocument = doc
                    if let doc {
                        self.cacheLazyPreviewIfMissing(detail: detail, document: doc)
                    } else {
                        self.statusBanner = "PDFKit could not parse decrypted PDF."
                    }
                case .success(.tempFile(let url)):
                    self.viewTempFileURL = url
                    let doc = PDFDocument(url: url)
                    self.pdfDocument = doc
                    if let doc {
                        self.cacheLazyPreviewIfMissing(detail: detail, document: doc)
                    } else {
                        self.statusBanner = "PDFKit could not open streamed PDF."
                    }
                case .failure(let err):
                    self.statusBanner = err.localizedDescription
                }
            }
        }
    }

    private func cacheLazyPreviewIfMissing(detail: FfiDocumentDetail, document: PDFDocument) {
        guard detail.pagePreviewAvailable.first == false,
            let page = document.page(at: 0)
        else {
            return
        }
        let bounds = page.bounds(for: .mediaBox)
        let aspect = bounds.width > 0 && bounds.height > 0 ? (bounds.width / bounds.height) : 0.75
        let targetSize: CGSize =
            aspect >= 1.0
            ? CGSize(width: 240, height: max(16, 240 / aspect))
            : CGSize(width: max(16, 240 * aspect), height: 240)
        let thumbImg = page.thumbnail(of: targetSize, for: .mediaBox)
        let vaultRoot = keystore.roots.vaultRoot.path
        let id = detail.docId

        Task.detached(priority: .utility) {
            let stored = VaultPreviewLoader.storePage1Preview(
                vaultRoot: vaultRoot,
                docId: id,
                renderedImage: thumbImg
            )
            if stored {
                await MainActor.run {
                    onDocumentMutated()
                }
            }
        }
    }

    private func prepareAndPresentShare(detail: FfiDocumentDetail, mode: SharePrivacyMode) {
        discardShareFile()
        let roots = keystore.roots
        Task {
            let res: Result<PreparedShareFile, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(
                        try VaultShareHelper.prepareShareFile(
                            roots: roots, detail: detail, mode: mode
                        ))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                guard self.keystore.isUnlocked else {
                    if case .success(let share) = res { share.cleanup() }
                    return
                }
                switch res {
                case .success(let share):
                    self.discardShareFile()
                    self.shareFileOnDisk = share
                    self.preparedShare = share
                case .failure(let err):
                    self.statusBanner = "Share export failed: \(err.localizedDescription)"
                }
            }
        }
    }

    private func enqueueSyncForDocument() {
        guard let target = syncScheduler.configuredSyncTarget() else {
            statusBanner = "Configure a sync target in Sync & Models first."
            return
        }
        do {
            try keystore.ensureOutboxOpen()
            let job = try macrodocControlEnqueueDocumentSync(
                vaultRoot: keystore.roots.vaultRoot.path,
                outboxRoot: keystore.roots.outboxRoot.path,
                docId: docId,
                target: target
            )
            syncScheduler.refreshLists()
            syncScheduler.kickImmediateBackgroundFlush()
            statusBanner = "Queued sync job \(job.deterministicFilename)."
        } catch {
            statusBanner = "Sync enqueue failed: \(error.localizedDescription)"
        }
    }

    private func performDeleteDocument() {
        teardownViewerAndShare()
        do {
            let outcome = try macrodocControlDeleteDocument(
                vaultRoot: keystore.roots.vaultRoot.path,
                docId: docId
            )
            if outcome.deleted {
                onDocumentMutated()
                dismiss()
            } else {
                statusBanner = "Document was already deleted."
            }
        } catch {
            statusBanner = "Delete failed: \(error.localizedDescription)"
        }
    }
}

@MainActor
private final class WeakPdfViewBox {
    weak var view: PDFView?
}

private struct VaultPdfKitView: UIViewRepresentable {
    let document: PDFDocument
    let viewBox: WeakPdfViewBox

    func makeUIView(context: Context) -> PDFView {
        let view = PDFView()
        view.autoScales = true
        view.displayMode = .singlePageContinuous
        view.displayDirection = .vertical
        view.backgroundColor = .systemGroupedBackground
        view.document = document
        viewBox.view = view
        return view
    }

    func updateUIView(_ uiView: PDFView, context: Context) {
        viewBox.view = uiView
        if uiView.document !== document {
            uiView.document = document
        }
    }

    static func dismantleUIView(_ uiView: PDFView, coordinator: ()) {
        uiView.document = nil
    }
}
