import Foundation
import Observation

@MainActor
@Observable
final class VoiceModel {
    enum Phase: Equatable {
        case starting, downloading, listening
        /// `deskdive listen` is waiting for its wake phrase.
        case asleep
        case failed(Problem)
    }

    enum Problem: Equatable {
        case microphone, claudeMissing
        case other(String)
    }

    /// A `deskdive listen` panel only shows what an agent already receives.
    let isFeed: Bool
    var phase = Phase.starting
    var text = ""
    /// Recent loudness, oldest first, each from 0 to 1.
    private(set) var levels = [Double](repeating: 0, count: 5)
    /// Set while a pause is about to send the text.
    private(set) var sendingAt: Date?
    /// The agent has what is on screen.
    private(set) var isSent = false

    var sendsOnPause: Bool {
        didSet { UserDefaults.standard.set(sendsOnPause, forKey: "sendsOnPause") }
    }
    var send: (Destination) -> Void = { _ in }
    var close: () -> Void = {}

    static let grace: Duration = .milliseconds(1800)
    static let graceSeconds = 1.8
    /// Nothing heard for this long closes the microphone.
    static let silence: Duration = .seconds(20)

    private var settled = ""
    private var countdown: Task<Void, Never>?

    init(isFeed: Bool = false) {
        self.isFeed = isFeed
        sendsOnPause = UserDefaults.standard.object(forKey: "sendsOnPause") as? Bool ?? true
    }

    var hasText: Bool { !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    func receive(_ event: FeedEvent) {
        switch event.event {
        case .downloading: phase = .downloading
        case .ready, .awake:
            phase = .listening
            if !isFeed { closeAfterSilence() }
        case .asleep:
            phase = .asleep
            text = ""
        case .level:
            levels.removeFirst()
            levels.append(min(max(event.value ?? 0, 0), 1))
        case .partial:
            guard let partial = event.text, !partial.isEmpty else { return }
            cancelCountdown()
            isSent = false
            text = isFeed ? partial : join(settled, partial)
        case .utterance:
            guard let said = event.text, !said.isEmpty else { return }
            if isFeed {
                text = said
                isSent = true
            } else {
                settled = join(settled, said)
                text = settled
                if sendsOnPause { startCountdown() }
            }
        case .stopped: close()
        case .error:
            cancelCountdown()
            phase = .failed(
                event.code == "microphone_denied"
                    ? .microphone : .other(event.text ?? "Transcription stopped."))
        }
    }

    func cancelCountdown() {
        countdown?.cancel()
        countdown = nil
        sendingAt = nil
    }

    /// Speaking again, or any key or button, stops it.
    private func startCountdown() {
        cancelCountdown()
        sendingAt = .now.addingTimeInterval(Self.graceSeconds)
        after(Self.grace) { $0.send(.chat) }
    }

    private func closeAfterSilence() {
        cancelCountdown()
        after(Self.silence) { if !$0.hasText { $0.close() } }
    }

    private func after(_ delay: Duration, _ act: @escaping @MainActor (VoiceModel) -> Void) {
        countdown = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled, let self else { return }
            act(self)
        }
    }

    private func join(_ first: String, _ second: String) -> String {
        first.isEmpty ? second : first + " " + second
    }
}
