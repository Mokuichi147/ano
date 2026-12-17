import AVFoundation
import IrodoriServerCore

/// 合成した音声を、届いた順に続けて鳴らす。
@MainActor
final class SpeechPlayer {
    private let engine = AVAudioEngine()
    private let node = AVAudioPlayerNode()
    private let format = AVAudioFormat(standardFormatWithSampleRate: Double(SpeechFormat.sampleRate), channels: 1)!
    private var queued = 0
    /// 止めるたびに変わる。止める前の再生の終わりを数えないために使う。
    private var generation = 0
    /// 鳴らし終えたか、止めたとき。
    var finished: (@MainActor () -> Void)?

    var isPlaying: Bool { queued > 0 }

    init() {
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: format)
    }

    /// 48 kHz・モノラル・little-endian PCM16 の音声を、今の再生に続ける。
    func enqueue(_ pcm: Data) throws {
        let count = pcm.count / SpeechFormat.bytesPerSample
        guard count > 0, let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(count)),
              let samples = buffer.floatChannelData?[0] else { return }
        buffer.frameLength = AVAudioFrameCount(count)
        pcm.withUnsafeBytes { bytes in
            for index in 0..<count {
                let sample = Int16(littleEndian: bytes.loadUnaligned(fromByteOffset: index * 2, as: Int16.self))
                samples[index] = Float(sample) / 32768
            }
        }
        if !engine.isRunning {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(.playback, mode: .spokenAudio, options: .duckOthers)
            try session.setActive(true)
            try engine.start()
        }
        queued += 1
        let generation = generation
        node.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
            Task { @MainActor in self?.played(generation) }
        }
        node.play()
    }

    private func played(_ generation: Int) {
        guard generation == self.generation else { return }
        queued -= 1
        if queued == 0 { finished?() }
    }

    func stop() {
        generation += 1
        queued = 0
        node.stop()
        engine.stop()
        // ほかのアプリの音量を戻す。
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}
