import AnoBridge
import Foundation

/// アプリの中で動く ano への入口。`ano web` の API を、ソケットを使わずに呼ぶ。
enum AnoCore {
    struct StartOptions: Encodable, Sendable {
        var container: String
        var workspace: String
        var config: String
        var sessions: String
        var environment: [String: String]
    }

    struct Failure: LocalizedError {
        var message: String
        var errorDescription: String? { message }
    }

    /// ano を起動する。動いていれば、その設定で起動し直す（実行中のターンは止まる）。
    static func start(_ options: StartOptions) async throws {
        let json = String(decoding: try JSONEncoder().encode(options), as: UTF8.self)
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            // 起動が終わるまで戻らないため、Swift の並行処理のスレッドを使わない。
            DispatchQueue.global(qos: .userInitiated).async {
                guard let problem = ano_start(json) else { return continuation.resume() }
                defer { ano_string_free(problem) }
                continuation.resume(throwing: Failure(message: String(cString: problem)))
            }
        }
    }

    struct Response: Sendable {
        var status: Int
        /// 名前は小文字。
        var headers: [String: String]
        /// 購読をやめると、要求も取り消す。
        var body: AsyncThrowingStream<Data, Error>
    }

    static func send(_ method: String, _ path: String, headers: [String: String] = [:],
                     body: Data? = nil) async throws -> Response {
        let exchange = Exchange()
        let headers = String(decoding: try JSONEncoder().encode(headers), as: UTF8.self)
        return try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { continuation in
                exchange.begin(continuation)
                // 応答が終わるまで保持し、最後のコールバックで手放す。
                let context = Unmanaged.passRetained(exchange).toOpaque()
                let request = (body ?? Data()).withUnsafeBytes { bytes in
                    ano_request(method, path, headers, bytes.bindMemory(to: UInt8.self).baseAddress,
                                bytes.count, context, receive)
                }
                exchange.started(request)
            }
        } onCancel: {
            exchange.cancel()
        }
    }
}

private let receive: ano_callback = { context, kind, status, data, length in
    guard let context else { return }
    let exchange = Unmanaged<Exchange>.fromOpaque(context)
    let bytes = data.map { Data(bytes: $0, count: length) } ?? Data()
    exchange.takeUnretainedValue().receive(kind: kind, status: Int(status), data: bytes)
    if kind == ANO_END || kind == ANO_ERROR { exchange.release() }
}

/// 1 件の要求と応答。コールバックは ano のスレッドから、1 つずつ順に届く。
private final class Exchange: @unchecked Sendable {
    private let lock = NSLock()
    private var head: CheckedContinuation<AnoCore.Response, Error>?
    private var body: AsyncThrowingStream<Data, Error>.Continuation?
    private var request: UInt64?
    private var cancelled = false

    func begin(_ continuation: CheckedContinuation<AnoCore.Response, Error>) {
        lock.withLock { head = continuation }
    }

    func started(_ request: UInt64) {
        let cancelled = lock.withLock {
            self.request = request
            return self.cancelled
        }
        if cancelled { ano_cancel(request) }
    }

    func cancel() {
        let request = lock.withLock {
            cancelled = true
            return self.request
        }
        if let request { ano_cancel(request) }
    }

    func receive(kind: Int32, status: Int, data: Data) {
        switch kind {
        case ANO_HEAD:
            let headers = (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:]
            let (stream, continuation) = AsyncThrowingStream<Data, Error>.makeStream()
            continuation.onTermination = { [weak self] reason in
                if case .cancelled = reason { self?.cancel() }
            }
            let head = lock.withLock {
                body = continuation
                defer { self.head = nil }
                return self.head
            }
            head?.resume(returning: .init(status: status, headers: headers, body: stream))
        case ANO_BODY:
            lock.withLock { body }?.yield(data)
        default:
            let (head, body) = lock.withLock {
                defer { (self.head, self.body) = (nil, nil) }
                return (self.head, self.body)
            }
            body?.finish()
            head?.resume(throwing: kind == ANO_ERROR
                ? AnoCore.Failure(message: String(decoding: data, as: UTF8.self)) : CancellationError())
        }
    }
}
