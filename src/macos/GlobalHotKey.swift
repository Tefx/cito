enum DirectorySessionMode: CaseIterable { case standard, quickSelect }
enum DirectoryReturnModifier: CaseIterable { case plain, shift }
enum DirectoryReturnAction: String { case noop, copySelectionAndRestoreFocus, expandComposer, reply }

func resolveDirectoryReturnAction(_ mode: DirectorySessionMode, _ modifier: DirectoryReturnModifier,
                                  hasMarkedText: Bool, querySynchronized: Bool, hasSelection: Bool,
                                  composerOpen: Bool, activity: Bool = false) -> DirectoryReturnAction {
    guard !hasMarkedText, querySynchronized, hasSelection, !composerOpen else { return .noop }
    if activity { return modifier == .plain ? .reply : .noop }
    if modifier == .shift { return .expandComposer }
    return mode == .quickSelect ? .copySelectionAndRestoreFocus : .noop
}

import AppKit
import Carbon

/// One Carbon registration owned by the main event loop. The lifetime of the
/// handler is independent of rebindings, so a rejected shortcut keeps the old one.
final class GlobalHotKey {
    struct Binding: Codable, Equatable {
        let keyCode: UInt32
        let modifiers: UInt32
        let title: String

        enum Rejection: String, Error {
            case invalidKey = "Use a key with Command, Option, or Control."
            case reservedDirectoryShortcut = "⌘K is reserved for opening Directory inside Cito."
        }

        init(event: NSEvent) throws(Rejection) {
            let flags = event.modifierFlags
            guard flags.contains(.command) || flags.contains(.option) || flags.contains(.control),
                  let character = event.charactersIgnoringModifiers?.uppercased(),
                  !character.isEmpty, character.unicodeScalars.allSatisfy({ !CharacterSet.controlCharacters.contains($0) }) else { throw .invalidKey }
            keyCode = UInt32(event.keyCode)
            modifiers = (flags.contains(.control) ? UInt32(controlKey) : 0)
                | (flags.contains(.option) ? UInt32(optionKey) : 0)
                | (flags.contains(.shift) ? UInt32(shiftKey) : 0)
                | (flags.contains(.command) ? UInt32(cmdKey) : 0)
            title = (flags.contains(.control) ? "⌃" : "") + (flags.contains(.option) ? "⌥" : "")
                + (flags.contains(.shift) ? "⇧" : "") + (flags.contains(.command) ? "⌘" : "") + character
            // Keep the in-app Directory shortcut available even when globally registered.
            guard keyCode != UInt32(kVK_ANSI_K) || modifiers != UInt32(cmdKey) else { throw .reservedDirectoryShortcut }
        }
    }

    private static let signature: OSType = 0x4349544f
    private let pressed: () -> Void
    private var handler: EventHandlerRef?
    private var registration: EventHotKeyRef?
    private var id: UInt32 = 0

    init(pressed: @escaping () -> Void) { self.pressed = pressed }

    func bind(_ binding: Binding?) -> Bool {
        guard let binding else {
            if let registration { UnregisterEventHotKey(registration) }
            registration = nil
            return true
        }
        let target = GetApplicationEventTarget()
        if handler == nil {
            var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
            let result = InstallEventHandler(target, { _, event, context in
                guard let event, let context else { return OSStatus(eventNotHandledErr) }
                let owner = Unmanaged<GlobalHotKey>.fromOpaque(context).takeUnretainedValue()
                var key = EventHotKeyID()
                guard GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                        nil, MemoryLayout<EventHotKeyID>.size, nil, &key) == noErr,
                      key.signature == GlobalHotKey.signature, key.id == owner.id, owner.registration != nil else {
                    return OSStatus(eventNotHandledErr)
                }
                owner.pressed()
                return noErr
            }, 1, &type, Unmanaged.passUnretained(self).toOpaque(), &handler)
            guard result == noErr else { return false }
        }
        let nextID = id &+ 1
        var next: EventHotKeyRef?
        guard RegisterEventHotKey(binding.keyCode, binding.modifiers, EventHotKeyID(signature: Self.signature, id: nextID),
                                  target, 0, &next) == noErr, let next else { return false }
        if let registration { UnregisterEventHotKey(registration) }
        registration = next
        id = nextID
        return true
    }

    deinit {
        if let registration { UnregisterEventHotKey(registration) }
        if let handler { RemoveEventHandler(handler) }
    }
}
