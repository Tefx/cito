import AppKit
import Darwin

extension Companion {
    func ensureEditMainMenu() {
        let main = NSApp.mainMenu ?? NSMenu()
        if main.items.isEmpty {
            let appItem = NSMenuItem()
            let appMenu = NSMenu(title: "Cito")
            appMenu.addItem(withTitle: "Settings…", action: #selector(openSettingsShortcut), keyEquivalent: ",").target = self
            appMenu.addItem(withTitle: "Directory & Activity…", action: #selector(openDirectoryShortcut), keyEquivalent: "k").target = self
            appMenu.addItem(.separator())
            appMenu.addItem(withTitle: "Hide Cito", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h").target = NSApp
            let hideOthers = appMenu.addItem(withTitle: "Hide Others", action: #selector(NSApplication.hideOtherApplications(_:)), keyEquivalent: "h")
            hideOthers.target = NSApp
            hideOthers.keyEquivalentModifierMask = [.command, .option]
            appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "").target = NSApp
            appMenu.addItem(.separator())
            appMenu.addItem(withTitle: "Quit Cito", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q").target = NSApp
            appItem.submenu = appMenu; main.addItem(appItem)
        }
        if !main.items.contains(where: { $0.submenu?.title == "Edit" }) {
            let item = NSMenuItem(title: "Edit", action: nil, keyEquivalent: "")
            let edit = NSMenu(title: "Edit")
            for (title, action, key) in [("Undo", "undo:", "z"), ("Redo", "redo:", "Z"),
                ("Cut", "cut:", "x"), ("Copy", "copy:", "c"), ("Paste", "paste:", "v"), ("Select All", "selectAll:", "a")] {
                let command = NSMenuItem(title: title, action: NSSelectorFromString(action), keyEquivalent: key)
                command.keyEquivalentModifierMask = title == "Redo" ? [.command, .shift] : [.command]
                edit.addItem(command)
            }
            item.submenu = edit; main.addItem(item)
        }
        if NSApp.windowsMenu == nil {
            let item = NSMenuItem(title: "Window", action: nil, keyEquivalent: "")
            let windows = NSMenu(title: "Window")
            windows.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
            windows.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
            windows.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
            windows.addItem(.separator())
            windows.addItem(withTitle: "Bring All to Front", action: #selector(NSApplication.arrangeInFront(_:)), keyEquivalent: "").target = NSApp
            windows.addItem(.separator())
            windows.addItem(withTitle: "Last Sent Message…", action: #selector(showLastSentMessage(_:)), keyEquivalent: "").target = self
            item.submenu = windows; main.addItem(item)
            NSApp.windowsMenu = windows
        }
        if NSApp.mainMenu == nil { NSApp.mainMenu = main }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        switch quitState {
        case .terminating: return .terminateNow
        case .awaitingDaemon: return .terminateLater
        case .running:
            quitState = .awaitingDaemon
            closeStatusPopover()
            // Quit follows queued actions; the fallback stays live even behind a blocked pipe.
            writeFrame(Data("{\"op\":\"quit\"}\n".utf8))
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in
                guard let self, quitState == .awaitingDaemon else { return }
                quitState = .terminating
                sender.reply(toApplicationShouldTerminate: true)
            }
            return .terminateLater
        }
    }

    private func finishAfterDaemonEOF() {
        guard quitState != .terminating else { return }
        let wasWaiting = quitState == .awaitingDaemon
        quitState = .terminating
        if wasWaiting { NSApp.reply(toApplicationShouldTerminate: true) }
        else { NSApp.terminate(nil) }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        guard quitState == .running else { return false }
        let openWindows = [settingsVisible ? settingsPanel : nil, directoryVisible ? directoryPanel : nil].compactMap { $0 }
        let ordered = [sender.keyWindow, sender.mainWindow].compactMap { $0 } + sender.orderedWindows
        if let window = ordered.compactMap({ $0 as? KeyWindow }).first(where: { openWindows.contains($0) }) ?? openWindows.first {
            presentPanel(window)
        } else {
            openSettingsPanel()
        }
        return false
    }

    func restoreAccessoryPolicyIfNoWindows() {
        if !headless && !settingsVisible && !directoryVisible { NSApp.setActivationPolicy(.accessory) }
    }

    func presentPanel(_ window: KeyWindow, focus: (() -> NSView?)? = nil) {
        guard quitState == .running else { return }
        if !headless && window.isMiniaturized { window.deminiaturize(nil) }
        func orderFront() {
            // Headless panels use the same focus passes without taking over the desktop.
            if !headless {
                NSApp.setActivationPolicy(.regular)
                NSApp.activate(ignoringOtherApps: true)
                window.makeKeyAndOrderFront(nil)
                window.layoutWindowButtons()
            }
            if !(window.firstResponder is NSTextView),
               let view = focus?() ?? (window === self.settingsPanel ? self.hubFormFocusTarget() : nil) {
                window.makeFirstResponder(view)
            }
        }
        orderFront()
        // A popover can restore its previous key window as it closes.
        DispatchQueue.main.async { [weak self] in
            guard let self, quitState == .running,
                  (window === self.settingsPanel && self.settingsVisible) ||
                  (window === self.directoryPanel && self.directoryVisible) else { return }
            orderFront()
        }
    }

    func windowDidEndSheet(_ notification: Notification) { resumeUpdateAfterSheet() }

    func windowDidResize(_ notification: Notification) {
        guard let window = notification.object as? KeyWindow else { return }
        window.layoutWindowButtons()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard sender === settingsPanel || sender === directoryPanel else { return true }
        guard allowPanelKey("command-w", in: sender), sender.makeFirstResponder(nil) else { return false }
        if sender === settingsPanel { closeSettingsPanel() }
        else { closeDirectoryPanel() }
        return false
    }

    func allowPanelKey(_: String, in window: NSWindow?) -> Bool {
        (window?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true
    }

    func handleTextEditShortcut(_ key: String, in window: NSWindow?) -> Bool {
        guard let editor = window?.firstResponder as? NSTextView else { return false }
        let field = editor.delegate as? NSTextField
        guard headless || (menuState.isOpen && field != nil && field === renameField && window === menuPopover.rows.window) else { return false }
        let key = key.lowercased()
        guard !editor.hasMarkedText(), editor.isEditable || (editor.isSelectable && ["command-a", "command-c"].contains(key)) else { return false }
        if draftEditFenceActive && ["command-v", "command-x", "command-z", "shift-command-z"].contains(key) { return true }
        func changeText(_ change: () -> Void) {
            editor.allowsUndo = true
            editor.breakUndoCoalescing()
            let undo = editor.undoManager
            let groupsByEvent = undo?.groupsByEvent ?? true
            // Own only this gesture's group; never close AppKit's event group directly.
            undo?.groupsByEvent = false
            undo?.beginUndoGrouping()
            defer {
                editor.breakUndoCoalescing()
                undo?.endUndoGrouping()
                undo?.groupsByEvent = groupsByEvent
            }
            change()
        }
        switch key {
        case "command-v":
            let text = readPasteboardString()
            changeText { editor.insertText(text, replacementRange: editor.selectedRange()) }
        case "command-a": editor.selectAll(nil); return true
        case "command-c", "command-x":
            guard !(field is NSSecureTextField) else { return true }
            let range = editor.selectedRange()
            guard range.length > 0 else { return true }
            copyText((editor.string as NSString).substring(with: range))
            if key == "command-c" { return true }
            changeText {
                if editor.shouldChangeText(in: range, replacementString: "") {
                    editor.replaceCharacters(in: range, with: "")
                    editor.didChangeText()
                }
            }
        case "command-z": editor.breakUndoCoalescing(); editor.undoManager?.undo()
        case "shift-command-z": editor.breakUndoCoalescing(); editor.undoManager?.redo()
        default: return false
        }
        if let field = field, field.stringValue != editor.string {
            field.validateEditing()
            field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
        }
        return true
    }

    @objc func displayAccessibilityDidChange(_ notification: Notification) {
        for panel in [directoryPanel, settingsPanel].compactMap({ $0 }) { panel.updateAccessibilityBackdrop() }
    }

    @objc func preferredScrollerStyleDidChange(_ notification: Notification) {
        DispatchQueue.main.async { [weak self] in
            self?.rebuildSettingsPanel(preservingEditor: true, scrollerStyle: self?.testScrollerStyleOverride ?? NSScroller.preferredScrollerStyle)
            self?.rebuild(preservingEditor: true)
        }
    }

    func start() {
        ensureEditMainMenu()
        loadGlobalHotKey()
        if !headless {
            NotificationCenter.default.addObserver(self, selector: #selector(preferredScrollerStyleDidChange(_:)),
                name: NSScroller.preferredScrollerStyleDidChangeNotification, object: nil)
            NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(displayAccessibilityDidChange(_:)),
                name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        }
        signal(SIGPIPE, SIG_IGN)
        menuPopover.delegate = self
        settingsKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self else { return event }
            if handleConfirmationKey(event, in: event.window ?? NSApp.keyWindow) { return nil }
            if self.menuPopover.isShown, let window = self.menuPopover.rows.window,
               (event.window ?? NSApp.keyWindow) === window {
                let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
                if event.isRepeatedKeyDown, [36, 76].contains(event.keyCode),
                   let editor = renameField?.currentEditor() as? NSTextView, editor === window.firstResponder,
                   !editor.hasMarkedText() { return nil }
                if event.keyCode == 48, (flags.isEmpty || flags == [.shift]), !(window.firstResponder is NSTextView) {
                    if flags == [.shift] { window.selectPreviousKeyView(nil) }
                    else { window.selectNextKeyView(nil) }
                    if let view = window.firstResponder as? NSView, view.isDescendant(of: self.menuPopover.rows) {
                        self.menuPopover.reveal(view)
                    }
                    return nil
                }
                let character = event.charactersIgnoringModifiers?.lowercased()
                let key = panelShortcutKey(event, includingNative: true)
                    ?? (flags == [.command] && ["[", "]", "q"].contains(character ?? "") ? character.map { "command-" + $0 } : nil)
                    ?? (flags.isEmpty && event.keyCode == 53 ? "escape" : nil)
                if let key, self.handlePopoverKey(key, in: window) || self.handleTextEditShortcut(key, in: window) { return nil }
                if flags.contains(.command), let character = panelShortcutCharacter(event) ?? character,
                   [",", "k", "[", "]", "1", "2", "q"].contains(character) { return nil }
                return event
            }
            if event.keyCode == 48, directoryVisible, (event.window ?? NSApp.keyWindow) === directoryPanel {
                // Run after AppKit advances the key-view loop, even if there is no display pass.
                DispatchQueue.main.async { [weak self] in self?.workspaceView?.revealFocusedControl() }
            }
            return self.routePanelKeyEvent(event)
        }
        if headless { MenuControl.headlessReduceMotion = true }
        feedback.didExpire = { [weak self] actions in
            var tabs: Set<SettingsTab> = []
            if actions.contains(.appCheck) { tabs.insert(.apps) }
            if actions.contains(.hostPort) { tabs.insert(.hubs) }
            if !actions.isDisjoint(with: [.channelPair, .channelSave]) { tabs.insert(.channels) }
            if !tabs.isEmpty { self?.rebuildSettingsPanel(preservingEditor: true, tabs: tabs) }
        }
        if headless { headlessStatusButton = NSButton(frame: NSRect(x: 0, y: 0, width: 60, height: 24)) }
        else { status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength) }
        if let button = status?.button ?? headlessStatusButton {
            button.target = self
            button.action = #selector(toggleStatusPopover(_:))
        }
        updateStatusItem()
        startNDJSONReader(
            fd: STDIN_FILENO,
            onTimedLine: { companion, line, receivedAt in companion.receive(line, receivedAt: receivedAt) },
            onEOF: { companion in companion.finishAfterDaemonEOF() }
        )
        #if CITO_HEADLESS_ORACLE
        startHeadlessOracleReader()
        #endif
    }
    func control(_ control: NSControl, textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        if textView.hasMarkedText() { return false }
        if control.identifier?.rawValue.hasPrefix("rename_field:") == true {
            guard !draftEditFenceActive else { return true }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                cancelSessionRename(); rebuild(); return true
            }
            if commandSelector == #selector(NSResponder.insertNewline(_:)), NSApp.currentEvent?.isRepeatedKeyDown == true { return true }
            if commandSelector == #selector(NSResponder.insertNewline(_:)), let draft = sessionRenameDraft,
               control === renameField, isCurrentMenuRename(draft) {
                let newTitle = textView.string
                guard !newTitle.trimmedWhitespace.isEmpty, newTitle.unicodeScalars.count <= 128 else {
                    menuBannerError = "Title must contain 1 to 128 characters."
                    renameField?.textColor = CitoPalette.dangerText
                    renameField?.toolTip = menuBannerError
                    renameField?.setAccessibilityHelp(menuBannerError)
                    rebuild(preservingEditor: true); return true
                }
                submitMenuRename(draft, title: newTitle)
                cancelSessionRename(); rebuild(); return true
            }
            return false
        }
        if control === workspaceView?.inspector.title || control === workspaceView?.addressFallback {
            if commandSelector == #selector(NSResponder.insertNewline(_:)) {
                if let event = NSApp.currentEvent, event.type == .keyDown {
                    if let key = directoryReturnKey(event) { handleDirectoryKey(key) }
                } else { handleDirectoryKey("return") }
                return true
            }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) { handleDirectoryKey("escape"); return true }
            return false
        }
        if control.window === settingsPanel {
            guard settingsPanel?.firstResponder === textView, textView.delegate === control else { return false }
            if commandSelector == #selector(NSResponder.insertNewline(_:)) { handleSettingsKey("return"); return true }
            if commandSelector == #selector(NSResponder.cancelOperation(_:)) {
                handleSettingsKey("escape")
                return true
            }
            return false
        }
        if commandSelector == #selector(NSResponder.moveDown(_:)) || commandSelector == #selector(NSResponder.moveUp(_:)) {
            guard control !== composerInputField else { return false }
            handleDirectoryKey(commandSelector == #selector(NSResponder.moveDown(_:)) ? "down" : "up")
            return true
        }
        if commandSelector == #selector(NSResponder.insertNewline(_:)) {
            if control === directorySearchField {
                let event = NSApp.currentEvent.flatMap { $0.type == .keyDown ? $0 : nil }
                if let event {
                    if let key = directoryReturnKey(event) { handleDirectoryKey(key) }
                } else { handleDirectoryKey("return") }
                return true
            }
            // DirectoryComposerField owns its native multiline editor commands.
            return false
        }
        if commandSelector == #selector(NSResponder.cancelOperation(_:)) { handleDirectoryKey("escape"); return true }
        return false
    }
}
