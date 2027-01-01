import AppKit
import CoreGraphics
import GameController
import IOKit.hid

/// macOS virtual keycode → Windows set-1 scancode (0xE0xx = extended).
/// Physical positions: the host's layout decides what a key means.
enum KeyMap {
    static let table: [UInt16] = {
        var t = [UInt16](repeating: 0, count: 128)
        let map: [(Int, UInt16)] = [
            // Letters
            (0x00, 0x1E), (0x0B, 0x30), (0x08, 0x2E), (0x02, 0x20), (0x0E, 0x12), (0x03, 0x21),
            (0x05, 0x22), (0x04, 0x23), (0x22, 0x17), (0x26, 0x24), (0x28, 0x25), (0x25, 0x26),
            (0x2E, 0x32), (0x2D, 0x31), (0x1F, 0x18), (0x23, 0x19), (0x0C, 0x10), (0x0F, 0x13),
            (0x01, 0x1F), (0x11, 0x14), (0x20, 0x16), (0x09, 0x2F), (0x0D, 0x11), (0x07, 0x2D),
            (0x10, 0x15), (0x06, 0x2C),
            // Digit row
            (0x12, 0x02), (0x13, 0x03), (0x14, 0x04), (0x15, 0x05), (0x17, 0x06), (0x16, 0x07),
            (0x1A, 0x08), (0x1C, 0x09), (0x19, 0x0A), (0x1D, 0x0B), (0x1B, 0x0C), (0x18, 0x0D),
            // Punctuation
            (0x21, 0x1A), (0x1E, 0x1B), (0x2A, 0x2B), (0x29, 0x27), (0x27, 0x28), (0x32, 0x29),
            (0x2B, 0x33), (0x2F, 0x34), (0x2C, 0x35), (0x0A, 0x56),
            // Editing and whitespace
            (0x24, 0x1C), (0x30, 0x0F), (0x31, 0x39), (0x33, 0x0E), (0x35, 0x01), (0x75, 0xE053),
            (0x72, 0xE052), (0x73, 0xE047), (0x77, 0xE04F), (0x74, 0xE049), (0x79, 0xE051),
            (0x7B, 0xE04B), (0x7C, 0xE04D), (0x7D, 0xE050), (0x7E, 0xE048),
            // Modifiers (⌘ → Win)
            (0x38, 0x2A), (0x3C, 0x36), (0x3B, 0x1D), (0x3E, 0xE01D), (0x3A, 0x38), (0x3D, 0xE038),
            (0x37, 0xE05B), (0x36, 0xE05C), (0x39, 0x3A),
            // Function keys
            (0x7A, 0x3B), (0x78, 0x3C), (0x63, 0x3D), (0x76, 0x3E), (0x60, 0x3F), (0x61, 0x40),
            (0x62, 0x41), (0x64, 0x42), (0x65, 0x43), (0x6D, 0x44), (0x67, 0x57), (0x6F, 0x58),
            (0x69, 0x64), (0x6B, 0x65), (0x71, 0x66), (0x6A, 0x67), (0x40, 0x68), (0x4F, 0x69),
            (0x50, 0x6A), (0x5A, 0x6B),
            // Keypad
            (0x52, 0x52), (0x53, 0x4F), (0x54, 0x50), (0x55, 0x51), (0x56, 0x4B), (0x57, 0x4C),
            (0x58, 0x4D), (0x59, 0x47), (0x5B, 0x48), (0x5C, 0x49), (0x41, 0x53), (0x43, 0x37),
            (0x45, 0x4E), (0x4E, 0x4A), (0x4B, 0xE035), (0x4C, 0xE01C), (0x51, 0x59), (0x47, 0x45),
            // Media
            (0x4A, 0xE020), (0x49, 0xE02E), (0x48, 0xE030),
        ]
        for (k, s) in map { t[k] = s }
        return t
    }()

    /// Device-dependent modifier flag bits (IOKit NX_DEVICE*KEYMASK), per keycode,
    /// to tell a modifier's down from its up in flagsChanged.
    static let modifierMask: [UInt16: UInt64] = [
        0x3B: 0x0000_0001, 0x38: 0x0000_0002, 0x3C: 0x0000_0004, 0x37: 0x0000_0008,
        0x36: 0x0000_0010, 0x3A: 0x0000_0020, 0x3D: 0x0000_0040, 0x3E: 0x0000_2000,
    ]
}

/// Takes over the keyboard and mouse while active: every event is
/// swallowed on the Mac and sent to the host instead. One source per input,
/// each the most literal macOS has (verified against raw HID counts):
/// - motion: GCMouse, which matches raw HID counts exactly; during a
///   trackpad drag, which GCMouse doesn't report, the drag events;
/// - mouse wheels: raw HID notches (macOS's scroll events are accelerated
///   and GCMouse's scroll isn't a notch count);
/// - trackpad scrolling: the gesture's continuous scroll events, the only
///   data there is (no notches exist);
/// - keys and buttons: a HID-level event tap.
/// The tap and the HID manager share one run-loop thread, so wheel and
/// button order is preserved.
final class InputCapture {
    private let client: OpaquePointer
    private var tap: CFMachPort?
    private var gestureTap: CFMachPort?
    private var tapLoop: CFRunLoop?
    private let mouseQueue = DispatchQueue(label: "neutrino.mouse", qos: .userInteractive)
    private let lock = NSLock()
    private var _active = false
    private var fracX = 0.0, fracY = 0.0, wheelV = 0.0, wheelH = 0.0
    /// A trackpad drag (button held) is under way: its movement comes from
    /// the drag events, and GCMouse, which reports none of it, is ignored.
    private var trackpadDrag = false
    /// Buttons whose press went to the host (under `lock`). A release is
    /// only taken if its press was: the click that starts capturing reaches
    /// macOS as a press, so its release must reach macOS too, or macOS
    /// thinks the button is still held and spends the next click ending it.
    private var hostButtons = Set<UInt8>()
    /// A system swipe in progress (tap thread): taken from macOS, and
    /// whether its Windows shortcut has gone out yet.
    private var swiping = false
    private var swipeSent = false
    private var hid: IOHIDManager?
    private var mouseObserver: NSObjectProtocol?
    /// Called on the main thread when the release hotkey (⌃⌥⇧) is pressed.
    var onRelease: (() -> Void)?

    var active: Bool { lock.lock(); defer { lock.unlock() }; return _active }

    /// `NSEvent.EventSubtype.touch`: a mouse event made by the trackpad.
    private static let touchSubtype = Int64(NSEvent.EventSubtype.touch.rawValue)

    init(client: OpaquePointer) {
        self.client = client
        for m in GCMouse.mice() { attach(m) }
        mouseObserver = NotificationCenter.default.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) {
            [weak self] n in
            if let m = n.object as? GCMouse { self?.attach(m) }
        }
    }

    deinit {
        stop()
        if let o = mouseObserver { NotificationCenter.default.removeObserver(o) }
    }

    /// True if Accessibility is granted (asks for it otherwise).
    static func hasPermission(prompt: Bool) -> Bool {
        let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: prompt] as CFDictionary
        return AXIsProcessTrustedWithOptions(opts)
    }

    /// Starts capturing. Returns false if the event tap can't be created
    /// (Accessibility not granted).
    func start() -> Bool {
        if active { return true }
        guard InputCapture.hasPermission(prompt: false) else { return false }
        // Motion events are not tapped: GCMouse is fed from them, so
        // swallowing them would starve it. They do nothing on the Mac anyway,
        // since the cursor is detached from the mouse while capturing.
        let types: [CGEventType] = [.keyDown, .keyUp, .flagsChanged, .leftMouseDown, .leftMouseUp,
                                    .rightMouseDown, .rightMouseUp, .otherMouseDown, .otherMouseUp,
                                    .leftMouseDragged, .rightMouseDragged, .otherMouseDragged,
                                    .scrollWheel]
        var mask = types.reduce(CGEventMask(0)) { $0 | (1 << $1.rawValue) }
        mask |= 1 << 14  // NSSystemDefined: media and brightness keys
        let me = Unmanaged.passUnretained(self).toOpaque()
        guard let tap = CGEvent.tapCreate(tap: .cghidEventTap, place: .headInsertEventTap, options: .defaultTap,
                                          eventsOfInterest: mask, callback: { _, type, event, ctx in
                                              let c = Unmanaged<InputCapture>.fromOpaque(ctx!).takeUnretainedValue()
                                              return c.handle(type, event)
                                          }, userInfo: me)
        else { return false }
        self.tap = tap
        // System swipes are made by the window server from the raw touches,
        // so they only exist from the session level on: their own tap.
        gestureTap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: .headInsertEventTap, options: .defaultTap,
                                       eventsOfInterest: 1 << Gesture.gesture | 1 << Gesture.dockControl,
                                       callback: { _, type, event, ctx in
                                           let c = Unmanaged<InputCapture>.fromOpaque(ctx!).takeUnretainedValue()
                                           return c.swipe(type, event)
                                       }, userInfo: me)

        lock.lock(); _active = true; fracX = 0; fracY = 0; wheelV = 0; wheelH = 0; hostButtons = []; lock.unlock()
        CGAssociateMouseAndMouseCursorPosition(0)
        NSCursor.hide()

        let ready = DispatchSemaphore(value: 0)
        let thread = Thread { [weak self] in
            guard let self, let tap = self.tap else { ready.signal(); return }
            let src = CFMachPortCreateRunLoopSource(nil, tap, 0)
            self.tapLoop = CFRunLoopGetCurrent()
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, .commonModes)
            CGEvent.tapEnable(tap: tap, enable: true)
            if let g = self.gestureTap {
                CFRunLoopAddSource(CFRunLoopGetCurrent(), CFMachPortCreateRunLoopSource(nil, g, 0), .commonModes)
                CGEvent.tapEnable(tap: g, enable: true)
            }
            self.openWheels()
            ready.signal()
            CFRunLoopRun()
        }
        thread.qualityOfService = .userInteractive
        thread.name = "neutrino.input"
        thread.start()
        ready.wait()
        sendLocks(CGEventSource.flagsState(.hidSystemState))
        return true
    }

    /// Stops capturing and releases everything held on the host.
    func stop() {
        lock.lock()
        let was = _active
        _active = false
        lock.unlock()
        guard was else { return }
        if let tap { CGEvent.tapEnable(tap: tap, enable: false); CFMachPortInvalidate(tap) }
        if let g = gestureTap { CGEvent.tapEnable(tap: g, enable: false); CFMachPortInvalidate(g) }
        gestureTap = nil
        swiping = false
        if let hid, let loop = tapLoop {
            IOHIDManagerUnscheduleFromRunLoop(hid, loop, CFRunLoopMode.defaultMode.rawValue)
            IOHIDManagerClose(hid, IOOptionBits(kIOHIDOptionsTypeNone))
        }
        hid = nil
        if let loop = tapLoop { CFRunLoopStop(loop) }
        tap = nil
        tapLoop = nil
        neutrino_release_all(client)
        CGAssociateMouseAndMouseCursorPosition(1)
        NSCursor.unhide()
    }

    /// Caps Lock as this keyboard has it; Num Lock always on, since a Mac
    /// numeric keypad always types digits. The host toggles its own to match.
    private func sendLocks(_ flags: CGEventFlags) {
        send([NeutrinoInput(kind: 5, down: flags.contains(.maskAlphaShift) ? 1 : 0, button: 1, reserved: 0,
                            scancode: 0, x: 0, y: 0)])
    }

    private func send(_ events: [NeutrinoInput]) {
        events.withUnsafeBufferPointer { neutrino_send_input(client, $0.baseAddress, $0.count) }
    }

    private func key(_ scancode: UInt16, _ down: Bool) -> NeutrinoInput {
        NeutrinoInput(kind: 4, down: down ? 1 : 0, button: 0, reserved: 0, scancode: scancode, x: 0, y: 0)
    }

    // MARK: raw HID wheels (tap thread)

    /// Every mouse's wheel (Generic Desktop Wheel) and tilt (Consumer AC
    /// Pan), as the hardware reports them: one unit per notch, signed like
    /// Windows (positive = away from you / right).
    private func openWheels() {
        let mgr = IOHIDManagerCreate(kCFAllocatorDefault, IOOptionBits(kIOHIDOptionsTypeNone))
        let match: [String: Int] = [kIOHIDDeviceUsagePageKey: kHIDPage_GenericDesktop,
                                    kIOHIDDeviceUsageKey: kHIDUsage_GD_Mouse]
        IOHIDManagerSetDeviceMatching(mgr, match as CFDictionary)
        IOHIDManagerRegisterInputValueCallback(mgr, { ctx, _, _, value in
            let me = Unmanaged<InputCapture>.fromOpaque(ctx!).takeUnretainedValue()
            let el = IOHIDValueGetElement(value)
            let v = IOHIDValueGetIntegerValue(value)
            guard v != 0 else { return }
            switch (Int(IOHIDElementGetUsagePage(el)), Int(IOHIDElementGetUsage(el))) {
            case (kHIDPage_GenericDesktop, kHIDUsage_GD_Wheel): me.wheel(v: v * 120, h: 0)
            case (kHIDPage_Consumer, kHIDUsage_Csmr_ACPan): me.wheel(v: 0, h: v * 120)
            default: break
            }
        }, Unmanaged.passUnretained(self).toOpaque())
        IOHIDManagerScheduleWithRunLoop(mgr, CFRunLoopGetCurrent(), CFRunLoopMode.defaultMode.rawValue)
        IOHIDManagerOpen(mgr, IOOptionBits(kIOHIDOptionsTypeNone))
        hid = mgr
    }

    private func wheel(v: Int, h: Int) {
        guard active else { return }
        send([NeutrinoInput(kind: 3, down: 0, button: 0, reserved: 0, scancode: 0,
                            x: Int16(clamping: h), y: Int16(clamping: v))])
    }

    // MARK: GCMouse (mouse queue)

    private func attach(_ m: GCMouse) {
        m.handlerQueue = mouseQueue
        m.mouseInput?.mouseMovedHandler = { [weak self] _, dx, dy in
            guard let self else { return }
            self.lock.lock()
            let skip = self.trackpadDrag
            self.lock.unlock()
            if !skip { self.moved(Double(dx), Double(dy)) }
        }
    }

    private func moved(_ dx: Double, _ dy: Double) {
        lock.lock()
        guard _active else { lock.unlock(); return }
        // GameController's y axis points up; Windows' points down.
        fracX += dx
        fracY -= dy
        let ix = fracX.rounded(.towardZero), iy = fracY.rounded(.towardZero)
        fracX -= ix
        fracY -= iy
        lock.unlock()
        guard ix != 0 || iy != 0 else { return }
        let x = Int16(clamping: Int(ix)), y = Int16(clamping: Int(iy))
        send([NeutrinoInput(kind: 1, down: 0, button: 0, reserved: 0, scancode: 0, x: x, y: y)])
    }

    // MARK: event tap (tap thread)

    private func handle(_ type: CGEventType, _ e: CGEvent) -> Unmanaged<CGEvent>? {
        switch type {
        case .tapDisabledByTimeout, .tapDisabledByUserInput:
            if let tap { CGEvent.tapEnable(tap: tap, enable: true) }
            return Unmanaged.passUnretained(e)
        default: break
        }
        guard active else { return Unmanaged.passUnretained(e) }

        switch type {
        case .keyDown, .keyUp:
            if e.getIntegerValueField(.keyboardEventAutorepeat) != 0 { return nil }
            let code = Int(e.getIntegerValueField(.keyboardEventKeycode))
            // Keys with no Windows equivalent (Mission Control, Launchpad,
            // Spotlight, Dictation…) stay with the Mac.
            guard code < 128, KeyMap.table[code] != 0 else { return Unmanaged.passUnretained(e) }
            send([key(KeyMap.table[code], type == .keyDown)])
        case .flagsChanged:
            let code = UInt16(e.getIntegerValueField(.keyboardEventKeycode))
            let flags = e.flags
            if flags.contains(.maskControl) && flags.contains(.maskAlternate) && flags.contains(.maskShift) {
                DispatchQueue.main.async { [weak self] in self?.onRelease?() }
                return nil
            }
            if code == 0x39 {
                sendLocks(flags)
            } else if Int(code) < 128, let mask = KeyMap.modifierMask[code], KeyMap.table[Int(code)] != 0 {
                send([key(KeyMap.table[Int(code)], flags.rawValue & mask != 0)])
            }
        case .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .otherMouseDown, .otherMouseUp:
            let down = type == .leftMouseDown || type == .rightMouseDown || type == .otherMouseDown
            let button: UInt8
            switch type {
            case .leftMouseDown, .leftMouseUp: button = 1
            case .rightMouseDown, .rightMouseUp: button = 2
            default:
                switch e.getIntegerValueField(.mouseEventButtonNumber) {
                case 2: button = 3
                case 3: button = 4
                case 4: button = 5
                default: return nil
                }
            }
            lock.lock()
            let pressed = down ? hostButtons.insert(button).inserted : hostButtons.remove(button) != nil
            if !down { trackpadDrag = false }
            lock.unlock()
            if !down && !pressed { return Unmanaged.passUnretained(e) }
            send([NeutrinoInput(kind: 2, down: down ? 1 : 0, button: button, reserved: 0, scancode: 0, x: 0, y: 0)])
        case .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            // The trackpad with a button held (one finger pressed and
            // moving, or two pressed for a right-drag): GCMouse reports
            // none of that movement, only these events carry it. They're
            // marked as touch-generated, which a mouse's drags aren't; a
            // mouse's movement keeps coming from GCMouse. Passed on either
            // way: GCMouse is fed from them.
            if e.getIntegerValueField(.mouseEventSubtype) == Self.touchSubtype {
                lock.lock(); trackpadDrag = true; lock.unlock()
                moved(Double(e.getIntegerValueField(.mouseEventDeltaX)),
                      -Double(e.getIntegerValueField(.mouseEventDeltaY)))
            }
            return Unmanaged.passUnretained(e)
        case .scrollWheel:
            // Notched wheels come from raw HID; only trackpad (continuous)
            // scrolling is taken from here. One macOS line = one Windows line
            // (a 120 notch scrolls 3 lines).
            guard e.getIntegerValueField(.scrollWheelEventIsContinuous) != 0 else { return nil }
            let v = e.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis1)
            let h = e.getDoubleValueField(.scrollWheelEventFixedPtDeltaAxis2)
            lock.lock()
            wheelV += v * 40
            wheelH -= h * 40
            let iv = wheelV.rounded(.towardZero), ih = wheelH.rounded(.towardZero)
            wheelV -= iv
            wheelH -= ih
            lock.unlock()
            if iv != 0 || ih != 0 {
                send([NeutrinoInput(kind: 3, down: 0, button: 0, reserved: 0, scancode: 0,
                                    x: Int16(clamping: Int(ih)), y: Int16(clamping: Int(iv)))])
            }
        default:
            // System-defined keys (volume, brightness, playback, keyboard
            // backlight) act on this Mac.
            return Unmanaged.passUnretained(e)
        }
        return nil
    }

    // MARK: system swipes (tap thread)

    /// The trackpad's system swipes (spaces, Mission Control, App Exposé)
    /// arrive as private "dock control" events. While capturing, they're
    /// kept from macOS and Windows gets its own shortcut for the same thing
    /// once the swipe's direction is known. Every other gesture event passes
    /// through untouched.
    private func swipe(_ type: CGEventType, _ e: CGEvent) -> Unmanaged<CGEvent>? {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let gestureTap { CGEvent.tapEnable(tap: gestureTap, enable: true) }
            return Unmanaged.passUnretained(e)
        }
        guard active else { return Unmanaged.passUnretained(e) }
        if type.rawValue == Gesture.gesture {
            return swiping ? nil : Unmanaged.passUnretained(e)
        }
        guard e.getIntegerValueField(Gesture.hidType) == Gesture.dockSwipe else {
            return Unmanaged.passUnretained(e)
        }
        let horizontal = e.getIntegerValueField(Gesture.motion) == Gesture.horizontal
        func fire(_ amount: Double) {
            guard !swipeSent, amount != 0 else { return }
            swipeSent = true
            send(Gesture.shortcut(horizontal: horizontal, negative: amount < 0))
        }
        switch e.getIntegerValueField(Gesture.phase) {
        case Gesture.began:
            swiping = true
            swipeSent = false
            return nil
        case Gesture.changed:
            fire(e.getDoubleValueField(Gesture.progress))
            return nil
        case Gesture.ended:
            fire(e.getDoubleValueField(horizontal ? Gesture.velocityX : Gesture.velocityY))
            swiping = false
            // The Dock still needs the end to close its gesture state; with
            // no progress or velocity it does nothing.
            for f in [Gesture.progress, Gesture.velocityX, Gesture.velocityY] { e.setDoubleValueField(f, value: 0) }
            return Unmanaged.passUnretained(e)
        default:
            swiping = false
            return nil
        }
    }
}

/// The private event fields of the trackpad's system swipes (stable since
/// three-finger swipes appeared; not in Apple's SDK).
private enum Gesture {
    static let gesture: UInt32 = 29
    static let dockControl: UInt32 = 30
    static let hidType = CGEventField(rawValue: 110)!
    static let dockSwipe: Int64 = 23
    static let motion = CGEventField(rawValue: 123)!
    static let horizontal: Int64 = 1
    static let progress = CGEventField(rawValue: 124)!
    static let velocityX = CGEventField(rawValue: 129)!
    static let velocityY = CGEventField(rawValue: 130)!
    static let phase = CGEventField(rawValue: 132)!
    static let began: Int64 = 1
    static let changed: Int64 = 2
    static let ended: Int64 = 4

    /// Windows' shortcut for the same swipe: sideways switches virtual
    /// desktops (Ctrl+Win+←/→), up opens Task View (Win+Tab), down shows
    /// the desktop (Win+D).
    static func shortcut(horizontal: Bool, negative: Bool) -> [NeutrinoInput] {
        let ctrl: UInt16 = 0x1D, win: UInt16 = 0xE05B
        let keys: [UInt16]
        if horizontal {
            keys = [ctrl, win, negative ? 0xE04B : 0xE04D]
        } else {
            keys = [win, negative ? 0x0F : 0x20]
        }
        func k(_ code: UInt16, _ down: Bool) -> NeutrinoInput {
            NeutrinoInput(kind: 4, down: down ? 1 : 0, button: 0, reserved: 0, scancode: code, x: 0, y: 0)
        }
        return keys.map { k($0, true) } + keys.reversed().map { k($0, false) }
    }

}
