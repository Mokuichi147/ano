import Observation
import SwiftUI
import UIKit

/// アプリ全体の状態: ano の起動と、会話の一覧。
@MainActor @Observable
final class AppModel {
    enum Phase: Equatable {
        case starting
        case ready
        case failed(String)
    }

    private(set) var phase: Phase = .starting
    private(set) var sessions: [AnoAPI.Session] = []
    private(set) var options: AnoAPI.Options?
    /// 接続先をまだ設定していない。
    private(set) var needsSetup = false
    var selection: String?
    var problem: String?

    let speech = SpeechController()
    let dictation = DictationController()
    private var chats: [String: ChatModel] = [:]
    private var backgroundTask: UIBackgroundTaskIdentifier = .invalid

    private static let home = URL(fileURLWithPath: NSHomeDirectory())
    private static let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        .appendingPathComponent("ano")
    private static let documents = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
    private static let config = support.appendingPathComponent("config.toml")

    /// ano を起動する。
    func start() async {
        phase = .starting
        do {
            try await restart()
            phase = .ready
        } catch {
            phase = .failed(error.localizedDescription)
        }
    }

    /// 画面を保ったまま、今の設定と API キーで起動し直す。
    func restart() async throws {
        try FileManager.default.createDirectory(at: Self.support, withIntermediateDirectories: true)
        try await AnoCore.start(.init(
            container: Self.home.path,
            workspace: Self.documents.appendingPathComponent("workspace").path,
            config: Self.config.path,
            sessions: Self.support.appendingPathComponent("web-sessions").path,
            environment: Keychain.load()))
        try await load()
        needsSetup = !(try await AnoAPI.settings()).exists
    }

    /// 壊れた設定ファイルを別名にして、既定の設定で起動し直す。
    func setAsideConfig() async {
        let aside = Self.support.appendingPathComponent("config.broken-\(Int(Date().timeIntervalSince1970)).toml")
        try? FileManager.default.moveItem(at: Self.config, to: aside)
        await start()
    }

    private func load() async throws {
        let options = try await AnoAPI.options()
        if options.instance != self.options?.instance {
            // 起動し直すとイベントの番号が振り直されるため、表示中の会話も作り直す。
            chats.values.forEach { $0.close() }
            chats = [:]
        }
        self.options = options
        sessions = try await AnoAPI.sessions()
        if let selection, !sessions.contains(where: { $0.id == selection }) { self.selection = nil }
    }

    /// 一覧を読み直す。Web の画面から起動し直されていれば、会話も作り直す。
    func refresh() async {
        guard phase == .ready else { return }
        do { try await load() } catch { problem = error.localizedDescription }
    }

    func chat(_ id: String) -> ChatModel {
        if let chat = chats[id] { return chat }
        let chat = ChatModel(session: id, speech: speech) { [weak self] in await self?.refresh() }
        chats[id] = chat
        return chat
    }

    func create(_ session: AnoAPI.NewSession) async throws {
        let created = try await AnoAPI.create(session)
        try await load()
        selection = created.id
    }

    func delete(_ id: String) async {
        do {
            chats.removeValue(forKey: id)?.close()
            if selection == id { selection = nil }
            try await AnoAPI.delete(id)
        } catch {
            problem = error.localizedDescription
        }
        await refresh()
    }

    func sceneDidChange(to phase: ScenePhase) {
        switch phase {
        case .background:
            // 音声の合成と聞き取りは背面では続けられない。
            speech.stop()
            dictation.cancel()
            guard chats.values.contains(where: \.running), backgroundTask == .invalid else { return }
            // 実行中のターンのために、iOS が許す間だけ動き続ける（30 秒ほど）。
            backgroundTask = UIApplication.shared.beginBackgroundTask(withName: "ano") { [weak self] in
                MainActor.assumeIsolated { self?.endBackgroundTask() }
            }
        case .active:
            endBackgroundTask()
            Task { await refresh() }
        default:
            break
        }
    }

    private func endBackgroundTask() {
        guard backgroundTask != .invalid else { return }
        UIApplication.shared.endBackgroundTask(backgroundTask)
        backgroundTask = .invalid
    }
}
