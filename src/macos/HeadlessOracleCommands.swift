#if CITO_HEADLESS_ORACLE
import AppKit

extension Companion {
    private func appearanceTargets() -> [any NSAppearanceCustomization] {
        var targets: [any NSAppearanceCustomization] = [menuPopover.contentViewController?.view].compactMap { $0 }
        for window in [directoryPanel, settingsPanel, confirmationSheet?.alert.window, testWorkspaceSheet?.alert.window].compactMap({ $0 }) {
            targets.append(window)
            if let root = window.contentView { targets.append(root) }
        }
        return targets
    }

    func observe(in appearance: NSAppearance?, _ observation: () -> Void) {
        guard let appearance else { observation(); return }
        // Preserve explicit overrides and inherited (nil) appearances alike.
        let targets = appearanceTargets()
        let previous = targets.map { $0.appearance }
        defer {
            for (target, original) in zip(targets, previous) { target.appearance = original }
        }
        for target in targets { target.appearance = appearance }
        observation()
    }

    func requestedAppearance(_ command: [String: Any]) -> NSAppearance? {
        switch command["appearance"] as? String {
        case "light": return NSAppearance(named: .aqua)
        case "dark": return NSAppearance(named: .darkAqua)
        default: return nil
        }
    }

    func handleHeadlessTestCommand(_ data: Data) -> Bool {
        guard headless, let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let op = object["op"] as? String else { return false }
        if op == "test_present_panel_focus" { return testPanelFocus(object) }
        return handleOracleLifecycle(op, object) || handleOracleInspection(op, object) || handleOracleInteraction(op, object)
    }

    private func handleOracleLifecycle(_ op: String, _ object: [String: Any]) -> Bool {
        if op == "test_appearance" {
            if let appearance = requestedAppearance(object) {
                testAppearance = appearance
                for target in appearanceTargets() { target.appearance = appearance }
            }
            return true
        }
        if op == "test_prepare_offscreen" { prepareOffscreenViews(); return true }
        if op == "test_key_event", let character = object["character"] as? String {
            let modifiers = object["modifiers"] as? [String] ?? []
            var flags: NSEvent.ModifierFlags = []
            for (name, flag) in [("command", NSEvent.ModifierFlags.command), ("shift", .shift), ("option", .option), ("control", .control), ("capsLock", .capsLock)] where modifiers.contains(name) { flags.insert(flag) }
            let surface = object["surface"] as? String
            let window = surface == "menu" ? menuPopover.rows.window : surface == "directory" ? directoryPanel : surface == "settings" ? settingsPanel : nil
            if surface != "menu", let window { makeEventProbeKey(window) }
            if let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: window?.windowNumber ?? 0, context: nil, characters: character, charactersIgnoringModifiers: character, isARepeat: object["repeat"] as? Bool == true, keyCode: (object["key_code"] as? UInt16) ?? UInt16.max) {
                if surface != "menu" || menuPopover.isShown { NSApp.sendEvent(event) }
            }
            return true
        }
        if op == "test_shortcut_key_label", let code = object["key_code"] as? UInt16 {
            let label = shortcutKeyLabel(keyCode: code, layoutCharacters: object["layout_characters"] as? String)
            diagnostic("shortcut-key-label \(code): \(label ?? "<none>")")
            return true
        }
        if op == "test_unavailable_global_shortcut" {
            testUnavailableGlobalHotKey = (object["key_code"] as? UInt32).flatMap { keyCode in
                (object["carbon_modifiers"] as? UInt32).flatMap { try? GlobalHotKey.Binding(keyCode: keyCode, modifiers: $0) }
            }
            return true
        }
        if op == "test_shortcut_ime", let window = settingsPanel, let root = window.contentView,
           let preedit = object["preedit"] as? String {
            let previous = window.firstResponder
            let input = NSTextView(frame: NSRect(x: 0, y: 0, width: 100, height: 24))
            root.addSubview(input)
            defer {
                input.unmarkText()
                window.makeFirstResponder(previous)
                input.removeFromSuperview()
            }
            guard window.makeFirstResponder(input),
                  let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.option],
                      timestamp: 0, windowNumber: window.windowNumber, context: nil,
                      characters: "j", charactersIgnoringModifiers: "j", isARepeat: false, keyCode: 38) else { return true }
            input.setMarkedText(preedit, selectedRange: NSRange(location: preedit.utf16.count, length: 0),
                                replacementRange: NSRange(location: NSNotFound, length: 0))
            let wasMarked = input.hasMarkedText()
            let consumed = recordGlobalHotKey(event, in: window)
            diagnostic("shortcut-ime marked=\(wasMarked) consumed=\(consumed) recording=\(recordingGlobalHotKey)")
            return true
        }
        if op == "test_terminate" {
            if let menu = NSApp.mainMenu?.items.first?.submenu,
               let quit = menu.items.firstIndex(where: { $0.action == #selector(NSApplication.terminate(_:)) }) {
                menu.performActionForItem(at: quit)
            }
            return true
        }
        if op == "test_tab" {
            let window: NSWindow?
            switch object["surface"] as? String {
            case "menu": window = menuPopover.isShown ? menuPopover.rows.window : nil
            case "directory": window = directoryInteractionWindow
            default: window = settingsInteractionWindow
            }
            let backward = object["backward"] as? Bool == true
            if let sheet = confirmationSheet, window === sheet.alert.window,
               let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: backward ? [.shift] : [], timestamp: 0,
                   windowNumber: sheet.alert.window.windowNumber, context: nil, characters: "\t", charactersIgnoringModifiers: "\t",
                   isARepeat: false, keyCode: 48) {
                _ = handleConfirmationKey(event, in: window)
            } else if let editor = window?.firstResponder as? NSTextView {
                if backward { editor.insertBacktab(nil) } else { editor.insertTab(nil) }
            } else if let window {
                window.recalculateKeyViewLoop()
                if backward { window.selectPreviousKeyView(nil) } else { window.selectNextKeyView(nil) }
            }
            return true
        }
        if op == "test_open_quick_select" {
            lastReactivatedPID = 0
            if let pid = object["return_pid"] as? pid_t {
                // Use a fixture-owned application without taking desktop focus to seed the picker.
                openDirectoryPanel(returningTo: NSRunningApplication(processIdentifier: pid))
            } else {
                openQuickSelect()
            }
            return true
        }
        if op == "test_workspace_window_visibility", let window = directoryPanel, let visible = object["visible"] as? Bool {
            if visible {
                window.center()
                makeEventProbeKey(window)
            } else { window.orderOut(nil) }
            return true
        }
        if op == "test_resize_panel", let width = object["width"] as? CGFloat, let height = object["height"] as? CGFloat {
            let panel = object["surface"] as? String == "settings" ? settingsPanel : directoryPanel
            panel?.setContentSize(NSSize(width: width, height: height))
            return true
        }
        if op == "test_activity_time" {
            Self.snapshotActivityNow = (object["timestamp"] as? String).flatMap(activityDate)
            return true
        }
        if op == "test_composer_time", let seconds = object["seconds"] as? TimeInterval {
            composerNow = { Date(timeIntervalSinceReferenceDate: seconds) }
            layoutComposer()
            updateDirectoryWarnings()
            return true
        }
        if op == "test_clipboard_writes", let enabled = object["enabled"] as? Bool {
            testClipboardWritesEnabled = enabled
            return true
        }
        if op == "test_copy_last_sent_message" {
            guard let panel = directoryPanel, panel.attachedSheet == nil else { return true }
            showLastSentMessage(nil)
            if let sheet = panel.attachedSheet { panel.endSheet(sheet, returnCode: .alertFirstButtonReturn) }
            return true
        }
        if op == "test_open_panel" {
            if object["surface"] as? String == "settings" { openSettingsPanel() }
            else {
                if let width = object["width"] as? CGFloat { ensureDirectoryPanel(width: width) }
                if let mode = DirectoryMode(rawValue: object["mode"] as? String ?? "directory") {
                    openDirectoryPanel(mode: mode, returningTo: object["quick_select"] as? Bool == true ? previousFrontmostApp : nil)
                }
            }
            return true
        }
        if op == "test_set_human_device", let name = object["hub"] as? String,
           let attach = object["attach"] as? Bool {
            if let target = thisMacHumanHub(name) {
                let invoker: NSView? = (object["invoker"] as? String).flatMap { id in
                    settingsRoot.flatMap { findView(in: $0, id: id) }
                }
                settingsPanel?.focusIfAvailable(invoker)
                setHumanDevice(attach: attach, on: target, from: .settings,
                               confirmingIn: settingsPanel, invoker: invoker)
            }
            return true
        }
        if op == "test_menu_tracking_probe" {
            // Enter the event loop after the current IPC delivery has returned.
            // A new frame must arrive through stdin, not through direct injection.
            RunLoop.main.perform { [weak self] in
                guard let self, self.menuState.isOpen else { return }
                let initial = self.unreadCount
                let deadline = Date().addingTimeInterval(4)
                diagnostic("menu-tracking-start")
                while self.unreadCount == initial && Date() < deadline {
                    if !RunLoop.current.run(mode: .eventTracking, before: deadline) { break }
                }
                diagnostic("menu-tracking-unread \(self.unreadCount)")
            }
            return true
        }
        return false
    }
}
#endif
