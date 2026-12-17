import SwiftUI

struct ChatView: View {
    @Bindable var chat: ChatModel
    let session: AnoAPI.Session
    let delete: () -> Void
    @Environment(SpeechController.self) private var speech
    @Environment(DictationController.self) private var dictation
    @FocusState private var writing: Bool

    var body: some View {
        @Bindable var speech = speech
        @Bindable var dictation = dictation
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 14) {
                ForEach(chat.items) { item in
                    ChatItemView(content: item.content, chat: chat)
                }
                if !chat.thinking.isEmpty {
                    ThinkingView(text: chat.thinking, live: true)
                }
                if !chat.partial.isEmpty {
                    AnswerText(text: chat.partial)
                } else if chat.running, chat.thinking.isEmpty {
                    ProgressView().accessibilityLabel("考えています")
                }
            }
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity)
            .padding()
        }
        .defaultScrollAnchor(.bottom)
        .scrollDismissesKeyboard(.interactively)
        .overlay {
            if chat.items.isEmpty, !chat.running {
                ContentUnavailableView("何をしましょうか？", systemImage: "sparkles")
            }
        }
        .safeAreaInset(edge: .bottom) { composer }
        .navigationTitle(session.displayTitle)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItemGroup(placement: .primaryAction) {
                if speech.isSpeaking {
                    Button("読み上げを止める", systemImage: "stop.circle") { speech.stop() }
                }
                Toggle(isOn: $speech.automatic) {
                    Label("返答を読み上げる", systemImage: speech.automatic ? "speaker.wave.2.fill" : "speaker.slash")
                }
                Menu("会話", systemImage: "info.circle") {
                    Section {
                        Text("モデル: \(session.model)")
                        Text("フォルダ: \(session.folder)")
                        Text(session.allow_writes ? "書き込みを許可" : "読み取り専用")
                    }
                    Button("削除", systemImage: "trash", role: .destructive, action: delete)
                }
            }
        }
        .onAppear { chat.follow() }
        .onChange(of: chat.running, initial: true) { _, running in
            // 実行中に画面がロックされると、iOS が処理を止める。
            UIApplication.shared.isIdleTimerDisabled = running
        }
        .onDisappear {
            UIApplication.shared.isIdleTimerDisabled = false
            dictation.cancel()
        }
        .problemAlert($chat.problem)
        .problemAlert($dictation.problem)
        .problemAlert($speech.problem)
    }

    private var composer: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("メッセージ", text: $chat.draft, axis: .vertical)
                .lineLimit(1...8)
                .focused($writing)
                // 聞き取り中は、認識した文章で書き換わる。
                .disabled(dictation.phase != .idle)
                .padding(.horizontal, 14).padding(.vertical, 9)
                .background(.background.secondary, in: .rect(cornerRadius: 20))
                .accessibilityIdentifier("composer")
            microphone
            if chat.running {
                Button("停止", systemImage: "stop.fill") { Task { await chat.cancel() } }
                    .keyboardShortcut(".", modifiers: .command)
                    .tint(.red)
            } else {
                Button("送信", systemImage: "arrow.up") {
                    Task {
                        await dictation.finish()
                        await chat.send()
                    }
                }
                    .keyboardShortcut(.return, modifiers: .command)
                    .disabled(chat.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.borderedProminent)
        .buttonBorderShape(.circle)
        .controlSize(.large)
        .frame(maxWidth: 760)
        .padding(.horizontal).padding(.vertical, 8)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }

    private var microphone: some View {
        Button {
            if dictation.phase == .idle { dictate() } else { Task { await dictation.finish() } }
        } label: {
            switch dictation.phase {
            case .idle: Label("音声入力", systemImage: "mic")
            case .listening: Label("音声入力を終える", systemImage: "mic.fill").symbolEffect(.pulse)
            case .preparing, .finishing: ProgressView().accessibilityLabel("音声入力を準備しています")
            }
        }
        .buttonStyle(.bordered)
        .tint(dictation.phase == .listening ? .red : nil)
        .disabled(dictation.phase == .finishing)
        .keyboardShortcut("d", modifiers: [.command, .shift])
    }

    private func dictate() {
        // 読み上げの声を聞き取らないようにする。
        speech.stop()
        writing = false
        let written = chat.draft
        dictation.start { [chat] text in chat.draft = written + text }
    }
}
