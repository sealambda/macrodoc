import Macrodoc
import PDFKit
import UIKit
// SPDX-License-Identifier: MPL-2.0
import XCTest
import simd

final class SqlcipherLinkageTests: XCTestCase {
    @MainActor
    func testBundledSqlcipherRejectsWrongKey() {
        XCTAssertTrue(
            IosKeystoreBridge.verifyBundledSqlcipherRejectsWrongKey(),
            "Bundled SQLCipher must reject a mismatched 32-byte key (no system -lsqlite3 symbol collision)"
        )
    }

    @MainActor
    func testKeystoreStagedIngressRootAndDrain() throws {
        let roots = try VaultStorageRoots.initialize()
        let _ = IosKeystoreBridge(roots: roots)
        XCTAssertTrue(FileManager.default.fileExists(atPath: roots.stagedIngressRoot.path))

        // Verify macrodocControlDrainHpkeIngressDir drains stagedIngressRoot cleanly on a temp vault.
        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("ingress-drain-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }
        let vRoot = tmpRoot.appendingPathComponent("vault", isDirectory: true)
        let oRoot = tmpRoot.appendingPathComponent("outbox", isDirectory: true)
        let iRoot = tmpRoot.appendingPathComponent("staged_ingress", isDirectory: true)
        try FileManager.default.createDirectory(
            at: vRoot.appendingPathComponent("db"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(
            at: vRoot.appendingPathComponent("cas/sha256"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: oRoot, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: iRoot, withIntermediateDirectories: true)

        let uuidHex = "0123456789abcdef0123456789abcdef"
        let kVault = Data(repeating: 0x33, count: 32)
        let kOutbox = Data(repeating: 0x44, count: 32)
        _ = try macrodocControlUnlockVault(vaultRoot: vRoot.path, vaultUuidHex: uuidHex, kVaultBytes: kVault)
        try macrodocControlOpenOutbox(outboxRoot: oRoot.path, kekOutboxDbKeyBytes: kOutbox)
        let pk32 = try macrodocControlIngressPublicKey(vaultRoot: vRoot.path)
        XCTAssertEqual(pk32.count, 32)

        let srcFile = tmpRoot.appendingPathComponent("sample.pdf")
        let pdfData = UIGraphicsPDFRenderer(bounds: CGRect(x: 0, y: 0, width: 200, height: 200)).pdfData {
            ctx in
            ctx.beginPage()
            UIColor.black.setFill()
            ctx.fill(CGRect(x: 32, y: 32, width: 120, height: 24))
        }
        try pdfData.write(to: srcFile)
        let hpkeFile = iRoot.appendingPathComponent("import_test.hpke")

        let srcFd = open(srcFile.path, O_RDONLY)
        let dstFd = open(hpkeFile.path, O_WRONLY | O_CREAT | O_TRUNC, 0o600)
        XCTAssertGreaterThanOrEqual(srcFd, 0)
        XCTAssertGreaterThanOrEqual(dstFd, 0)
        let sealRc = pk32.withUnsafeBytes { raw in
            macrodoc_frame_plane_seal_import_fd_hpke(srcFd, raw.bindMemory(to: UInt8.self).baseAddress, dstFd)
        }
        close(srcFd)
        close(dstFd)
        XCTAssertEqual(sealRc, 0)

        let drained = try macrodocControlDrainHpkeIngressDir(
            vaultRoot: vRoot.path,
            outboxRoot: oRoot.path,
            ingressDir: iRoot.path
        )
        XCTAssertEqual(drained, 1)
        XCTAssertFalse(FileManager.default.fileExists(atPath: hpkeFile.path))

        // Verify pure-Swift CryptoKit.HPKE (`HpkeIngressSealer`, used by MacrodocShareExt without
        // linking libmacrodoc_ffi.a) seals exact MDOCHPK1 wire format decrypted by Rust vault drain.
        let cryptoKitHpke = iRoot.appendingPathComponent("import_cryptokit.hpke")
        try HpkeIngressSealer.sealFile(
            sourceURL: srcFile,
            recipientPublicKey: pk32,
            destinationURL: cryptoKitHpke
        )
        let drainedCryptoKit = try macrodocControlDrainHpkeIngressDir(
            vaultRoot: vRoot.path,
            outboxRoot: oRoot.path,
            ingressDir: iRoot.path
        )
        XCTAssertEqual(drainedCryptoKit, 1)
        XCTAssertFalse(FileManager.default.fileExists(atPath: cryptoKitHpke.path))
    }

    func testVaultPdfExportAndBackupStreaming() throws {
        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("vault-export-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        let vRoot = tmpRoot.appendingPathComponent("vault", isDirectory: true)
        let oRoot = tmpRoot.appendingPathComponent("outbox", isDirectory: true)
        let spoolDir = tmpRoot.appendingPathComponent("spool", isDirectory: true)
        try FileManager.default.createDirectory(
            at: vRoot.appendingPathComponent("db"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(
            at: vRoot.appendingPathComponent("cas/sha256"), withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: oRoot, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: spoolDir, withIntermediateDirectories: true)

        let uuidHex = "fedcba9876543210fedcba9876543210"
        let kVault = Data(repeating: 0x55, count: 32)
        let kOutbox = Data(repeating: 0x66, count: 32)
        _ = try macrodocControlUnlockVault(vaultRoot: vRoot.path, vaultUuidHex: uuidHex, kVaultBytes: kVault)
        try macrodocControlOpenOutbox(outboxRoot: oRoot.path, kekOutboxDbKeyBytes: kOutbox)

        let srcW = 320
        let srcH = 440
        let (pb, surface) = try makeSyntheticNv12Surface(
            width: srcW,
            height: srcH,
            inkXRange: 90...230,
            inkYRange: 140...280,
            inkLuma: 28,
            paperLuma: 238
        )
        _ = pb

        guard let eng = macrodoc_engine_create(spoolDir.path) else {
            XCTFail("macrodoc_engine_create returned nil")
            return
        }
        defer { macrodoc_engine_destroy(eng) }

        var ext = MacrodocExternalFrame(
            os_buffer_ptr: Unmanaged.passUnretained(surface).toOpaque(),
            width: UInt32(srcW),
            height: UInt32(srcH),
            crop_x: 0,
            crop_y: 0,
            crop_w: UInt32(srcW),
            crop_h: UInt32(srcH),
            format: MDOC_PIXFMT_NV12_FULLRANGE,
            timestamp_ns: 1_000_000,
            focal_length_px: 3100.0,
            rotation_deg: 0,
            flags: UInt32(MDOC_FRAME_FLAG_AF_SETTLED),
            external_quad_uv: (0, 0, 0, 0, 0, 0, 0, 0),
            external_doc_confidence: 0.0
        )
        var pageHandle: UInt64 = 0
        XCTAssertEqual(macrodoc_frame_plane_submit_still_capture(eng, 1, &ext, &pageHandle), 0)

        let engHandle = UInt64(UInt(bitPattern: eng))
        let batchUuid = "ios-batch-\(UUID().uuidString.lowercased())"
        let spec = FfiSaveBatchSpec(
            batchUuid: batchUuid,
            title: "Test Export",
            docDateIso: "2026-12-12",
            syncTarget: FfiSyncTargetRef(targetId: "default-paperless", targetKind: .paperlessNgx),
            localeCurrency: "EUR",
            localeHintDmy: true,
            origin: .scan
        )
        let commit = try macrodocControlSaveBatch(
            engineHandle: engHandle,
            vaultRoot: vRoot.path,
            outboxRoot: oRoot.path,
            spec: spec
        )
        XCTAssertTrue(commit.stagingWiped)
        let retry = try macrodocControlSaveBatch(
            engineHandle: engHandle,
            vaultRoot: vRoot.path,
            outboxRoot: oRoot.path,
            spec: spec
        )
        XCTAssertEqual(retry.docId, commit.docId)
        XCTAssertEqual(retry.jobId, commit.jobId)

        let roundtripPdf = try streamVaultPdfToFile(
            vaultRoot: vRoot.path,
            docId: commit.docId,
            destURL: tmpRoot.appendingPathComponent("decrypted.pdf"),
            scrubMode: 0
        )
        XCTAssertEqual(UInt64(roundtripPdf.count), commit.plaintextBytes)
        XCTAssertTrue(roundtripPdf.starts(with: Data("%PDF-".utf8)))

        let cleanPdf = try streamVaultPdfToFile(
            vaultRoot: vRoot.path,
            docId: commit.docId,
            destURL: tmpRoot.appendingPathComponent("clean.pdf"),
            scrubMode: 1
        )
        XCTAssertTrue(cleanPdf.starts(with: Data("%PDF-".utf8)))

        let kekHex = String(repeating: "ab", count: 32)
        let backupURL = tmpRoot.appendingPathComponent("test.mdocbackup")
        try macrodocControlExportRecoveryBackup(
            vaultRoot: vRoot.path,
            kekRecoveryHex: kekHex,
            outPath: backupURL.path
        )
        XCTAssertTrue(FileManager.default.fileExists(atPath: backupURL.path))
    }

    func testPdfKitRendersExportedSeg39Jbig2NonInverted() throws {
        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("pdfkit-seg39-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }
        try FileManager.default.createDirectory(at: tmpRoot, withIntermediateDirectories: true)

        let spoolDir = tmpRoot.appendingPathComponent("spool", isDirectory: true)
        try FileManager.default.createDirectory(at: spoolDir, withIntermediateDirectories: true)

        guard let eng = macrodoc_engine_create(spoolDir.path) else {
            XCTFail("macrodoc_engine_create returned nil")
            return
        }
        defer { macrodoc_engine_destroy(eng) }

        let srcW = 320
        let srcH = 440
        let (pb, surface) = try makeSyntheticNv12Surface(
            width: srcW,
            height: srcH,
            inkXRange: 70...249,
            inkYRange: 140...179,
            inkLuma: 18,
            paperLuma: 242
        )
        _ = pb

        var extFrame = MacrodocExternalFrame(
            os_buffer_ptr: Unmanaged.passUnretained(surface).toOpaque(),
            width: UInt32(srcW),
            height: UInt32(srcH),
            crop_x: 0,
            crop_y: 0,
            crop_w: UInt32(srcW),
            crop_h: UInt32(srcH),
            format: MDOC_PIXFMT_NV12_FULLRANGE,
            timestamp_ns: 1_000_000,
            focal_length_px: 1500.0,
            rotation_deg: 0,
            flags: UInt32(MDOC_FRAME_FLAG_AF_SETTLED),
            external_quad_uv: (0, 0, 0, 0, 0, 0, 0, 0),
            external_doc_confidence: 0.0
        )
        var pageHandle: UInt64 = 0
        let submitRc = macrodoc_frame_plane_submit_still_capture(eng, 7, &extFrame, &pageHandle)
        XCTAssertEqual(submitRc, 0)

        let pdfURL = tmpRoot.appendingPathComponent("seg39.pdf")
        let fd = open(pdfURL.path, O_RDWR | O_CREAT | O_TRUNC, 0o600)
        XCTAssertGreaterThanOrEqual(fd, 0)
        let streamRc = macrodoc_frame_plane_export_active_batch_pdf_to_fd(eng, "PDFKit Seg39 Check", fd)
        close(fd)
        XCTAssertEqual(streamRc, 0)

        guard let doc = PDFDocument(url: pdfURL), let page = doc.page(at: 0) else {
            XCTFail("PDFKit failed to parse exported Seg-39 PDF")
            return
        }
        let thumbSize = CGSize(width: 240, height: 330)
        let img = page.thumbnail(of: thumbSize, for: .mediaBox)
        guard let cgImg = img.cgImage else {
            XCTFail("PDFKit page.thumbnail produced nil cgImage")
            return
        }
        let rw = cgImg.width
        let rh = cgImg.height
        var rgba = [UInt8](repeating: 0, count: rw * rh * 4)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        guard
            let ctx = CGContext(
                data: &rgba,
                width: rw,
                height: rh,
                bitsPerComponent: 8,
                bytesPerRow: rw * 4,
                space: colorSpace,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
            )
        else {
            XCTFail("Failed to allocate RGBA CGContext")
            return
        }
        ctx.draw(cgImg, in: CGRect(x: 0, y: 0, width: rw, height: rh))

        // Top-left paper corner must render bright white (> 200), not inverted black.
        XCTAssertGreaterThan(rgba[0], 200)
        XCTAssertGreaterThan(rgba[1], 200)
        XCTAssertGreaterThan(rgba[2], 200)

        var darkCount = 0
        let totalPx = rw * rh
        for i in 0..<totalPx {
            if rgba[i * 4] < 80 && rgba[i * 4 + 1] < 80 && rgba[i * 4 + 2] < 80 {
                darkCount += 1
            }
        }
        XCTAssertGreaterThan(darkCount, 0, "PDFKit rendered zero dark foreground ink pixels")
        XCTAssertLessThan(darkCount, totalPx / 2, "PDFKit rendered inverted foreground ink")
    }

    private func makeSyntheticNv12Surface(
        width: Int,
        height: Int,
        inkXRange: ClosedRange<Int>,
        inkYRange: ClosedRange<Int>,
        inkLuma: UInt8,
        paperLuma: UInt8
    ) throws -> (CVPixelBuffer, IOSurfaceRef) {
        var pbOpt: CVPixelBuffer?
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            [kCVPixelBufferIOSurfacePropertiesKey as String: [:]] as CFDictionary,
            &pbOpt
        )
        guard status == kCVReturnSuccess,
            let pb = pbOpt,
            let surface = CVPixelBufferGetIOSurface(pb)?.takeUnretainedValue()
        else {
            throw XCTSkip("NV12 IOSurface unavailable in test environment")
        }
        CVPixelBufferLockBaseAddress(pb, [])
        if let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0)?.assumingMemoryBound(to: UInt8.self) {
            let yStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
            for y in 0..<height {
                let row = yBase.advanced(by: y * yStride)
                for x in 0..<width {
                    let inInk = inkXRange.contains(x) && inkYRange.contains(y)
                    row[x] = inInk ? inkLuma : paperLuma
                }
            }
        }
        if let uvBase = CVPixelBufferGetBaseAddressOfPlane(pb, 1)?.assumingMemoryBound(to: UInt8.self) {
            let uvStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1)
            for y in 0..<(height / 2) {
                memset(uvBase.advanced(by: y * uvStride), 128, width)
            }
        }
        CVPixelBufferUnlockBaseAddress(pb, [])
        return (pb, surface)
    }

    private func streamVaultPdfToFile(
        vaultRoot: String,
        docId: String,
        destURL: URL,
        scrubMode: UInt32
    ) throws -> Data {
        let fd = open(destURL.path, O_WRONLY | O_CREAT | O_TRUNC, 0o600)
        XCTAssertGreaterThanOrEqual(fd, 0)
        let rc: Int32 = vaultRoot.withCString { vCStr in
            docId.withCString { dCStr in
                macrodoc_vault_stream_pdf_to_fd(vCStr, dCStr, fd, scrubMode)
            }
        }
        close(fd)
        XCTAssertEqual(rc, 0)
        return try Data(contentsOf: destURL)
    }
}
