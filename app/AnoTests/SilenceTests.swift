import XCTest
@testable import Ano

@MainActor
final class SilenceTests: XCTestCase {
    func testEndsAPauseAfterTheLastWord() {
        var silence = Silence(pause: 2, patience: 30)
        silence.begin(at: 100)
        silence.hear("今日", at: 105)
        silence.hear("今日の天気", at: 106)
        // 同じ文がまた届いても、計り直さない。
        silence.hear("今日の天気", at: 107.5)
        XCTAssertFalse(silence.isOver(at: 107.9))
        XCTAssertTrue(silence.isOver(at: 108))
    }

    func testWaitsLongerForTheFirstWord() {
        var silence = Silence(pause: 2, patience: 30)
        silence.begin(at: 100)
        silence.hear(" ", at: 100)
        XCTAssertFalse(silence.isOver(at: 129))
        XCTAssertTrue(silence.isOver(at: 130))
    }

    /// マイクを開けないときも必ず終わりを知らせ、やめたあとすぐに始め直せる。
    func testEveryListeningEnds() async {
        let dictation = DictationController {
            try await Task.sleep(for: .milliseconds(50))
            throw Failure(message: "マイクが見つかりません。")
        }
        var ends: [String] = []
        dictation.start { _ in } ended: { ends.append("1:\($0 ?? "nil")") }
        dictation.cancel()
        dictation.start { _ in } ended: { ends.append("2:\($0 ?? "nil")") }
        await dictation.settled()
        XCTAssertEqual(ends, ["1:nil", "2:nil"])
        XCTAssertEqual(dictation.phase, .idle)
        XCTAssertEqual(dictation.problem, "マイクが見つかりません。")
    }

    func testRepliesAreReadOnTheVoicePageOnlyWithAModel() {
        let speech = SpeechController()
        let automatic = speech.automatic
        defer { speech.automatic = automatic }
        speech.automatic = false
        XCTAssertFalse(speech.reads)
        speech.conversing = true
        XCTAssertEqual(speech.reads, speech.phase != .notInstalled)
        XCTAssertTrue(UIApplication.shared.isIdleTimerDisabled)
        // 保存した設定は変えない。
        XCTAssertFalse(UserDefaults.standard.bool(forKey: "speech.automatic"))
        speech.conversing = false
        XCTAssertFalse(speech.reads)
        XCTAssertFalse(UIApplication.shared.isIdleTimerDisabled)
    }
}
