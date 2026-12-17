// SPDX-License-Identifier: MPL-2.0
import CoreVideo
import Foundation
import UIKit

public enum CaptureModePreset: Int, CaseIterable, Identifiable, Sendable {
    case auto = 0
    case bookTwoPage = 1
    case twoSideId = 2

    public var id: Int { rawValue }

    public var title: String {
        switch self {
        case .auto: return "Auto"
        case .bookTwoPage: return "Book 2-Page"
        case .twoSideId: return "2-Side ID"
        }
    }
}

public enum DocumentCaptureProfile: UInt32, CaseIterable, Sendable {
    case profileAMrc = 0
    case profileBForensic = 1

    public var label: String {
        switch self {
        case .profileAMrc: return "Profile A · MRC"
        case .profileBForensic: return "Profile B · Forensic"
        }
    }

    public var ffiProfile: FfiCaptureProfile {
        switch self {
        case .profileAMrc: return .profileAMrc
        case .profileBForensic: return .profileBForensic
        }
    }
}

public enum ShutterGuidance: UInt32, Sendable {
    case ready = 0
    case alignDocument = 1
    case moveCloser = 2
    case focusing = 3
    case holdSteady = 4
    case glareDetected = 5
    case capturedMoveNext = 6

    public var bannerText: String? {
        switch self {
        case .ready: return nil
        case .alignDocument: return "Point at document"
        case .moveCloser: return "Move closer"
        case .focusing: return "Focusing — move slightly back if very close"
        case .holdSteady: return "Hold steady"
        case .glareDetected: return "Glare detected — tilt or tap shutter"
        case .capturedMoveNext: return "Captured — move to next page"
        }
    }

    public var symbolName: String {
        switch self {
        case .ready: return "checkmark.circle.fill"
        case .alignDocument: return "doc.viewfinder"
        case .moveCloser: return "arrow.down.forward.and.arrow.up.backward"
        case .focusing: return "camera.metering.center.weighted"
        case .holdSteady: return "hand.raised.slash"
        case .glareDetected: return "sun.max.trianglebadge.exclamationmark"
        case .capturedMoveNext: return "checkmark.circle"
        }
    }
}

public struct CapturedPageItem: Identifiable, Sendable {
    public let id: UInt64
    public var pageIndex: Int
    public var profile: DocumentCaptureProfile
    public var needsReview: Bool
    public var reviewReason: String?
    public var detectedBarcodes: [InertBarcodeResult]
    public var thumbnail: UIImage?
    public var isImportedImage: Bool
    public var isCropped: Bool

    public init(
        id: UInt64,
        pageIndex: Int,
        profile: DocumentCaptureProfile,
        needsReview: Bool,
        reviewReason: String?,
        detectedBarcodes: [InertBarcodeResult],
        thumbnail: UIImage?,
        isImportedImage: Bool = false,
        isCropped: Bool = true
    ) {
        self.id = id
        self.pageIndex = pageIndex
        self.profile = profile
        self.needsReview = needsReview
        self.reviewReason = reviewReason
        self.detectedBarcodes = detectedBarcodes
        self.thumbnail = thumbnail
        self.isImportedImage = isImportedImage
        self.isCropped = isCropped
    }
}

public struct InertBarcodeResult: Identifiable, Sendable {
    public let id = UUID()
    public let symbology: String
    public let rawPayload: String
    public let hasMandatoryChecksum: Bool
    public let parityVerified: Bool
    /// Normalized top-left `[x0, y0, x1, y1]` inside the active camera ROI, when available.
    public let roiBboxNorm: [Float]?

    public init(
        symbology: String,
        rawPayload: String,
        hasMandatoryChecksum: Bool,
        parityVerified: Bool,
        roiBboxNorm: [Float]? = nil
    ) {
        self.symbology = symbology
        self.rawPayload = rawPayload
        self.hasMandatoryChecksum = hasMandatoryChecksum
        self.parityVerified = parityVerified
        self.roiBboxNorm = roiBboxNorm
    }

    public var isSafeHttpsURL: URL? {
        guard let url = URL(string: rawPayload),
            let scheme = url.scheme?.lowercased(),
            scheme == "https",
            let host = url.host,
            !host.isEmpty
        else {
            return nil
        }
        return url
    }
}

public struct HudSnapshot: Sendable {
    public var docConfidence: Float = 0
    public var glareClippedRatio: Float = 0
    public var rmsOmegaRadS: Float = 0
    public var dwellProgress: Float = 0
    public var guidance: ShutterGuidance = .alignDocument
    public var autoShutterGreen: Bool = false
    public var shouldFireShutter: Bool = false
    public var hasQuad: Bool = false
    /// Display-upright `[TL, TR, BL, BR]` corners in `[0, 1]^2` when `hasQuad == true`.
    public var quadDisplayUV: [CGPoint] = []
}

/// Thread-safe holder for the C ABI `MacrodocEngineHandle*`.
// SAFETY: `ptr` is immutable until `deinit` and internally synchronized by `Mutex` in `frame_plane.rs`.
public final class EngineHandleBox: @unchecked Sendable {
    public let ptr: OpaquePointer

    public init(spoolRoot: String) {
        let created: OpaquePointer? = spoolRoot.withCString { cstr in
            macrodoc_engine_create(cstr)
        }
        guard let ptr = created else {
            preconditionFailure("macrodoc_engine_create returned null for spoolRoot")
        }
        self.ptr = ptr
    }

    deinit {
        macrodoc_engine_destroy(ptr)
    }
}

// SAFETY: `CVPixelBuffer` is read-only after capture handoff; transferred only to retain `IOSurface`.
internal final class PixelBufferBox: @unchecked Sendable {
    let buffer: CVPixelBuffer
    let width: UInt32
    let height: UInt32
    let timestampNs: UInt64

    init(buffer: CVPixelBuffer, timestampNs: UInt64) {
        self.buffer = buffer
        self.width = UInt32(CVPixelBufferGetWidth(buffer))
        self.height = UInt32(CVPixelBufferGetHeight(buffer))
        self.timestampNs = timestampNs
    }

    var surface: IOSurfaceRef? {
        CVPixelBufferGetIOSurface(buffer)?.takeUnretainedValue()
    }
}

internal enum BatchSaveOutcome: Sendable {
    case committed(FfiCommitSummary)
    case failed(String)
}

internal struct OpticalSensorSnapshot: Sendable {
    var lensAperture: Float = 1.78
    var zoomFactor: Float = 1.0
    var videoFieldOfViewDeg: Float = 66.0
    var intrinsicFocalPxAtRefW: Float = 0.0
    var intrinsicRefWidthPx: Float = 0.0
    var hasVariableAperture: Bool = false
    var estimatedLux: Float = 400.0
    var afSettled: Bool = true
    /// Clockwise turn that makes a captured frame level with the horizon.
    var rotationDeg: UInt32 = 90
    /// Clockwise turn of the preview layer. It differs from `rotationDeg` when the interface does
    /// not rotate with the device.
    var previewRotationDeg: UInt32 = 90
    var use15xRoi: Bool = true
    /// Auto-shutter is on and no capture or save is running.
    var captureReady: Bool = true
}

internal struct ExternalFrameInput {
    let surface: IOSurfaceRef?
    let width: UInt32
    let height: UInt32
    let format: MacrodocPixelFormat
    let timestampNs: UInt64
    let focalLengthPx: Float
    let rotationDeg: UInt32
    let afSettled: Bool
    var captureReady: Bool = false
    let use15xRoi: Bool
    let externalQuadDisplayUV: [Float]?
    let externalDocConfidence: Float
}
