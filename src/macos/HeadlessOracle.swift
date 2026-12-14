#if CITO_HEADLESS_ORACLE
import AppKit

// Record real tracking cancellation without opening a native menu in tests.
final class HeadlessMenu: NSMenu {
    var trackingCancellations = 0
    override func cancelTracking() {
        trackingCancellations += 1
        super.cancelTracking()
    }
}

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
    private let editor = OracleFieldEditor()
    override func fieldEditor(for controlView: NSView) -> NSTextView? { editor }
}

extension Companion {
    private var settingsInteractionWindow: NSWindow? { activeUninstallAlert?.window ?? settingsPanel }
    private var directoryInteractionWindow: NSWindow? { testWorkspaceSheet?.alert.window ?? directoryPanel }

    // Beginning a native sheet would order the hidden parent window on screen.
    func presentOffscreenWorkspaceSheet(_ alert: NSAlert, finish: @escaping (NSApplication.ModalResponse) -> Void) {
        testWorkspaceSheet = (alert, finish)
        alert.window.appearance = testAppearance
        alert.layout()
        alert.window.layoutIfNeeded()
        for button in alert.buttons {
            button.target = self
            button.action = #selector(pressWorkspaceSheetButton(_:))
        }
    }

    @objc private func pressWorkspaceSheetButton(_ sender: NSButton) {
        guard sender.isEnabled, let sheet = testWorkspaceSheet,
              let index = sheet.alert.buttons.firstIndex(of: sender) else { return }
        testWorkspaceSheet = nil
        sheet.finish(index == 0 ? .alertFirstButtonReturn : .alertSecondButtonReturn)
    }

    func flushDirtyViews() {
        guard headless else { return }
        renderingForInspection = true
        defer { renderingForInspection = false }
        if menuState.dirty && hasRenderedState { rebuild(preservingEditor: true) }
        if settingsDirty, settingsPanel != nil { rebuildSettingsPanel(preservingEditor: true) }
        flushDeferredSettings()
        if directoryDirty, directoryPanel != nil { refreshDirectoryViews() }
    }

    private func activityControlSelection(_ id: String) -> Int? {
        guard id.hasPrefix("activity_row:") else { return nil }
        let identity = id.dropFirst("activity_row:".count)
        return directoryMode == "activity" ? activityFilteredItems.firstIndex { $0.activityIdentity.controlID == identity } ?? -1 : -1
    }

    private func appearanceTargets() -> [any NSAppearanceCustomization] {
        var targets: [any NSAppearanceCustomization] = cardMenu.items.compactMap { $0.view }
        for window in [directoryPanel, settingsPanel, activeUninstallAlert?.window, testWorkspaceSheet?.alert.window].compactMap({ $0 }) {
            targets.append(window)
            if let root = window.contentView { targets.append(root) }
        }
        return targets
    }

    private func observe(in appearance: NSAppearance?, _ observation: () -> Void) {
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

    func handleHeadlessTestCommand(_ data: Data) -> Bool {
        // Headless hooks exercise the same four-surface control handlers.
        if headless, let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let op = object["op"] as? String {
            func requestedAppearance() -> NSAppearance? {
                switch object["appearance"] as? String {
                case "light": return NSAppearance(named: .aqua)
                case "dark": return NSAppearance(named: .darkAqua)
                default: return nil
                }
            }
            if op == "test_appearance" {
                if let appearance = requestedAppearance() {
                    testAppearance = appearance
                    for target in appearanceTargets() { target.appearance = appearance }
                }
                flushDirtyViews()
                return true
            }
            if op == "test_key_event", let character = object["character"] as? String {
                let modifiers = object["modifiers"] as? [String] ?? []
                var flags: NSEvent.ModifierFlags = []
                for (name, flag) in [("command", NSEvent.ModifierFlags.command), ("shift", .shift), ("option", .option), ("control", .control), ("capsLock", .capsLock)] where modifiers.contains(name) { flags.insert(flag) }
                let surface = object["surface"] as? String
                if surface == "menu" { flushDirtyViews() }
                let window = surface == "directory" ? directoryPanel : surface == "settings" ? settingsPanel : nil
                if let window { makeEventProbeKey(window) }
                if let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: window?.windowNumber ?? 0, context: nil, characters: character, charactersIgnoringModifiers: character, isARepeat: object["repeat"] as? Bool == true, keyCode: (object["key_code"] as? UInt16) ?? UInt16.max) {
                    if surface == "menu" { _ = cardMenu.performKeyEquivalent(with: event) }
                    else { NSApp.sendEvent(event) }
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
                let window = object["surface"] as? String == "directory" ? directoryPanel : settingsInteractionWindow
                let backward = object["backward"] as? Bool == true
                if let editor = window?.firstResponder as? NSTextView {
                    if backward { editor.insertBacktab(nil) } else { editor.insertTab(nil) }
                } else if let window {
                    window.recalculateKeyViewLoop()
                    if backward { window.selectPreviousKeyView(nil) } else { window.selectNextKeyView(nil) }
                }
                return true
            }
            if op == "test_open_quick_select" { openQuickSelect(); return true }
            if op == "test_resize_panel", let width = object["width"] as? CGFloat, let height = object["height"] as? CGFloat {
                let panel = object["surface"] as? String == "settings" ? settingsPanel : directoryPanel
                panel?.setContentSize(NSSize(width: width, height: height))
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
                    openDirectoryPanel(mode: object["mode"] as? String ?? "directory",
                                       session: object["quick_select"] as? Bool == true ? .quickSelect : .standard)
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
            if op == "test_render_state" {
                func containsRename(_ view: NSView) -> Bool {
                    view.identifier?.rawValue.hasPrefix("rename_field:") == true || view.subviews.contains(where: containsRename)
                }
                let windows = [settingsPanel, directoryPanel].compactMap { $0 }
                let effects = windows.flatMap { $0.contentView?.subviews.compactMap { $0 as? NSVisualEffectView } ?? [] }
                let snapshot: [String: Any] = [
                    "menu_open": menuState.isOpen, "menu_dirty": menuState.dirty, "menu_rebuilds": rebuildCount,
                    "mounted_rename": cardMenu.items.compactMap { $0.view }.contains(where: containsRename),
                    "directory_open": directoryVisible, "directory_dirty": directoryDirty, "directory_reloads": directoryReloadCount,
                    "quick_select_return_pid": previousFrontmostApp.map { Int($0.processIdentifier) } ?? 0,
                    "composer_reference": currentComposerReference.map { ["hub": $0.hub, "signal_id": $0.scopedID] as Any } ?? NSNull(),
                    "settings_open": settingsVisible, "settings_dirty": settingsDirty, "settings_rebuilds": settingsRebuildCount,
                    "status_updates": statusUpdateCount, "unread_count": unreadCount,
                    "status_image": (status?.button ?? headlessStatusButton)?.image.map { String(describing: ObjectIdentifier($0)) } ?? "",
                    "button_tooltip": (status?.button ?? headlessStatusButton)?.toolTip ?? "",
                    "listeners": listeners.count, "directory_peers": directoryAllPeers.count,
                    "collection_counts": [
                        "activity": activityAllItems.count, "available": available.count, "discovery": discovery.count,
                        "fleet": fleet.count, "hubs": hubs.count,
                        "settings.apps": settings?.apps.count ?? 0, "settings.hubs": settings?.hubs.count ?? 0,
                        "settings.channels": settings?.channels?.count ?? 0
                    ],
                    "settings_launch_at_login": settings?.launch_at_login ?? false,
                    "onboarding_checked": hasCheckedFirstLaunchOnboarding,
                    "hover_watch_active": MenuControl.hoverWatchActive,
                    "hovered": MenuControl.activeHovered?.identifier?.rawValue ?? "",
                    "panel_effect_states": effects.map { $0.state.rawValue },
                    "panel_uses_window_background": effects.map { $0.material == .windowBackground },
                    "panel_uses_normal_level": windows.map { $0.level == .normal }
                ]
                diagnostic("render-state " + String(data: try! JSONSerialization.data(withJSONObject: snapshot, options: [.sortedKeys]), encoding: .utf8)!)
                return true
            }
            if op == "test_text_metrics" {
                let strings = object["strings"] as? [String] ?? []
                let widths = [CGFloat(10.5), 11, 12, 13, 15].flatMap { size in
                    [NSFont.Weight.regular, .medium, .semibold, .bold].flatMap { weight in
                        strings.map { text -> [String: Any] in
                            let font = NSFont.systemFont(ofSize: size, weight: weight)
                            let reference = NSTextField(labelWithString: text); reference.font = font
                            return ["text": text, "size": size, "expected": ceil(reference.fittingSize.width), "actual": measureTextWidth(text, font: font)]
                        }
                    }
                }
                let dates = (object["timestamps"] as? [String] ?? []).map { timestamp -> [String: Any] in
                    let reference = ISO8601DateFormatter()
                    reference.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
                    let date = reference.date(from: timestamp) ?? {
                        reference.formatOptions = [.withInternetDateTime]
                        return reference.date(from: timestamp)
                    }()
                    return ["timestamp": timestamp, "expected": date?.timeIntervalSince1970 as Any? ?? NSNull(), "actual": activityDate(timestamp)?.timeIntervalSince1970 as Any? ?? NSNull(), "relative": relativeTime(timestamp)]
                }
                diagnostic("text-metrics " + String(data: try! JSONSerialization.data(withJSONObject: ["widths": widths, "dates": dates], options: [.sortedKeys]), encoding: .utf8)!)
                return true
            }
            if op == "test_attachment_display", let items = object["attachments"] as? [[String: Any]],
               let json = try? JSONSerialization.data(withJSONObject: items),
               let attachments = try? JSONDecoder().decode([ChannelAttachment].self, from: json) {
                let ids = displayAttachments(attachments).compactMap(\.channel_id)
                diagnostic("attachment-display " + String(decoding: try! JSONEncoder().encode(ids), as: UTF8.self))
                return true
            }
            if op == "test_hover_exit" {
                if let control = MenuControl.activeHovered,
                   let event = NSEvent.enterExitEvent(with: .mouseExited, location: .zero, modifierFlags: [], timestamp: 0,
                       windowNumber: control.window?.windowNumber ?? 0, context: nil, eventNumber: 0, trackingNumber: 0, userData: nil) {
                    control.mouseExited(with: event)
                }
                return true
            }
            if op == "test_panel_resign_key" {
                (object["surface"] as? String == "directory" ? directoryPanel : settingsPanel)?.resignKey()
                return true
            }
            if op == "test_tile_scroll_views" {
                let style: NSScroller.Style = object["style"] as? String == "overlay" ? .overlay : .legacy
                // Save the override before any dirty or not-yet-open surface mounts.
                testScrollerStyleOverride = style
                flushDirtyViews()
                if let scroll = directoryScrollView {
                    scroll.scrollerStyle = style
                    scroll.tile()
                    scroll.layoutSubtreeIfNeeded()
                }
                rebuildSettingsPanel(preservingEditor: true, scrollerStyle: style)
                renderingForInspection = true
                defer { renderingForInspection = false }
                rebuild(preservingEditor: true, scrollerStyle: style)
                return true
            }
            if op.hasPrefix("test_"), !["test_menu_open", "test_menu_close"].contains(op) { flushDirtyViews() }
            if op == "test_inspect" || op == "test_inspect_menu" {
                observe(in: requestedAppearance()) { inspectMenu(sampleEdge: object["sample_edge"] as? String) }
                return true
            }
            if op == "test_inspect_placeholder", let id = object["id"] as? String,
               let field = settingsFieldControls[id], let original = field.placeholderAttributedString {
                defer { field.placeholderAttributedString = original }
                let attributes: [NSAttributedString.Key: Any] = object["faint"] as? Bool == true ? [.foregroundColor: NSColor.clear] : [:]
                field.placeholderAttributedString = NSAttributedString(string: String(repeating: original.string, count: 4), attributes: attributes)
                observe(in: requestedAppearance()) { inspectMenu() }
                return true
            }
            if op == "test_inspect_label_height", let root = settingsPanel?.contentView,
               let id = object["id"] as? String, let height = object["height"] as? CGFloat,
               let label: NSTextField = findView(in: root, id: id) {
                // Change the ink center or line capacity without moving the frame center.
                let original = label.frame
                defer { label.frame = original }
                label.frame = NSRect(x: original.minX, y: original.midY - height / 2,
                                     width: original.width, height: height)
                inspectMenu()
                return true
            }
            if op == "test_render_png", let surface = object["surface"] as? String, let path = object["path"] as? String {
                let appearance = requestedAppearance()
                observe(in: appearance) {
                    renderPNG(surface: surface, path: path, appearance: appearance ?? testAppearance,
                              fitSettingsDocument: object["fit_settings_document"] as? Bool == true)
                }
                return true
            }
            if op == "test_render_social_card", let path = object["path"] as? String,
               let logo = object["logo"] as? String {
                renderSocialCard(path: path, logo: logo)
                return true
            }
            if op == "test_scroll", let id = object["id"] as? String, let offset = object["offset"] as? Double {
                func scroll(_ view: NSView) {
                    if let target = view as? NSScrollView, target.identifier?.rawValue == id {
                        target.contentView.scroll(to:NSPoint(x:0,y:CGFloat(offset)))
                        target.reflectScrolledClipView(target.contentView)
                    }
                    for child in view.subviews { scroll(child) }
                }
                for root in cardMenu.items.compactMap({ $0.view }) + [directoryPanel?.contentView].compactMap({ $0 }) { scroll(root) }
                return true
            }
            if op == "test_resize_directory_strip", let width = object["width"] as? CGFloat,
               let root = directoryPanel?.contentView,
               let track: SegmentedPillStrip = findView(in: root, id: "directory_harness_scroll"),
               (0..<track.bounds.width).contains(width), width > 50 {
                track.frame.size.width = width
                track.layoutSubtreeIfNeeded()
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
            if op == "test_tracked_row_press", let id = object["id"] as? String, let window = directoryPanel,
               let root = window.contentView, let control: MenuControl = findView(in: root, id: id),
               !control.isHiddenOrHasHiddenAncestor,
               let down = mouseEvent(.leftMouseDown, in: control), let up = mouseEvent(.leftMouseUp, in: control) {
                let parentPoint = root.convert(down.locationInWindow, from: nil)
                let hit = root.hitTest(root.convert(parentPoint, to: root.superview))
                let timer = Timer(timeInterval: 0, repeats: false) { _ in
                    if let refresh = object["refresh"], let data = try? JSONSerialization.data(withJSONObject: refresh) {
                        self.receive(data)
                    }
                    if object["refresh"] != nil {
                        let mounted: MenuControl? = self.findView(in: root, id: id)
                        diagnostic("tracked-row-press \(RunLoop.current.currentMode == .eventTracking) \(mounted === control) \(self.selectedActivity?.activityIdentity.controlID ?? "")")
                    }
                    NSApp.postEvent(up, atStart: true)
                }
                RunLoop.main.add(timer, forMode: .eventTracking)
                hit?.mouseDown(with: down)
                timer.invalidate()
                diagnostic("tracked-row-release")
                return true
            }
            if op == "test_menu_open" { menuWillOpen(cardMenu); return true }
            if op == "test_menu_close" { menuDidClose(cardMenu); return true }
            if op == "test_menu_command", let id = object["id"] as? String {
                flushDirtyViews()
                if let control = cardMenu.items.compactMap(\.view).lazy.compactMap({ self.findView(in: $0, id: id, as: MenuControl.self) }).first,
                   let command = control.nativeMenuCommand, let menu = command.menu, let index = menu.items.firstIndex(of: command),
                   command.isEnabled {
                    menu.performActionForItem(at: index)
                }
                return true
            }
            if op == "test_hover", let id = object["id"] as? String, let hovered = object["hovered"] as? Bool {
                let roots = cardMenu.items.compactMap { $0.view } + [directoryPanel?.contentView, settingsPanel?.contentView].compactMap { $0 }
                roots.lazy.compactMap { self.findView(in: $0, id: id, as: MenuControl.self) }.first?.setHovered(hovered)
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
                case "menu": window = headlessMenuPanel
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
                for window in [settingsPanel, headlessMenuPanel, directoryPanel, testWorkspaceSheet?.alert.window].compactMap({ $0 }) { window.makeFirstResponder(nil) }
                return true
            }
            if activeUninstallAlert != nil, ["test_settings_scroll", "test_settings_input"].contains(op) { return true }
            if (op == "test_focus_field" || (op == "test_settings_input" && object["value"] is String)),
               let id = object["id"] as? String,
               ["settings_hub_issuer", "settings_hub_client_id", "settings_hub_redirect_port"].contains(id),
               settingsActiveTab == "hubs", hubForm.isOpen, hubForm.auth == "oidc", !editingBuiltinHub,
               activeUninstallAlert == nil, !draftEditFenceActive, !hubForm.oidcManualExpanded {
                hubForm.oidcManualExpanded = true
                rebuildSettingsPanel(syncFields: true)
            }
            if op == "test_focus_field", let id = object["id"] as? String {
                if id.hasPrefix("rename_field:"), let field = renameField, field.isEditable, let root = cardMenu.items.compactMap({ $0.view }).first(where: { findView(in:$0,id:id,as:NSTextField.self) != nil }) {
                    let panel = headlessMenuPanel ?? KeyWindow(contentRect:NSRect(x:0,y:0,width:380,height:600),styleMask:[.titled],backing:.buffered,defer:false)
                    headlessMenuPanel = panel
                    panel.contentView?.addSubview(root)
                    panel.makeFirstResponder(field); field.selectText(nil)
                    return true
                }
                if id == "directory_table" { directoryPanel?.makeFirstResponder(directoryTableView); return true }
                for window in [settingsInteractionWindow, directoryInteractionWindow].compactMap({ $0 }) {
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
                let directoryField = id == "composer_input" ? composerInputField : testWorkspaceSheet?.alert.accessoryView as? NSTextField
                if let field = directoryField.flatMap({ $0.identifier?.rawValue == id ? $0 : nil }) ?? settingsFieldControls[id] ?? (settingsPanel?.contentView.flatMap { findView(in: $0, id: id, as: NSTextField.self) }) ?? cardMenu.items.compactMap({ $0.view }).compactMap({ findView(in: $0, id: id, as: NSTextField.self) }).first {
                    if object["via_editor"] as? Bool == true {
                        if let editor = field.currentEditor() as? NSTextView, editor.isEditable {
                            editor.insertText(value, replacementRange: editor.selectedRange())
                        }
                    } else if field.isEditable {
                        field.stringValue = value
                        field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
                    }
                }
                return true
            }
            if op == "test_composer_input", let value = object["value"] as? String {
                if let field = composerInputField {
                    guard field.isEditable else { return true }
                    field.stringValue = value
                    controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: field))
                }
                return true
            }
            if op == "test_clipboard", let text = object["text"] as? String {
                appPasteboard.clearContents()
                appPasteboard.setString(text, forType: .string)
                return true
            }
            if op == "test_menu_key", let key = object["key"] as? String, let field = renameField {
                let editor = (field.currentEditor() as? NSTextView) ?? NSTextView()
                if field.currentEditor() == nil { editor.string = field.stringValue }
                _ = control(field, textView: editor, doCommandBy: key == "escape" ? #selector(NSResponder.cancelOperation(_:)) : #selector(NSResponder.insertNewline(_:)))
                return true
            }
            if ["test_settings_key", "test_directory_key"].contains(op), let key = object["key"] as? String {
                let window: NSWindow? = op == "test_settings_key" ? settingsInteractionWindow : directoryPanel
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
                if object["via"] as? String == "panel" || window === activeUninstallAlert?.window && activeUninstallAlert != nil {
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
                let roots = cardMenu.items.compactMap { $0.view } + [settingsPanel?.contentView, directoryPanel?.contentView].compactMap { $0 }
                for root in roots {
                    if let control: MenuControl = findView(in: root, id: id), let key = control.feedbackKey {
                        feedback.expire(key)
                        return true
                    }
                }
                return true
            }
            if op == "test_select_directory_hub", let value = object["value"] as? String {
                if let pill = directoryFacetControls["dir_hub_filter"], !pill.isHiddenOrHasHiddenAncestor,
                   let menu = pill.menu, let index = menu.items.firstIndex(where: { $0.representedObject as? String == value }) {
                    menu.performActionForItem(at: index)
                }
                return true
            }
            if op == "test_directory_menu_command", let id = object["id"] as? String, let title = object["title"] as? String,
               let root = directoryPanel?.contentView {
                let menu = findView(in: root, id: id, as: MenuControl.self)?.menu ?? directoryTableView.flatMap { table in
                    (0..<table.numberOfRows).lazy.compactMap { table.view(atColumn: 0, row: $0, makeIfNecessary: false) }
                        .compactMap { $0 as? DirectoryNetworkPeerCellView }.first { $0.inspectionId == id }?.menu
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
            if op == "test_control", let requestedId = object["id"] as? String {
                if requestedId == "close_settings" {
                    if settingsVisible && activeUninstallAlert == nil { settingsPanel?.performClose(nil) }
                    return true
                }
                if requestedId == "close_directory" {
                    if directoryVisible { directoryPanel?.performClose(nil) }
                    return true
                }
                let id = requestedId.hasPrefix("target_hub:") ? "hub:" + requestedId.dropFirst("target_hub:".count) : requestedId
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
                roots = cardMenu.items.filter { !$0.isHidden }.compactMap(\.view) +
                    [directoryVisible ? directoryInteractionWindow?.contentView : nil,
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
                        } else if object["pointer"] as? Bool == true, let window = control.window, control.enclosingMenuItem == nil,
                           let down = mouseEvent(.leftMouseDown, in: control), let up = mouseEvent(.leftMouseUp, in: control) {
                            makeEventProbeKey(window)
                            if control.superview is SegmentedPillStrip || control.enclosingScrollView is SegmentedPillStrip {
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
                        } else if let drag = object["drag"] as? [Bool], let window = control.window, control.enclosingMenuItem == nil {
                            func mouse(_ type: NSEvent.EventType, inside: Bool) -> NSEvent? {
                                let bounds = control.bounds
                                let location = control.convert(NSPoint(x: inside ? bounds.midX : bounds.maxX + 5, y: bounds.midY), to: nil)
                                return NSEvent.mouseEvent(with: type, location: location, modifierFlags: [], timestamp: 0,
                                    windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 0)
                            }
                            if let releasedInside = drag.last, let up = mouse(.leftMouseUp, inside: releasedInside) {
                                // Feed the tracker directly; a nested run loop could handle the next IPC frame before release.
                                var events = (drag.compactMap { mouse(.leftMouseDragged, inside: $0) } + [up]).makeIterator()
                                var inspectPressed = object["inspect_pressed"] as? Bool == true
                                observe(in: requestedAppearance()) {
                                    control.trackWindowPress {
                                        if inspectPressed { inspectPressed = false; inspectMenu() }
                                        return events.next()
                                    }
                                }
                            }
                        } else {
                            let reduceMotion = object["reduce_motion"] as? Bool
                            MenuControl.headlessReduceMotion = reduceMotion
                            defer { MenuControl.headlessReduceMotion = nil }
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
        }
        return false
    }

    private func makeEventProbeKey(_ window: NSWindow) {
        // Exercise the real in-process key window without taking system-wide foreground focus.
        if let activation = NSEvent.otherEvent(with: .appKitDefined, location: .zero,
           modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
           context: nil, subtype: NSEvent.EventSubtype.applicationActivated.rawValue, data1: 0, data2: 0) {
            NSApp.sendEvent(activation)
        }
        window.orderFrontRegardless()
        window.makeMain()
        window.makeKey()
    }

    private func probeSegmentPress(_ control: MenuControl, edge: String, commit: Bool) {
        guard let track = control.superview as? SegmentedPillStrip ?? control.enclosingScrollView as? SegmentedPillStrip else { return }
        // Custom menu items have no window outside native tracking. Attach just
        // this row to a nonpresented panel to exercise the same real hit-test tree.
        let menuItem = cardMenu.items.first { !$0.isHidden && $0.view.map { control.isDescendant(of: $0) } == true }
        let row = menuItem?.view
        let frame = row?.frame
        let probe = row.map { NSPanel(contentRect: $0.bounds, styleMask: .borderless, backing: .buffered, defer: false) }
        if let row, let probe { menuItem?.view = nil; probe.contentView = row }
        defer {
            if let row, let frame { probe?.contentView = nil; row.frame = frame; menuItem?.view = row }
        }
        let bounds = control.bounds
        let x = edge == "left" ? bounds.minX + 0.5 : edge == "right" ? bounds.maxX - 0.5 : bounds.midX
        let point = NSPoint(x: x, y: bounds.midY)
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
            diagnostic("segment-press \(control.isPressed) \(track.contentView.bounds.minY)")
            return commit ? up : nil
        }
    }

    private func mouseEvent(_ type: NSEvent.EventType, in view: NSView, at point: NSPoint? = nil) -> NSEvent? {
        guard let window = view.window else { return nil }
        return NSEvent.mouseEvent(with: type, location: view.convert(point ?? NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil),
            modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
            context: nil, eventNumber: 0, clickCount: 1, pressure: 0)
    }

    // Headless inspection projects real AppKit objects; it does not synthesize a parallel menu model.
    private func renderPNG(surface: String, path: String, appearance: NSAppearance?, fitSettingsDocument: Bool) {
        var restored: [(NSMenuItem, NSView, NSView?, NSRect)] = []
        let view: NSView
        var compositeWindow: NSPanel?
        var restoreSettingsViewport: (() -> Void)?
        if surface == "settings", let window = settingsInteractionWindow, let content = window.contentView {
            view = content
            if fitSettingsDocument, let scroll = content.subviews.compactMap({ $0 as? NSScrollView }).first(where: { !$0.isHidden }),
               let document = scroll.documentView {
                let extra = ceil(document.frame.height - scroll.contentSize.height)
                if extra > 0 {
                    // Expand only the capture viewport; retain the real Settings document and chrome.
                    let windowFrame = window.frame
                    let children = content.subviews.map { ($0, $0.frame) }
                    let origin = scroll.contentView.bounds.origin
                    let scrollTop = scroll.frame.maxY
                    restoreSettingsViewport = {
                        window.setFrame(windowFrame, display: false)
                        children.forEach { $0.0.frame = $0.1 }
                        scroll.contentView.scroll(to: origin)
                        scroll.reflectScrolledClipView(scroll.contentView)
                    }
                    window.setContentSize(NSSize(width: content.bounds.width, height: content.bounds.height + extra))
                    for (child, frame) in children {
                        if child === scroll || child is NSVisualEffectView { child.frame.size.height = frame.height + extra }
                        else if frame.minY >= scrollTop { child.frame.origin.y = frame.minY + extra }
                    }
                    scroll.tile()
                    scroll.contentView.scroll(to: .zero)
                    scroll.reflectScrolledClipView(scroll.contentView)
                }
            }
        }
        else if surface == "directory", let content = directoryInteractionWindow?.contentView { view = content }
        else if surface == "menu" {
            let rows=cardMenu.items.filter { !$0.isHidden }
            let height=rows.reduce(CGFloat(8)) { $0 + ($1.view?.frame.height ?? 9) }
            let composite=FlippedView(frame:NSRect(x:0,y:0,width:CitoMetrics.menuWidth,height:height))
            composite.wantsLayer=true
            composite.appearance = appearance
            composite.effectiveAppearance.performAsCurrentDrawingAppearance {
                composite.layer?.backgroundColor = CitoPalette.surfaceBackground.cgColor
            }
            var y:CGFloat=4
            for row in rows {
                if let child=row.view {
                    restored.append((row,child,child.superview,child.frame))
                    // NSMenu otherwise keeps resetting its custom view's origin to zero.
                    row.view=nil
                    composite.addSubview(child); child.frame.origin=NSPoint(x:0,y:y); y+=child.frame.height
                } else { y+=9 }
            }
            let window=NSPanel(contentRect:composite.bounds,styleMask:.borderless,backing:.buffered,defer:false)
            window.appearance = appearance
            window.contentView=composite
            compositeWindow=window
            view=composite
        } else { diagnostic("render failed: unavailable surface " + surface); return }
        defer {
            for (item,child,parent,frame) in restored {
                child.removeFromSuperview(); child.frame=frame; item.view=child; parent?.addSubview(child)
            }
            compositeWindow?.contentView=nil
            restoreSettingsViewport?()
        }
        if surface == "directory", let table = directoryTableView {
            for row in 0..<min(table.numberOfRows, 100) {
                _ = table.view(atColumn:0, row:row, makeIfNecessary:true)
            }
            table.layoutSubtreeIfNeeded()
        }
        // Behind-window effects cannot sample a desktop in an offscreen panel.
        // Substitute the declared appearance backdrop only for capture, restoring
        // the live material and its root fill before returning to event handling.
        let effects = view.subviews.compactMap { $0 as? NSVisualEffectView }
        let effectVisibility = effects.map { $0.isHidden }
        let surface = view as? SurfaceView
        let originalFill = surface?.fillColor
        effects.forEach { $0.isHidden = true }
        surface?.fillColor = CitoPalette.surfaceBackground
        defer {
            for (effect, hidden) in zip(effects, effectVisibility) { effect.isHidden = hidden }
            if let fill = originalFill { surface?.fillColor = fill }
        }
        view.layoutSubtreeIfNeeded()
        guard let bitmap=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:Int(view.bounds.width*2),pixelsHigh:Int(view.bounds.height*2),bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0) else { diagnostic("render failed: bitmap allocation"); return }
        bitmap.size=view.bounds.size
        // Offscreen visual effects have no desktop to sample. Provide the same opaque
        // Light/Dark backing used by the contrast oracle, then composite real AppKit drawing.
        view.effectiveAppearance.performAsCurrentDrawingAppearance {
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
            NSGraphicsContext.current?.cgContext.scaleBy(x: 2, y: 2)
            CitoPalette.surfaceBackground.setFill()
            view.bounds.fill()
            NSGraphicsContext.restoreGraphicsState()
            view.cacheDisplay(in:view.bounds,to:bitmap)
        }
        // Clip into a separate buffer: drawing a CGImage back into its own backing
        // store aliases pixels. The bitmap CGContext uses pixel coordinates, so
        // scale once to express the rounded path and image rectangle in points.
        let imageRect = NSRect(origin: .zero, size: view.bounds.size)
        guard let captured=bitmap.cgImage,
              let outputBitmap=NSBitmapImageRep(bitmapDataPlanes:nil,pixelsWide:bitmap.pixelsWide,pixelsHigh:bitmap.pixelsHigh,bitsPerSample:8,samplesPerPixel:4,hasAlpha:true,isPlanar:false,colorSpaceName:.deviceRGB,bytesPerRow:0,bitsPerPixel:0),
              let context=NSGraphicsContext(bitmapImageRep:outputBitmap)?.cgContext else { diagnostic("render failed: output bitmap allocation"); return }
        outputBitmap.size=imageRect.size
        context.clear(CGRect(x:0,y:0,width:outputBitmap.pixelsWide,height:outputBitmap.pixelsHigh))
        context.scaleBy(x:2,y:2)
        let radius = view.layer?.cornerRadius ?? 10
        context.addPath(CGPath(roundedRect:imageRect,cornerWidth:radius,cornerHeight:radius,transform:nil)); context.clip()
        context.draw(captured,in:imageRect)
        writePNG(outputBitmap, to: path)
    }

    private func renderSocialCard(path: String, logo: String) {
        let width = 1200, height = 630
        guard let logoImage = NSImage(contentsOfFile: logo),
              let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height,
                  bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                  colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
              let context = NSGraphicsContext(bitmapImageRep: bitmap) else {
            diagnostic("render failed: social card inputs or bitmap allocation"); return
        }
        func rect(_ x: CGFloat, _ top: CGFloat, _ w: CGFloat, _ h: CGFloat) -> NSRect {
            NSRect(x: x, y: CGFloat(height) - top - h, width: w, height: h)
        }
        func label(_ text: String, _ x: CGFloat, _ top: CGFloat, _ font: NSFont, _ color: NSColor) {
            let attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
            let string = text as NSString
            string.draw(at: rect(x, top, 0, string.size(withAttributes: attributes).height).origin, withAttributes: attributes)
        }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        context.imageInterpolation = .high
        NSColor(srgbRed: 0.07, green: 0.08, blue: 0.11, alpha: 1).setFill()
        rect(0, 0, CGFloat(width), CGFloat(height)).fill()
        let accent = NSColor(srgbRed: 0.70, green: 0.82, blue: 1, alpha: 1)
        logoImage.draw(in: rect(64, 42, 60, 60))
        label("Cito", 140, 49, .systemFont(ofSize: 36, weight: .bold), .white)
        let headline = NSFont.systemFont(ofSize: 72, weight: .bold)
        label("Send a signal.", 64, 128, headline, .white)
        label("Wake the right session.", 64, 204, headline, .white)
        label("Send signals between coding agents and people.", 68, 312,
              .systemFont(ofSize: 38, weight: .medium), accent)

        NSColor(srgbRed: 0.14, green: 0.21, blue: 0.32, alpha: 1).setFill()
        NSBezierPath(roundedRect: rect(64, 416, 1072, 154), xRadius: 24, yRadius: 24).fill()
        label("Reply from your Mac or chat", 104, 439, .systemFont(ofSize: 44, weight: .bold), .white)
        label("Your reply wakes the session that asked.", 106, 508, .systemFont(ofSize: 32), accent)
        NSGraphicsContext.restoreGraphicsState()
        writePNG(bitmap, to: path)
    }

    private func writePNG(_ bitmap: NSBitmapImageRep, to path: String) {
        guard let data=bitmap.representation(using:.png,properties:[:]) else { diagnostic("render failed: PNG encoding"); return }
        do { try data.write(to:URL(fileURLWithPath:path),options:.atomic); diagnostic("rendered " + path) }
        catch { diagnostic("render failed: " + error.localizedDescription) }
    }

    private func inspectMenu(sampleEdge: String? = nil) {
        var truncatedLabels: [String] = []
        var overlappingSiblings: [String] = []
        var clippedViews: [String] = []
        var tightPadding: [String] = []
        var nonAnchoredActionBars: [String] = []
        var lowContrastLabels: [String] = []
        var jargonLeaks: [String] = []
        var addressMismatches: [String] = []
        var semanticViolations: [String] = []
        let rawWireTokenPattern = "(?i:\\bbearer\\s+token\\s+required\\b|\\binvalid_grant\\b)"
        let settingsHubRows = resolvedSettingsHubs
        func stripPrefix(_ prefix: String, from value: String) -> String? {
            value.hasPrefix(prefix) ? String(value.dropFirst(prefix.count)) : nil
        }
        let jargonPattern = "(?i:\\bhandle\\b|human nodes?|every human|each human|\\breceive wakes\\b|\\bwake banners?\\b|\\bcito_listen\\b|\\bhub service:|\\bchannel inventory\\b|\\bui action exceeds\\b)" + (hubs.count <= 1 ? "|on 'local'" : "") + "|local://|Human Node|Human listening|Human receiver|All Harnesses|\\bSession\\b|· (none|token|oidc|auth_required|disconnected)\\b|\\bPassive\\b|\\[Passive\\]|\\b(?:[A-Z][A-Z0-9_]{2,}|[0-9]{3,}):(?:\\s+|$)|\\b(?:ACTIVE|UNLISTENED|EXPIRED|CONFLICT|FORBIDDEN|UNAUTHORIZED|UNAVAILABLE|OFFLINE|[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+)\\b|\"error_code\"|(?i:SQLITE_|sqlite3|\\(SQLite\\b|unable to open database|database is locked|database disk image is malformed|no such table:)"
        func name(_ view: NSView) -> String {
            view.identifier?.rawValue ?? (view as? NSTextField)?.stringValue ?? String(describing:type(of:view))
        }
        func isDataRow(_ view: NSView) -> Bool {
            var ancestor: NSView? = view
            while let current = ancestor {
                let id = current.identifier?.rawValue ?? ""
                if id.hasPrefix("act_held:") || id.hasPrefix("candidate_hint:") { return false }
                if ["host_hub_endpoint", "hub_mcp_url", "remote_mcp_endpoint"].contains(id) || ["dir_row:", "msg_dir:", "copy_dir:", "act_", "session:", "candidate:", "remote:"].contains(where: { id.hasPrefix($0) }) || current is DirectoryPeerCellView { return true }
                ancestor = current.superview
            }
            return false
        }
        // Return the top-aligned text cell's center in its parent's coordinates.
        // The parent may be flipped, even though the cell sizes are unsigned.
        func inkCenterY(_ view: NSView, measuredHeight: CGFloat) -> CGFloat {
            let offset = min(view.bounds.height, measuredHeight) / 2
            return view.superview?.isFlipped == true ? view.frame.minY + offset : view.frame.maxY - offset
        }
        func alignmentPeers(for label: NSTextField, in parent: NSView) -> [NSView] {
            switch name(label) {
            case "global_shortcut_status", "host_name_override_value", "host_name_error":
                return parent.subviews.filter { $0 !== label }
            case "add_hub_error" where label.maximumNumberOfLines == 2:
                return parent.subviews.filter { ["cancel_add_hub", "submit_add_hub"].contains(name($0)) }
            case "settings_error_label":
                return parent.subviews.filter { $0 is MenuControl }
            default:
                return name(parent) == "menu_error_row" ? parent.subviews.filter { $0 is MenuControl } : []
            }
        }
        // Read-only inputs retain their input bezel, placeholder and cell geometry.
        func isTextInput(_ field: NSTextField) -> Bool { field.isEditable || field.isBezeled }

        func peerCenterY(_ peer: NSView, in parent: NSView) -> CGFloat? {
            if let title = peer as? NSTextField, !isTextInput(title) {
                return inkCenterY(title, measuredHeight: title.measuredHeight(forWidth: title.bounds.width))
            }
            guard let button = peer as? MenuControl else { return nil }
            let title = button.label
            if !title.isHidden, !title.stringValue.isEmpty {
                let center = inkCenterY(title, measuredHeight: title.measuredHeight(forWidth: title.bounds.width))
                return button.convert(NSPoint(x: 0, y: center), to: parent).y
            }
            return button.frame.midY
        }
        func intentionallyTruncatedLabel(_ label: NSTextField) -> Bool {
            let hasTooltip = !(label.toolTip ?? "").isEmpty
            if label.maximumNumberOfLines > 1 {
                return hasTooltip && label.cell?.truncatesLastVisibleLine == true
            }
            guard !(label.toolTip ?? label.superview?.toolTip ?? "").isEmpty,
                  label.lineBreakMode == .byTruncatingMiddle || label.lineBreakMode == .byTruncatingTail else { return false }
            let id = name(label)
            if label.maximumNumberOfLines == 1, label.lineBreakMode == .byTruncatingTail,
               id.hasPrefix("settings_channel_detail:") || id == "host_hub_error" || id == "inbox_control_summary" { return hasTooltip }
            if id == "inbox_control_title" || isDataRow(label) || id == "hub_oidc_discovery_summary" { return hasTooltip }
            let title = label.stringValue
            if let pill = label.superview as? MenuControl,
               let track = pill.enclosingScrollView as? SegmentedPillStrip,
               pill.toolTip == title, label.lineBreakMode == .byTruncatingTail,
               pill.frame.width == pill.maximumWidth,
               pill.frame.width <= track.contentView.bounds.width - 2 * PillTrackGeometry.inset {
                return true
            }
            let parentID = label.superview?.identifier?.rawValue
            if parentID == "dir_hub_filter", let pill = label.superview as? MenuControl {
                return pill.frame.width == pill.maximumWidth && pill.toolTip == "Hub: \(directoryHub)"
            }
            return (hubs.count > 1 && parentID == "hub:\(title)") ||
                (label.identifier?.rawValue == "settings_hub_name:\(title)" &&
                 settingsHubRows.contains(where: { $0.name == title }) && label.toolTip == title)
        }
        func components(_ color: NSColor?) -> [CGFloat] {
            guard let rgb = color?.usingColorSpace(.deviceRGB) else { return [] }
            return [rgb.redComponent, rgb.greenComponent, rgb.blueComponent, rgb.alphaComponent]
        }
        func resolved(_ color: NSColor, in appearance: NSAppearance) -> NSColor {
            var rgb = NSColor.black
            appearance.performAsCurrentDrawingAppearance { rgb = color.usingColorSpace(.sRGB) ?? .black }
            return rgb
        }
        func blended(_ foreground: NSColor, over background: NSColor, opacity: CGFloat = 1) -> NSColor {
            let a = foreground.alphaComponent * opacity
            return NSColor(srgbRed: foreground.redComponent * a + background.redComponent * (1-a),
                green: foreground.greenComponent * a + background.greenComponent * (1-a),
                blue: foreground.blueComponent * a + background.blueComponent * (1-a), alpha: 1)
        }
        func luminance(_ color: NSColor) -> CGFloat {
            func linear(_ c: CGFloat) -> CGFloat { c <= 0.04045 ? c/12.92 : pow((c+0.055)/1.055, 2.4) }
            return 0.2126 * linear(color.redComponent) + 0.7152 * linear(color.greenComponent) + 0.0722 * linear(color.blueComponent)
        }
        func contrastRatio(_ color: NSColor, over surface: NSColor, opacity: CGFloat, in appearance: NSAppearance) -> CGFloat {
            let foreground = blended(resolved(color, in: appearance), over: surface, opacity: opacity)
            let a = luminance(foreground), b = luminance(surface)
            return (max(a,b)+0.05)/(min(a,b)+0.05)
        }
        // Sample the flat top edge of the actual mounted control at 2x. Include
        // the surrounding surface and the fill, not just the declared stroke.
        func paintedEdge(_ view: NSView, over base: NSColor) -> [CGFloat] {
            let w = Int(view.bounds.width * 2), h = Int(view.bounds.height * 2)
            guard w > 0, h > 9, let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h,
                bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                bytesPerRow: 0, bitsPerPixel: 0) else { return [] }
            bitmap.size = view.bounds.size
            view.effectiveAppearance.performAsCurrentDrawingAppearance { view.cacheDisplay(in: view.bounds, to: bitmap) }
            return [luminance(base)] + [0, 2, 4, 8].compactMap { y in
                bitmap.colorAt(x: w / 2, y: y)?.usingColorSpace(.sRGB).map { luminance(blended($0, over: base)) }
            }
        }
        func isGreenStatus(_ color: NSColor?, in appearance: NSAppearance) -> Bool {
            guard let color else { return false }
            let c = resolved(color, in: appearance)
            return c.alphaComponent > 0.5 && c.greenComponent > c.redComponent + 0.1 && c.greenComponent > c.blueComponent + 0.1
        }
        let knownHubNames = Set(hubs.map(\.name) + (settings?.hubs.map(\.name) ?? []))
        func withoutHubSpan(_ value: String, in view: NSView) -> String {
            let owner = (view.superview as? MenuControl) ?? view
            let id = name(owner)
            for prefix in ["hub:", "channel_hub_selector:", "settings_hub_name:"] where id.hasPrefix(prefix) {
                let hub = String(id.dropFirst(prefix.count))
                guard knownHubNames.contains(hub) else { break }
                if value == hub { return "" }
                if value.hasPrefix(hub + " · ") { return String(value.dropFirst(hub.count)) }
            }
            if id == "dir_hub_filter" && knownHubNames.contains(directoryHub) {
                if value == "\(directoryHub) ⌄" { return "⌄" }
                if value == "Hub: \(directoryHub)" { return "Hub:" }
            }
            if id == "directory_warning_label" && value == directoryWarnings.joined(separator: "\n") {
                return directoryWarnings.map { line in
                    guard let colon = line.firstIndex(of: ":"), knownHubNames.contains(String(line[..<colon])) else { return line }
                    return String(line[line.index(after: colon)...])
                }.joined(separator: "\n")
            }
            return value
        }
        func project(_ view: NSView, visible: Bool = true, background: NSColor? = nil, opacity: CGFloat = 1, enabled: Bool = true) -> [String: Any] {
            let visible = visible && !view.isHidden
            let opacity = opacity * view.alphaValue
            let enabled = enabled && ((view as? NSControl)?.isEnabled ?? true)
            let base = background ?? resolved(CitoPalette.surfaceBackground, in: view.effectiveAppearance)
            var surface = base
            let tableRow = (view as? NSTableCellView)?.superview as? NSTableRowView
            let fill: NSColor?
            if let tableRow, tableRow.isSelected, tableRow.selectionHighlightStyle != .none {
                fill = resolved(tableRow.isEmphasized ? .selectedContentBackgroundColor : .unemphasizedSelectedContentBackgroundColor,
                                in: view.effectiveAppearance)
            } else if let scroll = view as? NSScrollView {
                fill = scroll.drawsBackground ? resolved(scroll.backgroundColor, in: view.effectiveAppearance) : nil
            } else {
                fill = view.layer?.backgroundColor.flatMap { NSColor(cgColor: $0) }
            }
            let textBackground = (view as? NSTextField).flatMap { $0.drawsBackground ? $0.backgroundColor : nil }
            if let fill = fill {
                surface = blended(resolved(fill, in: view.effectiveAppearance), over: base, opacity: opacity)
            }
            if let fill = textBackground {
                surface = blended(resolved(fill, in: view.effectiveAppearance), over: surface, opacity: opacity)
            }
            var contrast: CGFloat?
            var placeholderContrast: CGFloat?
            if visible, enabled, opacity > 0.6, let control = view as? MenuControl, control.pressed != nil,
               let layer = control.layer, layer.borderWidth > 0, let color = layer.borderColor.flatMap(NSColor.init(cgColor:)) {
                let outer = contrastRatio(color, over: base, opacity: opacity, in: view.effectiveAppearance)
                let innerColor = control.innerOutline?.borderColor.flatMap(NSColor.init(cgColor:)) ?? color
                let inner = contrastRatio(innerColor, over: surface, opacity: opacity, in: view.effectiveAppearance)
                if min(outer, inner) < 3 {
                    lowContrastLabels.append("\(name(control)) outline outer/inner: \(String(format: "%.2f/%.2f", outer, inner))")
                }
            }
            if visible, enabled, opacity > 0.6, let label = view as? NSTextField,
               !label.stringValue.isEmpty, let color = label.textColor {
                let ratio = contrastRatio(color, over: surface, opacity: opacity, in: view.effectiveAppearance)
                contrast = ratio
                let control = label.superview as? MenuControl
                let pressedSemanticFill = control?.isPressed == true && (control?.style == .prominent || control?.style == .destructive)
                if ratio < (pressedSemanticFill ? 7.0 : 4.5) {
                    let labelName = control.map(name) ?? name(label)
                    lowContrastLabels.append("\(labelName): \(String(format: "%.2f", Double(ratio)))")
                }
            }
            if visible, enabled, opacity > 0.6, let image = view as? NSImageView, image.image != nil, let tint = image.contentTintColor {
                let ratio = contrastRatio(tint, over: surface, opacity: opacity, in: view.effectiveAppearance)
                contrast = ratio
                if ratio < 3 { lowContrastLabels.append("\(name(image)): \(String(format: "%.2f", Double(ratio)))") }
            }
            if visible, opacity > 0.01, let parent = view.superview {
                let text = (view as? NSTextField).map { !$0.stringValue.isEmpty } ?? false
                let minimum: CGFloat = view is NSTextField ? (text ? 12 : 0) : view is NSControl && !(view is NSImageView) ? 10 : 0
                let size = min(view.frame.width, view.frame.height)
                let emptyLabel = view is NSTextField && !text && (view as? NSTextField).map(isTextInput) == false
                if (size <= 0 && !emptyLabel) || size < minimum {
                    clippedViews.append("\(name(parent)) > \(name(view)): zero-area or crushed view (\(view.frame.size))")
                }
            }
            if visible, let label = view as? NSTextField, isTextInput(label) {
                let placeholder = label.placeholderAttributedString
                let title = placeholder?.string ?? label.placeholderString ?? ""
                if label.frame.width < 48 || measureTextWidth(title, font: label.font ?? .systemFont(ofSize: 12)) > label.frame.width - 8 {
                    truncatedLabels.append(name(label))
                }
                if enabled, !title.isEmpty, (label.currentEditor()?.string ?? label.stringValue).isEmpty {
                    if let color = placeholder?.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor {
                        let ratio = contrastRatio(color, over: surface, opacity: opacity, in: view.effectiveAppearance)
                        placeholderContrast = ratio
                        if ratio < 4.5 { lowContrastLabels.append("\(name(label)) placeholder: \(String(format: "%.2f", Double(ratio)))") }
                    } else {
                        lowContrastLabels.append("\(name(label)) placeholder: missing explicit foreground")
                    }
                }
            }
            if visible, let label = view as? NSTextField, !isTextInput(label), let cell = label.cell {
                let measuredHeight = label.measuredHeight(forWidth: label.bounds.width)
                let multiline = label.maximumNumberOfLines != 1
                // A tooltip can explain omitted extra lines, not a clipped admitted line.
                let underHeight = multiline && !label.stringValue.isEmpty && measuredHeight > label.bounds.height
                let tooWide = !cell.wraps && label.requiredSingleLineWidth > cell.drawingRect(forBounds: label.bounds).width
                if underHeight || (tooWide && !intentionallyTruncatedLabel(label)) {
                    truncatedLabels.append((label.superview as? MenuControl).map { name($0) } ?? name(label))
                }
                if !label.stringValue.isEmpty, let parent = label.superview {
                    let center = inkCenterY(label, measuredHeight: measuredHeight)
                    for peer in alignmentPeers(for: label, in: parent) where !peer.isHidden && !peer.frame.isEmpty {
                        guard let peerCenter = peerCenterY(peer, in: parent), abs(center - peerCenter) > 1.5 else { continue }
                        nonAnchoredActionBars.append("\(name(parent)) > \(name(label)) / \(name(peer)): rendered centers \(center) and \(peerCenter) pt")
                    }
                }
            }
            func hasJargon(_ text: String) -> Bool {
                let id = name(view)
                let accountHub = stripPrefix("settings_hub_status:", from: id).flatMap { hub in
                    settingsHubRows.first(where: { $0.name == hub && $0.enabled })
                } ?? (id == "menu_account_status" ? hubs.first(where: { $0.name == effectiveTargetHub }) : nil)
                var text = withoutHubSpan(text, in: view)
                if id == "host_name_env_override" {
                    // An actionable setting name, not an error code.
                    text = text.replacingOccurrences(of: "CITO_HOST_NAME", with: "Host Name")
                }
                if let accountHub, accountHub.auth_mode != "oidc", let user = accountHub.user, !user.isEmpty {
                    text = text.components(separatedBy: " · ").filter { $0 != "Handle: @\(user)" }.joined(separator: " · ")
                }
                return text.range(of: jargonPattern, options: .regularExpression) != nil
            }
            func generatedActivityText(_ text: String, item: ActivityItem, reader: Bool) -> String {
                let prefix = reader ? "\(item.readerSender)\nTo: " : item.senderPrefix
                let separator = reader ? "\n" : " · "
                let human = item.target_harness == "human"
                let title = item.target_title.singleLineActivityText
                let address = item.target_display_address?.singleLineActivityText ?? ""
                let scoped = item.target_scoped_id?.trimmedWhitespace ?? ""
                let readableHumanAddress = human && !address.isEmpty && address != scoped &&
                    (address.hasPrefix("@") || address.contains(":@"))
                // Derive the allowed destination independently of the renderer. Only
                // the following Hub field may repeat a route as the Hub name.
                let expected: String
                if !human {
                    expected = title.isEmpty ? "Agent" : title
                } else if readableHumanAddress {
                    expected = address
                } else if item.outbound == true {
                    expected = !title.isEmpty && title != address && title != scoped ? title : "Human"
                } else {
                    expected = "You"
                }
                func scrub(_ raw: String) -> String {
                    var generated = raw
                    if let target = stripPrefix(prefix, from: raw) {
                        generated = target
                        if target.hasPrefix(expected + separator) {
                            generated.removeFirst(expected.count)
                            if let suffix = stripPrefix(separator + item.hub + " · ", from: generated) {
                                generated = separator + " · " + suffix
                            }
                        }
                    }
                    guard reader else { return generated }
                    // A pasted address in the original message or quote is user data.
                    if let body = generated.range(of: "\n\n" + item.message, options: .backwards) {
                        generated.replaceSubrange(body, with: "\n\n")
                    }
                    if let quote = item.reply_preview ?? item.in_reply_to?.wrappedValue {
                        generated = generated.replacingOccurrences(of: "\nIn reply to: \(quote)\n", with: "\n")
                    }
                    if !item.from_host_name.isEmpty {
                        generated = generated.replacingOccurrences(of: "\nFrom device: \(item.from_host_name)\n", with: "\n")
                    }
                    return generated
                }
                var routes: [String] = []
                if !readableHumanAddress && !address.isEmpty { routes.append(address) }
                if !scoped.isEmpty && !["You", "Human", "Agent"].contains(scoped) { routes.append(scoped) }
                let scrubbedText = scrub(text)
                let scrubbedAlternate = [view.toolTip, view.accessibilityLabel(), view.accessibilityValue() as? String]
                    .compactMap { $0 }.filter { $0 != text }.map(scrub)
                if ([scrubbedText] + scrubbedAlternate).contains(where: { value in
                    routes.contains(where: { value.contains($0) }) ||
                        (!human && value.range(of: "#[a-zA-Z0-9]{4,}", options: .regularExpression) != nil)
                }) {
                    semanticViolations.append("activity_route_leak: \(name(view))")
                }
                return scrubbedText
            }
            if visible, let reader = view as? NSTextView, name(reader) == "reader_text", let item = selectedActivity {
                _ = generatedActivityText(reader.string, item: presentedActivity(item), reader: true)
            }
            if visible, let label = view as? NSTextField, !isTextInput(label) {
                let id = name(label)
                let data = isDataRow(label) && !(label.superview is MenuControl) && !id.hasPrefix("dir_user:")
                var generatedText = label.stringValue
                if id.hasPrefix("act_title:"), let item = (label.superview as? DirectoryPeerCellView)?.activityItem {
                    generatedText = generatedActivityText(generatedText, item: item, reader: false)
                }
                if id == "activity_clear_confirm_label" {
                    // Account identities and search terms are user data. Keep the fixed
                    // prefixes and consequence sentence in the audit.
                    generatedText = generatedText.components(separatedBy: "\n").map { line in
                        if line.hasPrefix("Hub and account: ") { return "Hub and account:" }
                        if let search = line.range(of: " · Search: "), line.hasPrefix("Filter: ") {
                            return String(line[..<search.upperBound])
                        }
                        return line
                    }.joined(separator: "\n")
                }
                if id == "hub_oidc_discovery_summary", generatedText.hasPrefix("OIDC: ") {
                    // The issuer is server metadata, not UI copy.
                    generatedText = "OIDC · Auto-discovered"
                }
                if id == "remote_mcp_instructions" {
                    generatedText = generatedText.replacingOccurrences(of: "Run cito_listen in the chat.", with: "")
                }
                let nonDataText = data && !id.hasPrefix("act_title:") ? "" : generatedText
                if hasJargon(nonDataText) { jargonLeaks.append(id) }
                if withoutHubSpan(nonDataText, in: view).range(of: rawWireTokenPattern, options: .regularExpression) != nil {
                    semanticViolations.append("raw_wire_token_leak: \(id)")
                }
            }
            if visible, let button = view as? NSButton {
                if hasJargon(button.title) { jargonLeaks.append(name(button)) }
                if button.title.range(of: rawWireTokenPattern, options: .regularExpression) != nil {
                    semanticViolations.append("raw_wire_token_leak: \(name(button))")
                }
            }
            if visible {
                for (source, value) in [("tooltip",view.toolTip),("accessibility label",view.accessibilityLabel())] {
                    guard let value else { continue }
                    // A data label's repeated payload follows the same provenance as its visible text.
                    if let label = view as? NSTextField, !isTextInput(label) {
                        if value == label.stringValue { continue }
                        // These tooltips contain only the session's projected data, not UI copy.
                        if source == "tooltip", ["session_title:", "session_detail:"].contains(where: { name(label).hasPrefix($0) }) { continue }
                        if name(label).hasPrefix("act_msg:"),
                           value == (label.superview as? DirectoryPeerCellView)?.activityItem?.message { continue }
                    }
                    if hasJargon(value) { jargonLeaks.append("\(name(view)): \(source)") }
                    if withoutHubSpan(value, in: view).range(of: rawWireTokenPattern, options: .regularExpression) != nil {
                        semanticViolations.append("raw_wire_token_leak: \(name(view)): \(source)")
                    }
                }
                let viewID = name(view)
                if let control = view as? MenuControl {
                    let hubCheck: (name: String, nonConnected: Bool)? = stripPrefix("hub:", from: viewID).map {
                        let name = $0
                        return (name, hubs.first(where: { $0.name == name }).map { !$0.enabled || $0.status != "connected" } ?? false)
                    } ?? stripPrefix("channel_hub_selector:", from: viewID).map { ($0, channelHubReadiness($0) != .connected) }
                    if let check = hubCheck, check.nonConnected, let dot = control.segmentIndicator, !dot.isHidden,
                       isGreenStatus(dot.fillColor, in: dot.effectiveAppearance) {
                        semanticViolations.append("nonconnected_green_status: \(viewID)")
                    }
                }
                if let hubName = stripPrefix("settings_hub_status_dot:", from: viewID), let surface = view as? SurfaceView {
                    if let hub = settingsHubRows.first(where: { $0.name == hubName }),
                       (!hub.enabled || hub.status != "connected"),
                       isGreenStatus(surface.fillColor, in: surface.effectiveAppearance) {
                        semanticViolations.append("nonconnected_green_status: \(viewID)")
                    }
                }
                if viewID == "inbox_control_dot", let surface = view as? SurfaceView {
                    let channelHub = mountedChannelsSettings?.hub ?? effectiveChannelHub
                    if !channelHub.isEmpty, channelHubReadiness(channelHub) != .connected,
                       isGreenStatus(surface.fillColor, in: surface.effectiveAppearance) {
                        semanticViolations.append("nonconnected_green_status: inbox_control_dot(\(channelHub))")
                    }
                }
                let readyBadgeText: String? = viewID.hasPrefix("settings_channel_status:") ? "Connected" :
                    (viewID.hasPrefix("stratum_hub_status:") ? "Service Ready" : nil)
                if let readyBadgeText, let surface = view as? SurfaceView {
                    let channelHub = mountedChannelsSettings?.hub ?? effectiveChannelHub
                    if !channelHub.isEmpty, channelHubReadiness(channelHub) != .connected {
                        let dot = surface.subviews.compactMap { $0 as? SurfaceView }.first
                        let label = surface.subviews.compactMap { $0 as? NSTextField }.first
                        let filledReady = label?.stringValue == readyBadgeText && (dot?.fillColor.alphaComponent ?? 0) > 0.5
                        let greenDot = dot.map { isGreenStatus($0.fillColor, in: $0.effectiveAppearance) } ?? false
                        if filledReady || greenDot {
                            semanticViolations.append("nonconnected_green_status: \(viewID)(\(channelHub))")
                        }
                    }
                }
                if viewID.hasPrefix("session_actions_divider:"), !view.frame.isEmpty, view.alphaValue > 0.01 {
                    let hasVisibleAction = (view.superview?.subviews ?? []).compactMap { $0 as? MenuControl }.contains { control in
                        !control.isHidden && control.alphaValue > 0.01 && !control.frame.isEmpty &&
                        ["rename:", "pin:", "scope:", "stop:"].contains { (control.identifier?.rawValue ?? "").hasPrefix($0) }
                    }
                    if !hasVisibleAction {
                        semanticViolations.append("empty_session_divider: \(viewID)")
                    }
                }
            }
            if visible, let control = view as? MenuControl {
                let id = control.identifier?.rawValue ?? ""
                let scope = ["copy:", "copy_dir:"].first { id.hasPrefix($0) }
                if let prefix = scope {
                    let scoped = String(id.dropFirst(prefix.count))
                    let directoryCopy = prefix == "copy_dir:"
                    let peer = directoryCopy ? directoryAllPeers.first { $0.scoped_id == scoped } : nil
                    let entry = directoryCopy ? nil : fleet.first { entry in
                        guard entry.hub == effectiveTargetHub else { return false }
                        if !entry.is_local { return "\(entry.host_id):\(entry.scoped_id)" == scoped }
                        return (listeners.first { $0.hub == entry.hub && $0.listener_id == entry.listener_id }?.scoped_id ?? entry.scoped_id) == scoped
                    }
                    let address = entry?.display_address ?? peer?.display_address
                    let copyAddress = peer?.directoryCopyAddress ?? address
                    let showingFeedback = control.feedbackKey.map(feedback.contains) == true
                    let label = showingFeedback ? (control.restingTitle ?? "") : control.label.stringValue
                    if showingFeedback && control.accessibilityLabel() != control.label.stringValue { addressMismatches.append(id + ": stale accessibility label") }
                    let hub = entry?.hub ?? peer?.hub ?? ""
                    let harness = entry?.harness ?? peer?.harness ?? ""
                    let defaultHub = resolvedDefaultHub() ?? hubs.first?.name ?? ""
                    let addressMatches = address.map { expected in
                        if !directoryCopy {
                            let action = showingFeedback ? control.restingAccessibilityLabel : control.accessibilityLabel()
                            return control.toolTip == expected && label == "Copy" && action == "Copy address" &&
                                control.nativeMenuCommand?.title == control.accessibilityLabel()
                        }
                        let presentation = showDirectoryRowHub ? copyAddress ?? expected : expected
                        return control.toolTip == copyAddress && (label == presentation || label == compactAddressLabel(presentation,
                            maxWidth: control.frame.width, font: control.label.font ?? .systemFont(ofSize:11), paddingX: control.paddingX))
                    } ?? false
                    let full = copyAddress ?? ""
                    if label.isEmpty || !addressMatches || (harness == "human" && !full.contains("@")) || (!hub.isEmpty && hub != defaultHub && !full.hasPrefix("\(hub):")) { addressMismatches.append(id) }
                }
            }
            if visible, let scroll = view as? NSScrollView {
                let defaultLayout: Bool
                switch name(scroll) {
                case "settings_apps_tab":
                    defaultLayout = false // The connector card follows the local app cards below the fold.
                    if let doc = scroll.documentView, let shortcut: NSView = findView(in: doc, id: "global_shortcut_row") {
                        let viewport = scroll.documentVisibleRect
                        if abs(viewport.maxY - doc.bounds.maxY) < 1, !viewport.contains(shortcut.frame) {
                            clippedViews.append(name(scroll) + ": Global Shortcut is not above the fold")
                        }
                    }
                case "settings_channels_tab":
                    let mounted = scroll.documentView as? ChannelsSettingsView
                    let hub = mounted?.hub ?? effectiveChannelHub
                    let channels = mounted?.channels ?? []
                    defaultLayout = channelHubReadiness(hub) == .connected && settingsChannels.errors[hub] == nil && channels.count == 1 && channels.allSatisfy { channel in
                        let ui = settingsChannels.editors[channelEditorKey(hub: hub, channel: channel.id)] ?? ChannelUiState()
                        // A ready gateway can show setup guidance in the unconfigured personal stratum.
                        let hasPersonalGuide = channel.hub_ready == true && !channel.configured &&
                            (!(channel.setup_guide ?? []).joined(separator: "\n").isEmpty || channel.setupGuideUrl != nil)
                        return !ui.editingGateway && !ui.editingPersonal && !ui.manualEntry && ui.pairingInstruction.isEmpty &&
                            channel.status != "error" && channel.warning != true && ui.testResult == nil && channel.fields.count <= 2 &&
                            (channel.can_configure_hub != true || channel.hub_ready == true) &&
                            (channel.configured || channel.reusable_binding == nil) && !hasPersonalGuide
                    }
                case "settings_hubs_tab":
                    defaultLayout = !hostExpanded && !hubForm.isOpen && settingsRoot?.hubMenu == nil && settingsHubRows.count <= 2 &&
                        settingsHubRows.allSatisfy { $0.enabled && $0.status == "connected" && $0.error == nil }
                default: defaultLayout = false
                }
                if defaultLayout && settingsBannerError == nil && (settingsScrollOffsets[name(scroll)] ?? 0) == 0,
                   let doc = scroll.documentView, doc.frame.height > scroll.contentSize.height + 0.75 {
                    clippedViews.append(name(scroll)+": default viewport needs scrolling")
                }
                if scroll.hasHorizontalScroller && scroll.frame.height < 34 { overlappingSiblings.append(name(scroll)+": scroller geometry") }
                if let doc = scroll.documentView {
                    if scroll.hasVerticalScroller && !scroll.hasHorizontalScroller && doc.frame.width > scroll.contentSize.width + 0.5 {
                        clippedViews.append(name(scroll) + ": document exceeds the viewport width")
                    }
                }
            }
            let childViews: [NSView]
            // Native text/image internals are AppKit rendering layers, not layout
            // siblings authored by this UI (TextKit 2 overlays selection and content).
            if view is NSTextField || view is NSTextView || view is NSImageView || view is NSButton {
                childViews = []
            } else if let table = view as? NSTableView {
                let count = min(table.numberOfRows, 100)
                childViews = (0..<count).compactMap { table.view(atColumn: 0, row: $0, makeIfNecessary: true) }
            } else if let scroll = view as? NSScrollView, let doc = scroll.documentView {
                if doc is NSTableView || doc is NSTextView {
                    childViews = [doc]
                } else {
                    childViews = doc.subviews
                }
            } else {
                childViews = view.subviews.filter { !($0 is DirectoryActionHitView) }
            }
            var overflowAffordances: [String: Any]?
            if visible {
                let children = childViews.filter { !$0.isHidden && !($0 is NSVisualEffectView) }
                let parentBounds = (view as? NSScrollView)?.documentView?.bounds ?? view.bounds
                func frame(_ child: NSView) -> NSRect {
                    // Table cells live in separate row views; their local origins
                    // are all zero. Compare them in the table's coordinate space.
                    view is NSTableView ? child.convert(child.bounds,to:view) : child.frame
                }
                let edgeItems = children.filter { child in child.frame.height > 5 && (child is NSControl || ["settings_app_tier:","stratum_hub_status:","settings_channel_status:","settings_channel_badge:"].contains { child.identifier?.rawValue.hasPrefix($0) == true }) }
                let id = name(view)
                if let track = view as? SegmentedPillStrip {
                        let pills = children.compactMap { $0 as? MenuControl }
                        let close: (CGFloat, CGFloat) -> Bool = { abs($0 - $1) < 0.01 }
                        let trackRadius = track.layer?.cornerRadius ?? 0
                        if track.layer?.cornerCurve != .continuous || pills.isEmpty || pills.contains(where: { pill in
                            !close(pill.frame.minY, 2) || !close(parentBounds.maxY - pill.frame.maxY, 2) ||
                            !close(trackRadius - (pill.layer?.cornerRadius ?? 0), 2) || pill.layer?.cornerCurve != .continuous
                        }) || !close(pills.map(\.frame.minX).min() ?? 0, 2) {
                            clippedViews.append(id + ": pills are not concentric with a 2pt inset")
                        }
                        if !close(pills.map(\.frame.maxX).max() ?? 0, parentBounds.width - 2) {
                            clippedViews.append(id + ": trailing pills are not edge anchored")
                        }
                        let viewport = track.contentView.bounds
                        let overflowing = parentBounds.width > viewport.width + 0.5
                        // Longer user-provided names can legitimately overflow even at low counts.
                        let labelWidths = pills.map { $0.label.requiredSingleLineWidth }
                        let mustFit: Bool
                        switch id {
                        case "directory_harness_scroll":
                            mustFit = pills.count <= 6 && enabledDirectoryHubs.count <= 2 && labelWidths.allSatisfy { $0 <= 96 }
                        case "header_hub_strip", "channel_hub_strip", "fleet_host_strip":
                            mustFit = pills.count <= 2 && labelWidths.allSatisfy { $0 <= 64 }
                        default: mustFit = true
                        }
                        if mustFit || !overflowing {
                            for pill in pills where !viewport.contains(pill.frame) {
                                clippedViews.append(id + ": pill is not fully visible: " + name(pill))
                            }
                        }
                        if track.selected == nil && !pills.isEmpty {
                            clippedViews.append(id + ": missing selected pill")
                        }
                        let inMenu = track.enclosingMenuItem != nil
                        if id == "header_hub_strip" && inMenu && pills.count > 1 {
                            // Menu views are not key views. AppKit dispatches through the menu items.
                            for (action, key) in [(#selector(selectPreviousHubShortcut), "["),
                                                  (#selector(selectNextHubShortcut), "]")] {
                                let valid = cardMenu.items.contains { item in
                                    item.target === self && item.action == action && item.keyEquivalent == key &&
                                        item.keyEquivalentModifierMask == [.command] && item.isHidden &&
                                        item.allowsKeyEquivalentWhenHidden && item.isEnabled == (renamingSessionKey == nil)
                                }
                                if !valid { clippedViews.append(id + ": invalid Hub shortcut ⌘" + key) }
                            }
                        }
                        if overflowing {
                            let directions = [("previous", viewport.minX > parentBounds.minX + 0.5),
                                              ("next", viewport.maxX < parentBounds.maxX - 0.5)]
                            var buttons: [String: Any] = [:]
                            var frames: [NSRect] = []
                            for (direction, enabled) in directions {
                                guard let button = track.subviews.compactMap({ $0 as? MenuControl }).first(where: { name($0) == id + ":" + direction }) else {
                                    clippedViews.append(id + ": missing overflow " + direction + " button")
                                    continue
                                }
                                let center = NSPoint(x: button.frame.midX, y: button.frame.midY)
                                let hittable = track.hitTest(track.convert(center, to: track.superview)) === button
                                let accessible = button.accessibilityRole() == .button && !(button.accessibilityLabel() ?? "").isEmpty
                                if button.isHidden || button.frame.isEmpty || !track.bounds.contains(button.frame) ||
                                    button.isEnabled != enabled || !accessible || (enabled && !hittable) ||
                                    (enabled && !inMenu && !button.canBecomeKeyView) ||
                                    frames.contains(where: { $0.intersects(button.frame) }) {
                                    clippedViews.append(id + ": invalid overflow " + direction + " button")
                                }
                                frames.append(button.frame)
                                buttons[direction] = ["enabled": button.isEnabled, "hittable": hittable, "accessible": accessible,
                                                      "focused": button.window?.firstResponder === button]
                            }
                            // The rail thumb is the raised, standalone layer on the strip, not a view's backing layer.
                            let thumb = track.layer?.sublayers?.first { $0.zPosition == 1 && $0.delegate == nil }
                            let rail = track.bounds.insetBy(dx: trackRadius, dy: 0)
                            let railY = track.isFlipped ? rail.maxY - CitoMetrics.segmentRailHitHeight : rail.minY
                            let railBounds = NSRect(x: rail.minX, y: railY, width: rail.width, height: CitoMetrics.segmentRailHitHeight)
                                .insetBy(dx: -0.5, dy: -0.5)
                            let thumbVisible = thumb.map { !$0.isHidden && $0.opacity > 0 && ($0.backgroundColor?.alpha ?? 0) > 0 &&
                                !$0.frame.isEmpty && railBounds.contains($0.frame) } ?? false
                            if !thumbVisible { clippedViews.append(id + ": overflow thumb is missing or clipped") }
                            overflowAffordances = ["buttons": buttons, "thumb_visible": thumbVisible]
                        }
                }
                if id == "settings_channel_hub_bar" {
                    let scroll: NSScrollView? = view.superview.flatMap { findView(in: $0, id: "settings_channels_tab") }
                    if parentBounds.height != 38 || scroll?.frame.maxY != view.frame.minY {
                        clippedViews.append(id + ": bar must be pinned above the channel viewport")
                    }
                }
                if id == "inbox_control_bar", let detail: NSTextField = findView(in: view, id: "inbox_control_summary") {
                    if parentBounds.height != 50 || detail.maximumNumberOfLines != 1 ||
                       detail.cell?.wraps != false || detail.lineBreakMode != .byTruncatingTail {
                        clippedViews.append(id + ": expected a 50pt card with a single-line summary")
                    }
                }
                if id == "directory_warning" {
                    let retry = children.first { name($0) == "directory_query_retry" }
                    if parentBounds.isEmpty || !view.visibleRect.contains(parentBounds) ||
                       (directoryQueryError != nil && retry == nil) || (retry.map { control in
                        control.bounds.isEmpty || !parentBounds.contains(control.frame) ||
                        !control.visibleRect.contains(control.bounds) || view.hitTest(control.convert(
                            NSPoint(x: control.bounds.midX, y: control.bounds.midY), to: view.superview)) !== control
                    } ?? false) {
                        clippedViews.append(id + ": warning or Retry is clipped or occluded")
                    }
                }
                let stratum = ["stratum_hub:","stratum_user:"].contains(where: { id.hasPrefix($0) })
                func checkActionRow(_ row: String, items: [NSView], midY: CGFloat, rightInset: CGFloat) {
                    guard !items.isEmpty else { return }
                    if let right = items.map({ $0.frame.maxX }).max(), abs(right - (parentBounds.maxX - rightInset)) > 1.5 {
                        let issue = id + ": " + row + " row is not edge anchored"
                        nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                    }
                    if items.contains(where: { abs($0.frame.midY - midY) > 1.5 }) {
                        let issue = id + ": " + row + " row controls are not vertically centered"
                        nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                    }
                }
                func actionItems(_ ids: Set<String>) -> [NSView] { children.filter { ids.contains(name($0)) } }
                switch id {
                case "host_hub_card":
                    let header: NSView? = findView(in: view, id: "host_hub_header")
                    let toggle: MenuControl? = findView(in: view, id: "toggle_host_hub")
                    let sharing = settings?.host_hub
                    let addressExpected = sharing.map { $0.enabled || $0.running } ?? false
                    let nameRow: NSView? = view.superview.flatMap { findView(in: $0, id: "host_name_row") }
                    let hostNameAbove = nameRow.map { $0.frame.minY >= view.frame.maxY + 6 } ?? false
                    if header == nil || toggle == nil || actionItems(["host_hub_options"]).count != 1 ||
                        actionItems(["host_hub_address_bar"]).count != (addressExpected ? 1 : 0) ||
                        actionItems(["host_hub_options_pane"]).count != (hostOptionsVisible ? 1 : 0) ||
                        (hostNameSettings != nil && !hostNameAbove) {
                        clippedViews.append(id + ": expected Host Name above sharing, with address and options mounted only when applicable")
                    }
                case "host_hub_header":
                    checkActionRow("sharing", items: actionItems(["host_hub_title", "host_hub_status", "toggle_host_hub"]),
                                   midY: 14, rightInset: 14)
                case "host_hub_address_bar":
                    checkActionRow("invite", items: actionItems(["host_hub_endpoint", "copy_hub_invite"]), midY: 14, rightInset: 14)
                    let endpoint = actionItems(["host_hub_endpoint"]).first
                    let invite = actionItems(["copy_hub_invite"]).first
                    let sharing = settings?.host_hub
                    let selectorExpected = sharing.map { $0.lan_url != nil && $0.tailscale_url != nil && $0.lan_url != $0.tailscale_url } ?? false
                    if endpoint == nil || invite == nil || (endpoint?.frame.maxX ?? .infinity) >= (invite?.frame.minX ?? 0) ||
                        actionItems(["host_hub_addr_track"]).count != (selectorExpected ? 1 : 0) {
                        clippedViews.append(id + ": expected address selector when available, then address and Copy Invite Code")
                    }
                case "host_hub_options_pane":
                    let port = actionItems(["Port:", "host_hub_port", "apply_host_hub_port"])
                    if port.count != 3 || port.contains(where: { abs($0.frame.midY - 50) > 1.5 }) || port.first?.frame.minX != 14 {
                        nonAnchoredActionBars.append(id + ": Port controls are not leading anchored and vertically centered")
                    }
                    checkActionRow("copy", items: actionItems(["copy_host_hub_token", "copy_host_hub_mcp_url"]),
                                   midY: 20, rightInset: 14)
                    let access: SegmentedPillStrip? = findView(in: view, id: "host_hub_auth_track")
                    let authTitles = access?.documentView?.subviews.compactMap { ($0 as? MenuControl)?.label.stringValue }
                    if authTitles != ["No Auth", "Token"] || actionItems(["host_hub_trust_track"]).count != 1 ||
                        actionItems(["host_hub_port", "apply_host_hub_port", "copy_host_hub_mcp_url"]).count != 3 {
                        clippedViews.append(id + ": expected Port, No Auth / Token, Prompt Guard and Copy MCP URL")
                    }
                case "directory_composer":
                    let actions = actionItems(["composer_target", "composer_send", "composer_cancel"])
                    if let send = actions.first(where: { name($0) == "composer_send" }) {
                        checkActionRow("compose", items: actions, midY: send.frame.midY, rightInset: 12)
                    }
                case "settings_updates":
                    let header = actionItems(["updates_title", "close_updates"])
                    checkActionRow("header", items: header, midY: parentBounds.height - 26, rightInset: CitoMetrics.settingsInset)
                    for ids: Set<String> in [["check_for_updates", "update_release_notes"],
                                            ["cancel_update_confirmation", "confirm_update"],
                                            ["retry_update", "download_update_manually"]] {
                        let row = actionItems(ids)
                        if let first = row.first, let left = row.map(\.frame.minX).min(),
                           abs(left - CitoMetrics.settingsInset) > 1.5 || row.contains(where: { abs($0.frame.midY - first.frame.midY) > 1.5 }) {
                            nonAnchoredActionBars.append(id + ": update controls are not leading anchored and vertically centered")
                        }
                    }
                case "remote_mcp_connectors":
                    checkActionRow("onboarding", items: actionItems(["configure_remote_mcp_hub", "open_remote_mcp_guide"]),
                                   midY: 20, rightInset: 14)
                    checkActionRow("endpoint", items: actionItems(["remote_mcp_endpoint", "copy_connector_mcp_url"]),
                                   midY: parentBounds.height - 39, rightInset: 14)
                case "hub_mcp_row":
                    checkActionRow("MCP URL", items: actionItems(["hub_mcp_url", "copy_remote_hub_mcp_url"]), midY: 12, rightInset: 14)
                case "add_hub_form":
                    checkActionRow("submit", items: actionItems(["cancel_add_hub", "submit_add_hub"]), midY: 22, rightInset: 14)
                default: break
                }
                if view is DirectoryCandidateCellView, let action = edgeItems.first(where: { $0 is MenuControl }) {
                    checkActionRow("candidate", items: [action], midY: parentBounds.midY, rightInset: 16)
                }
                let pairingActions = id.hasPrefix("stratum_user:") ? edgeItems.filter { item in
                    ["copy_pair_command:", "open_pair_url:", "cancel_pair_channel:"].contains { name(item).hasPrefix($0) }
                } : []
                checkActionRow("pairing", items: pairingActions, midY: 51, rightInset: CitoMetrics.cardInset)
                if ["inbox_control_bar","footer","settings_footer","directory_footer"].contains(id) || stratum || ["settings_channel:","settings_hub:","settings_app:"].contains(where: { id.hasPrefix($0) }) || id == "directory_facet_bar" {
                    let barItems = edgeItems.filter { item in
                        if id == "inbox_control_bar" { return item is MenuControl }
                        return (item as? NSTextField).map(isTextInput) != true && name(item) != "manual_hub_oidc" && !name(item).hasPrefix("manual_channel:") && !pairingActions.contains { $0 === item }
                    }
                    if id == "inbox_control_bar", barItems.contains(where: { abs($0.frame.midY-parentBounds.midY)>1.5 }) {
                        let issue = id + ": controls are not centered in the bar"
                        nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                    }
                    var rows: [(String,CGFloat)] = []
                    if let top = barItems.map({ $0.frame.midY }).max() { rows.append(("top",top)) }
                    let wrappedFacets = id == "directory_facet_bar" && view.bounds.height == 2 * 32
                    if stratum || wrappedFacets, let bottom = barItems.map({ $0.frame.midY }).min(), bottom != rows.first?.1 { rows.append(("bottom",bottom)) }
                    for (row,y) in rows {
                        // Cards contain authored title, field, and action rows.
                        // Single-row bars/footers must retain every sibling,
                        // including controls displaced beyond a row tolerance.
                        let singleRow = !wrappedFacets && ["inbox_control_bar","footer","settings_footer","directory_footer","directory_facet_bar"].contains(id)
                        let items = singleRow ? barItems : barItems.filter { abs($0.frame.midY-y) <= 8 }
                        let leadingClearOnly = id.hasPrefix("stratum_hub:") && row == "bottom" && items.count == 1 && name(items[0]).hasPrefix("clear_channel_service:")
                        let unanchored = leadingClearOnly ? abs(items[0].frame.minX - CitoMetrics.cardInset) > 1.5 :
                            (items.map { $0.frame.maxX }.max() ?? 0) < parentBounds.width - 20.5
                        if unanchored {
                            let issue = id + ": " + row + " row is not edge anchored"
                            nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                        }
                        if let minY = items.map({ $0.frame.midY }).min(), let maxY = items.map({ $0.frame.midY }).max(), maxY-minY > 1.5 {
                            let issue = id + ": " + row + " row controls are not vertically centered"
                            nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                        }
                    }
                }
                // Compare authored leaf labels with controls even through nested
                // layout groups, including rounded text/status containers.
                if view is SurfaceView || view is DirectoryResultCellView || view.identifier != nil {
                    func leaves(_ parent: NSView) -> [NSView] {
                        parent.subviews.filter { !$0.isHidden }.flatMap { child -> [NSView] in
                            if child is NSTextField || child is MenuControl || child is NSButton || child is NSSegmentedControl || child is NSSwitch { return [child] }
                            if child is DirectoryResultCellView || child is NSScrollView { return [] }
                            return leaves(child)
                        }
                    }
                    let descendants = leaves(view)
                    let labels = descendants.compactMap { $0 as? NSTextField }.filter { !isTextInput($0) }
                    let controls = descendants.filter { $0 is MenuControl || $0 is NSButton || $0 is NSSegmentedControl || $0 is NSSwitch }
                    for label in labels {
                        let labelFrame = label.convert(label.bounds,to:view).insetBy(dx:0.5,dy:0.5)
                        for control in controls where labelFrame.intersects(control.convert(control.bounds,to:view).insetBy(dx:0.5,dy:0.5)) {
                            overlappingSiblings.append("\(id): \(name(label)) / \(name(control)) (nested)")
                        }
                    }
                }
                let paddedSurface = (view as? SurfaceView).map { $0.fillColor.alphaComponent > 0 || ($0.layer?.borderWidth ?? 0)>0 } ?? false
                if (paddedSurface || view is DirectoryResultCellView || view is UpdateSurface) && view.frame.width >= 60 && view.frame.height >= 32
                   && !["settings_panel","directory_panel"].contains(id) {
                    func checkPadding(_ child: NSView) {
                        guard !child.isHidden, !(child is NSVisualEffectView) else { return }
                        let terminal = child is NSControl || child is NSImageView || child.subviews.isEmpty
                        let painted = (child as? SurfaceView).map { $0.fillColor.alphaComponent > 0 || ($0.layer?.borderWidth ?? 0) > 0 } ?? false
                        if terminal || painted {
                            let f = child.convert(child.bounds,to:view)
                            if f.width > 5 && f.height > 5, !parentBounds.insetBy(dx:6,dy:6).contains(f) {
                                let issue = "\(id) > \(name(child)): card padding < 6pt"
                                tightPadding.append(issue); clippedViews.append(issue)
                            }
                        }
                        if !terminal { child.subviews.forEach(checkPadding) }
                    }
                    children.forEach(checkPadding)
                }
                // Private AppKit alert containers can have invalid bounds and button frames before presentation.
                if !NSStringFromClass(type(of: view)).hasPrefix("_NSAlert") {
                    for (index, child) in children.enumerated() {
                        let f = frame(child)
                        if f.minX < -0.5 || f.minY < -0.5 || f.maxX > parentBounds.width + 0.5 || f.maxY > parentBounds.height + 0.5 {
                            clippedViews.append("\(name(view)) > \(name(child))")
                        }
                        // AppKit aligns native controls without their bezel and shadow margins.
                        let alignment = child.alignmentRect(forFrame: f).insetBy(dx: 0.5, dy: 0.5)
                        for other in children.dropFirst(index+1)
                        where alignment.intersects(other.alignmentRect(forFrame: frame(other)).insetBy(dx: 0.5, dy: 0.5)) {
                            overlappingSiblings.append("\(name(view)): \(name(child)) / \(name(other))")
                        }
                    }
                }
            }
            var result: [String: Any] = ["instance": String(describing:ObjectIdentifier(view)), "id": (view as? DirectoryPeerCellView)?.inspectionId ?? view.identifier?.rawValue ?? "", "width": view.frame.width,
                "height": view.frame.height, "x": view.frame.origin.x, "y": view.frame.origin.y,
                "radius": view.layer?.cornerRadius ?? 0, "hidden": !visible,
                "children": childViews.map { project($0, visible: visible, background: surface, opacity: opacity, enabled: enabled) }]
            if let effect=view as? NSVisualEffectView { result["material"]=effect.material.rawValue }
            if visible, enabled, name(view) == sampleEdge {
                result["edge_luminance"] = paintedEdge(view, over: base)
                result["dark"] = view.effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            }
            result["contrast"] = contrast
            result["placeholder_contrast"] = placeholderContrast
            if let hubName = stripPrefix("settings_hub_status_dot:", from: name(view)), let dot = view as? SurfaceView,
               let hub = hubs.first(where: { $0.name == hubName }) {
                let status = hub.enabled ? hub.status : "disabled"
                let expected = resolved(statusColor(status), in: dot.effectiveAppearance)
                result["matches_live_status"] = resolved(dot.fillColor, in: dot.effectiveAppearance) == expected
            }
            result["background"] = components(textBackground ?? fill)
            result["border"] = components(view.layer?.borderColor.flatMap { NSColor(cgColor: $0) })
            result["border_width"] = view.layer?.borderWidth ?? 0
            if let tooltip=view.toolTip { result["tooltip"]=tooltip }
            if view is SurfaceView, view.accessibilityRole() == .staticText || view.identifier?.rawValue == "composer_target", let label=view.subviews.compactMap({$0 as? NSTextField}).first {
                result["text"]=label.stringValue; result["tooltip"]=view.toolTip ?? ""
                result["accessibility_role"]=view.accessibilityRole()?.rawValue ?? ""
            }
            if let image = view as? NSImageView {
                view.effectiveAppearance.performAsCurrentDrawingAppearance { result["tint"] = components(image.contentTintColor) }
            }
            if let scroll = view as? NSScrollView {
                result["scroller_style"] = scroll.scrollerStyle.rawValue
                result["content_width"] = scroll.contentSize.width
                result["content_height"] = scroll.contentSize.height
                result["document_width"] = scroll.documentView?.frame.width
                result["document_height"] = scroll.documentView?.frame.height
                result["scroll_required"] = (scroll.documentView?.frame.height ?? 0) > scroll.contentSize.height + 0.75
                result["draws_background"] = scroll.drawsBackground
                result["content_x"] = scroll.contentView.bounds.origin.x
                result["content_y"] = scroll.contentView.bounds.origin.y
                if ["active_scroll", SettingsTab.apps.scrollId, SettingsTab.hubs.scrollId].contains(name(scroll)), let doc = scroll.documentView {
                    let viewport = scroll.documentVisibleRect
                    result["fully_visible_rows"] = doc.subviews.filter { viewport.contains($0.frame) }.map(name)
                }
            }
            if let track = view as? SegmentedPillStrip {
                result["selected_id"] = track.selected?.identifier?.rawValue
                result["sliding"] = track.isSliding
                if track.isSliding, let document = track.documentView,
                   let overlay = document.layer?.sublayers?.first(where: { $0.mask?.animation(forKey: "slide") != nil }) {
                    let symbols = document.subviews.compactMap { ($0 as? MenuControl)?.leadingSymbolView }
                    result["white_slide_symbols"] = symbols.filter { symbol in
                        let frame = document.convert(symbol.bounds, from: symbol)
                        guard let contents = overlay.sublayers?.first(where: { $0.frame == frame })?.contents,
                              CFGetTypeID(contents as CFTypeRef) == CGImage.typeID else { return false }
                        let pixels = NSBitmapImageRep(cgImage: contents as! CGImage)
                        var hasInk = false
                        for y in 0..<pixels.pixelsHigh {
                            for x in 0..<pixels.pixelsWide {
                                guard let color = pixels.colorAt(x: x, y: y)?.usingColorSpace(.deviceRGB), color.alphaComponent > 0.3 else { continue }
                                hasInk = true
                                if min(color.redComponent, color.greenComponent, color.blueComponent) < 0.95 { return false }
                            }
                        }
                        return hasInk
                    }.count
                }
                result["window_y"] = track.convert(track.bounds, to: nil).minY
                result["overflow"] = overflowAffordances
            }
            if let table = view as? NSTableView, table === directoryTableView {
                result["column_width"] = table.tableColumns.first?.width
            }
            if let cell = view as? DirectoryPeerCellView {
                result["reuse_identifier"] = cell.identifier?.rawValue ?? ""
                if let item = cell.activityItem { result["activity"] = ["hub": item.hub, "signal_id": item.signal_id] }
            }
            if let tableRow {
                result["selected"] = tableRow.isSelected
                result["selection_emphasized"] = tableRow.isSelected && tableRow.isEmphasized
                result["row_height"] = tableRow.frame.height
            }
            if name(view) == "reader_text" || name(view).hasPrefix("act_title:") {
                result["accessibility_value"] = view.accessibilityValue() as? String
                result["accessibility_label"] = view.accessibilityLabel() ?? ""
                result["tooltip"] = view.toolTip ?? ""
            }
            if let reader = view as? NSTextView, ["reader_text", "details_text"].contains(name(view)) {
                result["text"] = reader.string
                result["selectable"] = reader.isSelectable
            }
            if let label = view as? NSTextField {
                if ["settings_error_label", "host_hub_error", "directory_warning_label", "channel_inventory_error"].contains(name(label)) ||
                    name(label).hasPrefix("settings_channel_detail:") || label.superview?.identifier?.rawValue == "menu_error_row" {
                    result["diagnostic_tone"] = label.textColor == CitoPalette.warningText ? "advisory"
                        : label.textColor == CitoPalette.dangerText ? "error" : "neutral"
                }
                result["text"] = label is NSSecureTextField ? "••••" : label.stringValue
                result["font_size"] = label.font?.pointSize
                if isTextInput(label), let cell = label.cell, let font = label.font,
                   cell.usesSingleLineMode || label.maximumNumberOfLines == 1 || !cell.wraps {
                    let lineHeight = NSLayoutManager().defaultLineHeight(for: font)
                    let drawingHeight = cell.drawingRect(forBounds: label.bounds).height
                    let visibleHeight = label.bounds.intersection(label.visibleRect).height
                    result["line_height"] = lineHeight
                    result["drawing_height"] = drawingHeight
                    result["visible_height"] = visibleHeight
                    if visible, drawingHeight < lineHeight {
                        clippedViews.append("\(name(label)): cell clips single-line text (\(drawingHeight) < \(lineHeight) pt)")
                    }
                    if let editor = label.currentEditor() as? NSTextView, editor.superview != nil {
                        let clipHeight = editor.bounds.intersection(editor.visibleRect).height
                        result["editor_clip_height"] = clipHeight
                        // A scrolled-out field is not an intrinsic editor clipping defect.
                        if visible, visibleHeight >= label.bounds.height, clipHeight < lineHeight {
                            clippedViews.append("\(name(label)): field editor clips single-line text (\(clipHeight) < \(lineHeight) pt)")
                        }
                    }
                }
                result["secure"] = label is NSSecureTextField
                result["editable"] = label.isEditable
                result["wraps"] = label.cell?.wraps ?? false
                result["truncates_tail"] = label.lineBreakMode == .byTruncatingTail
                result["truncates_last_visible_line"] = label.cell?.truncatesLastVisibleLine
                result["maximum_lines"] = label.maximumNumberOfLines
                result["placeholder"] = label.placeholderAttributedString?.string ?? label.placeholderString ?? ""
                result["tooltip"] = label.toolTip ?? ""
                result["label_width"] = label.cell?.drawingRect(forBounds: label.bounds).width ?? label.bounds.width
                result["label_measured_width"] = label.cell?.cellSize.width ?? label.attributedStringValue.size().width
            }
            if let control = view as? NSControl {
                result["enabled"] = control.isEnabled; result["alpha"] = control.alphaValue
                result["accessibility_label"] = control.accessibilityLabel() ?? ""
                // NSButton's native cell supplies the role and value in offscreen windows.
                let cell = (control as? NSButton)?.cell
                result["accessibility_role"] = (cell?.accessibilityRole() ?? control.accessibilityRole())?.rawValue ?? ""
                if let value = (cell?.accessibilityValue() ?? control.accessibilityValue()) as? NSNumber { result["accessibility_value"] = value }
                if name(control) == "open_remote_mcp_guide" {
                    result["opens_external_url"] = remoteMCPGuideDestination != nil
                }
                result["can_become_key_view"] = control.canBecomeKeyView
                result["focused"] = control.window?.firstResponder === control
                result["accepts_first_mouse"] = control.acceptsFirstMouse(for: nil)
            }
            if let button = view as? NSButton {
                let title = button.attributedTitle
                let titleFont = title.length > 0 ? title.attribute(.font, at: 0, effectiveRange: nil) as? NSFont : nil
                result["text"] = button.title
                result["native_button"] = true
                result["control_size"] = button.controlSize.rawValue
                result["font_size"] = (titleFont ?? button.font)?.pointSize
                if let cell = button.cell {
                    let requiredWidth = cell.cellSize.width
                    result["intrinsic_width"] = requiredWidth
                    if visible, title.length > 0, requiredWidth > button.bounds.width {
                        // AppKit can intentionally lay an alert's title out on multiple lines.
                        let titleRect = cell.titleRect(forBounds: button.bounds)
                        let wrapped = title.boundingRect(with: NSSize(width: titleRect.width, height: .greatestFiniteMagnitude),
                            options: [.usesLineFragmentOrigin, .usesFontLeading])
                        if !cell.wraps || wrapped.width > titleRect.width || wrapped.height > titleRect.height {
                            clippedViews.append("\(name(button)): native button title does not fit")
                        }
                    }
                    if button is SettingsCheckbox {
                        let mark = cell.imageRect(forBounds: button.bounds)
                        result["switch_fits"] = !mark.isEmpty && button.bounds.contains(mark)
                    }
                }
            }
            if let control = view as? MenuControl {
                result["text"] = control.label.stringValue; result["tooltip"] = control.toolTip ?? ""
                if let command = control.nativeMenuCommand, command.menu != nil { result["native_command_title"] = command.title }
                result["accessibility_label"] = control.accessibilityLabel() ?? ""
                result["label_width"] = control.label.frame.width
                result["label_measured_width"] = measureTextWidth(control.label.stringValue,font:control.label.font ?? .systemFont(ofSize:12))
                result["green"] = control.label.textColor == CitoPalette.successText
                result["hovered"] = control.isHovered
                result["pressed"] = control.isPressed
                control.effectiveAppearance.performAsCurrentDrawingAppearance { result["foreground"] = components(control.label.textColor) }
                if let symbol = control.symbolName { result["symbol"] = symbol }
                if let menu = control.menu, control.identifier?.rawValue.hasPrefix("scope:") == true {
                    result["choices"] = menu.items.map { item -> [String: Any] in
                        let detail: String?
                        if #available(macOS 14.4, *) { detail = item.subtitle }
                        else { detail = item.toolTip }
                        return ["value": item.representedObject as? String ?? "", "title": item.title,
                                "detail": detail ?? "", "selected": item.state == .on] as [String: Any]
                    }
                }
            }
            return result
        }
        func checkHitTests(_ view: NSView, root: NSView, surface: String, visible: Bool = true) {
            let visible = visible && !view.isHidden && view.alphaValue > 0.01
            guard visible else { return }
            let field = view as? NSTextField
            if let control = view as? NSControl, control.isEnabled,
               (control as? MenuControl)?.pressed != nil || control is NSButton || field?.isEditable == true {
                // Sample the visible interior in the root's superview coordinates.
                let bounds = control.bounds.intersection(control.visibleRect)
                if control.superview is UpdateSurface && !bounds.contains(control.bounds) {
                    clippedViews.append("\(name(control)): outside the Updates hit region")
                }
                if !bounds.isEmpty {
                    let editor = field?.currentEditor()
                    let occluded = [0.15, 0.5, 0.85].contains { fraction in
                        let point = control.convert(NSPoint(x:bounds.minX+bounds.width*fraction,y:bounds.midY),to:root.superview)
                        let hit = root.hitTest(point)
                        // AppKit may delegate a native control's hit to one of its subviews.
                        let nativeControlHit = (control is NSSearchField || control is NSButton) && hit?.isDescendant(of: control) == true
                        let rowActionHit = (hit as? DirectoryActionHitView).map {
                            guard let parent = $0.superview else { return false }
                            return $0.control(at: parent.convert(point, from: root.superview)) === control
                        } ?? false
                        return hit !== control && (editor == nil || hit !== editor) && !nativeControlHit && !rowActionHit
                    }
                    if occluded {
                        overlappingSiblings.append("\(surface) > \(name(control)): occluded in hitTest")
                    }
                }
            }
            if field != nil || view is NSButton { return }
            for child in view.subviews { checkHitTests(child,root:root,surface:surface,visible:visible) }
        }
        if let alert = activeUninstallAlert, headless || !alert.window.isVisible {
            // Offscreen alerts do not get the window's normal layout pass.
            alert.layout()
            alert.window.layoutIfNeeded()
            alert.window.contentView?.layoutSubtreeIfNeeded()
        }
        for item in cardMenu.items where !item.isHidden {
            if let root = item.view { checkHitTests(root,root:root,surface:"menu") }
        }
        if let root = settingsInteractionWindow?.contentView { checkHitTests(root,root:root,surface:"settings") }
        if let root = directoryInteractionWindow?.contentView { checkHitTests(root,root:root,surface:"directory") }
        let items = cardMenu.items.compactMap { item -> [String: Any]? in
            guard let view = item.view else { return nil }
            var value = project(view, visible: !item.isHidden); value["hidden"] = item.isHidden; return value
        }
        let directoryItems: [[String: Any]]
        if let rootView = directoryInteractionWindow?.contentView {
            var root = project(rootView)
            if let alert = testWorkspaceSheet?.alert { root["informative_text"] = alert.informativeText }
            directoryItems = [root]
        } else {
            directoryItems = []
        }
        var settingsItems = settingsPanel?.contentView.map { [project($0)] } ?? []
        if visibleSettingsBanner?.owner?.inlineTarget == .hostPort || visibleMenuBanner?.owner?.inlineTarget == .hostPort {
            semanticViolations.append("duplicate_error_banner: Port Apply belongs to the port control")
        }
        if let alert = activeUninstallAlert, let root = alert.window.contentView {
            var sheet = project(root)
            sheet["on_screen"] = alert.window.isVisible
            sheet["attached"] = alert.window.sheetParent != nil
            settingsItems.append(sheet)
        }
        let selectedId: String
        if directoryMode == "activity" {
            selectedId = selectedActivity?.signal_id ?? ""
        } else if directoryRows.indices.contains(directorySelectedIndex) {
            switch directoryRows[directorySelectedIndex] {
            case .peer(let peer): selectedId = peer.scoped_id
            case .candidate(let c): selectedId = "candidate:\(c.hub):\(c.harness):\(c.session_id)"
            case .sectionHeader: selectedId = ""
            }
        } else {
            selectedId = directoryFilteredPeers.indices.contains(directorySelectedIndex)
                ? directoryFilteredPeers[directorySelectedIndex].scoped_id : ""
        }
        let button = status?.button ?? headlessStatusButton
        let image = button?.image
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 40, pixelsHigh: 40, bitsPerSample: 8,
            samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        NSGraphicsContext.current?.cgContext.scaleBy(x: 2, y: 2)
        image?.draw(in: NSRect(x: 0, y: 0, width: 20, height: 20))
        NSGraphicsContext.restoreGraphicsState()
        func alpha(_ x: CGFloat, _ y: CGFloat) -> CGFloat {
            // Bitmap rows start at the top; drawing coordinates start at the bottom.
            return bitmap.colorAt(x: Int(x * 2), y: 39 - Int(y * 2))?.alphaComponent ?? 0
        }
        let probes: [String: CGFloat] = ["arc": alpha(1.75, 10), "core": alpha(9.2, 10),
            "wave": alpha(18.75, 10), "arc_gap": alpha(15.2, 10), "warning_dot": alpha(15.7, 4.3),
            "warning_ring": alpha(12.5, 4.3), "outside_cutout": alpha(11.0, 4.3), "inside_dot": alpha(17.0, 4.3)]
        if let button = button {
            let title = button.title + button.attributedTitle.string
            if title.unicodeScalars.contains(where: { $0.value > 0x27BF && $0.properties.isEmoji }) {
                jargonLeaks.append("status_button: color emoji")
            }
        }
        if let button {
            for (source, value) in [("title", button.title), ("attributed title", button.attributedTitle.string),
                                    ("tooltip", button.toolTip), ("accessibility label", button.accessibilityLabel())] {
                if value?.range(of: rawWireTokenPattern, options: .regularExpression) != nil {
                    semanticViolations.append("raw_wire_token_leak: status_button: \(source)")
                }
            }
        }
        let font = button.flatMap { $0.attributedTitle.length > 0 ? $0.attributedTitle.attribute(.font, at: 0, effectiveRange: nil) as? NSFont : nil }
        let traits = font?.fontDescriptor.object(forKey: .traits) as? [NSFontDescriptor.TraitKey: Any]
        let effectiveClipboard = readPasteboardString()
        let now = Date()
        let snapshot: [String: Any] = ["items": items, "tight_padding": tightPadding, "non_anchored_action_bars": nonAnchoredActionBars, "truncated_labels": truncatedLabels, "overlapping_siblings": overlappingSiblings, "clipped_views": clippedViews, "icon_alpha": probes, "count": uniqueSessionCount(for: effectiveTargetHub),
            "home_basename": (NSHomeDirectory() as NSString).lastPathComponent,
            "rename_field_identity": renameField.map { String(describing:ObjectIdentifier($0)) } ?? "",
            "tracking_cancellations": (cardMenu as? HeadlessMenu)?.trackingCancellations ?? 0,
            "low_contrast_labels": lowContrastLabels, "jargon_leaks":jargonLeaks, "address_mismatches":addressMismatches, "semantic_violations": semanticViolations,
            "edit_menu": NSApp.mainMenu?.items.first(where: { $0.submenu?.title == "Edit" })?.submenu?.items.map { ["title": $0.title, "key": $0.keyEquivalent, "action": $0.action.map(NSStringFromSelector) ?? "", "shift": $0.keyEquivalentModifierMask.contains(.shift)] as [String: Any] } ?? [],
            "window_frames": [settingsPanel, directoryPanel].compactMap { window in
                window.map { [$0.frame.minX, $0.frame.minY, $0.frame.width, $0.frame.height] }
            },
            "key_panels": [settingsPanel, directoryPanel].compactMap { window -> [String: Any]? in
                guard let window = window else { return nil }
                return ["titled": window.styleMask.contains(.titled), "full_size_content": window.styleMask.contains(.fullSizeContentView),
                    "automatic_key_view_loop": window.autorecalculatesKeyViewLoop,
                    "hidden_title": window.titleVisibility == .hidden, "transparent_titlebar": window.titlebarAppearsTransparent,
                    "closable": window.styleMask.contains(.closable), "miniaturizable": window.styleMask.contains(.miniaturizable),
                    "visible_window_buttons": KeyWindow.chromeButtons.allSatisfy { window.standardWindowButton($0)?.isHidden == false },
                    "close_enabled": window.standardWindowButton(.closeButton)?.isEnabled == true,
                    "miniaturize_enabled": window.standardWindowButton(.miniaturizeButton)?.isEnabled == true,
                    "zoom_disabled": window.standardWindowButton(.zoomButton)?.isEnabled == false,
                    "close_and_minimize_hit_test": [NSWindow.ButtonType.closeButton, .miniaturizeButton].allSatisfy { type in
                        guard let frame = window.contentView?.superview, let button = window.standardWindowButton(type) else { return false }
                        let center = button.convert(NSPoint(x: button.bounds.midX, y: button.bounds.midY), to: frame.superview)
                        return frame.hitTest(center) === button
                    },
                    "window_button_positions": KeyWindow.chromeButtons.compactMap { type -> [CGFloat]? in
                        guard let content = window.contentView, let button = window.standardWindowButton(type) else { return nil }
                        let rect = content.convert(button.bounds, from: button)
                        return [rect.minX, content.bounds.maxY - rect.midY]
                    }]
            },
            "field_editors": [settingsPanel, directoryPanel, headlessMenuPanel, testWorkspaceSheet?.alert.window].compactMap { window -> [String: Any]? in
                guard let editor = window?.firstResponder as? NSTextView else { return nil }
                return ["id": (editor.delegate as? NSTextField)?.identifier?.rawValue ?? "", "instance": String(describing:ObjectIdentifier(editor)),
                    "marked": editor.hasMarkedText(), "selection_length": editor.selectedRange().length,
                    "selection_location": editor.selectedRange().location, "editable": editor.isEditable,
                    "visible_x": (editor.superview as? NSClipView)?.bounds.origin.x ?? editor.visibleRect.origin.x,
                    "can_undo": editor.undoManager?.canUndo ?? false, "undo_groups": editor.undoManager?.groupingLevel ?? -1,
                    "automatic_groups": editor.undoManager?.groupsByEvent ?? false,
                    "attached": (editor.delegate as? NSTextField)?.currentEditor() === editor]
            },
            "directory_copy_remaining": feedback.deadlines(for: .directoryCopy).mapValues { $0.timeIntervalSince(now) },
            "activity_copy_remaining": feedback.deadlines(for: .activityCopy).mapValues { $0.timeIntervalSince(now) },
            "hub_attachment_counts": Dictionary(uniqueKeysWithValues: hubs.map { ($0.name, $0.attachments?.count ?? 0) }),
            "available_count": available.count, "rebuilds": rebuildCount,
            "directory_open": directoryVisible, "directory_mode": directoryMode, "activity_filter": activityFilter,
            "unread_count": unreadCount, "composer_open": !(directoryComposerBar?.isHidden ?? true),
            "composer_target": composerTarget, "composer_reply_signal_id": composerReplySignalId ?? "",
            "directory_hub": directoryHub,
            "directory_hub_options": directoryFacetControls["dir_hub_filter"].flatMap { pill in
                pill.isHidden ? nil : pill.menu?.items.compactMap { $0.representedObject as? String }
            } ?? [],
            "network_online_count": networkOnlineCount, "directory_online_count": scopedDirectoryOnlineCount,
            "directory_matched_count": directoryMatchedCount, "directory_query": directoryQuery,
            "directory_scope": directoryScopeFilter, "directory_harness": directoryHarnessFilter.wireHarness,
            "directory_harness_mode": directoryHarnessFilter.wireMode,
            "directory_selected_id": selectedId,
            "directory_selected_activity": selectedActivity.map { ["hub": $0.hub, "signal_id": $0.signal_id] } as Any? ?? NSNull(),
            "directory_selected_index": directorySelectedIndex, "directory_items": directoryItems,
            "directory_selection_visible": directoryTableView.map { table in directorySelectedIndex >= 0 && directorySelectedIndex < table.numberOfRows && table.visibleRect.contains(table.rect(ofRow:directorySelectedIndex)) } ?? false,
            "settings_open": settingsVisible, "settings_tab": settingsActiveTab,
            "active_global_shortcut": activeGlobalHotKeyBinding?.title as Any? ?? NSNull(),
            "pending_hub_save": hubForm.pendingSave?.requestId ?? "",
            "host_hub_port_pending": hostPort.pending,
            "pending_app_checks": pendingControls.filter { $0.value.appCheck }.keys.sorted(),
            "pending_channel_saves": pendingControls.filter { $0.value.channelSave != nil }.keys.sorted(),
            "pending_channel_resets": pendingControls.filter { $0.value.channelReset.map { $0.hub || $0.user } == true }.keys.sorted(),
            "pending_controls": pendingControls.keys.sorted(),
            "settings_rebuild_deferred": settingsRebuildDeferred,
            "settings_channel_hub": mountedChannelsSettings?.hub ?? "",
            "settings_launch_at_login": settings?.launch_at_login ?? false, "settings_items": settingsItems,
            "icon_template": image?.isTemplate ?? false, "icon_width": image?.size.width ?? 0,
            "icon_height": image?.size.height ?? 0, "clipboard": effectiveClipboard,
            "button_tooltip": button?.toolTip ?? "", "button_accessibility_label": button?.accessibilityLabel() ?? "",
            "button_title": button?.title ?? "", "button_image_position": button?.imagePosition.rawValue ?? -1,
            "button_font_size": font?.pointSize ?? 0, "button_font_weight": traits?[.weight] as? CGFloat ?? 0,
            "button_font_features": (font?.fontDescriptor.object(forKey: .featureSettings) as? [[NSFontDescriptor.FeatureKey: Any]] ?? []).map { feature in
                ["type": feature[.typeIdentifier] as? Int ?? -1, "selector": feature[.selectorIdentifier] as? Int ?? -1]
            },
            "button_digit_widths": font.map { font in ["11111111", "88888888"].map { ($0 as NSString).size(withAttributes: [.font: font]).width } } ?? []]
        diagnostic("menu " + String(data: try! JSONSerialization.data(withJSONObject: snapshot, options: [.sortedKeys]), encoding: .utf8)!)
    }
}
#endif
