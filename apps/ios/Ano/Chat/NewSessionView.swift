import SwiftUI

struct NewSessionView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.dismiss) private var dismiss
    @AppStorage("newSession.allowWrites") private var allowWrites = false
    @State private var folder = ""
    @State private var preset = ""
    @State private var approval = ""
    @State private var creating = false
    @State private var problem: String?

    static let approvalModes = [
        ("ask", "毎回確認する"), ("auto", "モデルが判定する"), ("allow", "すべて許可する"), ("deny", "すべて拒否する"),
    ]

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("フォルダ名（省略可）", text: $folder)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                } header: {
                    Text("作業フォルダ")
                } footer: {
                    Text("ファイルアプリの「このiPhone/iPad内 › ano › workspace」の中のフォルダです。無ければ作ります。")
                }
                Section {
                    Toggle("ファイルの書き込みを許可", isOn: $allowWrites)
                    Picker("確認が必要な操作", selection: $approval) {
                        ForEach(Self.approvalModes, id: \.0) { Text($0.1).tag($0.0) }
                    }
                } footer: {
                    Text("Web ページの取得や MCP の呼び出しなどに適用します。")
                }
                if let options = app.options, !options.presets.isEmpty {
                    Picker("プリセット", selection: $preset) {
                        Text("既定").tag("")
                        ForEach(options.presets, id: \.self) { Text($0.name).tag($0.name) }
                    }
                }
            }
            .navigationTitle("新しい会話")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("キャンセル") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) {
                    Button("開始") { Task { await create() } }.disabled(creating)
                }
            }
            .onAppear { approval = app.options?.default_approval_mode ?? "auto" }
            .problemAlert($problem)
        }
    }

    private func create() async {
        creating = true
        defer { creating = false }
        let folder = folder.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            try await app.create(.init(workspace: folder.isEmpty ? nil : folder,
                                       preset: preset.isEmpty ? nil : preset,
                                       allow_writes: allowWrites, approval_mode: approval))
            dismiss()
        } catch {
            problem = error.localizedDescription
        }
    }
}
