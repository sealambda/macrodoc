// SPDX-License-Identifier: MPL-2.0
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// Local-first Encrypted Vault Gallery with hybrid FTS5 search, facet filter chips,
/// `240 px` encrypted WebP thumbnails, keyset pagination, in-gallery PDF/image import,
/// and `KEK_recovery` `.mdocbackup` export/restore. Zero Spotlight / `NSUserActivity`.
public struct VaultGalleryView: View {
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var camera: CameraSessionController
    @ObservedObject var syncScheduler: SyncScheduler
    let onOpenBatchReview: () -> Void

    @State private var query: String = ""
    @State private var searchDebounceTask: Task<Void, Never>?
    /// The page query for the current filter; canceled when the filter changes or the vault locks.
    @State private var pageQueryTask: Task<Void, Never>?
    @State private var needsReviewOnly: Bool = false
    @State private var hasBarcodeOnly: Bool = false
    @State private var selectedOrigin: FfiDocumentOrigin?
    @State private var selectedTag: String?

    @State private var vaultStatus: FfiVaultStatus?
    @State private var vaultTags: [String] = []
    @State private var items: [FfiDocumentListItem] = []
    @State private var thumbnails: [String: UIImage] = [:]
    @State private var nextCursorDocDate: String?
    @State private var nextCursorDocRowid: Int64?
    @State private var hasMore: Bool = false
    @State private var isLoadingPage: Bool = false
    @State private var statusMessage: String?

    @State private var showRecoveryPanel: Bool = false
    @State private var generatedRecoveryHex: String = ""
    @State private var restoreRecoveryHex: String = ""
    @State private var showRestoreFilePicker = false
    @State private var showBackupExporter = false
    @State private var exportBackupArchive: BackupArchiveTransferable?
    @State private var showImportPicker = false
    @State private var navigationPath: [String] = []

    private let gridColumns = [
        GridItem(.flexible(), spacing: 12),
        GridItem(.flexible(), spacing: 12),
    ]

    public init(
        keystore: IosKeystoreBridge,
        camera: CameraSessionController,
        syncScheduler: SyncScheduler,
        onOpenBatchReview: @escaping () -> Void
    ) {
        self.keystore = keystore
        self.camera = camera
        self.syncScheduler = syncScheduler
        self.onOpenBatchReview = onOpenBatchReview
    }

    public var body: some View {
        NavigationStack(path: $navigationPath) {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    compactVaultHeader
                    if shouldShowRecoveryCard {
                        recoverySectionCard
                    }
                    if keystore.isUnlocked {
                        searchBarRow
                        filterChipsStrip
                        galleryContent
                    } else {
                        lockedVaultPlaceholder
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
            }
            .navigationTitle("Encrypted Vault")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button {
                        showRecoveryPanel.toggle()
                    } label: {
                        Image(systemName: "key.horizontal")
                    }
                    .accessibilityLabel("Emergency Recovery Backup")
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        showImportPicker = true
                    } label: {
                        Label("Import", systemImage: "plus")
                    }
                    .accessibilityLabel("Import PDF or Image")
                }
            }
            .navigationDestination(for: String.self) { docId in
                VaultDocumentDetailView(
                    docId: docId,
                    keystore: keystore,
                    syncScheduler: syncScheduler,
                    onDocumentMutated: {
                        thumbnails.removeValue(forKey: docId)
                        reloadGalleryAndMeta()
                    }
                )
            }
            .onAppear {
                reloadGalleryAndMeta()
            }
            .onChange(of: keystore.isUnlocked) { _, unlocked in
                if unlocked {
                    reloadGalleryAndMeta()
                } else {
                    clearDecryptedViewState()
                }
            }
            .onChange(of: query) { _, _ in
                scheduleDebouncedQuery()
            }
            .fileImporter(
                isPresented: $showImportPicker,
                allowedContentTypes: [.pdf, .image],
                allowsMultipleSelection: true
            ) { result in
                if case .success(let urls) = result {
                    handleInGalleryImport(urls)
                }
            }
            .fileImporter(
                isPresented: $showRestoreFilePicker,
                allowedContentTypes: [.data],
                allowsMultipleSelection: false
            ) { result in
                handleRestoreSelection(result)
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
        }
    }

    private var shouldShowRecoveryCard: Bool {
        showRecoveryPanel
            || keystore.needsRecoveryPrompt
            || (keystore.environment.isSideloadBuild && !keystore.recoveryConfigured)
    }

    private var isAllFilterActive: Bool {
        !needsReviewOnly && !hasBarcodeOnly && selectedOrigin == nil && selectedTag == nil
    }

    private var compactVaultHeader: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Label(
                    keystore.isUnlocked ? "Unlocked" : "Locked (0s Zeroized)",
                    systemImage: keystore.isUnlocked ? "lock.open.fill" : "lock.fill"
                )
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(keystore.isUnlocked ? .green : .secondary)

                Spacer()

                if let status = vaultStatus, keystore.isUnlocked {
                    Text(
                        "\(status.documentCount) docs · \(ByteCountFormatter.string(fromByteCount: Int64(status.residentBlobBytes), countStyle: .file))"
                    )
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
                }

                Button(keystore.isUnlocked ? "Lock" : "Unlock") {
                    if keystore.isUnlocked {
                        keystore.lockVaultImmediately()
                        clearDecryptedViewState()
                    } else {
                        keystore.unlockOrProvisionVault()
                        reloadGalleryAndMeta()
                    }
                }
                .buttonStyle(.bordered)
                .font(.caption.weight(.semibold))
            }

            if let msg = statusMessage ?? keystore.lastKeystoreNotice {
                Text(msg)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(10)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 12))
    }

    private var recoverySectionCard: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Emergency Recovery (KEK_recovery)")
                .font(.caption.weight(.bold))
                .foregroundStyle(.secondary)

            if keystore.needsRecoveryPrompt {
                Label(
                    "Keychain item missing (errSecItemNotFound -25300). Restore from .mdocbackup.",
                    systemImage: "key.slash.fill"
                )
                .foregroundStyle(.orange)
                .font(.caption)
            } else if keystore.environment.isSideloadBuild && !keystore.recoveryConfigured {
                Text(
                    "Sideloaded apps lose Keychain keys on 7-day expiry or Apple ID rotation. Export KEK_recovery + .mdocbackup now."
                )
                .font(.caption)
                .foregroundStyle(.secondary)
            }

            if !generatedRecoveryHex.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text(generatedRecoveryHex)
                        .font(.caption2.monospaced())
                        .textSelection(.enabled)
                    Button("Copy Key (60s Local-Only)") {
                        VaultClipboardHelper.copySensitiveString(generatedRecoveryHex)
                        statusMessage = "Copied locally (auto-expires in 60s, Universal Clipboard disabled)."
                    }
                    .font(.caption.weight(.semibold))
                }
            }

            HStack {
                Button("Export .mdocbackup") {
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

            if !restoreRecoveryHex.isEmpty || keystore.needsRecoveryPrompt || showRecoveryPanel {
                TextField("64-hex KEK_recovery to restore", text: $restoreRecoveryHex)
                    .textFieldStyle(.roundedBorder)
                    .font(.caption.monospaced())
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
            }
        }
        .padding(10)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 12))
    }

    private var searchBarRow: some View {
        HStack(spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass")
                    .foregroundStyle(.secondary)
                TextField("Search text, dates, totals, IBANs...", text: $query)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onSubmit {
                        searchDebounceTask?.cancel()
                        loadFirstPage()
                    }
                if !query.isEmpty {
                    Button {
                        query = ""
                        loadFirstPage()
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .foregroundStyle(.secondary)
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)
            .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 10))
        }
    }

    private var filterChipsStrip: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                filterChip(title: "All", isActive: isAllFilterActive) {
                    needsReviewOnly = false
                    hasBarcodeOnly = false
                    selectedOrigin = nil
                    selectedTag = nil
                    loadFirstPage()
                }
                filterChip(title: "Needs Review", isActive: needsReviewOnly, tint: .orange) {
                    needsReviewOnly.toggle()
                    loadFirstPage()
                }
                filterChip(title: "Has Barcode", isActive: hasBarcodeOnly) {
                    hasBarcodeOnly.toggle()
                    loadFirstPage()
                }
                filterChip(title: "Scans", isActive: selectedOrigin == .scan) {
                    selectedOrigin = (selectedOrigin == .scan) ? nil : .scan
                    loadFirstPage()
                }
                filterChip(title: "Imported PDFs", isActive: selectedOrigin == .importPdf) {
                    selectedOrigin = (selectedOrigin == .importPdf) ? nil : .importPdf
                    loadFirstPage()
                }
                ForEach(vaultTags, id: \.self) { tag in
                    filterChip(title: "#\(tag)", isActive: selectedTag == tag) {
                        selectedTag = (selectedTag == tag) ? nil : tag
                        loadFirstPage()
                    }
                }
            }
            .padding(.vertical, 2)
        }
    }

    private func filterChip(
        title: String,
        isActive: Bool,
        tint: Color = .accentColor,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Text(title)
                .font(.caption.weight(isActive ? .semibold : .medium))
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
                .background(
                    isActive ? tint.opacity(0.22) : Color(.secondarySystemBackground),
                    in: Capsule()
                )
                .foregroundStyle(isActive ? tint : .primary)
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder
    private var galleryContent: some View {
        if items.isEmpty && !isLoadingPage {
            VStack(spacing: 8) {
                Image(systemName: "doc.text.magnifyingglass")
                    .font(.largeTitle)
                    .foregroundStyle(.secondary)
                Text(
                    query.isEmpty && isAllFilterActive
                        ? "No documents in vault yet." : "No matching documents."
                )
                .font(.subheadline)
                .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 48)
        } else {
            LazyVGrid(columns: gridColumns, spacing: 12) {
                ForEach(items, id: \.docId) { item in
                    NavigationLink(value: item.docId) {
                        VaultDocumentCard(
                            item: item,
                            thumbnail: thumbnails[item.docId],
                            showSnippet: !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        )
                    }
                    .buttonStyle(.plain)
                    .task(id: "\(item.docId)-\(item.hasPage1Preview)") {
                        loadThumbnailIfNeeded(for: item)
                    }
                }
            }

            if hasMore {
                HStack {
                    Spacer()
                    if isLoadingPage {
                        ProgressView()
                    } else {
                        Button("Load More") {
                            loadNextPage()
                        }
                        .buttonStyle(.bordered)
                        .font(.caption.weight(.semibold))
                    }
                    Spacer()
                }
                .padding(.vertical, 12)
                .onAppear {
                    if !isLoadingPage {
                        loadNextPage()
                    }
                }
            }
        }
    }

    private var lockedVaultPlaceholder: some View {
        VStack(spacing: 10) {
            Image(systemName: "lock.shield")
                .font(.system(size: 36))
                .foregroundStyle(.secondary)
            Text("Vault locked")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            Button("Unlock with Face ID / Passcode") {
                keystore.unlockOrProvisionVault()
                reloadGalleryAndMeta()
            }
            .buttonStyle(.borderedProminent)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 44)
    }
}

extension VaultGalleryView {
    // MARK: - Queries, Pagination & Imports

    private func reloadGalleryAndMeta() {
        vaultStatus = try? macrodocControlVaultStatus(vaultRoot: keystore.roots.vaultRoot.path)
        guard keystore.isUnlocked else {
            clearDecryptedViewState()
            return
        }
        vaultTags = (try? macrodocControlListVaultTags(vaultRoot: keystore.roots.vaultRoot.path)) ?? []
        loadFirstPage()
    }

    private func clearDecryptedViewState() {
        searchDebounceTask?.cancel()
        pageQueryTask?.cancel()
        isLoadingPage = false
        generatedRecoveryHex = ""
        items.removeAll()
        vaultTags.removeAll()
        thumbnails.removeAll()
        nextCursorDocDate = nil
        nextCursorDocRowid = nil
        hasMore = false
        navigationPath.removeAll()
    }

    private func scheduleDebouncedQuery() {
        searchDebounceTask?.cancel()
        pageQueryTask?.cancel()
        isLoadingPage = true
        searchDebounceTask = Task { @MainActor in
            do {
                try await Task.sleep(for: .milliseconds(250))
            } catch {
                return
            }
            loadFirstPage()
        }
    }

    private func loadFirstPage() {
        guard keystore.isUnlocked else { return }
        nextCursorDocDate = nil
        nextCursorDocRowid = nil
        executeQueryPage(append: false)
    }

    private func loadNextPage() {
        guard keystore.isUnlocked, hasMore, !isLoadingPage else { return }
        executeQueryPage(append: true)
    }

    private func executeQueryPage(append: Bool) {
        isLoadingPage = true
        let filter = FfiDocumentQueryFilter(
            query: query,
            needsReviewOnly: needsReviewOnly,
            hasBarcodeOnly: hasBarcodeOnly,
            tag: selectedTag,
            origin: selectedOrigin,
            dateFrom: nil,
            dateTo: nil,
            minAmountMinor: nil,
            maxAmountMinor: nil,
            currency: nil,
            referenceDateIso: nil,
            cursorDocDate: append ? nextCursorDocDate : nil,
            cursorDocRowid: append ? nextCursorDocRowid : nil,
            limit: 24
        )
        let vaultRoot = keystore.roots.vaultRoot.path
        pageQueryTask?.cancel()
        pageQueryTask = Task {
            let result: Result<FfiDocumentQueryPage, Error> = await Task.detached(priority: .userInitiated) {
                do {
                    return .success(try macrodocControlQueryDocuments(vaultRoot: vaultRoot, filter: filter))
                } catch {
                    return .failure(error)
                }
            }.value
            await MainActor.run {
                guard !Task.isCancelled else { return }
                self.isLoadingPage = false
                guard self.keystore.isUnlocked else { return }
                switch result {
                case .success(let page):
                    if append {
                        let existingIds = Set(self.items.map(\.docId))
                        let fresh = page.items.filter { !existingIds.contains($0.docId) }
                        self.items.append(contentsOf: fresh)
                    } else {
                        self.items = page.items
                    }
                    self.nextCursorDocDate = page.nextCursorDocDate
                    self.nextCursorDocRowid = page.nextCursorDocRowid
                    self.hasMore = page.hasMore
                    self.statusMessage = nil
                case .failure(let err):
                    self.statusMessage = err.localizedDescription
                }
            }
        }
    }

    private func loadThumbnailIfNeeded(for item: FfiDocumentListItem) {
        guard keystore.isUnlocked, item.hasPage1Preview, thumbnails[item.docId] == nil else { return }
        let vaultRoot = keystore.roots.vaultRoot.path
        let docId = item.docId
        Task {
            let img = await Task.detached(priority: .utility) {
                VaultPreviewLoader.loadPage1PreviewImage(vaultRoot: vaultRoot, docId: docId)
            }.value
            await MainActor.run {
                guard self.keystore.isUnlocked, let img else { return }
                self.thumbnails[docId] = img
            }
        }
    }

    private func handleInGalleryImport(_ urls: [URL]) {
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
            statusMessage =
                drained > 0
                ? "Sealed \(sealedPdfs) PDF(s) and ingested \(drained) into vault."
                : "Sealed \(sealedPdfs) PDF(s) to HPKE ingress."
            reloadGalleryAndMeta()
        }
        if importedImages > 0 {
            onOpenBatchReview()
        }
    }

    private func handleRestoreSelection(_ result: Result<[URL], Error>) {
        guard case .success(let urls) = result, let url = urls.first else { return }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        do {
            try keystore.restoreFromRecoveryBackup(at: url, recoveryKeyHex: restoreRecoveryHex)
            statusMessage = "Restored vault keys from .mdocbackup."
            reloadGalleryAndMeta()
        } catch {
            statusMessage = error.localizedDescription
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

private struct VaultDocumentCard: View {
    let item: FfiDocumentListItem
    let thumbnail: UIImage?
    let showSnippet: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ZStack {
                RoundedRectangle(cornerRadius: 10)
                    .fill(Color(.tertiarySystemFill))
                if let thumbnail {
                    Image(uiImage: thumbnail)
                        .resizable()
                        .scaledToFill()
                } else {
                    Image(systemName: item.origin == .importPdf ? "doc.richtext" : "doc.text.image")
                        .font(.system(size: 30))
                        .foregroundStyle(.secondary)
                }
            }
            .frame(height: 156)
            .clipShape(RoundedRectangle(cornerRadius: 10))
            .overlay(alignment: .topTrailing) {
                Text("\(item.pageCount)p")
                    .font(.caption2.weight(.bold).monospacedDigit())
                    .foregroundStyle(.white)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(.black.opacity(0.65), in: Capsule())
                    .padding(6)
            }
            .overlay(alignment: .bottomLeading) {
                HStack(spacing: 4) {
                    if item.needsReview {
                        Text("NEEDS_REVIEW")
                            .font(.system(size: 9, weight: .bold))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 2)
                            .background(Color.orange.opacity(0.9), in: Capsule())
                            .foregroundStyle(.white)
                    }
                    if item.origin == .importPdf {
                        Text("Imported PDF")
                            .font(.system(size: 9, weight: .semibold))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 2)
                            .background(Color.blue.opacity(0.85), in: Capsule())
                            .foregroundStyle(.white)
                    }
                }
                .padding(6)
            }

            Text(item.title)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(.primary)
                .lineLimit(2)

            HStack(spacing: 4) {
                Text(item.docDate)
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.secondary)
                Spacer(minLength: 4)
                if let total = item.primaryTotalDisplay, !total.isEmpty {
                    Text(total)
                        .font(.caption2.weight(.semibold).monospacedDigit())
                        .foregroundStyle(.primary)
                        .lineLimit(1)
                }
            }

            if showSnippet && !item.snippet.isEmpty {
                Text(item.snippet)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
        }
        .padding(8)
        .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 12))
    }
}
