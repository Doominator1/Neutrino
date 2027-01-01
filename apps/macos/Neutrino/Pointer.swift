import AppKit
import QuartzCore

/// The host's pointer when it's drawn here: a layer over the picture, moved
/// from whichever thread hears of a movement first. Its anchor is the
/// hotspot, so shape and position are independent.
final class LocalPointer {
    let layer = CALayer()
    private let lock = NSLock()
    /// The picture's size in stream pixels, and the view's in points.
    private var picture = CGSize.zero, bounds = CGSize.zero
    private var hotspot = CGPoint.zero
    private var visible = false

    init() {
        layer.isHidden = true
        layer.zPosition = 1
    }

    func setPicture(_ size: CGSize) { update { picture = size } }
    func setBounds(_ size: CGSize) { update { bounds = size } }

    func move(to x: Int32, _ y: Int32, visible: Bool) {
        update {
            self.visible = visible
            if visible { hotspot = CGPoint(x: Double(x), y: Double(y)) }
        }
    }

    func setShape(_ bgra: UnsafePointer<UInt8>, width: Int, height: Int, hotX: Int, hotY: Int) {
        let info = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        guard let data = CGDataProvider(data: Data(bytes: bgra, count: width * height * 4) as CFData),
              let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
                                  bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
                                  bitmapInfo: CGBitmapInfo(rawValue: info), provider: data, decode: nil,
                                  shouldInterpolate: true, intent: .defaultIntent)
        else { return }
        update {
            layer.contents = image
            layer.bounds.size = CGSize(width: width, height: height)
            layer.anchorPoint = CGPoint(x: Double(hotX) / Double(width), y: 1 - Double(hotY) / Double(height))
        }
    }

    /// On screen at once, whatever thread this is.
    private func update(_ change: () -> Void) {
        lock.lock()
        defer { lock.unlock() }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        change()
        layer.isHidden = !visible || picture.width == 0
        if !layer.isHidden {
            // The picture is aspect-fit in the view.
            let s = min(bounds.width / picture.width, bounds.height / picture.height)
            layer.position = CGPoint(x: bounds.width / 2 + (hotspot.x - picture.width / 2) * s,
                                     y: bounds.height / 2 - (hotspot.y - picture.height / 2) * s)
            layer.transform = CATransform3DMakeScale(s, s, 1)
        }
        CATransaction.commit()
        if !Thread.isMainThread { CATransaction.flush() }
    }
}
