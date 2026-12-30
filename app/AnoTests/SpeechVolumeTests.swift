import AVFoundation
import XCTest
@testable import Ano

@MainActor
final class SpeechVolumeTests: XCTestCase {
    private let key = "speech.volume"
    private var saved: Any?

    override func setUp() async throws {
        saved = UserDefaults.standard.object(forKey: key)
        UserDefaults.standard.removeObject(forKey: key)
    }

    override func tearDown() async throws {
        UserDefaults.standard.set(saved, forKey: key)
    }

    func testTheVolumeIsFullUntilItIsChangedAndIsKept() {
        let speech = SpeechController()
        XCTAssertEqual(speech.volume, 1)
        speech.volume = 2.5
        XCTAssertEqual(SpeechController().volume, 2.5)
    }

    func testTheVolumeMakesTheSoundQuieterAndLouder() throws {
        let original = try peak(of: 0.1, volume: 1)
        XCTAssertEqual(original, 0.1, accuracy: 0.005)
        XCTAssertEqual(try peak(of: 0.1, volume: 0), 0, accuracy: 0.001)
        XCTAssertEqual(try peak(of: 0.1, volume: 0.5), 0.05, accuracy: 0.005)
        XCTAssertEqual(try peak(of: 0.1, volume: 3), 0.3, accuracy: 0.015)
    }

    func testALoudSoundIsNotClipped() throws {
        let loud = try peak(of: 0.8, volume: 3)
        XCTAssertGreaterThan(loud, 0.8)
        XCTAssertLessThanOrEqual(loud, 1)
    }

    /// 大きさ `amplitude` の 440 Hz の音を、端末から鳴らさずに `volume` で再生したときの最大の振幅。
    private func peak(of amplitude: Double, volume: Double) throws -> Float {
        let player = SpeechPlayer()
        let format = try XCTUnwrap(AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 1))
        try player.engine.enableManualRenderingMode(.offline, format: format, maximumFrameCount: 4096)
        player.volume = volume
        try player.engine.start()
        defer { player.engine.stop() }
        var pcm = Data()
        for index in 0..<48000 {
            let sample = Int16(amplitude * 32767 * sin(2 * .pi * 440 * Double(index) / 48000))
            withUnsafeBytes(of: sample.littleEndian) { pcm.append(contentsOf: $0) }
        }
        try player.enqueue(pcm)
        let buffer = try XCTUnwrap(AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 4096))
        var peak: Float = 0
        for round in 0..<10 {
            XCTAssertEqual(try player.engine.renderOffline(4096, to: buffer), .success)
            // 鳴り始めは、音量とリミッターが落ち着くまで見ない。
            guard round >= 4, let samples = buffer.floatChannelData?[0] else { continue }
            for index in 0..<Int(buffer.frameLength) { peak = max(peak, abs(samples[index])) }
        }
        return peak
    }
}
