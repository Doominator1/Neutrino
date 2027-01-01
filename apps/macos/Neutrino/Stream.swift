import AppKit
import QuartzCore

/// The view that hosts the CAMetalLayer and takes keys while streaming.
final class StreamView: NSView {
    var onKey: ((NSEvent) -> Bool)?
    var onClick: (() -> Void)?
    let renderer = Renderer()
    let pointer = LocalPointer()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer = renderer.layer
        renderer.layer.contentsScale = NSScreen.main?.backingScaleFactor ?? 2
        renderer.layer.addSublayer(pointer.layer)
        pointer.setBounds(frame.size)
    }
    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) { onClick?() }
    override func keyDown(with event: NSEvent) {
        if onKey?(event) != true { super.keyDown(with: event) }
    }
    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        renderer.layer.contentsScale = window?.backingScaleFactor ?? 2
    }
    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        let s = renderer.layer.contentsScale
        renderer.layer.drawableSize = CGSize(width: newSize.width * s, height: newSize.height * s)
        pointer.setBounds(newSize)
    }
}

/// Per-frame timings, µs on the client clock.
struct FrameTiming {
    var capture: Double      // host present → encode start
    var encode: Double       // encode start → frame ready
    var network: Double      // encoded → last chunk received (one way, repairs included)
    var decode: Double
    var display: Double      // decoded → on glass
    var shown: Double        // host present → on glass
    var synced: Bool
}

/// Rolling per-frame stats for the overlay. Written on net-rx (and the
/// presented handler), read 4×/s on the main thread.
final class StatsRing {
    private let lock = NSLock()
    private var timings: [FrameTiming] = []
    private var arrivals: [(t: Double, bytes: Int)] = []
    private var pendingPresent: [UInt32: (decodedUs: Double, timing: FrameTiming, captureUs: Double, arrivalUs: Double)] = [:]
    /// (arrival µs, last packet in − last slice encoded µs) for jitter.
    private var deliveries: [(t: Double, d: Double)] = []

    func decoded(frame: UInt32, timing: FrameTiming, decodedUs: Double, captureUs: Double, arrivalUs: Double, bytes: Int, nowUs: Double) {
        lock.lock(); defer { lock.unlock() }
        pendingPresent[frame] = (decodedUs, timing, captureUs, arrivalUs)
        arrivals.append((nowUs, bytes))
        if pendingPresent.count > 64 { pendingPresent.removeAll() }
    }

    /// One frame's delivery time: its last chunk's arrival minus when it
    /// left the encoder (both on the client clock once synced).
    func delivered(atUs: Double, transitUs: Double) {
        lock.lock(); defer { lock.unlock() }
        deliveries.append((atUs, transitUs))
        deliveries.removeAll { atUs - $0.t > 5_000_000 }
    }

    /// Delivery jitter over the last 5s: (p99, max) above the fastest frame.
    func jitter() -> (Double, Double)? {
        lock.lock(); defer { lock.unlock() }
        let v = deliveries.map(\.d).sorted()
        guard v.count >= 20, let lo = v.first, let hi = v.last else { return nil }
        return (v[v.count * 99 / 100] - lo, hi - lo)
    }

    /// (host present, arrival, on glass) µs per presented frame, client clock.
    private var cadence: [(capture: Double, arrival: Double, glass: Double)] = []

    /// How evenly frames are spaced at each point: the median interval and
    /// the 90th percentile of each interval's distance from it, ms.
    func spacing() -> [(median: Double, p90: Double)]? {
        lock.lock(); defer { lock.unlock() }
        guard cadence.count >= 30 else { return nil }
        func stat(_ v: [Double]) -> (Double, Double) {
            let d = zip(v.dropFirst(), v).map { $0 - $1 }
            let med = d.sorted()[d.count / 2]
            let dev = d.map { abs($0 - med) }.sorted()
            return (med / 1000, dev[dev.count * 9 / 10] / 1000)
        }
        return [stat(cadence.map(\.capture)), stat(cadence.map(\.arrival)), stat(cadence.map(\.glass))]
    }

    func presented(frame: UInt32, atUs: Double) {
        lock.lock(); defer { lock.unlock() }
        guard var p = pendingPresent.removeValue(forKey: frame) else { return }
        cadence.append((p.captureUs, p.arrivalUs, atUs))
        if cadence.count > 240 { cadence.removeFirst(cadence.count - 240) }
        p.timing.display = max(0, atUs - p.decodedUs)
        p.timing.shown = p.timing.synced ? atUs - p.captureUs : .nan
        timings.append(p.timing)
        if timings.count > 120 { timings.removeFirst(timings.count - 120) }
    }

    /// (p10, p90) of the display stage, to tell vsync latching from immediate.
    func displaySpread() -> (Double, Double)? {
        lock.lock(); defer { lock.unlock() }
        let v = timings.map(\.display).sorted()
        guard v.count >= 10 else { return nil }
        return (v[v.count / 10], v[v.count * 9 / 10])
    }

    /// Medians over the last 120 presented frames, plus fps and Mbps over 1s.
    func snapshot(nowUs: Double) -> (FrameTiming?, Double, Double) {
        lock.lock(); defer { lock.unlock() }
        arrivals.removeAll { nowUs - $0.t > 1_000_000 }
        let fps = Double(arrivals.count)
        let mbps = Double(arrivals.reduce(0) { $0 + $1.bytes }) * 8 / 1e6
        guard !timings.isEmpty else { return (nil, fps, mbps) }
        func med(_ k: KeyPath<FrameTiming, Double>) -> Double {
            let v = timings.map { $0[keyPath: k] }.filter { !$0.isNaN }.sorted()
            return v.isEmpty ? .nan : v[v.count / 2]
        }
        let t = FrameTiming(capture: med(\.capture), encode: med(\.encode), network: med(\.network),
                            decode: med(\.decode), display: med(\.display),
                            shown: med(\.shown), synced: timings.last!.synced)
        return (t, fps, mbps)
    }
}

/// What the menu bar shows about the session.
enum SessionState {
    case connecting(String)
    case streaming(String, NeutrinoConfig)
    case ended(String)
    /// Ended too, for want of the right password.
    case locked(String, wrong: Bool)
}

/// One session: its window, the client core, decoder, renderer, input
/// capture and clipboard sync. Stream settings changed mid-session apply in
/// place: same connection, and the picture just changes.
final class StreamController: NSObject, NSWindowDelegate {
    /// As typed (`host` or `host:port`): the window title and settings key.
    let name: String
    private let host: String
    private let port: UInt16
    private let password: String?
    private var config: NeutrinoConfig
    private let settings = Settings.shared
    private var client: OpaquePointer?
    private var window: NSWindow!
    private var view: StreamView!
    private var decoder = Decoder()
    private var stats = StatsRing()
    private var timer: Timer?
    /// Releases input when macOS switches desktops (a swipe that got
    /// through, Mission Control, an app on another space).
    private var spaceObserver: Any?
    /// The stream window is key (main thread writes, video thread reads).
    private var windowKey = false
    private(set) var streamConfig: NeutrinoConfig?
    private var ended = false
    private var capture: InputCapture?
    private var audio: AudioOutput?
    private var audioNote: String?
    private var captureNote: String?
    private var microphone: Microphone?
    private var camera: Camera?
    private var gamepads: Gamepads?
    private var awdl: AWDL?
    /// An app on the host is using them.
    private var micWanted = false, cameraWanted = false
    /// What the host last said it can't do, and how long it stays up.
    private var notice: (text: String, until: Date)?
    private lazy var clipboard = ClipboardSync { [weak self] in self?.sendClipboard($0) }
    /// neutrino_now_us − CACurrentMediaTime: both are mach_absolute_time.
    private let machToClientUs = Double(neutrino_now_us()) - CACurrentMediaTime() * 1e6
    var onState: ((SessionState) -> Void)?
    var logToStdout = false
    private var logTick = 0

    init(name: String, address: HostAddress, password: String?, config: NeutrinoConfig) {
        self.name = name
        host = address.host
        port = address.port
        self.password = password
        self.config = config
    }

    func start() {
        let screen = NSScreen.main ?? NSScreen.screens[0]
        view = StreamView(frame: NSRect(origin: .zero, size: screen.visibleFrame.size))
        // While input is captured the event tap takes every key, so these
        // only ever see keys when it's released.
        view.onKey = { [weak self] e in
            if e.keyCode == 53 { self?.stop(); return true }  // Esc
            return false
        }
        view.onClick = { [weak self] in self?.startCapture() }
        window = NSWindow(contentRect: screen.visibleFrame, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        window.setFrame(screen.visibleFrame, display: false)
        window.contentView = view
        window.delegate = self
        window.isReleasedWhenClosed = false
        window.backgroundColor = .black
        window.collectionBehavior = [.fullScreenPrimary]
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(view)
        if settings.fullScreen { window.toggleFullScreen(nil) }
        view.renderer.startPresenting(in: view)
        updateTitle()
        connect()
        timer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in self?.refreshOverlay() }
        spaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.releaseCapture() }
    }

    /// Applies new stream settings in place (no reconnect): the last frame
    /// stays up until the new stream's first.
    func reconfigure(_ config: NeutrinoConfig) {
        guard !ended, let client else { return }
        self.config = config
        neutrino_reconfigure(client, config)
    }

    func stop(_ end: SessionState = .ended("Disconnected.")) {
        guard !ended else { return }
        ended = true
        timer?.invalidate()
        if let o = spaceObserver { NSWorkspace.shared.notificationCenter.removeObserver(o) }
        spaceObserver = nil
        disconnectClient()
        view?.renderer.stopPresenting()
        window?.delegate = nil
        window?.close()
        onState?(end)
    }

    /// Shows the session window in front.
    func focus() { window?.makeKeyAndOrderFront(nil) }

    var isFullScreen: Bool { window?.styleMask.contains(.fullScreen) ?? false }

    func setFullScreen(_ on: Bool) {
        if let window, on != isFullScreen { window.toggleFullScreen(nil) }
    }

    func refreshOverlay() {
        guard let client else { return }
        var s = NeutrinoStats()
        neutrino_get_stats(client, &s)
        let (t, fps, mbps) = stats.snapshot(nowUs: Double(neutrino_now_us()))
        func ms(_ v: Double?) -> String {
            guard let v, !v.isNaN else { return "  —  " }
            return String(format: "%5.1f", v / 1000)
        }
        // From an input here to its result on this screen.
        let total = s.picture_us < 0 ? nil : t.map { Double(s.picture_us) + $0.shown }
        updateTitle(latency: total, fps: fps)
        let mode: Settings.Stats = logToStdout ? .full : settings.stats
        var lines: [String] = []
        if mode == .compact {
            lines.append("\(ms(total).trimmingCharacters(in: .whitespaces)) ms · \(Int(fps)) fps")
        } else if mode == .full {
            let rtt = s.rtt_us >= 0 ? String(format: "%.1fms", Double(s.rtt_us) / 1000) : "—"
            lines.append("\(ms(total).trimmingCharacters(in: .whitespaces))ms · \(Int(fps)) fps · \(String(format: "%.1f", mbps)) Mbps · rtt \(rtt)")
            let input = s.input_us >= 0 ? Double(s.input_us) : nil
            let react = input.map { max(0, Double(s.picture_us) - $0) }
            lines.append("input   \(ms(input))  react  \(ms(react))")
            lines.append("capture \(ms(t?.capture))  encode \(ms(t?.encode))  network \(ms(t?.network))")
            lines.append("decode  \(ms(t?.decode))  display \(ms(t?.display))  total   \(ms(total))")
            lines.append("\(s.input_messages) input messages · audio buffer \(s.sound_ms)ms")
            var info = "resent \(s.resent) · dup \(s.duplicates) · skipped \(s.frames_skipped) · resets \(s.decoder_resets)"
            if let c = streamConfig { info += " · \(c.width)×\(c.height)@\(c.refresh_hz)" }
            if decoder.lastError != noErr { info += " · decode err \(decoder.lastError)" }
            lines.append(info)
            var smooth = "smoothness:"
            if let (lo, hi) = stats.displaySpread() {
                smooth += String(format: " display p10 %.1f p90 %.1f ms", lo / 1000, hi / 1000)
            }
            if let (p99, worst) = stats.jitter() {
                smooth += String(format: " · delivery jitter p99 %.1f max %.1f ms", p99 / 1000, worst / 1000)
            }
            lines.append(smooth)
            if let sp = stats.spacing() {
                let names = ["host", "arrival", "glass"]
                lines.append("cadence (interval, p90 off): " + zip(names, sp).map {
                    String(format: "%@ %.1f±%.1f", $0, $1.median, $1.p90)
                }.joined(separator: " · ") + " ms")
            }
        }
        if mode != .off, let note = captureNote ?? (capture?.active == true ? nil : "Click to control the host") {
            lines.append(note)
        }
        if mode != .off, let audioNote { lines.append(audioNote) }
        if let notice, notice.until > Date() { lines.append(notice.text) }
        view.renderer.setOverlay(lines: lines)
        logTick += 1
        if logToStdout && logTick % 4 == 0 {
            print(lines.joined(separator: "\n") + "\n")
            fflush(stdout)
        }
    }

    // MARK: window

    func windowWillClose(_ notification: Notification) { stop() }
    func windowDidResignKey(_ notification: Notification) {
        windowKey = false
        releaseCapture()
    }
    func windowDidBecomeKey(_ notification: Notification) { windowKey = true }

    func setVolume(_ v: Float) { audio?.setVolume(v) }
    func updateBuffers() {
        guard let client else { return }
        neutrino_set_buffers(client, UInt16(settings.clientVideoBuffer), UInt16(settings.clientAudioBuffer),
                             UInt16(settings.hostVideoBuffer), UInt16(settings.hostAudioBuffer))
    }
    func updatePointer() {
        if let client { neutrino_set_local_pointer(client, settings.localCursor ? 1 : 0) }
    }
    func windowDidEnterFullScreen(_ notification: Notification) { settings.fullScreen = true }
    func windowDidExitFullScreen(_ notification: Notification) { settings.fullScreen = false }

    // MARK: connection

    private func connect() {
        onState?(.connecting(name))
        view.renderer.setOverlay(lines: ["Connecting to \(name)…"])
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        let callbacks = NeutrinoCallbacks(frame: { ctx, frame in
            guard let ctx, let frame else { return 0 }
            return Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue().onFrame(frame.pointee) ? 1 : 0
        }, event: { ctx, kind, cfg, msg in
            guard let ctx else { return }
            let me = Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue()
            let text = msg.map { String(cString: $0) } ?? ""
            let c = cfg?.pointee
            DispatchQueue.main.async { me.onEvent(kind: kind, config: c, message: text) }
        }, clipboard: { ctx, text, len in
            guard let ctx, let text else { return }
            let me = Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue()
            me.receivedClipboard(.text(String(decoding: UnsafeBufferPointer(start: text, count: len), as: UTF8.self)))
        }, clipboard_image: { ctx, png, len in
            guard let ctx, let png else { return }
            Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue()
                .receivedClipboard(.image(Data(bytes: png, count: len)))
        }, clipboard_files: { ctx, paths, count in
            guard let ctx, let paths else { return }
            Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue()
                .receivedClipboard(.files((0..<count).compactMap { paths[$0].map { URL(fileURLWithPath: String(cString: $0)) } }))
        }, rumble: { ctx, index, strong, weak in
            guard let ctx else { return }
            let me = Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue()
            DispatchQueue.main.async { me.gamepads?.rumble(Int(index), strong: strong, weak: weak) }
        }, pointer_shape: { ctx, bgra, width, height, hotX, hotY in
            guard let ctx, let bgra else { return }
            Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue().view.pointer
                .setShape(bgra, width: Int(width), height: Int(height), hotX: Int(hotX), hotY: Int(hotY))
        }, pointer: { ctx, x, y, visible in
            guard let ctx else { return }
            Unmanaged<StreamController>.fromOpaque(ctx).takeUnretainedValue().view.pointer
                .move(to: x, y, visible: visible != 0)
        }, ctx: ctx)
        client = host.withCString { neutrino_connect($0, port, password, config, ClipboardSync.folder, callbacks) }
        updateBuffers()
        updatePointer()
    }

    /// Sends the microphone and camera exactly while the host takes them and
    /// an app there uses them.
    private func updateDevices() {
        guard let client, let c = streamConfig else { return }
        let sendMic = c.mic != 0 && micWanted, sendCamera = c.camera != 0 && cameraWanted
        if sendMic, microphone == nil { microphone = Microphone(client: client) }
        if !sendMic { stopMicrophone() }
        if sendCamera, camera == nil { camera = Camera(client: client) }
        if !sendCamera { stopCamera() }
    }

    /// AWDL is off while connected, if that's switched on.
    func updateAWDL() {
        if client == nil || streamConfig == nil || !settings.awdlOff { awdl = nil } else if awdl == nil { awdl = AWDL() }
    }

    private func stopMicrophone() {
        microphone?.stop()
        microphone = nil
    }

    private func stopCamera() {
        camera?.stop()
        camera = nil
    }

    private func disconnectClient() {
        audio?.stop()
        audio = nil
        stopMicrophone()
        stopCamera()
        gamepads?.stop()
        gamepads = nil
        awdl = nil
        clipboard.stop()
        capture?.stop()
        capture = nil
        if let c = client { neutrino_disconnect(c) }
        client = nil
    }

    private func sendClipboard(_ content: ClipboardSync.Content) {
        guard let client else { return }
        switch content {
        case var .text(text):
            text.withUTF8 { neutrino_set_clipboard(client, $0.baseAddress, $0.count) }
        case let .image(png):
            png.withUnsafeBytes { neutrino_set_clipboard_image(client, $0.bindMemory(to: UInt8.self).baseAddress, $0.count) }
        case let .files(urls):
            let paths = urls.map { strdup($0.path) }
            defer { paths.forEach { free($0) } }
            let files = paths.map { NeutrinoFile(path: $0, name: nil, fd: -1) }
            neutrino_set_clipboard_files(client, files, files.count)
        }
    }

    private func receivedClipboard(_ content: ClipboardSync.Content) {
        DispatchQueue.main.async { if !self.ended { self.clipboard.received(content) } }
    }

    private func startCapture() {
        guard let capture, !capture.active else { return }
        captureNote = capture.start() ? nil : "Input needs Accessibility permission"
        refreshOverlay()
    }

    private func releaseCapture() {
        capture?.stop()
        refreshOverlay()
    }

    /// "Neutrino – host:port – 12 ms · 240 fps – what the keys do right now".
    private func updateTitle(latency: Double? = nil, fps: Double = 0) {
        let state: String
        if streamConfig == nil {
            state = "Connecting…"
        } else {
            let ms = latency.flatMap { $0.isNaN ? nil : String(format: "%.0f", $0 / 1000) } ?? "—"
            state = "\(ms) ms · \(Int(fps)) fps"
        }
        let keys = capture?.active == true ? ["⌃⌥⇧ releases"] : ["Click to control", "Esc disconnects"]
        window?.title = (["Neutrino", name, state, keys.joined(separator: " · ")]).joined(separator: " – ")
    }

    // MARK: video thread

    /// Decodes `f` and hands it to the renderer; false if it couldn't be decoded.
    private func onFrame(_ f: NeutrinoFrame) -> Bool {
        let cbUs = Double(neutrino_now_us())
        let image = decoder.decode(f)
        let decodedUs = Double(neutrino_now_us())
        guard image != nil else { return false }
        let synced = f.synced != 0
        let nan = Double.nan
        let timing = FrameTiming(
            capture: synced ? Double(f.encode_start_us) - Double(f.capture_us) : nan,
            encode: synced ? Double(f.encode_end_us) - Double(f.encode_start_us) : nan,
            network: synced ? Double(f.rx_us) - Double(f.encode_end_us) : nan,
            decode: decodedUs - cbUs, display: 0, shown: 0, synced: synced)
        if synced { stats.delivered(atUs: Double(f.rx_us), transitUs: Double(f.rx_us) - Double(f.encode_end_us)) }
        let id = f.frame_id
        stats.decoded(frame: id, timing: timing, decodedUs: decodedUs, captureUs: Double(f.capture_us),
                      arrivalUs: Double(f.rx_us), bytes: f.len, nowUs: decodedUs)
        let offset = machToClientUs
        let ring = stats
        // VSync off only while this window is in front: an unsynced layer
        // in the background turns sync off for every other app too.
        view.renderer.setVSync(Settings.shared.vsync || !windowKey)
        view.renderer.present(image!) { t in
            // 0 means the drawable never reached the screen (replaced or
            // the window wasn't visible): nothing to measure.
            if t > 0 { ring.presented(frame: id, atUs: t * 1e6 + offset) }
        }
        return true
    }

    // MARK: main thread

    private func onEvent(kind: Int32, config: NeutrinoConfig?, message: String) {
        guard !ended else { return }
        switch Int(kind) {
        case Int(NEUTRINO_CONNECTED):
            guard let c = config, let client else { return }
            streamConfig = c
            view.pointer.setPicture(CGSize(width: Int(c.width), height: Int(c.height)))
            if self.config.width == 0 { settings.setHostSize((Int(c.width), Int(c.height)), for: name) }
            let cap = InputCapture(client: client)
            cap.onRelease = { [weak self] in self?.releaseCapture() }
            capture = cap
            clipboard.start()
            do {
                audio = try AudioOutput(client: client)
                audio?.setVolume(settings.volume)
            } catch {
                audioNote = "No audio: \(error.localizedDescription)"
            }
            updateDevices()
            gamepads = Gamepads(client: client)
            updateAWDL()
            onState?(.streaming(name, c))
            refreshOverlay()
        case Int(NEUTRINO_RECONFIGURED):
            guard let c = config else { return }
            streamConfig = c
            view.pointer.setPicture(CGSize(width: Int(c.width), height: Int(c.height)))
            if self.config.width == 0 { settings.setHostSize((Int(c.width), Int(c.height)), for: name) }
            updateDevices()
            onState?(.streaming(name, c))
        case Int(NEUTRINO_NOTICE):
            notice = (message, Date() + 10)
            refreshOverlay()
        case Int(NEUTRINO_MIC_WANTED), Int(NEUTRINO_MIC_UNWANTED):
            micWanted = Int(kind) == Int(NEUTRINO_MIC_WANTED)
            updateDevices()
        case Int(NEUTRINO_CAMERA_WANTED), Int(NEUTRINO_CAMERA_UNWANTED):
            cameraWanted = Int(kind) == Int(NEUTRINO_CAMERA_WANTED)
            updateDevices()
        case Int(NEUTRINO_DISCONNECTED):
            stop()
        case Int(NEUTRINO_PASSWORD_NEEDED), Int(NEUTRINO_PASSWORD_WRONG):
            stop(.locked(message, wrong: Int(kind) == Int(NEUTRINO_PASSWORD_WRONG)))
        default:
            stop(.ended(message))
        }
    }
}
