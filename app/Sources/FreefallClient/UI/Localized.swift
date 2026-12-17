import Combine
import FreefallCore
import SwiftUI

/// The display language the views follow. Picking another one sets
/// `UIText.language` and rebuilds every view wrapped in `Localized`, so all
/// `L(...)` texts change at once, without a restart.
public final class UILanguageModel: ObservableObject {
    public static let shared = UILanguageModel()

    /// The language shown now (`.english` or `.chinese`, never `.system`).
    @Published public private(set) var shown: UILanguage = UIText.language

    /// Show `choice` (`.system` follows the Mac's preferred language).
    public func apply(_ choice: UILanguage) {
        let lang = choice.resolved()
        UIText.language = lang
        if shown != lang { shown = lang }
    }
}

/// A window's root view, rebuilt when the display language changes.
public struct Localized<Content: View>: View {
    @ObservedObject private var language = UILanguageModel.shared
    private let content: Content

    public init(@ViewBuilder _ content: () -> Content) { self.content = content() }

    public var body: some View {
        content
            .id(language.shown)
            .environment(\.locale, Locale(identifier: language.shown == .chinese ? "zh-Hans" : "en"))
    }
}
