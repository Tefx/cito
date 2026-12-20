#if CITO_HEADLESS_ORACLE
import AppKit

// Preserve the existing headless fixture command vocabulary.
func oracleChannelTestControlID(_ channel: String) -> String { "test_channel:\(channel)" }

// Route the native Copy/Paste actions to the private pasteboard in the menu probe.
private var reactivatedPIDKey: UInt8 = 0

extension Companion {
    static var snapshotActivityNow: Date?

    var testUnavailableGlobalHotKey: GlobalHotKey.Binding? {
        get { globalShortcut.unavailableBinding }
        set { globalShortcut.unavailableBinding = newValue }
    }
    var lastReactivatedPID: pid_t {
        get { (objc_getAssociatedObject(self, &reactivatedPIDKey) as? NSNumber)?.int32Value ?? 0 }
        set { objc_setAssociatedObject(self, &reactivatedPIDKey, NSNumber(value: newValue), .OBJC_ASSOCIATION_RETAIN_NONATOMIC) }
    }

    var settingsInteractionWindow: NSWindow? {
        confirmationSheet?.parent === settingsPanel ? confirmationSheet?.alert.window ?? settingsPanel : settingsPanel
    }
    var directoryInteractionWindow: NSWindow? {
        if let sheet = confirmationSheet, sheet.parent === directoryPanel { return sheet.alert.window }
        return testWorkspaceSheet?.alert.window ?? directoryPanel
    }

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

    // Explicit offscreen fixture setup for screenshots and legacy geometry probes.
    // Mounted surfaces must advance through the live renderer, never this command.
    func prepareOffscreenViews() {
        guard headless else { return }
        renderingForInspection = true
        defer { renderingForInspection = false }
        if !menuState.isOpen && menuState.dirty && hasRenderedState { rebuild(preservingEditor: true) }
        if !settingsVisible && settingsDirty && settingsPanel != nil { rebuildSettingsPanel(preservingEditor: true) }
        if !directoryVisible && directoryDirty && directoryPanel != nil { refreshDirectoryViews() }
        // Legacy offscreen fixtures also inspect rows beyond the viewport. Only
        // an explicit preparation command may materialize those AppKit views.
        if let table = directoryTableView {
            directoryScrollView?.layoutSubtreeIfNeeded()
            table.layoutSubtreeIfNeeded()
            for row in 0..<min(table.numberOfRows, 100) {
                _ = table.view(atColumn: 0, row: row, makeIfNecessary: true)
            }
        }
    }

    func startHeadlessOracleReader() {
        guard headless, let rawFD = ProcessInfo.processInfo.environment["CITO_UI_TEST_COMMANDS_FD"],
              let fd = Int32(rawFD), fd > 2 else { return }
        startNDJSONReader(fd: fd, onLine: { companion, line in _ = companion.handleHeadlessTestCommand(line) })
    }

    func testPanelFocus(_ command: [String: Any]) -> Bool {
        guard settingsVisible, let panel = settingsPanel,
              let target = settingsFieldControls["settings_hub_url"],
              let alternate = settingsFieldControls["settings_hub_name"] else {
            diagnostic("present-panel-focus missing settings form")
            return true
        }
        panel.recalculateKeyViewLoop()
        panel.makeFirstResponder(nil)
        _ = applicationShouldHandleReopen(NSApp, hasVisibleWindows: false)
        let initialFocus = target.currentEditor() != nil && panel.firstResponder === target.currentEditor()

        // Change the responder in the same turn, before the deferred presentation pass.
        let preserveEditor = command["preserve_editor"] as? Bool == true
        panel.makeFirstResponder(preserveEditor ? alternate : nil)
        let editor = alternate.currentEditor() as? NSTextView
        let selection = NSRange(location: 0, length: 1)
        editor?.setSelectedRange(selection)
        let prepared = preserveEditor ? editor != nil && panel.firstResponder === editor : panel.firstResponder === panel
        DispatchQueue.main.async {
            let deferredFocus = preserveEditor
                ? editor != nil && panel.firstResponder === editor && alternate.currentEditor() === editor && editor?.selectedRange() == selection
                : target.currentEditor() != nil && panel.firstResponder === target.currentEditor()
            diagnostic("present-panel-focus \(preserveEditor) \(initialFocus) \(prepared) \(deferredFocus)")
        }
        return true
    }
}
#endif
