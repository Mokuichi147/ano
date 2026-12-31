import AVFoundation
import Foundation
import IrodoriServerCore
import IrodoriTTSV5
import Logging
import Observation
import UIKit

/// 読み上げ。tts-server の合成エンジンを、サーバーにせずこのアプリの中で動かす。
@MainActor @Observable
final class SpeechController {
    enum Phase: Equatable {
        /// モデルを取得していない。
        case notInstalled
        /// 取得済みで、まだ読み込んでいない。
        case idle
        case downloading(Double)
        case loading
        case ready
        case failed(String)
    }

    private(set) var phase: Phase
    private(set) var isSpeaking = false
    /// 届いている途中の返答がある（`reply(soFar:)` から `reply(complete:)` か `endReply()` まで）。
    private var replyOpen = false
    /// 届いた返答を自動で読み始めた（`stop()` まで）。
    private var spokeInReply = false
    /// 利用者が止めた。次の返答か読み上げまで、届く文を読まない。
    @ObservationIgnored private var interrupted = false
    /// チャット欄のどの返答のボタンから読んでいるかの番号。読んでいなければ 0。
    private(set) var speakingMessage = 0
    /// 届いた返答を自動で読んでいる間。文と文の合間に合成を待つ間も含む。チャット欄のボタンや設定から
    /// 読んでいる間は含めない（チャット欄ではそのボタンが止める）。
    var isReading: Bool { spokeInReply && (isSpeaking || replyOpen) }
    private(set) var voices: [Voice] = []
    var problem: String?

    /// 返答を自動で読み上げる。
    var automatic: Bool {
        didSet {
            UserDefaults.standard.set(automatic, forKey: "speech.automatic")
            if automatic {
                prepareIfInstalled()
                warmVoice()
            } else {
                cancelWarming()
                stop()
            }
        }
    }
    /// 音声対話の画面を開いている。その間は `automatic` がオフでも返答を読む。保存しない。
    var conversing = false {
        didSet {
            guard conversing != oldValue else { return }
            // 画面が消えると裏へ回り、聞き取りと読み上げが止まる。
            keepAwake()
            if conversing {
                prepareIfInstalled()
                warmVoice()
            } else if !automatic {
                cancelWarming()
                stop()
            }
        }
    }
    /// 届いた返答を読む。モデルが無ければ、音声対話の返答は文字だけにする。
    var reads: Bool { automatic || (conversing && hasModel) }
    /// モデルを取得してある。取得の途中や、取得に失敗したあとは含めない。
    private var hasModel: Bool {
        switch phase {
        case .notInstalled, .downloading: false
        case .failed: Self.isInstalled
        default: true
        }
    }
    /// モデルの取得と読み込みの最中。
    @ObservationIgnored private var isLoading = false { didSet { keepAwake() } }

    /// 音声対話の間とモデルの取得の間は、自動ロックしない。
    private func keepAwake() {
        UIApplication.shared.isIdleTimerDisabled = conversing || isLoading
    }
    var voice: String {
        didSet {
            UserDefaults.standard.set(voice, forKey: "speech.voice")
            warmVoice()
        }
    }
    /// 話し方の指示。空なら声ごとの指示を使う。
    var instructions: String {
        didSet {
            UserDefaults.standard.set(instructions, forKey: "speech.instructions")
            // 入力の 1 文字ごとに変わるため、打ち終えるのを待つ。
            warmVoice(after: .seconds(1))
        }
    }
    var speed: Double { didSet { UserDefaults.standard.set(speed, forKey: "speech.speed") } }
    /// 元の音に対する大きさ（1 でそのまま、最大 3）。読み上げの途中でもすぐに変わる。
    var volume: Double {
        didSet {
            UserDefaults.standard.set(volume, forKey: "speech.volume")
            player.volume = volume
        }
    }
    /// キャラクターの声。空なら設定の `voice` を使う。設定の値は書き換えず、保存もしない
    /// （起動のたびに画面がキャラクターから渡し直す）。
    var characterVoice = "" {
        didSet {
            guard characterVoice != oldValue else { return }
            warmVoice()
        }
    }
    /// 読み上げに使う声: キャラクターの声がこの端末にあればそれ、無ければ設定の声。
    /// キャラクターは端末をまたいで同じなので、別の端末で選んだ声はここに無いことがある。
    var spokenVoice: String {
        voices.contains { $0.name == characterVoice } ? characterVoice : voice
    }

    /// 鳴らし始める前に、音声入力と折り合いを付ける。
    @ObservationIgnored var makeRoom: (@MainActor (KeyboardDictation.Hold) async -> Void)?
    /// 今の読み上げで鳴らした文。
    @ObservationIgnored private var spoken = ""
    /// 読み上げの声がマイクに入った出力先（Bluetooth のスピーカーなど）。
    @ObservationIgnored private var echoing: String?
    /// その出力先で、続けて聞き取った回数。
    @ObservationIgnored private var echoes = 0

    let voicesDirectory: URL
    @ObservationIgnored private var synthesizer: IrodoriSynthesizer?
    @ObservationIgnored private var preparation: Task<IrodoriSynthesizer, Error>?
    @ObservationIgnored private var segmenter = SpeechSegmenter()
    /// 合成を待つ文。
    @ObservationIgnored private var queue: [String] = []
    @ObservationIgnored private var worker: Task<Void, Never>?
    /// 今の声と指示での空の合成。最初の返答を待たせないために先に済ませる。
    @ObservationIgnored private var warming: Task<Void, Never>?
    /// 空の合成を済ませた、声と指示。
    @ObservationIgnored private var warmedKey: String?
    @ObservationIgnored private let player = SpeechPlayer()
    @ObservationIgnored private let logger = Logger(label: "ano.speech")

    init() {
        let defaults = UserDefaults.standard
        automatic = defaults.bool(forKey: "speech.automatic")
        voice = defaults.string(forKey: "speech.voice") ?? VoiceStore.defaultVoiceName
        instructions = defaults.string(forKey: "speech.instructions") ?? ""
        speed = defaults.object(forKey: "speech.speed") as? Double ?? 1
        volume = defaults.object(forKey: "speech.volume") as? Double ?? 1
        phase = Self.isInstalled ? .idle : .notInstalled
        voicesDirectory = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Voices")
        try? FileManager.default.createDirectory(at: voicesDirectory, withIntermediateDirectories: true)
        refreshVoices()
        player.volume = volume
        player.finished = { [weak self] in self?.settle() }
        player.failed = { [weak self] in self?.stop() }
        NotificationCenter.default.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.releaseMemory() }
        }
        NotificationCenter.default.addObserver(
            forName: AVAudioSession.interruptionNotification, object: nil, queue: .main
        ) { [weak self] note in
            let began = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
                == AVAudioSession.InterruptionType.began.rawValue
            MainActor.assumeIsolated {
                guard began, let self else { return }
                // 読み上げの途中でマイクが押されたときも届く。続きの文で読み上げを始め直さない。
                if self.isSpeaking { self.interrupt() } else { self.stop() }
                self.player.letGo()
            }
        }
        // メモリが足りずにモデルを降ろしていたら、戻ったときに読み込み直す。
        NotificationCenter.default.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.reads else { return }
                self.prepareIfInstalled()
                self.warmVoice()
            }
        }
        if automatic { prepareIfInstalled() }
    }

    private static var isInstalled: Bool { ModelSetup.defaultStore().installed(.int8) != nil }

    // MARK: - モデルと声

    /// モデルを用意する。無ければ取得する（約 1.5 GB）。
    func prepare() {
        Task {
            do { _ = try await ready() } catch {}
        }
    }

    /// 取得済みのモデルを読み込む。勝手に 1.5 GB を取得しないよう、無ければ何もしない。
    private func prepareIfInstalled() {
        switch phase {
        case .idle: prepare()
        case .failed where Self.isInstalled: prepare()
        default: break
        }
    }

    private func ready() async throws -> IrodoriSynthesizer {
        if let synthesizer { return synthesizer }
        if let preparation { return try await preparation.value }
        let task = Task { try await load() }
        preparation = task
        defer { preparation = nil }
        do {
            let synthesizer = try await task.value
            self.synthesizer = synthesizer
            phase = .ready
            warmVoice()
            return synthesizer
        } catch {
            phase = error is CancellationError ? (Self.isInstalled ? .idle : .notInstalled)
                : .failed(error.localizedDescription)
            throw error
        }
    }

    /// 取得と読み込みを中止する。取得の途中でも、次は続きから始められる。
    func cancelPreparation() { preparation?.cancel() }

    private func load() async throws -> IrodoriSynthesizer {
        phase = Self.isInstalled ? .loading : .downloading(0)
        // 大きなファイルの取得中に画面が消えて止まらないようにする。
        isLoading = true
        defer { isLoading = false }
        let (model, _) = try await ModelSetup.prepare(
            folder: nil, store: ModelSetup.defaultStore(), variant: .int8, decoder: .w384,
            allowDownload: true, logger: logger
        ) { [weak self] fraction, _ in
            Task { @MainActor in
                if case .downloading = self?.phase { self?.phase = .downloading(fraction) }
            }
        }
        try Task.checkCancellation()
        phase = .loading
        let synthesizer = IrodoriSynthesizer(
            modelDirectory: model, voiceStore: VoiceStore(directory: voicesDirectory),
            // メモリの消費を抑えるため、エンジンは 1 つにする。
            options: .init(engines: 1), logger: logger)
        try await synthesizer.warmUp()
        return synthesizer
    }

    /// 使っていないモデルをメモリから降ろす。次に読み上げるときに自動で読み込む。
    private func releaseMemory() {
        guard !isSpeaking, let synthesizer else { return }
        cancelWarming()
        warmedKey = nil
        self.synthesizer = nil
        phase = .idle
        Task { await synthesizer.release() }
    }

    /// 声と指示を指定して文を合成し、音は捨てる。モデルの読み込み時のウォームアップは参照音声も指示も
    /// 使わないため、参照音声の特徴を作るモデルや、話者の分だけ長い文脈を受ける合成のモデルが、
    /// 最初の返答の合成で初めて読み込まれて待たされる。それを先に済ませる。
    private func warmVoice(after delay: Duration = .zero) {
        // モデルの読み込みが済むと呼び直される。読み上げ中や返答が届いている間は、その合成が同じことをし、
        // 文の合間に始めると次の文を待たせる。返答が終わってから続きを用意する。
        guard reads, let synthesizer, worker == nil, !replyOpen else { return }
        let key = voiceKey
        guard key != warmedKey else { return }
        cancelWarming()
        let requests = Self.warmUpTexts.map {
            SpeechRequest(text: $0, voice: spokenVoice, instructions: instructions.isEmpty ? nil : instructions)
        }
        warming = Task {
            do {
                if delay > .zero { try await Task.sleep(for: delay) }
                let start = ContinuousClock.now
                for request in requests {
                    try Task.checkCancellation()
                    for try await _ in synthesizer.synthesize(request) {}
                }
                try Task.checkCancellation()
                warmedKey = key
                logger.info("読み上げの声を用意しました", metadata: [
                    "voice": "\(requests[0].voice ?? "")", "elapsed": "\(ContinuousClock.now - start)",
                ])
            } catch {
                // 止めたときや失敗したときは、最初の読み上げで改めて読み込む。
            }
            if !Task.isCancelled { warming = nil }
        }
    }

    private func cancelWarming() {
        warming?.cancel()
        warming = nil
    }

    /// 空の合成の文。合成とデコーダーのモデルは文の長さで変わるため、返答に出る長さを一通り流す。
    /// 返答の文によくある 5 秒ほどまでの文を先にし、次に 5〜10 秒の長い文、最後に 1 秒ほどの短い文
    /// （`SpeechSegmenter` は短い文を次とまとめるため、返答の終わりくらいにしか出ない）。
    private static let warmUpTexts = [
        "こんにちは。今日もよろしくお願いします。",
        "このファイルには設定の読み込みと保存の処理があり、起動時に一度だけ読み込んで使います。",
        "はい。",
    ]

    private var voiceKey: String { "\(spokenVoice)\n\(instructions)" }

    func refreshVoices() { voices = VoiceStore(directory: voicesDirectory).list() }

    /// 参照音声（と同じ名前の .txt）を声のフォルダに加える。
    func addVoice(from source: URL) {
        let scoped = source.startAccessingSecurityScopedResource()
        defer { if scoped { source.stopAccessingSecurityScopedResource() } }
        let destination = voicesDirectory.appendingPathComponent(source.lastPathComponent)
        do {
            guard !FileManager.default.fileExists(atPath: destination.path) else {
                throw Failure(message: "「\(source.lastPathComponent)」はすでにあります")
            }
            try FileManager.default.copyItem(at: source, to: destination)
            refreshVoices()
            voice = source.deletingPathExtension().lastPathComponent
        } catch {
            problem = error.localizedDescription
        }
    }

    // MARK: - 読み上げ

    /// 新しい返答が始まる。前の読み上げは止める。
    func beginReply() {
        stop()
        interrupted = false
        segmenter = SpeechSegmenter()
        // メモリが足りずに降ろしていたら、返答を待つ間に読み込み直す。
        if reads { prepareIfInstalled() }
    }

    /// 返答が終わった（届かずに終わったときも）。鳴らしている分は最後まで鳴らす。
    func endReply() {
        if replyOpen { replyOpen = false }
        warmVoice()
    }

    /// アプリが裏へ回る。合成は背面では続けられない。
    func enterBackground() {
        cancelWarming()
        stop()
    }

    /// 利用者が止めた。この返答の残りは、届いても読まない。
    func interrupt() {
        interrupted = true
        stop()
    }

    /// 生成中の返答。参照音声のある声なら、確定した文から読み始める。
    func reply(soFar text: String) {
        // 参照音声が無い声は合成のたびに声が変わるため、返答が終わってからまとめて読む。
        guard reads, !interrupted else { return }
        // 届くたびに呼ばれる。変わったときだけ知らせるよう、同じ値は入れ直さない。
        if !replyOpen { replyOpen = true }
        guard hasReference else { return }
        enqueue(segmenter.update(text))
        markReading()
    }

    func reply(complete text: String) {
        guard reads, !interrupted else { return }
        if replyOpen { replyOpen = false }
        enqueue(hasReference ? segmenter.finish(text) : whole(text))
        markReading()
    }

    private func markReading() {
        if isSpeaking, !spokeInReply { spokeInReply = true }
    }

    /// 選んだ返答を読む。`message` は、チャット欄のどの返答のボタンから読むかの番号（ほかから読むときは 0）。
    func speak(_ text: String, message: Int = 0) {
        stop()
        interrupted = false
        var segmenter = SpeechSegmenter()
        enqueue(hasReference ? segmenter.finish(text) : whole(text))
        if isSpeaking { speakingMessage = message }
    }

    private var hasReference: Bool {
        VoiceStore(directory: voicesDirectory).resolve(spokenVoice).referenceURL != nil
    }

    /// コードブロックを除いた全文。
    private func whole(_ text: String) -> [String] {
        var segmenter = SpeechSegmenter()
        let spoken = segmenter.finish(text).joined(separator: "\n")
        return spoken.isEmpty ? [] : [spoken]
    }

    private func enqueue(_ segments: [String]) {
        queue += segments.filter { SpeechFormat.hasSpeakableText(SpeechTags.removed(from: $0)) }
        guard worker == nil, !queue.isEmpty else { return }
        // 勝手に 1.5 GB を取得しないよう、取得は設定画面からだけ始める。
        guard phase != .notInstalled else {
            queue = []
            problem = "読み上げのモデルがありません。設定から取得してください。"
            return
        }
        if !isSpeaking { spoken = "" }
        isSpeaking = true
        // 空の合成が終わるのを待たない（読み込み済みのモデルは残る）。
        cancelWarming()
        worker = Task {
            do {
                let synthesizer = try await ready()
                while !queue.isEmpty {
                    try Task.checkCancellation()
                    let text = queue.removeFirst()
                    spoken += SpeechTags.removed(from: text)
                    let request = SpeechRequest(text: text, voice: spokenVoice,
                                                instructions: instructions.isEmpty ? nil : instructions, speed: speed)
                    for try await pcm in synthesizer.synthesize(request) {
                        try Task.checkCancellation()
                        if !player.isOpen {
                            try await open()
                        }
                        try player.enqueue(pcm)
                    }
                }
                try Task.checkCancellation()
                worker = nil
                settle()
                // 空の合成を打ち切っていたら、残りの長さの文を用意する。
                warmVoice()
            } catch {
                // 止めたときは stop() が片付けている。
                guard !Task.isCancelled else { return }
                if !(error is CancellationError) { problem = "読み上げに失敗しました: \(error.localizedDescription)" }
                stop()
            }
        }
    }

    private func open() async throws {
        if reachesMicrophone { player.letGo() }
        if player.isReady {
            await makeRoom?(.listening)
            try Task.checkCancellation()
            do { return try await player.open() } catch { player.letGo() }
        }
        await makeRoom?(.stopping)
        try Task.checkCancellation()
        try await player.open()
        try Task.checkCancellation()
    }

    // MARK: - 音声入力との同時使用

    /// 音声入力を始める前に呼ぶ。続けて読み上げられるようにする。
    func shareWithMicrophone() {
        // 本体のスピーカーでは、iOS は音声入力と再生を同時にさせない。
        if automatic, !reachesMicrophone { player.makeReady() }
    }

    func microphoneEnded() {
        player.letGo()
    }

    /// 鳴らした声がマイクに入るか。
    private var reachesMicrophone: Bool {
        let outputs = AVAudioSession.sharedInstance().currentRoute.outputs
        let personal: Set<AVAudioSession.Port> = [.headphones, .bluetoothA2DP, .bluetoothHFP, .bluetoothLE, .usbAudio]
        return outputs.isEmpty || outputs.contains { !personal.contains($0.portType) || $0.uid == echoing && echoes > 1 }
    }

    /// 利用者が読み上げの言葉を繰り返しただけのこともあるので、2 回目からスピーカーとみなす。
    func heardItself() {
        let output = AVAudioSession.sharedInstance().currentRoute.outputs.first?.uid
        echoes = output == echoing ? echoes + 1 : 1
        echoing = output
    }

    /// `text` が、今の読み上げを聞き取ったものか。漢字や句読点の違いがあるので、2 文字ずつの重なりで見る。
    func isEcho(_ text: String) -> Bool { Self.isEcho(text, of: spoken) }

    static func isEcho(_ text: String, of spoken: String) -> Bool {
        func pairs(_ text: String) -> [String] {
            let letters = text.filter { !$0.isWhitespace && !$0.isPunctuation }.map(String.init)
            return zip(letters, letters.dropFirst()).map { $0 + $1 }
        }
        let heard = pairs(text), read = Set(pairs(spoken))
        return heard.count >= 3 && heard.filter(read.contains).count * 10 >= heard.count * 7
    }

    /// 合成も再生も終わっていれば、音声の出力を閉じる。
    private func settle() {
        guard worker == nil, !player.isPlaying, isSpeaking else { return }
        player.stop()
        isSpeaking = false
        if speakingMessage != 0 { speakingMessage = 0 }
    }

    func stop() {
        worker?.cancel()
        worker = nil
        queue = []
        if replyOpen { replyOpen = false }
        if spokeInReply { spokeInReply = false }
        if speakingMessage != 0 { speakingMessage = 0 }
        guard isSpeaking else { return }
        player.stop()
        isSpeaking = false
    }
}
