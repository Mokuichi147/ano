import Foundation

/// 画面に出す失敗の理由。
struct Failure: LocalizedError {
    var message: String
    var errorDescription: String? { message }
}
