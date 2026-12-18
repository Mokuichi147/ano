import AnoBridge
import Foundation
import UIKit

// ano を起動し、naui の画面（web-ui を UIKit で組んだもの）に渡す。ano_main は戻らない。

let home = URL(fileURLWithPath: NSHomeDirectory())
let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    .appendingPathComponent("ano")
let documents = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
try? FileManager.default.createDirectory(at: support, withIntermediateDirectories: true)

// 以前の SwiftUI 版から上書きしたとき、その版が保存したシーンが SwiftUI のデリゲートのまま
// 復元され、naui の画面が作られずに真っ黒になる。naui で初めて起動するときに一度だけ消す。
let sceneStateMigrated = "naui.sceneStateMigrated"
if !UserDefaults.standard.bool(forKey: sceneStateMigrated) {
    if let bundle = Bundle.main.bundleIdentifier {
        let library = FileManager.default.urls(for: .libraryDirectory, in: .userDomainMask)[0]
        try? FileManager.default.removeItem(
            at: library.appendingPathComponent("Saved Application State/\(bundle).savedState"))
    }
    UserDefaults.standard.set(true, forKey: sceneStateMigrated)
}

let options: [String: Any] = [
    "container": home.path,
    "workspace": documents.appendingPathComponent("workspace").path,
    "config": support.appendingPathComponent("config.toml").path,
    "sessions": support.appendingPathComponent("web-sessions").path,
    // API キーは、ano が読む環境変数として渡す。
    "environment": Keychain.load(),
]

MainActor.assumeIsolated {
    _ = NativeBridge.shared
    Background.shared.watch()
}

let json = String(decoding: try! JSONSerialization.data(withJSONObject: options), as: UTF8.self)
ano_main(json)
