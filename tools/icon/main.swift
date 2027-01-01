// Draws every Neutrino icon from one design and writes them where the
// builds pick them up:
//
//   swift tools/icon/main.swift
//
// The mark: a glass display seen in perspective, and a neutrino passing
// straight through it toward you. Its track behind the panel shows dimly
// through the glass; in front, it widens as it comes closer. The menu bar
// version is drawn live by the app (MenuBarMark) with the same geometry.

import AppKit

let root = URL(fileURLWithPath: CommandLine.arguments[0]).deletingLastPathComponent()
    .appendingPathComponent("../..").standardized

/// The scene, in a unit square (y up). Keep in step with MenuBarMark.
enum Scene {
    /// A landscape display turned slightly: its right edge is nearer, so
    /// taller. Bottom-left, top-left, top-right, bottom-right.
    static let panel = [CGPoint(x: 0.22, y: 0.335), CGPoint(x: 0.22, y: 0.655),
                        CGPoint(x: 0.70, y: 0.725), CGPoint(x: 0.70, y: 0.265)]
    static let corner: CGFloat = 0.035
    /// Depth of the panel's near edge (its visible thickness).
    static let edge: CGFloat = 0.028
    /// Where the track starts (behind), pierces the glass, and the neutrino is now.
    static let start = CGPoint(x: 0.06, y: 0.14)
    static let pierce = CGPoint(x: 0.46, y: 0.50)
    static let head = CGPoint(x: 0.82, y: 0.824)
    /// The scene's scale inside the tile.
    static let inset: CGFloat = 0.95
}

/// A quadrilateral with rounded corners.
func roundedQuad(_ q: [CGPoint], _ r: CGFloat, _ s: CGFloat) -> CGPath {
    let p = q.map { pt($0, s) }
    let path = CGMutablePath()
    let mid = CGPoint(x: (p[0].x + p[1].x) / 2, y: (p[0].y + p[1].y) / 2)
    path.move(to: mid)
    for i in 1...4 {
        path.addArc(tangent1End: p[i % 4], tangent2End: p[(i + 1) % 4], radius: r * s)
    }
    path.closeSubpath()
    return path
}

enum Style { case app, glyph, glyphOff, glyphLive }

struct Palette {
    var trail: (CGFloat, CGFloat, CGFloat)
    var hot: (CGFloat, CGFloat, CGFloat)
    static let amber = Palette(trail: (1.00, 0.55, 0.12), hot: (1.00, 0.86, 0.55))
    static let grey = Palette(trail: (0.55, 0.56, 0.60), hot: (0.80, 0.81, 0.84))
}

func rgba(_ c: (CGFloat, CGFloat, CGFloat), _ a: CGFloat) -> CGColor {
    CGColor(red: c.0, green: c.1, blue: c.2, alpha: a)
}

func pt(_ p: CGPoint, _ s: CGFloat) -> CGPoint { CGPoint(x: p.x * s, y: p.y * s) }

func polygon(_ pts: [CGPoint], _ s: CGFloat) -> CGPath {
    let path = CGMutablePath()
    path.addLines(between: pts.map { pt($0, s) })
    path.closeSubpath()
    return path
}

/// A tapered track from `a` to `b`, widths in unit lengths, alpha ramping.
func track(_ ctx: CGContext, _ s: CGFloat, _ a: CGPoint, _ b: CGPoint, width: (CGFloat, CGFloat),
           alpha: (CGFloat, CGFloat), color: (CGFloat, CGFloat, CGFloat)) {
    let n = 60
    ctx.setLineCap(.round)
    for i in 0..<n {
        let t0 = CGFloat(i) / CGFloat(n), t1 = CGFloat(i + 1) / CGFloat(n)
        let p0 = CGPoint(x: a.x + (b.x - a.x) * t0, y: a.y + (b.y - a.y) * t0)
        let p1 = CGPoint(x: a.x + (b.x - a.x) * t1, y: a.y + (b.y - a.y) * t1)
        ctx.setLineWidth((width.0 + (width.1 - width.0) * t0) * s)
        ctx.setStrokeColor(rgba(color, alpha.0 + (alpha.1 - alpha.0) * t0))
        ctx.move(to: pt(p0, s))
        ctx.addLine(to: pt(p1, s))
        ctx.strokePath()
    }
}

/// How much detail a size can carry.
struct Look {
    /// Track width multiplier.
    var k: CGFloat
    var bezel: CGFloat
    /// Display area, reflection and pierce ring.
    var extras: Bool
    var head: CGFloat
    var glow: Bool
    static let app = Look(k: 1, bezel: 0.012, extras: true, head: 1, glow: true)
    static let small = Look(k: 2.4, bezel: 0.045, extras: false, head: 1.8, glow: false)
    static let mark = Look(k: 1.8, bezel: 0.03, extras: true, head: 1.4, glow: false)
}

/// The scene's layers, back to front. The menu bar draws the tracks and the
/// neutrino itself, live, between the still ones.
struct Parts: OptionSet {
    let rawValue: Int
    static let body = Parts(rawValue: 1)
    static let back = Parts(rawValue: 2)
    static let glass = Parts(rawValue: 4)
    static let front = Parts(rawValue: 8)
    static let all: Parts = [.body, .back, .glass, .front]
}

func scene(_ ctx: CGContext, _ s: CGFloat, _ pal: Palette, _ look: Look, _ parts: Parts = .all) {
    let rgb = CGColorSpaceCreateDeviceRGB()
    let k = look.k
    let p = Scene.panel
    // The display's body: the same shape, set back and to the right.
    if parts.contains(.body) {
        ctx.addPath(roundedQuad(p.map { CGPoint(x: $0.x + Scene.edge, y: $0.y) }, Scene.corner, s))
        ctx.setFillColor(CGColor(red: 0.42, green: 0.44, blue: 0.48, alpha: 1))
        ctx.fillPath()
    }
    // The track so far, behind the glass.
    if parts.contains(.back) {
        track(ctx, s, Scene.start, Scene.pierce, width: (0.006 * k, 0.016 * k), alpha: (0.0, 0.9), color: pal.trail)
    }
    if parts.contains(.glass) {
        let shape = roundedQuad(p, Scene.corner, s)
        ctx.saveGState()
        ctx.addPath(shape)
        ctx.clip()
        let glass = CGGradient(colorsSpace: rgb, colors: [
            CGColor(red: 0.30, green: 0.34, blue: 0.40, alpha: 0.78),
            CGColor(red: 0.12, green: 0.14, blue: 0.18, alpha: 0.84),
        ] as CFArray, locations: [0, 1])!
        ctx.drawLinearGradient(glass, start: pt(p[1], s), end: pt(p[3], s), options: [])
        if look.extras {
            // The display area inside the bezel.
            let c = CGPoint(x: p.map(\.x).reduce(0, +) / 4, y: p.map(\.y).reduce(0, +) / 4)
            let inner = p.map { CGPoint(x: $0.x + (c.x - $0.x) * 0.09, y: $0.y + (c.y - $0.y) * 0.09) }
            ctx.addPath(roundedQuad(inner, Scene.corner * 0.7, s))
            ctx.setFillColor(CGColor(red: 0.05, green: 0.06, blue: 0.08, alpha: 0.45))
            ctx.fillPath()
            // A soft reflection across the upper part of the glass.
            let shine = CGGradient(colorsSpace: rgb, colors: [
                CGColor(gray: 1, alpha: 0.10), CGColor(gray: 1, alpha: 0),
            ] as CFArray, locations: [0, 1])!
            ctx.drawLinearGradient(shine, start: pt(p[1], s), end: pt(CGPoint(x: 0.46, y: 0.45), s), options: [])
        }
        ctx.restoreGState()
        ctx.addPath(shape)
        ctx.setStrokeColor(CGColor(red: 0.80, green: 0.82, blue: 0.86, alpha: 1))
        ctx.setLineWidth(look.bezel * s)
        ctx.setLineJoin(.round)
        ctx.strokePath()
        // Where it went through: a ring lying on the glass (foreshortened).
        if look.extras {
            let c = pt(Scene.pierce, s)
            ctx.setStrokeColor(rgba(pal.trail, 0.55))
            ctx.setLineWidth(0.006 * s * k)
            ctx.strokeEllipse(in: CGRect(x: c.x - 0.03 * s, y: c.y - 0.06 * s, width: 0.06 * s, height: 0.12 * s))
        }
    }
    // In front: the track widening toward you, then the neutrino itself,
    // white-hot, its light falling off into the trail colour.
    if parts.contains(.front) {
        track(ctx, s, Scene.pierce, Scene.head, width: (0.014 * k, 0.036 * k), alpha: (0.75, 1), color: pal.trail)
        let h = pt(Scene.head, s)
        let r = 0.045 * s * look.head
        let light = CGGradient(colorsSpace: rgb, colors: [
            CGColor(red: 1, green: 0.98, blue: 0.92, alpha: 1), rgba(pal.hot, 1), rgba(pal.trail, 0.9),
            rgba(pal.trail, look.glow ? 0.25 : 0), rgba(pal.trail, 0),
        ] as CFArray, locations: [0, 0.25, 0.42, 0.6, 1])!
        ctx.drawRadialGradient(light, startCenter: h, startRadius: 0, endCenter: h,
                               endRadius: r * (look.glow ? 2.6 : 1.6), options: [])
    }
}

/// The graphite tile everything sits on: the macOS 824/1024 grid for the
/// app icon, nearly full-bleed for small icons.
func tile(_ ctx: CGContext, _ s: CGFloat, margin m: CGFloat, full: Bool) -> CGRect {
    let rgb = CGColorSpaceCreateDeviceRGB()
    let body = CGRect(x: m * s, y: m * s, width: (1 - 2 * m) * s, height: (1 - 2 * m) * s)
    let radius = body.width * 0.2237
    let shape = CGPath(roundedRect: body, cornerWidth: radius, cornerHeight: radius, transform: nil)
    if full {
        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -0.012 * s), blur: 0.035 * s, color: CGColor(gray: 0, alpha: 0.45))
        ctx.addPath(shape)
        ctx.setFillColor(CGColor(gray: 0.12, alpha: 1))
        ctx.fillPath()
        ctx.restoreGState()
    }
    ctx.saveGState()
    ctx.addPath(shape)
    ctx.clip()
    let bg = CGGradient(colorsSpace: rgb, colors: [
        CGColor(red: 0.20, green: 0.21, blue: 0.24, alpha: 1),
        CGColor(red: 0.07, green: 0.075, blue: 0.09, alpha: 1),
    ] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(bg, start: CGPoint(x: 0, y: body.maxY), end: CGPoint(x: 0, y: body.minY), options: [])
    ctx.restoreGState()
    ctx.addPath(CGPath(roundedRect: body.insetBy(dx: 0.004 * s, dy: 0.004 * s), cornerWidth: radius,
                       cornerHeight: radius, transform: nil))
    ctx.setStrokeColor(CGColor(gray: 1, alpha: 0.13))
    ctx.setLineWidth((full ? 0.004 : 0.03) * s)
    ctx.strokePath()
    return body
}

/// Scales the unit scene into `body` around the canvas centre, as every
/// icon does (MenuBarMark matches this for an 18pt canvas, 16pt tile).
func intoTile(_ ctx: CGContext, _ s: CGFloat, _ body: CGRect) {
    let k = Scene.inset * body.width / s
    ctx.translateBy(x: 0.5 * s, y: 0.5 * s)
    ctx.scaleBy(x: k, y: k)
    ctx.translateBy(x: -0.5 * s, y: -0.5 * s)
}

func draw(_ ctx: CGContext, _ s: CGFloat, _ style: Style) {
    let body = tile(ctx, s, margin: style == .app ? 0.0977 : 0.04, full: style == .app)
    ctx.saveGState()
    ctx.addPath(CGPath(roundedRect: body, cornerWidth: body.width * 0.2237, cornerHeight: body.width * 0.2237, transform: nil))
    ctx.clip()
    intoTile(ctx, s, body)
    scene(ctx, s, style == .glyphOff ? .grey : .amber, style == .app ? .app : .small)
    ctx.restoreGState()
    if style == .glyphLive {
        let d = 0.36 * s
        ctx.setFillColor(CGColor(gray: 0, alpha: 0.6))
        ctx.fillEllipse(in: CGRect(x: s - d - 0.04 * s, y: -0.04 * s, width: d + 0.08 * s, height: d + 0.08 * s))
        ctx.setFillColor(CGColor(red: 0.20, green: 0.80, blue: 0.40, alpha: 1))
        ctx.fillEllipse(in: CGRect(x: s - d, y: 0, width: d, height: d))
    }
}

/// The menu bar mark's still layers: the tile and the display's body under
/// the moving track, the glass over it.
func mark(_ ctx: CGContext, _ s: CGFloat, glass: Bool) {
    let margin: CGFloat = 1 / 18
    let body = CGRect(x: margin * s, y: margin * s, width: (1 - 2 * margin) * s, height: (1 - 2 * margin) * s)
    if !glass { _ = tile(ctx, s, margin: margin, full: false) }
    ctx.saveGState()
    intoTile(ctx, s, body)
    scene(ctx, s, .amber, .mark, glass ? .glass : .body)
    ctx.restoreGState()
}

func png(_ size: Int, _ style: Style) -> Data {
    render(size) { draw($0, CGFloat(size), style) }
}

func render(_ size: Int, _ paint: (CGContext) -> Void) -> Data {
    let ctx = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                        space: CGColorSpaceCreateDeviceRGB(),
                        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.interpolationQuality = .high
    paint(ctx)
    let rep = NSBitmapImageRep(cgImage: ctx.makeImage()!)
    return rep.representation(using: .png, properties: [:])!
}

func write(_ data: Data, _ path: String) {
    let url = root.appendingPathComponent(path)
    try! FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try! data.write(to: url)
    print("wrote \(path)")
}

/// A Windows .ico with PNG-compressed entries (Vista and later).
func ico(_ sizes: [Int], _ style: Style) -> Data {
    let images = sizes.map { png($0, style) }
    var d = Data()
    func u16(_ v: Int) { d.append(contentsOf: [UInt8(v & 0xff), UInt8(v >> 8)]) }
    func u32(_ v: Int) { u16(v & 0xffff); u16(v >> 16) }
    u16(0); u16(1); u16(sizes.count)
    var offset = 6 + 16 * sizes.count
    for (s, img) in zip(sizes, images) {
        d.append(UInt8(s >= 256 ? 0 : s)); d.append(UInt8(s >= 256 ? 0 : s))
        d.append(0); d.append(0)
        u16(1); u16(32); u32(img.count); u32(offset)
        offset += img.count
    }
    images.forEach { d.append($0) }
    return d
}

// macOS app icon.
let iconset = FileManager.default.temporaryDirectory.appendingPathComponent("Neutrino.iconset")
try? FileManager.default.removeItem(at: iconset)
try! FileManager.default.createDirectory(at: iconset, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    try! png(base, .app).write(to: iconset.appendingPathComponent("icon_\(base)x\(base).png"))
    try! png(base * 2, .app).write(to: iconset.appendingPathComponent("icon_\(base)x\(base)@2x.png"))
}
let icns = root.appendingPathComponent("apps/macos/Resources/AppIcon.icns")
try! FileManager.default.createDirectory(at: icns.deletingLastPathComponent(), withIntermediateDirectories: true)
let p = Process()
p.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
p.arguments = ["-c", "icns", iconset.path, "-o", icns.path]
try! p.run()
p.waitUntilExit()
print("wrote apps/macos/Resources/AppIcon.icns")


// Menu bar mark: still layers (18pt), the moving parts are drawn live.
for (name, glass) in [("MarkBase", false), ("MarkGlass", true)] {
    write(render(18) { mark($0, 18, glass: glass) }, "apps/macos/Resources/\(name).png")
    write(render(36) { mark($0, 36, glass: glass) }, "apps/macos/Resources/\(name)@2x.png")
}

// Windows: the exe icon, and the tray's three states.
write(ico([16, 20, 24, 32, 40, 48, 64, 128, 256], .app), "crates/host/assets/neutrino.ico")
write(ico([16, 20, 24, 32, 40, 48, 64], .glyph), "crates/host/assets/tray-ready.ico")
write(ico([16, 20, 24, 32, 40, 48, 64], .glyphLive), "crates/host/assets/tray-live.ico")
write(ico([16, 20, 24, 32, 40, 48, 64], .glyphOff), "crates/host/assets/tray-off.ico")
