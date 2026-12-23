#if CITO_HEADLESS_ORACLE
import AppKit

// Route the native Copy/Paste actions to the private pasteboard in the menu probe.
private final class OracleFieldEditor: NSTextView {
    override func validateUserInterfaceItem(_ item: any NSValidatedUserInterfaceItem) -> Bool {
        if item.action == #selector(paste(_:)) { return isEditable && appPasteboard.string(forType: .string) != nil }
        return super.validateUserInterfaceItem(item)
    }
    override func copy(_ sender: Any?) {
        let selection = (string as NSString).substring(with: selectedRange())
        appPasteboard.clearContents()
        appPasteboard.setString(selection, forType: .string)
    }
    override func paste(_ sender: Any?) {
        guard let value = appPasteboard.string(forType: .string) else { return }
        let undo = undoManager
        undo?.beginUndoGrouping()
        defer { breakUndoCoalescing(); undo?.endUndoGrouping() }
        insertText(value, replacementRange: selectedRange())
    }
}

private final class OracleFieldCell: NSTextFieldCell {
    let editor = OracleFieldEditor()
    override func fieldEditor(for controlView: NSView) -> NSTextView? { editor }
}

extension Companion {
    private func activityControlSelection(_ id: String) -> Int? {
        guard id.hasPrefix("activity_row:") else { return nil }
        let identity = id.dropFirst("activity_row:".count)
        return directoryMode == "activity" ? activityFilteredItems.firstIndex { $0.activityIdentity.controlID == identity } ?? -1 : -1
    }

    func handleOracleInteraction(_ op: String, _ object: [String: Any]) -> Bool {
        if op == "test_scroll", let id = object["id"] as? String, let offset = object["offset"] as? Double {
            func scroll(_ view: NSView) {
                if let target = view as? NSScrollView, target.identifier?.rawValue == id {
                    var proposed = target.contentView.bounds
                    proposed.origin = NSPoint(x: 0, y: CGFloat(offset))
                    target.contentView.scroll(to: target.contentView.constrainBoundsRect(proposed).origin)
                    target.reflectScrolledClipView(target.contentView)
                }
                for child in view.subviews { scroll(child) }
            }
            for root in [menuPopover.contentViewController?.view, directoryPanel?.contentView].compactMap({ $0 }) { scroll(root) }
            return true
        }
        if op == "test_resize_settings_scroll", let width = object["width"] as? CGFloat,
           let root = settingsPanel?.contentView, (400...root.bounds.width).contains(width) {
            for case let scroll as NSScrollView in root.subviews {
                scroll.setFrameSize(NSSize(width: width, height: scroll.frame.height))
                scroll.layoutSubtreeIfNeeded()
            }
            return true
        }
        if op == "test_restore_placement", let surface = object["surface"] as? String,
           let window = surface == "settings" ? settingsPanel : directoryPanel, let available = NSScreen.main?.visibleFrame {
            let name = (surface == "settings" ? "CitoSettingsWindow" : "CitoDirectoryWindow") + "-" + UUID().uuidString
            defer { window.setFrameAutosaveName(""); NSWindow.removeFrame(usingName: name) }
            window.center()
            let saved = window.frame
            window.saveFrame(usingName: name)
            var area = available
            switch object["coverage"] as? String {
            case "partial": area.size.width = saved.maxX - available.minX - 20
            case "none": area.origin.x = saved.maxX + 20
            default: break
            }
            window.setFrameOrigin(NSPoint(x: saved.minX - 40, y: saved.minY - 20))
            window.restorePlacement(named: name, visibleFrames: [area], fallback: area)
            diagnostic("restore-placement \(available.contains(saved)) \(area.intersects(saved)) \(area.contains(window.frame)) \(window.frame == saved)")
            return true
        }
        if op == "test_main_menu_shortcuts", let window = settingsPanel, let root = window.contentView,
           let replacement = object["replacement"] as? String {
            let field = NSTextField(frame: NSRect(x: 20, y: 20, width: 160, height: 24))
            let cell = OracleFieldCell(textCell: "Original")
            cell.isEditable = true
            cell.isSelectable = true
            field.cell = cell
            field.identifier = NSUserInterfaceItemIdentifier("test_main_menu_field")
            root.addSubview(field)
            window.handlesNativeShortcuts = false
            makeEventProbeKey(window)
            window.makeFirstResponder(field)
            guard let editor = field.currentEditor() as? OracleFieldEditor else { return true }
            editor.allowsUndo = true
            let undo = editor.undoManager
            let groupsByEvent = undo?.groupsByEvent ?? true
            undo?.groupsByEvent = false
            defer { undo?.groupsByEvent = groupsByEvent }
            let shortcuts: [(String, UInt16)] = [("a", 0), ("c", 8), ("v", 9), ("z", 6), ("w", 13)]
            for (character, keyCode) in shortcuts {
                if character == "v" {
                    appPasteboard.clearContents()
                    appPasteboard.setString(replacement, forType: .string)
                }
                guard let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0,
                    windowNumber: window.windowNumber, context: nil, characters: character, charactersIgnoringModifiers: character, isARepeat: false, keyCode: keyCode) else { continue }
                let isKey = NSApp.keyWindow === window && window.firstResponder === editor
                let handled = NSApp.mainMenu?.performKeyEquivalent(with: event) == true
                let selection = window.firstResponder === editor ? editor.selectedRange().length : -1
                let observed = character == "c" ? appPasteboard.string(forType: .string) ?? "" : editor.string
                diagnostic("main-menu-key \(character) \(isKey) \(handled) \(selection) \(observed)")
            }
            return true
        }
        if op == "test_window_button_events", let id = object["id"] as? String, let window = settingsPanel,
           let root = window.contentView, let button: NSButton = findView(in: root, id: id) {
            makeEventProbeKey(window)
            let alternate = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 50, height: 50), styleMask: [.titled], backing: .buffered, defer: false)
            alternate.isReleasedWhenClosed = false
            defer { alternate.close() }
            makeEventProbeKey(alternate)
            guard let mouseDown = mouseEvent(.leftMouseDown, in: button),
                  let mouseUp = mouseEvent(.leftMouseUp, in: button) else { return true }
            let wasKey = NSApp.keyWindow === window
            let beforeClick = pendingControls.count
            NSApp.postEvent(mouseUp, atStart: true)
            window.sendEvent(mouseDown)
            diagnostic("window-button-event first-click \(wasKey) \(NSApp.keyWindow === window) \(pendingControls.count - beforeClick)")
            guard NSApp.keyWindow === window, window.makeFirstResponder(button) else { return true }
            let beforeActivation = pendingControls.count
            // Invoke the native button's standard activation once the window is key.
            button.performClick(nil)
            diagnostic("window-button-event key-activation \(pendingControls.count - beforeActivation)")
            return true
        }
        if op == "test_tracked_row_press", let id = object["id"] as? String,
           let window = object["surface"] as? String == "menu" ? menuPopover.rows.window : directoryPanel,
           let root = window.contentView, let control: MenuControl = findView(in: root, id: id),
           !control.isHiddenOrHasHiddenAncestor,
           let down = mouseEvent(.leftMouseDown, in: control), let up = mouseEvent(.leftMouseUp, in: control) {
            let parentPoint = root.convert(down.locationInWindow, from: nil)
            let hit = root.hitTest(root.convert(parentPoint, to: root.superview))
            guard hit === control else { diagnostic("tracked-row-press miss: \(id)"); return true }
            // Retain the original native item: resolving by title after the
            // refresh would exercise the replacement reader instead.
            let item = (object["title"] as? String).flatMap { control.menu?.item(withTitle: $0) }
            let timer = Timer(timeInterval: 0, repeats: false) { _ in
                if let refresh = object["refresh"], let data = try? JSONSerialization.data(withJSONObject: refresh) {
                    let tracking = control.isPressed
                    let frame = control.frame
                    self.receive(data)
                    if object["surface"] as? String == "menu" {
                        let mounted: MenuControl? = self.findView(in: root, id: id)
                        diagnostic("tracked-menu-press \(id) \(tracking) \(mounted === control) \(control.frame == frame) \(control.isEnabled) \(control.isHovered) \(control.isPressed)")
                    }
                }
                if object["refresh"] != nil {
                    let mounted: MenuControl? = self.findView(in: root, id: id)
                    diagnostic("tracked-row-press \(RunLoop.current.currentMode == .eventTracking) \(mounted === control) \(self.selectedActivity?.activityIdentity.controlID ?? "")")
                }
                NSApp.postEvent(up, atStart: true)
            }
            RunLoop.main.add(timer, forMode: .eventTracking)
            control.mouseDown(with: down)
            timer.invalidate()
            if let item, item.isEnabled, let action = item.action {
                let delivered = NSApp.sendAction(action, to: item.target, from: item)
                diagnostic("tracked-menu-release \(item.title) \(delivered)")
            }
            diagnostic("tracked-row-release")
            return true
        }
        if op == "test_menu_open" || op == "test_status_click" {
            if op == "test_status_click" || !menuPopover.isShown { pressTestStatusButton() }
            if object["deactivate"] as? Bool == true, let window = testStatusAnchor {
                sendActivationEvent(.applicationDeactivated, to: window)
            }
            return true
        }
        if op == "test_menu_close" { closeStatusPopover(); return true }
        if op == "test_hover", let id = object["id"] as? String, let hovered = object["hovered"] as? Bool {
            let roots = [menuPopover.isShown ? menuPopover.rows : nil, directoryPanel?.contentView, settingsPanel?.contentView].compactMap { $0 }
            if let control = roots.lazy.compactMap({ self.findView(in: $0, id: id, as: MenuControl.self) }).first,
               let window = control.window {
                control.updateTrackingAreas()
                if control.trackingAreas.contains(where: { $0.owner === control && $0.options.contains(.mouseEnteredAndExited) }),
                   let event = NSEvent.enterExitEvent(with: hovered ? .mouseEntered : .mouseExited,
                        location: control.convert(NSPoint(x: control.bounds.midX, y: control.bounds.midY), to: nil),
                        modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber, context: nil,
                        eventNumber: 0, trackingNumber: 0, userData: nil) {
                    if hovered { control.mouseEntered(with: event) } else { control.mouseExited(with: event) }
                }
            }
            return true
        }
        if op == "test_directory_query", let query = object["query"] as? String {
            if directoryPanel == nil { openDirectoryPanel() }
            if let field = directorySearchField {
                field.stringValue = query
                controlTextDidChange(Notification(name:NSControl.textDidChangeNotification,object:field))
            }
            return true
        }
        if op == "test_editor_marked", let value = object["value"] as? String {
            let window: NSWindow?
            switch object["surface"] as? String {
            case "menu": window = menuPopover.rows.window
            case "directory": window = directoryInteractionWindow
            default: window = settingsPanel
            }
            if let editor = window?.firstResponder as? NSTextView {
                editor.setMarkedText(value, selectedRange:NSRange(location:value.utf16.count,length:0), replacementRange:editor.selectedRange())
                if object["reveal_caret"] as? Bool == true { editor.scrollRangeToVisible(editor.selectedRange()) }
            }
            return true
        }
        if op == "test_cancel_marked", let editor = directoryInteractionWindow?.firstResponder as? NSTextView, editor.hasMarkedText() {
            editor.insertText("", replacementRange: editor.markedRange())
            return true
        }
        if op == "test_end_editing" {
            for window in [settingsPanel, menuPopover.rows.window, directoryPanel, testWorkspaceSheet?.alert.window].compactMap({ $0 }) { window.makeFirstResponder(nil) }
            return true
        }
        if confirmationSheet?.parent === settingsPanel && confirmationSheet != nil, ["test_settings_scroll", "test_settings_input"].contains(op) { return true }
        if (op == "test_focus_field" || (op == "test_settings_input" && object["value"] is String)),
           let id = object["id"] as? String,
           ["settings_hub_issuer", "settings_hub_client_id", "settings_hub_redirect_port"].contains(id),
           settingsActiveTab == "hubs", hubForm.isOpen, hubForm.draft.authMode == .oidc, !editingBuiltinHub,
           confirmationSheet == nil, !draftEditFenceActive, !hubForm.draft.oidcManualExpanded {
            hubForm.draft.oidcManualExpanded = true
            rebuildSettingsPanel(syncFields: true)
        }
        if op == "test_focus_field", let id = object["id"] as? String {
            if id == "directory_table" { directoryPanel?.makeFirstResponder(directoryTableView); return true }
            for window in [menuPopover.isShown ? menuPopover.rows.window : nil, settingsInteractionWindow, directoryInteractionWindow].compactMap({ $0 }) {
                if let root = window.contentView, let text: NSTextView = findView(in: root, id: id), text.isSelectable {
                    window.makeFirstResponder(text)
                    text.selectAll(nil)
                    return true
                }
                if let root = window.contentView, let field: NSTextField = findView(in: root, id: id), field.isSelectable, field.isEnabled {
                    // Hidden panels never receive AppKit's order-front key-loop pass.
                    window.recalculateKeyViewLoop()
                    window.makeFirstResponder(field)
                    field.selectText(nil)
                    if object["caret_only"] as? Bool == true, let editor = field.currentEditor() as? NSTextView {
                        editor.setSelectedRange(NSRange(location: 0, length: 0))
                    }
                    return true
                }
                if let root = window.contentView, let button: MenuControl = findView(in: root, id: id),
                   button.canBecomeKeyView {
                    window.makeFirstResponder(button)
                    return true
                }
            }
            diagnostic("focusable control not found: \(id)"); return true
        }
        if op == "test_settings_scroll", let offset = object["offset"] as? Double {
            for case let scroll as NSScrollView in settingsPanel?.contentView?.subviews ?? [] where !scroll.isHidden {
                let top=max(0,(scroll.documentView?.frame.height ?? 0)-scroll.contentSize.height)
                scroll.contentView.scroll(to:NSPoint(x:0,y:max(0,min(top,CGFloat(offset)))))
                scroll.reflectScrolledClipView(scroll.contentView)
            }
            return true
        }
        if op == "test_settings_input", let id = object["id"] as? String, let value = object["value"] as? String {
            let directoryField: NSTextField? = directoryInteractionWindow?.contentView.flatMap { findView(in: $0, id: id) }
            if let field = directoryField.flatMap({ $0.identifier?.rawValue == id ? $0 : nil }) ?? settingsFieldControls[id] ?? (settingsPanel?.contentView.flatMap { findView(in: $0, id: id, as: NSTextField.self) }) ?? findView(in: menuPopover.rows, id: id, as: NSTextField.self) {
                if object["via_editor"] as? Bool == true {
                    if let editor = field.currentEditor() as? NSTextView, editor.isEditable {
                        editor.insertText(value, replacementRange: editor.hasMarkedText() ? editor.markedRange() : editor.selectedRange())
                    }
                } else if let editor = field.currentEditor() as? NSTextView, editor.isEditable {
                    editor.insertText(value, replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
                } else if field.isEditable {
                    field.stringValue = value
                    field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
                }
            }
            return true
        }
        if op == "test_composer_input", let value = object["value"] as? String {
            if let field = composerInputField {
                guard !activityClearConfirm, field.isEditable else { return true }
                if let editor = field.currentEditor() as? NSTextView, editor.isEditable {
                    editor.insertText(value, replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
                } else {
                    field.stringValue = value
                    controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
                }
            }
            return true
        }
        if op == "test_clipboard", let text = object["text"] as? String {
            appPasteboard.clearContents()
            appPasteboard.setString(text, forType: .string)
            return true
        }
        if op == "test_menu_key", let key = object["key"] as? String, menuPopover.isShown, let window = menuPopover.rows.window {
            let escape = key == "escape"
            let text = escape ? "\u{1b}" : "\r"
            if let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                windowNumber: window.windowNumber, context: nil, characters: text, charactersIgnoringModifiers: text,
                isARepeat: false, keyCode: escape ? 53 : 36) { NSApp.sendEvent(event) }
            return true
        }
        if ["test_settings_key", "test_directory_key"].contains(op), let key = object["key"] as? String {
            let window: NSWindow? = op == "test_settings_key" ? settingsInteractionWindow : directoryInteractionWindow
            if object["via"] as? String == "responder", key == "space" {
                if let window, let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                    windowNumber: window.windowNumber, context: nil, characters: " ", charactersIgnoringModifiers: " ", isARepeat: false, keyCode: 49) {
                    window.firstResponder?.keyDown(with: event)
                }
                return true
            }
            if object["via"] as? String == "field" {
                let commands = ["up": #selector(NSResponder.moveUp(_:)), "down": #selector(NSResponder.moveDown(_:)),
                                "return": #selector(NSResponder.insertNewline(_:)), "escape": #selector(NSResponder.cancelOperation(_:))]
                let handled: Bool
                if let editor = window?.firstResponder as? NSTextView, let field = editor.delegate as? NSTextField,
                   field.currentEditor() === editor, let selector = commands[key] {
                    handled = field.delegate?.control?(field, textView: editor, doCommandBy: selector) ?? false
                } else {
                    handled = false
                }
                diagnostic("field-key {\"handled\":\(handled)}")
                return true
            }
            if let sheet = confirmationSheet, window === sheet.alert.window {
                let keys: [String: (String, UInt16)] = ["escape": ("\u{1b}", 53), "return": ("\r", 36), "space": (" ", 49)]
                if let (text, code) = keys[key], let window,
                   let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                       windowNumber: window.windowNumber, context: nil, characters: text, charactersIgnoringModifiers: text,
                       isARepeat: false, keyCode: code) {
                    if !handleConfirmationKey(event, in: window), !window.performKeyEquivalent(with: event) { window.firstResponder?.keyDown(with: event) }
                }
                return true
            }
            if object["via"] as? String == "panel" {
                let escape = key == "escape"
                let character = object["characters"] as? String ?? (escape ? "\u{1b}" : key.hasSuffix("comma") ? "," : String(key.suffix(1)))
                let flags: NSEvent.ModifierFlags = escape ? [] : key.hasPrefix("shift-") ? [.command, .shift] : [.command]
                let keyCode = (object["key_code"] as? UInt16) ?? (escape ? 53 : UInt16.max)
                if let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: window?.windowNumber ?? 0, context: nil, characters: character, charactersIgnoringModifiers: character, isARepeat: false, keyCode: keyCode) {
                    _ = window?.performKeyEquivalent(with: event)
                }
                return true
            }
            if op == "test_settings_key" { handleSettingsKey(key) } else { handleDirectoryKey(key) }
            return true
        }
        if op == "test_expire_copy_feedback", let id = object["id"] as? String {
            let roots = [menuPopover.rows, settingsPanel?.contentView, directoryPanel?.contentView].compactMap { $0 }
            for root in roots {
                if let control: MenuControl = findView(in: root, id: id), let key = control.feedbackKey {
                    if let delay = object["after_seconds"] as? TimeInterval, feedback.contains(key) {
                        feedback.set(key, until: Date().addingTimeInterval(delay))
                    } else {
                        feedback.expire(key)
                    }
                    return true
                }
            }
            return true
        }
        if ["test_pick", "test_picker_wheel"].contains(op), let id = object["id"] as? String {
            let roots = [menuPopover.rows, directoryVisible ? directoryInteractionWindow?.contentView : nil,
                         settingsVisible ? settingsInteractionWindow?.contentView : nil].compactMap { $0 }
            guard let picker = roots.lazy.compactMap({ self.findView(in: $0, id: id, as: InventoryPicker.self) }).first else { return true }
            if op == "test_pick", picker.isEnabled, let choice = object["choice"] as? String,
               let item = picker.itemArray.first(where: { $0.identifier?.rawValue == choice }) {
                picker.select(item)
                picker.sendAction(picker.action, to: picker.target)
            } else if op == "test_picker_wheel", let dy = object["dy"] as? Int32, let window = picker.window,
                      let raw = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 1, wheel1: dy, wheel2: 0, wheel3: 0),
                      let event = NSEvent(cgEvent: raw) {
                let point = NSPoint(x: picker.bounds.midX, y: picker.bounds.midY)
                if let root = window.contentView, root.hitTest(picker.convert(point, to: root.superview)) === picker {
                    picker.scrollWheel(with: event)
                }
            }
            return true
        }
        if op == "test_menu_command", let id = object["id"] as? String, let path = object["path"] as? [String],
           let control: NSControl = findView(in: menuPopover.rows, id: id), control.isEnabled,
           !control.isHiddenOrHasHiddenAncestor, menuPopover.isShown {
            var menu = control.menu
            for (index, title) in path.enumerated() {
                guard let item = menu?.item(withTitle: title), item.isEnabled else { return true }
                if index == path.count - 1, let action = item.action {
                    NSApp.sendAction(action, to: item.target, from: item)
                }
                menu = item.submenu
            }
            return true
        }
        if op == "test_directory_pointer_menu", let id = object["id"] as? String, let table = directoryTableView,
           let row = (0..<table.numberOfRows).first(where: { row in
               guard let cell = table.view(atColumn: 0, row: row, makeIfNecessary: true) else { return false }
               return (cell as? DirectoryPeerCellView)?.inspectionId == id || findView(in: cell, id: id, as: NSView.self) != nil
           }) {
            table.scrollRowToVisible(row)
            table.layoutSubtreeIfNeeded()
            let rect = table.visibleRect.intersection(table.rect(ofRow: row))
            guard !rect.isEmpty, let event = mouseEvent(.rightMouseDown, in: table, at: NSPoint(x: rect.midX, y: rect.midY)) else { return true }
            // Ask the actual table for the contextual menu without starting AppKit's tracking loop.
            let menu = table.menu(for: event)
            let snapshot: [String: Any] = ["titles": menu?.items.map(\.title) as Any? ?? NSNull(),
                                           "clicked_row": row, "selected_row": table.selectedRow]
            diagnostic("directory-pointer-menu " + String(decoding: try! JSONSerialization.data(withJSONObject: snapshot), as: UTF8.self))
            if let title = object["title"] as? String, let item = menu?.item(withTitle: title), item.isEnabled, let action = item.action {
                NSApp.sendAction(action, to: item.target, from: item)
            }
            return true
        }
        if op == "test_settings_menu_command", let id = object["id"] as? String, let title = object["title"] as? String,
           let root = settingsInteractionWindow?.contentView {
            if let control: MenuControl = findView(in: root, id: id), control.isEnabled, !control.isHiddenOrHasHiddenAncestor,
               let menu = control.menu, let index = menu.items.firstIndex(where: { $0.title == title }) {
                menu.performActionForItem(at: index)
            }
            return true
        }
        if op == "test_directory_menu_command", let id = object["id"] as? String, let title = object["title"] as? String,
           let root = directoryPanel?.contentView {
            let menu = findView(in: root, id: id, as: MenuControl.self)?.menu ?? directoryTableView.flatMap { table in
                (0..<table.numberOfRows).lazy.compactMap { table.view(atColumn: 0, row: $0, makeIfNecessary: false) }
                    .compactMap { $0 as? DirectoryPeerCellView }.first { $0.inspectionId == id }?.menu
            }
            if let item = menu?.items.first(where: { $0.title == title }), let action = item.action, item.isEnabled {
                NSApp.sendAction(action, to: item.target, from: item)
            }
            return true
        }
        if op == "test_select_inbox_scope", let id = object["id"] as? String, id.hasPrefix("scope:"),
           let value = object["value"] as? String {
            if let root = settingsInteractionWindow?.contentView,
               let pill: MenuControl = findView(in: root, id: id), pill.isEnabled, !pill.isHiddenOrHasHiddenAncestor,
               let item = pill.menu?.items.first(where: { $0.representedObject as? String == value }),
               item.isEnabled, let action = item.action {
                NSApp.sendAction(action, to: item.target, from: item)
            }
            return true
        }
        if op == "test_control", let id = object["id"] as? String {
            if id == "close_settings" {
                if settingsVisible && confirmationSheet == nil { settingsPanel?.performClose(nil) }
                return true
            }
            if id == "close_directory" {
                if directoryVisible { directoryPanel?.performClose(nil) }
                return true
            }
            let roots: [NSView]
            if let row = activityControlSelection(id) {
                guard row >= 0, !activityClearConfirm, let table = directoryTableView else { return true }
                if object["pointer"] as? Bool == true, let window = table.window {
                    makeEventProbeKey(window)
                    let rect = table.rect(ofRow: row)
                    let point = NSPoint(x: rect.midX, y: rect.midY)
                    guard let down = mouseEvent(.leftMouseDown, in: table, at: point),
                          let up = mouseEvent(.leftMouseUp, in: table, at: point) else { return true }
                    NSApp.postEvent(up, atStart: true)
                    window.sendEvent(down)
                    return true
                }
                table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
                openActivitySelection(row, editing: false)
                return true
            }
            roots = [menuPopover.rows, directoryVisible ? directoryInteractionWindow?.contentView : nil,
                 settingsVisible ? settingsInteractionWindow?.contentView : nil].compactMap { $0 }
            if let control = roots.lazy.compactMap({ self.findView(in: $0, id: id, as: NSControl.self) })
                .first(where: { !$0.isHiddenOrHasHiddenAncestor }) {
                if object["focus_only"] as? Bool == true {
                    if control.canBecomeKeyView { control.window?.makeFirstResponder(control) }
                    return true
                }
                if let control = control as? MenuControl {
                    if let edge = object["segment_press"] as? String {
                        probeSegmentPress(control, edge: edge, commit: object["commit"] as? Bool == true)
                    } else if object["pointer"] as? Bool == true, let window = control.window,
                       let down = mouseEvent(.leftMouseDown, in: control), let up = mouseEvent(.leftMouseUp, in: control) {
                        makeEventProbeKey(window)
                        if control.superview is SegmentBar {
                            // Drive the real content hit test and pointer tracker without relying on OS activation.
                            if let root = window.contentView {
                                let point = root.convert(down.locationInWindow, from: nil)
                                if root.hitTest(root.convert(point, to: root.superview)) === control,
                                   control.visibleRect.contains(control.convert(down.locationInWindow, from: nil)) {
                                    var events = [up].makeIterator()
                                    control.trackWindowPress { events.next() }
                                }
                            }
                        } else {
                            NSApp.postEvent(up, atStart: true)
                            window.sendEvent(down)
                        }
                    } else if object["inspect_pressed"] as? Bool == true {
                        observe(in: requestedAppearance(object)) {
                            control.trackWindowPress {
                                inspectMenu()
                                return nil
                            }
                        }
                    } else if let drag = object["drag"] as? [Bool], let window = control.window {
                        func mouse(_ type: NSEvent.EventType, inside: Bool) -> NSEvent? {
                            let bounds = control.bounds
                            let location = control.convert(NSPoint(x: inside ? bounds.midX : bounds.maxX + 5, y: bounds.midY), to: nil)
                            return NSEvent.mouseEvent(with: type, location: location, modifierFlags: [], timestamp: 0,
                                windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 0)
                        }
                        if let releasedInside = drag.last {
                            // Resolve each event after responder changes that can relayout the row.
                            var events = (drag.map { (NSEvent.EventType.leftMouseDragged, $0) } + [(.leftMouseUp, releasedInside)]).makeIterator()
                            control.trackWindowPress { events.next().flatMap { mouse($0.0, inside: $0.1) } }
                        }
                    } else {
                        let reduceMotion = object["reduce_motion"] as? Bool
                        MenuControl.headlessReduceMotion = reduceMotion ?? true
                        defer { MenuControl.headlessReduceMotion = true }
                        _ = control.accessibilityPerformPress()
                        if reduceMotion != nil { inspectMenu() }
                    }
                } else if let button = control as? NSButton, button.isEnabled { button.performClick(nil) }
                return true
            }
            if id.hasPrefix("dir_peer:"), let table = directoryTableView {
                let scopedId = String(id.dropFirst("dir_peer:".count))
                let row = directoryRows.isEmpty ? directoryFilteredPeers.firstIndex { $0.scoped_id == scopedId }
                    : directoryRows.firstIndex {
                        if case .peer(let peer) = $0 { return peer.scoped_id == scopedId }
                        return false
                    }
                if let row {
                    table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
                }
            }
            return true
        }
        return false
    }

    func popoverShouldClose(_ popover: NSPopover) -> Bool {
        // AppKit defers transient dismissal after resign-key; currentEvent may
        // already be nil or unrelated. The oracle does not own desktop focus.
        // Explicit close() bypasses this delegate, including our Escape action.
        !headless || (NSApp.isActive && popover.contentViewController?.view.window?.isKeyWindow == true)
    }

    private func pressTestStatusButton() {
        guard let button = headlessStatusButton else { return }
        if testStatusAnchor == nil {
            let frame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1024, height: 768)
            let rect = NSRect(x: frame.midX, y: frame.maxY - button.bounds.height, width: button.bounds.width, height: button.bounds.height)
            let panel = NSPanel(contentRect: rect, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
            panel.alphaValue = 0
            panel.ignoresMouseEvents = true
            panel.contentView?.addSubview(button)
            panel.orderFrontRegardless()
            testStatusAnchor = panel
        }
        // Unlike a live status click, performClick does not activate the app.
        // The transient popover needs that activation before it can become key.
        if let window = button.window { sendActivationEvent(.applicationActivated, to: window) }
        button.performClick(nil)
        // The oracle drives native enter/exit events explicitly. Keep the desktop
        // pointer out of this window just as it is kept out of the anchor.
        menuPopover.rows.window?.ignoresMouseEvents = true
    }

    private func sendActivationEvent(_ subtype: NSEvent.EventSubtype, to window: NSWindow) {
        // Exercise the real in-process key window without taking system-wide foreground focus.
        if let activation = NSEvent.otherEvent(with: .appKitDefined, location: .zero,
           modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
           context: nil, subtype: subtype.rawValue, data1: 0, data2: 0) {
            NSApp.sendEvent(activation)
        }
    }

    func makeEventProbeKey(_ window: NSWindow) {
        sendActivationEvent(.applicationActivated, to: window)
        window.orderFrontRegardless()
        window.makeMain()
        window.makeKey()
    }

    private func probeSegmentPress(_ control: MenuControl, edge: String, commit: Bool) {
        guard control.superview is SegmentBar else { return }
        let bounds = control.bounds
        let x = edge == "left" ? bounds.minX + 0.5 : edge == "right" ? bounds.maxX - 0.5 : bounds.midX
        let y = edge == "bottom" ? bounds.minY + 0.5 : edge == "top" ? bounds.maxY - 0.5 : bounds.midY
        let point = NSPoint(x: x, y: y)
        guard let root = control.window?.contentView,
              let up = mouseEvent(.leftMouseUp, in: control, at: point) else { return }
        let location = root.convert(point, from: control)
        guard root.hitTest(root.convert(location, to: root.superview)) === control,
              control.visibleRect.contains(point) else {
            diagnostic("segment-press miss")
            return
        }
        var measured = false
        control.trackWindowPress {
            guard !measured else { return nil }
            measured = true
            diagnostic("segment-press \(control.isPressed)")
            return commit ? up : nil
        }
    }

    private func mouseEvent(_ type: NSEvent.EventType, in view: NSView, at point: NSPoint? = nil) -> NSEvent? {
        guard let window = view.window else { return nil }
        return NSEvent.mouseEvent(with: type, location: view.convert(point ?? NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil),
            modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
            context: nil, eventNumber: 0, clickCount: 1, pressure: 0)
    }
}
#endif
