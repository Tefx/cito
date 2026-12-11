enum DirectorySessionMode: CaseIterable { case standard, quickSelect }
enum DirectoryReturnModifier: CaseIterable { case plain, shift }
enum DirectoryReturnAction: String { case noop, copySelectionAndRestoreFocus, expandComposer, reply }

func resolveDirectoryReturnAction(_ mode: DirectorySessionMode, _ modifier: DirectoryReturnModifier,
                                  hasMarkedText: Bool, querySynchronized: Bool, hasSelection: Bool,
                                  composerOpen: Bool, surface: DirectoryMode = .directory) -> DirectoryReturnAction {
    guard !hasMarkedText, querySynchronized, hasSelection, !composerOpen else { return .noop }
    switch surface {
    case .activity: return modifier == .plain ? .reply : .noop
    case .directory:
        if modifier == .shift { return .expandComposer }
        return mode == .quickSelect ? .copySelectionAndRestoreFocus : .noop
    }
}

import AppKit
import Carbon

// Translate the physical key with no modifiers or dead-key state. An IME may
// emit composed text for the event, which is not the registered key's label.
private func layoutCharacters(for keyCode: UInt16) -> String? {
    // TIS can return an underlying layout even with an IME selected. Only
    // translate when the selected input source is itself a keyboard layout.
    guard let selected = TISCopyCurrentKeyboardInputSource()?.takeRetainedValue(),
          let type = TISGetInputSourceProperty(selected, kTISPropertyInputSourceType),
          CFEqual(Unmanaged<CFString>.fromOpaque(type).takeUnretainedValue(), kTISTypeKeyboardLayout),
          let source = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue(),
          let property = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData) else { return nil }
    defer { withExtendedLifetime(source) {} }
    let data = Unmanaged<CFData>.fromOpaque(property).takeUnretainedValue()
    guard let bytes = CFDataGetBytePtr(data) else { return nil }
    let layout = UnsafeRawPointer(bytes).assumingMemoryBound(to: UCKeyboardLayout.self)
    var deadKeyState: UInt32 = 0
    var count = 0
    var buffer = [UniChar](repeating: 0, count: 4)
    let status = UCKeyTranslate(layout, keyCode, UInt16(kUCKeyActionDisplay), 0, UInt32(LMGetKbdType()),
                                OptionBits(kUCKeyTranslateNoDeadKeysMask), &deadKeyState, buffer.count, &count, &buffer)
    return status == noErr && count > 0 ? String(decoding: buffer.prefix(count), as: UTF16.self) : nil
}

/// One Carbon registration owned by the main event loop. The lifetime of the
/// handler is independent of rebindings, so a rejected shortcut keeps the old one.
final class GlobalHotKey {
    enum Preference: Equatable {
        case `default`
        case disabled
        case custom(Binding)

        var binding: Binding? {
            switch self {
            case .default: Binding.standard
            case .disabled: nil
            case .custom(let binding): binding
            }
        }

        var title: String { binding?.title ?? "Off" }
    }

    struct Binding: Codable, Equatable {
        let keyCode: UInt32
        let modifiers: UInt32
        let title: String

        private static let requiredModifiers = UInt32(cmdKey | optionKey | controlKey)
        private static let supportedModifiers = requiredModifiers | UInt32(shiftKey)
        static let standard = Binding(validatedKeyCode: UInt32(kVK_ANSI_K), modifiers: UInt32(controlKey | optionKey))

        enum Rejection: String, Error {
            case invalidKey = "Use a key with Command, Option, or Control."
            case reservedDirectoryShortcut = "⌘K is reserved for Directory in Cito."
        }

        private static func validate(keyCode: UInt32, modifiers: UInt32, logicalK: Bool = false) throws(Rejection) {
            guard keyCode <= UInt32(UInt16.max), modifiers & requiredModifiers != 0,
                  modifiers & ~supportedModifiers == 0 else { throw .invalidKey }
            // Both the physical and logical in-app Directory equivalents are reserved.
            if modifiers == UInt32(cmdKey), keyCode == UInt32(kVK_ANSI_K) || logicalK {
                throw .reservedDirectoryShortcut
            }
        }

        private init(validatedKeyCode keyCode: UInt32, modifiers: UInt32, label: String? = nil) {
            self.keyCode = keyCode
            self.modifiers = modifiers
            let key = UInt16(keyCode)
            let keyLabel = label ?? shortcutKeyLabel(keyCode: key, layoutCharacters: layoutCharacters(for: key)) ?? "Key \(keyCode)"
            title = (modifiers & UInt32(controlKey) != 0 ? "⌃" : "") + (modifiers & UInt32(optionKey) != 0 ? "⌥" : "")
                + (modifiers & UInt32(shiftKey) != 0 ? "⇧" : "") + (modifiers & UInt32(cmdKey) != 0 ? "⌘" : "") + keyLabel
        }

        init(keyCode: UInt32, modifiers: UInt32) throws(Rejection) {
            try Self.validate(keyCode: keyCode, modifiers: modifiers)
            self.init(validatedKeyCode: keyCode, modifiers: modifiers)
        }

        init(event: NSEvent) throws(Rejection) {
            let flags = event.modifierFlags
            let keyCode = UInt32(event.keyCode)
            let modifiers = (flags.contains(.control) ? UInt32(controlKey) : 0)
                | (flags.contains(.option) ? UInt32(optionKey) : 0)
                | (flags.contains(.shift) ? UInt32(shiftKey) : 0)
                | (flags.contains(.command) ? UInt32(cmdKey) : 0)
            let characters = layoutCharacters(for: event.keyCode)
            let logicalK = event.charactersIgnoringModifiers?.lowercased() == "k" || characters?.lowercased() == "k"
            try Self.validate(keyCode: keyCode, modifiers: modifiers, logicalK: logicalK)
            guard let label = shortcutKeyLabel(keyCode: event.keyCode, layoutCharacters: characters) else { throw .invalidKey }
            self.init(validatedKeyCode: keyCode, modifiers: modifiers, label: label)
        }

        fileprivate var isRegisterable: Bool {
            (try? Self.validate(keyCode: keyCode, modifiers: modifiers)) != nil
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
        guard binding.isRegisterable else { return false }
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
