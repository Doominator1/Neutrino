import AppKit
import CoreText
import Metal
import QuartzCore

/// Draws decoded frames: NV12 → RGB in one fragment pass, aspect-fit, then
/// the overlay quad in the same pass. The host's pointer is in the picture.
///
/// Presented on the display's clock: a render thread takes the newest
/// decoded frame (older ones are never drawn), presents it with display
/// sync on, and then waits for the display's next refresh, so at most one
/// frame goes to the glass per refresh, whole, however unevenly frames
/// arrive. One frame is in flight at a time.
///
/// With VSync off, each frame is presented the moment it's drawn, mid-scan
/// if need be (tearing), and the render thread doesn't wait for a refresh.
final class Renderer: NSObject {
    let layer = CAMetalLayer()
    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let videoPipeline: MTLRenderPipelineState
    private let textPipeline: MTLRenderPipelineState
    private var cache: CVMetalTextureCache?
    private var overlay: MTLTexture?
    private var overlaySize = CGSize.zero

    /// Overlay bitmap waiting to be uploaded (BGRA premultiplied).
    private let pendingLock = NSLock()
    private var pending: (data: Data, w: Int, h: Int)?
    /// The newest decoded frame not yet drawn, and whether the overlay
    /// changed (under `slotCond`).
    private let slotCond = NSCondition()
    private var slot: (CVPixelBuffer, (CFTimeInterval) -> Void)?
    private var overlayDirty = false
    private var running = true
    private var lastImage: CVPixelBuffer?
    private var vsync = true
    /// Display refreshes so far, counted by the display link (under
    /// `tickCond`).
    private let tickCond = NSCondition()
    private var ticks: UInt64 = 0
    private var link: CADisplayLink?

    override init() {
        let dev = MTLCreateSystemDefaultDevice()!
        device = dev
        queue = dev.makeCommandQueue()!
        layer.device = device
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.displaySyncEnabled = true
        layer.isOpaque = true
        layer.maximumDrawableCount = 2
        // No colorspace: color matching would add a WindowServer pass. BT.709
        // and sRGB share primaries, so the picture is right as is.

        let lib = try! dev.makeLibrary(source: Renderer.shaders, options: nil)
        func pipeline(_ frag: String, blend: (MTLBlendFactor, MTLBlendFactor)?) -> MTLRenderPipelineState {
            let d = MTLRenderPipelineDescriptor()
            d.vertexFunction = lib.makeFunction(name: "vquad")
            d.fragmentFunction = lib.makeFunction(name: frag)
            let c = d.colorAttachments[0]!
            c.pixelFormat = .bgra8Unorm
            if let (src, dst) = blend {
                c.isBlendingEnabled = true
                c.sourceRGBBlendFactor = src
                c.destinationRGBBlendFactor = dst
                c.sourceAlphaBlendFactor = .zero
                c.destinationAlphaBlendFactor = .one
            }
            return try! dev.makeRenderPipelineState(descriptor: d)
        }
        videoPipeline = pipeline("fyuv", blend: nil)
        textPipeline = pipeline("ftext", blend: (.one, .oneMinusSourceAlpha))
        super.init()
        CVMetalTextureCacheCreate(nil, nil, device, nil, &cache)
    }

    /// Queues new overlay text; uploaded on the next draw. Call from any thread.
    func setOverlay(lines: [String]) {
        guard !lines.isEmpty else {
            pendingLock.lock(); pending = (Data(), 0, 0); pendingLock.unlock()
            redrawIfIdle()
            return
        }
        let scale = layer.contentsScale
        let font = NSFont.monospacedSystemFont(ofSize: 12 * scale, weight: .medium)
        let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.white]
        let strings = lines.map { NSAttributedString(string: $0, attributes: attrs) }
        let lineH = ceil(font.ascender - font.descender + font.leading + 2 * scale)
        let pad = 8 * scale
        let width = Int(ceil((strings.map { $0.size().width }.max() ?? 0) + 2 * pad))
        let height = Int(ceil(lineH * CGFloat(lines.count) + 2 * pad))
        var data = Data(count: width * height * 4)
        data.withUnsafeMutableBytes { raw in
            guard let ctx = CGContext(data: raw.baseAddress, width: width, height: height, bitsPerComponent: 8,
                                      bytesPerRow: width * 4, space: CGColorSpaceCreateDeviceRGB(),
                                      bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            else { return }
            ctx.setFillColor(CGColor(gray: 0, alpha: 0.65))
            ctx.addPath(CGPath(roundedRect: CGRect(x: 0, y: 0, width: width, height: height),
                               cornerWidth: 6 * scale, cornerHeight: 6 * scale, transform: nil))
            ctx.fillPath()
            let g = NSGraphicsContext(cgContext: ctx, flipped: false)
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = g
            for (i, s) in strings.enumerated() {
                let y = CGFloat(height) - pad - lineH * CGFloat(i + 1) - font.descender
                s.draw(at: CGPoint(x: pad, y: y))
            }
            NSGraphicsContext.restoreGraphicsState()
        }
        pendingLock.lock(); pending = (data, width, height); pendingLock.unlock()
        redrawIfIdle()
    }

    /// Hands the newest decoded frame to the render thread (the video
    /// thread, right after decoding). Never blocks; a frame not yet drawn
    /// is replaced. `presented` gets the time it hit the glass (seconds,
    /// CACurrentMediaTime clock) if it gets drawn.
    func present(_ image: CVPixelBuffer, presented: @escaping (CFTimeInterval) -> Void) {
        slotCond.lock()
        slot = (image, presented)
        slotCond.signal()
        slotCond.unlock()
    }

    /// VSync on or off. Any thread.
    func setVSync(_ on: Bool) {
        slotCond.lock()
        vsync = on
        slotCond.unlock()
    }

    /// The overlay changed: redraw. Any thread.
    func redrawIfIdle() {
        slotCond.lock()
        overlayDirty = true
        slotCond.signal()
        slotCond.unlock()
    }

    /// Starts the render thread and the display link of the display `view`
    /// is on. Call once the view is in a window.
    func startPresenting(in view: NSView) {
        guard link == nil else { return }
        let link = view.displayLink(target: self, selector: #selector(refresh(_:)))
        self.link = link
        let clock = Thread {
            link.add(to: .current, forMode: .common)
            RunLoop.current.run()
        }
        clock.qualityOfService = .userInteractive
        clock.name = "neutrino.vsync"
        clock.start()
        let render = Thread { [weak self] in self?.renderLoop() }
        render.qualityOfService = .userInteractive
        render.name = "neutrino.render"
        render.start()
    }

    /// Stops the render thread and the display link.
    func stopPresenting() {
        link?.invalidate()
        link = nil
        slotCond.lock()
        running = false
        slotCond.signal()
        slotCond.unlock()
        tickCond.lock()
        ticks += 1
        tickCond.broadcast()
        tickCond.unlock()
    }

    @objc private func refresh(_ link: CADisplayLink) {
        tickCond.lock()
        ticks += 1
        tickCond.broadcast()
        tickCond.unlock()
    }

    /// Takes the newest frame, presents it, then waits out the rest of the
    /// refresh it went to.
    private func renderLoop() {
        while true {
            slotCond.lock()
            while running && slot == nil && !overlayDirty {
                slotCond.wait(until: Date(timeIntervalSinceNow: 0.1))
            }
            let next = slot
            slot = nil
            overlayDirty = false
            let live = running
            let synced = vsync
            slotCond.unlock()
            guard live else { return }
            if let next { lastImage = next.0 }
            if layer.displaySyncEnabled != synced { layer.displaySyncEnabled = synced }
            guard synced else {
                draw(presented: next?.1 ?? { _ in })
                continue
            }
            tickCond.lock()
            let presentedAt = ticks
            tickCond.unlock()
            draw(presented: next?.1 ?? { _ in })
            tickCond.lock()
            while ticks == presentedAt { tickCond.wait() }
            tickCond.unlock()
        }
    }

    private func draw(presented: @escaping (CFTimeInterval) -> Void) {
        uploadOverlay()
        guard let drawable = layer.nextDrawable(), let cmd = queue.makeCommandBuffer() else { return }
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .clear
        pass.colorAttachments[0].clearColor = MTLClearColor(red: 0, green: 0, blue: 0, alpha: 1)
        pass.colorAttachments[0].storeAction = .store
        guard let enc = cmd.makeRenderCommandEncoder(descriptor: pass) else { return }
        let dw = Float(drawable.texture.width), dh = Float(drawable.texture.height)

        if let image = lastImage, let cache,
           let y = texture(image, cache, plane: 0, .r8Unorm),
           let uv = texture(image, cache, plane: 1, .rg8Unorm) {
            let w = Float(CVPixelBufferGetWidth(image)), h = Float(CVPixelBufferGetHeight(image))
            let s = min(dw / w, dh / h)
            let vw = w * s / dw * 2, vh = h * s / dh * 2
            var rect = SIMD4<Float>(-vw / 2, -vh / 2, vw, vh)
            enc.setRenderPipelineState(videoPipeline)
            enc.setVertexBytes(&rect, length: 16, index: 0)
            enc.setFragmentTexture(CVMetalTextureGetTexture(y), index: 0)
            enc.setFragmentTexture(CVMetalTextureGetTexture(uv), index: 1)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

        }

        if let o = overlay, overlaySize.width > 0 {
            let m: Float = 12 * Float(layer.contentsScale)
            let ow = Float(overlaySize.width) / dw * 2, oh = Float(overlaySize.height) / dh * 2
            var r = SIMD4<Float>(-1 + m / dw * 2, 1 - m / dh * 2 - oh, ow, oh)
            enc.setRenderPipelineState(textPipeline)
            enc.setVertexBytes(&r, length: 16, index: 0)
            enc.setFragmentTexture(o, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }
        enc.endEncoding()
        drawable.addPresentedHandler { d in presented(d.presentedTime) }
        cmd.present(drawable)
        cmd.commit()
        cmd.waitUntilCompleted()
    }

    private func texture(_ pb: CVPixelBuffer, _ cache: CVMetalTextureCache, plane: Int, _ fmt: MTLPixelFormat) -> CVMetalTexture? {
        var t: CVMetalTexture?
        CVMetalTextureCacheCreateTextureFromImage(nil, cache, pb, nil, fmt,
                                                  CVPixelBufferGetWidthOfPlane(pb, plane),
                                                  CVPixelBufferGetHeightOfPlane(pb, plane), plane, &t)
        return t
    }

    private func uploadOverlay() {
        pendingLock.lock()
        let p = pending
        pending = nil
        pendingLock.unlock()
        guard let p else { return }
        if p.w == 0 {
            overlaySize = .zero
            return
        }
        if overlay?.width != p.w || overlay?.height != p.h {
            let d = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .bgra8Unorm, width: p.w, height: p.h, mipmapped: false)
            d.usage = .shaderRead
            overlay = device.makeTexture(descriptor: d)
        }
        p.data.withUnsafeBytes { raw in
            overlay?.replace(region: MTLRegionMake2D(0, 0, p.w, p.h), mipmapLevel: 0,
                             withBytes: raw.baseAddress!, bytesPerRow: p.w * 4)
        }
        overlaySize = CGSize(width: p.w, height: p.h)
    }

    // BT.709 limited range → RGB. The host's VUI says 709 / limited.
    private static let shaders = """
    #include <metal_stdlib>
    using namespace metal;
    struct VOut { float4 pos [[position]]; float2 uv; };
    vertex VOut vquad(uint vid [[vertex_id]], constant float4 &r [[buffer(0)]]) {
        float2 c = float2(vid & 1, vid >> 1);
        VOut o;
        o.pos = float4(r.xy + c * r.zw, 0, 1);
        o.uv = float2(c.x, 1 - c.y);
        return o;
    }
    fragment float4 fyuv(VOut in [[stage_in]], texture2d<float> y [[texture(0)]], texture2d<float> uv [[texture(1)]]) {
        constexpr sampler s(filter::linear);
        float Y = (y.sample(s, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
        float2 C = (uv.sample(s, in.uv).rg - 128.0 / 255.0) * (255.0 / 224.0);
        float3 rgb = float3(Y + 1.5748 * C.y, Y - 0.1873 * C.x - 0.4681 * C.y, Y + 1.8556 * C.x);
        return float4(saturate(rgb), 1);
    }
    fragment float4 ftext(VOut in [[stage_in]], texture2d<float> t [[texture(0)]]) {
        constexpr sampler s(filter::nearest);
        return t.sample(s, in.uv);
    }
    """
}
