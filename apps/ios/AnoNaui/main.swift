import AnoBridge
import Foundation
import UIKit

// ano を起動し、naui の画面（web-ui を UIKit で組んだもの）に渡す。ano_main は戻らない。

let home = URL(fileURLWithPath: NSHomeDirectory())
let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    .appendingPathComponent("ano")
let documents = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
try? FileManager.default.createDirectory(at: support, withIntermediateDirectories: true)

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
