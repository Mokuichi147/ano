import UIKit
import XCTest
@testable import Ano

@MainActor
final class KeyboardDictationTests: XCTestCase {
    private final class Field: UITextView {
        var holdsFocus = true
        override var isFirstResponder: Bool { holdsFocus }
    }

    private var dictating = false
    private var sent: [String] = []
    /// 音声入力を止めた・始めた順。
    private var steps: [String] = []
    /// 止めたときに、聞き取った文が書き戻される。
    private var writeBack: () -> Void = {}
    private let field = Field()
    private let defaults = UserDefaults(suiteName: "KeyboardDictationTests")!

    private func make(sends: Bool = true) -> KeyboardDictation {
        let dictation = KeyboardDictation(defaults: defaults, dictation: Dictation(
            isRunning: { [unowned self] in dictating },
            stop: { [unowned self] in dictating = false; steps.append("止める「\(field.text!)」"); writeBack() },
            start: { [unowned self] in dictating = true; steps.append("始める「\(field.text!)」") }
        ))
        dictation.sends = sends
        dictation.pause = 2
        dictation.focus(1, true)
        dictation.finished = { [unowned self] text, _ in sent.append(text) }
        return dictation
    }

    private func type(_ text: String, _ dictation: KeyboardDictation, at now: TimeInterval) {
        field.text = text
        dictation.changed(field, at: now)
    }

    /// 送ったあとの始め直しを終わらせる。
    private func settle(_ dictation: KeyboardDictation, from now: TimeInterval) {
        for step in 1...24 { dictation.check(at: now + Double(step) * 0.05) }
    }

    override func tearDown() async throws { defaults.removePersistentDomain(forName: "KeyboardDictationTests") }

    func testTheClockStartsAgainWithEveryCharacter() {
        let dictation = make()
        dictating = true
        for (index, text) in ["明", "明日", "明日の", "明日の会", "明日の会議"].enumerated() {
            type(text, dictation, at: 10 + Double(index) * 1.9)
            dictation.check(at: 11.8 + Double(index) * 1.9)
        }
        XCTAssertEqual(sent, [])
        // 同じ文字が入り直しただけでは、計り直さない。
        type("明日の会議", dictation, at: 19)
        dictation.check(at: 19.5)
        XCTAssertEqual(sent, [])
        dictation.check(at: 19.7)
        XCTAssertEqual(sent, ["明日の会議"])
    }

    func testSpeakingGoesOnAfterSending() {
        let dictation = make()
        dictating = true
        for (index, text) in ["資料をまとめて", "それと、田中さんにも", "はい", "はい"].enumerated() {
            let now = 10 + Double(index) * 10
            type(text, dictation, at: now)
            dictation.check(at: now + 2)
            XCTAssertEqual(field.text, "")
            settle(dictation, from: now + 2)
            XCTAssertTrue(dictating)
        }
        XCTAssertEqual(sent, ["資料をまとめて", "それと、田中さんにも", "はい", "はい"])
        XCTAssertEqual(steps.prefix(3), ["止める「資料をまとめて」", "始める「」", "止める「それと、田中さんにも」"])
        XCTAssertEqual(steps.count, 8)
    }

    func testWhatDictationWritesBackIsTakenOut() {
        let dictation = make()
        dictating = true
        // 止めたその場で書き戻し、少し遅れてもう一度書き戻す。
        writeBack = { [unowned self] in type("資料をまとめて。", dictation, at: 12) }
        type("資料をまとめて", dictation, at: 10)
        dictation.check(at: 12)
        XCTAssertEqual(field.text, "")
        type("資料をまとめて。", dictation, at: 12.05)
        settle(dictation, from: 12)
        XCTAssertEqual(field.text, "")
        XCTAssertTrue(dictating)
        dictation.check(at: 20)
        XCTAssertEqual(sent, ["資料をまとめて"])
    }

    func testItStartsAgainWhenStoppingCameLate() {
        let dictation = make()
        dictating = true
        type("資料をまとめて", dictation, at: 10)
        dictation.check(at: 12)
        dictation.check(at: 12.15)
        XCTAssertTrue(dictating)
        // 遅れて届いた中止が、始めたばかりの音声入力を止めて書き戻す。
        dictating = false
        type("資料をまとめて", dictation, at: 12.2)
        settle(dictation, from: 12.2)
        XCTAssertTrue(dictating)
        XCTAssertEqual(field.text, "")
        XCTAssertEqual(steps.count, 3)
        type("それと", dictation, at: 14)
        dictation.check(at: 16)
        XCTAssertEqual(sent, ["資料をまとめて", "それと"])
    }

    func testTheSameSentenceSpokenAgainIsSentAgain() {
        let dictation = make()
        dictating = true
        type("もう一度お願いします", dictation, at: 10)
        dictation.check(at: 12)
        XCTAssertEqual(field.text, "")
        settle(dictation, from: 12)
        type("もう", dictation, at: 40)
        type("もう一度お願いします", dictation, at: 41)
        dictation.check(at: 43)
        XCTAssertEqual(sent, ["もう一度お願いします", "もう一度お願いします"])
    }

    func testWhatCouldNotBeSentIsSentWithTheNextWords() {
        let dictation = make()
        dictating = true
        type("資料をまとめて", dictation, at: 10)
        dictation.check(at: 12)
        dictation.replacing(1)
        XCTAssertFalse(dictating)
        field.text = "資料をまとめて"
        dictation.replaced(1, at: 12)
        settle(dictation, from: 12)
        XCTAssertTrue(dictating)
        // 戻った文だけでは、送り直さない。
        dictation.check(at: 20)
        XCTAssertEqual(sent, ["資料をまとめて"])
        XCTAssertEqual(field.text, "資料をまとめて")
        type("資料をまとめてそれと", dictation, at: 21)
        dictation.check(at: 23)
        XCTAssertEqual(sent, ["資料をまとめて", "資料をまとめてそれと"])
    }

    func testTheSendButtonGoesOnOnlyWhenItSendsByItself() {
        let dictation = make()
        dictating = true
        dictation.replacing(1)
        dictation.replaced(1)
        XCTAssertTrue(dictating)
        dictation.sends = false
        dictation.replacing(1)
        dictation.replaced(1)
        XCTAssertFalse(dictating)
        dictation.sends = true
        dictation.replacing(1)
        dictation.replaced(1)
        XCTAssertFalse(dictating)
    }

    func testStoppingTheMicrophoneSendsTheRestUnlessItStartsAgain() {
        let dictation = make()
        dictating = true
        type("資料を", dictation, at: 10)
        dictating = false
        dictation.check(at: 10.2)
        // 言語を切り替えると、いったん止まってまた始まる。
        dictating = true
        dictation.check(at: 10.9)
        XCTAssertEqual(sent, [])
        dictating = false
        dictation.check(at: 11)
        // 確定で、最後の言葉が入り直す。
        type("", dictation, at: 11.1)
        type("資料を。", dictation, at: 11.1)
        dictation.check(at: 11.9)
        XCTAssertEqual(sent, [])
        dictation.check(at: 12.1)
        XCTAssertEqual(sent, ["資料を。"])
    }

    func testTypingIsNotSent() {
        let dictation = make()
        type("送ってください", dictation, at: 10)
        dictation.check(at: 20)
        dictating = true
        type("送ってください", dictation, at: 30)
        dictating = false
        dictation.check(at: 31)
        type("送ってくださいね", dictation, at: 32.2)
        dictation.check(at: 40)
        XCTAssertEqual(sent, [])
    }

    func testTheMicrophoneRestsWhileTheReplyIsRead() async {
        let dictation = make()
        dictating = true
        type("明日の天気は", dictation, at: 10)
        dictation.check(at: 12)
        settle(dictation, from: 12)
        await dictation.makeRoom(.stopping)
        XCTAssertFalse(dictating)
        dictation.check(at: 100)
        XCTAssertFalse(dictating)
        dictation.release(after: 0.2, at: 100)
        dictation.check(at: 100.1)
        XCTAssertFalse(dictating)
        settle(dictation, from: 100.2)
        XCTAssertTrue(dictating)
        type("ありがとう", dictation, at: 103)
        dictation.check(at: 105)
        XCTAssertEqual(sent, ["明日の天気は", "ありがとう"])
    }

    func testReadingWaitsForTheSentenceBeingSpoken() async {
        let dictation = make()
        dictating = true
        type("それと", dictation, at: CACurrentMediaTime() + 100)
        let room = Task { await dictation.makeRoom(.stopping) }
        try? await Task.sleep(for: .milliseconds(200))
        XCTAssertTrue(dictating)
        XCTAssertEqual(field.text, "それと")
        dictation.check(at: CACurrentMediaTime() + 103)
        await room.value
        XCTAssertEqual(sent, ["それと"])
        XCTAssertFalse(dictating)
    }

    func testPressingTheMicrophoneStopsTheReading() async {
        let dictation = make()
        var stopped = 0
        dictation.interjected = { stopped += 1 }
        dictating = true
        type("明日の天気は", dictation, at: 10)
        dictation.check(at: 12)
        await dictation.makeRoom(.stopping)
        dictating = true
        dictation.check(at: 20)
        dictation.check(at: 20.1)
        XCTAssertEqual(stopped, 1)
        dictation.release(after: 0.2, at: 20.2)
        type("もう一度", dictation, at: 21)
        dictation.check(at: 23)
        XCTAssertEqual(sent, ["明日の天気は", "もう一度"])
    }

    /// 1 文を送って、続けて聞き取っているところまで進める。
    private func listening(_ dictation: KeyboardDictation) {
        dictating = true
        type("明日の天気は", dictation, at: 10)
        dictation.check(at: 12)
        settle(dictation, from: 12)
        steps = []
        sent = []
    }

    func testThroughASpeakerItComesBackAfterTheLastSentence() async {
        let dictation = make()
        listening(dictation)
        await dictation.makeRoom(.stopping)
        XCTAssertFalse(dictating)
        dictation.release(after: 1, at: 15)
        dictation.check(at: 15.5)
        // すぐに続きを読むなら、止めたまま。
        await dictation.makeRoom(.stopping)
        dictation.check(at: 17)
        XCTAssertEqual(steps, ["止める「」"])
        dictation.release(after: 0.2, at: 80)
        settle(dictation, from: 80.2)
        XCTAssertEqual(steps, ["止める「」", "始める「」"])
        type("ありがとう", dictation, at: 82)
        dictation.check(at: 84)
        XCTAssertEqual(sent, ["ありがとう"])
    }

    func testLongReadingGoesOnWhenTheMicrophoneTimesOut() async {
        let dictation = make()
        var stopped = 0
        dictation.interjected = { stopped += 1 }
        listening(dictation)
        await dictation.makeRoom(.listening)
        dictating = false
        dictation.check(at: 44)
        dictation.check(at: 50)
        XCTAssertFalse(dictating)
        dictation.release(after: 0.2, at: 60)
        settle(dictation, from: 60.2)
        XCTAssertTrue(dictating)
        XCTAssertEqual(stopped, 0)
    }

    func testThroughHeadphonesSpeakingInterruptsTheReading() async {
        let dictation = make()
        var stopped = 0
        dictation.interjected = { stopped += 1 }
        listening(dictation)
        await dictation.makeRoom(.listening)
        type("うん", dictation, at: 14)
        dictation.check(at: 14.1)
        XCTAssertEqual(stopped, 0)
        type("ちょっと待って", dictation, at: 15)
        dictation.check(at: 15.1)
        XCTAssertEqual(stopped, 1)
        XCTAssertEqual(steps, [])
        dictation.release(after: 0.2, at: 15.2)
        dictation.check(at: 17)
        XCTAssertEqual(sent, ["ちょっと待って"])
    }

    func testStoppingTheMicrophoneDuringTheReadingSendsTheRest() async {
        let dictation = make()
        listening(dictation)
        await dictation.makeRoom(.listening)
        type("うん", dictation, at: 14)
        dictating = false
        dictation.check(at: 14.5)
        dictation.check(at: 15.6)
        XCTAssertEqual(sent, ["うん"])
        dictation.release(after: 0.2, at: 16)
        settle(dictation, from: 16.2)
        XCTAssertFalse(dictating)
    }

    func testAMicrophoneThatIsSlowToStopIsNotAPress() async {
        let dictation = make()
        var stopped = 0
        dictation.interjected = { stopped += 1 }
        listening(dictation)
        writeBack = { [unowned self] in dictating = true }
        await dictation.makeRoom(.stopping)
        dictation.check(at: 14)
        XCTAssertEqual(stopped, 0)
        dictating = false
        dictation.check(at: 14.1)
        dictating = true
        dictation.check(at: 15)
        XCTAssertEqual(stopped, 1)
    }

    func testWhatWasJustSentIsNotSentAgainAfterTheReading() async {
        let dictation = make()
        dictating = true
        type("それと", dictation, at: 10)
        writeBack = { [unowned self] in field.text = "それと" }
        dictation.check(at: 12)
        XCTAssertEqual(sent, ["それと"])
        await dictation.makeRoom(.stopping)
        field.text = "それと"
        dictation.release(after: 0.2, at: 20)
        settle(dictation, from: 20.2)
        XCTAssertEqual(field.text, "")
        XCTAssertTrue(dictating)
        type("ありがとう", dictation, at: 22)
        dictation.check(at: 24)
        XCTAssertEqual(sent, ["それと", "ありがとう"])
    }

    func testAnotherComposersTextLeavesTheDictationAlone() {
        let dictation = make()
        dictating = true
        type("資料をまとめて", dictation, at: 10)
        dictation.replacing(7)
        dictation.replaced(7, at: 10.5)
        XCTAssertEqual(steps, [])
        dictation.check(at: 12)
        XCTAssertEqual(sent, ["資料をまとめて"])
    }

    func testSendingBeforeSpeakingKeepsTheMicrophoneOn() {
        let dictation = make()
        NotificationCenter.default.post(name: UITextView.textDidBeginEditingNotification, object: field)
        dictating = true
        dictation.replacing(1)
        field.text = ""
        dictation.replaced(1, at: 10)
        dictating = false
        settle(dictation, from: 10)
        XCTAssertTrue(dictating)
        type("続きです", dictation, at: 12)
        dictation.check(at: 14)
        XCTAssertEqual(sent, ["続きです"])
    }

    func testAShortEchoIsNotSent() async {
        let dictation = make()
        dictation.isEcho = { SpeechController.isEcho($0, of: "こんにちは。今日は何をしますか。") }
        listening(dictation)
        await dictation.makeRoom(.listening)
        type("こんにちは", dictation, at: 14)
        dictation.check(at: 16.1)
        // 少し遅れて書き戻される。
        field.text = "こんにちは"
        dictation.release(after: 0.2, at: 20)
        settle(dictation, from: 20.2)
        XCTAssertEqual(field.text, "")
        XCTAssertEqual(sent, [])
    }

    func testItsOwnVoiceIsNotSent() async {
        let dictation = make()
        var echoes = 0, stopped = 0
        dictation.isEcho = { SpeechController.isEcho($0, of: "明日の東京は、晴れときどき曇りです。") }
        dictation.echoed = { echoes += 1 }
        dictation.interjected = { stopped += 1 }
        listening(dictation)
        await dictation.makeRoom(.listening)
        type("明日の東京は晴れ", dictation, at: 14)
        dictation.check(at: 14.1)
        XCTAssertEqual([echoes, stopped], [1, 0])
        XCTAssertEqual(field.text, "")
        XCTAssertFalse(dictating)
        dictation.release(after: 0.2, at: 20)
        settle(dictation, from: 20.2)
        XCTAssertTrue(dictating)
        dictation.check(at: 30)
        XCTAssertEqual(sent, [])
        XCTAssertFalse(SpeechController.isEcho("明日の大阪はどうですか", of: "明日の東京は、晴れときどき曇りです。"))
    }

    func testAMicrophoneThatWasOffStaysOff() async {
        let dictation = make()
        await dictation.makeRoom(.stopping)
        dictation.release(after: 0)
        settle(dictation, from: CACurrentMediaTime())
        XCTAssertEqual(steps, [])
    }

    func testOnlyTheComposerSends() {
        let dictation = make()
        dictating = true
        type("資料をまとめて", dictation, at: 10)
        dictation.focus(1, false)
        type("資料をまとめて。", dictation, at: 11)
        dictation.check(at: 20)
        XCTAssertEqual(sent, [])
        XCTAssertEqual(field.text, "資料をまとめて。")
    }

    func testClosingTheKeyboardOrTurningItOffDoesNotSend() {
        let dictation = make()
        dictating = true
        type("送ってください", dictation, at: 10)
        dictating = false
        field.holdsFocus = false
        dictation.check(at: 11)
        dictation.check(at: 13)
        field.holdsFocus = true
        dictation.sends = false
        dictating = true
        type("送ってください", dictation, at: 20)
        dictation.check(at: 30)
        XCTAssertEqual(sent, [])
    }
}
