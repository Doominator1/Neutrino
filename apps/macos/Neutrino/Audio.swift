import AVFoundation
import AudioToolbox

/// Plays the host's audio: a source node pulling straight from the client
/// core's buffer (which keeps the delay small and steady). The output device
/// has a small buffer of its own that grows when this Mac can't fill it in time.
///
/// It follows the default output device: when that changes (AirPods,
/// a Bluetooth speaker), the engine reconfigures and is started again.
final class AudioOutput {
    private let engine = AVAudioEngine()
    private var observer: NSObjectProtocol?
    private static let smallest: UInt32 = 256, largest: UInt32 = 2048
    private var frames = smallest
    private var startedAt = Date.distantPast, ranOutAt = Date.distantPast
    private var watched = AudioObjectID(kAudioObjectUnknown)
    private static var overload = AudioObjectPropertyAddress(
        mSelector: kAudioDeviceProcessorOverload, mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain)
    private lazy var onOverload: AudioObjectPropertyListenerBlock = { [weak self] _, _ in self?.grow() }

    init(client: OpaquePointer) throws {
        let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!
        let source = AVAudioSourceNode(format: format) { _, _, frames, buffers in
            let b = UnsafeMutableAudioBufferListPointer(buffers)
            neutrino_audio_read(client, b[0].mData!.assumingMemoryBound(to: Float.self),
                                b[1].mData!.assumingMemoryBound(to: Float.self), Int(frames))
            return noErr
        }
        engine.attach(source)
        engine.connect(source, to: engine.mainMixerNode, format: format)
        try start()
        observer = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main
        ) { [weak self] _ in
            // Perhaps another device, which may manage with less.
            self?.frames = Self.smallest
            try? self?.start()
        }
    }

    private func start() throws {
        applyBuffer()
        watch(engine.outputNode.auAudioUnit.deviceID)
        startedAt = Date()
        try engine.start()
    }

    /// Only while the engine is stopped: a running one falls silent.
    private func applyBuffer() {
        guard let unit = engine.outputNode.audioUnit else { return }
        AudioUnitSetProperty(unit, kAudioDevicePropertyBufferFrameSize, kAudioUnitScope_Global, 0,
                             &frames, UInt32(MemoryLayout<UInt32>.size))
    }

    private func watch(_ device: AudioObjectID) {
        guard device != watched else { return }
        if watched != kAudioObjectUnknown {
            AudioObjectRemovePropertyListenerBlock(watched, &Self.overload, .main, onOverload)
        }
        watched = device
        if device != kAudioObjectUnknown {
            AudioObjectAddPropertyListenerBlock(device, &Self.overload, .main, onOverload)
        }
    }

    /// The device ran out of sound. Twice within ten seconds, that's worth the
    /// short break of starting again with twice the buffer.
    private func grow() {
        guard observer != nil, frames < Self.largest,
              Date().timeIntervalSince(startedAt) > 1 else { return }
        defer { ranOutAt = Date() }
        guard Date().timeIntervalSince(ranOutAt) < 10 else { return }
        frames *= 2
        engine.stop()
        try? start()
    }

    /// The stream's own level, 0...1 (the system volume still applies).
    func setVolume(_ v: Float) { engine.mainMixerNode.outputVolume = v }

    /// Stops pulling from the client (call before disconnecting it).
    func stop() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        watch(AudioObjectID(kAudioObjectUnknown))
        engine.stop()
    }
}
