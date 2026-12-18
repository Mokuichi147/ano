import XCTest
@testable import Ano

final class ConnectionTests: XCTestCase {
    func testAddressesBecomeAPIURLs() throws {
        XCTAssertEqual(try Connection.normalized(" 192.168.1.10:1234 "), "http://192.168.1.10:1234/v1")
        XCTAssertEqual(try Connection.normalized("http://mac.local:1234/"), "http://mac.local:1234/v1")
        XCTAssertEqual(try Connection.normalized("https://example.com/api/v3/"), "https://example.com/api/v3")
        XCTAssertThrowsError(try Connection.normalized(""))
        XCTAssertThrowsError(try Connection.normalized("ftp://example.com"))
    }

    func testOtherSettingsAreKept() throws {
        let values = JSON.parse(#"{"api":{"timeout_secs":60},"agent":{"model":"old","max_tool_rounds":5},"feed":{"enabled":false}}"#)!
        var connection = Connection()
        connection.address = "10.0.0.2:1234"
        connection.model = "new"
        let applied = try connection.applied(to: values)
        XCTAssertEqual(applied, JSON.parse(#"{"api":{"timeout_secs":60,"base_url":"http://10.0.0.2:1234/v1","api_key_env":"LOCAL_AI_API_KEY"},"agent":{"model":"new","max_tool_rounds":5},"feed":{"enabled":false}}"#))
        connection.address = "http://10.0.0.2:1234/v1"
        XCTAssertEqual(Connection(values: applied), connection)

        connection.kind = .claude
        let claude = try connection.applied(to: applied)
        XCTAssertEqual(claude["api"]["base_url"], .null)
        XCTAssertEqual(Connection(values: claude).kind, .claude)
    }
}
