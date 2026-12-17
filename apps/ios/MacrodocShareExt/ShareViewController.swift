// SPDX-License-Identifier: MPL-2.0
import CoreGraphics
import Foundation
import ImageIO
import UIKit
import UniformTypeIdentifiers
import os

/// Pure-Swift `<= 28 MiB` Jetsam-safe Share Extension (`AGENTS.md §6`).
/// Never links `libmacrodoc_ffi.a` or `Photos.framework`, and never initializes CV, GPU, OCR, or `SQLCipher`.
/// Streams shared PDFs and orientation-baked EXIF-stripped `MDOCIMG1` images via
/// `NSItemProvider.loadFileRepresentation` and seals `MDOCHPK1` directly with Apple `CryptoKit.HPKE`.
@objc(ShareViewController)
public final class ShareViewController: UIViewController {
    nonisolated private static let pixelFilePrefix = "mdocimg_"

    private let statusLabel = UILabel()

    public override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .systemBackground
        Self.sweepStalePixelFiles()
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

    /// Removes decoded pixels that a killed run of the extension left behind.
    private static func sweepStalePixelFiles() {
        let fm = FileManager.default
        let files = try? fm.contentsOfDirectory(at: fm.temporaryDirectory, includingPropertiesForKeys: nil)
        for file in files ?? [] where file.lastPathComponent.hasPrefix(pixelFilePrefix) {
            try? fm.removeItem(at: file)
        }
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
        let pdfType = UTType.pdf.identifier
        let imageType = UTType.image.identifier

        for provider in providers {
            if provider.hasItemConformingToTypeIdentifier(pdfType) {
                sealPdfAttachment(
                    provider: provider,
                    typeId: pdfType,
                    ingressDir: ingressDir,
                    pkData: pkData,
                    group: group,
                    sealedCount: sealedCount
                )
            } else if provider.hasItemConformingToTypeIdentifier(imageType) {
                sealImageAttachment(
                    provider: provider,
                    typeId: imageType,
                    ingressDir: ingressDir,
                    pkData: pkData,
                    group: group,
                    sealedCount: sealedCount
                )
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

    private func sealPdfAttachment(
        provider: NSItemProvider,
        typeId: String,
        ingressDir: URL,
        pkData: Data,
        group: DispatchGroup,
        sealedCount: OSAllocatedUnfairLock<Int>
    ) {
        group.enter()
        // Strictly streaming file representation (never `loadDataRepresentation` in Jetsam cap).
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

    private func sealImageAttachment(
        provider: NSItemProvider,
        typeId: String,
        ingressDir: URL,
        pkData: Data,
        group: DispatchGroup,
        sealedCount: OSAllocatedUnfairLock<Int>
    ) {
        group.enter()
        provider.loadFileRepresentation(forTypeIdentifier: typeId) { url, _ in
            defer { group.leave() }
            guard let url else { return }

            let tempImgURL = FileManager.default.temporaryDirectory.appendingPathComponent(
                "\(Self.pixelFilePrefix)\(UUID().uuidString.lowercased()).bin")
            defer { try? FileManager.default.removeItem(at: tempImgURL) }

            let destURL = ingressDir.appendingPathComponent(
                "import_img_\(UUID().uuidString.lowercased()).hpke")
            do {
                try Self.writeOrientationBakedMdocImg1(sourceURL: url, destinationURL: tempImgURL)
                try HpkeIngressSealer.sealFile(
                    sourceURL: tempImgURL,
                    recipientPublicKey: pkData,
                    destinationURL: destURL
                )
                sealedCount.withLock { $0 += 1 }
            } catch {
                try? FileManager.default.removeItem(at: destURL)
            }
        }
    }

    /// Decodes an image with `ImageIO` (`maxPixelSize = 1600`, orientation baked, EXIF/GPS stripped)
    /// and streams `[b"MDOCIMG1", width LE u32, height LE u32, rgb8]` row-by-row to `destinationURL`,
    /// freeing `CGImage` immediately to stay well below the `<= 28 MiB` Share Extension RSS ceiling.
    nonisolated private static func writeOrientationBakedMdocImg1(
        sourceURL: URL,
        destinationURL: URL
    ) throws {
        var width = 0
        var height = 0
        var rgba: [UInt8] = []
        try autoreleasepool {
            guard let source = CGImageSourceCreateWithURL(sourceURL as CFURL, nil) else {
                throw CocoaError(.fileReadCorruptFile)
            }
            let options: [CFString: Any] = [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: 1600,
                kCGImageSourceShouldCacheImmediately: true,
            ]
            guard let cgImage = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
            else {
                throw CocoaError(.fileReadCorruptFile)
            }
            width = cgImage.width
            height = cgImage.height
            guard width >= 16, height >= 16, width <= 8192, height <= 8192 else {
                throw CocoaError(.fileReadCorruptFile)
            }

            rgba = [UInt8](repeating: 255, count: width * height * 4)
            let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
            let bitmapInfo =
                CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
            let drawn = rgba.withUnsafeMutableBytes { raw -> Bool in
                guard let base = raw.baseAddress,
                    let ctx = CGContext(
                        data: base,
                        width: width,
                        height: height,
                        bitsPerComponent: 8,
                        bytesPerRow: width * 4,
                        space: colorSpace,
                        bitmapInfo: bitmapInfo
                    )
                else {
                    return false
                }
                ctx.setFillColor(red: 1.0, green: 1.0, blue: 1.0, alpha: 1.0)
                ctx.fill(CGRect(x: 0, y: 0, width: width, height: height))
                ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
                return true
            }
            guard drawn else {
                throw CocoaError(.fileReadCorruptFile)
            }
        }

        try autoreleasepool {
            guard
                FileManager.default.createFile(
                    atPath: destinationURL.path,
                    contents: nil,
                    attributes: [.posixPermissions: 0o600, .protectionKey: FileProtectionType.complete]
                )
            else {
                throw CocoaError(.fileWriteUnknown)
            }
            let handle = try FileHandle(forWritingTo: destinationURL)
            defer { try? handle.close() }

            var header = Data("MDOCIMG1".utf8)
            var wLE = UInt32(width).littleEndian
            var hLE = UInt32(height).littleEndian
            withUnsafeBytes(of: &wLE) { header.append(contentsOf: $0) }
            withUnsafeBytes(of: &hLE) { header.append(contentsOf: $0) }
            try handle.write(contentsOf: header)

            var rgbRow = [UInt8](repeating: 0, count: width * 3)
            for y in 0..<height {
                let rowBase = y * width * 4
                for x in 0..<width {
                    let srcIdx = rowBase + x * 4
                    let dstIdx = x * 3
                    rgbRow[dstIdx] = rgba[srcIdx]
                    rgbRow[dstIdx + 1] = rgba[srcIdx + 1]
                    rgbRow[dstIdx + 2] = rgba[srcIdx + 2]
                }
                try handle.write(contentsOf: rgbRow)
            }
            try handle.synchronize()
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
