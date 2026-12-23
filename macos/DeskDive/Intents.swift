import AppIntents

struct TalkToClaude: AppIntent {
    static let title: LocalizedStringResource = "Talk to Claude"
    static let description = IntentDescription(
        "Listens to you, then opens the Claude app with what you said.")

    @MainActor
    func perform() async throws -> some IntentResult {
        AppDelegate.shared.talk()
        return .result()
    }
}

struct AskClaude: AppIntent {
    static let title: LocalizedStringResource = "Ask Claude"
    static let description = IntentDescription(
        "Opens a new chat in the Claude app with your text ready to send.")

    @Parameter(title: "Text", inputOptions: .init(multiline: true))
    var text: String

    static var parameterSummary: some ParameterSummary { Summary("Ask Claude \(\.$text)") }

    @MainActor
    func perform() async throws -> some IntentResult {
        try AppDelegate.shared.hand(text, to: .chat)
        return .result()
    }
}

struct StartClaudeCode: AppIntent {
    static let title: LocalizedStringResource = "Start Claude Code"
    static let description = IntentDescription(
        "Opens a new Claude Code session in the Claude app, with your text ready to send.")

    @Parameter(title: "Task", inputOptions: .init(multiline: true))
    var text: String?

    static var parameterSummary: some ParameterSummary {
        Summary("Start Claude Code with \(\.$text)")
    }

    @MainActor
    func perform() async throws -> some IntentResult {
        try AppDelegate.shared.hand(text ?? "", to: .code)
        return .result()
    }
}

struct ClaudeMissing: Error, CustomLocalizedStringResourceConvertible {
    var localizedStringResource: LocalizedStringResource {
        "The Claude app isn’t installed. Get it from claude.com/download."
    }
}

struct DeskDiveShortcuts: AppShortcutsProvider {
    static var appShortcuts: [AppShortcut] {
        AppShortcut(
            intent: TalkToClaude(),
            phrases: ["Talk to Claude with \(.applicationName)", "Talk with \(.applicationName)"],
            shortTitle: "Talk to Claude", systemImageName: "waveform")
        AppShortcut(
            intent: StartClaudeCode(),
            phrases: ["Start Claude Code with \(.applicationName)"],
            shortTitle: "Start Claude Code",
            systemImageName: "chevron.left.forwardslash.chevron.right")
    }
}
