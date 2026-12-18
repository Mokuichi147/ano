import AVFoundation
import Observation
import Speech

/// 音声入力。iOS の音声認識を使い、音声は端末の外へ送らない。
@MainActor @Observable
final class DictationController {
    enum Phase: Equatable {
        case idle
        /// 許可の確認と、認識に使うデータの取得。
        case preparing
        case listening
        /// 最後の言葉の確定を待っている。
        case finishing
    }

    private(set) var phase: Phase = .idle
    /// 認識した文章。話している途中の部分は、後から変わることがある。
    private(set) var text = ""
    var problem: String?

    @ObservationIgnored private var session: Task<Void, Never>?
    @ObservationIgnored private var microphone: (any VoiceSource)?
    @ObservationIgnored private let openMicrophone: @MainActor () async throws -> any VoiceSource

    /// テストでは、マイクの代わりに音声ファイルを渡す。
    init(source: @escaping @MainActor () async throws -> any VoiceSource = Microphone.open) {
        openMicrophone = source
    }

    /// 聞き取りを始める。結果は `text` に入り、変わるたびに `update` を呼ぶ。
    func start(update: @escaping @MainActor (String) -> Void) {
        guard session == nil else { return }
        phase = .preparing
        text = ""
        session = Task {
            do {
                try await listen(update)
            } catch is CancellationError {
            } catch {
                problem = error.localizedDescription
            }
            closeMicrophone()
            phase = .idle
            session = nil
        }
    }

    /// 聞き取りをやめ、最後の言葉が確定するまで待つ。
    func finish() async {
        guard let session else { return }
        if phase == .listening {
            phase = .finishing
            // 入力が終わると、認識の結果も最後まで届いて終わる。
            closeMicrophone()
        } else if phase == .preparing {
            session.cancel()
        }
        await session.value
    }

    /// 確定を待たずにやめる。
    func cancel() {
        session?.cancel()
        closeMicrophone()
    }

    private func closeMicrophone() {
        guard let microphone else { return }
        self.microphone = nil
        microphone.stop()
    }

    private func listen(_ update: @MainActor (String) -> Void) async throws {
        let source = try await openMicrophone()
        let language = Locale(identifier: Locale.preferredLanguages.first ?? "ja-JP")
        guard let locale = await DictationTranscriber.supportedLocale(equivalentTo: language) else {
            throw AnoCore.Failure(message: "この端末では、使っている言語の音声入力ができません。")
        }
        let transcriber = DictationTranscriber(locale: locale, preset: .progressiveLongDictation)
        if let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber]) {
            try await request.downloadAndInstall()
        }
        guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]) else {
            throw AnoCore.Failure(message: "音声認識を準備できませんでした。")
        }
        try Task.checkCancellation()

        let analyzer = SpeechAnalyzer(modules: [transcriber])
        microphone = source
        let input = try source.start(format: format)
        try await analyzer.start(inputSequence: input)
        try Task.checkCancellation()
        phase = .listening

        // 入力が終わったら、残りを確定させる。
        let closing = Task {
            await source.ended()
            try await analyzer.finalizeAndFinishThroughEndOfInput()
        }
        defer { closing.cancel() }
        do {
            var settled = ""
            for try await result in transcriber.results {
                try Task.checkCancellation()
                let words = String(result.text.characters)
                text = settled + words
                if result.isFinal { settled = text }
                update(text)
            }
        } catch {
            await analyzer.cancelAndFinishNow()
            throw error
        }
        try Task.checkCancellation()
    }
}

/// 認識する音声の出どころ。
protocol VoiceSource: Sendable {
    @MainActor func start(format: AVAudioFormat) throws -> AsyncStream<AnalyzerInput>
    @MainActor func stop()
    /// `stop` が呼ばれるまで待つ。
    func ended() async
}

/// マイクの音声を、認識に使う形式にして渡す。
final class Microphone: VoiceSource, @unchecked Sendable {
    private let engine = AVAudioEngine()
    private let finished = AsyncStream<Void>.makeStream()
    private var input: AsyncStream<AnalyzerInput>.Continuation?

    @MainActor
    static func open() async throws -> any VoiceSource {
        guard await AVAudioApplication.requestRecordPermission() else {
            throw AnoCore.Failure(message: "マイクを使えません。iOS の「設定 › アプリ › ano」で許可してください。")
        }
        return Microphone()
    }

    @MainActor
    func start(format: AVAudioFormat) throws -> AsyncStream<AnalyzerInput> {
        let audio = AVAudioSession.sharedInstance()
        try audio.setCategory(.record, mode: .measurement, options: .duckOthers)
        try audio.setActive(true)
        let source = engine.inputNode.outputFormat(forBus: 0)
        guard source.sampleRate > 0, source.channelCount > 0,
              let converter = AVAudioConverter(from: source, to: format) else {
            throw AnoCore.Failure(message: "マイクが見つかりません。")
        }
        converter.primeMethod = .none
        let (stream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
        input = continuation
        engine.inputNode.installTap(onBus: 0, bufferSize: 4096, format: source,
                                    block: Self.tap(converter: converter, format: format, into: continuation))
        engine.prepare()
        try engine.start()
        return stream
    }

    /// 音声のスレッドで呼ばれるため、メインアクターの外で作る。
    nonisolated static func tap(
        converter: AVAudioConverter, format: AVAudioFormat, into input: AsyncStream<AnalyzerInput>.Continuation
    ) -> AVAudioNodeTapBlock {
        { buffer, _ in
            let frames = (Double(buffer.frameLength) * format.sampleRate / buffer.format.sampleRate).rounded(.up)
            guard let converted = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames) + 16)
            else { return }
            nonisolated(unsafe) var rest: AVAudioPCMBuffer? = buffer
            var error: NSError?
            converter.convert(to: converted, error: &error) { _, status in
                defer { rest = nil }
                status.pointee = rest == nil ? .noDataNow : .haveData
                return rest
            }
            if error == nil, converted.frameLength > 0 { input.yield(AnalyzerInput(buffer: converted)) }
        }
    }

    @MainActor
    func stop() {
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        input?.finish()
        finished.continuation.finish()
        // ほかのアプリの音を戻す。
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    func ended() async {
        for await _ in finished.stream {}
    }
}
