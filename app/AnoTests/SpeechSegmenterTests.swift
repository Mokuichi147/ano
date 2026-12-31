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

    func testTagsAreKeptWholeAndCarriedOn() {
        let cases: [(String, [String])] = [
            // 話し方タグは次の話し方タグまで続き、音のタグは 1 回だけ。
            ("[cheerful, energetic]今日はとてもいい天気ですね。[soft breathy giggle]散歩に行くのはいかがですか？[sad, subdued]でも、もう行かなくてはいけません。 [soft breathy sigh]",
             ["[cheerful, energetic]今日はとてもいい天気ですね。",
              "[cheerful, energetic][soft breathy giggle]散歩に行くのはいかがですか？",
              "[sad, subdued]でも、もう行かなくてはいけません。 [soft breathy sigh]"]),
            // 範囲タグは文ごとに閉じ、続きで開き直す。
            ("<whisper>これは二人だけの秘密の話です。だれにも言わないでくださいね。</whisper>では、次の話に進みましょうか。",
             ["<whisper>これは二人だけの秘密の話です。</whisper>", "<whisper>だれにも言わないでくださいね。</whisper>",
              "では、次の話に進みましょうか。"]),
            // 閉じ忘れと、始まりの無い閉じタグ。
            ("これはふつうに話す文なのです。</soft><slow>ここからはゆっくりと話します",
             ["これはふつうに話す文なのです。", "<slow>ここからはゆっくりと話します</slow>"]),
            // タグだけの行。短いかどうかは、タグを除いて数える。
            ("[calm, measured narration]\nはい。\nこれからその手順をご説明しますね。\n[pause]",
             ["[calm, measured narration]\nはい。\nこれからその手順をご説明しますね。"]),
            // タグの中の記号では区切らない。タグでない括弧は待たない。
            ("[wow, really!]本当にそんなことがあるのですね。a < b と [注1] はそのまま読む文です。",
             ["[wow, really!]本当にそんなことがあるのですね。", "a < b と [注1] はそのまま読む文です。"]),
        ]
        for (text, expected) in cases {
            for step in [1, 3, 10, 1000] { XCTAssertEqual(stream(text, step: step), expected, "\(step) 文字ずつ") }
        }
    }

    func testCrossedScopesAreNested() {
        XCTAssertEqual(stream("<soft>静かに<fast>そして急いで</soft>話します</fast>"),
                       ["<soft>静かに<fast>そして急いで</fast></soft><fast>話します</fast>"])
    }

    func testTheNextReplyStartsFresh() {
        var segmenter = SpeechSegmenter()
        _ = segmenter.finish("[stern]<whisper>最初の返答はここまでです。")
        XCTAssertEqual(segmenter.finish("次の返答はここまでです。"), ["次の返答はここまでです。"])
    }
}
