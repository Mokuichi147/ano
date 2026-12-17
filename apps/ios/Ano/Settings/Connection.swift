import Foundation

/// 設定ファイルの `[api]` と `[agent].model` のうち、このアプリの画面で変えるもの。
struct Connection: Equatable {
    enum Kind: String, CaseIterable, Identifiable {
        case local, openAI, claude
        var id: String { rawValue }
        var label: String {
            switch self {
            case .local: "ローカル AI"
            case .openAI: "OpenAI"
            case .claude: "Claude"
            }
        }
        /// API キーを入れる環境変数。OpenAI のキーをほかのサーバーへ送らないよう、接続先ごとに分ける。
        var keyName: String {
            switch self {
            case .local: "LOCAL_AI_API_KEY"
            case .openAI: "OPENAI_API_KEY"
            case .claude: "ANTHROPIC_API_KEY"
            }
        }
    }

    var kind = Kind.local
    /// ローカル AI のアドレス。
    var address = ""
    /// `/v1/responses` の無いサーバー。
    var chatCompletions = false
    var model = ""

    init() {}

    init(values: JSON) {
        let api = values["api"]
        model = values["agent"]["model"].string ?? ""
        if api["wire_api"].string == "anthropic" {
            kind = .claude
        } else if let url = api["base_url"].string, URL(string: url)?.host() != "api.openai.com" {
            kind = .local
            address = url
        } else {
            kind = .openAI
        }
        chatCompletions = api["wire_api"].string == "chat_completions"
    }

    /// `values` に反映したもの。ここで扱わない項目はそのまま残す。
    func applied(to values: JSON) throws -> JSON {
        var values = values
        var api = values["api"]
        api["auth"] = .null
        api["api_key_env"] = .string(kind.keyName)
        switch kind {
        case .local:
            api["base_url"] = .string(try Self.normalized(address))
            api["wire_api"] = chatCompletions ? .string("chat_completions") : .null
        case .openAI:
            api["base_url"] = .null
            api["wire_api"] = .null
        case .claude:
            api["base_url"] = .null
            api["wire_api"] = .string("anthropic")
        }
        values["api"] = api
        var agent = values["agent"]
        let model = model.trimmingCharacters(in: .whitespacesAndNewlines)
        agent["model"] = model.isEmpty ? .null : .string(model)
        // ここで決めた接続先を既定にする。
        agent["provider"] = .null
        values["agent"] = agent
        return values
    }

    /// `192.168.1.10:1234` のような入力を、API の URL にする。
    static func normalized(_ address: String) throws -> String {
        var text = address.trimmingCharacters(in: .whitespacesAndNewlines)
        if !text.isEmpty, !text.contains("://") { text = "http://" + text }
        while text.hasSuffix("/") { text.removeLast() }
        guard let url = URL(string: text), let scheme = url.scheme, ["http", "https"].contains(scheme),
              url.host()?.isEmpty == false else {
            throw AnoCore.Failure(message: "アドレスを 192.168.1.10:1234 のように入力してください")
        }
        return url.path().isEmpty ? text + "/v1" : text
    }
}
