import AVFoundation
import AnoBridge
import Foundation
import Observation
import UIKit

/// naui の画面（Rust）から呼ばれる、Swift 側の機能: 読み上げ・音声入力・キーチェーン・OAuth の認可のページ。
/// 呼び出しは `{"op": ...}` の JSON で、状態が変わると `ano_native_event` で知らせる。
@MainActor
final class NativeBridge {
    static let shared = NativeBridge()

    let speech = SpeechController()
    let dictation = DictationController()
    let keyboardDictation = KeyboardDictation()
    let authorization = Authorization()
    /// 音声対話で、何も話さないまま待つ秒数。
    private static let patience: TimeInterval = 30

    private init() {
        observeSpeech()
        observeDictation()
        keyboardDictation.finished = { [weak self] text, composer in
            self?.emit(["event": "dictated", "text": text, "composer": composer])
        }
        keyboardDictation.interjected = { [weak self] in self?.speech.interrupt() }
        keyboardDictation.willStart = { [weak self] in self?.speech.shareWithMicrophone() }
        keyboardDictation.ended = { [weak self] in self?.speech.microphoneEnded() }
        keyboardDictation.isEcho = { [weak self] in self?.speech.isEcho($0) == true }
        keyboardDictation.echoed = { [weak self] in self?.speech.heardItself() }
        speech.makeRoom = { [weak self] in
            // 音声対話で話している途中に届いた返答は、話し終えるまで待たせる。
            await self?.dictation.settled()
            await self?.keyboardDictation.makeRoom($0)
        }
        // 電話などがマイクを取ると、何も届かないまま聞き取りが残る。読み上げの途中なら、音声対話が次の
        // 聞き取りを始めないよう画面にも知らせる。
        NotificationCenter.default.addObserver(
            forName: AVAudioSession.interruptionNotification, object: nil, queue: .main
        ) { [weak self] note in
            let began = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
                == AVAudioSession.InterruptionType.began.rawValue
            MainActor.assumeIsolated {
                guard began, let self else { return }
                self.dictation.cancel()
                self.emit(["event": "interrupted"])
            }
        }
        authorization.onCancel = { [weak self] in
            self?.emit(["event": "oauth", "phase": "cancelled"])
        }
    }

    func call(_ call: [String: Any]) -> Any {
        let text = call["text"] as? String ?? ""
        switch call["op"] as? String {
        case "speech.state":
            return speechState()
        case "speech.set":
            if let automatic = call["automatic"] as? Bool { speech.automatic = automatic }
            if let voice = call["voice"] as? String { speech.voice = voice }
            if let instructions = call["instructions"] as? String { speech.instructions = instructions }
            if let speed = call["speed"] as? Double { speech.speed = speed }
            if let volume = call["volume"] as? Double { speech.volume = volume }
        case "speech.character":
            speech.characterVoice = call["voice"] as? String ?? ""
        case "speech.prepare":
            speech.prepare()
        case "speech.cancel_preparation":
            speech.cancelPreparation()
        case "speech.refresh_voices":
            speech.refreshVoices()
        case "speech.add_voice":
            if let path = call["path"] as? String {
                speech.addVoice(from: URL(fileURLWithPath: path))
                speech.refreshVoices()
            }
        case "speech.speak":
            speech.speak(text, message: call["message"] as? Int ?? 0)
        case "speech.stop":
            speech.stop()
        case "speech.interrupt":
            speech.interrupt()
        case "speech.begin_reply":
            speech.beginReply()
        case "speech.end_reply":
            speech.endReply()
        case "speech.reply":
            if call["complete"] as? Bool == true {
                speech.reply(complete: text)
            } else {
                speech.reply(soFar: text)
            }
        case "conversation.set":
            let active = call["active"] as? Bool == true
            if active {
                // 会話の入力欄のキーボードと音声入力は、マイクを取り合うので閉じる。
                keyboardDictation.forget()
                UIApplication.shared.sendAction(
                    #selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
            } else {
                dictation.cancel()
            }
            speech.conversing = active
        case "dictation.start":
            // `id` は、やめた聞き取りの知らせを次のものと取り違えないために返す。
            let id = call["id"] as? Int ?? 0
            dictation.cancel()
            dictation.start(until: Silence(pause: keyboardDictation.pause, patience: Self.patience)) {
                [weak self] text in
                self?.emit(["event": "heard", "id": id, "text": text])
            } ended: { [weak self] text in
                self?.emit(["event": "heard", "id": id, "text": text ?? "", "done": true, "failed": text == nil])
            }
        case "dictation.finish":
            Task { await dictation.finish() }
        case "dictation.cancel":
            dictation.cancel()
        case "keyboard_dictation.state":
            return [
                "sends": keyboardDictation.sends,
                "pause": keyboardDictation.pause,
                "shortest": KeyboardDictation.pauses.lowerBound,
                "longest": KeyboardDictation.pauses.upperBound,
            ]
        case "keyboard_dictation.set":
            if let sends = call["sends"] as? Bool { keyboardDictation.sends = sends }
            if let pause = call["pause"] as? Double { keyboardDictation.pause = pause }
        case "keyboard_dictation.composer":
            if let composer = call["composer"] as? Int {
                keyboardDictation.focus(composer, call["focused"] as? Bool == true)
            }
        case "keyboard_dictation.replacing":
            if let composer = call["composer"] as? Int { keyboardDictation.replacing(composer) }
        case "keyboard_dictation.replaced":
            if let composer = call["composer"] as? Int { keyboardDictation.replaced(composer) }
        case "oauth.open":
            if let url = (call["url"] as? String).flatMap(URL.init(string:)) {
                authorization.open(url)
            } else {
                emit(["event": "oauth", "phase": "cancelled"])
            }
        case "oauth.close":
            authorization.close()
        case "keychain.load":
            return Keychain.load()
        case "keychain.save":
            do {
                try Keychain.save(call["values"] as? [String: String] ?? [:])
            } catch {
                return ["error": error.localizedDescription]
            }
        default:
            break
        }
        return [String: Any]()
    }

    /// アプリが裏へ回るとき: 音声の合成と聞き取りは背面では続けられない。
    func enterBackground() {
        speech.enterBackground()
        dictation.cancel()
        keyboardDictation.forget()
        emit(["event": "background"])
    }

    // MARK: - 状態の知らせ

    private func speechState() -> [String: Any] {
        var state: [String: Any] = [
            "speaking": speech.isSpeaking,
            "reading": speech.isReading,
            "speaking_message": speech.speakingMessage,
            "automatic": speech.automatic,
            "reads": speech.reads,
            "voice": speech.voice,
            "character_voice": speech.characterVoice,
            "instructions": speech.instructions,
            "speed": speech.speed,
            "volume": speech.volume,
            "voices": speech.voices.map { ["name": $0.name, "description": $0.description] },
        ]
        switch speech.phase {
        case .notInstalled: state["phase"] = "notInstalled"
        case .idle: state["phase"] = "idle"
        case .downloading(let fraction):
            state["phase"] = "downloading"
            state["fraction"] = fraction
        case .loading: state["phase"] = "loading"
        case .ready: state["phase"] = "ready"
        case .failed(let message):
            state["phase"] = "failed"
            state["message"] = message
        }
        return state
    }

    private var dictationPhase: String {
        switch dictation.phase {
        case .idle: "idle"
        case .preparing: "preparing"
        case .listening: "listening"
        case .finishing: "finishing"
        }
    }

    /// 変わるたびに知らせる。`withObservationTracking` は 1 回だけ呼ぶので、そのたびに掛け直す。
    private func observeSpeech() {
        withObservationTracking {
            _ = speechState()
            _ = speech.problem
        } onChange: {
            Task { @MainActor [weak self] in
                guard let self else { return }
                var state = speechState()
                state["event"] = "speech"
                emit(state)
                // 続きの文が届くかもしれない間は、少し待ってからマイクを戻す。
                if !speech.isSpeaking { keyboardDictation.release(after: speech.isReading ? 1 : 0.2) }
                if let problem = speech.problem {
                    speech.problem = nil
                    emit(["event": "problem", "message": problem])
                }
                observeSpeech()
            }
        }
    }

    private func observeDictation() {
        withObservationTracking {
            _ = dictation.phase
            _ = dictation.problem
        } onChange: {
            Task { @MainActor [weak self] in
                guard let self else { return }
                emit(["event": "dictation", "phase": dictationPhase])
                if let problem = dictation.problem {
                    dictation.problem = nil
                    emit(["event": "problem", "message": problem])
                }
                observeDictation()
            }
        }
    }

    private func emit(_ event: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: event) else { return }
        ano_native_event(String(decoding: data, as: UTF8.self))
    }
}

/// Rust から呼ばれる。答えは strdup した JSON で、Rust が free する。
@_cdecl("ano_native_call")
func anoNativeCall(_ json: UnsafePointer<CChar>) -> UnsafeMutablePointer<CChar>? {
    let text = String(cString: json)
    // naui の画面はメインスレッドで動き、そこから呼ぶ。
    let answer: Data? = MainActor.assumeIsolated {
        let call = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any] ?? [:]
        return try? JSONSerialization.data(withJSONObject: NativeBridge.shared.call(call),
                                           options: [.fragmentsAllowed])
    }
    return answer.map { strdup(String(decoding: $0, as: UTF8.self)) } ?? nil
}
