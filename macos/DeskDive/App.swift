import AppKit
import SwiftUI

@main
enum Main {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.delegate = AppDelegate.shared
        app.run()
    }
}

/// Floats over every Space and full-screen app. It takes keys for Return and
/// Escape without activating DeskDive, so the app in front stays in front.
final class VoicePanel: NSPanel {
    let interactive: Bool

    init(_ model: VoiceModel, settings: VoiceSettings?) {
        interactive = !model.isFeed
        super.init(
            contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered,
            defer: true)
        level = .statusBar
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        backgroundColor = .clear
        isOpaque = false
        hasShadow = false
        hidesOnDeactivate = false
        isMovableByWindowBackground = interactive
        ignoresMouseEvents = !interactive
        animationBehavior = .utilityWindow
        title = "DeskDive Voice"
        // What is said here stays out of screenshots and screen sharing.
        sharingType = .none
        let host = NSHostingView(
            rootView: VoiceView(model: model, settings: settings)
                .voiceSurface()
                // Room for the glass's own shadow.
                .padding(24)
                .fixedSize()
                .onGeometryChange(for: CGSize.self, of: \.size) { [weak self] in self?.fit($0) })
        host.sizingOptions = .intrinsicContentSize
        contentView = host
    }

    override var canBecomeKey: Bool { interactive }

    /// The text grows upward, so the buttons stay under the pointer.
    private func fit(_ size: CGSize) {
        guard isVisible, size != frame.size else { return }
        setFrame(NSRect(origin: frame.origin, size: size), display: true)
    }

    func show() {
        let mouse = NSEvent.mouseLocation
        let screen = NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main
        guard let area = screen?.visibleFrame, let content = contentView else { return }
        let size = content.fittingSize
        setFrame(
            NSRect(
                x: area.midX - size.width / 2, y: area.minY + 40, width: size.width,
                height: size.height), display: false)
        if interactive { makeKeyAndOrderFront(nil) } else { orderFrontRegardless() }
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    static let shared = AppDelegate()

    private var settings: VoiceSettings?
    private var panel: VoicePanel?
    private var model: VoiceModel?
    private var transcriber: Transcriber?
    private var reading: Task<Void, Never>?
    private var resting: Task<Void, Never>?

    /// `deskdive listen` starts a copy of this app to show its feed.
    private let isFeed = CommandLine.arguments.contains("--feed")

    func applicationDidFinishLaunching(_: Notification) {
        if isFeed {
            let model = VoiceModel(isFeed: true)
            follow(Feed(.standardInput), model) {
                Task {
                    // Leave time to read what went wrong.
                    if case .failed = model.phase { try? await Task.sleep(for: .seconds(8)) }
                    NSApp.terminate(nil)
                }
            }
        } else {
            settings = VoiceSettings { [weak self] in self?.hotKey() }
        }
    }

    /// Opened by a person, and not to run a shortcut or at login.
    func applicationOpenUntitledFile(_: NSApplication) -> Bool {
        if !isFeed, !launchedAtLogin { talk() }
        return true
    }

    func applicationShouldHandleReopen(_: NSApplication, hasVisibleWindows _: Bool) -> Bool {
        if !isFeed { talk() }
        return false
    }

    func applicationWillTerminate(_: Notification) { transcriber?.stop() }

    private var launchedAtLogin: Bool {
        let event = NSAppleEventManager.shared().currentAppleEvent
        return event?.eventID == kAEOpenApplication
            && event?.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue
                == keyAELaunchedAsLogInItem
    }

    /// The shortcut that starts listening also finishes.
    private func hotKey() {
        guard let model else { return talk() }
        if model.hasText { model.send(.chat) } else { model.close() }
    }

    /// For actions that bring their own text.
    func hand(_ text: String, to destination: Destination) throws {
        finish()
        guard destination.open(text) else { throw ClaudeMissing() }
    }

    func talk() {
        if let panel {
            panel.show()
            return
        }
        let model = VoiceModel()
        model.close = { [weak self] in self?.finish() }
        model.send = { [weak self, weak model] destination in
            guard let self, let model else { return }
            model.cancelCountdown()
            if destination.open(model.text) {
                finish()
            } else {
                stopListening()
                model.phase = .failed(.claudeMissing)
            }
        }
        do {
            let transcriber = try Transcriber()
            self.transcriber = transcriber
            follow(transcriber.feed, model) { [weak model] in
                // It explains itself before it stops, except after a crash.
                switch model?.phase {
                case nil, .failed, .finished: break
                default:
                    model?.receive(
                        FeedEvent(event: .error, text: "The transcriber quit. Try again."))
                }
            }
        } catch {
            show(model)
            model.phase = .failed(.other(error.localizedDescription))
        }
    }

    private func follow(
        _ feed: Feed, _ model: VoiceModel, ended: @escaping @MainActor () -> Void
    ) {
        show(model)
        reading = Task {
            for await event in feed.events {
                model.receive(event)
                if isFeed { restOrReturn(on: event.event) }
            }
            if !Task.isCancelled { ended() }
        }
    }

    /// A feed can run for hours. Its panel is there for a conversation, and for a
    /// moment at the start to say how to begin one.
    private func restOrReturn(on event: FeedEvent.Kind) {
        switch event {
        case .asleep:
            resting = Task { [weak self] in
                try? await Task.sleep(for: .seconds(4))
                if !Task.isCancelled { self?.panel?.orderOut(nil) }
            }
        case .awake, .error:
            resting?.cancel()
            if panel?.isVisible == false { panel?.show() }
        default: break
        }
    }

    private func show(_ model: VoiceModel) {
        self.model = model
        let panel = VoicePanel(model, settings: settings)
        self.panel = panel
        panel.show()
    }

    private func stopListening() {
        reading?.cancel()
        reading = nil
        transcriber?.stop()
        transcriber = nil
    }

    private func finish() {
        stopListening()
        model?.stopTimers()
        model = nil
        panel?.orderOut(nil)
        panel = nil
    }
}
