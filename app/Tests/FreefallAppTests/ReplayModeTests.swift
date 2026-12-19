import Foundation
import FreefallCore
import Testing
@testable import FreefallApp

/// Regression: History's "Replay in Dry-run" switched the app to Dry-run for
/// good, so every later request was only rehearsed while still saying "done".
@MainActor
@Test func replayGoesBackToTheUsersModeWhenItEnds() {
    let suite = "ai.freefall.app.replay-mode-tests"
    guard let store = UserDefaults(suiteName: suite) else { return }
    store.removePersistentDomain(forName: suite)
    defer { store.removePersistentDomain(forName: suite) }
    let state = AppState(store: store)
    state.mode = .dryRun
    state.modeAfterReplay = .background

    state.endReplay(TaskUpdated(taskID: "1", state: "active", title: "open Calculator"))
    #expect(state.mode == .dryRun)  // still replaying
    state.endReplay(TaskUpdated(taskID: "1", state: "done", title: "open Calculator"))
    #expect(state.mode == .background)
    #expect(state.modeAfterReplay == nil)

    // Someone who picked another mode during the replay keeps it.
    state.mode = .dryRun
    state.modeAfterReplay = .background
    state.mode = .guide
    state.endReplay(TaskUpdated(taskID: "2", state: "stopped", title: "open Calculator"))
    #expect(state.mode == .guide)
    #expect(state.modeAfterReplay == nil)
}
