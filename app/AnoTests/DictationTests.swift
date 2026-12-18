import AVFoundation
import Speech
import XCTest
@testable import Ano

@MainActor
final class DictationTests: XCTestCase {
    func testSpokenWordsBecomeText() async throws {
        #if targetEnvironment(simulator)
        throw XCTSkip("シミュレータには音声認識がありません")
        #else
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "voice", withExtension: "wav"))
        let dictation = DictationController { try Recording(url) }
        var updates: [String] = []
        dictation.start { updates.append($0) }
        for _ in 0..<600 where dictation.phase == .preparing { try await Task.sleep(for: .milliseconds(100)) }
        // 話している途中で終える操作をしても、渡した音声は最後まで認識される。
        try await Task.sleep(for: .seconds(1))
        await dictation.finish()
        XCTAssertNil(dictation.problem)
        XCTAssertEqual(dictation.phase, .idle)
        XCTAssertTrue(dictation.text.contains("天気"), dictation.text)
        XCTAssertEqual(updates.last, dictation.text)
        #endif
    }
}

/// 音声ファイルを、マイクと同じ変換を通して渡す。
private final class Recording: VoiceSource, @unchecked Sendable {
    private let buffer: AVAudioPCMBuffer
    private let finished = AsyncStream<Void>.makeStream()
    private var input: AsyncStream<AnalyzerInput>.Continuation?

    init(_ url: URL) throws {
        let file = try AVAudioFile(forReading: url)
        buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: AVAudioFrameCount(file.length))!
        try file.read(into: buffer)
    }

    func start(format: AVAudioFormat) throws -> AsyncStream<AnalyzerInput> {
        let (stream, continuation) = AsyncStream<AnalyzerInput>.makeStream()
        input = continuation
        let converter = AVAudioConverter(from: buffer.format, to: format)!
        let tap = Microphone.tap(converter: converter, format: format, into: continuation)
        nonisolated(unsafe) let (buffer, block) = (buffer, tap)
        // マイクと同じく、メインではないスレッドから渡す。
        DispatchQueue.global().sync { block(buffer, AVAudioTime(hostTime: 0)) }
        return stream
    }

    func stop() {
        input?.finish()
        finished.continuation.finish()
    }

    func ended() async {
        for await _ in finished.stream {}
    }
}
