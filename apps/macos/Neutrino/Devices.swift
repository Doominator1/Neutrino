import AVFoundation
import CoreAudio
import CoreHaptics
import GameController
import VideoToolbox

/// Runs a capture session off the main thread (starting and stopping one
/// blocks), in order, so off and on again quickly ends up on.
private let captureControl = DispatchQueue(label: "capture-control")

/// Sends this Mac's microphone: the default input device, followed when it
/// changes, in the core's own format.
final class Microphone: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate {
    /// Only touched on `queue`; nil once stopped.
    private var client: OpaquePointer?
    private let queue = DispatchQueue(label: "microphone", qos: .userInteractive)
    private let session = AVCaptureSession()
    private var defaultInput = AudioObjectPropertyAddress(
        mSelector: kAudioHardwarePropertyDefaultInputDevice, mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain)
    private lazy var deviceChanged: AudioObjectPropertyListenerBlock = { [weak self] _, _ in self?.useDefaultDevice() }

    init(client: OpaquePointer) {
        self.client = client
        super.init()
        let output = AVCaptureAudioDataOutput()
        output.audioSettings = [
            AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 48_000, AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16, AVLinearPCMIsFloatKey: false, AVLinearPCMIsBigEndianKey: false,
            AVLinearPCMIsNonInterleaved: false,
        ]
        output.setSampleBufferDelegate(self, queue: queue)
        session.addOutput(output)
        AudioObjectAddPropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &defaultInput, captureControl,
                                            deviceChanged)
        captureControl.async { [self] in
            useDefaultDevice()
            session.startRunning()
        }
    }

    private func useDefaultDevice() {
        session.beginConfiguration()
        session.inputs.forEach(session.removeInput)
        if let d = AVCaptureDevice.default(for: .audio), let input = try? AVCaptureDeviceInput(device: d),
           session.canAddInput(input) {
            session.addInput(input)
        }
        session.commitConfiguration()
    }

    /// Nothing is sent once this returns (call before disconnecting).
    func stop() {
        AudioObjectRemovePropertyListenerBlock(AudioObjectID(kAudioObjectSystemObject), &defaultInput, captureControl,
                                               deviceChanged)
        queue.sync { client = nil }
        captureControl.async { [session] in session.stopRunning() }
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput buffer: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard let client, let block = CMSampleBufferGetDataBuffer(buffer) else { return }
        try? block.withUnsafeMutableBytes { bytes in
            let samples = bytes.bindMemory(to: Int16.self)
            neutrino_send_mic(client, samples.baseAddress, samples.count)
        }
    }
}

/// Sends this Mac's camera (the one macOS prefers) as 720p30 H.264.
final class Camera: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate {
    private static let bitrate = 3_000_000
    /// Nothing faster than 30 fps (some cameras run at 60), with room for
    /// frames that come a little early.
    private static let minInterval = 1.0 / 45

    /// All only touched on `queue`; the client is nil once stopped.
    private var client: OpaquePointer?
    private var encoder: VTCompressionSession?
    private var needKeyframe = true
    private var last = 0.0
    private let queue = DispatchQueue(label: "camera", qos: .userInitiated)
    private let session = AVCaptureSession()

    init(client: OpaquePointer) {
        self.client = client
        super.init()
        makeEncoder()
        if session.canSetSessionPreset(.hd1280x720) { session.sessionPreset = .hd1280x720 }
        let output = AVCaptureVideoDataOutput()
        output.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange]
        output.alwaysDiscardsLateVideoFrames = true
        output.setSampleBufferDelegate(self, queue: queue)
        captureControl.async { [session] in
            // macOS only looks the preferred one up once asked: nil the first time.
            guard let d = AVCaptureDevice.systemPreferredCamera ?? .default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: d),
                  session.canAddInput(input), session.canAddOutput(output)
            else { return }
            session.addInput(input)
            session.addOutput(output)
            session.startRunning()
        }
    }

    private func makeEncoder() {
        VTCompressionSessionCreate(allocator: nil, width: 1280, height: 720, codecType: kCMVideoCodecType_H264,
                                   encoderSpecification: nil, imageBufferAttributes: nil, compressedDataAllocator: nil,
                                   outputCallback: nil, refcon: nil, compressionSessionOut: &encoder)
        guard let encoder else { return }
        let properties: [CFString: Any] = [
            kVTCompressionPropertyKey_RealTime: true,
            kVTCompressionPropertyKey_AllowFrameReordering: false,
            kVTCompressionPropertyKey_ProfileLevel: kVTProfileLevel_H264_High_AutoLevel,
            kVTCompressionPropertyKey_AverageBitRate: Self.bitrate,
            kVTCompressionPropertyKey_ExpectedFrameRate: 30,
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration: 5,
            // A camera of another shape is cropped to 16:9.
            kVTCompressionPropertyKey_PixelTransferProperties: [
                kVTPixelTransferPropertyKey_ScalingMode: kVTScalingMode_Trim,
            ],
        ]
        for (k, v) in properties { VTSessionSetProperty(encoder, key: k, value: v as CFTypeRef) }
    }

    /// Nothing is sent once this returns (call before disconnecting).
    func stop() {
        queue.sync {
            client = nil
            if let encoder { VTCompressionSessionInvalidate(encoder) }
            encoder = nil
        }
        captureControl.async { [session] in session.stopRunning() }
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput buffer: CMSampleBuffer, from connection: AVCaptureConnection) {
        let at = CMSampleBufferGetPresentationTimeStamp(buffer)
        guard let client, let encoder, let image = CMSampleBufferGetImageBuffer(buffer),
              at.seconds - last >= Self.minInterval, neutrino_camera_ready(client) != 0
        else { return }
        last = at.seconds
        let options = needKeyframe ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
        needKeyframe = false
        VTCompressionSessionEncodeFrame(encoder, imageBuffer: image, presentationTimeStamp: at, duration: .invalid,
                                        frameProperties: options, infoFlagsOut: nil) { [weak self] status, _, encoded in
            guard let self else { return }
            self.queue.async { self.send(status == noErr ? encoded : nil) }
        }
    }

    private func send(_ encoded: CMSampleBuffer?) {
        guard let client else { return }
        guard let encoded, let unit = annexB(encoded) else {
            needKeyframe = true
            return
        }
        if neutrino_send_camera(client, unit, unit.count) == 0 { needKeyframe = true }
    }

    /// VideoToolbox's length-prefixed units, as Annex-B with the parameter
    /// sets in front of a keyframe.
    private func annexB(_ s: CMSampleBuffer) -> [UInt8]? {
        guard let format = CMSampleBufferGetFormatDescription(s), let block = CMSampleBufferGetDataBuffer(s),
              let data = try? block.dataBytes()
        else { return nil }
        let start: [UInt8] = [0, 0, 0, 1]
        var out: [UInt8] = []
        out.reserveCapacity(data.count + 128)
        let attachments = CMSampleBufferGetSampleAttachmentsArray(s, createIfNecessary: false) as? [[CFString: Any]]
        if attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool != true {
            for i in 0..<2 {
                var set: UnsafePointer<UInt8>?
                var size = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    format, parameterSetIndex: i, parameterSetPointerOut: &set, parameterSetSizeOut: &size,
                    parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
                guard let set else { return nil }
                out += start
                out += UnsafeBufferPointer(start: set, count: size)
            }
        }
        var i = 0
        while i + 4 <= data.count {
            let n = data[i..<i + 4].reduce(0) { $0 << 8 | Int($1) }
            guard i + 4 + n <= data.count else { return nil }
            out += start
            out += data[i + 4..<i + 4 + n]
            i += 4 + n
        }
        return out
    }
}

/// Sends every connected gamepad's state, as an Xbox 360 controller has it,
/// and rumbles it as the host says.
/// macOS only hands over gamepad input while Neutrino is in front, so what
/// was held is let go when it no longer is.
final class Gamepads {
    private struct Slot {
        let controller: GCController
        let rumble: Rumble
        var sent = NeutrinoPad()
    }

    /// Both only touched on `queue`; the client is nil once stopped.
    private var client: OpaquePointer?
    private var slots: [Slot?] = Array(repeating: nil, count: 4)
    private let queue = DispatchQueue(label: "gamepads", qos: .userInteractive)
    private var observers: [NSObjectProtocol] = []

    init(client: OpaquePointer) {
        self.client = client
        func on(_ name: Notification.Name, _ f: @escaping (Notification) -> Void) {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main, using: f))
        }
        on(.GCControllerDidConnect) { [weak self] n in
            if let c = n.object as? GCController { self?.add(c) }
        }
        on(.GCControllerDidDisconnect) { [weak self] n in
            if let c = n.object as? GCController { self?.remove(c) }
        }
        on(NSApplication.didResignActiveNotification) { [weak self] _ in self?.letGo() }
        GCController.controllers().forEach(add)
    }

    /// Nothing is sent once this returns (call before disconnecting).
    func stop() {
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = []
        queue.sync {
            for i in slots.indices where slots[i] != nil {
                slots[i]?.controller.extendedGamepad?.valueChangedHandler = nil
                slots[i]?.rumble.set(strong: 0, weak: 0)
                neutrino_send_pad(client, UInt8(i), nil)
            }
            client = nil
        }
    }

    private func add(_ c: GCController) {
        guard let pad = c.extendedGamepad else { return }
        // These are the host's now, not macOS's (screenshots, Launchpad).
        for b in [pad.buttonHome, pad.buttonOptions, pad.buttonMenu] { b?.preferredSystemGestureState = .disabled }
        queue.async { [self] in
            guard client != nil, !slots.contains(where: { $0?.controller === c }),
                  let i = slots.firstIndex(where: { $0 == nil })
            else { return }
            slots[i] = Slot(controller: c, rumble: Rumble(c))
            var state = state(of: pad)
            slots[i]?.sent = state
            neutrino_send_pad(client, UInt8(i), &state)
            c.handlerQueue = queue
            pad.valueChangedHandler = { [weak self] pad, _ in
                if let self { self.send(i, self.state(of: pad)) }
            }
        }
    }

    private func remove(_ c: GCController) {
        queue.async { [self] in
            guard let client, let i = slots.firstIndex(where: { $0?.controller === c }) else { return }
            slots[i] = nil
            neutrino_send_pad(client, UInt8(i), nil)
        }
    }

    func rumble(_ i: Int, strong: UInt8, weak: UInt8) {
        queue.async { [self] in
            if slots.indices.contains(i) { slots[i]?.rumble.set(strong: strong, weak: weak) }
        }
    }

    private func letGo() {
        queue.async { [self] in
            for i in slots.indices where slots[i] != nil { send(i, NeutrinoPad()) }
        }
    }

    private func send(_ i: Int, _ state: NeutrinoPad) {
        guard let client, let sent = slots[i]?.sent, !same(sent, state) else { return }
        slots[i]?.sent = state
        var state = state
        neutrino_send_pad(client, UInt8(i), &state)
    }

    private func same(_ a: NeutrinoPad, _ b: NeutrinoPad) -> Bool {
        (a.buttons, a.left_trigger, a.right_trigger) == (b.buttons, b.left_trigger, b.right_trigger)
            && (a.left_x, a.left_y, a.right_x, a.right_y) == (b.left_x, b.left_y, b.right_x, b.right_y)
    }

    private func state(of p: GCExtendedGamepad) -> NeutrinoPad {
        let buttons: [(GCControllerButtonInput?, UInt16)] = [
            (p.dpad.up, 0x1), (p.dpad.down, 0x2), (p.dpad.left, 0x4), (p.dpad.right, 0x8),
            (p.buttonMenu, 0x10), (p.buttonOptions, 0x20),
            (p.leftThumbstickButton, 0x40), (p.rightThumbstickButton, 0x80),
            (p.leftShoulder, 0x100), (p.rightShoulder, 0x200), (p.buttonHome, 0x400),
            (p.buttonA, 0x1000), (p.buttonB, 0x2000), (p.buttonX, 0x4000), (p.buttonY, 0x8000),
        ]
        func axis(_ v: Float) -> Int16 { Int16(max(-1, min(1, v)) * 32767) }
        func trigger(_ v: Float) -> UInt8 { UInt8(max(0, min(1, v)) * 255) }
        return NeutrinoPad(
            buttons: buttons.reduce(0) { $1.0?.isPressed == true ? $0 | $1.1 : $0 },
            left_trigger: trigger(p.leftTrigger.value), right_trigger: trigger(p.rightTrigger.value),
            left_x: axis(p.leftThumbstick.xAxis.value), left_y: axis(p.leftThumbstick.yAxis.value),
            right_x: axis(p.rightThumbstick.xAxis.value), right_y: axis(p.rightThumbstick.yAxis.value))
    }
}

/// One gamepad's motors: the strong one in its left handle, the weak one in
/// its right.
private final class Rumble {
    /// Starting a motor blocks for a moment, which input can't wait for.
    private let queue = DispatchQueue(label: "rumble", qos: .userInteractive)
    private let motors: [Motor]

    init(_ c: GCController) {
        guard let haptics = c.haptics else {
            motors = []
            return
        }
        let handles: [GCHapticsLocality] = [.leftHandle, .rightHandle]
        let both = haptics.supportedLocalities.isSuperset(of: handles)
        motors = (both ? handles : [.default]).map { Motor(haptics, $0) }
    }

    func set(strong: UInt8, weak: UInt8) {
        queue.async { [motors] in
            let levels = motors.count == 2 ? [strong, weak] : [max(strong, weak)]
            for (m, v) in zip(motors, levels) { m.set(Float(v) / 255) }
        }
    }
}

private final class Motor {
    private let haptics: GCDeviceHaptics
    private let locality: GCHapticsLocality
    private var engine: CHHapticEngine?
    private var player: CHHapticPatternPlayer?
    /// macOS stopped the engine: the next rumble starts a new one.
    private let lock = NSLock()
    private var stopped = false

    init(_ haptics: GCDeviceHaptics, _ locality: GCHapticsLocality) {
        (self.haptics, self.locality) = (haptics, locality)
    }

    /// How hard it shakes from now on, 0...1.
    func set(_ level: Float) {
        lock.lock()
        if stopped { (engine, player, stopped) = (nil, nil, false) }
        lock.unlock()
        guard level > 0 else {
            try? player?.stop(atTime: CHHapticTimeImmediate)
            player = nil
            return
        }
        do {
            let now = CHHapticDynamicParameter(parameterID: .hapticIntensityControl, value: level, relativeTime: 0)
            if let player { return try player.sendParameters([now], atTime: CHHapticTimeImmediate) }
            if engine == nil {
                guard let e = haptics.createEngine(withLocality: locality) else { return }
                e.stoppedHandler = { [weak self] _ in self?.lost() }
                e.resetHandler = { [weak self] in self?.lost() }
                try e.start()
                engine = e
            }
            let shake = CHHapticEvent(eventType: .hapticContinuous,
                                      parameters: [CHHapticEventParameter(parameterID: .hapticIntensity, value: 1)],
                                      relativeTime: 0, duration: TimeInterval(GCHapticDurationInfinite))
            let p = try engine?.makePlayer(with: CHHapticPattern(events: [shake], parameters: [now]))
            try p?.start(atTime: CHHapticTimeImmediate)
            player = p
        } catch {
            (engine, player) = (nil, nil)
        }
    }

    private func lost() {
        lock.lock()
        stopped = true
        lock.unlock()
    }
}
