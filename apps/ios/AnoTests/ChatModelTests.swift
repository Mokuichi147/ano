import XCTest
@testable import Ano

@MainActor
final class ChatModelTests: XCTestCase {
    private func chat(_ events: [String]) -> ChatModel {
        let chat = ChatModel(session: "x", speech: SpeechController())
        for event in events { chat.apply(JSON.parse(event)!) }
        return chat
    }

    func testAStreamedTurn() {
        let chat = chat([
            #"{"type":"user_message","text":"調べて"}"#,
            #"{"type":"turn_started"}"#,
            #"{"type":"agent","event":{"type":"local_tool_call","call_id":"a","name":"workspace_list","arguments":{"path":"."}}}"#,
            #"{"type":"agent","event":{"type":"local_tool_call","call_id":"b","name":"workspace_list","arguments":{"path":"x"}}}"#,
            #"{"type":"agent","event":{"type":"local_tool_result","call_id":"a","name":"workspace_list","output":{"entries":[]}}}"#,
            #"{"type":"delta","text":"空"}"#,
            #"{"type":"delta","text":"です"}"#,
        ])
        XCTAssertTrue(chat.running)
        XCTAssertEqual(chat.partial, "空です")
        guard case .activity(let first) = chat.items[1].content, case .activity(let second) = chat.items[2].content
        else { return XCTFail("\(chat.items)") }
        XCTAssertEqual(first.state, .done)
        XCTAssertEqual(second.state, .running)

        chat.apply(JSON.parse(#"{"type":"message","text":"空です","html":""}"#)!)
        chat.apply(JSON.parse(#"{"type":"turn_finished","usage":{},"cancelled":false}"#)!)
        XCTAssertFalse(chat.running)
        XCTAssertEqual(chat.partial, "")
        XCTAssertEqual(chat.items.last?.content, .assistant("空です"))
        // 結果の届かなかった呼び出しは、実行中のまま残さない。
        guard case .activity(let closed) = chat.items[2].content else { return XCTFail() }
        XCTAssertEqual(closed.state, .refused)
    }

    func testApprovalsAreAnsweredOrClosed() {
        let chat = chat([
            #"{"type":"approval_requested","id":"1","mcp":false,"target":"web_fetch","arguments":{"url":"https://example.com"}}"#,
            #"{"type":"approval_requested","id":"2","mcp":false,"target":"web_fetch","arguments":{}}"#,
            #"{"type":"approval_resolved","id":"1","approved":true}"#,
            #"{"type":"turn_finished","usage":{},"cancelled":true}"#,
        ])
        let answers = chat.items.compactMap { item -> Bool? in
            if case .approval(let approval) = item.content { approval.approved } else { nil }
        }
        XCTAssertEqual(answers, [true, false])
        XCTAssertEqual(chat.items.last?.content, .notice("停止しました"))
    }
}
