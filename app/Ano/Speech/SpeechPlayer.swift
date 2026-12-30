import AVFoundation
import IrodoriServerCore

/// 合成した音声を、届いた順に続けて鳴らす。
@MainActor
final class SpeechPlayer {
    let engine = AVAudioEngine()
    private let node = AVAudioPlayerNode()
    /// 元の音より大きくする。大きくしすぎた所は抑えて、音割れを防ぐ。
    private let limiter = AVAudioUnitEffect(audioComponentDescription: AudioComponentDescription(
        componentType: kAudioUnitType_Effect, componentSubType: kAudioUnitSubType_PeakLimiter,
        componentManufacturer: kAudioUnitManufacturer_Apple, componentFlags: 0, componentFlagsMask: 0))
    private let format = AVAudioFormat(standardFormatWithSampleRate: Double(SpeechFormat.sampleRate), channels: 1)!
    private var queued = 0
    /// 止めるたびに変わる。止める前の再生の終わりを数えないために使う。
    private var generation = 0
    /// 鳴らし終えたか、止めたとき。
    var finished: (@MainActor () -> Void)?
    /// 出力先が変わって、続きを鳴らせなくなったとき。
    var failed: (@MainActor () -> Void)?

    var isPlaying: Bool { queued > 0 }
    var isOpen: Bool { engine.isRunning }
    /// 元の音に対する大きさ（1 でそのまま、最大 3）。鳴らしている途中でも変わる。
    var volume = 1.0 {
        didSet {
            // ミキサーは 1 より大きくできないので、その分はリミッターの手前で上げる。
            engine.mainMixerNode.outputVolume = Float(min(volume, 1))
            AudioUnitSetParameter(limiter.audioUnit, kLimiterParam_PreGain, kAudioUnitScope_Global, 0,
                                  Float(20 * log10(max(volume, 1))), 0)
        }
    }

    init() {
        engine.attach(node)
        engine.attach(limiter)
        engine.connect(node, to: limiter, format: format)
        engine.connect(limiter, to: engine.mainMixerNode, format: format)
        // 既定の 12 ミリ秒では必要以上に下げて、音量を上げると声がかえって小さくなることがある。
        AudioUnitSetParameter(limiter.audioUnit, kLimiterParam_AttackTime, kAudioUnitScope_Global, 0, 0.001, 0)
        NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [weak self] _ in
            Task { @MainActor in self?.goOn() }
        }
    }

    /// イヤホンの付け外しや音声入力の始まりと終わりで出力の形式が変わると、エンジンは自分で止まる。
    private func goOn() {
        guard isPlaying, !engine.isRunning else { return }
        do {
            try engine.start()
            node.play()
        } catch {
            failed?()
        }
    }

    /// 音声入力の間も鳴らせるように、出力を先に取っておく。音声入力が始まったあとでは、iOS が断る。
    /// 読み上げ用の `spokenAudio` は、音声入力が始まると中断される。
    private(set) var isReady = false

    func makeReady() {
        guard !isReady, !engine.isRunning else { return }
        let session = AVAudioSession.sharedInstance()
        guard (try? session.setCategory(.playback, mode: .default, options: .duckOthers)) != nil else { return }
        isReady = (try? session.setActive(true)) != nil
    }

    func letGo() {
        guard isReady else { return }
        isReady = false
        if !engine.isRunning { close() }
    }

    private func close() {
        // ほかのアプリの音量を戻す。
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    /// 鳴らす準備をする。止めたばかりのマイクが音声の出力を離すまで、少しの間は失敗する。
    func open() async throws {
        if isReady { return try engine.start() }
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .spokenAudio, options: .duckOthers)
        for attempt in 1... {
            do {
                try session.setActive(true)
                break
            } catch where attempt < 10 {
                try await Task.sleep(for: .milliseconds(100))
            }
        }
        try engine.start()
    }

    /// 48 kHz・モノラル・little-endian PCM16 の音声を、今の再生に続ける。先に `open` しておく。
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
        if !isReady { close() }
    }
}
