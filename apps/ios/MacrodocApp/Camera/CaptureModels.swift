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

public struct CapturedPageItem: Identifiable, Sendable {
    public let id: UInt64
    public var pageIndex: Int
    public var profile: DocumentCaptureProfile
    public var needsReview: Bool
    public var reviewReason: String?
    public var detectedBarcodes: [InertBarcodeResult]
    public var thumbnail: UIImage?
    public var isImportedImage: Bool

    public init(
        id: UInt64,
        pageIndex: Int,
        profile: DocumentCaptureProfile,
        needsReview: Bool,
        reviewReason: String?,
        detectedBarcodes: [InertBarcodeResult],
        thumbnail: UIImage?,
        isImportedImage: Bool = false
    ) {
        self.id = id
        self.pageIndex = pageIndex
        self.profile = profile
        self.needsReview = needsReview
        self.reviewReason = reviewReason
        self.detectedBarcodes = detectedBarcodes
        self.thumbnail = thumbnail
        self.isImportedImage = isImportedImage
    }
}

public struct InertBarcodeResult: Identifiable, Sendable {
    public let id = UUID()
    public let symbology: String
    public let rawPayload: String
    public let hasMandatoryChecksum: Bool
    public let parityVerified: Bool
    /// Normalized top-left `[x0, y0, x1, y1]` inside the `1.5x` center camera ROI, when available.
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
    public var focusMtfCenter: Float = 0
    public var focusMtfCornerRatio: Float = 0
    public var glareClippedRatio: Float = 0
    public var shadowRangeRatio: Float = 0
    public var postOisOmegaRadS: Float = 0
    public var angularAccelRadS2: Float = 0
    public var tiltDeg: Float = 0
    public var autoShutterGreen: Bool = false
    public var twoPageBookDetected: Bool = false
    public var thumbTouchesInkMoat: Bool = false
    public var marginThumbWarning: Bool = false
    public var meshPointsUV: [CGPoint] = []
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
    var workingDistanceMm: Float = 0.0
    var exposureTimeS: Float = 0.008
    var iso: Float = 100.0
    var lensAperture: Float = 1.78
    var zoomFactor: Float = 1.0
    var videoFieldOfViewDeg: Float = 66.0
    var intrinsicFocalPxAtRefW: Float = 0.0
    var intrinsicRefWidthPx: Float = 0.0
    var hasVariableAperture: Bool = false
    var estimatedLux: Float = 400.0
}

internal struct ExternalFrameInput {
    let surface: IOSurfaceRef?
    let width: UInt32
    let height: UInt32
    let format: MacrodocPixelFormat
    let timestampNs: UInt64
    let exposureTimeS: Float
    let focalLengthPx: Float
    let workingDistanceMm: Float
}
