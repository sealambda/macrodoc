// SPDX-License-Identifier: MPL-2.0
import CoreGraphics
import Foundation
import PDFKit
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// 60-second local-only clipboard helper blocking Universal Clipboard relay (`AGENTS.md §11`).
public enum VaultClipboardHelper {
    @MainActor
    public static func copySensitiveString(_ text: String) {
        UIPasteboard.general.setItems(
            [["public.utf8-plain-text": text]],
            options: [
                .localOnly: true,
                .expirationDate: Date().addingTimeInterval(60),
            ]
        )
    }
}

public enum VaultDataPlaneError: Error, LocalizedError, Sendable {
    case vaultLocked
    case notFound
    case invalidArgument
    case ioOrCrypto(Int32)
    case emptyDocument

    public var errorDescription: String? {
        switch self {
        case .vaultLocked:
            return "Vault is locked. Unlock before accessing document data."
        case .notFound:
            return "Document or preview not found in vault."
        case .invalidArgument:
            return "Invalid vault data-plane request."
        case .ioOrCrypto(let code):
            return "Encrypted vault I/O failed (code \(code))."
        case .emptyDocument:
            return "Decrypted PDF payload was empty."
        }
    }

    static func fromCode(_ rc: Int32) -> VaultDataPlaneError {
        switch rc {
        case -5: return .vaultLocked
        case -3: return .notFound
        case -2, -1: return .invalidArgument
        default: return .ioOrCrypto(rc)
        }
    }
}

/// Encrypted WebP gallery thumbnail loader and lazy `240 px` preview committer.
public enum VaultPreviewLoader {
    public static func loadPage1PreviewImage(vaultRoot: String, docId: String) -> UIImage? {
        var ptr: UnsafePointer<UInt8>?
        var len: Int = 0
        let rc: Int32 = vaultRoot.withCString { vCStr in
            docId.withCString { dCStr in
                macrodoc_vault_map_page_preview_webp(vCStr, dCStr, 1, &ptr, &len)
            }
        }
        guard rc == 0, let base = ptr, len > 0 else { return nil }
        defer {
            vaultRoot.withCString { vCStr in
                docId.withCString { dCStr in
                    _ = macrodoc_vault_release_page_preview(vCStr, dCStr, 1)
                }
            }
        }
        let data = Data(bytes: base, count: len)
        return UIImage(data: data)
    }

    /// Renders `pageImage` (obtained from `PDFPage.thumbnail`) into tightly packed `RGBA8`
    /// (`<= 240 px` longest edge) and commits it to encrypted CAS via `macrodoc_vault_store_page_preview_rgba8`.
    @discardableResult
    public static func storePage1Preview(
        vaultRoot: String,
        docId: String,
        renderedImage: UIImage
    ) -> Bool {
        guard let cgImage = renderedImage.cgImage else { return false }
        let srcW = cgImage.width
        let srcH = cgImage.height
        guard srcW > 0, srcH > 0 else { return false }
        let longEdge = max(srcW, srcH)
        let scale = longEdge > 240 ? (240.0 / Double(longEdge)) : 1.0
        let dstW = max(1, min(240, Int((Double(srcW) * scale).rounded())))
        let dstH = max(1, min(240, Int((Double(srcH) * scale).rounded())))

        var rgba = [UInt8](repeating: 255, count: dstW * dstH * 4)
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
        let bitmapInfo =
            CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
        let drawn = rgba.withUnsafeMutableBytes { raw -> Bool in
            guard let base = raw.baseAddress,
                let ctx = CGContext(
                    data: base,
                    width: dstW,
                    height: dstH,
                    bitsPerComponent: 8,
                    bytesPerRow: dstW * 4,
                    space: colorSpace,
                    bitmapInfo: bitmapInfo
                )
            else {
                return false
            }
            ctx.setFillColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 1.0)
            ctx.fill(CGRect(x: 0, y: 0, width: dstW, height: dstH))
            ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: dstW, height: dstH))
            return true
        }
        guard drawn else { return false }

        let rc: Int32 = vaultRoot.withCString { vCStr in
            docId.withCString { dCStr in
                rgba.withUnsafeBufferPointer { buf in
                    guard let base = buf.baseAddress else { return -2 }
                    return macrodoc_vault_store_page_preview_rgba8(
                        vCStr, dCStr, 1, base, UInt32(dstW), UInt32(dstH)
                    )
                }
            }
        }
        return rc == 0
    }
}

/// Sendable payload returned by `VaultPdfLoader` for `D1` RAM-first `PDFKit` viewing.
public enum VaultPdfPayload: Sendable {
    /// Zero-copy pinned RAM buffer (`<= 16 MiB`), released automatically when `Data` deallocates.
    case ramData(Data)
    /// `NSFileProtectionComplete` fallback file under `vault/view_tmp/` for PDFs `> 16 MiB`.
    case tempFile(URL)
}

/// `D1` RAM-first PDF loader: zero flash for `<= 16 MiB` PDFs, `NSFileProtectionComplete`
/// `vault/view_tmp/<uuid>.pdf` streaming fallback for `> 16 MiB` PDFs.
public enum VaultPdfLoader {
    public static let ramCeilingBytes: Int = 16 * 1024 * 1024

    public static func loadPayload(
        roots: VaultStorageRoots,
        docId: String
    ) throws -> VaultPdfPayload {
        let vaultRoot = roots.vaultRoot.path
        var ptr: UnsafePointer<UInt8>?
        var len: Int = 0
        let mapRc: Int32 = vaultRoot.withCString { vCStr in
            docId.withCString { dCStr in
                macrodoc_vault_map_pdf_bytes(vCStr, dCStr, &ptr, &len)
            }
        }
        guard mapRc == 0 else {
            throw VaultDataPlaneError.fromCode(mapRc)
        }
        guard let base = ptr, len > 0 else {
            releaseMappedPdf(vaultRoot: vaultRoot, docId: docId)
            throw VaultDataPlaneError.emptyDocument
        }

        if len <= ramCeilingBytes {
            // Copy into Swift-owned RAM Data and immediately zeroize/release Rust's pinned buffer.
            // PDFKit renders pages on private background threads that can outlive SwiftUI teardown
            // by a frame on 0s vault lock, so borrowing a raw pointer freed by lock_vault would UAF.
            let data = Data(bytes: base, count: len)
            releaseMappedPdf(vaultRoot: vaultRoot, docId: docId)
            return .ramData(data)
        }

        releaseMappedPdf(vaultRoot: vaultRoot, docId: docId)
        let tmpURL = try streamToProtectedFile(
            vaultRoot: vaultRoot,
            docId: docId,
            directory: roots.viewTmpRoot,
            filename: "\(UUID().uuidString.lowercased()).pdf",
            scrubMode: 0
        )
        return .tempFile(tmpURL)
    }

    static func releaseMappedPdf(vaultRoot: String, docId: String) {
        vaultRoot.withCString { vCStr in
            docId.withCString { dCStr in
                _ = macrodoc_vault_release_pdf_bytes(vCStr, dCStr)
            }
        }
    }

    static func streamToProtectedFile(
        vaultRoot: String,
        docId: String,
        directory: URL,
        filename: String,
        scrubMode: UInt32
    ) throws -> URL {
        let fm = FileManager.default
        try fm.createDirectory(
            at: directory,
            withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.complete]
        )
        try? fm.setAttributes([.protectionKey: FileProtectionType.complete], ofItemAtPath: directory.path)

        let fileURL = directory.appendingPathComponent(filename, isDirectory: false)
        guard
            fm.createFile(
                atPath: fileURL.path,
                contents: nil,
                attributes: [
                    .protectionKey: FileProtectionType.complete,
                    .posixPermissions: 0o600,
                ]
            )
        else {
            throw VaultDataPlaneError.ioOrCrypto(-4)
        }
        let fd = open(fileURL.path, O_WRONLY | O_TRUNC)
        guard fd >= 0 else {
            try? fm.removeItem(at: fileURL)
            throw VaultDataPlaneError.ioOrCrypto(-4)
        }
        defer { close(fd) }

        let rc: Int32 = vaultRoot.withCString { vCStr in
            docId.withCString { dCStr in
                macrodoc_vault_stream_pdf_to_fd(vCStr, dCStr, fd, scrubMode)
            }
        }
        guard rc == 0 else {
            try? fm.removeItem(at: fileURL)
            throw VaultDataPlaneError.fromCode(rc)
        }
        return fileURL
    }
}

/// Pre-share privacy mode (`D2`): default clean `PDF/A-2u` scrub vs. full original `PDF/A-3u`.
public enum SharePrivacyMode: Sendable {
    case cleanCopy2u
    case fullOriginal
}

/// Ephemeral `NSFileProtectionComplete` share file under `vault/clean_share/<token>/`.
public struct PreparedShareFile: Identifiable, Sendable {
    public let id = UUID()
    public let directoryURL: URL
    public let fileURL: URL

    public func cleanup() {
        try? FileManager.default.removeItem(at: directoryURL)
    }
}

public enum VaultShareHelper {
    public static func prepareShareFile(
        roots: VaultStorageRoots,
        detail: FfiDocumentDetail,
        mode: SharePrivacyMode
    ) throws -> PreparedShareFile {
        let suggested = macrodocControlSuggestShareFilename(
            title: detail.title,
            docDate: detail.docDate
        )
        let safeName =
            suggested.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? "Document.pdf" : suggested
        let tokenDir = roots.cleanShareRoot.appendingPathComponent(
            UUID().uuidString.lowercased(), isDirectory: true)
        let scrubMode: UInt32 = (detail.origin == .importPdf || mode == .fullOriginal) ? 0 : 1
        do {
            let fileURL = try VaultPdfLoader.streamToProtectedFile(
                vaultRoot: roots.vaultRoot.path,
                docId: detail.docId,
                directory: tokenDir,
                filename: safeName,
                scrubMode: scrubMode
            )
            return PreparedShareFile(directoryURL: tokenDir, fileURL: fileURL)
        } catch {
            try? FileManager.default.removeItem(at: tokenDir)
            throw error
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

public struct ActivityShareSheet: UIViewControllerRepresentable {
    let items: [Any]
    let onComplete: () -> Void

    public init(items: [Any], onComplete: @escaping () -> Void) {
        self.items = items
        self.onComplete = onComplete
    }

    public func makeUIViewController(context: Context) -> UIActivityViewController {
        let controller = UIActivityViewController(activityItems: items, applicationActivities: nil)
        let complete = onComplete
        controller.completionWithItemsHandler = { _, _, _, _ in
            complete()
        }
        return controller
    }

    public func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}
