// SPDX-License-Identifier: MPL-2.0
import AppKit
import CoreGraphics
import Foundation
import ImageIO

// Generates iOS 27 Home Screen, pressed state, Spotlight (60px), and Settings (40px)
// mockup preview cards from a JSON candidate manifest.

private struct KeycapCandidate: Decodable {
    let id: String
    let title: String
    let subtitle: String
    let path: String
}

private struct NeighborSpec {
    let rect: CGRect
    let topColor: CGColor
    let bottomColor: CGColor
    let label: String
    let glyph: String
    let isDarkBg: Bool
}

private func fail(_ message: String) -> Never {
    fputs("FAIL: \(message)\n", stderr)
    exit(1)
}

private func loadImage(_ path: String) -> CGImage? {
    let url = URL(fileURLWithPath: path)
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
    return CGImageSourceCreateImageAtIndex(src, 0, nil)
}

private func iosSquircle(in rect: CGRect, exponent: CGFloat = 4.8) -> CGPath {
    let path = CGMutablePath()
    let cx = rect.midX
    let cy = rect.midY
    let rx = rect.width * 0.5
    let ry = rect.height * 0.5
    let steps = 260
    for idx in 0...steps {
        let angle = CGFloat(idx) / CGFloat(steps) * 2.0 * .pi
        let ct = cos(angle)
        let st = sin(angle)
        let x = cx + rx * (ct >= 0 ? 1 : -1) * pow(abs(ct), 2.0 / exponent)
        let y = cy + ry * (st >= 0 ? 1 : -1) * pow(abs(st), 2.0 / exponent)
        if idx == 0 {
            path.move(to: CGPoint(x: x, y: y))
        } else {
            path.addLine(to: CGPoint(x: x, y: y))
        }
    }
    path.closeSubpath()
    return path
}

private func drawIosIcon(
    ctx: CGContext,
    image: CGImage,
    rect: CGRect,
    pressed: Bool = false,
    isDarkBg: Bool = true
) {
    let targetRect = pressed ? rect.insetBy(dx: rect.width * 0.032, dy: rect.width * 0.032) : rect
    let mask = iosSquircle(in: targetRect)

    ctx.saveGState()
    let shadowBlur = pressed ? targetRect.height * 0.05 : targetRect.height * 0.14
    let shadowDy = pressed ? -targetRect.height * 0.015 : -targetRect.height * 0.05
    let shadowAlpha: CGFloat = isDarkBg ? (pressed ? 0.45 : 0.62) : (pressed ? 0.22 : 0.30)
    ctx.setShadow(
        offset: CGSize(width: 0, height: shadowDy),
        blur: shadowBlur,
        color: CGColor(gray: 0, alpha: shadowAlpha)
    )
    ctx.addPath(mask)
    ctx.setFillColor(CGColor(gray: 0.08, alpha: 1.0))
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(mask)
    ctx.clip()
    ctx.interpolationQuality = .high
    ctx.draw(image, in: targetRect)
    if pressed {
        ctx.setFillColor(CGColor(gray: 0, alpha: 0.18))
        ctx.fill(targetRect)
    }
    ctx.addPath(mask)
    ctx.setStrokeColor(CGColor(red: 1, green: 1, blue: 1, alpha: pressed ? 0.14 : 0.24))
    ctx.setLineWidth(max(1.2, targetRect.width * 0.01))
    ctx.strokePath()
    ctx.restoreGState()
}

private func drawText(
    _ text: String,
    at point: CGPoint,
    size: CGFloat,
    weight: NSFont.Weight = .medium,
    color: NSColor,
    centered: Bool = false
) {
    let attributed = NSAttributedString(
        string: text,
        attributes: [
            .font: NSFont.systemFont(ofSize: size, weight: weight),
            .foregroundColor: color,
        ]
    )
    let dims = attributed.size()
    attributed.draw(at: NSPoint(x: centered ? point.x - dims.width * 0.5 : point.x, y: point.y))
}

private func drawNeighborAppIcon(ctx: CGContext, spec: NeighborSpec) {
    let mask = iosSquircle(in: spec.rect)
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -spec.rect.height * 0.045),
        blur: spec.rect.height * 0.12,
        color: CGColor(gray: 0, alpha: spec.isDarkBg ? 0.42 : 0.18)
    )
    ctx.addPath(mask)
    ctx.setFillColor(spec.bottomColor)
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(mask)
    ctx.clip()
    if let grad = CGGradient(
        colorsSpace: CGColorSpaceCreateDeviceRGB(),
        colors: [spec.topColor, spec.bottomColor] as CFArray,
        locations: [0, 1]
    ) {
        ctx.drawLinearGradient(
            grad,
            start: CGPoint(x: spec.rect.midX, y: spec.rect.maxY),
            end: CGPoint(x: spec.rect.midX, y: spec.rect.minY),
            options: []
        )
    }
    ctx.addPath(mask)
    ctx.setStrokeColor(CGColor(red: 1, green: 1, blue: 1, alpha: 0.16))
    ctx.setLineWidth(1.2)
    ctx.strokePath()
    ctx.restoreGState()

    drawText(
        spec.glyph,
        at: CGPoint(x: spec.rect.midX, y: spec.rect.midY - 22),
        size: 36,
        weight: .light,
        color: NSColor(white: 1, alpha: 0.55),
        centered: true
    )
    drawText(
        spec.label,
        at: CGPoint(x: spec.rect.midX, y: spec.rect.minY - 26),
        size: 16,
        weight: .medium,
        color: spec.isDarkBg ? NSColor(white: 0.78, alpha: 1) : NSColor(white: 0.25, alpha: 1),
        centered: true
    )
}

private func fillGradient(ctx: CGContext, rect: CGRect, top: CGColor, bottom: CGColor) {
    ctx.saveGState()
    ctx.clip(to: rect)
    if let grad = CGGradient(
        colorsSpace: CGColorSpaceCreateDeviceRGB(),
        colors: [top, bottom] as CFArray,
        locations: [0.0, 1.0]
    ) {
        ctx.drawLinearGradient(
            grad,
            start: CGPoint(x: rect.midX, y: rect.maxY),
            end: CGPoint(x: rect.midX, y: rect.minY),
            options: []
        )
    }
    ctx.restoreGState()
}

private func savePNG(_ image: CGImage, to path: String) {
    let url = URL(fileURLWithPath: path)
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, "public.png" as CFString, 1, nil) else {
        fail("Cannot write \(path)")
    }
    CGImageDestinationAddImage(dest, image, nil)
    guard CGImageDestinationFinalize(dest) else {
        fail("Cannot finalize \(path)")
    }
}

private func renderCanvas(width: Int, height: Int, draw: (CGContext) -> Void) -> CGImage {
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    guard
        let ctx = CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: width * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        )
    else {
        fail("Unable to allocate CGContext")
    }
    let nsCtx = NSGraphicsContext(cgContext: ctx, flipped: false)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = nsCtx
    draw(ctx)
    NSGraphicsContext.restoreGraphicsState()
    guard let image = ctx.makeImage() else {
        fail("Unable to extract CGImage from canvas")
    }
    return image
}

private func drawCardHalf(ctx: CGContext, img: CGImage, xOff: CGFloat, dark: Bool) {
    let labelCol = dark ? NSColor(white: 0.96, alpha: 1) : NSColor(white: 0.12, alpha: 1)
    let capCol = dark ? NSColor(white: 0.62, alpha: 1) : NSColor(white: 0.40, alpha: 1)

    let hero = CGRect(x: xOff + 80, y: 390, width: 320, height: 320)
    drawIosIcon(ctx: ctx, image: img, rect: hero, pressed: false, isDarkBg: dark)
    drawText(
        "1:1 Full-Squircle Keycap (Hero)", at: CGPoint(x: hero.midX, y: 350), size: 15, weight: .medium,
        color: capCol, centered: true)

    let pressHero = CGRect(x: xOff + 485, y: 445, width: 210, height: 210)
    drawIosIcon(ctx: ctx, image: img, rect: pressHero, pressed: true, isDarkBg: dark)
    drawText(
        "Tap / Pressed State", at: CGPoint(x: pressHero.midX, y: 405), size: 15, weight: .medium,
        color: capCol, centered: true)

    let rowY: CGFloat = 144
    drawNeighborAppIcon(
        ctx: ctx,
        spec: NeighborSpec(
            rect: CGRect(x: xOff + 64, y: rowY, width: 124, height: 124),
            topColor: dark
                ? CGColor(red: 0.20, green: 0.24, blue: 0.30, alpha: 1)
                : CGColor(red: 0.30, green: 0.36, blue: 0.44, alpha: 1),
            bottomColor: dark
                ? CGColor(red: 0.13, green: 0.16, blue: 0.20, alpha: 1)
                : CGColor(red: 0.20, green: 0.25, blue: 0.32, alpha: 1),
            label: "Files",
            glyph: "▭",
            isDarkBg: dark
        )
    )

    let homeIcon = CGRect(x: xOff + 236, y: rowY, width: 124, height: 124)
    drawIosIcon(ctx: ctx, image: img, rect: homeIcon, pressed: false, isDarkBg: dark)
    drawText(
        "Macrodoc", at: CGPoint(x: homeIcon.midX, y: rowY - 26), size: 17, weight: .semibold, color: labelCol,
        centered: true)

    drawNeighborAppIcon(
        ctx: ctx,
        spec: NeighborSpec(
            rect: CGRect(x: xOff + 408, y: rowY, width: 124, height: 124),
            topColor: dark
                ? CGColor(red: 0.24, green: 0.27, blue: 0.25, alpha: 1)
                : CGColor(red: 0.38, green: 0.41, blue: 0.39, alpha: 1),
            bottomColor: dark
                ? CGColor(red: 0.15, green: 0.18, blue: 0.17, alpha: 1)
                : CGColor(red: 0.25, green: 0.28, blue: 0.27, alpha: 1),
            label: "Notes",
            glyph: "≡",
            isDarkBg: dark
        )
    )

    let spot = CGRect(x: xOff + 600, y: rowY + 62, width: 60, height: 60)
    drawIosIcon(ctx: ctx, image: img, rect: spot, pressed: false, isDarkBg: dark)
    let sett = CGRect(x: xOff + 610, y: rowY + 4, width: 40, height: 40)
    drawIosIcon(ctx: ctx, image: img, rect: sett, pressed: false, isDarkBg: dark)
    drawText(
        "Spotlight /", at: CGPoint(x: spot.midX, y: rowY - 26), size: 13, weight: .regular, color: capCol,
        centered: true)
    drawText(
        "Settings", at: CGPoint(x: spot.midX, y: rowY - 44), size: 13, weight: .regular, color: capCol,
        centered: true)
}

private func renderIosCard(_ cand: KeycapCandidate, outPath: String) {
    guard let img = loadImage(cand.path) else {
        fail("Unable to load candidate icon from \(cand.path)")
    }
    let width = 1600
    let height = 900

    let out = renderCanvas(width: width, height: height) { ctx in
        fillGradient(
            ctx: ctx,
            rect: CGRect(x: 0, y: 0, width: 800, height: height),
            top: CGColor(red: 0.08, green: 0.11, blue: 0.15, alpha: 1),
            bottom: CGColor(red: 0.03, green: 0.05, blue: 0.08, alpha: 1)
        )
        fillGradient(
            ctx: ctx,
            rect: CGRect(x: 800, y: 0, width: 800, height: height),
            top: CGColor(red: 0.94, green: 0.95, blue: 0.97, alpha: 1),
            bottom: CGColor(red: 0.84, green: 0.87, blue: 0.91, alpha: 1)
        )
        ctx.setFillColor(CGColor(gray: 0.5, alpha: 0.22))
        ctx.fill(CGRect(x: 799, y: 0, width: 2, height: height))

        drawText(
            cand.title, at: CGPoint(x: 48, y: CGFloat(height) - 62), size: 28, weight: .bold, color: .white)
        drawText(
            cand.subtitle, at: CGPoint(x: 48, y: CGFloat(height) - 92), size: 14, weight: .regular,
            color: NSColor(white: 0.72, alpha: 1))
        drawText(
            "iOS 27 · DARK WALLPAPER", at: CGPoint(x: 48, y: CGFloat(height) - 130), size: 13,
            weight: .semibold, color: NSColor(red: 0.48, green: 0.91, blue: 1.0, alpha: 0.9))
        drawText(
            "iOS 27 · LIGHT WALLPAPER", at: CGPoint(x: 848, y: CGFloat(height) - 130), size: 13,
            weight: .semibold, color: NSColor(red: 0.05, green: 0.35, blue: 0.28, alpha: 0.9))

        drawCardHalf(ctx: ctx, img: img, xOff: 0, dark: true)
        drawCardHalf(ctx: ctx, img: img, xOff: 800, dark: false)
    }

    savePNG(out, to: outPath)
}

private func renderIosHomeScreenComparison(_ candidates: [KeycapCandidate], outPath: String) {
    let width = 1600
    let height = 960

    let out = renderCanvas(width: width, height: height) { ctx in
        fillGradient(
            ctx: ctx,
            rect: CGRect(x: 0, y: height / 2, width: width, height: height / 2),
            top: CGColor(red: 0.08, green: 0.11, blue: 0.16, alpha: 1),
            bottom: CGColor(red: 0.04, green: 0.06, blue: 0.09, alpha: 1)
        )
        fillGradient(
            ctx: ctx,
            rect: CGRect(x: 0, y: 0, width: width, height: height / 2),
            top: CGColor(red: 0.94, green: 0.95, blue: 0.97, alpha: 1),
            bottom: CGColor(red: 0.85, green: 0.88, blue: 0.92, alpha: 1)
        )

        drawText(
            "iOS 27 HOME SCREEN — 1:1 FULL-SQUIRCLE KEYCAPS (DARK WALLPAPER · IDLE + PRESSED)",
            at: CGPoint(x: 64, y: CGFloat(height) - 44), size: 17, weight: .bold,
            color: NSColor(red: 0.48, green: 0.91, blue: 1.0, alpha: 0.95))
        drawText(
            "iOS 27 HOME SCREEN — 1:1 FULL-SQUIRCLE KEYCAPS (LIGHT WALLPAPER · IDLE + PRESSED)",
            at: CGPoint(x: 64, y: CGFloat(height / 2) - 40), size: 17, weight: .bold,
            color: NSColor(red: 0.05, green: 0.35, blue: 0.28, alpha: 0.95))

        let margin: CGFloat = 100
        let span = CGFloat(width) - margin * 2
        let step = span / CGFloat(max(1, candidates.count))

        for (idx, cand) in candidates.enumerated() {
            guard let img = loadImage(cand.path) else { continue }
            let cx = margin + step * (CGFloat(idx) + 0.5)

            let darkIdle = CGRect(x: cx - 84, y: CGFloat(height) - 246, width: 168, height: 168)
            drawIosIcon(ctx: ctx, image: img, rect: darkIdle, pressed: false, isDarkBg: true)
            drawText(
                "Macrodoc", at: CGPoint(x: cx, y: darkIdle.minY - 28), size: 18, weight: .semibold,
                color: .white, centered: true)

            let darkPress = CGRect(x: cx - 46, y: CGFloat(height / 2) + 52, width: 92, height: 92)
            drawIosIcon(ctx: ctx, image: img, rect: darkPress, pressed: true, isDarkBg: true)
            drawText(
                "\(cand.id) · Pressed", at: CGPoint(x: cx, y: darkPress.minY - 26), size: 14, weight: .medium,
                color: NSColor(red: 0.48, green: 0.91, blue: 1.0, alpha: 0.9), centered: true)

            let lightIdle = CGRect(x: cx - 84, y: CGFloat(height / 2) - 242, width: 168, height: 168)
            drawIosIcon(ctx: ctx, image: img, rect: lightIdle, pressed: false, isDarkBg: false)
            drawText(
                "Macrodoc", at: CGPoint(x: cx, y: lightIdle.minY - 28), size: 18, weight: .semibold,
                color: NSColor(white: 0.12, alpha: 1), centered: true)

            let lightPress = CGRect(x: cx - 46, y: 52, width: 92, height: 92)
            drawIosIcon(ctx: ctx, image: img, rect: lightPress, pressed: true, isDarkBg: false)
            drawText(
                "\(cand.id) · Pressed", at: CGPoint(x: cx, y: lightPress.minY - 26), size: 14,
                weight: .medium, color: NSColor(red: 0.05, green: 0.35, blue: 0.28, alpha: 0.9),
                centered: true)
        }
    }

    savePNG(out, to: outPath)
}

private func main() {
    guard CommandLine.arguments.count == 3 else {
        fail("Usage: render_ios_keycap_mockups.swift <manifest.json> <outDir>")
    }
    let manifestURL = URL(fileURLWithPath: CommandLine.arguments[1])
    let outDir = CommandLine.arguments[2]
    do {
        let data = try Data(contentsOf: manifestURL)
        let candidates = try JSONDecoder().decode([KeycapCandidate].self, from: data)
        for cand in candidates {
            let safe = cand.id.lowercased().replacingOccurrences(of: " ", with: "_")
            renderIosCard(cand, outPath: "\(outDir)/ios_card_\(safe).png")
        }
        renderIosHomeScreenComparison(candidates, outPath: "\(outDir)/ios_keycap_homescreen.png")
        print("Rendered \(candidates.count) iOS keycap cards + iOS home-screen shelf.")
    } catch {
        fail("Failed to process manifest \(manifestURL.path): \(error)")
    }
}

main()
