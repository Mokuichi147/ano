import XCTest
@testable import Ano

@MainActor
final class SpeechSynthesisTests: XCTestCase {
    /// 取得済みのモデルがアプリにあるときだけ、実際に合成して鳴らす。
    func testTheModelSpeaks() async throws {
        let speech = SpeechController()
        try XCTSkipIf(speech.phase == .notInstalled, "読み上げのモデルがありません")
        speech.speak("こんにちは。読み上げのテストです。")
        XCTAssertTrue(speech.isSpeaking)
        for _ in 0..<3000 where speech.isSpeaking { try await Task.sleep(for: .milliseconds(100)) }
        XCTAssertFalse(speech.isSpeaking)
        XCTAssertNil(speech.problem)
        XCTAssertEqual(speech.phase, .ready)
    }
}
