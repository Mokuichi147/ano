import AuthenticationServices
import UIKit

/// MCP サーバーの OAuth 認可のページを、アプリに重ねたシートで開く。Safari に切り替えると
/// iOS がアプリを止め、認可のあとに戻る先（アプリの中の 127.0.0.1 の待ち受け）が消えるため。
/// 戻る先はそのループバックなので、シートは自分では閉じない。ano が接続を確かめたら画面が閉じる。
@MainActor
final class Authorization: NSObject, ASWebAuthenticationPresentationContextProviding {
    private var session: ASWebAuthenticationSession?
    /// 開くたびに増やし、前のシートの知らせを見分ける。
    private var generation = 0
    /// シートが画面から閉じられずに終わったとき（ユーザーが閉じた、開けなかった）。
    var onCancel: (() -> Void)?

    func open(_ url: URL) {
        close()
        guard anchor() != nil else {
            onCancel?()
            return
        }
        generation += 1
        let current = generation
        // 開かないスキーム: 認可のあとはループバックへ戻るので、これで終わることはない。
        let session = ASWebAuthenticationSession(url: url, callback: .customScheme("ano-oauth")) {
            [weak self] _, _ in
            Task { @MainActor in
                // 前のシートの知らせが遅れて届いても、今のログインには触れない。
                guard let self, self.generation == current, self.session != nil else { return }
                self.session = nil
                self.onCancel?()
            }
        }
        session.presentationContextProvider = self
        // Safari のログイン状態を使い、サインインし直さずに済むようにする。
        session.prefersEphemeralWebBrowserSession = false
        self.session = session
        if !session.start() {
            self.session = nil
            onCancel?()
        }
    }

    /// 画面から閉じる。ユーザーが閉じたときと違い、取り消しとは知らせない。
    func close() {
        guard let session else { return }
        self.session = nil
        session.cancel()
    }

    private func anchor() -> UIWindow? {
        let windows = UIApplication.shared.connectedScenes
            .compactMap { $0 as? UIWindowScene }
            .filter { $0.activationState == .foregroundActive }
            .flatMap(\.windows)
        return windows.first(where: \.isKeyWindow) ?? windows.first
    }

    nonisolated func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        MainActor.assumeIsolated { anchor() ?? ASPresentationAnchor() }
    }
}
