// SPDX-License-Identifier: MPL-2.0
import AppKit
import CoreGraphics
import Foundation
import ImageIO

// Quantitative WCAG 2.2 AAA + W3C APCA + Night Shift (2700K) + Low Brightness (15%) + CVD
// + Grayscale auditor and iOS 27 squircle stress-test sheet generator.

private struct RGBTriple {
    let red: Double
    let green: Double
    let blue: Double
}

private struct RGBAImage {
    let width: Int
    let height: Int
    let data: [UInt8]
}

private struct RegionBox {
    let x0: Double
    let y0: Double
    let x1: Double
    let y1: Double
}

private struct AuditPair {
    let label: String
    let lhs: RGBTriple
    let rhs: RGBTriple
    let minContrast: Double
}

private struct StressColumn {
    let title: String
    let subtitle: String
    let filter: ViewFilter
    let lightBg: Bool
}

private func fail(_ message: String) -> Never {
    fputs("FAIL: \(message)\n", stderr)
    exit(1)
}

private func loadRGBA(_ path: String) -> RGBAImage {
    let url = URL(fileURLWithPath: path)
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
        let img = CGImageSourceCreateImageAtIndex(src, 0, nil),
        let colorSpace = CGColorSpace(name: CGColorSpace.sRGB)
    else {
        fail("Unable to decode image at \(path)")
    }
    let width = img.width
    let height = img.height
    var buf = [UInt8](repeating: 0, count: width * height * 4)
    guard
        let ctx = CGContext(
            data: &buf,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: width * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        )
    else {
        fail("Unable to allocate RGBA buffer for \(path)")
    }
    ctx.draw(img, in: CGRect(x: 0, y: 0, width: width, height: height))
    return RGBAImage(width: width, height: height, data: buf)
}

private func makeCGImage(_ img: RGBAImage) -> CGImage {
    var copy = img.data
    guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
        let ctx = CGContext(
            data: &copy,
            width: img.width,
            height: img.height,
            bitsPerComponent: 8,
            bytesPerRow: img.width * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ),
        let out = ctx.makeImage()
    else {
        fail("Unable to materialize CGImage from RGBA buffer")
    }
    return out
}

private func srgbToLin(_ channel: Double) -> Double {
    channel <= 0.04045 ? channel / 12.92 : pow((channel + 0.055) / 1.055, 2.4)
}

private func linToSrgb(_ channel: Double) -> Double {
    let clamped = max(0.0, min(1.0, channel))
    return clamped <= 0.0031308 ? clamped * 12.92 : 1.055 * pow(clamped, 1.0 / 2.4) - 0.055
}

private func relLum(_ color: RGBTriple) -> Double {
    0.2126 * srgbToLin(color.red) + 0.7152 * srgbToLin(color.green) + 0.0722 * srgbToLin(color.blue)
}

private func wcagContrast(_ lumA: Double, _ lumB: Double) -> Double {
    let high = max(lumA, lumB)
    let low = min(lumA, lumB)
    return (high + 0.05) / (low + 0.05)
}

// W3C APCA-W3 (0.0.98G-4g) perceptual lightness contrast Lc (magnitude 0..108)
private func apcaLc(foreground: RGBTriple, background: RGBTriple) -> Double {
    func screenY(_ color: RGBTriple) -> Double {
        let ys =
            0.2126729 * pow(color.red, 2.4)
            + 0.7151522 * pow(color.green, 2.4)
            + 0.0721750 * pow(color.blue, 2.4)
        return ys > 0.022 ? ys : ys + pow(0.022 - ys, 1.414)
    }
    let yTxt = screenY(foreground)
    let yBg = screenY(background)
    if abs(yBg - yTxt) < 0.0005 { return 0.0 }
    if yBg > yTxt {
        let sapc = (pow(yBg, 0.56) - pow(yTxt, 0.57)) * 1.14
        return sapc < 0.1 ? 0.0 : (sapc - 0.027) * 100.0
    }
    let sapc = (pow(yBg, 0.65) - pow(yTxt, 0.62)) * 1.14
    return sapc > -0.1 ? 0.0 : abs((sapc + 0.027) * 100.0)
}

private enum ViewFilter: String {
    case normal = "Normal sRGB"
    case nightShift = "Night Shift (2700K)"
    case dimScreen = "Low Brightness (15%)"
    case grayscale = "Grayscale (SC 1.4.1)"
    case deuteranopia = "Deuteranopia (CVD)"
    case protanopia = "Protanopia (CVD)"
    case tritanopia = "Tritanopia (CVD)"

    func apply(_ color: RGBTriple) -> RGBTriple {
        let lr = srgbToLin(color.red)
        let lg = srgbToLin(color.green)
        let lb = srgbToLin(color.blue)
        switch self {
        case .normal:
            return color
        case .nightShift:
            return RGBTriple(red: linToSrgb(lr), green: linToSrgb(lg * 0.72), blue: linToSrgb(lb * 0.22))
        case .dimScreen:
            let scale = 0.24
            let lift = 0.012
            return RGBTriple(
                red: linToSrgb(lr * scale + lift),
                green: linToSrgb(lg * scale + lift),
                blue: linToSrgb(lb * scale + lift)
            )
        case .grayscale:
            let srgb = linToSrgb(0.2126 * lr + 0.7152 * lg + 0.0722 * lb)
            return RGBTriple(red: srgb, green: srgb, blue: srgb)
        case .deuteranopia:
            let dr = 0.29031 * lr + 0.70969 * lg
            let db = -0.02197 * lr + 0.02197 * lg + lb
            return RGBTriple(red: linToSrgb(dr), green: linToSrgb(dr), blue: linToSrgb(db))
        case .protanopia:
            let pr = 0.11238 * lr + 0.88762 * lg
            let pb = 0.00401 * lr - 0.00401 * lg + lb
            return RGBTriple(red: linToSrgb(pr), green: linToSrgb(pr), blue: linToSrgb(pb))
        case .tritanopia:
            let tr = lr + 0.14461 * lg - 0.14461 * lb
            let tg = 0.85924 * lg + 0.14076 * lb
            return RGBTriple(red: linToSrgb(tr), green: linToSrgb(tg), blue: linToSrgb(tg))
        }
    }
}

private func filterImage(_ img: RGBAImage, _ filter: ViewFilter) -> CGImage {
    if filter == .normal { return makeCGImage(img) }
    var out = [UInt8](repeating: 255, count: img.width * img.height * 4)
    for idx in stride(from: 0, to: img.data.count, by: 4) {
        let src = RGBTriple(
            red: Double(img.data[idx]) / 255.0,
            green: Double(img.data[idx + 1]) / 255.0,
            blue: Double(img.data[idx + 2]) / 255.0
        )
        let filtered = filter.apply(src)
        out[idx] = UInt8(clamping: Int(round(filtered.red * 255.0)))
        out[idx + 1] = UInt8(clamping: Int(round(filtered.green * 255.0)))
        out[idx + 2] = UInt8(clamping: Int(round(filtered.blue * 255.0)))
        out[idx + 3] = img.data[idx + 3]
    }
    return makeCGImage(RGBAImage(width: img.width, height: img.height, data: out))
}

private func sampleMedian(_ img: RGBAImage, _ box: RegionBox) -> RGBTriple {
    var reds: [Double] = []
    var greens: [Double] = []
    var blues: [Double] = []
    let ix0 = max(0, Int(box.x0 * Double(img.width)))
    let ix1 = min(img.width - 1, Int(box.x1 * Double(img.width)))
    let iy0 = max(0, Int(box.y0 * Double(img.height)))
    let iy1 = min(img.height - 1, Int(box.y1 * Double(img.height)))
    for y in iy0...iy1 {
        for x in ix0...ix1 {
            let idx = (y * img.width + x) * 4
            reds.append(Double(img.data[idx]) / 255.0)
            greens.append(Double(img.data[idx + 1]) / 255.0)
            blues.append(Double(img.data[idx + 2]) / 255.0)
        }
    }
    reds.sort()
    greens.sort()
    blues.sort()
    let mid = reds.count / 2
    return RGBTriple(red: reds[mid], green: greens[mid], blue: blues[mid])
}

private func sampleExtremum(_ img: RGBAImage, _ box: RegionBox, findMax: Bool) -> RGBTriple {
    var best = RGBTriple(red: 0, green: 0, blue: 0)
    var bestL = findMax ? -1.0 : 2.0
    let ix0 = max(0, Int(box.x0 * Double(img.width)))
    let ix1 = min(img.width - 1, Int(box.x1 * Double(img.width)))
    let iy0 = max(0, Int(box.y0 * Double(img.height)))
    let iy1 = min(img.height - 1, Int(box.y1 * Double(img.height)))
    for y in iy0...iy1 {
        for x in ix0...ix1 {
            let idx = (y * img.width + x) * 4
            let color = RGBTriple(
                red: Double(img.data[idx]) / 255.0,
                green: Double(img.data[idx + 1]) / 255.0,
                blue: Double(img.data[idx + 2]) / 255.0
            )
            let lum = relLum(color)
            if (findMax && lum > bestL) || (!findMax && lum < bestL) {
                bestL = lum
                best = color
            }
        }
    }
    return best
}

private func auditPairs(for img: RGBAImage, isNew: Bool) -> [AuditPair] {
    let topBevel = sampleMedian(img, RegionBox(x0: 0.35, y0: 0.05, x1: 0.65, y1: 0.11))
    let leftBevel = sampleMedian(img, RegionBox(x0: 0.04, y0: 0.35, x1: 0.11, y1: 0.65))
    let rightBevel = sampleMedian(img, RegionBox(x0: 0.89, y0: 0.35, x1: 0.96, y1: 0.65))
    let botBevel = sampleMedian(img, RegionBox(x0: 0.35, y0: 0.89, x1: 0.65, y1: 0.96))
    let keyDeck = sampleMedian(img, RegionBox(x0: 0.20, y0: 0.70, x1: 0.25, y1: 0.76))
    let crtBezel = sampleMedian(img, RegionBox(x0: 0.27, y0: 0.42, x1: 0.295, y1: 0.54))
    let crtBg = sampleMedian(img, RegionBox(x0: 0.33, y0: 0.54, x1: 0.37, y1: 0.60))
    let paperTop = sampleMedian(img, RegionBox(x0: 0.43, y0: 0.34, x1: 0.52, y1: 0.42))
    let cyanBar =
        isNew
        ? sampleMedian(img, RegionBox(x0: 0.44, y0: 0.458, x1: 0.54, y1: 0.468))
        : sampleExtremum(img, RegionBox(x0: 0.42, y0: 0.50, x1: 0.58, y1: 0.61), findMax: true)
    let ledCore =
        isNew
        ? sampleMedian(img, RegionBox(x0: 0.44, y0: 0.748, x1: 0.56, y1: 0.758))
        : sampleExtremum(img, RegionBox(x0: 0.42, y0: 0.74, x1: 0.58, y1: 0.80), findMax: true)
    let ledHousing =
        isNew
        ? sampleMedian(img, RegionBox(x0: 0.392, y0: 0.746, x1: 0.404, y1: 0.762))
        : keyDeck

    return [
        AuditPair(label: "Paper Top vs CRT Cavity", lhs: paperTop, rhs: crtBg, minContrast: 7.0),
        AuditPair(label: "Cyan Data Bar vs CRT Cavity", lhs: cyanBar, rhs: crtBg, minContrast: 7.0),
        AuditPair(label: "Emerald LED vs Dark Trough", lhs: ledCore, rhs: ledHousing, minContrast: 7.0),
        AuditPair(label: "LED Trough vs Keycap Plateau", lhs: ledHousing, rhs: keyDeck, minContrast: 7.0),
        AuditPair(label: "CRT Bezel vs Keycap Plateau", lhs: crtBezel, rhs: keyDeck, minContrast: 7.0),
        AuditPair(label: "Keycap Plateau vs CRT Cavity", lhs: keyDeck, rhs: crtBg, minContrast: 7.0),
        AuditPair(label: "Top Skirt vs Bottom Skirt", lhs: topBevel, rhs: botBevel, minContrast: 3.0),
        AuditPair(label: "Top Skirt vs Right Skirt", lhs: topBevel, rhs: rightBevel, minContrast: 3.0),
        AuditPair(label: "Left Skirt vs Bottom Skirt", lhs: leftBevel, rhs: botBevel, minContrast: 3.0),
        AuditPair(label: "Keycap Plateau vs Bottom Skirt", lhs: keyDeck, rhs: botBevel, minContrast: 3.0),
        AuditPair(label: "Keycap Plateau vs Right Skirt", lhs: keyDeck, rhs: rightBevel, minContrast: 3.0),
    ]
}

private func contrastUnder(_ filter: ViewFilter, _ lhs: RGBTriple, _ rhs: RGBTriple) -> Double {
    wcagContrast(relLum(filter.apply(lhs)), relLum(filter.apply(rhs)))
}

private func auditIcon(name: String, img: RGBAImage, isNew: Bool, enforceGates: Bool) -> Bool {
    let pairs = auditPairs(for: img, isNew: isNew)
    var passed = true
    print("\n================ \(name) ================")
    let header = "Pair".padding(toLength: 36, withPad: " ", startingAt: 0)
    print("\(header) | sRGB      | APCA   | 2700K NS | Protan.  | Deut.    | Tritan.")
    print(String(repeating: "-", count: 103))
    for pair in pairs {
        let cr = wcagContrast(relLum(pair.lhs), relLum(pair.rhs))
        let lc = apcaLc(foreground: pair.lhs, background: pair.rhs)
        let crNS = contrastUnder(.nightShift, pair.lhs, pair.rhs)
        let crP = contrastUnder(.protanopia, pair.lhs, pair.rhs)
        let crD = contrastUnder(.deuteranopia, pair.lhs, pair.rhs)
        let crT = contrastUnder(.tritanopia, pair.lhs, pair.rhs)
        let tag = cr >= 7.0 ? "AAA" : (cr >= 4.5 ? "AA+" : (cr >= 3.0 ? "AA " : "LOW"))
        let colLabel = pair.label.padding(toLength: 36, withPad: " ", startingAt: 0)
        print(
            "\(colLabel) | \(String(format: "%5.2f", cr)) \(tag) "
                + "| Lc \(String(format: "%3.0f", lc)) "
                + "| \(String(format: "%5.2f:1", crNS))  "
                + "| \(String(format: "%5.2f:1", crP))  "
                + "| \(String(format: "%5.2f:1", crD))  "
                + "| \(String(format: "%5.2f:1", crT))"
        )
        if enforceGates && cr < pair.minContrast {
            passed = false
            fputs(
                "GATE FAIL: \(pair.label) contrast \(String(format: "%.2f", cr)):1 < \(pair.minContrast):1\n",
                stderr
            )
        }
    }
    return passed
}

private func iosSquircle(in rect: CGRect, exponent: CGFloat = 4.8) -> CGPath {
    let path = CGMutablePath()
    let cx = rect.midX
    let cy = rect.midY
    let rx = rect.width * 0.5
    let ry = rect.height * 0.5
    for idx in 0...240 {
        let angle = CGFloat(idx) / 240.0 * 2.0 * .pi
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

private func drawSquircleIcon(ctx: CGContext, img: CGImage, rect: CGRect, shadowAlpha: CGFloat) {
    let mask = iosSquircle(in: rect)
    ctx.saveGState()
    ctx.setShadow(
        offset: CGSize(width: 0, height: -rect.height * 0.045),
        blur: rect.height * 0.13,
        color: CGColor(gray: 0, alpha: shadowAlpha)
    )
    ctx.addPath(mask)
    ctx.setFillColor(CGColor(gray: 0.06, alpha: 1))
    ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(mask)
    ctx.clip()
    ctx.interpolationQuality = .high
    ctx.draw(img, in: rect)
    ctx.addPath(mask)
    ctx.setStrokeColor(CGColor(red: 1, green: 1, blue: 1, alpha: 0.22))
    ctx.setLineWidth(max(1.0, rect.width * 0.01))
    ctx.strokePath()
    ctx.restoreGState()
}

private func drawText(
    _ text: String,
    at point: CGPoint,
    size: CGFloat,
    weight: NSFont.Weight,
    color: NSColor,
    centered: Bool = false
) {
    let attributed = NSAttributedString(
        string: text,
        attributes: [.font: NSFont.systemFont(ofSize: size, weight: weight), .foregroundColor: color]
    )
    let dims = attributed.size()
    attributed.draw(at: NSPoint(x: centered ? point.x - dims.width * 0.5 : point.x, y: point.y))
}

private func drawStressColumn(
    ctx: CGContext,
    col: StressColumn,
    cardRect: CGRect,
    before: RGBAImage,
    after: RGBAImage
) {
    ctx.saveGState()
    let bgPath = CGPath(roundedRect: cardRect, cornerWidth: 20, cornerHeight: 20, transform: nil)
    ctx.addPath(bgPath)
    if col.lightBg {
        ctx.setFillColor(CGColor(red: 0.94, green: 0.95, blue: 0.97, alpha: 1))
    } else if col.filter == .dimScreen {
        ctx.setFillColor(CGColor(red: 0.03, green: 0.035, blue: 0.045, alpha: 1))
    } else {
        ctx.setFillColor(CGColor(red: 0.10, green: 0.13, blue: 0.17, alpha: 1))
    }
    ctx.fillPath()
    ctx.restoreGState()

    let titleCol = col.lightBg ? NSColor(white: 0.10, alpha: 1) : NSColor.white
    let subCol =
        col.lightBg
        ? NSColor(white: 0.38, alpha: 1)
        : NSColor(red: 0.52, green: 0.92, blue: 1.0, alpha: 0.88)
    let cx = cardRect.midX

    drawText(
        col.title, at: CGPoint(x: cx, y: cardRect.maxY - 40), size: 17, weight: .bold, color: titleCol,
        centered: true)
    drawText(
        col.subtitle, at: CGPoint(x: cx, y: cardRect.maxY - 62), size: 13, weight: .medium, color: subCol,
        centered: true)

    let beforeCG = filterImage(before, col.filter)
    let afterCG = filterImage(after, col.filter)
    let shadowA: CGFloat = col.lightBg ? 0.22 : 0.50
    let microShadowA: CGFloat = col.lightBg ? 0.18 : 0.40

    let beforeLabelColor = col.lightBg ? NSColor(white: 0.45, alpha: 1) : NSColor(white: 0.55, alpha: 1)
    drawText(
        "BEFORE", at: CGPoint(x: cx, y: cardRect.maxY - 102), size: 11, weight: .bold,
        color: beforeLabelColor, centered: true)
    drawSquircleIcon(
        ctx: ctx, img: beforeCG, rect: CGRect(x: cx - 78, y: cardRect.maxY - 270, width: 156, height: 156),
        shadowAlpha: shadowA)
    drawSquircleIcon(
        ctx: ctx, img: beforeCG, rect: CGRect(x: cx - 24, y: cardRect.maxY - 338, width: 48, height: 48),
        shadowAlpha: microShadowA)

    ctx.setFillColor(col.lightBg ? CGColor(gray: 0, alpha: 0.12) : CGColor(gray: 1, alpha: 0.12))
    ctx.fill(CGRect(x: cardRect.minX + 20, y: cardRect.midY - 8, width: cardRect.width - 40, height: 1.5))

    let afterLabelColor =
        col.lightBg
        ? NSColor(red: 0.04, green: 0.45, blue: 0.32, alpha: 1)
        : NSColor(red: 0.40, green: 1.0, blue: 0.70, alpha: 0.95)
    drawText(
        "AFTER (WCAG AAA)", at: CGPoint(x: cx, y: cardRect.midY - 42), size: 11, weight: .bold,
        color: afterLabelColor, centered: true)
    let afterRect = CGRect(x: cx - 78, y: cardRect.midY - 210, width: 156, height: 156)
    drawSquircleIcon(ctx: ctx, img: afterCG, rect: afterRect, shadowAlpha: shadowA)
    drawText(
        "Macrodoc", at: CGPoint(x: cx, y: afterRect.minY - 26), size: 15, weight: .semibold, color: titleCol,
        centered: true)
    drawSquircleIcon(
        ctx: ctx, img: afterCG, rect: CGRect(x: cx - 24, y: afterRect.minY - 94, width: 48, height: 48),
        shadowAlpha: microShadowA)
}

private func renderStressSheet(before: RGBAImage, after: RGBAImage, outPath: String) {
    let width = 1800
    let height = 1040
    guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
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
        fail("Unable to allocate stress-sheet CGContext")
    }
    let nsCtx = NSGraphicsContext(cgContext: ctx, flipped: false)
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = nsCtx

    ctx.setFillColor(CGColor(red: 0.06, green: 0.08, blue: 0.11, alpha: 1))
    ctx.fill(CGRect(x: 0, y: 0, width: width, height: height))

    drawText(
        "MACRODOC K1 ICON — W3C / WCAG 2.2 AAA ACCESSIBILITY & DISPLAY STRESS TEST",
        at: CGPoint(x: 48, y: CGFloat(height) - 54),
        size: 24,
        weight: .bold,
        color: .white
    )
    drawText(
        "Top row: Reference (Before) · Bottom row: Cycles 4K PBR WCAG 2.2 AAA K1 (After) — Night Shift, 15% dim, grayscale, and CVD",
        at: CGPoint(x: 48, y: CGFloat(height) - 84),
        size: 15,
        weight: .regular,
        color: NSColor(white: 0.72, alpha: 1)
    )

    let cols: [StressColumn] = [
        StressColumn(title: "Normal (Dark)", subtitle: "iOS 27 Home", filter: .normal, lightBg: false),
        StressColumn(title: "Normal (Light)", subtitle: "White Wallpaper", filter: .normal, lightBg: true),
        StressColumn(title: "Night Shift", subtitle: "2700K Blue Cut", filter: .nightShift, lightBg: false),
        StressColumn(title: "Dim Screen", subtitle: "15% Brightness", filter: .dimScreen, lightBg: false),
        StressColumn(title: "Grayscale", subtitle: "SC 1.4.1 Luma", filter: .grayscale, lightBg: false),
        StressColumn(title: "Deuteranopia", subtitle: "Red-Green CVD", filter: .deuteranopia, lightBg: false),
        StressColumn(title: "Tritanopia", subtitle: "Blue-Yellow CVD", filter: .tritanopia, lightBg: false),
    ]

    let padX: CGFloat = 44
    let gapX: CGFloat = 18
    let colW = (CGFloat(width) - padX * 2 - gapX * CGFloat(cols.count - 1)) / CGFloat(cols.count)
    for (idx, col) in cols.enumerated() {
        let cardRect = CGRect(
            x: padX + CGFloat(idx) * (colW + gapX), y: 56, width: colW, height: CGFloat(height) - 170)
        drawStressColumn(ctx: ctx, col: col, cardRect: cardRect, before: before, after: after)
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
        fail("Unable to create stress sheet PNG at \(outPath)")
    }
    CGImageDestinationAddImage(dest, outImg, nil)
    guard CGImageDestinationFinalize(dest) else {
        fail("Unable to finalize stress sheet PNG at \(outPath)")
    }
}

private func main() {
    let args = CommandLine.arguments
    if args.count == 2 {
        let icon = loadRGBA(args[1])
        guard auditIcon(name: "WCAG 2.2 AAA K1", img: icon, isNew: true, enforceGates: true) else {
            exit(1)
        }
        return
    }
    if args.count == 3 {
        let icon = loadRGBA(args[1])
        let ok = auditIcon(name: "WCAG 2.2 AAA K1", img: icon, isNew: true, enforceGates: true)
        renderStressSheet(before: icon, after: icon, outPath: args[2])
        print("\nSaved stress-test sheet to \(args[2])")
        if !ok { exit(1) }
        return
    }
    if args.count == 4 {
        let beforeImg = loadRGBA(args[1])
        let afterImg = loadRGBA(args[2])
        _ = auditIcon(name: "BEFORE (Reference)", img: beforeImg, isNew: false, enforceGates: false)
        let ok = auditIcon(name: "AFTER (WCAG 2.2 AAA K1)", img: afterImg, isNew: true, enforceGates: true)
        renderStressSheet(before: beforeImg, after: afterImg, outPath: args[3])
        print("\nSaved stress-test comparison sheet to \(args[3])")
        if !ok { exit(1) }
        return
    }
    fail(
        "Usage: wcag_full_stress_audit.swift <icon.png> [out_sheet.png] | <before.png> <after.png> <out_sheet.png>"
    )
}

main()
