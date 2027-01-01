import CoreMedia
import VideoToolbox

/// Hardware HEVC decode with VideoToolbox, synchronous (each frame marked
/// display-immediately): `decode` returns the decoded IOSurface-backed
/// image (NV12, video range) or nil.
final class Decoder {
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private(set) var lastError: OSStatus = noErr

    deinit {
        if let s = session { VTDecompressionSessionInvalidate(s) }
    }

    /// The decoded image, or nil if the frame couldn't be used. A failure
    /// also drops the session, so the IDR the core then asks for starts
    /// from a clean decoder.
    func decode(_ f: NeutrinoFrame) -> CVPixelBuffer? {
        if let vps = f.vps, let sps = f.sps, let pps = f.pps {
            updateFormat(vps: (vps, f.vps_len), sps: (sps, f.sps_len), pps: (pps, f.pps_len))
        }
        let image = decodeFrame(f)
        if image == nil {
            if let s = session { VTDecompressionSessionInvalidate(s) }
            session = nil
            format = nil
        }
        return image
    }

    private func decodeFrame(_ f: NeutrinoFrame) -> CVPixelBuffer? {
        guard let session, let format, let data = f.data, f.len > 0 else { return nil }

        var block: CMBlockBuffer?
        var st = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: f.len,
            blockAllocator: kCFAllocatorDefault, customBlockSource: nil, offsetToData: 0,
            dataLength: f.len, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block)
        guard st == kCMBlockBufferNoErr, let block else { lastError = st; return nil }
        st = CMBlockBufferReplaceDataBytes(with: data, blockBuffer: block, offsetIntoDestination: 0, dataLength: f.len)
        guard st == kCMBlockBufferNoErr else { lastError = st; return nil }

        var sample: CMSampleBuffer?
        var size = f.len
        st = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: block, formatDescription: format,
            sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil,
            sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sample)
        guard st == noErr, let sample else { lastError = st; return nil }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true),
           CFArrayGetCount(attachments) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
        }

        var image: CVPixelBuffer?
        var info = VTDecodeInfoFlags()
        st = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sample, flags: [], infoFlagsOut: &info) {
            status, _, buffer, _, _ in
            if status == noErr { image = buffer }
        }
        if st != noErr { lastError = st }
        return image
    }

    private func updateFormat(vps: (UnsafePointer<UInt8>, Int), sps: (UnsafePointer<UInt8>, Int), pps: (UnsafePointer<UInt8>, Int)) {
        var fmt: CMVideoFormatDescription?
        let ptrs = [vps.0, sps.0, pps.0]
        let sizes = [vps.1, sps.1, pps.1]
        let st = ptrs.withUnsafeBufferPointer { p in
            sizes.withUnsafeBufferPointer { s in
                CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: 3,
                    parameterSetPointers: p.baseAddress!, parameterSetSizes: s.baseAddress!,
                    nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fmt)
            }
        }
        guard st == noErr, let fmt else { lastError = st; return }
        if let format, let session, VTDecompressionSessionCanAcceptFormatDescription(session, formatDescription: fmt) {
            if CMFormatDescriptionEqual(format, otherFormatDescription: fmt) { return }
        }
        if let s = session { VTDecompressionSessionInvalidate(s) }
        session = nil
        format = fmt

        let spec: [CFString: Any] = [
            kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: true,
        ]
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [CFString: Any](),
        ]
        var s: VTDecompressionSession?
        let cst = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault, formatDescription: fmt,
            decoderSpecification: spec as CFDictionary, imageBufferAttributes: attrs as CFDictionary,
            outputCallback: nil, decompressionSessionOut: &s)
        guard cst == noErr, let s else { lastError = cst; return }
        session = s
    }
}
