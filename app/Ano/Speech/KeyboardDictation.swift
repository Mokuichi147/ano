import UIKit

/// キーボードの音声入力で話した文を、言葉が途切れたら送る。送ったら音声入力を始め直すので、続けて話せる。
///
/// 途切れたかどうかは、最後の 1 文字が入ってからの時間だけで決める。手で打った文は対象にしない。
/// 音声入力中かどうかと、始め方と止め方は公開の API に無く、UIKit の中の `UIDictationController` を
/// 使う。iOS の更新で無くなったら、何も送らない。
@MainActor
final class KeyboardDictation {
    static let pauses: ClosedRange<TimeInterval> = 1...10
    static let standardPause: TimeInterval = 2
    /// 音声入力が止まってから、最後の言葉の確定と、言語の切り替えで始まり直すのを待つ秒数。
    static let settling: TimeInterval = 1
    /// 止めてから始めるまでと、始まるまでに待つ秒数。
    private static let breath: TimeInterval = 0.1
    private static let starting: TimeInterval = 0.5
    /// 黙っていると iOS が音声入力を止めるまでの約 30 秒より、少し短い秒数。
    private static let patience: TimeInterval = 25
    /// 読み上げている間に、これだけ聞き取ったら話しかけられたとみる文字数。
    private static let interjection = 6

    var sends: Bool {
        didSet {
            defaults.set(sends, forKey: "dictation.sends")
            if !sends { forget() }
        }
    }
    /// 最後の 1 文字から、この秒数だけ何も入らなければ送る。
    var pause: TimeInterval {
        didSet { defaults.set(pause, forKey: "dictation.pause") }
    }
    /// 送る文と、話した入力欄の番号。続けて話せるように、入力欄はもう空にしてある。
    var finished: ((_ text: String, _ composer: Int) -> Void)?
    /// 音声入力を始める前。始まったあとでは、音声の再生を始められない。
    var willStart: (() -> Void)?
    /// 音声入力が終わった。
    var ended: (() -> Void)?
    /// 読み上げている間に、利用者が話した。
    var interjected: (() -> Void)?
    /// 聞き取った文が、読み上げている声か。
    var isEcho: (String) -> Bool = { _ in false }
    /// 読み上げの声を聞き取った。
    var echoed: (() -> Void)?

    /// 読み上げている間の音声入力。
    enum Hold {
        /// 続ける。読み上げの声がマイクに入らないとき。
        case listening
        /// 止めて、終わったら始め直す。
        case stopping
    }

    private let defaults: UserDefaults
    private let dictation: Dictation
    /// 今カーソルがある、会話の入力欄の番号。設定などの入力欄に話した文は送らない。
    private var composer: Int?
    /// その入力欄。最初の変化で分かる。
    private var composerField: ObjectIdentifier?
    private weak var field: UITextView?
    private var seen = ""
    private var lastCharacter: TimeInterval = 0
    private var stoppedAt: TimeInterval?
    /// 送ったあと、音声入力を始め直している途中。
    private var restart: Restart?
    /// 入力欄を書き換えるために、音声入力を止めた。
    private var paused = false

    /// 話している途中で入力欄を空にすると、少し遅れて音声入力が中止され、聞き取った文が書き戻される。
    /// 先に中止して、止まってから空にし、始まったことを見届ける。
    private struct Restart {
        enum Step { case stopping, emptied, started }
        /// 書き戻されたら消す文。
        let text: String
        var step = Step.stopping
        var since: TimeInterval
        var starts = 0
    }
    private var held: Hold?
    /// 読み上げのために止めた音声入力が、止まるのを待っている。
    private var closing = false
    /// 止めたあとに書き戻されたら、始め直す前に消す文。
    private var leftover = ""
    private var releaseAt: TimeInterval?
    private var startedAt = -TimeInterval.infinity
    /// 今カーソルがある入力欄。まだ何も話していないときに使う。
    private weak var editing: UITextView?
    private var timer: Timer?

    init(defaults: UserDefaults = .standard, dictation: Dictation = .system) {
        self.defaults = defaults
        self.dictation = dictation
        sends = defaults.bool(forKey: "dictation.sends")
        let pause = defaults.object(forKey: "dictation.pause") as? TimeInterval ?? Self.standardPause
        self.pause = min(max(pause, Self.pauses.lowerBound), Self.pauses.upperBound)
        NotificationCenter.default.addObserver(
            forName: UITextView.textDidChangeNotification, object: nil, queue: nil
        ) { [weak self] note in
            let view = note.object as? UITextView
            MainActor.assumeIsolated { if let view { self?.changed(view, at: CACurrentMediaTime()) } }
        }
        NotificationCenter.default.addObserver(
            forName: UITextView.textDidBeginEditingNotification, object: nil, queue: nil
        ) { [weak self] note in
            let view = note.object as? UITextView
            MainActor.assumeIsolated { self?.editing = view }
        }
    }

    /// 返答を読み上げる前に呼ぶ。話している途中なら、その文を送るまで待つ。
    func makeRoom(_ hold: Hold) async {
        while isBusy, isSpeaking, !Task.isCancelled {
            try? await Task.sleep(for: .milliseconds(50))
        }
        guard !Task.isCancelled else { return }
        // 前の読み上げのあと、まだ戻していない。
        releaseAt = nil
        guard isBusy, held == nil || (hold == .stopping && held != .stopping) else { return }
        held = hold
        field = field ?? editing
        keepChecking()
        switch hold {
        case .listening: break
        case .stopping:
            closing = true
            // 送ったばかりの文が、まだ入力欄にあるか、これから書き戻される。
            leftover = restart?.text ?? ""
            restart = nil
            if let field { take(leftover, outOf: field) }
            let text = field?.text
            if dictation.isRunning() { dictation.stop() }
            if let field, let text, field.text != text { field.text = text }
            for _ in 0..<20 where dictation.isRunning() { try? await Task.sleep(for: .milliseconds(50)) }
            try? await Task.sleep(for: .milliseconds(100))
        }
    }

    /// 読み上げが終わった。`delay` 秒後に音声入力を元に戻す。
    func release(after delay: TimeInterval, at now: TimeInterval = CACurrentMediaTime()) {
        if held != nil { releaseAt = now + delay }
    }

    private func finishHold(_ field: UITextView, at now: TimeInterval) {
        let hold = held
        held = nil
        releaseAt = nil
        guard sends, composer != nil else { return forget() }
        guard hold != .stopping, dictation.isRunning() else {
            restart = Restart(text: leftover, step: .emptied, since: now)
            leftover = ""
            return
        }
        if isEcho(field.text) {
            seen = ""
            restart = Restart(text: field.text, since: now)
            dictation.stop()
        }
    }

    /// 読み上げている間の音声入力を見る。いつもどおり聞き取っていてよければ true。
    private func watchHold(_ hold: Hold, _ field: UITextView, at now: TimeInterval) -> Bool {
        let running = dictation.isRunning()
        // しばらく黙っていると iOS が止める。それより早ければ、利用者がマイクを押した。
        let pressed = !running && now - max(startedAt, lastCharacter) < Self.patience
        switch hold {
        case .listening:
            if restart != nil { return true }
            guard running else {
                // 残りを送って終える。
                if pressed { held = nil }
                return pressed
            }
            guard !seen.isEmpty else { return true }
            let interjects = field.text.filter(Self.isSpoken).count >= Self.interjection
            guard interjects || now - lastCharacter >= pause else { return true }
            if isEcho(field.text) {
                echoed?()
                held = .stopping
                closing = true
                leftover = field.text
                seen = ""
                dictation.stop()
                field.text = ""
                field.delegate?.textViewDidChange?(field)
                return false
            }
            guard interjects else { return true }
            held = nil
            interjected?()
            return true
        case .stopping:
            if !running { closing = false }
            // 止まる前から入っているだけなら、利用者がマイクを押したのではない。
            guard running, !closing else { return false }
            held = nil
            interjected?()
            return true
        }
    }

    private var isBusy: Bool { dictation.isRunning() || restart != nil }

    /// 話している途中か。自動で送らない入力欄では、話し終えたかが分からないので、マイクが入っている間。
    private var isSpeaking: Bool {
        guard sends, composer != nil else { return dictation.isRunning() }
        return !seen.isEmpty && field?.text.contains(where: Self.isSpoken) == true
    }

    func focus(_ composer: Int, _ focused: Bool) {
        if focused {
            self.composer = composer
            composerField = nil
        } else if self.composer == composer {
            self.composer = nil
            forget()
        }
    }

    func changed(_ view: UITextView, at now: TimeInterval) {
        guard sends, composer != nil, [nil, ObjectIdentifier(view)].contains(composerField) else { return }
        composerField = ObjectIdentifier(view)
        // 止めている間の変化は、書き戻しか、手で打った文。
        if restart != nil || held != nil, !dictation.isRunning() { return }
        // 止まった直後の変化は、最後の言葉の確定。
        let settling = view === field && stoppedAt.map { now - $0 < Self.settling } == true
        guard dictation.isRunning() || settling else { return forget() }
        if view !== field {
            forget()
            field = view
        }
        // 同じ文字が入り直しただけなら、時計は戻さない。
        if view.text != seen {
            seen = view.text
            lastCharacter = now
        }
        keepChecking()
    }

    private func keepChecking() {
        guard timer == nil else { return }
        timer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.check(at: CACurrentMediaTime()) }
        }
    }

    func check(at now: TimeInterval) {
        guard let field else { return forget() }
        if let held {
            guard field.isFirstResponder else { return forget() }
            if let releaseAt, now >= releaseAt {
                finishHold(field, at: now)
            } else if !watchHold(held, field, at: now) {
                return
            }
        }
        if restart != nil {
            guard field.isFirstResponder else { return forget() }
            goOn(field, at: now)
            if let restart, restart.step != .started || !dictation.isRunning() { return }
        }
        if dictation.isRunning() {
            stoppedAt = nil
            guard field.isFirstResponder else { return forget() }
            if now - lastCharacter >= pause { send(field, at: now) }
            return
        }
        guard let stoppedAt else {
            self.stoppedAt = now
            return
        }
        guard now - stoppedAt >= Self.settling, now - lastCharacter >= 0.5 else { return }
        // マイクを止めたときも残りを送る。キーボードを閉じたり、ほかの画面へ移ったりして
        // 止まったときは送らない。
        if field.isFirstResponder { send(field, at: now) }
        forget()
    }

    func forget() {
        timer?.invalidate()
        timer = nil
        field = nil
        seen = ""
        stoppedAt = nil
        restart = nil
        held = nil
        closing = false
        leftover = ""
        releaseAt = nil
        ended?()
    }

    private func start(at now: TimeInterval) {
        startedAt = now
        willStart?()
        dictation.start()
    }

    /// 画面の側が入力欄を書き換える前と後に呼ぶ。
    func replacing(_ composer: Int) {
        guard composer == self.composer else { return }
        paused = dictation.isRunning() || restart != nil || held != nil
        if dictation.isRunning() { dictation.stop() }
    }

    func replaced(_ composer: Int, at now: TimeInterval = CACurrentMediaTime()) {
        guard composer == self.composer else { return }
        let written = seen.isEmpty ? restart?.text ?? "" : seen
        seen = ""
        defer { paused = false }
        guard paused, sends else { return }
        held = nil
        releaseAt = nil
        // まだ何も話していなければ、カーソルのある入力欄を使う。
        field = field ?? editing
        guard let field else { return start(at: now) }
        keepChecking()
        // 送れずに戻した文は、書き戻しではないので消さない。
        let returned = Self.rest(of: field.text, after: written) != nil
        restart = Restart(text: returned ? "" : written, step: .emptied, since: now)
    }

    private func send(_ field: UITextView, at now: TimeInterval) {
        // 画面の側が書いた文だけなら送らない。送れずに戻った文を、送り続けないため。
        guard let composer, !seen.isEmpty else { return }
        let text = field.text ?? ""
        guard text.contains(where: Self.isSpoken) else { return }
        seen = ""
        if dictation.isRunning() {
            restart = Restart(text: text, since: now)
            dictation.stop()
            goOn(field, at: now)
        } else {
            take(text, outOf: field)
        }
        finished?(text, composer)
    }

    private func goOn(_ field: UITextView, at now: TimeInterval) {
        guard var next = restart else { return }
        let waited = now - next.since
        switch next.step {
        case .stopping:
            guard !dictation.isRunning() || waited >= Self.settling else { return }
            take(next.text, outOf: field)
            next.step = .emptied
            next.since = now
        case .emptied:
            guard waited >= Self.breath else { return }
            take(next.text, outOf: field)
            start(at: now)
            next.step = .started
            next.starts += 1
            next.since = now
        case .started:
            if dictation.isRunning() {
                if waited >= Self.settling { restart = nil }
                return
            }
            guard waited >= Self.starting else { return }
            take(next.text, outOf: field)
            guard next.starts < 3 else { return forget() }
            next.step = .emptied
            next.since = now
        }
        restart = next
    }

    /// 入力欄から `text` を除く。続けて入った言葉は残す。
    private func take(_ text: String, outOf field: UITextView) {
        guard text.contains(where: Self.isSpoken), let rest = Self.rest(of: field.text, after: text) else { return }
        field.text = rest
        field.delegate?.textViewDidChange?(field)
    }

    /// `text` のうち、先頭にある `sent` を除いた残り。確定のときに句読点や空白が変わるので、
    /// 文字だけで比べる。`sent` で始まらなければ nil。
    static func rest(of text: String, after sent: String) -> String? {
        var remaining = text[...]
        for character in sent where isSpoken(character) {
            guard let next = remaining.firstIndex(where: isSpoken), remaining[next] == character else { return nil }
            remaining = remaining[remaining.index(after: next)...]
        }
        return String(remaining.drop { !sent.isEmpty && !isSpoken($0) })
    }

    private static func isSpoken(_ character: Character) -> Bool {
        !character.isWhitespace && !character.isPunctuation
    }
}

/// キーボードの音声入力の状態と操作。
@MainActor
struct Dictation {
    var isRunning: @MainActor () -> Bool
    /// すぐに止める。聞き取った文は入力欄に残る。
    var stop: @MainActor () -> Void
    var start: @MainActor () -> Void

    static let system = Dictation(
        isRunning: {
            let name = NSSelectorFromString("isRunning")
            guard let type = controller, let method = class_getClassMethod(type, name) else { return false }
            typealias IsRunning = @convention(c) (AnyClass, Selector) -> Bool
            return unsafeBitCast(method_getImplementation(method), to: IsRunning.self)(type, name)
        },
        stop: { perform("cancelDictation") },
        start: { perform("startDictation") }
    )

    private static var controller: AnyClass? { NSClassFromString("UIDictationController") }

    private static func perform(_ name: String) {
        let shared = NSSelectorFromString("sharedInstance"), action = NSSelectorFromString(name)
        guard let type = controller as? NSObject.Type, type.responds(to: shared),
              let instance = type.perform(shared)?.takeUnretainedValue() as? NSObject,
              instance.responds(to: action) else { return }
        instance.perform(action)
    }
}
