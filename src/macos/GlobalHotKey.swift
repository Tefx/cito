import AppKit
import Carbon

extension NSEvent {
    var isRepeatedKeyDown: Bool { type == .keyDown && isARepeat }
}

// Ignore hardware flags such as Caps Lock and the keypad indicator; only
// explicitly assigned shortcut modifiers participate in Return routing.
func directoryReturnKey(_ event: NSEvent) -> String? {
    guard event.type == .keyDown, [36, 76].contains(event.keyCode), !event.isARepeat else { return nil }
    switch event.modifierFlags.intersection([.command, .control, .shift, .option]) {
    case []: return "return"
    case [.shift]: return "shift-return"
    default: return nil
    }
}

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

extension Companion {
    func routePanelKeyEvent(_ event: NSEvent) -> NSEvent? {
        let window = event.window ?? NSApp.keyWindow
        if window?.sheetParent != nil { return event }
        if recordingGlobalHotKey, window === settingsPanel, activeSettingsTab == .apps {
            return recordGlobalHotKey(event, in: window) ? nil : event
        }
        let onPanelKey: ((String) -> Void)?
        if directoryVisible && window === directoryPanel { onPanelKey = handleDirectoryKey }
        else if settingsVisible && window === settingsPanel { onPanelKey = handleSettingsKey }
        else { onPanelKey = nil }
        if let key = panelShortcutKey(event, includingNative: headless || onPanelKey == nil) {
            if let onPanelKey { onPanelKey(key); return nil }
            if handleTextEditShortcut(key, in: window) { return nil }
            if key == "command-comma" { openSettingsShortcut(); return nil }
            if key == "command-k" { openDirectoryShortcut(); return nil }
            return event
        }
        // AppKit can match punctuation key equivalents with an extra Shift.
        // Do not let a rejected window shortcut fall through to the application menu.
        if event.modifierFlags.contains(.command), let character = panelShortcutCharacter(event),
           [",", "k"].contains(character) || (headless && character == "w") { return nil }
        if window === directoryPanel, directoryVisible, [36, 76].contains(event.keyCode) {
            let responder = window?.firstResponder
            if (responder as? NSTextInputClient)?.hasMarkedText() == true { return event }
            if let editor = composerInputField?.currentEditor(), responder === editor {
                // The surface's field editor owns submission and native insertion.
                let modifiers = event.modifierFlags.intersection([.command, .control, .shift, .option])
                return modifiers.isEmpty || modifiers == [.shift] || modifiers == [.option] ? event : nil
            }
            if let field = directorySearchField,
               responder === field || (field.currentEditor() != nil && responder === field.currentEditor()) {
                if let key = directoryReturnKey(event) { handleDirectoryKey(key) }
                return nil
            }
            if let table = directoryTableView, responder === table {
                if let key = directoryReturnKey(event) { handleDirectoryKey(key) }
                return nil
            }
            // Preserve ordinary Return activation without routing other
            // controls' modified or repeated events to the selected row.
            if let button = responder as? NSControl, button is MenuControl || button is NSButton,
               !button.isHiddenOrHasHiddenAncestor, !button.visibleRect.isEmpty {
                if button.isEnabled, directoryReturnKey(event) == "return" { handleDirectoryKey("return") }
                return nil
            }
            return event
        }
        if settingsVisible, window === settingsPanel, [36, 76].contains(event.keyCode) {
            if (window?.firstResponder as? NSTextInputClient)?.hasMarkedText() == true { return event }
            guard directoryReturnKey(event) == "return" else { return nil }
            if window?.firstResponder is NSTextView { return event }
            handleSettingsKey("return")
            return nil
        }
        // Text Services owns navigation and commit keys while the field editor is active.
        guard let onPanelKey, !(window?.firstResponder is NSTextView),
              event.modifierFlags.intersection([.command, .control, .shift, .option]).isEmpty,
              let key = [53:"escape",126:"up",125:"down",51:"delete",117:"delete"][event.keyCode] else { return event }
        if key == "delete" && event.isARepeat { return nil }
        onPanelKey(key)
        return nil
    }
}
