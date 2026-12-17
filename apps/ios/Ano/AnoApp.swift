import SwiftUI

@main
struct AnoApp: App {
    @State private var app = AppModel()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(app)
                .environment(app.speech)
                .environment(app.dictation)
                .task { await app.start() }
                .onChange(of: scenePhase) { _, phase in app.sceneDidChange(to: phase) }
        }
    }
}
