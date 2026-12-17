import UIKit

/// 裏へ回っても、実行中のターンを iOS が許す間だけ（30 秒ほど）続ける。
@MainActor
final class Background {
    static let shared = Background()
    private var task: UIBackgroundTaskIdentifier = .invalid

    func watch() {
        let center = NotificationCenter.default
        center.addObserver(forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { Background.shared.enter() }
        }
        center.addObserver(forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated { Background.shared.end() }
        }
    }

    private func enter() {
        NativeBridge.shared.enterBackground()
        guard task == .invalid else { return }
        task = UIApplication.shared.beginBackgroundTask(withName: "ano") {
            MainActor.assumeIsolated { Background.shared.end() }
        }
    }

    private func end() {
        guard task != .invalid else { return }
        UIApplication.shared.endBackgroundTask(task)
        task = .invalid
    }
}
