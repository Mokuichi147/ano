import SwiftUI
import WebKit

/// `ano web` の画面。専用の画面をまだ作っていない、ホームとすべての設定に使う。
struct WebPanel: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            AnoWebView()
                .ignoresSafeArea(edges: .bottom)
                .navigationTitle("ホームと詳細設定")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button("閉じる") { dismiss() } } }
        }
        .interactiveDismissDisabled()
    }
}

private struct AnoWebView: UIViewRepresentable {
    static let origin = "ano://app"

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.setURLSchemeHandler(context.coordinator, forURLScheme: "ano")
        configuration.websiteDataStore = .nonPersistent()
        let view = WKWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = context.coordinator
        view.uiDelegate = context.coordinator
        view.allowsBackForwardNavigationGestures = true
        view.load(URLRequest(url: URL(string: Self.origin + "/")!))
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {}

    static func dismantleUIView(_ view: WKWebView, coordinator: Coordinator) {
        view.stopLoading()
        coordinator.stopAll()
    }

    @MainActor
    final class Coordinator: NSObject, WKURLSchemeHandler, WKNavigationDelegate, WKUIDelegate {
        private var tasks: [ObjectIdentifier: Task<Void, Never>] = [:]

        func stopAll() {
            tasks.values.forEach { $0.cancel() }
            tasks = [:]
        }

        // MARK: ページの要求を ano に渡す

        func webView(_ webView: WKWebView, start task: any WKURLSchemeTask) {
            let key = ObjectIdentifier(task)
            tasks[key] = Task { [weak self] in
                // 止められた後の task に触れると例外になるため、そのたびに確かめる。
                let running = { self?.tasks[key] != nil }
                do {
                    let request = task.request
                    guard let url = request.url else { throw URLError(.badURL) }
                    var path = url.path(percentEncoded: true)
                    if path.isEmpty { path = "/" }
                    if let query = url.query(percentEncoded: true) { path += "?" + query }
                    var headers = ["host": "localhost"]
                    for (name, value) in request.allHTTPHeaderFields ?? [:] {
                        // ano は http のページからの要求だけを受けるので、このページの Origin を読み替える。
                        // ほかの Origin（スペースの枠など）はそのまま渡し、ano に断らせる。
                        headers[name.lowercased()] = value == AnoWebView.origin ? "http://localhost" : value
                    }
                    let response = try await AnoCore.send(request.httpMethod ?? "GET", path, headers: headers,
                                                          body: Self.body(of: request))
                    guard running(), let head = HTTPURLResponse(
                        url: url, statusCode: response.status, httpVersion: "HTTP/1.1",
                        headerFields: response.headers) else { return }
                    task.didReceive(head)
                    for try await bytes in response.body {
                        guard running() else { return }
                        task.didReceive(bytes)
                    }
                    guard running() else { return }
                    task.didFinish()
                } catch {
                    if running() { task.didFailWithError(error) }
                }
                self?.tasks[key] = nil
            }
        }

        func webView(_ webView: WKWebView, stop task: any WKURLSchemeTask) {
            tasks.removeValue(forKey: ObjectIdentifier(task))?.cancel()
        }

        private static func body(of request: URLRequest) -> Data? {
            if let body = request.httpBody { return body }
            guard let stream = request.httpBodyStream else { return nil }
            stream.open()
            defer { stream.close() }
            var data = Data()
            var buffer = [UInt8](repeating: 0, count: 16 * 1024)
            while case let count = stream.read(&buffer, maxLength: buffer.count), count > 0 {
                data.append(buffer, count: count)
            }
            return data
        }

        // MARK: 移動と確認

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction) async -> WKNavigationActionPolicy {
            guard let url = action.request.url else { return .cancel }
            if url.scheme == "ano" || url.scheme == "about" { return .allow }
            // 外部のページは、利用者が押したリンクだけを Safari で開く。
            if action.navigationType == .linkActivated, ["http", "https", "mailto"].contains(url.scheme ?? "") {
                await UIApplication.shared.open(url)
            }
            return .cancel
        }

        func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                     for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
            // 新しいタブの代わりに、この画面で開く（左端からのスワイプで戻れる）。
            if let url = action.request.url {
                if url.scheme == "ano" {
                    webView.load(action.request)
                } else if action.navigationType == .linkActivated, ["http", "https", "mailto"].contains(url.scheme ?? "") {
                    UIApplication.shared.open(url)
                }
            }
            return nil
        }

        func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                     initiatedByFrame frame: WKFrameInfo) async {
            _ = await ask(webView, message, cancellable: false)
        }

        func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                     initiatedByFrame frame: WKFrameInfo) async -> Bool {
            await ask(webView, message, cancellable: true)
        }

        private func ask(_ webView: WKWebView, _ message: String, cancellable: Bool) async -> Bool {
            var presenter = webView.window?.rootViewController
            while let next = presenter?.presentedViewController { presenter = next }
            guard let presenter else { return false }
            return await withCheckedContinuation { continuation in
                let alert = UIAlertController(title: nil, message: message, preferredStyle: .alert)
                if cancellable {
                    alert.addAction(.init(title: "キャンセル", style: .cancel) { _ in continuation.resume(returning: false) })
                }
                alert.addAction(.init(title: "OK", style: .default) { _ in continuation.resume(returning: true) })
                presenter.present(alert, animated: true)
            }
        }
    }
}
