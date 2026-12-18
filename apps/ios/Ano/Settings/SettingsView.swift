import IrodoriServerCore
import SwiftUI
import UniformTypeIdentifiers

struct SettingsView: View {
    @Environment(SpeechController.self) private var speech
    @Environment(\.dismiss) private var dismiss
    @State private var importing = false

    var body: some View {
        @Bindable var speech = speech
        NavigationStack {
            Form {
                Section {
                    NavigationLink("接続先とモデル") { ConnectionView() }
                }
                Section {
                    model
                    Toggle("返答を自動で読み上げる", isOn: $speech.automatic)
                } header: {
                    Text("読み上げ")
                } footer: {
                    Text("音声はこの端末の中で合成します。モデルの取得には約 1.5 GB の通信と空き容量が必要です。")
                }
                Section {
                    Picker("声", selection: $speech.voice) {
                        ForEach(speech.voices, id: \.name) { voice in
                            Text("\(voice.name)（\(voice.description)）").tag(voice.name)
                        }
                        if !speech.voices.contains(where: { $0.name == speech.voice }) {
                            Text("\(speech.voice)（見つかりません）").tag(speech.voice)
                        }
                    }
                    Button("参照音声を追加…") { importing = true }
                    TextField("話し方の指示（例: 落ち着いた話し方。）", text: $speech.instructions)
                    LabeledContent("速さ \(speech.speed, format: .number.precision(.fractionLength(1)))") {
                        Slider(value: $speech.speed, in: 0.5...2, step: 0.1) { Text("速さ") }
                    }
                    if speech.isSpeaking {
                        Button("止める") { speech.stop() }
                    } else {
                        Button("試しに読み上げる") { speech.speak("こんにちは。anoです。今日は何をしましょうか。") }
                            .disabled(speech.phase == .notInstalled)
                    }
                } footer: {
                    Text("参照音声には、使用許可のある 3〜10 秒ほどの音声を使ってください。参照音声のある声では、返答の途中から文ごとに読み始めます。無い声では、返答が終わってからまとめて読みます。ファイルアプリの「ano › Voices」にも置けます。")
                }
            }
            .navigationTitle("設定")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完了") { dismiss() } } }
            .onAppear { speech.refreshVoices() }
            .fileImporter(isPresented: $importing, allowedContentTypes: [.audio]) { result in
                if case .success(let url) = result { speech.addVoice(from: url) }
            }
            .problemAlert($speech.problem)
        }
    }

    @ViewBuilder private var model: some View {
        switch speech.phase {
        case .notInstalled:
            Button("モデルを取得（約 1.5 GB）") { speech.prepare() }
        case .idle:
            LabeledContent("モデル", value: "取得済み")
            Button("読み込む") { speech.prepare() }
        case .downloading(let fraction):
            ProgressView(value: fraction) {
                Text("取得しています \(fraction, format: .percent.precision(.fractionLength(0)))")
            }
            Button("中止", role: .destructive) { speech.cancelPreparation() }
        case .loading:
            HStack(spacing: 10) {
                ProgressView()
                Text("読み込んでいます（初回は数分かかります）")
            }
        case .ready:
            LabeledContent("モデル", value: "使えます")
        case .failed(let message):
            Label(message, systemImage: "exclamationmark.triangle").foregroundStyle(.red)
            Button("もう一度") { speech.prepare() }
        }
    }
}
