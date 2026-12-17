import SwiftUI

/// 左に会話の一覧、右に会話。iPhone では 1 つずつ表示する。
struct RootView: View {
    private enum Sheet: String, Identifiable {
        case newSession, settings, setup, web
        var id: String { rawValue }
    }

    @Environment(AppModel.self) private var app
    @State private var sheet: Sheet?
    @State private var deleting: AnoAPI.Session?

    var body: some View {
        @Bindable var app = app
        Group {
            switch app.phase {
            case .starting: ProgressView("ano を起動しています")
            case .failed(let message): failure(message)
            case .ready: main
            }
        }
        .onChange(of: app.phase, initial: true) { _, phase in
            if phase == .ready, app.needsSetup { sheet = .setup }
        }
        .sheet(item: $sheet, onDismiss: { Task { await app.refresh() } }) { sheet in
            switch sheet {
            case .newSession: NewSessionView()
            case .settings: SettingsView()
            case .setup: NavigationStack { ConnectionView(isSetup: true) }
            case .web: WebPanel()
            }
        }
        .problemAlert($app.problem)
    }

    private var main: some View {
        @Bindable var app = app
        return NavigationSplitView {
            List(selection: $app.selection) {
                ForEach(app.sessions) { session in
                    row(session)
                }
            }
            .overlay {
                if app.sessions.isEmpty {
                    ContentUnavailableView("会話がありません", systemImage: "bubble.left.and.bubble.right",
                                           description: Text("右上の鉛筆から始めます"))
                }
            }
            .navigationTitle("ano")
            .refreshable { await app.refresh() }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Menu("メニュー", systemImage: "ellipsis.circle") {
                        Button("設定", systemImage: "gearshape") { sheet = .settings }
                        Button("ホームと詳細設定", systemImage: "square.grid.2x2") { sheet = .web }
                    }
                }
                ToolbarItem(placement: .primaryAction) {
                    Button("新しい会話", systemImage: "square.and.pencil") { sheet = .newSession }
                        .keyboardShortcut("n")
                }
            }
        } detail: {
            if let id = app.selection, let session = app.sessions.first(where: { $0.id == id }) {
                ChatView(chat: app.chat(id), session: session) { deleting = session }
                    // 起動し直すと会話の状態も作り直すため、画面も作り直す。
                    .id("\(id) \(app.options?.instance ?? "")")
            } else {
                ContentUnavailableView {
                    Label("会話を選んでください", systemImage: "bubble.left.and.text.bubble.right")
                } actions: {
                    Button("新しい会話") { sheet = .newSession }.buttonStyle(.borderedProminent)
                }
            }
        }
        .confirmationDialog("この会話を削除しますか？", isPresented: .init(
            get: { deleting != nil }, set: { if !$0 { deleting = nil } }), titleVisibility: .visible, presenting: deleting
        ) { session in
            Button("削除", role: .destructive) { Task { await app.delete(session.id) } }
        } message: { _ in
            Text("保存した会話も消え、元に戻せません。作業フォルダのファイルは残ります。")
        }
    }

    private func row(_ session: AnoAPI.Session) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(session.displayTitle).lineLimit(2)
                Text("\(session.updatedAt, format: .relative(presentation: .named)) ・ \(session.folder)")
                    .font(.caption).foregroundStyle(.secondary).lineLimit(1)
            }
            Spacer()
            if session.running { ProgressView().accessibilityLabel("実行中") }
        }
        .tag(session.id)
        .swipeActions {
            Button("削除", systemImage: "trash") { deleting = session }.tint(.red)
        }
        .contextMenu {
            Button("削除", systemImage: "trash", role: .destructive) { deleting = session }
        }
    }

    private func failure(_ message: String) -> some View {
        ContentUnavailableView {
            Label("ano を起動できません", systemImage: "exclamationmark.triangle")
        } description: {
            Text(message).textSelection(.enabled)
        } actions: {
            Button("もう一度") { Task { await app.start() } }.buttonStyle(.borderedProminent)
            Button("設定ファイルを退避して既定の設定で起動") { Task { await app.setAsideConfig() } }
        }
    }
}

extension View {
    /// 失敗の理由を知らせる。
    func problemAlert(_ problem: Binding<String?>) -> some View {
        alert("エラー", isPresented: .init(get: { problem.wrappedValue != nil },
                                       set: { if !$0 { problem.wrappedValue = nil } })) {
            Button("OK") {}
        } message: {
            Text(problem.wrappedValue ?? "")
        }
    }
}
