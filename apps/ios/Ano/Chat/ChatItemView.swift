import MarkdownUI
import SwiftUI

struct ChatItemView: View {
    let content: ChatItem.Content
    let chat: ChatModel
    @Environment(SpeechController.self) private var speech

    var body: some View {
        switch content {
        case .user(let text):
            Text(text)
                .textSelection(.enabled)
                .padding(.horizontal, 14).padding(.vertical, 10)
                .background(.tint.opacity(0.15), in: .rect(cornerRadius: 18))
                .frame(maxWidth: .infinity, alignment: .trailing)
                .padding(.leading, 40)
        case .assistant(let text):
            AnswerText(text: text)
                .contextMenu {
                    Button("コピー", systemImage: "doc.on.doc") { UIPasteboard.general.string = text }
                    Button("読み上げる", systemImage: "speaker.wave.2") { speech.speak(text) }
                }
        case .thinking(let text):
            ThinkingView(text: text, live: false)
        case .activity(let activity):
            ActivityView(activity: activity)
        case .approval(let approval):
            ApprovalView(approval: approval) { approved in
                Task { await chat.answer(approval.id, approved: approved) }
            }
        case .notice(let text):
            Label(text, systemImage: "info.circle").font(.footnote).foregroundStyle(.secondary)
        case .failure(let text):
            Label(text, systemImage: "exclamationmark.triangle").font(.callout).foregroundStyle(.red)
                .textSelection(.enabled)
        }
    }
}

/// モデルの文章（Markdown）。
struct AnswerText: View {
    let text: String

    var body: some View {
        Markdown(text)
            .markdownTheme(.gitHub.text { BackgroundColor(nil) })
            // 画像は読み込まない。URL にデータを載せて外へ送られるのを防ぐため。
            .markdownImageProvider(NoImages())
            .markdownInlineImageProvider(NoInlineImages())
            .textSelection(.enabled)
            .environment(\.openURL, OpenURLAction { url in
                ["http", "https", "mailto"].contains(url.scheme?.lowercased() ?? "") ? .systemAction : .discarded
            })
            .frame(maxWidth: .infinity, alignment: .leading)
    }

    private struct NoImages: ImageProvider {
        func makeImage(url: URL?) -> some View {
            Label(url?.host() ?? "画像", systemImage: "photo").font(.footnote).foregroundStyle(.secondary)
        }
    }

    private struct NoInlineImages: InlineImageProvider {
        func image(with url: URL, label: String) async throws -> Image { Image(systemName: "photo") }
    }
}

struct ThinkingView: View {
    let text: String
    let live: Bool

    var body: some View {
        DisclosureGroup {
            Text(text).font(.footnote).foregroundStyle(.secondary).textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading).padding(.top, 4)
        } label: {
            Label(live ? "考えています…" : "思考", systemImage: "brain").font(.footnote).foregroundStyle(.secondary)
        }
    }
}

/// tool の呼び出し。開くと引数と結果を表示する。
private struct ActivityView: View {
    let activity: ChatItem.Activity

    var body: some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 8) {
                if activity.arguments != .null { detail("引数", activity.arguments) }
                if let output = activity.output { detail("結果", output) }
            }
            .padding(.top, 4)
        } label: {
            HStack(spacing: 8) {
                switch activity.state {
                case .running: ProgressView().controlSize(.mini).accessibilityLabel("実行中")
                case .done: Image(systemName: "checkmark.circle").foregroundStyle(.green).accessibilityLabel("完了")
                case .refused: Image(systemName: "nosign").foregroundStyle(.orange).accessibilityLabel("未実行")
                }
                Text(activity.name).font(.footnote.monospaced())
                if activity.arguments != .null {
                    Text(activity.arguments.oneLine).font(.caption.monospaced()).foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
        }
    }

    private func detail(_ title: String, _ value: JSON) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).font(.caption2).foregroundStyle(.secondary)
            Text(value.readable).font(.caption.monospaced()).textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private struct ApprovalView: View {
    let approval: ChatItem.Approval
    let answer: (Bool) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Label("許可が必要です", systemImage: "hand.raised").font(.headline)
            Text(approval.target).font(.subheadline.monospaced())
            if approval.arguments != .null {
                // 判断の材料なので、省略せずに見せる。
                Text(approval.arguments.readable).font(.caption.monospaced()).textSelection(.enabled)
            }
            switch approval.approved {
            case nil:
                HStack {
                    Button("許可") { answer(true) }.buttonStyle(.borderedProminent)
                    Button("拒否", role: .destructive) { answer(false) }.buttonStyle(.bordered)
                }
            case true?: Label("許可しました", systemImage: "checkmark").foregroundStyle(.secondary)
            case false?: Label("拒否しました", systemImage: "xmark").foregroundStyle(.secondary)
            }
        }
        .padding()
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.orange.opacity(0.12), in: .rect(cornerRadius: 14))
    }
}
