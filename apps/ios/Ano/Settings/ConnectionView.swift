import SwiftUI

/// 接続先とモデル。
struct ConnectionView: View {
    var isSetup = false
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @State private var connection = Connection()
    @State private var key = ""
    @State private var models: [String] = []
    @State private var status: String?
    @State private var working = false
    @State private var problem: String?

    var body: some View {
        Form {
            Section {
                Picker("種類", selection: $connection.kind) {
                    ForEach(Connection.Kind.allCases) { Text($0.label).tag($0) }
                }
                .pickerStyle(.segmented)
                if connection.kind == .local {
                    TextField("192.168.1.10:1234", text: $connection.address)
                        .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                        .accessibilityIdentifier("address")
                    Toggle("Chat Completions API を使う", isOn: $connection.chatCompletions)
                }
                SecureField(connection.kind == .local ? "API キー（必要な場合）" : "API キー", text: $key)
                    .textContentType(.password)
            } header: {
                Text("接続先")
            } footer: {
                switch connection.kind {
                case .local:
                    Text("同じネットワークの LM Studio（1234）や Ollama（11434）などに接続します。サーバー側で、ほかの機器からの接続を許可してください。")
                case .openAI, .claude:
                    Text("API キーはこの端末のキーチェーンに保存します。")
                }
            }
            Section {
                TextField("モデル名", text: $connection.model)
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                if !models.isEmpty {
                    Picker("一覧から選ぶ", selection: $connection.model) {
                        if !models.contains(connection.model) { Text("—").tag(connection.model) }
                        ForEach(models, id: \.self) { Text($0).tag($0) }
                    }
                }
                Button("接続してモデルの一覧を取得") { Task { await fetchModels() } }
            } header: {
                Text("モデル")
            } footer: {
                if let status { Text(status) }
            }
        }
        .disabled(working)
        .overlay { if working { ProgressView() } }
        .navigationTitle("接続先とモデル")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            if isSetup { ToolbarItem(placement: .cancellationAction) { Button("後で") { dismiss() } } }
            ToolbarItem(placement: .confirmationAction) {
                Button("保存") {
                    Task { if await save() { dismiss() } }
                }
                .disabled(working)
            }
        }
        .task { await load() }
        .onChange(of: connection.kind) { _, kind in
            key = Keychain.load()[kind.keyName] ?? ""
            models = []
        }
        .problemAlert($problem)
    }

    private func load() async {
        do {
            let settings = try await AnoAPI.settings()
            // まだ設定が無ければ、ローカル AI から始める。
            if settings.exists { connection = Connection(values: settings.values) }
            key = Keychain.load()[connection.kind.keyName] ?? ""
        } catch {
            problem = error.localizedDescription
        }
    }

    /// 設定ファイルとキーチェーンに書き、ano を起動し直して使い始める。
    private func save() async -> Bool {
        working = true
        defer { working = false }
        do {
            let settings = try await AnoAPI.settings()
            try await AnoAPI.save(try connection.applied(to: settings.values), revision: settings.revision)
            var keys = Keychain.load()
            let key = key.trimmingCharacters(in: .whitespacesAndNewlines)
            keys[connection.kind.keyName] = key.isEmpty ? nil : key
            try Keychain.save(keys)
            try await app.restart()
            return true
        } catch {
            problem = error.localizedDescription
            return false
        }
    }

    private func fetchModels() async {
        guard await save() else { return }
        working = true
        defer { working = false }
        do {
            let listed = try await AnoAPI.models()
            models = listed ?? []
            status = listed.map { "\($0.count) 件のモデルがあります" } ?? "この接続先は一覧を返しません。モデル名を入力してください。"
            if connection.kind == .local, !models.contains(connection.model), let first = models.first {
                connection.model = first
            }
        } catch {
            status = nil
            problem = "接続できません: \(error.localizedDescription)"
        }
    }
}
