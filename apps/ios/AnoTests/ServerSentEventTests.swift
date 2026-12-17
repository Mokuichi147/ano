import XCTest
@testable import Ano

final class ServerSentEventTests: XCTestCase {
    func testEventsCutAnywhere() {
        let bytes = Data(": keep-alive\n\ndata: {\"text\":\"こんにちは\"}\nid: 3\n\ndata: a\ndata: b\r\n\r\ndata: 途中".utf8)
        let expected = [ServerSentEvent(id: "3", data: "{\"text\":\"こんにちは\"}"), ServerSentEvent(id: nil, data: "a\nb")]
        for size in [1, 2, 7, bytes.count] {
            var parser = ServerSentEventParser()
            var events: [ServerSentEvent] = []
            var rest = bytes[...]
            while !rest.isEmpty {
                events += parser.append(Data(rest.prefix(size)))
                rest = rest.dropFirst(size)
            }
            XCTAssertEqual(events, expected, "\(size) バイトずつ")
        }
    }
}
