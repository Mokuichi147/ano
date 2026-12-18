import Foundation

/// `ano web` の API（docs/web.md）。
enum AnoAPI {
    struct Session: Decodable, Identifiable, Equatable, Sendable {
        var id: String
        var title: String
        var workspace: String?
        var model: String
        var allow_writes: Bool
        var approval_mode: String
        var updated_at_unix: Double
        var running: Bool

        var displayTitle: String { title.isEmpty ? "新しい会話" : title }
        var updatedAt: Date { Date(timeIntervalSince1970: updated_at_unix) }
        var folder: String { workspace.map { ($0 as NSString).lastPathComponent } ?? "" }
    }

    struct Options: Decodable, Sendable {
        struct Preset: Decodable, Hashable, Sendable {
            var name: String
            var summary: String
        }
        var default_approval_mode: String
        var default_preset: Preset
        var presets: [Preset]
        /// 起動のたびに変わる。
        var instance: String
    }

    struct Settings: Decodable, Sendable {
        var exists: Bool
        var revision: String
        var values: JSON
    }

    struct NewSession: Encodable, Sendable {
        var workspace: String?
        var preset: String?
        var allow_writes: Bool
        var approval_mode: String?
        var create_workspace = true
    }

    static func options() async throws -> Options { try await call("GET", "/api/options") }
    static func sessions() async throws -> [Session] { try await call("GET", "/api/sessions") }
    static func create(_ session: NewSession) async throws -> Session {
        try await call("POST", "/api/sessions", body: session)
    }
    static func delete(_ session: String) async throws {
        _ = try await data("DELETE", "/api/sessions/\(session)")
    }
    static func send(_ text: String, to session: String) async throws {
        _ = try await data("POST", "/api/sessions/\(session)/messages", body: ["text": text])
    }
    static func cancel(_ session: String) async throws {
        _ = try await data("POST", "/api/sessions/\(session)/cancel")
    }
    static func answer(_ approval: String, in session: String, approved: Bool) async throws {
        _ = try await data("POST", "/api/sessions/\(session)/approvals/\(approval)", body: ["approved": approved])
    }
    static func settings() async throws -> Settings { try await call("GET", "/api/settings") }
    static func save(_ values: JSON, revision: String) async throws {
        _ = try await data("PUT", "/api/settings", body: JSON.object(["revision": .string(revision), "values": values]))
    }
    /// 既定の接続先で使えるモデル。一覧を返さない接続先では nil。
    static func models() async throws -> [String]? {
        struct Models: Decodable { var models: [String]? }
        return try await (call("GET", "/api/models") as Models).models
    }

    /// セッションのイベント。`after` の次から届く。
    static func events(_ session: String, after: String?) async throws -> AsyncThrowingStream<ServerSentEvent, Error> {
        let response = try await AnoCore.send("GET", "/api/sessions/\(session)/events",
                                              headers: after.map { ["last-event-id": $0] } ?? [:])
        guard response.status == 200 else { throw try await failure(response) }
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    var parser = ServerSentEventParser()
                    for try await bytes in response.body {
                        for event in parser.append(bytes) { continuation.yield(event) }
                    }
                    continuation.finish()
                } catch {
                    continuation.finish(throwing: error)
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    private static func call<Value: Decodable>(_ method: String, _ path: String,
                                               body: (any Encodable & Sendable)? = nil) async throws -> Value {
        try JSONDecoder().decode(Value.self, from: try await data(method, path, body: body))
    }

    private static func data(_ method: String, _ path: String,
                             body: (any Encodable & Sendable)? = nil) async throws -> Data {
        let response = try await AnoCore.send(method, path, headers: ["content-type": "application/json"],
                                              body: try body.map { try JSONEncoder().encode($0) })
        guard (200..<300).contains(response.status) else { throw try await failure(response) }
        return try await collect(response.body)
    }

    private static func collect(_ body: AsyncThrowingStream<Data, Error>) async throws -> Data {
        var data = Data()
        for try await bytes in body { data.append(bytes) }
        return data
    }

    struct Refused: LocalizedError {
        var status: Int
        var message: String
        var errorDescription: String? { message }
    }

    private static func failure(_ response: AnoCore.Response) async throws -> Error {
        let body = try await collect(response.body)
        let message = (try? JSONDecoder().decode(JSON.self, from: body))?["error"].string
        return Refused(status: response.status, message: message ?? "HTTP \(response.status)")
    }
}
