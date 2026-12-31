import AppKit
import Carbon

// Translate the physical key without dead-key state. With an IME active,
// don't use its composed text as the physical key's label.
private func layoutCharacters(for keyCode: UInt16) -> String? {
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

extension GlobalHotKey.Binding {
    init(event: NSEvent) throws(Rejection) {
        let flags = event.modifierFlags
        let modifiers = (flags.contains(.control) ? UInt32(controlKey) : 0)
            | (flags.contains(.option) ? UInt32(optionKey) : 0)
            | (flags.contains(.shift) ? UInt32(shiftKey) : 0)
            | (flags.contains(.command) ? UInt32(cmdKey) : 0)
        let characters = layoutCharacters(for: event.keyCode)
        guard let label = shortcutKeyLabel(keyCode: event.keyCode, layoutCharacters: characters) else { throw .invalidKey }
        let fallback = shortcutKeyLabel(keyCode: event.keyCode, layoutCharacters: nil)
        try self.init(keyCode: UInt32(event.keyCode), modifiers: modifiers,
                      keyLabel: label == fallback ? nil : label,
                      charactersIgnoringModifiers: characters?.lowercased() == "k" ? characters : event.charactersIgnoringModifiers)
    }
}

extension GlobalHotKey {
    /// A failed rebind leaves the previous Carbon registration intact.
    final class Registration {
        private static let signature: OSType = 0x4349544f
        private let pressed: () -> Void
        private var handler: EventHandlerRef?
        private var registration: EventHotKeyRef?
        private var id: UInt32 = 0
        private var binding: Binding?

        init(pressed: @escaping () -> Void) { self.pressed = pressed }

        func bind(_ nextBinding: Binding?) -> Bool {
            if binding?.keyCode == nextBinding?.keyCode, binding?.modifiers == nextBinding?.modifiers { return true }
            guard let nextBinding else {
                if let registration { UnregisterEventHotKey(registration) }
                registration = nil
                binding = nil
                return true
            }
            let target = GetApplicationEventTarget()
            if handler == nil {
                var type = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
                let result = InstallEventHandler(target, { _, event, context in
                    guard let event, let context else { return OSStatus(eventNotHandledErr) }
                    let owner = Unmanaged<Registration>.fromOpaque(context).takeUnretainedValue()
                    var key = EventHotKeyID()
                    guard GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                            nil, MemoryLayout<EventHotKeyID>.size, nil, &key) == noErr,
                          key.signature == Registration.signature, key.id == owner.id, owner.registration != nil else {
                        return OSStatus(eventNotHandledErr)
                    }
                    owner.pressed()
                    return noErr
                }, 1, &type, Unmanaged.passUnretained(self).toOpaque(), &handler)
                guard result == noErr else { return false }
            }
            let nextID = id &+ 1
            var next: EventHotKeyRef?
            guard RegisterEventHotKey(nextBinding.keyCode, nextBinding.modifiers, EventHotKeyID(signature: Self.signature, id: nextID),
                                      target, 0, &next) == noErr, let next else { return false }
            if let registration { UnregisterEventHotKey(registration) }
            registration = next
            binding = nextBinding
            id = nextID
            return true
        }

        deinit {
            if let registration { UnregisterEventHotKey(registration) }
            if let handler { RemoveEventHandler(handler) }
        }
    }
}
