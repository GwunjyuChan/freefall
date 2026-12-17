import Foundation

/// The app's display language: English or Simplified Chinese.
///
/// Every text in the app is written in English and translated at the edge:
/// a view shows `L("Settings")`, and `L` looks the English text up in
/// `UICatalog`. A text the catalog does not know (a model's words, an app
/// name, a brain error Rustfall already translated) stays as it is.
///
/// Templates: `{}` in a catalog entry stands for any non-empty text and `{#}`
/// for a number, so `L("Paste your \(name) key")` finds "Paste your {} key".
/// A value that is itself a whole catalog text is translated too. In the
/// Chinese text, `{}` takes the values in order and `{1}`, `{2}` name one
/// when the order changes.
public enum UILanguage: String, CaseIterable, Sendable {
    /// Follow the system's preferred languages (Chinese if the first one is Chinese).
    case system
    case english = "en"
    case chinese = "zh-Hans"

    /// The language this choice shows: `.english` or `.chinese`.
    public func resolved(preferred: [String] = Locale.preferredLanguages) -> UILanguage {
        switch self {
        case .english, .chinese: return self
        case .system: return UILanguage.parse(preferred.first ?? "") ?? .english
        }
    }

    /// A language tag or locale ("en", "en-US", "zh-Hans-CN", "zh_CN", "中文");
    /// nil for anything else.
    public static func parse(_ s: String) -> UILanguage? {
        let lower = s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let base = lower.split(whereSeparator: { "-_.@".contains($0) }).first.map(String.init) ?? ""
        switch base {
        case "en", "english": return .english
        case "zh", "chinese", "中文", "简体中文": return .chinese
        default: return nil
        }
    }

    /// The tag sent to the brain in `session.create.ui_language`.
    public var code: String { self == .chinese ? "zh-Hans" : "en" }

    /// How the choice is named in Settings, in its own language.
    public var title: String {
        switch self {
        case .system: return L("System")
        case .english: return "English"
        case .chinese: return "中文"
        }
    }
}

public enum UIText {
    /// The language texts are shown in now (never `.system`). The app sets it
    /// on launch and when the user picks another one.
    nonisolated(unsafe) public static var language: UILanguage = .english

    /// `text` in `language`.
    public static func tr(_ text: String, _ language: UILanguage = UIText.language) -> String {
        guard language.resolved() == .chinese, !text.isEmpty else { return text }
        return translate(text, depth: 2) ?? text
    }

    static let lock = NSLock()
    nonisolated(unsafe) static var cache: [String: String] = [:]

    static func translate(_ text: String, depth: Int) -> String? {
        lock.lock()
        if let hit = cache[text] { lock.unlock(); return hit }
        lock.unlock()
        var out: String? = exact[text]
        if out == nil {
            for t in templates {
                guard let values = t.match(text) else { continue }
                let shown = values.map { v in depth > 0 ? (translate(v, depth: depth - 1) ?? v) : v }
                out = t.fill(shown)
                break
            }
        }
        if let out {
            lock.lock()
            if cache.count > 4000 { cache.removeAll() }
            cache[text] = out
            lock.unlock()
        }
        return out
    }

    /// Catalog entries without a placeholder, by English text.
    static let exact: [String: String] = {
        var d: [String: String] = [:]
        for (en, zh) in UICatalog.entries where !Template.hasPlaceholder(en) { d[en] = zh }
        return d
    }()

    /// Entries with placeholders, the most specific (most fixed text) first.
    static let templates: [Template] = UICatalog.entries
        .filter { Template.hasPlaceholder($0.0) }
        .map { Template(en: $0.0, zh: $0.1) }
        .sorted { $0.fixedLength > $1.fixedLength }

    struct Template {
        /// The fixed texts around the placeholders (one more than placeholders).
        let parts: [String]
        /// Per placeholder: true for `{#}` (a number only).
        let numeric: [Bool]
        let zh: String
        let fixedLength: Int

        static func hasPlaceholder(_ en: String) -> Bool { en.contains("{}") || en.contains("{#}") }

        init(en: String, zh: String) {
            var parts = [""]
            var numeric: [Bool] = []
            var rest = Substring(en)
            while !rest.isEmpty {
                if rest.hasPrefix("{}") || rest.hasPrefix("{#}") {
                    let n = rest.hasPrefix("{#}")
                    numeric.append(n)
                    parts.append("")
                    rest = rest.dropFirst(n ? 3 : 2)
                } else {
                    parts[parts.count - 1].append(rest.removeFirst())
                }
            }
            self.parts = parts
            self.numeric = numeric
            self.zh = zh
            fixedLength = parts.reduce(0) { $0 + $1.count }
        }

        static func isNumber(_ s: String) -> Bool {
            !s.isEmpty && s.allSatisfy { $0.isNumber || ".,:-+%".contains($0) } && s.contains { $0.isNumber }
        }

        /// The placeholder values when `text` fits, left to right, each non-empty.
        func match(_ text: String) -> [String]? {
            guard text.hasPrefix(parts[0]), text.hasSuffix(parts[parts.count - 1]),
                  text.count >= fixedLength + parts.count - 1 else { return nil }
            var rest = Substring(text.dropFirst(parts[0].count))
            var values: [String] = []
            for i in 1..<parts.count {
                let part = parts[i]
                if i == parts.count - 1 {
                    // The last value runs to the fixed end.
                    guard rest.count > part.count else { return nil }
                    values.append(String(rest.dropLast(part.count)))
                    return zip(values, numeric).allSatisfy { !$1 || Self.isNumber($0) } ? values : nil
                }
                // A value is at least one character, then the next fixed part.
                guard !rest.isEmpty else { return nil }
                let searchFrom = rest.index(after: rest.startIndex)
                guard let r = rest.range(of: part, range: searchFrom..<rest.endIndex) else { return nil }
                values.append(String(rest[rest.startIndex..<r.lowerBound]))
                rest = rest[r.upperBound...]
            }
            return values
        }

        /// The Chinese text with the values in: `{}` in order, `{N}` by number (from 1).
        func fill(_ values: [String]) -> String {
            var out = ""
            var next = 0
            var i = zh.startIndex
            while i < zh.endIndex {
                if zh[i] == "{", let close = zh[i...].firstIndex(of: "}") {
                    let inner = zh[zh.index(after: i)..<close]
                    if inner.isEmpty {
                        out += next < values.count ? values[next] : ""
                        next += 1
                        i = zh.index(after: close)
                        continue
                    }
                    if let n = Int(inner), n >= 1, n <= values.count {
                        out += values[n - 1]
                        i = zh.index(after: close)
                        continue
                    }
                }
                out.append(zh[i])
                i = zh.index(after: i)
            }
            return out
        }
    }
}

extension UIText {
    /// A clause shown as a sentence: translated, with the language's full stop.
    public static func sentence(_ clause: String, _ language: UILanguage = UIText.language) -> String {
        tr(clause, language) + (language.resolved() == .chinese ? "。" : ".")
    }
}

/// `text` in the app's display language (see `UIText`).
public func L(_ text: String) -> String { UIText.tr(text) }
