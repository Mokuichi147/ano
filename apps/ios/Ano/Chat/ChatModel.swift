import Foundation
import Observation

/// 会話に並ぶもの。
struct ChatItem: Identifiable, Equatable {
    enum Content: Equatable {
        case user(String)
        case assistant(String)
        case thinking(String)
        case activity(Activity)
        case approval(Approval)
        case notice(String)
        case failure(String)
    }

    struct Activity: Equatable {
        enum State { case running, done, refused }
        var callID: String?
        var name: String
        var arguments: JSON
        var output: JSON?
        var state = State.running
    }

    struct Approval: Equatable {
        var id: String
        var target: String
        var arguments: JSON
        /// 答える前は nil。
        var approved: Bool?
    }

    var id: Int
    var content: Content
}

/// 1 つの会話。ano のイベントを読み続けて、画面に出す状態にする。
@MainActor @Observable
final class ChatModel {
    let session: String
    private(set) var items: [ChatItem] = []
    /// 生成中の文章と思考。
    private(set) var partial = ""
    private(set) var thinking = ""
    private(set) var running = false
    private(set) var loaded = false
    var draft = ""
    var problem: String?

    private let speech: SpeechController
    private let changed: @MainActor () async -> Void
    private var lastEvent: String?
    private var nextItem = 0
    private var following: Task<Void, Never>?
    /// このアプリから送った発言への返答だけを読み上げる。開き直した会話の過去の返答は読まない。
    private var sending = false
    private var speaking = false

    init(session: String, speech: SpeechController, changed: @escaping @MainActor () async -> Void = {}) {
        self.session = session
        self.speech = speech
        self.changed = changed
    }

    /// イベントを読み始める。読み始めていれば何もしない。
    func follow() {
        guard following == nil else { return }
        following = Task { [weak self] in
            while !Task.isCancelled {
                guard let self, await self.read() else { return }
                // 読み遅れで切れたときや、ano を起動し直したとき。
                try? await Task.sleep(for: .milliseconds(500))
            }
        }
    }

    func close() {
        following?.cancel()
        following = nil
        if speaking { speech.stop() }
        speaking = false
        running = false
    }

    /// 途切れるまで読む。読み直すべきなら true。
    private func read() async -> Bool {
        do {
            for try await event in try await AnoAPI.events(session, after: lastEvent) {
                guard let json = JSON.parse(event.data) else { continue }
                if json["type"].string == "closed" {
                    running = false
                    Task { await changed() }
                    return false
                }
                apply(json)
                if let id = event.id { lastEvent = id }
                loaded = true
            }
            return !Task.isCancelled
        } catch is CancellationError {
            return false
        } catch let error as AnoAPI.Refused where error.status == 404 {
            running = false
            Task { await changed() }
            return false
        } catch {
            problem = error.localizedDescription
            return !Task.isCancelled
        }
    }

    // MARK: - 操作

    func send() async {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !running else { return }
        speech.stop()
        speaking = false
        sending = true
        draft = ""
        do {
            try await AnoAPI.send(text, to: session)
        } catch {
            sending = false
            if draft.isEmpty { draft = text }
            problem = error.localizedDescription
        }
    }

    func cancel() async {
        speech.stop()
        speaking = false
        do { try await AnoAPI.cancel(session) } catch { problem = error.localizedDescription }
    }

    func answer(_ approval: String, approved: Bool) async {
        do {
            try await AnoAPI.answer(approval, in: session, approved: approved)
        } catch {
            problem = error.localizedDescription
        }
    }

    // MARK: - イベント

    func apply(_ event: JSON) {
        let text = event["text"].string ?? ""
        switch event["type"].string {
        case "reset":
            items = []
            (partial, thinking) = ("", "")
            if event["truncated"].bool == true { add(.notice("古い記録は省略しました")) }
        case "user_message":
            add(.user(text))
            if sending {
                sending = false
                speaking = true
                speech.beginReply()
            }
        case "turn_started":
            running = true
        case "delta":
            partial += text
            if speaking { speech.reply(soFar: partial) }
        case "partial":
            partial = text
            if speaking { speech.reply(soFar: partial) }
        case "reasoning":
            thinking += text
        case "reasoning_partial":
            thinking = text
        case "thinking":
            thinking = ""
            add(.thinking(text))
        case "message":
            partial = ""
            add(.assistant(text))
            if speaking { speech.reply(complete: text) }
        case "agent":
            apply(agent: event["event"])
        case "approval_requested":
            add(.approval(.init(id: event["id"].string ?? "", target: event["target"].string ?? "",
                                arguments: event["arguments"])))
        case "approval_resolved":
            update { content in
                guard case .approval(var approval) = content, approval.id == event["id"].string else { return nil }
                approval.approved = event["approved"].bool
                return .approval(approval)
            }
        case "turn_finished":
            finish(event)
        default:
            break
        }
    }

    private func apply(agent event: JSON) {
        let server = event["server_label"].string.map { $0 + " / " } ?? ""
        let name = server + (event["name"].string ?? event["tool_name"].string ?? "")
        switch event["type"].string {
        case "local_tool_call", "mcp_tool_call":
            add(.activity(.init(callID: event["call_id"].string, name: name, arguments: event["arguments"])))
        case "local_tool_result", "mcp_tool_result":
            settle(event, name: name, state: .done, output: event["output"])
        case "local_tool_blocked", "mcp_tool_blocked":
            settle(event, name: name, state: .refused, output: nil)
        case "local_tool_approval", "mcp_approval":
            guard event["approved"].bool == false else { return }
            settle(event, name: name, state: .refused, output: event["reason"] == .null ? nil : event["reason"])
        case "mcp_server_unavailable":
            add(.notice("MCP サーバー \(event["server_label"].string ?? "") に接続できません: \(event["error"].string ?? "")"))
        case "runtime_notice":
            add(.notice(event["text"].string ?? ""))
        case "context_compacted":
            add(.notice("長くなった会話を要約しました"))
        default:
            break
        }
    }

    /// 呼び出しの結果を、その呼び出しの行に入れる。
    private func settle(_ event: JSON, name: String, state: ChatItem.Activity.State, output: JSON?) {
        let callID = event["call_id"].string
        let found = update { content in
            guard case .activity(var activity) = content, activity.state == .running,
                  callID == nil ? activity.name == name : activity.callID == callID else { return nil }
            activity.state = state
            activity.output = output
            return .activity(activity)
        }
        if !found {
            add(.activity(.init(callID: callID, name: name, arguments: .null, output: output, state: state)))
        }
    }

    private func finish(_ event: JSON) {
        running = false
        speaking = false
        (partial, thinking) = ("", "")
        // 結果の届かない呼び出しと、答えの要らなくなった承認を閉じる。
        for index in items.indices {
            switch items[index].content {
            case .activity(var activity) where activity.state == .running:
                activity.state = .refused
                items[index].content = .activity(activity)
            case .approval(var approval) where approval.approved == nil:
                approval.approved = false
                items[index].content = .approval(approval)
            default:
                break
            }
        }
        if event["cancelled"].bool == true {
            add(.notice("停止しました"))
        } else if let error = event["error"].string {
            add(.failure(error))
        } else if let reason = Self.stopReasons[event["stop_reason"].string ?? ""] {
            add(.notice(reason))
        }
        Task { await changed() }
    }

    private static let stopReasons = [
        "round_limit": "実行回数の上限に達しました",
        "token_limit": "トークンの上限に達しました",
        "usage_unavailable": "使用量が取得できず停止しました",
        "no_progress": "同じ呼び出しが続いたため停止しました",
    ]

    private func add(_ content: ChatItem.Content) {
        items.append(ChatItem(id: nextItem, content: content))
        nextItem += 1
    }

    /// 新しいものから順に `change` に渡し、最初に返ってきた内容に置き換える。
    @discardableResult
    private func update(_ change: (ChatItem.Content) -> ChatItem.Content?) -> Bool {
        for index in items.indices.reversed() {
            if let content = change(items[index].content) {
                items[index].content = content
                return true
            }
        }
        return false
    }
}
