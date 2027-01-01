import AVFoundation
import AppKit

/// What the menu bar panel controls, kept in UserDefaults. Observers are
/// told after every change, whoever made it (the panel, the View menu, or
/// the session window entering or leaving full screen).
final class Settings {
    static let shared = Settings()

    enum Resolution: Equatable {
        /// The host's own screen size (sent as 0×0; the host fills it in).
        case host
        /// This Mac's screen, in pixels.
        case mac
        case fixed(Int, Int)
    }

    enum Stats: Int { case off, compact, full }

    static let frameRates = [24, 30, 45, 60, 75, 90, 100, 120, 144, 165, 180, 240, 360]

    /// Max bitrate choices, as sent: 0 is Dynamic, 65535 Unlimited,
    /// anything else Mbps.
    static let dynamicBitrate = 0
    static let unlimitedBitrate = 65535
    static let bitrates = [dynamicBitrate, 1, 2, 3, 5, 8, 10, 15, 20, 30, 50, 75, 100, 150, 200, 300, 500, 750, 1000,
                           unlimitedBitrate]

    static func describeBitrate(_ v: Int) -> String {
        switch v {
        case dynamicBitrate: return "Dynamic"
        case unlimitedBitrate: return "Unlimited"
        case 1000...: return "\(v / 1000) Gbps"
        default: return "\(v) Mbps"
        }
    }

    /// How long each side holds what the other sends, in ms. 0 shows video as it
    /// comes and holds audio for as long as it lately needed.
    static let clientVideoBuffers = [0, 10, 20, 30, 50]
    static let clientAudioBuffers = [0, 30, 60, 100, 200]
    static let hostVideoBuffers = [0, 30, 60, 100, 200]
    static let hostAudioBuffers = [0, 30, 60, 100, 200]

    /// Common sizes, grouped by aspect ratio (one menu section each).
    static let resolutions: [[(Int, Int)]] = [
        [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440), (3200, 1800), (3840, 2160)],
        [(1280, 800), (1440, 900), (1680, 1050), (1920, 1200), (2560, 1600), (2880, 1800)],
        [(2560, 1080), (3440, 1440), (3840, 1600)],
        [(3840, 1080), (5120, 1440)],
        [(1024, 768), (1600, 1200)],
    ]

    private let d = UserDefaults.standard

    init() {
        guard d.stringArray(forKey: "savedHosts") == nil else { return }
        // The hosts known from before there was a list.
        let sized = d.dictionaryRepresentation().keys.filter { $0.hasPrefix("hostSize.") }.map { String($0.dropFirst(9)) }
        d.set((host.isEmpty ? [] : [host]) + sized.sorted().filter { $0 != host }, forKey: "savedHosts")
    }
    private var observers: [() -> Void] = []

    func observe(_ f: @escaping () -> Void) { observers.append(f) }
    private func changed() { observers.forEach { $0() } }

    var host: String {
        get { d.string(forKey: "host") ?? "" }
        set { d.set(newValue, forKey: "host"); changed() }
    }

    var resolution: Resolution {
        get {
            switch d.string(forKey: "resolution") ?? "host" {
            case "mac": return .mac
            case let s:
                let p = s.split(separator: "x").compactMap { Int($0) }
                return p.count == 2 ? .fixed(p[0], p[1]) : .host
            }
        }
        set {
            let s: String
            switch newValue {
            case .host: s = "host"
            case .mac: s = "mac"
            case let .fixed(w, h): s = "\(w)x\(h)"
            }
            d.set(s, forKey: "resolution"); changed()
        }
    }

    var fps: Int {
        get { Settings.frameRates.contains(d.integer(forKey: "fps")) ? d.integer(forKey: "fps") : 240 }
        set { d.set(newValue, forKey: "fps"); changed() }
    }

    var maxBitrate: Int {
        get { Settings.bitrates.contains(d.integer(forKey: "maxBitrate")) ? d.integer(forKey: "maxBitrate") : Settings.dynamicBitrate }
        set { d.set(newValue, forKey: "maxBitrate"); changed() }
    }

    var minimizeOnDisconnect: Bool {
        get { d.bool(forKey: "minimizeOnDisconnect") }
        set { d.set(newValue, forKey: "minimizeOnDisconnect"); changed() }
    }

    /// The stream's audio level here, 0...1, apart from the system volume.
    var volume: Float {
        get { d.object(forKey: "volume") as? Float ?? 1 }
        set { d.set(newValue, forKey: "volume"); changed() }
    }

    var clientVideoBuffer: Int {
        get { buffer("clientVideoBuffer", Settings.clientVideoBuffers) }
        set { d.set(newValue, forKey: "clientVideoBuffer"); changed() }
    }

    var clientAudioBuffer: Int {
        get { buffer("clientAudioBuffer", Settings.clientAudioBuffers) }
        set { d.set(newValue, forKey: "clientAudioBuffer"); changed() }
    }

    var hostVideoBuffer: Int {
        get { buffer("hostVideoBuffer", Settings.hostVideoBuffers) }
        set { d.set(newValue, forKey: "hostVideoBuffer"); changed() }
    }

    var hostAudioBuffer: Int {
        get { buffer("hostAudioBuffer", Settings.hostAudioBuffers) }
        set { d.set(newValue, forKey: "hostAudioBuffer"); changed() }
    }

    private func buffer(_ key: String, _ stops: [Int]) -> Int {
        stops.contains(d.integer(forKey: key)) ? d.integer(forKey: key) : 0
    }

    var hideScreen: Bool {
        get { d.object(forKey: "hideScreen") as? Bool ?? true }
        set { d.set(newValue, forKey: "hideScreen"); changed() }
    }

    var muteHost: Bool {
        get { d.object(forKey: "muteHost") as? Bool ?? true }
        set { d.set(newValue, forKey: "muteHost"); changed() }
    }

    /// Let the host use this Mac's microphone and camera (off without macOS's
    /// permission for them).
    var mic: Bool {
        get { d.bool(forKey: "mic") && Permissions.has(.audio) }
        set { d.set(newValue, forKey: "mic"); changed() }
    }

    var camera: Bool {
        get { d.bool(forKey: "camera") && Permissions.has(.video) }
        set { d.set(newValue, forKey: "camera"); changed() }
    }

    /// Keep AWDL off during a session (needs its helper installed).
    var awdlOff: Bool {
        get { d.bool(forKey: "awdlOff") && AWDL.installed }
        set { d.set(newValue, forKey: "awdlOff"); changed() }
    }

    /// Present on the display's refresh (no tearing) or the moment a frame
    /// is decoded (tearing allowed).
    var vsync: Bool {
        get { d.object(forKey: "vsync") as? Bool ?? true }
        set { d.set(newValue, forKey: "vsync"); changed() }
    }

    /// Draw the host's pointer here, ahead of the picture.
    var localCursor: Bool {
        get { d.bool(forKey: "localCursor") }
        set { d.set(newValue, forKey: "localCursor"); changed() }
    }

    var fullScreen: Bool {
        get { d.bool(forKey: "fullScreen") }
        set { if newValue != fullScreen { d.set(newValue, forKey: "fullScreen"); changed() } }
    }

    var stats: Stats {
        get { Stats(rawValue: d.object(forKey: "stats") as? Int ?? 1) ?? .compact }
        set { d.set(newValue.rawValue, forKey: "stats"); changed() }
    }

    /// Every host Connect was pressed for, the latest first.
    var savedHosts: [String] { d.stringArray(forKey: "savedHosts") ?? [] }

    func saveHost(_ host: String) {
        guard savedHosts.first != host else { return }
        d.set([host] + savedHosts.filter { $0 != host }, forKey: "savedHosts"); changed()
    }

    func removeHost(_ host: String) {
        d.set(savedHosts.filter { $0 != host }, forKey: "savedHosts")
        d.removeObject(forKey: "hostSize.\(host)")
        if let a = HostAddress(host) { Passwords.remove(for: a) }
        changed()
    }

    /// The host's own screen size, as last reported by that host.
    func hostSize(for host: String) -> (Int, Int)? {
        let p = (d.string(forKey: "hostSize.\(host)") ?? "").split(separator: "x").compactMap { Int($0) }
        return p.count == 2 ? (p[0], p[1]) : nil
    }

    func setHostSize(_ size: (Int, Int), for host: String) {
        d.set("\(size.0)x\(size.1)", forKey: "hostSize.\(host)"); changed()
    }

    /// This Mac's main screen in pixels (what a "native" stream would be).
    static var macSize: (Int, Int) {
        let screen = NSScreen.main ?? NSScreen.screens[0]
        let px = screen.convertRectToBacking(screen.frame).size
        return (Int(px.width) & ~1, Int(px.height) & ~1)
    }

    /// The `HELLO` stream config for these settings.
    func streamConfig() -> NeutrinoConfig {
        let (w, h): (Int, Int)
        switch resolution {
        case .host: (w, h) = (0, 0)
        case .mac: (w, h) = Settings.macSize
        case let .fixed(fw, fh): (w, h) = (fw, fh)
        }
        return NeutrinoConfig(width: UInt16(w), height: UInt16(h), refresh_hz: UInt16(fps),
                              hide_screen: hideScreen ? 1 : 0,
                              mute_host: muteHost ? 1 : 0,
                              max_mbps: UInt16(maxBitrate),
                              minimize_all: minimizeOnDisconnect ? 1 : 0,
                              mic: mic ? 1 : 0,
                              camera: camera ? 1 : 0)
    }
}

/// "1920×1080 (16:9)". Well-known ratios are named when within 3% (2560×1080
/// is sold as 21:9), anything else is reduced exactly.
func describe(_ w: Int, _ h: Int) -> String {
    "\(w)×\(h) (\(aspect(w, h)))"
}

func aspect(_ w: Int, _ h: Int) -> String {
    let named = [(4, 3), (3, 2), (16, 10), (16, 9), (21, 9), (32, 9)]
    let r = Double(w) / Double(h)
    if let (a, b) = named.min(by: { abs(Double($0.0) / Double($0.1) - r) < abs(Double($1.0) / Double($1.1) - r) }),
       abs(Double(a) / Double(b) - r) / r < 0.03 {
        return "\(a):\(b)"
    }
    func gcd(_ a: Int, _ b: Int) -> Int { b == 0 ? a : gcd(b, a % b) }
    let g = gcd(w, h)
    return "\(w / g):\(h / g)"
}
