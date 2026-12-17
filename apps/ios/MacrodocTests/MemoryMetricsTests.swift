// SPDX-License-Identifier: MPL-2.0
import XCTest
import os

@testable import Macrodoc

/// Device release gate (`AGENTS.md §8`): measures full 400 DPI (`4096x5120`, 20-tile) capture +
/// PDF/A-3u export peak memory via native `XCTMemoryMetric()` under Xcode on physical iOS 27+ hardware
/// (`<= 418 MiB` ceiling).
final class MemoryMetricsTests: XCTestCase {
    private static func makeSyntheticNv12Surface(width: Int, height: Int) -> (CVPixelBuffer, IOSurfaceRef)? {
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
            return nil
        }
        CVPixelBufferLockBaseAddress(pb, [])
        if let yBase = CVPixelBufferGetBaseAddressOfPlane(pb, 0)?.assumingMemoryBound(to: UInt8.self) {
            let yStride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0)
            for y in 0..<height {
                let row = yBase.advanced(by: y * yStride)
                memset(row, 238, width)
                if y >= 240 && y < height - 240 && (y % 48) < 12 {
                    memset(row.advanced(by: 200), 28, width - 400)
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

    func testCaptureAndPdfExportPeakMemoryReleaseGate() throws {
        let fm = FileManager.default
        let tmpRoot = fm.temporaryDirectory
            .appendingPathComponent("mem-metric-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: tmpRoot) }
        try fm.createDirectory(at: tmpRoot, withIntermediateDirectories: true)

        let srcW = 4096
        let srcH = 5120
        guard let (pb, _) = Self.makeSyntheticNv12Surface(width: srcW, height: srcH) else {
            throw XCTSkip("NV12 IOSurface unavailable in current test host")
        }
        let box = PixelBufferBox(buffer: pb, timestampNs: 1_000_000)

        let opts = XCTMeasureOptions()
        opts.iterationCount = 3
        let metrics: [XCTMetric] = [XCTMemoryMetric()]
        let pipelineQueue = DispatchQueue(label: "com.sealambda.macrodoc.test.memgate", qos: .userInitiated)
        measure(metrics: metrics, options: opts) {
            let exp = expectation(description: "mem-gate-pass")
            pipelineQueue.async {
                defer { exp.fulfill() }
                withExtendedLifetime(box) {
                    let spoolDir = tmpRoot.appendingPathComponent(
                        "spool-\(UUID().uuidString)", isDirectory: true)
                    try? FileManager.default.createDirectory(at: spoolDir, withIntermediateDirectories: true)
                    guard let eng = macrodoc_engine_create(spoolDir.path), let surface = box.surface else {
                        XCTFail("macrodoc_engine_create or IOSurface returned nil")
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

                    let outPdf = spoolDir.appendingPathComponent("gate.pdf")
                    let fd = open(outPdf.path, O_WRONLY | O_CREAT | O_TRUNC, 0o600)
                    XCTAssertGreaterThanOrEqual(fd, 0)
                    let rc = "MemoryGate".withCString { cstr in
                        macrodoc_frame_plane_export_active_batch_pdf_to_fd(eng, cstr, fd)
                    }
                    close(fd)
                    XCTAssertEqual(rc, 0)
                    XCTAssertEqual(macrodoc_frame_plane_clear_batch(eng, 1), 0)
                }
            }
            wait(for: [exp], timeout: 60.0)
        }
    }

    /// Benchmarks production 400 DPI (`4096x5120`, 20 tiles) NV12 capture + PDF/A-3u export on
    /// physical Apple Silicon through the single shipped CPU tile pipeline (`macrodoc-imaging`).
    func testMultiTileCaptureAndPdfLatencyOnDevice() throws {
        let fm = FileManager.default
        let tmpRoot = fm.temporaryDirectory
            .appendingPathComponent("multitile-cpu-\(UUID().uuidString)", isDirectory: true)
        defer { try? fm.removeItem(at: tmpRoot) }
        try fm.createDirectory(at: tmpRoot, withIntermediateDirectories: true)

        let srcW = 4096
        let srcH = 5120
        guard let (pb, _) = Self.makeSyntheticNv12Surface(width: srcW, height: srcH) else {
            throw XCTSkip("NV12 IOSurface unavailable in current test host")
        }
        let box = PixelBufferBox(buffer: pb, timestampNs: 2_000_000)

        let pipelineQueue = DispatchQueue(label: "com.sealambda.macrodoc.test.bench", qos: .userInitiated)
        func runOnce(tag: String) throws -> (ms: Double, pdfBytes: Int) {
            let exp = expectation(description: "bench-\(tag)")
            let resultLock = OSAllocatedUnfairLock<Result<(ms: Double, pdfBytes: Int), Error>>(
                initialState: .success((0, 0)))
            pipelineQueue.async {
                defer { exp.fulfill() }
                let outcome: Result<(ms: Double, pdfBytes: Int), Error> = Result {
                    let spoolDir = tmpRoot.appendingPathComponent(
                        "spool-\(tag)-\(UUID().uuidString)", isDirectory: true)
                    try FileManager.default.createDirectory(at: spoolDir, withIntermediateDirectories: true)
                    guard let eng = macrodoc_engine_create(spoolDir.path), let surface = box.surface else {
                        XCTFail("macrodoc_engine_create or IOSurface returned nil")
                        return (0, 0)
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
                        timestamp_ns: 2_000_000,
                        focal_length_px: 3100.0,
                        rotation_deg: 0,
                        flags: UInt32(MDOC_FRAME_FLAG_AF_SETTLED),
                        external_quad_uv: (0, 0, 0, 0, 0, 0, 0, 0),
                        external_doc_confidence: 0.0
                    )
                    let t0 = CFAbsoluteTimeGetCurrent()
                    var pageHandle: UInt64 = 0
                    XCTAssertEqual(macrodoc_frame_plane_submit_still_capture(eng, 1, &ext, &pageHandle), 0)
                    let t1 = CFAbsoluteTimeGetCurrent()

                    let outPdf = spoolDir.appendingPathComponent("bench-\(tag).pdf")
                    let fd = open(outPdf.path, O_WRONLY | O_CREAT | O_TRUNC, 0o600)
                    XCTAssertGreaterThanOrEqual(fd, 0)
                    let rc = "Bench-\(tag)".withCString { cstr in
                        macrodoc_frame_plane_export_active_batch_pdf_to_fd(eng, cstr, fd)
                    }
                    close(fd)
                    let t2 = CFAbsoluteTimeGetCurrent()
                    let submitMs = (t1 - t0) * 1000.0
                    let exportMs = (t2 - t1) * 1000.0
                    let elapsedMs = (t2 - t0) * 1000.0
                    print(
                        String(
                            format: "  [%@] submit=%.2f ms export=%.2f ms total=%.2f ms", tag, submitMs,
                            exportMs, elapsedMs))
                    XCTAssertEqual(rc, 0)
                    XCTAssertEqual(macrodoc_frame_plane_clear_batch(eng, 1), 0)
                    let data = try Data(contentsOf: outPdf)
                    XCTAssertTrue(data.starts(with: Data("%PDF-".utf8)))
                    return (elapsedMs, data.count)
                }
                resultLock.withLock { $0 = outcome }
            }
            wait(for: [exp], timeout: 60.0)
            return try resultLock.withLock { $0 }.get()
        }

        _ = try runOnce(tag: "cpu-warm")

        var cpuRuns: [Double] = []
        var cpuPdfBytes = 0
        for i in 0..<3 {
            let c = try runOnce(tag: "cpu-\(i)")
            cpuRuns.append(c.ms)
            cpuPdfBytes = c.pdfBytes
        }
        let cpuMean = cpuRuns.reduce(0, +) / Double(cpuRuns.count)
        print(
            String(
                format: "CPU_MULTITILE_BENCH: dims=%dx%d cpu_mean_ms=%.2f cpu_pdf_bytes=%d",
                srcW, srcH, cpuMean, cpuPdfBytes
            )
        )
        XCTAssertGreaterThan(cpuPdfBytes, 512)
    }
}
