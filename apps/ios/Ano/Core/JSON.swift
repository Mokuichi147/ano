import Foundation

/// 形の決まっていない JSON。設定とイベントに使う。
enum JSON: Codable, Equatable, Sendable {
    case null
    case bool(Bool)
    case int(Int64)
    case number(Double)
    case string(String)
    case array([JSON])
    case object([String: JSON])

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() { self = .null }
        else if let value = try? container.decode(Bool.self) { self = .bool(value) }
        else if let value = try? container.decode(Int64.self) { self = .int(value) }
        else if let value = try? container.decode(Double.self) { self = .number(value) }
        else if let value = try? container.decode(String.self) { self = .string(value) }
        else if let value = try? container.decode([JSON].self) { self = .array(value) }
        else { self = .object(try container.decode([String: JSON].self)) }
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let value): try container.encode(value)
        case .int(let value): try container.encode(value)
        case .number(let value): try container.encode(value)
        case .string(let value): try container.encode(value)
        case .array(let value): try container.encode(value)
        case .object(let value): try container.encode(value)
        }
    }

    /// オブジェクトの項目。無ければ `.null`。`.null` を入れると項目を消す。
    subscript(key: String) -> JSON {
        get {
            if case .object(let fields) = self { return fields[key] ?? .null }
            return .null
        }
        set {
            var fields: [String: JSON] = [:]
            if case .object(let existing) = self { fields = existing }
            fields[key] = newValue == .null ? nil : newValue
            self = .object(fields)
        }
    }

    var string: String? { if case .string(let value) = self { value } else { nil } }
    var bool: Bool? { if case .bool(let value) = self { value } else { nil } }
    var int: Int? { if case .int(let value) = self { Int(value) } else { nil } }
    var array: [JSON] { if case .array(let value) = self { value } else { [] } }

    static func parse(_ text: String) -> JSON? {
        try? JSONDecoder().decode(JSON.self, from: Data(text.utf8))
    }

    /// 画面で読むための文字列。長い項目は、ano が `{"truncated", "preview"}` にして送る。
    var readable: String {
        if self["truncated"].bool == true, let preview = self["preview"].string { return preview + "…（省略）" }
        if let string {
            // tool の引数と結果は、JSON を文字列にしたものが多い。
            if let parsed = JSON.parse(string) {
                switch parsed {
                case .object, .array: return parsed.readable
                default: break
                }
            }
            return string
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(self)).map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    var oneLine: String {
        let text = readable.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        return text.count > 120 ? text.prefix(120) + "…" : text
    }
}
