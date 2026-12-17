import XCTest
@testable import Ano

final class SpeechSegmenterTests: XCTestCase {
    /// `text` が少しずつ伸びるときに読み上げる文。
    private func stream(_ text: String, step: Int = 1) -> [String] {
        var segmenter = SpeechSegmenter()
        var spoken: [String] = []
        for count in stride(from: 0, to: text.count, by: step) {
            spoken += segmenter.update(String(text.prefix(count)))
        }
        return spoken + segmenter.finish(text)
    }

    func testSentencesAreSpokenOnceHoweverTheyArrive() {
        let text = "今日はとてもいい天気ですね。散歩に行くのはいかがでしょうか？\nそれとも、家で本を読みますか"
        let expected = ["今日はとてもいい天気ですね。", "散歩に行くのはいかがでしょうか？", "それとも、家で本を読みますか"]
        for step in [1, 3, 10, 1000] { XCTAssertEqual(stream(text, step: step), expected, "\(step) 文字ずつ") }
    }

    func testSettledSentencesAreSpokenBeforeTheReplyEnds() {
        var segmenter = SpeechSegmenter()
        XCTAssertEqual(segmenter.update("今日はとてもいい天気ですね。"), [])
        XCTAssertEqual(segmenter.update("今日はとてもいい天気ですね。散"), ["今日はとてもいい天気ですね。"])
        XCTAssertEqual(segmenter.update("今日はとてもいい天気ですね。散歩"), [])
    }

    func testShortSentencesAreJoined() {
        XCTAssertEqual(stream("はい。わかりました。すぐに始めます。"), ["はい。わかりました。すぐに始めます。"])
    }

    func testCodeIsNotSpoken() {
        let text = "次のコードを使ってください。\n```swift\nprint(\"秘密。\")\n// 読まない。\n```\n実行すると結果が表示されます。"
        for step in [1, 4, 1000] {
            XCTAssertEqual(stream(text, step: step), ["次のコードを使ってください。", "実行すると結果が表示されます。"], "\(step) 文字ずつ")
        }
        XCTAssertEqual(stream("```\n閉じていないコード。"), [])
    }

    func testTheNextReplyStartsFresh() {
        var segmenter = SpeechSegmenter()
        _ = segmenter.finish("最初の返答はここまでです。")
        XCTAssertEqual(segmenter.finish("次の返答はここまでです。"), ["次の返答はここまでです。"])
    }
}
