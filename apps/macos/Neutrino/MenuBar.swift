import AppKit

/// The menu bar item and its panel: the whole app UI outside a session.
/// The panel edits `Settings`; the app delegate applies them to a running
/// session, so every control works before and during a session alike.
final class MenuBar: NSObject, NSPopoverDelegate {
    private let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private let popover = NSPopover()
    private let panel = Panel()
    private let mark = MenuBarMark()
    /// Closes the panel on a click in another app. A transient popover only
    /// closes itself when this app was active, which a menu bar app often
    /// isn't by the time the user clicks away.
    private var outsideClicks: Any?
    /// Closes the panel when one of this app's windows (the stream) takes
    /// focus: a transient popover misses that.
    private var otherKey: Any?

    var onConnect: (() -> Void)? {
        get { panel.onConnect }
        set { panel.onConnect = newValue }
    }

    override init() {
        super.init()
        popover.contentViewController = panel
        popover.behavior = .transient
        popover.delegate = self
        item.button?.target = self
        item.button?.action = #selector(toggle)
        item.button?.toolTip = "Neutrino"
        if let button = item.button {
            button.wantsLayer = true
            button.layer?.addSublayer(mark.layer)
            // Buttons are flipped (y down); the mark is drawn y up.
            mark.place(in: button.bounds, flipped: button.isFlipped)
        }
    }

    func show() {
        guard let button = item.button, !popover.isShown else { return }
        NSApp.activate(ignoringOtherApps: true)
        Updates.shared.check()
        panel.reload()
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        popover.contentViewController?.view.window?.makeKey()
        panel.focusPassword()
        // Only a titled window (the stream): the popover's own window and the
        // status item's become key as the panel opens.
        otherKey = NotificationCenter.default.addObserver(forName: NSWindow.didBecomeKeyNotification, object: nil,
                                                          queue: .main) { [weak self] n in
            if let w = n.object as? NSWindow, w.styleMask.contains(.titled) { self?.close() }
        }
        outsideClicks = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]) {
            [weak self] _ in self?.close()
        }
    }

    func popoverDidClose(_ notification: Notification) {
        if let m = outsideClicks { NSEvent.removeMonitor(m) }
        outsideClicks = nil
        if let o = otherKey { NotificationCenter.default.removeObserver(o) }
        otherKey = nil
    }

    func close() { popover.performClose(nil) }

    func setState(_ s: SessionState) {
        panel.state = s
        if case .streaming = s { mark.setLive(true) } else { mark.setLive(false) }
        panel.reload()
        panel.focusPassword()
    }

    func reload() { panel.reload() }

    /// What's in the password field, if it's asked for and not empty.
    var typedPassword: String? { panel.typedPassword }

    /// Shows a message in the panel without a session change.
    func note(_ text: String) {
        panel.state = .ended(text)
        panel.reload()
        show()
    }

    @objc private func toggle() {
        popover.isShown ? close() : show()
    }
}

/// The menu bar mark: the app icon in miniature. Its still layers (the
/// tile and display under the track, the glass over it) are drawn by
/// tools/icon/main.swift; the track and the neutrino are live layers with
/// the same geometry. Idle, it rests on the icon's pose. Connected, the
/// neutrino zips through the display again and again at constant speed,
/// its streak the length of the track, so the resting pose is one frame of
/// that motion (head at the end, tail just leaving the start): the motion
/// starts from it and, on disconnect, the next pass stops on it. No cuts.
/// Core Animation runs it in the window server: no per-frame work here.
final class MenuBarMark {
    let layer = CALayer()
    private let back = CAShapeLayer()
    private let front = CAShapeLayer()
    private let head = CAShapeLayer()
    private var liveSince: CFTimeInterval?
    private var settle = 0

    private static let canvas: CGFloat = 18
    private static let start = CGPoint(x: 0.06, y: 0.14)
    private static let pierce = CGPoint(x: 0.46, y: 0.50)
    private static let end = CGPoint(x: 0.82, y: 0.824)
    private static let amber = CGColor(red: 1, green: 0.55, blue: 0.12, alpha: 1)
    /// One pass: the head crosses the track in a third of it, then the
    /// streak runs off and there's a gap before the next.
    private static let period: CFTimeInterval = 1.1
    private static let span: CGFloat = 3

    /// Unit scene → points, as the generator scales it into the 16pt tile.
    private static func p(_ u: CGPoint) -> CGPoint {
        let tile = canvas * 16 / 18
        return CGPoint(x: canvas / 2 + (u.x - 0.5) * 0.95 * tile, y: canvas / 2 + (u.y - 0.5) * 0.95 * tile)
    }

    private static func along(_ u: CGFloat) -> CGPoint {
        p(CGPoint(x: start.x + (end.x - start.x) * u, y: start.y + (end.y - start.y) * u))
    }

    private static func line(_ a: CGPoint, _ b: CGPoint) -> CGPath {
        let path = CGMutablePath()
        path.move(to: p(a))
        path.addLine(to: p(b))
        return path
    }

    init() {
        let scale = NSScreen.main?.backingScaleFactor ?? 2
        let scene = CALayer()
        scene.bounds = CGRect(x: 0, y: 0, width: Self.canvas, height: Self.canvas)
        // The neutrino comes from and leaves past the tile's edge.
        let clip = CAShapeLayer()
        let inset = Self.canvas / 18
        let tile = scene.bounds.insetBy(dx: inset, dy: inset)
        clip.path = CGPath(roundedRect: tile, cornerWidth: tile.width * 0.2237, cornerHeight: tile.width * 0.2237, transform: nil)
        scene.mask = clip

        func image(_ name: String, z: CGFloat) -> CALayer {
            let l = CALayer()
            l.frame = scene.bounds
            l.contents = NSImage(named: name)?.layerContents(forContentsScale: scale)
            l.contentsScale = scale
            l.zPosition = z
            return l
        }
        back.path = Self.line(Self.start, Self.pierce)
        back.strokeColor = Self.amber.copy(alpha: 0.8)
        back.lineWidth = 0.9
        back.zPosition = 1
        front.path = Self.line(Self.pierce, Self.end)
        front.strokeColor = Self.amber
        front.lineWidth = 1.6
        front.zPosition = 3
        let r: CGFloat = 1.6
        head.bounds = CGRect(x: 0, y: 0, width: 2 * r, height: 2 * r)
        head.path = CGPath(ellipseIn: head.bounds, transform: nil)
        head.fillColor = CGColor(red: 1, green: 0.95, blue: 0.85, alpha: 1)
        head.shadowColor = Self.amber
        head.shadowRadius = 1.6
        head.shadowOpacity = 1
        head.shadowOffset = .zero
        head.position = Self.p(Self.end)
        head.zPosition = 4
        for l in [image("MarkBase", z: 0), back, image("MarkGlass", z: 2), front, head] {
            l.contentsScale = scale
            if let shape = l as? CAShapeLayer, shape !== head {
                shape.lineCap = .round
                shape.fillColor = nil
            }
            scene.addSublayer(l)
        }
        layer.addSublayer(scene)
        layer.contentsScale = scale
    }

    /// Centres the mark, y up whatever the host view's flipping.
    func place(in bounds: CGRect, flipped: Bool) {
        layer.frame = bounds
        layer.isGeometryFlipped = flipped
        layer.sublayers?.first?.position = CGPoint(x: bounds.midX, y: bounds.midY)
    }

    func setLive(_ live: Bool) {
        settle += 1
        if live {
            if liveSince == nil { start() }
            return
        }
        guard let since = liveSince else { return }
        // The pose comes round once per period: stop on the next one.
        let elapsed = CACurrentMediaTime() - since
        let wait = Self.period - elapsed.truncatingRemainder(dividingBy: Self.period)
        let token = settle
        DispatchQueue.main.asyncAfter(deadline: .now() + wait) { [weak self] in
            guard let self, self.settle == token else { return }
            for l in [self.back, self.front, self.head] { l.removeAllAnimations() }
            self.liveSince = nil
        }
    }

    /// Keyframes over one period, starting on the resting pose (x = 1): x
    /// is where the head is along the track (0 start, 1 end); the streak's
    /// tail is at x − 1.
    private func start() {
        let n = 120
        let up = hypot(Self.pierce.x - Self.start.x, Self.pierce.y - Self.start.y)
            / hypot(Self.end.x - Self.start.x, Self.end.y - Self.start.y)
        func clamp(_ v: CGFloat) -> CGFloat { min(max(v, 0), 1) }
        var bs: [CGFloat] = [], be: [CGFloat] = [], fs: [CGFloat] = [], fe: [CGFloat] = []
        var pos: [NSValue] = [], size: [CGFloat] = [], z: [CGFloat] = [], alpha: [CGFloat] = []
        for i in 0...n {
            // Starts at the pose; each pass enters from beyond the tile's
            // edge (x < 0) and wraps after `span`.
            let x = (1.4 + Self.span * CGFloat(i) / CGFloat(n)).truncatingRemainder(dividingBy: Self.span) - 0.4
            let tail = x - 1
            bs.append(clamp(tail / up)); be.append(clamp(x / up))
            fs.append(clamp((tail - up) / (1 - up))); fe.append(clamp((x - up) / (1 - up)))
            // Off the track the head flies on past the tile's edge (clipped).
            let u = min(max(x, -0.3), 1.4)
            pos.append(NSValue(point: Self.along(u)))
            size.append(0.55 + 0.45 * clamp(u))
            z.append(x < up ? 1.5 : 4)  // behind the glass, then in front of it
            // Hidden while off the track, so the jump back is never seen.
            alpha.append(x < -0.25 || x > 1.35 ? 0 : 1)
        }
        func run(_ l: CALayer, _ anims: [(String, [Any])]) {
            let g = CAAnimationGroup()
            g.animations = anims.map { key, values in
                let a = CAKeyframeAnimation(keyPath: key)
                a.values = values
                if key == "zPosition" { a.calculationMode = .discrete }
                return a
            }
            g.duration = Self.period
            g.repeatCount = .infinity
            l.add(g, forKey: "pass")
        }
        liveSince = CACurrentMediaTime()
        run(back, [("strokeStart", bs), ("strokeEnd", be)])
        run(front, [("strokeStart", fs), ("strokeEnd", fe)])
        run(head, [("position", pos), ("transform.scale", size), ("zPosition", z), ("opacity", alpha)])
    }
}

/// A slider that stops at a few values, each written under its mark.
final class StopSlider: NSView {
    private let slider = NSSlider()
    private let labels: [NSTextField]
    private let stops: [Int]
    private let onChange: (Int) -> Void

    init(stops: [Int], automatic: String, onChange: @escaping (Int) -> Void) {
        (self.stops, self.onChange) = (stops, onChange)
        labels = stops.map { NSTextField(labelWithString: $0 == 0 ? automatic : $0 == stops.last ? "\($0) ms" : "\($0)") }
        super.init(frame: .zero)
        slider.maxValue = Double(stops.count - 1)
        slider.numberOfTickMarks = stops.count
        slider.allowsTickMarkValuesOnly = true
        slider.controlSize = .small
        slider.target = self
        slider.action = #selector(moved)
        slider.translatesAutoresizingMaskIntoConstraints = false
        addSubview(slider)
        for l in labels {
            l.setAccessibilityElement(false)
            addSubview(l)
        }
        NSLayoutConstraint.activate([
            slider.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            slider.leadingAnchor.constraint(equalTo: leadingAnchor),
            slider.trailingAnchor.constraint(equalTo: trailingAnchor),
            heightAnchor.constraint(equalToConstant: 44),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Centred under the marks, the outer two flush with the slider's ends.
    override func layout() {
        super.layout()
        for (i, l) in labels.enumerated() {
            l.sizeToFit()
            let mark = slider.convert(slider.rectOfTickMark(at: i), to: self).midX
            let x = min(max(mark - l.frame.width / 2, 0), bounds.width - l.frame.width)
            l.setFrameOrigin(NSPoint(x: x, y: 5))
        }
    }

    override func setAccessibilityLabel(_ label: String?) { slider.setAccessibilityLabel(label) }

    var value: Int = -1 {
        didSet {
            let at = stops.firstIndex(of: value) ?? 0
            slider.integerValue = at
            slider.setAccessibilityValueDescription(value == 0 ? labels[0].stringValue : "\(value) ms")
            for (i, l) in labels.enumerated() {
                l.font = .monospacedDigitSystemFont(ofSize: 10, weight: i == at ? .semibold : .regular)
                l.textColor = i == at ? .labelColor : .secondaryLabelColor
            }
            needsLayout = true
        }
    }

    /// Dragging within a stop changes nothing.
    @objc private func moved() {
        let new = stops[slider.integerValue]
        guard new != value else { return }
        value = new
        onChange(new)
    }
}

/// A saved host in the field's menu: a click fills it in, its ✕ (shown under
/// the pointer) forgets it.
final class SavedHostRow: NSView {
    private let name = NSTextField(labelWithString: "")
    private let check = NSImageView()
    private let remove = NSButton()
    private let onPick: () -> Void
    private let onRemove: () -> Void

    init(host: String, current: Bool, width: CGFloat, onPick: @escaping () -> Void, onRemove: @escaping () -> Void) {
        (self.onPick, self.onRemove) = (onPick, onRemove)
        super.init(frame: NSRect(x: 0, y: 0, width: width, height: 24))
        autoresizingMask = .width
        name.stringValue = host
        name.font = .menuFont(ofSize: 0)
        name.lineBreakMode = .byTruncatingMiddle
        name.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        check.image = NSImage(systemSymbolName: "checkmark", accessibilityDescription: "Selected")
        check.symbolConfiguration = .init(pointSize: 11, weight: .semibold)
        check.isHidden = !current
        remove.image = NSImage(systemSymbolName: "xmark.circle.fill", accessibilityDescription: "Remove \(host)")
        remove.isBordered = false
        remove.toolTip = "Remove"
        remove.target = self
        remove.action = #selector(removePressed)
        for v in [check, name, remove] {
            v.translatesAutoresizingMaskIntoConstraints = false
            addSubview(v)
            v.centerYAnchor.constraint(equalTo: centerYAnchor).isActive = true
        }
        NSLayoutConstraint.activate([
            check.centerXAnchor.constraint(equalTo: leadingAnchor, constant: 16),
            name.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 26),
            name.trailingAnchor.constraint(lessThanOrEqualTo: remove.leadingAnchor, constant: -8),
            remove.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            remove.widthAnchor.constraint(equalToConstant: 18),
        ])
        highlighted = false
        setAccessibilityElement(true)
        setAccessibilityRole(.menuItem)
        setAccessibilityLabel(host)
        setAccessibilityCustomActions([NSAccessibilityCustomAction(name: "Remove") { onRemove(); return true }])
    }

    required init?(coder: NSCoder) { fatalError() }

    var highlighted = false {
        didSet {
            let ink: NSColor = highlighted ? .selectedMenuItemTextColor : .labelColor
            name.textColor = ink
            check.contentTintColor = ink
            remove.contentTintColor = ink
            remove.isHidden = !highlighted
            needsDisplay = true
        }
    }

    override func draw(_ dirty: NSRect) {
        guard highlighted else { return }
        NSColor.selectedContentBackgroundColor.setFill()
        NSBezierPath(roundedRect: bounds.insetBy(dx: 5, dy: 0), xRadius: 5, yRadius: 5).fill()
    }

    override func mouseUp(with event: NSEvent) { pick() }
    override func accessibilityPerformPress() -> Bool { pick(); return true }

    private func pick() {
        enclosingMenuItem?.menu?.cancelTracking()
        onPick()
    }

    @objc private func removePressed() { onRemove() }
}

/// The panel's content.
final class Panel: NSViewController, NSTextFieldDelegate, NSMenuDelegate {
    static let width: CGFloat = 340
    static let margin: CGFloat = 16
    /// From a section's edge to its rows, and the room a switch takes.
    static let rowInset: CGFloat = 12
    static let switchRoom: CGFloat = 48
    var onConnect: (() -> Void)?
    var state: SessionState = .ended("") {
        didSet {
            switch state {
            case .locked: locked = true
            case .streaming: unlock()
            default: break
            }
        }
    }
    var typedPassword: String? {
        locked && !passwordField.stringValue.isEmpty ? passwordField.stringValue : nil
    }
    private let settings = Settings.shared

    private let status = NSTextField(wrappingLabelWithString: "")
    private let hostField = NSTextField()
    private let savedHosts = NSButton()
    private lazy var hostRow = NSStackView(views: [hostField, savedHosts])
    private let passwordField = NSSecureTextField()
    private var passwordRow: NSView!
    /// The host entered needs a password typed.
    private var locked = false
    private let resolution = NSPopUpButton()
    private let fps = NSPopUpButton()
    private let bitrate = NSPopUpButton()
    private let hide = NSSwitch()
    private let hideNote = NSTextField(wrappingLabelWithString:
        "The host's own screen shows the session too, and the frame rate follows that screen's refresh rate.")
    private let mute = NSSwitch()
    private let mic = NSSwitch()
    private let camera = NSSwitch()
    private let vsync = NSSwitch()
    private let minimize = NSSwitch()
    private let awdl = NSSwitch()
    private let awdlNote = NSTextField(wrappingLabelWithString:
        "Steadier Wi-Fi. AirDrop, AirPlay and Handoff stop working until you disconnect.")
    private let cursor = NSSwitch()
    private let cursorNote = NSTextField(wrappingLabelWithString:
        "The pointer moves instantly, slightly ahead of what it drags or points at.")
    private let volume = NSSlider(value: 1, minValue: 0, maxValue: 1, target: nil, action: nil)
    private lazy var clientVideoBuffer = StopSlider(stops: Settings.clientVideoBuffers, automatic: "Off") { [settings] in
        settings.clientVideoBuffer = $0
    }
    private lazy var clientAudioBuffer = StopSlider(stops: Settings.clientAudioBuffers, automatic: "Dynamic") { [settings] in
        settings.clientAudioBuffer = $0
    }
    private lazy var hostVideoBuffer = StopSlider(stops: Settings.hostVideoBuffers, automatic: "Off") { [settings] in
        settings.hostVideoBuffer = $0
    }
    private lazy var hostAudioBuffer = StopSlider(stops: Settings.hostAudioBuffers, automatic: "Dynamic") { [settings] in
        settings.hostAudioBuffer = $0
    }
    private let buffers = NSButton(title: "Adjust…", target: nil, action: nil)
    private let fullScreen = NSSwitch()
    private let stats = NSSegmentedControl(labels: ["Off", "Compact", "Full"], trackingMode: .selectOne,
                                           target: nil, action: nil)
    private let connect = NSButton(title: "Connect", target: nil, action: nil)
    private let update = NSButton(title: "", target: nil, action: nil)
    private var main: NSStackView!
    private var buffersPage: NSStackView!

    override func loadView() {
        let icon = NSImageView(image: NSApp.applicationIconImage)
        icon.widthAnchor.constraint(equalToConstant: 36).isActive = true
        icon.heightAnchor.constraint(equalToConstant: 36).isActive = true
        let title = NSTextField(labelWithString: "Neutrino")
        title.font = .boldSystemFont(ofSize: 14)
        status.textColor = .secondaryLabelColor
        status.font = .systemFont(ofSize: 12)
        status.preferredMaxLayoutWidth = Panel.width - 2 * Panel.margin - 46
        let heading = NSStackView(views: [title, status])
        heading.orientation = .vertical
        heading.alignment = .leading
        heading.spacing = 1
        let header = NSStackView(views: [icon, heading])
        header.alignment = .centerY
        header.spacing = 10

        hostField.placeholderString = "Address"
        hostField.delegate = self
        savedHosts.image = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: "Saved hosts")
        savedHosts.bezelStyle = .push
        savedHosts.toolTip = "Saved hosts"
        savedHosts.target = self
        savedHosts.action = #selector(showSavedHosts)
        hostRow.spacing = 6
        resolution.cell?.lineBreakMode = .byTruncatingTail
        for (c, a) in [(resolution, #selector(resolutionChanged)), (fps, #selector(fpsChanged)),
                       (bitrate, #selector(bitrateChanged))] as [(NSPopUpButton, Selector)] {
            c.target = self
            c.action = a
        }
        fps.addItems(withTitles: Settings.frameRates.map { "\($0)" })
        for v in Settings.bitrates {
            bitrate.addItem(withTitle: Settings.describeBitrate(v))
            bitrate.lastItem?.tag = v
            // Dynamic, then the fixed caps, then Unlimited.
            if v == Settings.dynamicBitrate || v == 1000 { bitrate.menu?.addItem(.separator()) }
        }
        for (b, a) in [(hide, #selector(hideChanged)), (mute, #selector(muteChanged)),
                       (mic, #selector(micChanged)), (camera, #selector(cameraChanged)),
                       (vsync, #selector(vsyncChanged)), (cursor, #selector(cursorChanged)),
                       (minimize, #selector(minimizeChanged)), (awdl, #selector(awdlChanged)),
                       (fullScreen, #selector(fullScreenChanged))] as [(NSSwitch, Selector)] {
            b.controlSize = .mini
            b.target = self
            b.action = a
        }
        for note in [hideNote, awdlNote, cursorNote] {
            note.font = .systemFont(ofSize: 11)
            note.textColor = .secondaryLabelColor
            note.preferredMaxLayoutWidth = Panel.width - 2 * (Panel.margin + Panel.rowInset) - Panel.switchRoom
        }

        stats.target = self
        stats.action = #selector(statsChanged)
        volume.target = self
        volume.action = #selector(volumeChanged)
        volume.isContinuous = true

        passwordRow = stacked([separator(), row("Password", passwordField, fill: true)])
        let sections = [
            section("Connection", [stacked([row("Host", hostRow, fill: true), passwordRow])]),
            section("Stream", [
                row("Resolution", resolution, fill: true), row("Max FPS", fps), row("Max bitrate", bitrate),
            ]),
            section("Host", [
                row("Hide host screen", hide, note: hideNote), row("Mute host speakers", mute),
                row("Minimize all on disconnect", minimize),
            ]),
            section("Send to the host", [row("Microphone", mic), row("Camera", camera)]),
            section("This Mac", [
                row("Volume", volume, fill: true), row("Full screen", fullScreen), row("VSync", vsync),
                row("Local cursor", cursor, note: cursorNote), row("Buffers", buffers),
                row("Turn off AWDL while connected", awdl, note: awdlNote), row("Stats", stats),
            ]),
        ]

        let quit = NSButton(title: "Quit Neutrino", target: NSApp, action: #selector(NSApplication.terminate(_:)))
        quit.bezelStyle = .push
        connect.target = self
        connect.action = #selector(connectPressed)
        connect.keyEquivalent = "\r"
        connect.bezelStyle = .push
        let spacer = NSView()
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)
        let footer = NSStackView(views: [quit, spacer, connect])
        footer.alignment = .centerY

        buffers.target = self
        buffers.action = #selector(showBuffers)
        buffers.controlSize = .small
        update.target = self
        update.action = #selector(updatePressed)
        update.bezelStyle = .push
        main = page([header, update] + sections + [footer], wide: [update] + sections + [footer])

        let back = NSButton(title: "Back", target: self, action: #selector(showMain))
        back.image = NSImage(systemSymbolName: "chevron.left", accessibilityDescription: nil)
        back.imagePosition = .imageLeading
        back.bezelStyle = .push
        let list = section("Buffers", [
            setting("Client video buffer", "Smooths the host's screen on this Mac.", clientVideoBuffer),
            setting("Client audio buffer", "Smooths the host's sound on this Mac.", clientAudioBuffer),
            setting("Host video buffer", "Smooths this Mac's camera on the host.", hostVideoBuffer),
            setting("Host audio buffer", "Smooths this Mac's microphone on the host.", hostAudioBuffer),
        ])
        let hint = NSTextField(wrappingLabelWithString: "Higher is steadier but adds delay.")
        hint.font = .systemFont(ofSize: 11)
        hint.textColor = .secondaryLabelColor
        buffersPage = page([back, list, hint], wide: [list])
        buffersPage.isHidden = true

        // Pages are pinned to the top and sides only, so their own height is
        // always what their content needs, and the popover follows it.
        let container = NSView()
        for p in [main!, buffersPage!] {
            p.translatesAutoresizingMaskIntoConstraints = false
            container.addSubview(p)
            NSLayoutConstraint.activate([
                p.topAnchor.constraint(equalTo: container.topAnchor),
                p.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            ])
        }
        view = container
        reload()
    }

    override func viewWillAppear() {
        super.viewWillAppear()
        showMain()
    }

    @objc private func showMain() { show(main) }
    @objc private func showBuffers() { show(buffersPage) }

    private func show(_ page: NSStackView) {
        main.isHidden = page !== main
        buffersPage.isHidden = page !== buffersPage
        preferredContentSize = page.fittingSize
    }

    private func page(_ views: [NSView], wide: [NSView]) -> NSStackView {
        let stack = NSStackView(views: views)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 14
        stack.edgeInsets = NSEdgeInsets(top: 16, left: Panel.margin, bottom: 16, right: Panel.margin)
        stack.widthAnchor.constraint(equalToConstant: Panel.width).isActive = true
        for v in wide {
            v.widthAnchor.constraint(equalToConstant: Panel.width - 2 * Panel.margin).isActive = true
        }
        return stack
    }

    /// Rows in a rounded box under a heading, as in System Settings.
    private func section(_ title: String, _ rows: [NSView]) -> NSView {
        let heading = NSTextField(labelWithString: title)
        heading.font = .systemFont(ofSize: 12, weight: .semibold)
        heading.textColor = .secondaryLabelColor

        let list = stacked(rows.flatMap { $0 === rows.first ? [$0] : [separator(), $0] })
        let box = NSBox()
        box.boxType = .custom
        box.cornerRadius = 8
        box.borderWidth = 0
        box.fillColor = .quaternarySystemFill
        box.contentViewMargins = .zero
        list.translatesAutoresizingMaskIntoConstraints = false
        let inside = NSView()
        inside.addSubview(list)
        box.contentView = inside
        NSLayoutConstraint.activate([
            list.topAnchor.constraint(equalTo: box.topAnchor),
            list.bottomAnchor.constraint(equalTo: box.bottomAnchor),
            list.leadingAnchor.constraint(equalTo: box.leadingAnchor, constant: Panel.rowInset),
            list.trailingAnchor.constraint(equalTo: box.trailingAnchor, constant: -Panel.rowInset),
        ])

        let s = NSStackView(views: [heading, box])
        s.orientation = .vertical
        s.alignment = .leading
        s.spacing = 5
        box.widthAnchor.constraint(equalTo: s.widthAnchor).isActive = true
        return s
    }

    private func separator() -> NSView {
        let line = NSBox()
        line.boxType = .separator
        return line
    }

    /// Views under each other, all as wide.
    private func stacked(_ views: [NSView]) -> NSStackView {
        let s = NSStackView(views: views)
        s.orientation = .vertical
        s.alignment = .leading
        s.spacing = 0
        for v in views { v.widthAnchor.constraint(equalTo: s.widthAnchor).isActive = true }
        return s
    }

    /// A label (with a note under it) and its control at the other end, or
    /// filling what the label leaves.
    private func row(_ title: String, _ control: NSView, note: NSTextField? = nil, fill: Bool = false) -> NSView {
        let label = NSTextField(labelWithString: title)
        label.setContentHuggingPriority(.required, for: .horizontal)
        label.setContentCompressionResistancePriority(.required, for: .horizontal)
        control.setAccessibilityLabel(title)
        // A stack view drops a hidden note from the layout completely.
        let text = NSStackView(views: [label] + (note.map { [$0] } ?? []))
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 2
        let r = NSView()
        for v in [text, control] {
            v.translatesAutoresizingMaskIntoConstraints = false
            r.addSubview(v)
        }
        let gap = control.leadingAnchor
        NSLayoutConstraint.activate([
            r.heightAnchor.constraint(greaterThanOrEqualToConstant: 32),
            text.leadingAnchor.constraint(equalTo: r.leadingAnchor),
            text.centerYAnchor.constraint(equalTo: r.centerYAnchor),
            text.topAnchor.constraint(greaterThanOrEqualTo: r.topAnchor, constant: 7),
            control.trailingAnchor.constraint(equalTo: r.trailingAnchor),
            control.centerYAnchor.constraint(equalTo: r.centerYAnchor),
            fill ? gap.constraint(equalTo: r.leadingAnchor, constant: 84)
                : gap.constraint(greaterThanOrEqualTo: text.trailingAnchor, constant: 12),
        ])
        return r
    }

    /// A name and what it's for, over a slider of the full width.
    private func setting(_ title: String, _ about: String, _ slider: StopSlider) -> NSView {
        let note = NSTextField(wrappingLabelWithString: about)
        note.font = .systemFont(ofSize: 11)
        note.textColor = .secondaryLabelColor
        note.preferredMaxLayoutWidth = Panel.width - 2 * (Panel.margin + Panel.rowInset)
        slider.setAccessibilityLabel(title)
        let r = NSStackView(views: [NSTextField(labelWithString: title), note, slider])
        r.orientation = .vertical
        r.alignment = .leading
        r.spacing = 2
        r.edgeInsets = NSEdgeInsets(top: 9, left: 0, bottom: 4, right: 0)
        slider.widthAnchor.constraint(equalTo: r.widthAnchor).isActive = true
        return r
    }

    /// Syncs every control with the settings and the session state.
    func reload() {
        guard isViewLoaded else { return }
        let inSession: Bool
        switch state {
        case let .connecting(host):
            status.stringValue = "Connecting to \(host)…"
            status.textColor = .secondaryLabelColor
            inSession = true
            connect.title = "Cancel"
        case let .streaming(host, c):
            status.stringValue = "Connected to \(host) · \(c.width)×\(c.height) · \(c.refresh_hz) fps"
            status.textColor = .secondaryLabelColor
            inSession = true
            connect.title = "Disconnect"
        case let .ended(message):
            status.stringValue = message.isEmpty ? "Not connected" : message
            status.textColor = message.isEmpty || message == "Disconnected." ? .secondaryLabelColor : .systemRed
            inSession = false
            connect.title = "Connect"
        case let .locked(message, wrong):
            status.stringValue = message
            status.textColor = wrong ? .systemRed : .secondaryLabelColor
            inSession = false
            connect.title = "Connect"
        }
        let updates = Updates.shared
        update.isHidden = updates.newer == nil
        update.isEnabled = !updates.installing
        update.title = updates.installing ? "Updating…" : "Update to \(updates.newer ?? "")"
        passwordRow.isHidden = !locked
        passwordField.isEnabled = !inSession
        if hostField.currentEditor() == nil { hostField.stringValue = settings.host }
        // The host can't change under a running session.
        hostField.isEnabled = !inSession
        savedHosts.isEnabled = !inSession
        savedHosts.isHidden = settings.savedHosts.isEmpty

        let host = hostField.stringValue
        let menu = NSMenu()
        func add(_ title: String, _ key: String) {
            let i = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            i.representedObject = key
            menu.addItem(i)
        }
        if let (w, h) = settings.hostSize(for: host) {
            add("Host's Resolution (\(describe(w, h)))", "host")
        } else {
            add("Host's Resolution", "host")
        }
        let (mw, mh) = Settings.macSize
        add("This Mac (\(describe(mw, mh)))", "mac")
        for group in Settings.resolutions {
            menu.addItem(.separator())
            for (w, h) in group { add(describe(w, h), "\(w)x\(h)") }
        }
        resolution.menu = menu
        let key: String
        switch settings.resolution {
        case .host: key = "host"
        case .mac: key = "mac"
        case let .fixed(w, h): key = "\(w)x\(h)"
        }
        resolution.selectItem(at: max(0, menu.items.firstIndex { $0.representedObject as? String == key } ?? 0))

        fps.selectItem(withTitle: "\(settings.fps)")
        // Mirrored, the host's own screen sets the frame rate.
        fps.isEnabled = settings.hideScreen
        bitrate.selectItem(withTag: settings.maxBitrate)
        hide.state = settings.hideScreen ? .on : .off
        mute.state = settings.muteHost ? .on : .off
        mic.state = settings.mic ? .on : .off
        camera.state = settings.camera ? .on : .off
        vsync.state = settings.vsync ? .on : .off
        cursor.state = settings.localCursor ? .on : .off
        minimize.state = settings.minimizeOnDisconnect ? .on : .off
        awdl.state = settings.awdlOff ? .on : .off
        volume.floatValue = settings.volume
        clientVideoBuffer.value = settings.clientVideoBuffer
        clientAudioBuffer.value = settings.clientAudioBuffer
        hostVideoBuffer.value = settings.hostVideoBuffer
        hostAudioBuffer.value = settings.hostAudioBuffer
        hideNote.isHidden = settings.hideScreen
        fullScreen.state = settings.fullScreen ? .on : .off
        stats.selectedSegment = settings.stats.rawValue
        // Rows and wrapped text come and go (the hide note, a long error):
        // size the popover to exactly what's shown now, smaller as well as
        // bigger.
        preferredContentSize = (main.isHidden ? buffersPage : main).fittingSize
    }

    /// Forgets that a password was asked for, and what was typed.
    private func unlock() {
        locked = false
        passwordField.stringValue = ""
    }

    /// Ready to type the password that's asked for.
    func focusPassword() {
        guard case .locked = state else { return }
        view.window?.makeFirstResponder(passwordField)
    }

    @objc private func updatePressed() {
        Updates.shared.install { [weak self] problem in
            guard let self else { return }
            status.stringValue = problem
            status.textColor = .systemRed
        }
    }

    @objc private func connectPressed() {
        settings.host = hostField.stringValue.trimmingCharacters(in: .whitespaces)
        onConnect?()
    }

    /// Drops down from the field, as wide as the field and the button.
    @objc private func showSavedHosts() {
        let menu = NSMenu()
        menu.delegate = self
        menu.minimumWidth = hostRow.bounds.width
        for host in settings.savedHosts {
            let item = NSMenuItem(title: host, action: #selector(savedHostChosen), keyEquivalent: "")
            item.target = self
            item.view = SavedHostRow(
                host: host, current: host == hostField.stringValue, width: hostRow.bounds.width,
                onPick: { [weak self] in self?.fillIn(host) },
                onRemove: { [weak self, weak menu, weak item] in
                    guard let self, let menu, let item else { return }
                    settings.removeHost(host)
                    menu.removeItem(item)
                    if menu.items.isEmpty { menu.cancelTracking() }
                })
            menu.addItem(item)
        }
        let below = NSPoint(x: 0, y: hostRow.isFlipped ? hostRow.bounds.maxY + 4 : -4)
        menu.popUp(positioning: nil, at: below, in: hostRow)
    }

    func menu(_ menu: NSMenu, willHighlight item: NSMenuItem?) {
        for i in menu.items { (i.view as? SavedHostRow)?.highlighted = i === item }
    }

    /// Return on a highlighted row.
    @objc private func savedHostChosen(_ item: NSMenuItem) { fillIn(item.title) }

    private func fillIn(_ host: String) {
        view.window?.makeFirstResponder(nil)
        if host != hostField.stringValue { hostChanged() }
        settings.host = host
    }

    @objc private func resolutionChanged() {
        switch resolution.selectedItem?.representedObject as? String ?? "host" {
        case "host": settings.resolution = .host
        case "mac": settings.resolution = .mac
        case let s:
            let p = s.split(separator: "x").compactMap { Int($0) }
            settings.resolution = .fixed(p[0], p[1])
        }
    }

    @objc private func fpsChanged() { settings.fps = Int(fps.titleOfSelectedItem ?? "") ?? 240 }
    @objc private func bitrateChanged() { settings.maxBitrate = bitrate.selectedTag() }
    @objc private func hideChanged() { settings.hideScreen = hide.state == .on }
    @objc private func muteChanged() { settings.muteHost = mute.state == .on }
    @objc private func micChanged() {
        if mic.state == .on { Permissions.request(.audio) { self.settings.mic = $0 } } else { settings.mic = false }
    }
    @objc private func cameraChanged() {
        if camera.state == .on { Permissions.request(.video) { self.settings.camera = $0 } } else { settings.camera = false }
    }
    @objc private func vsyncChanged() { settings.vsync = vsync.state == .on }
    @objc private func cursorChanged() { settings.localCursor = cursor.state == .on }
    @objc private func minimizeChanged() { settings.minimizeOnDisconnect = minimize.state == .on }
    @objc private func awdlChanged() {
        if awdl.state == .on { AWDL.install { self.settings.awdlOff = $0 } } else { settings.awdlOff = false }
    }
    @objc private func volumeChanged() { settings.volume = volume.floatValue }
    @objc private func fullScreenChanged() { settings.fullScreen = fullScreen.state == .on }
    @objc private func statsChanged() { settings.stats = Settings.Stats(rawValue: stats.selectedSegment) ?? .compact }

    /// The "Host's Resolution" label is per host.
    func controlTextDidChange(_ obj: Notification) {
        hostChanged()
        reload()
    }

    private func hostChanged() {
        unlock()
        if case .locked = state { state = .ended("") }
    }
}
