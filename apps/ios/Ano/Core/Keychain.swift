import Foundation
import Security

/// API キーなどの秘密。環境変数の名前と値の組で、キーチェーンに保存する。
enum Keychain {
    private static var query: [String: Any] { [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: "ano.environment",
        kSecAttrAccount as String: "default",
    ] }

    static func load() -> [String: String] {
        var query = query
        query[kSecReturnData as String] = true
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess, let data = result as? Data
        else { return [:] }
        return (try? JSONDecoder().decode([String: String].self, from: data)) ?? [:]
    }

    static func save(_ values: [String: String]) throws {
        let data = try JSONEncoder().encode(values)
        // この端末の外（バックアップからの復元先など）へは移さない。
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        var status = SecItemUpdate(query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            status = SecItemAdd(query.merging(attributes) { $1 } as CFDictionary, nil)
        }
        guard status == errSecSuccess else {
            throw AnoCore.Failure(message: "キーチェーンに保存できませんでした（\(status)）")
        }
    }
}
