// SPDX-License-Identifier: MPL-2.0
@preconcurrency import AVFoundation
import CoreVideo
import Foundation
import ImageIO
import UIKit
@preconcurrency import Vision

extension CameraSessionController {
    nonisolated internal static func makeRgbaUIImage(
        from base: UnsafePointer<UInt8>,
        width: UInt32,
        height: UInt32
    ) -> UIImage? {
        guard width > 0, height > 0 else { return nil }
        let byteCount = Int(width) * Int(height) * 4
        let data = Data(bytes: base, count: byteCount)
        guard let provider = CGDataProvider(data: data as CFData) else { return nil }
        let cs = CGColorSpaceCreateDeviceRGB()
        let bitmapInfo = CGBitmapInfo(
            rawValue: CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
        )
        guard
            let cgImage = CGImage(
                width: Int(width),
                height: Int(height),
                bitsPerComponent: 8,
                bitsPerPixel: 32,
                bytesPerRow: Int(width) * 4,
                space: cs,
                bitmapInfo: bitmapInfo,
                provider: provider,
                decode: nil,
                shouldInterpolate: true,
                intent: .defaultIntent
            )
        else {
            return nil
        }
        return UIImage(cgImage: cgImage)
    }

    nonisolated internal static func loadZeroCopyPageThumbnail(
        engine: EngineHandleBox,
        pageHandle: UInt64
    ) -> UIImage? {
        var rgbaPtr: UnsafePointer<UInt8>?
        var w: UInt32 = 0
        var h: UInt32 = 0
        guard macrodoc_frame_plane_map_page_thumbnail_rgba8(engine.ptr, pageHandle, &rgbaPtr, &w, &h) == 0,
            let base = rgbaPtr, w > 0, h > 0
        else {
            return nil
        }
        defer { _ = macrodoc_frame_plane_release_page_thumbnail(engine.ptr, pageHandle) }
        return makeRgbaUIImage(from: base, width: w, height: h)
    }

    nonisolated internal static func mapCompareImage(
        engine: EngineHandleBox,
        pageHandle: UInt64,
        showOriginal: Bool,
        releaseAfterCopy: Bool
    ) -> UIImage? {
        var rgbaPtr: UnsafePointer<UInt8>?
        var w: UInt32 = 0
        var h: UInt32 = 0
        guard
            macrodoc_frame_plane_map_page_compare_rgba8(
                engine.ptr, pageHandle, showOriginal, &rgbaPtr, &w, &h
            ) == 0,
            let base = rgbaPtr, w > 0, h > 0
        else {
            return nil
        }
        defer {
            if releaseAfterCopy {
                _ = macrodoc_frame_plane_release_page_compare(engine.ptr, pageHandle)
            }
        }
        return makeRgbaUIImage(from: base, width: w, height: h)
    }

    /// Loads pixel-aligned Hold-to-Compare preview for `pageHandle` (`showOriginal`: Before vs. After).
    public func loadCompareImage(
        pageHandle: UInt64,
        showOriginal: Bool,
        releaseAfterCopy: Bool = true
    ) -> UIImage? {
        let engine = engineBox
        return pipelineQueue.sync {
            Self.mapCompareImage(
                engine: engine,
                pageHandle: pageHandle,
                showOriginal: showOriginal,
                releaseAfterCopy: releaseAfterCopy
            )
        }
    }

    /// Loads both pixel-aligned Before and After images on `pipelineQueue` and immediately releases
    /// the pinned Rust compare buffer so Hold-to-Compare toggles cleanly without retaining native RAM.
    public func loadComparePair(pageHandle: UInt64) async -> (before: UIImage?, after: UIImage?) {
        let engine = engineBox
        return await withCheckedContinuation { continuation in
            pipelineQueue.async {
                let after = Self.mapCompareImage(
                    engine: engine,
                    pageHandle: pageHandle,
                    showOriginal: false,
                    releaseAfterCopy: false
                )
                let before = Self.mapCompareImage(
                    engine: engine,
                    pageHandle: pageHandle,
                    showOriginal: true,
                    releaseAfterCopy: true
                )
                _ = macrodoc_frame_plane_release_page_compare(engine.ptr, pageHandle)
                continuation.resume(returning: (before, after))
            }
        }
    }

    public func releaseCompareCache(pageHandle: UInt64) {
        let engine = engineBox
        pipelineQueue.async {
            _ = macrodoc_frame_plane_release_page_compare(engine.ptr, pageHandle)
        }
    }

    /// Decodes an imported image via Apple `ImageIO` (`maxPixelSize = 2048`, orientation-baked,
    /// EXIF/GPS-stripped, zero `Photos.framework`) and ingests it into the active batch for review.
    @discardableResult
    public func ingestImportedImageURL(_ url: URL) -> Bool {
        let scoped = url.startAccessingSecurityScopedResource()
        defer {
            if scoped { url.stopAccessingSecurityScopedResource() }
        }
        guard let decoded = Self.decodeOrientationBakedRgba8(url: url, maxPixelSize: 2048) else {
            statusBanner = "Could not decode imported image."
            return false
        }
        let engine = engineBox
        let batch = batchSessionId
        let profile = activeProfile
        let (rc, pageHandle, glareWarn, thumbnail): (Int32, UInt64, Bool, UIImage?) = pipelineQueue.sync {
            var handle: UInt64 = 0
            let ingestRc: Int32 = decoded.rgba8.withUnsafeBufferPointer { buf in
                guard let base = buf.baseAddress else { return -2 }
                return macrodoc_frame_plane_ingest_imported_rgba8(
                    engine.ptr, batch, base, decoded.width, decoded.height, &handle
                )
            }
            guard ingestRc == 0, handle > 0 else {
                return (ingestRc, 0, false, nil)
            }
            var flags: UInt32 = 0
            _ = macrodoc_frame_plane_get_page_flags(engine.ptr, handle, &flags)
            if profile == .profileBForensic {
                _ = macrodoc_frame_plane_redewarp_page(engine.ptr, handle, nil, 0, 1)
            }
            let thumb = Self.loadZeroCopyPageThumbnail(engine: engine, pageHandle: handle)
            return (0, handle, (flags & 0x1) != 0, thumb)
        }
        guard rc == 0, pageHandle > 0 else {
            statusBanner = "Image import rejected (code \(rc))."
            return false
        }
        let item = CapturedPageItem(
            id: pageHandle,
            pageIndex: capturedPages.count + 1,
            profile: profile,
            needsReview: glareWarn,
            reviewReason: glareWarn ? "Glare occlusion override (NEEDS_REVIEW)" : nil,
            detectedBarcodes: [],
            thumbnail: thumbnail,
            isImportedImage: true
        )
        capturedPages.append(item)
        statusBanner = "Imported image into active batch (\(capturedPages.count) page(s))."
        return true
    }

    nonisolated internal static func decodeOrientationBakedRgba8(
        url: URL,
        maxPixelSize: Int
    ) -> (rgba8: [UInt8], width: UInt32, height: UInt32)? {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: maxPixelSize,
            kCGImageSourceShouldCacheImmediately: true,
        ]
        guard let cgImage = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary) else {
            return nil
        }
        let width = cgImage.width
        let height = cgImage.height
        guard width >= 32, height >= 32, width <= 8192, height <= 8192 else { return nil }

        var rgba = [UInt8](repeating: 255, count: width * height * 4)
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
        guard drawn else { return nil }
        return (rgba, UInt32(width), UInt32(height))
    }

    nonisolated internal static func inferLocaleHintDmy(locale: Locale = .current) -> Bool? {
        guard let fmt = DateFormatter.dateFormat(fromTemplate: "yMd", options: 0, locale: locale) else {
            return nil
        }
        var dayPos: String.Index?
        var monthPos: String.Index?
        var inQuote = false
        for idx in fmt.indices {
            let ch = fmt[idx]
            if ch == "'" {
                inQuote.toggle()
                continue
            }
            guard !inQuote else { continue }
            if ch == "d" && dayPos == nil { dayPos = idx }
            if (ch == "M" || ch == "L") && monthPos == nil { monthPos = idx }
        }
        if let dayPos, let monthPos {
            return dayPos < monthPos
        }
        return nil
    }

    nonisolated internal static func resolveFocalLengthPx(
        frameWidth: UInt32,
        optics: OpticalSensorSnapshot,
        overrideMatrixFocalPx: Float = 0.0,
        overrideMatrixRefWidthPx: Float = 0.0
    ) -> Float {
        let w = Float(max(frameWidth, 2))
        if overrideMatrixFocalPx.isFinite && overrideMatrixFocalPx > 10.0 && overrideMatrixRefWidthPx > 1.0 {
            return overrideMatrixFocalPx * (w / overrideMatrixRefWidthPx)
        }
        if optics.intrinsicFocalPxAtRefW.isFinite && optics.intrinsicFocalPxAtRefW > 10.0
            && optics.intrinsicRefWidthPx > 1.0
        {
            return optics.intrinsicFocalPxAtRefW * (w / optics.intrinsicRefWidthPx)
                * max(optics.zoomFactor, 1.0)
        }
        let fovDeg =
            (optics.videoFieldOfViewDeg > 5.0 && optics.videoFieldOfViewDeg < 170.0)
            ? optics.videoFieldOfViewDeg : 66.0
        let halfRad = fovDeg * (Float.pi / 360.0)
        return (w * 0.5 / max(tanf(halfRad), 0.1)) * max(optics.zoomFactor, 1.0)
    }

    nonisolated internal static func buildExternalFrame(_ input: ExternalFrameInput) -> MacrodocExternalFrame
    {
        // 1.5x center ROI crop.
        let cropW = (input.width * 2) / 3
        let cropH = (input.height * 2) / 3
        let cropX = (input.width - cropW) / 2
        let cropY = (input.height - cropH) / 2
        let surfacePtr: UnsafeRawPointer? = input.surface.map {
            UnsafeRawPointer(Unmanaged.passUnretained($0).toOpaque())
        }
        return MacrodocExternalFrame(
            os_buffer_ptr: surfacePtr,
            width: input.width,
            height: input.height,
            crop_x: cropX,
            crop_y: cropY,
            crop_w: cropW,
            crop_h: cropH,
            format: input.format,
            timestamp_ns: input.timestampNs,
            focal_length_px: input.focalLengthPx,
            exposure_time_s: max(input.exposureTimeS, 1e-4),
            working_distance_mm: input.workingDistanceMm
        )
    }

    nonisolated internal static func detectBarcodes(in pixelBuffer: CVPixelBuffer) -> [InertBarcodeResult] {
        let req = VNDetectBarcodesRequest()
        let handler = VNImageRequestHandler(cvPixelBuffer: pixelBuffer, options: [:])
        do {
            try handler.perform([req])
        } catch {
            return []
        }
        let fullW = Float(CVPixelBufferGetWidth(pixelBuffer))
        let fullH = Float(CVPixelBufferGetHeight(pixelBuffer))
        let cropW = Float((UInt32(fullW) * 2) / 3)
        let cropH = Float((UInt32(fullH) * 2) / 3)
        let cropX = Float((UInt32(fullW) - UInt32(cropW)) / 2)
        let cropY = Float((UInt32(fullH) - UInt32(cropH)) / 2)

        let observations = req.results ?? []
        var results: [InertBarcodeResult] = []
        for obs in observations {
            guard let payload = obs.payloadStringValue, !payload.isEmpty else { continue }
            let symName = obs.symbology.rawValue.replacingOccurrences(of: "VNBarcodeSymbology", with: "")
            let mandatoryChecksum: Bool
            switch obs.symbology {
            case .qr, .dataMatrix, .aztec, .pdf417, .ean13, .ean8, .upce, .code128:
                mandatoryChecksum = true
            default:
                mandatoryChecksum = false
            }
            // Convert Vision normalized bottom-left bbox on full buffer -> top-left normalized in 1.5x ROI.
            var roiBbox: [Float]?
            if cropW > 1.0 && cropH > 1.0 {
                let bb = obs.boundingBox
                let px0 = Float(bb.minX) * fullW
                let px1 = Float(bb.maxX) * fullW
                let py0 = (1.0 - Float(bb.maxY)) * fullH
                let py1 = (1.0 - Float(bb.minY)) * fullH
                let rx0 = min(max((px0 - cropX) / cropW, 0.0), 1.0)
                let ry0 = min(max((py0 - cropY) / cropH, 0.0), 1.0)
                let rx1 = min(max((px1 - cropX) / cropW, 0.0), 1.0)
                let ry1 = min(max((py1 - cropY) / cropH, 0.0), 1.0)
                if rx1 > rx0 + 0.005 && ry1 > ry0 + 0.005 {
                    roiBbox = [rx0, ry0, rx1, ry1]
                }
            }
            results.append(
                InertBarcodeResult(
                    symbology: symName,
                    rawPayload: payload,
                    hasMandatoryChecksum: mandatoryChecksum,
                    parityVerified: mandatoryChecksum && obs.confidence >= 0.75,
                    roiBboxNorm: roiBbox
                ))
        }
        return results
    }

    nonisolated internal static func extractSampleIntrinsicFocalPx(
        from sampleBuffer: CMSampleBuffer
    ) -> (fx: Float, width: Float)? {
        guard
            let cfData = CMGetAttachment(
                sampleBuffer,
                key: kCMSampleBufferAttachmentKey_CameraIntrinsicMatrix,
                attachmentModeOut: nil
            ) as? Data,
            cfData.count >= MemoryLayout<matrix_float3x3>.size
        else {
            return nil
        }
        let mat = cfData.withUnsafeBytes { $0.load(as: matrix_float3x3.self) }
        let fx = mat.columns.0.x
        guard fx.isFinite, fx > 10.0,
            let pb = CMSampleBufferGetImageBuffer(sampleBuffer)
        else {
            return nil
        }
        return (fx, Float(CVPixelBufferGetWidth(pb)))
    }

    nonisolated internal func processViewfinderSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        guard !overlayPausedLock.withLock({ $0 }) else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let tsNs = UInt64(max(0, CMTimeGetSeconds(pts)) * 1_000_000_000.0)
        let shouldAnalyze = viewfinderLastNsLock.withLock { lastNs -> Bool in
            if lastNs > 0 && tsNs >= lastNs && (tsNs - lastNs) < 50_000_000 {
                return false
            }
            lastNs = tsNs
            return true
        }
        guard shouldAnalyze, let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }

        let width = UInt32(CVPixelBufferGetWidth(pixelBuffer))
        let height = UInt32(CVPixelBufferGetHeight(pixelBuffer))
        let surface = CVPixelBufferGetIOSurface(pixelBuffer)?.takeUnretainedValue()
        let sampleIntrinsic = Self.extractSampleIntrinsicFocalPx(from: sampleBuffer)
        let opt = opticalLock.withLock { st -> OpticalSensorSnapshot in
            if let intr = sampleIntrinsic {
                st.intrinsicFocalPxAtRefW = intr.fx
                st.intrinsicRefWidthPx = intr.width
            }
            return st
        }
        let focalPx = Self.resolveFocalLengthPx(
            frameWidth: width,
            optics: opt,
            overrideMatrixFocalPx: sampleIntrinsic?.fx ?? 0.0,
            overrideMatrixRefWidthPx: sampleIntrinsic?.width ?? 0.0
        )
        var frame = Self.buildExternalFrame(
            ExternalFrameInput(
                surface: surface,
                width: width,
                height: height,
                format: MDOC_PIXFMT_NV12_FULLRANGE,
                timestampNs: tsNs,
                exposureTimeS: opt.exposureTimeS,
                focalLengthPx: focalPx,
                workingDistanceMm: opt.workingDistanceMm
            ))
        var telemetry = MacrodocHudTelemetry()
        let rc = withExtendedLifetime(pixelBuffer) {
            macrodoc_frame_plane_analyze_viewfinder(engineBox.ptr, &frame, &telemetry)
        }
        guard rc == 0 else { return }

        let snap = Self.makeHudSnapshot(from: telemetry)
        Task { @MainActor [weak self] in
            self?.applyViewfinderTelemetry(snap)
        }
    }

    nonisolated private static func makeHudSnapshot(from telemetry: MacrodocHudTelemetry) -> HudSnapshot {
        var points: [CGPoint] = []
        points.reserveCapacity(16 * 12)
        withUnsafeBytes(of: telemetry.mesh_vertices_uv) { raw in
            let floats = raw.bindMemory(to: Float.self)
            for i in stride(from: 0, to: min(floats.count, 16 * 12 * 2), by: 2) {
                points.append(CGPoint(x: CGFloat(floats[i]), y: CGFloat(floats[i + 1])))
            }
        }
        return HudSnapshot(
            docConfidence: telemetry.doc_confidence,
            focusMtfCenter: telemetry.focus_mtf_center,
            focusMtfCornerRatio: telemetry.focus_mtf_corner_ratio,
            glareClippedRatio: telemetry.glare_clipped_ratio,
            shadowRangeRatio: telemetry.shadow_range_ratio,
            postOisOmegaRadS: telemetry.post_ois_omega_rad_s,
            angularAccelRadS2: telemetry.angular_accel_rad_s2,
            tiltDeg: telemetry.tilt_deg,
            autoShutterGreen: telemetry.auto_shutter_green,
            twoPageBookDetected: telemetry.two_page_book_detected,
            thumbTouchesInkMoat: telemetry.thumb_touches_ink_moat,
            marginThumbWarning: telemetry.margin_thumb_warning,
            meshPointsUV: points
        )
    }

    private func applyViewfinderTelemetry(_ snap: HudSnapshot) {
        if let dev = videoDevice {
            let expS = Float(max(CMTimeGetSeconds(dev.exposureDuration), 1e-4))
            let iso = max(dev.iso, 25.0)
            let aperture = max(dev.lensAperture, 1.4)
            let ev100 = log2((aperture * aperture) / expS) - log2(iso / 100.0)
            let lux = max(1.0, 2.5 * pow(2.0, ev100))
            let hasVarAperture = dev.constituentDevices.count > 1 || aperture >= 2.7
            selectApertureForLux(lux, hasVariableAperture: hasVarAperture)
            opticalLock.withLock { st in
                st.exposureTimeS = expS
                st.iso = iso
                st.lensAperture = aperture
                st.zoomFactor = Float(dev.videoZoomFactor)
                st.hasVariableAperture = hasVarAperture
                st.estimatedLux = lux
            }
        }

        let wasGreen = hud.autoShutterGreen
        hud = snap
        if snap.autoShutterGreen && !wasGreen {
            playFocusLockTick()
        }
        if autoShutterEnabled && snap.autoShutterGreen && snap.docConfidence >= 0.85 {
            if let start = dwellStartTime {
                if start.duration(to: .now) >= .milliseconds(450) {
                    dwellStartTime = nil
                    triggerShutterIfStable(forceManual: false)
                }
            } else {
                dwellStartTime = .now
            }
        } else {
            dwellStartTime = nil
        }
    }
}

// MARK: - AVCaptureVideoDataOutputSampleBufferDelegate, PhotoCapture & Controls

extension CameraSessionController:
    AVCaptureVideoDataOutputSampleBufferDelegate,
    AVCapturePhotoCaptureDelegate,
    AVCaptureSessionControlsDelegate
{
    nonisolated public func captureOutput(
        _ output: AVCaptureOutput,
        didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        processViewfinderSampleBuffer(sampleBuffer)
    }

    nonisolated public func photoOutput(
        _ output: AVCapturePhotoOutput,
        didFinishProcessingPhoto photo: AVCapturePhoto,
        error: Error?
    ) {
        guard error == nil, let pixelBuffer = photo.pixelBuffer else { return }
        let tsNs = UInt64(max(0, CMTimeGetSeconds(photo.timestamp)) * 1_000_000_000.0)
        let box = PixelBufferBox(buffer: pixelBuffer, timestampNs: tsNs)
        let barcodes = Self.detectBarcodes(in: pixelBuffer)
        let calFx = photo.cameraCalibrationData?.intrinsicMatrix.columns.0.x ?? 0.0
        let calRefW = Float(photo.cameraCalibrationData?.intrinsicMatrixReferenceDimensions.width ?? 0.0)
        let opt = opticalLock.withLock { $0 }

        Task { @MainActor [weak self] in
            guard let self else { return }
            let engine = self.engineBox
            let batch = self.batchSessionId
            let profile = self.activeProfile
            self.pendingPipelineJobs += 1
            self.pipelineQueue.async { [weak self] in
                let (rc, pageHandle) = CameraSessionController.ingestCapture(
                    box: box, optics: opt, engine: engine, batch: batch,
                    overrideMatrixFocalPx: calFx, overrideMatrixRefWidthPx: calRefW
                )
                let ingested = rc == 0 && pageHandle > 0
                if ingested, let hint = barcodes.first, let bbox = hint.roiBboxNorm, bbox.count == 4 {
                    hint.symbology.withCString { symCStr in
                        hint.rawPayload.withCString { payloadCStr in
                            bbox.withUnsafeBufferPointer { boxBuf in
                                guard let base = boxBuf.baseAddress else { return }
                                _ = macrodoc_frame_plane_set_page_barcode_hint(
                                    engine.ptr,
                                    pageHandle,
                                    symCStr,
                                    payloadCStr,
                                    hint.hasMandatoryChecksum,
                                    base
                                )
                            }
                        }
                    }
                }
                var stillFlags: UInt32 = 0
                if ingested {
                    _ = macrodoc_frame_plane_get_page_flags(engine.ptr, pageHandle, &stillFlags)
                }
                let glareWarn = (stillFlags & 0x1) != 0
                let marginThumbWarn = (stillFlags & 0x2) != 0
                if ingested, profile == .profileBForensic {
                    _ = macrodoc_frame_plane_redewarp_page(engine.ptr, pageHandle, nil, 0, 1)
                }
                let thumbnail =
                    ingested
                    ? CameraSessionController.loadZeroCopyPageThumbnail(
                        engine: engine, pageHandle: pageHandle)
                    : nil
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.pendingPipelineJobs -= 1
                    guard ingested else {
                        self.statusBanner =
                            rc == -8
                            ? "Finger overlaps text — move thumb off ink to capture."
                            : "Capture rejected (code \(rc))."
                        return
                    }
                    guard batch == self.batchSessionId else {
                        // The batch was cleared while this still was being ingested; drop the late page.
                        _ = macrodoc_frame_plane_clear_batch(engine.ptr, batch)
                        return
                    }
                    let needsReview = glareWarn
                    if glareWarn {
                        self.statusBanner = "Captured with glare — tagged NEEDS_REVIEW."
                    } else if marginThumbWarn {
                        self.statusBanner = "Captured with margin thumb warning."
                    }
                    let item = CapturedPageItem(
                        id: pageHandle,
                        pageIndex: self.capturedPages.count + 1,
                        profile: profile,
                        needsReview: needsReview,
                        reviewReason: needsReview ? "Glare occlusion override (NEEDS_REVIEW)" : nil,
                        detectedBarcodes: barcodes,
                        thumbnail: thumbnail
                    )
                    self.capturedPages.append(item)
                    self.reportSystemPressure(availableBytes: UInt64(os_proc_available_memory()))
                }
            }
        }
    }

    /// Blocking engine submit for one finished NV12 still; called on `pipelineQueue`.
    nonisolated private static func ingestCapture(
        box: PixelBufferBox,
        optics: OpticalSensorSnapshot,
        engine: EngineHandleBox,
        batch: UInt64,
        overrideMatrixFocalPx: Float = 0.0,
        overrideMatrixRefWidthPx: Float = 0.0
    ) -> (rc: Int32, pageHandle: UInt64) {
        let focalPx = resolveFocalLengthPx(
            frameWidth: box.width,
            optics: optics,
            overrideMatrixFocalPx: overrideMatrixFocalPx,
            overrideMatrixRefWidthPx: overrideMatrixRefWidthPx
        )
        var frame = buildExternalFrame(
            ExternalFrameInput(
                surface: box.surface,
                width: box.width,
                height: box.height,
                format: MDOC_PIXFMT_NV12_FULLRANGE,
                timestampNs: box.timestampNs,
                exposureTimeS: optics.exposureTimeS,
                focalLengthPx: focalPx,
                workingDistanceMm: optics.workingDistanceMm
            ))
        var pageHandle: UInt64 = 0
        let rc: Int32 = withExtendedLifetime(box) {
            macrodoc_frame_plane_submit_still_capture(engine.ptr, batch, &frame, &pageHandle)
        }
        return (rc, pageHandle)
    }

    nonisolated public func sessionControlsDidBecomeActive(_ session: AVCaptureSession) {}
    nonisolated public func sessionControlsWillEnterFullscreenAppearance(_ session: AVCaptureSession) {}
    nonisolated public func sessionControlsWillExitFullscreenAppearance(_ session: AVCaptureSession) {}
    nonisolated public func sessionControlsDidBecomeInactive(_ session: AVCaptureSession) {}
}
