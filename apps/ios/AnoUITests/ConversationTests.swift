import XCTest

/// 模擬サーバー（fake_server.py）につなぎ、接続の設定から会話までを通して操作する。
///
/// 実機からは、この Mac のアドレスで模擬サーバーを起動し、同じ値を
/// `TEST_RUNNER_ANO_TEST_SERVER=192.168.x.x:18234` として xcodebuild に渡す。
@MainActor
final class ConversationTests: XCTestCase {
    private let app = XCUIApplication()
    private let given = ProcessInfo.processInfo.environment["ANO_TEST_SERVER"]
    private var server: String { given ?? "127.0.0.1:18234" }

    override func setUp() async throws {
        continueAfterFailure = false
        // 接続先の指定があるときは確かめない。実機では、テスト側にもローカルネットワークの許可が要るため。
        if given == nil {
            let url = URL(string: "http://\(server)/v1/models")!
            guard (try? await URLSession.shared.data(from: url)) != nil else {
                throw XCTSkip("fake_server.py を起動してください")
            }
        }
        app.launch()
    }

    func testFromSetupToConversation() throws {
        if !app.navigationBars["接続先とモデル"].waitForExistence(timeout: 20) {
            app.buttons["メニュー"].tap()
            app.buttons["設定"].tap()
            app.buttons["接続先とモデル"].tap()
        }
        let address = app.textFields["address"]
        XCTAssertTrue(address.waitForExistence(timeout: 10))
        // 2 回目からは、前に保存した接続先が入っている。
        if (address.value as? String)?.contains(server) != true {
            address.tap()
            address.typeText(server)
        }
        app.buttons["接続してモデルの一覧を取得"].tap()
        XCTAssertTrue(app.staticTexts["2 件のモデルがあります"].waitForExistence(timeout: 20))
        shoot("1 接続")
        app.buttons["保存"].tap()
        if app.buttons["完了"].waitForExistence(timeout: 3) { app.buttons["完了"].tap() }

        app.buttons["新しい会話"].firstMatch.tap()
        let writes = app.switches["ファイルの書き込みを許可"]
        XCTAssertTrue(writes.waitForExistence(timeout: 10))
        if writes.value as? String == "0" { writes.switches.firstMatch.tap() }
        app.buttons["毎回確認する"].firstMatch.exists ? () : chooseAsk()
        shoot("2 新しい会話")
        app.buttons["開始"].tap()

        say("自己紹介をして")
        XCTAssertTrue(app.staticTexts["以上で、今日の報告を終わります。"].waitForExistence(timeout: 20))
        shoot("3 返答")

        say("write のテスト")
        XCTAssertTrue(app.staticTexts["tool の結果を受け取りました。作業はこれで完了です。"].waitForExistence(timeout: 20))
        XCTAssertTrue(app.images["完了"].exists)
        XCTAssertFalse(app.images["未実行"].exists)
        shoot("4 書き込み")

        say("fetch のテスト")
        let allow = app.buttons["許可"]
        XCTAssertTrue(allow.waitForExistence(timeout: 20))
        shoot("5 承認")
        allow.tap()
        XCTAssertTrue(app.staticTexts["許可しました"].waitForExistence(timeout: 20))
        XCTAssertTrue(app.buttons["送信"].waitForExistence(timeout: 30))

        say("slow な返答")
        let stop = app.buttons["停止"]
        XCTAssertTrue(stop.waitForExistence(timeout: 10))
        stop.tap()
        XCTAssertTrue(app.staticTexts["停止しました"].waitForExistence(timeout: 10))
        shoot("6 停止")

        // 起動し直しても、会話が残っている。
        app.terminate()
        app.launch()
        let saved = app.staticTexts["自己紹介をして"].firstMatch
        XCTAssertTrue(saved.waitForExistence(timeout: 20))
        shoot("7 一覧")
        saved.tap()
        XCTAssertTrue(app.staticTexts["slow な返答"].waitForExistence(timeout: 10))
        shoot("8 開き直した会話")
    }

    func testTheWebPanelShowsTheSettings() {
        XCTAssertTrue(app.buttons["メニュー"].waitForExistence(timeout: 20))
        if app.buttons["後で"].exists { app.buttons["後で"].tap() }
        app.buttons["メニュー"].tap()
        app.buttons["ホームと詳細設定"].tap()
        let web = app.webViews.firstMatch
        XCTAssertTrue(web.buttons["設定"].waitForExistence(timeout: 30))
        web.buttons["設定"].tap()
        XCTAssertTrue(web.buttons["保存"].waitForExistence(timeout: 20))
        shoot("9 Web の設定")
    }

    private func chooseAsk() {
        app.buttons.matching(NSPredicate(format: "label CONTAINS '確認が必要な操作'")).firstMatch.tap()
        app.buttons["毎回確認する"].firstMatch.tap()
    }

    private func say(_ text: String) {
        let composer = app.descendants(matching: .any)["composer"].firstMatch
        XCTAssertTrue(composer.waitForExistence(timeout: 10))
        XCTAssertTrue(app.buttons["送信"].waitForExistence(timeout: 20))
        composer.tap()
        composer.typeText(text)
        app.buttons["送信"].tap()
    }

    private func shoot(_ name: String) {
        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }
}
