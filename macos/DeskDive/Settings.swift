import Carbon.HIToolbox
import Foundation
import Observation
import ServiceManagement

/// A system-wide shortcut. Unlike an event monitor, this needs no permission and
/// sees no other keys.
@MainActor
final class HotKey {
    enum Choice: String, CaseIterable {
        case optionShiftSpace, controlShiftSpace, controlOptionSpace, none

        var title: String {
            switch self {
            case .optionShiftSpace: "⌥⇧Space"
            case .controlShiftSpace: "⌃⇧Space"
            case .controlOptionSpace: "⌃⌥Space"
            case .none: "None"
            }
        }

        fileprivate var modifiers: Int? {
            switch self {
            case .optionShiftSpace: optionKey | shiftKey
            case .controlShiftSpace: controlKey | shiftKey
            case .controlOptionSpace: controlKey | optionKey
            case .none: nil
            }
        }
    }

    private static var pressed: () -> Void = {}
    private var registered: EventHotKeyRef?

    init(_ action: @escaping () -> Void) {
        Self.pressed = action
        var event = EventTypeSpec(
            eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        InstallEventHandler(
            GetApplicationEventTarget(),
            { _, _, _ in
                MainActor.assumeIsolated { HotKey.pressed() }
                return noErr
            }, 1, &event, nil, nil)
    }

    func register(_ choice: Choice) {
        if let registered { UnregisterEventHotKey(registered) }
        registered = nil
        guard let modifiers = choice.modifiers else { return }
        RegisterEventHotKey(
            UInt32(kVK_Space), UInt32(modifiers), EventHotKeyID(signature: 0x4444_564B, id: 1),
            GetApplicationEventTarget(), 0, &registered)
    }
}

@MainActor
@Observable
final class VoiceSettings {
    private let key: HotKey

    var hotKey: HotKey.Choice {
        didSet {
            UserDefaults.standard.set(hotKey.rawValue, forKey: "hotKey")
            key.register(hotKey)
        }
    }

    /// macOS keeps this one, and shows it in System Settings.
    var opensAtLogin: Bool {
        didSet {
            guard opensAtLogin != oldValue else { return }
            do {
                if opensAtLogin {
                    try SMAppService.mainApp.register()
                } else {
                    try SMAppService.mainApp.unregister()
                }
            } catch {
                NSLog("Open at Login: \(error)")
            }
        }
    }

    init(_ action: @escaping () -> Void) {
        key = HotKey(action)
        hotKey =
            UserDefaults.standard.string(forKey: "hotKey").flatMap(HotKey.Choice.init)
            ?? .optionShiftSpace
        opensAtLogin = SMAppService.mainApp.status == .enabled
        key.register(hotKey)
    }
}
