// SPDX-License-Identifier: MPL-2.0
import CoreGraphics
import Foundation
import ImageIO

// Generates a 2048x2048 master CRT phosphor emission texture for a 4:3 (1.30:1) curved CRT screen.
// Aspect-compensated so the scanned document maintains an authentic 0.78:1 archival A4/Letter ratio.

private func fail(_ message: String) -> Never {
    fputs("FAIL: \(message)\n", stderr)
    exit(1)
}

private func roundedRectPath(_ rect: CGRect, radius: CGFloat) -> CGPath {
    CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)
}

private func makeGradient(
    colorSpace: CGColorSpace,
    colors: [CGColor],
    locations: [CGFloat]
) -> CGGradient {
    guard
        let gradient = CGGradient(
            colorsSpace: colorSpace,
            colors: colors as CFArray,
            locations: locations
        )
    else {
        fail("Unable to allocate CGGradient")
    }
    return gradient
}

private func drawPhosphorBackground(ctx: CGContext, colorSpace: CGColorSpace, size: Int) {
    let width = CGFloat(size)
    let height = CGFloat(size)
    ctx.setFillColor(CGColor(red: 0.012, green: 0.042, blue: 0.064, alpha: 1))
    ctx.fill(CGRect(x: 0, y: 0, width: width, height: height))

    let radGrad = makeGradient(
        colorSpace: colorSpace,
        colors: [
            CGColor(red: 0.028, green: 0.125, blue: 0.175, alpha: 0.42),
            CGColor(red: 0.010, green: 0.040, blue: 0.062, alpha: 0.15),
            CGColor(red: 0.004, green: 0.015, blue: 0.024, alpha: 0.0),
        ],
        locations: [0.0, 0.62, 1.0]
    )
    ctx.drawRadialGradient(
        radGrad,
        startCenter: CGPoint(x: 1024, y: 1024),
        startRadius: 40,
        endCenter: CGPoint(x: 1024, y: 1024),
        endRadius: 980,
        options: []
    )

    // Subtle crisp CRT raster scanlines (baked cleanly at 2048px -> 3.5px pitch at 1024px)
    ctx.setFillColor(CGColor(red: 0.025, green: 0.088, blue: 0.125, alpha: 0.55))
    var sy: CGFloat = 0
    while sy < height {
        ctx.fill(CGRect(x: 0, y: sy, width: width, height: 5))
        sy += 16
    }
}

private struct DocumentLayout {
    let docX0: CGFloat = 1024 - 920 * 0.5
    let docX1: CGFloat = 1024 + 920 * 0.5
    let docTop: CGFloat = 1024 + 1480 * 0.5 + 10
    let docBot: CGFloat = 1024 - 1480 * 0.5 + 10
    let scanY: CGFloat = 1024 + 14
    let foldX: CGFloat = 258
    let foldY: CGFloat = 340
    let docR: CGFloat = 76
}

private func drawUpperPaper(ctx: CGContext, layout: DocumentLayout) {
    let paper = CGMutablePath()
    paper.move(to: CGPoint(x: layout.docX0, y: layout.scanY + 18))
    paper.addLine(to: CGPoint(x: layout.docX0, y: layout.docTop - layout.docR))
    paper.addQuadCurve(
        to: CGPoint(x: layout.docX0 + layout.docR, y: layout.docTop),
        control: CGPoint(x: layout.docX0, y: layout.docTop)
    )
    paper.addLine(to: CGPoint(x: layout.docX1 - layout.foldX, y: layout.docTop))
    paper.addLine(to: CGPoint(x: layout.docX1 - layout.foldX, y: layout.docTop - layout.foldY))
    paper.addLine(to: CGPoint(x: layout.docX1, y: layout.docTop - layout.foldY))
    paper.addLine(to: CGPoint(x: layout.docX1, y: layout.scanY + 18))
    paper.closeSubpath()

    ctx.saveGState()
    ctx.setShadow(
        offset: .zero,
        blur: 24,
        color: CGColor(red: 0.72, green: 0.94, blue: 1.0, alpha: 0.32)
    )
    ctx.setFillColor(CGColor(red: 0.985, green: 0.995, blue: 1.0, alpha: 1))
    ctx.addPath(paper)
    ctx.fillPath()
    ctx.restoreGState()

    let gapX: CGFloat = 56
    let gapY: CGFloat = 72
    let dogEar = CGMutablePath()
    dogEar.move(to: CGPoint(x: layout.docX1 - layout.foldX + gapX, y: layout.docTop))
    dogEar.addLine(to: CGPoint(x: layout.docX1, y: layout.docTop - layout.foldY + gapY))
    dogEar.addLine(to: CGPoint(x: layout.docX1 - layout.foldX + gapX, y: layout.docTop - layout.foldY + gapY))
    dogEar.closeSubpath()
    ctx.setFillColor(CGColor(red: 0.82, green: 0.91, blue: 0.95, alpha: 1))
    ctx.addPath(dogEar)
    ctx.fillPath()
}

private func drawLowerCyanGlyph(ctx: CGContext, layout: DocumentLayout) {
    let lw: CGFloat = 78
    let lower = CGMutablePath()
    lower.move(to: CGPoint(x: layout.docX0 + lw * 0.5, y: layout.scanY - 10))
    lower.addLine(to: CGPoint(x: layout.docX0 + lw * 0.5, y: layout.docBot + layout.docR))
    lower.addQuadCurve(
        to: CGPoint(x: layout.docX0 + layout.docR, y: layout.docBot + lw * 0.5),
        control: CGPoint(x: layout.docX0 + lw * 0.5, y: layout.docBot + lw * 0.5)
    )
    lower.addLine(to: CGPoint(x: layout.docX1 - layout.docR, y: layout.docBot + lw * 0.5))
    lower.addQuadCurve(
        to: CGPoint(x: layout.docX1 - lw * 0.5, y: layout.docBot + layout.docR),
        control: CGPoint(x: layout.docX1 - lw * 0.5, y: layout.docBot + lw * 0.5)
    )
    lower.addLine(to: CGPoint(x: layout.docX1 - lw * 0.5, y: layout.scanY - 10))

    let cyanCore = CGColor(red: 0.22, green: 0.92, blue: 1.0, alpha: 1)
    let cyanGlow = CGColor(red: 0.04, green: 0.80, blue: 1.0, alpha: 0.88)

    ctx.saveGState()
    ctx.setShadow(offset: .zero, blur: 48, color: cyanGlow)
    ctx.addPath(lower)
    ctx.setStrokeColor(cyanCore)
    ctx.setLineWidth(lw)
    ctx.setLineJoin(.round)
    ctx.strokePath()
    ctx.restoreGState()

    let barX: CGFloat = layout.docX0 + 150
    let barH: CGFloat = 104
    let bars: [(y: CGFloat, w: CGFloat)] = [
        (y: layout.scanY - 245, w: 620),
        (y: layout.scanY - 420, w: 505),
        (y: layout.scanY - 595, w: 360),
    ]
    ctx.saveGState()
    ctx.setShadow(
        offset: .zero,
        blur: 38,
        color: CGColor(red: 0.04, green: 0.80, blue: 1.0, alpha: 0.78)
    )
    ctx.setFillColor(cyanCore)
    for bar in bars {
        ctx.addPath(roundedRectPath(CGRect(x: barX, y: bar.y, width: bar.w, height: barH), radius: 34))
        ctx.fillPath()
    }
    ctx.restoreGState()
}

private func drawScanBeam(ctx: CGContext, colorSpace: CGColorSpace, width: CGFloat, scanY: CGFloat) {
    let beamBloom = makeGradient(
        colorSpace: colorSpace,
        colors: [
            CGColor(red: 0.02, green: 0.78, blue: 1.0, alpha: 0.0),
            CGColor(red: 0.05, green: 0.84, blue: 1.0, alpha: 0.65),
            CGColor(red: 0.60, green: 0.98, blue: 1.0, alpha: 0.98),
            CGColor(red: 0.05, green: 0.84, blue: 1.0, alpha: 0.65),
            CGColor(red: 0.02, green: 0.78, blue: 1.0, alpha: 0.0),
        ],
        locations: [0.0, 0.32, 0.50, 0.68, 1.0]
    )
    ctx.drawLinearGradient(
        beamBloom,
        start: CGPoint(x: 1024, y: scanY + 64),
        end: CGPoint(x: 1024, y: scanY - 64),
        options: []
    )

    let coreGrad = makeGradient(
        colorSpace: colorSpace,
        colors: [
            CGColor(red: 0.25, green: 0.93, blue: 1.0, alpha: 0.85),
            CGColor(red: 0.88, green: 0.99, blue: 1.0, alpha: 1.0),
            CGColor(red: 0.88, green: 0.99, blue: 1.0, alpha: 1.0),
            CGColor(red: 0.25, green: 0.93, blue: 1.0, alpha: 0.85),
        ],
        locations: [0.0, 0.14, 0.86, 1.0]
    )
    ctx.saveGState()
    ctx.clip(to: CGRect(x: 0, y: scanY - 9, width: width, height: 18))
    ctx.drawLinearGradient(
        coreGrad,
        start: CGPoint(x: 0, y: scanY),
        end: CGPoint(x: width, y: scanY),
        options: []
    )
    ctx.restoreGState()
}

private func drawDocumentAndScanBeam(ctx: CGContext, colorSpace: CGColorSpace, width: CGFloat) {
    let layout = DocumentLayout()
    drawUpperPaper(ctx: ctx, layout: layout)
    drawLowerCyanGlyph(ctx: ctx, layout: layout)
    drawScanBeam(ctx: ctx, colorSpace: colorSpace, width: width, scanY: layout.scanY)
}

private func main() {
    guard CommandLine.arguments.count == 2 else {
        fail("Usage: make_crt_texture.swift <out_crt_2048.png>")
    }
    let outPath = CommandLine.arguments[1]
    let size = 2048
    guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
        let ctx = CGContext(
            data: nil,
            width: size,
            height: size,
            bitsPerComponent: 8,
            bytesPerRow: size * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
        )
    else {
        fail("Unable to initialize sRGB CGContext")
    }

    drawPhosphorBackground(ctx: ctx, colorSpace: colorSpace, size: size)
    drawDocumentAndScanBeam(ctx: ctx, colorSpace: colorSpace, width: CGFloat(size))

    // Shadow-mask darkening across raster lines on the bright elements too
    ctx.setFillColor(CGColor(red: 0.0, green: 0.02, blue: 0.03, alpha: 0.14))
    var my: CGFloat = 0
    while my < CGFloat(size) {
        ctx.fill(CGRect(x: 0, y: my, width: CGFloat(size), height: 4))
        my += 16
    }

    guard let outImg = ctx.makeImage(),
        let dest = CGImageDestinationCreateWithURL(
            URL(fileURLWithPath: outPath) as CFURL,
            "public.png" as CFString,
            1,
            nil
        )
    else {
        fail("Unable to create PNG destination at \(outPath)")
    }
    CGImageDestinationAddImage(dest, outImg, nil)
    guard CGImageDestinationFinalize(dest) else {
        fail("Unable to finalize PNG at \(outPath)")
    }
    print("Generated 4:3 2048x2048 CRT phosphor texture at \(outPath)")
}

main()
