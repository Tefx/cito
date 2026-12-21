import AppKit

struct GlobalHotKeyState {
    struct Presentation: Equatable {
        let preference: GlobalHotKey.Preference
        let error: String?
        let recording: Bool
        let blocked: Bool
    }

    fileprivate struct Change {
        let request: String
        let submitted: GlobalHotKey.Preference
        let previousRegistration: ShortcutRegistration
        let migration: Bool
    }

    fileprivate static let defaultsKey = "CitoDirectoryHotKey"
    fileprivate var hotKey: GlobalHotKey?
    fileprivate var savedPreference: GlobalHotKey.Preference?
    fileprivate var registration = ShortcutRegistration()
    fileprivate var change: Change?
    var recording = false
    fileprivate var recordingError: String?
    #if CITO_HEADLESS_ORACLE
    var unavailableBinding: GlobalHotKey.Binding?
    #endif
}

extension Companion {
    var globalHotKeyPreference: GlobalHotKey.Preference { globalShortcut.savedPreference ?? .default }
    var activeGlobalHotKeyBinding: GlobalHotKey.Binding? { globalShortcut.registration.activeBinding }
    var globalHotKeyRegistrationConflict: String? { globalShortcut.registration.conflict }
    var globalHotKeyError: String? { globalShortcut.recordingError ?? globalHotKeyRegistrationConflict }
    var recordingGlobalHotKey: Bool {
        get { globalShortcut.recording }
        set { globalShortcut.recording = newValue }
    }
    var shortcutControlsBlocked: Bool {
        draftEditFenceActive || globalShortcut.change != nil || isPending("setup_disconnect_all")
    }

    var globalShortcutPresentation: GlobalHotKeyState.Presentation {
        .init(preference: globalHotKeyPreference, error: globalHotKeyError,
              recording: recordingGlobalHotKey, blocked: shortcutControlsBlocked)
    }

    func loadGlobalHotKey() {
        guard !headless else { return }
        globalShortcut.hotKey = GlobalHotKey { [weak self] in self?.openQuickSelect() }
    }

    private func shortcutBinder() -> (GlobalHotKey.Binding?) -> Bool {
        #if CITO_HEADLESS_ORACLE
        if headless {
            let unavailable = globalShortcut.unavailableBinding
            return { $0.map { $0 != unavailable } ?? true }
        }
        #else
        if headless { return { _ in true } }
        #endif
        let hotKey = globalShortcut.hotKey
        return { hotKey?.bind($0) == true }
    }

    func reconcileGlobalShortcut(_ envelope: ReceiptEnvelope, projection: Frame?, matched: PendingControl?, committed: Bool, purged: Bool) {
        let before = activeGlobalHotKeyBinding
        if purged {
            globalShortcut.change = nil
            UserDefaults.standard.removeObject(forKey: GlobalHotKeyState.defaultsKey)
            let bind = shortcutBinder()
            // The reset clears the persisted preference without re-registering
            // the default in this process when its projection is replayed.
            globalShortcut.savedPreference = .default
            globalShortcut.registration.purge(bind: bind)
            globalShortcut.recordingError = nil
            recordingGlobalHotKey = false
        } else {
            if matched?.op == "set_global_shortcut", let change = globalShortcut.change, envelope.request_id == change.request {
                globalShortcut.change = nil
                if committed {
                    globalShortcut.savedPreference = change.submitted
                    if change.migration { UserDefaults.standard.removeObject(forKey: GlobalHotKeyState.defaultsKey) }
                } else {
                    let bind = shortcutBinder()
                    globalShortcut.registration.restore(change.previousRegistration, bind: bind)
                }
            }
            if globalShortcut.change == nil, envelope.authority_changed != true,
               let preference = projection?.global_shortcut ?? projection?.settings?.global_shortcut {
                applyShortcut(preference, explicit: matched?.op == "set_global_shortcut" && committed)
            }
        }
        if before != activeGlobalHotKeyBinding { refreshMenuDirectoryShortcut() }
    }

    private func applyShortcut(_ preference: GlobalHotKey.Preference, explicit: Bool) {
        let first = globalShortcut.savedPreference == nil
        guard globalShortcut.savedPreference != preference || explicit else { return }
        globalShortcut.savedPreference = preference
        let bind = shortcutBinder()
        globalShortcut.registration.apply(preference, force: true, bind: bind)
        globalShortcut.recordingError = nil
        guard first, preference == .default, let data = UserDefaults.standard.data(forKey: GlobalHotKeyState.defaultsKey),
              let legacy = try? JSONDecoder().decode(GlobalHotKey.Binding.self, from: data),
              let binding = try? GlobalHotKey.Binding(keyCode: legacy.keyCode, modifiers: legacy.modifiers) else { return }
        setShortcut(.custom(binding), migration: true)
    }

    private func setShortcut(_ preference: GlobalHotKey.Preference, migration: Bool = false) {
        guard !shortcutControlsBlocked else { return }
        recordingGlobalHotKey = false; globalShortcut.recordingError = nil
        let previous = globalShortcut.registration
        let bind = shortcutBinder()
        guard globalShortcut.registration.apply(preference, force: true, bind: bind) else {
            if !migration { rebuildSettingsPanel(preservingEditor: true, tabs: [.apps]) }
            return
        }
        let request = UUID().uuidString
        globalShortcut.change = .init(request: request, submitted: preference, previousRegistration: previous, migration: migration)
        if !migration { refreshMenuDirectoryShortcut() }
        emit(["op":"set_global_shortcut", "global_shortcut":preference.wireValue,
              "if_default":migration, "request_id":request], from: .settings)
        if !migration { rebuildSettingsPanel(preservingEditor: true, tabs: [.apps]) }
    }
    func setGlobalHotKeyDefault() { setShortcut(.default) }
    func clearGlobalHotKey() { setShortcut(.disabled) }
    func setGlobalHotKeyBinding(_ binding: GlobalHotKey.Binding?) { setShortcut(binding.map(GlobalHotKey.Preference.custom) ?? .disabled) }

    func recordGlobalHotKey(_ event: NSEvent, in window: NSWindow?) -> Bool {
        guard recordingGlobalHotKey, !shortcutControlsBlocked, let window, window === settingsPanel, activeSettingsTab == .apps,
              (window.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return false }
        if event.isARepeat { return true }
        if event.keyCode == 53 { recordingGlobalHotKey = false; globalShortcut.recordingError = nil }
        else {
            do {
                setGlobalHotKeyBinding(try GlobalHotKey.Binding(event: event))
                return true
            } catch { globalShortcut.recordingError = error.rawValue }
        }
        rebuildSettingsPanel(preservingEditor: true, tabs: [.apps])
        return true
    }

    func openQuickSelect() {
        closeStatusPopover()
        if directoryVisible, let panel = directoryPanel {
            presentPanel(panel)
            focusDirectorySearch()
            return
        }
        let app = NSWorkspace.shared.frontmostApplication
        openDirectoryPanel(returningTo: app?.processIdentifier == ProcessInfo.processInfo.processIdentifier ? nil : app)
    }
}
