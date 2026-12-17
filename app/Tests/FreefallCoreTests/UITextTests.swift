import Foundation
import Testing
@testable import FreefallCore

/// English or Chinese texts (UIText, UICatalog). Every call names its
/// language: tests run in parallel, so none changes `UIText.language`.
@Suite struct UITextTests {
    let zh = UILanguage.chinese

    @Test func englishIsShownAsWritten() {
        #expect(UIText.tr("Settings", .english) == "Settings")
        #expect(UIText.tr("Paste your OpenAI key", .english) == "Paste your OpenAI key")
    }

    @Test func exactTextsAndTemplates() {
        #expect(UIText.tr("Settings", zh) == "设置")
        #expect(UIText.tr("Paste your OpenAI key", zh) == "粘贴你的 OpenAI 密钥")
        // Values that are catalog texts are translated too; `{2}` reorders.
        #expect(UIText.tr("the LM Studio server at gpu.example.net", zh) == "gpu.example.net 上的 LM Studio 服务器")
        #expect(UIText.tr("Step 2 of 3: What is sent", zh) == "第 2 步，共 3 步：发送的内容")
        #expect(UIText.tr("A short pointer move stops a task. Used in Drive and Dry-run.", zh)
            == "指针移动一小段就会停止任务。用于接管和演练模式。")
    }

    @Test func numbersOnlyFillNumberPlaces() {
        #expect(UIText.tr("3.5 s", zh) == "3.5 秒")
        #expect(UIText.tr("Press Cmd s", zh) == "Press Cmd s")
    }

    @Test func unknownTextStaysAsItIs() {
        #expect(UIText.tr("Open the invoice from Kitehouse", zh) == "Open the invoice from Kitehouse")
        #expect(UIText.tr("", zh) == "")
    }

    @Test func languageChoices() {
        #expect(UILanguage.parse("zh-Hans-CN") == .chinese)
        #expect(UILanguage.parse("zh_TW") == .chinese)
        #expect(UILanguage.parse("en-GB") == .english)
        #expect(UILanguage.parse("fr") == nil)
        #expect(UILanguage.system.resolved(preferred: ["zh-Hans-CH", "en"]) == .chinese)
        #expect(UILanguage.system.resolved(preferred: ["de-CH"]) == .english)
        #expect(UILanguage.english.resolved(preferred: ["zh-Hans"]) == .english)
        #expect(UILanguage.chinese.code == "zh-Hans" && UILanguage.english.code == "en")
    }

    @Test func sentencesAndListsFollowTheLanguage() {
        #expect(UIText.sentence("Stays on this Mac", zh) == "只留在这台 Mac 上。")
        #expect(UIText.sentence("Stays on this Mac", .english) == "Stays on this Mac.")
        #expect(Disclosure.list(["OpenAI", "Google", "Anthropic"], language: zh) == "OpenAI、Google 和 Anthropic")
        #expect(Disclosure.list(["OpenAI", "Google"], language: .english) == "OpenAI and Google")
    }

    @Test func catalogIsWellFormed() {
        var seen = Set<String>()
        for (en, zh) in UICatalog.entries {
            #expect(!seen.contains(en), "twice: \(en)")
            seen.insert(en)
            #expect(!zh.isEmpty, "empty: \(en)")
        }
        #expect(UICatalog.entries.count > 500)
    }
}
