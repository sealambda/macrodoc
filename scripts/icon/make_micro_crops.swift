// SPDX-License-Identifier: MPL-2.0
import AppKit
import CoreGraphics
import Foundation
import ImageIO

// Generates a 2x2 400%-zoom nearest-neighbor macro inspection sheet (CRT Top-Left Corner,
// Top-Right SA Shoulder PBT Grain, Emerald PMMA Jewel LED, and CRT Bottom-Right Bezel + Beam)
// to verify zero mesh, refraction, or texture artifacts at pixel level.

private struct CropSpec {
    let title: String
    let x: Double
    let y: Double
    let size: Double
    let dst: CGRect
}

private func fail(_ message: String) -> Never {
    fputs("FAIL: \(message)\n", stderr)
    exit(1)
}

private func main() {
    guard CommandLine.arguments.count == 3 else {
        fail("Usage: make_micro_crops.swift <in.png> <out_crops.png>")
    }

    let inURL = URL(fileURLWithPath: CommandLine.arguments[1])
    let outPath = CommandLine.arguments[2]
    guard let src = CGImageSourceCreateWithURL(inURL as CFURL, nil),
        let img = CGImageSourceCreateImageAtIndex(src, 0, nil)
    else {
        fail("Unable to load input PNG from \(inURL.path)")
    }

    let outW = 1280
    let outH = 1280
    guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
        let ctx = CGContext(
            data: nil,
            width: outW,
            height: outH,
            bitsPerComponent: 8,
            bytesPerRow: outW * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        )
    else {
        fail("Unable to allocate output CGContext")
    }

    let nsCtx = NSGraphicsContext(cgContext: ctx, flipped: false)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = nsCtx

    ctx.setFillColor(CGColor(red: 0.08, green: 0.09, blue: 0.11, alpha: 1))
    ctx.fill(CGRect(x: 0, y: 0, width: outW, height: outH))

    let crops: [CropSpec] = [
        CropSpec(
            title: "1. CRT Top-Left Corner & Curved Glass (400%)",
            x: 0.22,
            y: 0.20,
            size: 0.22,
            dst: CGRect(x: 24, y: 652, width: 604, height: 604)
        ),
        CropSpec(
            title: "2. Top-Right SA Shoulder & 4K PBT Grain (400%)",
            x: 0.66,
            y: 0.08,
            size: 0.24,
            dst: CGRect(x: 652, y: 652, width: 604, height: 604)
        ),
        CropSpec(
            title: "3. Emerald PMMA Jewel LED & Dark Recess (400%)",
            x: 0.34,
            y: 0.65,
            size: 0.32,
            dst: CGRect(x: 24, y: 24, width: 604, height: 604)
        ),
        CropSpec(
            title: "4. CRT Bottom-Right Bezel & Scan Beam (400%)",
            x: 0.56,
            y: 0.42,
            size: 0.24,
            dst: CGRect(x: 652, y: 24, width: 604, height: 604)
        ),
    ]

    for crop in crops {
        let sx = Int(crop.x * Double(img.width))
        let sy = Int(crop.y * Double(img.height))
        let ss = Int(crop.size * Double(img.width))
        if let sub = img.cropping(to: CGRect(x: sx, y: sy, width: ss, height: ss)) {
            ctx.interpolationQuality = .none
            ctx.draw(sub, in: crop.dst)
        }
        ctx.setFillColor(CGColor(red: 0, green: 0, blue: 0, alpha: 0.72))
        ctx.fill(CGRect(x: crop.dst.minX, y: crop.dst.maxY - 34, width: crop.dst.width, height: 34))
        let label = NSAttributedString(
            string: crop.title,
            attributes: [
                .font: NSFont.systemFont(ofSize: 15, weight: .bold),
                .foregroundColor: NSColor.white,
            ]
        )
        label.draw(at: NSPoint(x: crop.dst.minX + 12, y: crop.dst.maxY - 26))
    }

    NSGraphicsContext.restoreGraphicsState()
    guard let outImg = ctx.makeImage(),
        let dest = CGImageDestinationCreateWithURL(
            URL(fileURLWithPath: outPath) as CFURL,
            "public.png" as CFString,
            1,
            nil
        )
    else {
        fail("Unable to create output PNG at \(outPath)")
    }
    CGImageDestinationAddImage(dest, outImg, nil)
    guard CGImageDestinationFinalize(dest) else {
        fail("Unable to finalize PNG at \(outPath)")
    }
    print("Saved 400% macro inspection sheet to \(outPath)")
}

main()
