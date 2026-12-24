// SPDX-License-Identifier: MPL-2.0
import SwiftUI
import UIKit

/// Editable metadata form, extracted field review (`Confirm` / `Edit` / `Dismiss`),
/// inert copy-only barcodes, and sync/delete actions for `VaultDocumentDetailView`.
struct VaultMetadataInspectorView: View {
    let detail: FfiDocumentDetail
    @ObservedObject var keystore: IosKeystoreBridge
    @ObservedObject var syncScheduler: SyncScheduler
    let onDetailUpdated: (FfiDocumentDetail) -> Void
    let onStatusMessage: (String) -> Void
    let onRequestSync: () -> Void
    let onRequestDelete: () -> Void

    @State private var titleInput: String = ""
    @State private var dateInput: String = ""
    @State private var correspondentInput: String = ""
    @State private var docTypeInput: String = ""
    @State private var editedTags: [String] = []
    @State private var newTagInput: String = ""

    @State private var editingField: FfiExtractedFieldView?
    @State private var editingFieldValue: String = ""
    @State private var pendingHttpsURL: URL?

    var body: some View {
        List {
            metadataSection
            tagsSection
            extractedFieldsSection
            barcodesSection
            documentActionsSection
        }
        .onAppear {
            syncFieldsFromDetail(detail)
        }
        // A field review also replaces `detail`; it must not discard unsaved metadata edits.
        .onChange(of: detail.docId) {
            syncFieldsFromDetail(detail)
        }
        .alert(
            "Edit Extracted Field",
            isPresented: Binding(
                get: { editingField != nil },
                set: { if !$0 { editingField = nil } }
            )
        ) {
            TextField("Corrected value", text: $editingFieldValue)
            Button("Cancel", role: .cancel) { editingField = nil }
            Button("Save") {
                if let field = editingField {
                    applyFieldReview(field: field, action: .edit(value: editingFieldValue))
                }
                editingField = nil
            }
        } message: {
            if let field = editingField {
                Text("Override '\(field.fieldKind)' (OCR span: \(field.verbatimOcrSpan))")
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

    private var metadataSection: some View {
        Section("Document Metadata") {
            TextField("Title", text: $titleInput)
            TextField("Date (YYYY-MM-DD)", text: $dateInput)
                .font(.body.monospacedDigit())
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
            TextField("Correspondent", text: $correspondentInput)
            TextField("Document Type", text: $docTypeInput)

            LabeledContent("Origin", value: originLabel(detail.origin))
            LabeledContent(
                "Size",
                value:
                    "\(detail.pageCount) page(s) · \(ByteCountFormatter.string(fromByteCount: Int64(detail.pdfBytesLen), countStyle: .file))"
            )

            Button("Save Metadata") {
                saveMetadataEdits()
            }
            .buttonStyle(.borderedProminent)
            .disabled(titleInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }

    private var tagsSection: some View {
        Section("Tags") {
            if editedTags.isEmpty {
                Text("No tags assigned.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        ForEach(editedTags, id: \.self) { tag in
                            HStack(spacing: 4) {
                                Text(tag)
                                    .font(.caption.weight(.medium))
                                Button {
                                    editedTags.removeAll { $0 == tag }
                                    saveMetadataEdits()
                                } label: {
                                    Image(systemName: "xmark.circle.fill")
                                        .font(.caption2)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 9)
                            .padding(.vertical, 5)
                            .background(Color.accentColor.opacity(0.16), in: Capsule())
                        }
                    }
                }
            }

            HStack {
                TextField("Add tag...", text: $newTagInput)
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                    .onSubmit { addTagFromInput() }
                Button("Add") {
                    addTagFromInput()
                }
                .buttonStyle(.bordered)
                .disabled(newTagInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
    }

    private var extractedFieldsSection: some View {
        Section("Extracted Fields (\(detail.fields.count))") {
            if detail.fields.isEmpty {
                Text("No extracted fields on this document.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(detail.fields, id: \.fieldId) { field in
                    extractedFieldRow(field)
                }
            }
        }
    }

    private func extractedFieldRow(_ field: FfiExtractedFieldView) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(field.fieldKind)
                    .font(.subheadline.weight(.semibold))
                Text("p.\(field.pageNum)")
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.secondary)
                Spacer()
                fieldStatusBadge(field.status)
            }

            Text(formattedDisplayValue(for: field))
                .font(.body.monospaced())
                .strikethrough(field.reviewState == .userDismissed)

            if field.userOverrideValue != nil && !field.verbatimOcrSpan.isEmpty {
                Text("OCR: \(field.verbatimOcrSpan)")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            if field.reviewState != .machine {
                Text(reviewStateLabel(field.reviewState))
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
            }

            HStack(spacing: 8) {
                Button("Confirm") {
                    applyFieldReview(field: field, action: .confirm)
                }
                .buttonStyle(.bordered)
                .tint(.green)

                Button("Edit") {
                    editingFieldValue = formattedDisplayValue(for: field)
                    editingField = field
                }
                .buttonStyle(.bordered)

                Button("Dismiss") {
                    applyFieldReview(field: field, action: .dismiss)
                }
                .buttonStyle(.bordered)
                .tint(.secondary)
            }
            .font(.caption2.weight(.semibold))
        }
        .padding(.vertical, 4)
    }

    private var barcodesSection: some View {
        Section("Barcodes (\(detail.barcodes.count))") {
            if detail.barcodes.isEmpty {
                Text("No barcodes detected.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(detail.barcodes, id: \.barcodeId) { barcode in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text("\(barcode.symbology) · p.\(barcode.pageNum)")
                                .font(.caption.weight(.semibold))
                            Spacer()
                            if barcode.parityVerified {
                                Text("VERIFIED")
                                    .font(.caption2.weight(.bold))
                                    .foregroundStyle(.green)
                            }
                        }
                        Text(barcode.rawPayload)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(3)
                        HStack(spacing: 10) {
                            Button("Copy (60s Local)") {
                                VaultClipboardHelper.copySensitiveString(barcode.rawPayload)
                                onStatusMessage(
                                    "Copied barcode locally (auto-expires in 60s, Universal Clipboard disabled)."
                                )
                            }
                            .buttonStyle(.bordered)
                            .font(.caption2.weight(.semibold))

                            if let safeHttps = safeHttpsURL(from: barcode.rawPayload) {
                                Button("Open HTTPS...") {
                                    pendingHttpsURL = safeHttps
                                }
                                .buttonStyle(.bordered)
                                .font(.caption2.weight(.semibold))
                            }
                        }
                    }
                    .padding(.vertical, 2)
                }
            }
        }
    }

    private var documentActionsSection: some View {
        Section("Actions") {
            Button {
                onRequestSync()
            } label: {
                Label("Send to Sync Target", systemImage: "arrow.triangle.2.circlepath")
            }
            .disabled(!syncScheduler.hasConfiguredSyncTarget)

            if !syncScheduler.hasConfiguredSyncTarget {
                Text("Configure Paperless-ngx or Git Inbox in Sync & Models to enable remote sync.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }

            Button(role: .destructive) {
                onRequestDelete()
            } label: {
                Label("Delete Document", systemImage: "trash")
            }
        }
    }

    private func fieldStatusBadge(_ status: FfiExtractionStatus) -> some View {
        let (label, color): (String, Color) =
            switch status {
            case .verified: ("VERIFIED", .green)
            case .candidatePrefill: ("CANDIDATE_PREFILL", .yellow)
            case .needsReview: ("NEEDS_REVIEW", .orange)
            }
        return Text(label)
            .font(.system(size: 10, weight: .bold))
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(color.opacity(0.22), in: Capsule())
            .foregroundStyle(color == .yellow ? .orange : color)
    }

    private func reviewStateLabel(_ state: FfiFieldReviewState) -> String {
        switch state {
        case .machine: return "machine"
        case .userConfirmed: return "user_confirmed"
        case .userEdited: return "user_edited"
        case .userDismissed: return "user_dismissed"
        }
    }

    private func originLabel(_ origin: FfiDocumentOrigin) -> String {
        switch origin {
        case .scan: return "Macrodoc Scan (PDF/A-3u)"
        case .importImage: return "Imported Image (PDF/A-3u)"
        case .importPdf: return "Imported PDF (Unmodified)"
        }
    }

    private func formattedDisplayValue(for field: FfiExtractedFieldView) -> String {
        if let overrideVal = field.userOverrideValue, !overrideVal.isEmpty {
            return overrideVal
        }
        if let minor = field.amountMinorUnits {
            let scale = max(0, min(6, Int(field.decimalScale ?? 2)))
            let divisor = pow(10.0, Double(scale))
            let formatted = String(format: "%.\(scale)f", Double(minor) / divisor)
            if let cur = field.currencyCode, !cur.isEmpty {
                return "\(cur) \(formatted)"
            }
            return formatted
        }
        if let date = field.normDate, !date.isEmpty { return date }
        if let code = field.normCode, !code.isEmpty { return code }
        return field.verbatimOcrSpan
    }

    private func safeHttpsURL(from raw: String) -> URL? {
        guard let url = URL(string: raw.trimmingCharacters(in: .whitespacesAndNewlines)),
            url.scheme?.lowercased() == "https",
            let host = url.host,
            !host.isEmpty
        else {
            return nil
        }
        return url
    }

    private func syncFieldsFromDetail(_ d: FfiDocumentDetail) {
        titleInput = d.title
        dateInput = d.docDate
        correspondentInput = d.correspondentName ?? ""
        docTypeInput = d.docTypeName ?? ""
        editedTags = d.tags
    }

    private func addTagFromInput() {
        let trimmed = newTagInput.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if !editedTags.contains(where: { $0.caseInsensitiveCompare(trimmed) == .orderedSame }) {
            editedTags.append(trimmed)
        }
        newTagInput = ""
        saveMetadataEdits()
    }

    private func saveMetadataEdits() {
        let req = FfiMetadataUpdateRequest(
            title: titleInput.trimmingCharacters(in: .whitespacesAndNewlines),
            docDate: dateInput.trimmingCharacters(in: .whitespacesAndNewlines),
            correspondentName: correspondentInput,
            docTypeName: docTypeInput,
            tags: editedTags
        )
        do {
            let updated = try macrodocControlUpdateDocumentMetadata(
                vaultRoot: keystore.roots.vaultRoot.path,
                docId: detail.docId,
                update: req
            )
            syncFieldsFromDetail(updated)
            onDetailUpdated(updated)
            onStatusMessage("Saved metadata updates.")
        } catch {
            onStatusMessage("Metadata save failed: \(error.localizedDescription)")
        }
    }

    private func applyFieldReview(field: FfiExtractedFieldView, action: FfiFieldReviewAction) {
        do {
            let updated = try macrodocControlReviewExtractedField(
                vaultRoot: keystore.roots.vaultRoot.path,
                docId: detail.docId,
                fieldId: field.fieldId,
                action: action
            )
            onDetailUpdated(updated)
            onStatusMessage("Updated review state for '\(field.fieldKind)'.")
        } catch {
            onStatusMessage("Field review failed: \(error.localizedDescription)")
        }
    }
}
