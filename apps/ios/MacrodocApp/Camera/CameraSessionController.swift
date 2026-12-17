// SPDX-License-Identifier: MPL-2.0
@preconcurrency import AVFoundation
import AVKit
import CoreHaptics
import CoreMotion
import CoreVideo
import Foundation
import SwiftUI
import UIKit
import os

/// Production iOS 27 camera, LiDAR dToF RANSAC, single-pose ISP `NV12`, `CoreHaptics`, and C-ABI coordinator.
@MainActor
public final class CameraSessionController: NSObject, ObservableObject {
    public let session = AVCaptureSession()
    public let engineBox: EngineHandleBox

    private let sessionQueue = DispatchQueue(
        label: "com.sealambda.macrodoc.camera.session", qos: .userInitiated)
    /// Serial queue for the blocking engine calls (capture ingest, batch export, vault commit) so they
    /// never stall the main thread; one job at a time keeps a single full-resolution frame alive.
    let pipelineQueue = DispatchQueue(label: "com.sealambda.macrodoc.camera.pipeline", qos: .userInitiated)
    private let videoOutputQueue = DispatchQueue(
        label: "com.sealambda.macrodoc.camera.video", qos: .userInteractive)
    private let controlsQueue = DispatchQueue(label: "com.sealambda.macrodoc.camera.controls")

    nonisolated private let videoOutput = AVCaptureVideoDataOutput()
    private let photoOutput = AVCapturePhotoOutput()
    var videoDevice: AVCaptureDevice?
    private weak var previewLayerRef: AVCaptureVideoPreviewLayer?
    private var rotationCoordinator: AVCaptureDevice.RotationCoordinator?
    private var previewRotationObs: NSKeyValueObservation?
    private var captureRotationObs: NSKeyValueObservation?
    private let motionManager = CMMotionManager()
    private var hapticEngine: CHHapticEngine?

    let opticalLock = OSAllocatedUnfairLock(initialState: OpticalSensorSnapshot())
    /// Throttles viewfinder CV/telemetry inference to `<= 20 Hz` (`50 ms`) to save battery/thermals.
    let viewfinderLastNsLock = OSAllocatedUnfairLock(initialState: UInt64(0))
    /// Tracks whether a modal overlay (Vault, Viewer, Batch Review, Settings) has paused capture + IMU.
    let overlayPausedLock = OSAllocatedUnfairLock(initialState: false)

    // Published scanner UI state (shutter, profile, review flags)
    @Published public var isSessionRunning: Bool = false
    @Published public var autoShutterEnabled: Bool = true {
        didSet { updateCaptureReady() }
    }
    @Published public var captureMode: CaptureModePreset = .auto
    @Published public var activeProfile: DocumentCaptureProfile = .profileAMrc
    @Published public var zoomFactor: CGFloat = 1.0
    @Published public var previewRoiScale: CGFloat = 1.5
    @Published public var recommendedStopFNumber: Float = 2.8
    @Published public var estimatedLux: Float = 400.0
    @Published public var hasOcrPackInstalled: Bool = true
    @Published public var hud: HudSnapshot = HudSnapshot()
    @Published public var capturedPages: [CapturedPageItem] = []
    @Published public var statusBanner: String?
    @Published public var lastSavedPdfURL: URL?
    @Published public var lastCommittedSummary: FfiCommitSummary?

    var batchSessionId: UInt64 = 1
    private var currentBatchUuid: String?
    /// `Documents/Inbox/` copies of images in the unsaved batch; deleted only after the batch commits.
    var inboxCopiesInBatch: [URL] = []
    private var isConfigured = false
    private var lastFrameSubmitUptime: TimeInterval = 0
    /// Capture ingests and batch saves queued or running on `pipelineQueue`; the shutter and Save
    /// wait for zero so a save never exports a batch that is still gaining pages.
    var pendingPipelineJobs = 0 {
        didSet { updateCaptureReady() }
    }

    public init(spoolRootURL: URL) {
        self.engineBox = EngineHandleBox(spoolRoot: spoolRootURL.path)
        super.init()

        prepareHaptics()
        configureGyroRing()
        registerThermalObserver()
    }

    // MARK: - Session Setup, Sensor-Aware ROI & f/2.8 Control

    public func startCameraIfAuthorized() {
        guard !overlayPausedLock.withLock({ $0 }) else { return }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            configureAndStartSession()
        case .notDetermined:
            Task { @MainActor [weak self] in
                let granted = await AVCaptureDevice.requestAccess(for: .video)
                guard let self else { return }
                guard !self.overlayPausedLock.withLock({ $0 }) else { return }
                if granted {
                    self.configureAndStartSession()
                } else {
                    self.statusBanner = "Camera access denied in Settings."
                }
            }
        default:
            statusBanner = "Camera access denied in Settings."
        }
    }

    public func stopCamera() {
        let session = self.session
        sessionQueue.async { [weak self] in
            if session.isRunning {
                session.stopRunning()
            }
            Task { @MainActor [weak self] in
                self?.isSessionRunning = false
            }
        }
    }

    /// Stops both `AVCaptureSession` and 200 Hz `CMMotionManager` updates whenever a modal overlay
    /// (Vault, Viewer, Batch Review, Settings) covers the viewfinder.
    public func pauseCaptureForOverlay() {
        overlayPausedLock.withLock { $0 = true }
        if motionManager.isDeviceMotionActive {
            motionManager.stopDeviceMotionUpdates()
        }
        stopCamera()
    }

    /// Resumes `CMMotionManager` and `AVCaptureSession` once all overlays dismiss.
    public func resumeCaptureAfterOverlay() {
        overlayPausedLock.withLock { $0 = false }
        if !motionManager.isDeviceMotionActive {
            configureGyroRing()
        }
        startCameraIfAuthorized()
    }

    private func configureAndStartSession() {
        let needsConfigure = !isConfigured
        isConfigured = true
        let session = self.session
        let videoOutput = self.videoOutput
        let photoOutput = self.photoOutput
        let videoOutputQueue = self.videoOutputQueue
        let controlsQueue = self.controlsQueue

        sessionQueue.async { [weak self] in
            guard let self else { return }
            if needsConfigure {
                let capturedDevice = self.configureSessionGraph(
                    session: session,
                    videoOutput: videoOutput,
                    photoOutput: photoOutput,
                    videoOutputQueue: videoOutputQueue,
                    controlsQueue: controlsQueue
                )
                Task { @MainActor [weak self] in
                    self?.videoDevice = capturedDevice
                    self?.syncRotationCoordinator()
                }
            }

            guard !self.overlayPausedLock.withLock({ $0 }) else {
                if session.isRunning {
                    session.stopRunning()
                }
                Task { @MainActor [weak self] in
                    self?.isSessionRunning = false
                }
                return
            }

            if !session.isRunning {
                session.startRunning()
            }
            Task { @MainActor [weak self] in
                self?.isSessionRunning = true
            }
        }
    }

    nonisolated private func configureSessionGraph(
        session: AVCaptureSession,
        videoOutput: AVCaptureVideoDataOutput,
        photoOutput: AVCapturePhotoOutput,
        videoOutputQueue: DispatchQueue,
        controlsQueue: DispatchQueue
    ) -> AVCaptureDevice? {
        session.beginConfiguration()
        session.sessionPreset = .photo

        let preferredDevice =
            AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: .back)
        var selectedDevice: AVCaptureDevice?
        var selectedMaxPhotoDim: CMVideoDimensions?
        if let device = preferredDevice,
            let input = try? AVCaptureDeviceInput(device: device),
            session.canAddInput(input)
        {
            session.addInput(input)
            selectedDevice = device
            selectedMaxPhotoDim = configureWideCameraDevice(device)
        }

        // Zero-copy NV12 full-range viewfinder stream (never P010 two-pose).
        videoOutput.videoSettings = [
            kCVPixelBufferPixelFormatTypeKey as String: Int(
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        ]
        videoOutput.alwaysDiscardsLateVideoFrames = true
        if session.canAddOutput(videoOutput) {
            session.addOutput(videoOutput)
            if let videoConn = videoOutput.connection(with: .video),
                videoConn.isCameraIntrinsicMatrixDeliverySupported
            {
                videoConn.isCameraIntrinsicMatrixDeliveryEnabled = true
            }
        }
        videoOutput.setSampleBufferDelegate(self, queue: videoOutputQueue)

        photoOutput.maxPhotoQualityPrioritization = .quality
        if session.canAddOutput(photoOutput) {
            session.addOutput(photoOutput)
            if let maxDim = selectedMaxPhotoDim {
                photoOutput.maxPhotoDimensions = maxDim
            }
        }

        Self.configureHardwareCameraControls(
            session: session,
            device: selectedDevice,
            delegate: self,
            controlsQueue: controlsQueue,
            controller: self
        )
        session.commitConfiguration()
        return selectedDevice
    }

    nonisolated private func configureWideCameraDevice(_ device: AVCaptureDevice) -> CMVideoDimensions? {
        try? device.lockForConfiguration()
        if device.isFocusModeSupported(.continuousAutoFocus) {
            device.focusMode = .continuousAutoFocus
        }
        let lensAperture = device.lensAperture
        let deviceZoom = Float(device.videoZoomFactor)
        let fovDeg =
            device.activeFormat.geometricDistortionCorrectedVideoFieldOfView > 0
            ? device.activeFormat.geometricDistortionCorrectedVideoFieldOfView
            : device.activeFormat.videoFieldOfView
        let maxDim = device.activeFormat.supportedMaxPhotoDimensions.max(by: {
            ($0.width * $0.height) < ($1.width * $1.height)
        })
        device.unlockForConfiguration()

        let roiScale: Float =
            if let maxDim {
                macrodoc_frame_plane_recommended_roi_scale(
                    UInt32(max(maxDim.width, 0)), UInt32(max(maxDim.height, 0)))
            } else {
                1.0
            }
        let hasVarAperture = device.constituentDevices.count > 1 || lensAperture >= 2.7
        opticalLock.withLock { st in
            st.lensAperture = lensAperture
            st.zoomFactor = deviceZoom
            if fovDeg > 5.0 && fovDeg < 170.0 {
                st.videoFieldOfViewDeg = fovDeg
            }
            st.hasVariableAperture = hasVarAperture
            st.use15xRoi = roiScale > 1.25
        }
        let publishedScale = CGFloat(roiScale)
        Task { @MainActor [weak self] in
            self?.previewRoiScale = publishedScale
        }
        return maxDim
    }

    nonisolated private static func configureHardwareCameraControls(
        session: AVCaptureSession,
        device: AVCaptureDevice?,
        delegate: AVCaptureSessionControlsDelegate,
        controlsQueue: DispatchQueue,
        controller: CameraSessionController
    ) {
        guard session.supportsControls, let device else { return }
        session.setControlsDelegate(delegate, queue: controlsQueue)

        let zoomSlider = AVCaptureSystemZoomSlider(device: device) { [weak controller] newZoom in
            Task { @MainActor [weak controller] in
                controller?.zoomFactor = newZoom
            }
        }
        if session.canAddControl(zoomSlider) {
            session.addControl(zoomSlider)
        }

        let titles = CaptureModePreset.allCases.map(\.title)
        let modePicker = AVCaptureIndexPicker(
            "Mode", symbolName: "doc.viewfinder", localizedIndexTitles: titles)
        modePicker.setActionQueue(controlsQueue) { [weak controller] idx in
            guard let preset = CaptureModePreset(rawValue: idx) else { return }
            Task { @MainActor [weak controller] in
                controller?.applyCaptureMode(preset)
            }
        }
        if session.canAddControl(modePicker) {
            session.addControl(modePicker)
        }
    }

    public func applyCaptureMode(_ preset: CaptureModePreset) {
        captureMode = preset
        // Automatic `Profile B Forensic` switch on ID / MRZ mode.
        if preset == .twoSideId {
            activeProfile = .profileBForensic
        } else if preset == .auto && activeProfile == .profileBForensic {
            activeProfile = .profileAMrc
        }
    }

    public func selectApertureForLux(_ lux: Float, hasVariableAperture: Bool) {
        estimatedLux = lux
        recommendedStopFNumber = (hasVariableAperture && lux >= 250.0) ? 2.8 : 1.78
    }

    public func makeCameraControlInteraction() -> AVCaptureEventInteraction {
        AVCaptureEventInteraction { [weak self] event in
            guard event.phase == .ended else { return }
            Task { @MainActor [weak self] in
                self?.triggerShutterIfStable(forceManual: true)
            }
        }
    }

    // MARK: - Capture Actions & Profile A <-> B Non-Destructive Toggle

    /// Tells the Rust shutter whether a trigger leads to a capture, so that it does not spend one.
    private func updateCaptureReady() {
        let ready = autoShutterEnabled && pendingPipelineJobs == 0
        opticalLock.withLock { $0.captureReady = ready }
    }

    public func triggerShutterIfStable(forceManual: Bool = false) {
        if !forceManual && !hud.autoShutterGreen {
            return
        }
        guard pendingPipelineJobs == 0 else { return }
        let now = ProcessInfo.processInfo.systemUptime
        guard now - lastFrameSubmitUptime > 0.25 else { return }
        lastFrameSubmitUptime = now

        if hud.glareClippedRatio > 0.10 {
            playGlareDoublePulse()
        } else {
            playShutterDwellRampAndSnap()
        }

        let settings = AVCapturePhotoSettings(format: [
            kCVPixelBufferPixelFormatTypeKey as String: Int(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        ])
        settings.photoQualityPrioritization = .quality
        if photoOutput.isCameraCalibrationDataDeliverySupported
            && settings.virtualDeviceConstituentPhotoDeliveryEnabledDevices.count >= 2
        {
            settings.isCameraCalibrationDataDeliveryEnabled = true
        }
        // Each capture must opt in to the full sensor resolution configured on the output.
        settings.maxPhotoDimensions = photoOutput.maxPhotoDimensions
        photoOutput.capturePhoto(with: settings, delegate: self)
    }

    public func toggleProfileForPage(_ pageId: UInt64) {
        guard let idx = capturedPages.firstIndex(where: { $0.id == pageId }) else { return }
        let nextProfile: DocumentCaptureProfile =
            capturedPages[idx].profile == .profileAMrc
            ? .profileBForensic
            : .profileAMrc
        let engine = engineBox
        let expectedBatch = batchSessionId
        pendingPipelineJobs += 1
        pipelineQueue.async { [weak self] in
            let rc = macrodoc_frame_plane_redewarp_page(
                engine.ptr,
                pageId,
                nil,
                0,
                nextProfile.rawValue
            )
            let updatedThumb =
                rc == 0
                ? Self.loadZeroCopyPageThumbnail(engine: engine, pageHandle: pageId)
                : nil
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.pendingPipelineJobs -= 1
                guard rc == 0, expectedBatch == self.batchSessionId,
                    let currentIdx = self.capturedPages.firstIndex(where: { $0.id == pageId })
                else {
                    return
                }
                self.capturedPages[currentIdx].profile = nextProfile
                self.activeProfile = nextProfile
                self.capturedPages[currentIdx].thumbnail = updatedThumb
            }
        }
    }

    public func reorderPages(from source: IndexSet, to destination: Int) {
        capturedPages.move(fromOffsets: source, toOffset: destination)
        for idx in capturedPages.indices {
            capturedPages[idx].pageIndex = idx + 1
        }
        let orderedHandles = capturedPages.map(\.id)
        let engine = self.engineBox
        let batch = self.batchSessionId
        pipelineQueue.async {
            orderedHandles.withUnsafeBufferPointer { buf in
                guard let base = buf.baseAddress else { return }
                _ = macrodoc_frame_plane_reorder_pages(engine.ptr, batch, base, buf.count)
            }
        }
    }

    /// One-tap local-first `"Save"`, run on `pipelineQueue`:
    /// Atomically exports PDF/A-3u and commits directly to `SQLCipher`/`CAS` (plus `outbox_spool`
    /// only when an explicit `syncTarget` is configured) via `macrodocControlSaveBatch`.
    @discardableResult
    public func saveCurrentBatchAsPdfA(
        keystore: IosKeystoreBridge,
        title: String? = nil,
        docDateIso: String = "",
        syncTarget: FfiSyncTargetRef? = nil
    ) async -> FfiCommitSummary? {
        guard !capturedPages.isEmpty, pendingPipelineJobs == 0 else { return nil }
        if !keystore.isUnlocked {
            keystore.unlockOrProvisionVault()
        }
        guard keystore.isUnlocked else {
            statusBanner = keystore.lastKeystoreNotice ?? "Unlock vault before saving."
            return nil
        }

        let batchUuid: String
        do {
            if syncTarget != nil {
                try keystore.ensureOutboxOpen()
            }
            if let existingUuid = currentBatchUuid {
                batchUuid = existingUuid
            } else {
                let manifest = try macrodocControlNewBatchManifest(
                    profile: activeProfile.ffiProfile,
                    pageCount: UInt32(capturedPages.count)
                )
                batchUuid = manifest.sessionUlid
                currentBatchUuid = batchUuid
            }
        } catch {
            statusBanner = "Vault commit failed: \(error.localizedDescription)"
            return nil
        }

        let effectiveTitle = title?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let batchOrigin: FfiDocumentOrigin =
            capturedPages.allSatisfy(\.isImportedImage) ? .importImage : .scan
        let localeCurrency = Locale.current.currency?.identifier
        let localeHintDmy = Self.inferLocaleHintDmy()
        let engine = engineBox
        let engineHandle = UInt64(UInt(bitPattern: engine.ptr))
        let vaultRoot = keystore.roots.vaultRoot.path
        let outboxRoot: String? = syncTarget != nil ? keystore.roots.outboxRoot.path : nil
        let savedInboxCopies = inboxCopiesInBatch

        pendingPipelineJobs += 1
        let outcome: BatchSaveOutcome = await withCheckedContinuation { continuation in
            pipelineQueue.async {
                do {
                    let summary = try macrodocControlSaveBatch(
                        engineHandle: engineHandle,
                        vaultRoot: vaultRoot,
                        outboxRoot: outboxRoot,
                        spec: FfiSaveBatchSpec(
                            batchUuid: batchUuid,
                            title: effectiveTitle,
                            docDateIso: docDateIso,
                            syncTarget: syncTarget,
                            localeCurrency: localeCurrency,
                            localeHintDmy: localeHintDmy,
                            origin: batchOrigin
                        )
                    )
                    continuation.resume(returning: .committed(summary))
                } catch {
                    continuation.resume(
                        returning: .failed("Vault commit failed: \(error.localizedDescription)"))
                }
            }
        }
        pendingPipelineJobs -= 1

        switch outcome {
        case .committed(let summary):
            lastSavedPdfURL = nil
            lastCommittedSummary = summary
            currentBatchUuid = nil
            for url in savedInboxCopies {
                try? FileManager.default.removeItem(at: url)
            }
            inboxCopiesInBatch.removeAll(where: savedInboxCopies.contains)
            if let filename = summary.deterministicFilename, summary.jobId != nil {
                statusBanner = "Saved \(filename) to vault & outbox."
            } else {
                statusBanner = "Saved to encrypted vault."
            }
            clearBatch()
            return summary
        case .failed(let message):
            statusBanner = message
            return nil
        }
    }

    public func clearBatch() {
        let discardedBatch = batchSessionId
        let engine = engineBox
        pipelineQueue.async {
            _ = macrodoc_frame_plane_clear_batch(engine.ptr, discardedBatch)
        }
        capturedPages.removeAll()
        batchSessionId &+= 1
    }
}

extension CameraSessionController {
    public func refreshOcrAvailability(modelsRoot: String) {
        let installed = (try? macrodocControlListModelPacks(modelsRoot: modelsRoot)) ?? []
        hasOcrPackInstalled = installed.contains { $0.packId == "ppocrv5-base" && $0.installed }
    }

    /// Binds `AVCaptureDevice.RotationCoordinator` to the live preview layer so both preview
    /// display rotation and `MacrodocExternalFrame.rotation_deg` stay horizon-level across
    /// portrait, landscape, and iPad orientations.
    public func attachPreviewLayer(_ previewLayer: AVCaptureVideoPreviewLayer) {
        previewLayerRef = previewLayer
        syncRotationCoordinator()
    }

    private func syncRotationCoordinator() {
        guard let device = videoDevice, let previewLayer = previewLayerRef else { return }
        previewRotationObs?.invalidate()
        captureRotationObs?.invalidate()
        let coordinator = AVCaptureDevice.RotationCoordinator(device: device, previewLayer: previewLayer)
        rotationCoordinator = coordinator

        let applyPreview: @MainActor (CGFloat) -> Void = { [weak self] angle in
            guard let conn = self?.previewLayerRef?.connection, conn.isVideoRotationAngleSupported(angle)
            else {
                return
            }
            conn.videoRotationAngle = angle
            let deg = Self.quantizeRotationDeg(angle)
            self?.opticalLock.withLock { $0.previewRotationDeg = deg }
        }
        let applyCapture: @Sendable (CGFloat) -> Void = { [weak self] angle in
            let deg = Self.quantizeRotationDeg(angle)
            self?.opticalLock.withLock { $0.rotationDeg = deg }
        }

        applyPreview(coordinator.videoRotationAngleForHorizonLevelPreview)
        applyCapture(coordinator.videoRotationAngleForHorizonLevelCapture)

        previewRotationObs = coordinator.observe(
            \.videoRotationAngleForHorizonLevelPreview,
            options: [.new]
        ) { _, change in
            guard let angle = change.newValue else { return }
            Task { @MainActor in
                applyPreview(angle)
            }
        }
        captureRotationObs = coordinator.observe(
            \.videoRotationAngleForHorizonLevelCapture,
            options: [.new]
        ) { _, change in
            guard let angle = change.newValue else { return }
            applyCapture(angle)
        }
    }

    /// Turns a normalized top-left point of an upright image clockwise by `deg`.
    nonisolated internal static func rotateUV(_ p: CGPoint, clockwiseDeg deg: UInt32) -> CGPoint {
        switch deg {
        case 90: return CGPoint(x: 1 - p.y, y: p.x)
        case 180: return CGPoint(x: 1 - p.x, y: 1 - p.y)
        case 270: return CGPoint(x: p.y, y: 1 - p.x)
        default: return p
        }
    }

    nonisolated internal static func quantizeRotationDeg(_ angle: CGFloat) -> UInt32 {
        let normalized = (Int(angle.rounded()) % 360 + 360) % 360
        switch ((normalized + 45) / 90) % 4 {
        case 1: return 90
        case 2: return 180
        case 3: return 270
        default: return 0
        }
    }

    func reportSystemPressure(availableBytes: UInt64) {
        let tier: UInt32
        switch ProcessInfo.processInfo.thermalState {
        case .nominal: tier = 0
        case .fair: tier = 1
        case .serious: tier = 2
        case .critical: tier = 3
        @unknown default: tier = 1
        }
        macrodoc_frame_plane_notify_system_pressure(engineBox.ptr, availableBytes, tier)
    }

    private func registerThermalObserver() {
        NotificationCenter.default.addObserver(
            forName: ProcessInfo.thermalStateDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.reportSystemPressure(availableBytes: UInt64(os_proc_available_memory()))
            }
        }
    }

    private func configureGyroRing() {
        Self.startGyroUpdates(motionManager: motionManager, engine: engineBox)
    }

    nonisolated private static func startGyroUpdates(
        motionManager: CMMotionManager,
        engine: EngineHandleBox
    ) {
        guard motionManager.isDeviceMotionAvailable else { return }
        motionManager.deviceMotionUpdateInterval = 1.0 / 200.0
        let motionQueue = OperationQueue()
        motionQueue.name = "com.sealambda.macrodoc.camera.motion"
        motionQueue.maxConcurrentOperationCount = 1
        motionManager.startDeviceMotionUpdates(to: motionQueue) { motion, _ in
            guard let motion else { return }
            let gyro: [Float] = [
                Float(motion.rotationRate.x),
                Float(motion.rotationRate.y),
                Float(motion.rotationRate.z),
            ]
            let grav: [Float] = [
                Float(motion.gravity.x * 9.80665),
                Float(motion.gravity.y * 9.80665),
                Float(motion.gravity.z * 9.80665),
            ]
            let tsNs = UInt64(max(0, motion.timestamp) * 1_000_000_000.0)
            gyro.withUnsafeBufferPointer { gBuf in
                grav.withUnsafeBufferPointer { grBuf in
                    macrodoc_frame_plane_push_imu_sample(
                        engine.ptr, tsNs, gBuf.baseAddress, grBuf.baseAddress)
                }
            }
        }
    }

    /// Loads the upright uncropped source proxy and current 4-corner display-space quad for the
    /// interactive Batch Review crop editor, releasing the pinned native buffer immediately.
    public func loadSourceProxyAndQuad(
        pageHandle: UInt64
    ) async -> (image: UIImage?, cornersDisplayUV: [CGPoint], isCropped: Bool) {
        let engine = engineBox
        return await withCheckedContinuation { continuation in
            pipelineQueue.async {
                var rgbaPtr: UnsafePointer<UInt8>?
                var w: UInt32 = 0
                var h: UInt32 = 0
                var image: UIImage?
                if macrodoc_frame_plane_map_page_source_proxy_rgba8(
                    engine.ptr, pageHandle, &rgbaPtr, &w, &h
                ) == 0, let base = rgbaPtr, w > 0, h > 0 {
                    image = Self.makeRgbaUIImage(from: base, width: w, height: h)
                    _ = macrodoc_frame_plane_release_page_source_proxy(engine.ptr, pageHandle)
                }
                var quad = [Float](repeating: 0, count: 8)
                var isCropped = false
                let qRc = quad.withUnsafeMutableBufferPointer { buf in
                    macrodoc_frame_plane_get_page_quad_uv(engine.ptr, pageHandle, buf.baseAddress, &isCropped)
                }
                let corners: [CGPoint] =
                    if qRc == 0 {
                        [
                            CGPoint(x: CGFloat(quad[0]), y: CGFloat(quad[1])),
                            CGPoint(x: CGFloat(quad[2]), y: CGFloat(quad[3])),
                            CGPoint(x: CGFloat(quad[4]), y: CGFloat(quad[5])),
                            CGPoint(x: CGFloat(quad[6]), y: CGFloat(quad[7])),
                        ]
                    } else {
                        [
                            CGPoint(x: 0.05, y: 0.05),
                            CGPoint(x: 0.95, y: 0.05),
                            CGPoint(x: 0.05, y: 0.95),
                            CGPoint(x: 0.95, y: 0.95),
                        ]
                    }
                continuation.resume(returning: (image, corners, isCropped))
            }
        }
    }

    /// Re-solves planar homography from 4 user-dragged display-space corners `[TL, TR, BL, BR]`.
    public func applyCornerOverride(pageHandle: UInt64, cornersDisplayUV: [CGPoint]) async -> Bool {
        guard cornersDisplayUV.count == 4,
            let idx = capturedPages.firstIndex(where: { $0.id == pageHandle })
        else {
            return false
        }
        let profile = capturedPages[idx].profile
        let flat: [Float] = cornersDisplayUV.flatMap { pt in
            [Float(min(max(pt.x, 0.0), 1.0)), Float(min(max(pt.y, 0.0), 1.0))]
        }
        let engine = engineBox
        let expectedBatch = batchSessionId
        pendingPipelineJobs += 1
        let (rc, updatedThumb): (Int32, UIImage?) = await withCheckedContinuation { continuation in
            pipelineQueue.async {
                let code: Int32 = flat.withUnsafeBufferPointer { buf in
                    guard let base = buf.baseAddress else { return -2 }
                    return macrodoc_frame_plane_redewarp_page(
                        engine.ptr, pageHandle, base, 4, profile.rawValue)
                }
                let thumb =
                    code == 0
                    ? Self.loadZeroCopyPageThumbnail(engine: engine, pageHandle: pageHandle)
                    : nil
                continuation.resume(returning: (code, thumb))
            }
        }
        pendingPipelineJobs -= 1
        guard rc == 0, expectedBatch == batchSessionId,
            let currentIdx = capturedPages.firstIndex(where: { $0.id == pageHandle })
        else {
            return false
        }
        capturedPages[currentIdx].thumbnail = updatedThumb
        capturedPages[currentIdx].isCropped = true
        return true
    }

    private func prepareHaptics() {
        guard CHHapticEngine.capabilitiesForHardware().supportsHaptics else { return }
        hapticEngine = try? CHHapticEngine()
        try? hapticEngine?.start()
    }

    public func playFocusLockTick() {
        playHapticEvents([
            CHHapticEvent(
                eventType: .hapticTransient,
                parameters: [
                    CHHapticEventParameter(parameterID: .hapticIntensity, value: 0.35),
                    CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.75),
                ],
                relativeTime: 0
            )
        ])
    }

    public func playShutterDwellRampAndSnap() {
        playHapticEvents([
            CHHapticEvent(
                eventType: .hapticContinuous,
                parameters: [
                    CHHapticEventParameter(parameterID: .hapticIntensity, value: 0.30),
                    CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.45),
                ],
                relativeTime: 0,
                duration: 0.08
            ),
            CHHapticEvent(
                eventType: .hapticTransient,
                parameters: [
                    CHHapticEventParameter(parameterID: .hapticIntensity, value: 0.90),
                    CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.95),
                ],
                relativeTime: 0.09
            ),
        ])
    }

    public func playGlareDoublePulse() {
        playHapticEvents([
            CHHapticEvent(
                eventType: .hapticTransient,
                parameters: [
                    CHHapticEventParameter(parameterID: .hapticIntensity, value: 0.55),
                    CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.20),
                ],
                relativeTime: 0
            ),
            CHHapticEvent(
                eventType: .hapticTransient,
                parameters: [
                    CHHapticEventParameter(parameterID: .hapticIntensity, value: 0.55),
                    CHHapticEventParameter(parameterID: .hapticSharpness, value: 0.20),
                ],
                relativeTime: 0.11
            ),
        ])
    }

    private func playHapticEvents(_ events: [CHHapticEvent]) {
        guard let engine = hapticEngine else { return }
        do {
            try engine.start()
            let pattern = try CHHapticPattern(events: events, parameters: [])
            let player = try engine.makePlayer(with: pattern)
            try player.start(atTime: CHHapticTimeImmediate)
        } catch {
            // Non-fatal if device suppresses haptics in background.
        }
    }
}
