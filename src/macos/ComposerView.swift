import AppKit

// One mounted AppKit editor for both new messages and inline replies. Native
// Text Services gets first refusal, including the Return that commits marked text.
final class DirectoryComposerField: EntryField, NSTextFieldDelegate {
    var onChange: ((Notification) -> Void)?
    var onLayout: (() -> Void)?
    var onSubmit: (() -> Void)?
    var onCancel: (() -> Void)?
    private var returnMonitor: Any?

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let returnMonitor { NSEvent.removeMonitor(returnMonitor); self.returnMonitor = nil }
        guard window != nil else { return }
        returnMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, let window = self.window, (event.window ?? NSApp.keyWindow) === window,
                  [36, 76].contains(event.keyCode), let editor = self.currentEditor() as? NSTextView,
                  window.attachedSheet == nil, window.firstResponder === editor, !editor.hasMarkedText() else { return event }
            self.handleReturn(in: editor, modifiers: event.modifierFlags, repeats: event.isARepeat)
            return nil
        }
    }

    deinit { if let returnMonitor { NSEvent.removeMonitor(returnMonitor) } }

    override var stringValue: String { didSet { scheduleLayout() } }

    func draftHeight(forWidth width: CGFloat) -> CGFloat {
        let font = font ?? .systemFont(ofSize: CitoMetrics.rowText)
        let line = NSLayoutManager().defaultLineHeight(for: font)
        let text = currentEditor()?.string ?? stringValue
        let lines = 1 + text.lazy.filter(\.isNewline).prefix(3).count
        let inset = CitoMetrics.relatedGap
        let maximum = ceil(4 * line) + inset
        guard lines < 4 else { return maximum }
        let wrapped = measureWrappedHeight(text, width: max(1, width - 2 * CitoMetrics.inlineGap), font: font)
        return min(maximum, max(28, max(ceil(CGFloat(lines) * line), wrapped) + inset))
    }

    private func scheduleLayout() {
        // Let AppKit finish editing before resizing its mounted field editor.
        DispatchQueue.main.async { [weak self] in self?.onLayout?() }
    }

    func controlTextDidChange(_ notification: Notification) { onChange?(notification); scheduleLayout() }
    func controlTextDidEndEditing(_ notification: Notification) { scheduleLayout() }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        guard !textView.hasMarkedText() else { return false }
        if selector == #selector(NSResponder.cancelOperation(_:)) { onCancel?(); return true }
        guard selector == #selector(NSResponder.insertNewline(_:)) ||
              selector == #selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)) ||
              selector == #selector(NSResponder.insertLineBreak(_:)) else { return false }
        let modifiers: NSEvent.ModifierFlags = selector == #selector(NSResponder.insertNewline(_:)) ? [] : .shift
        handleReturn(in: textView, modifiers: modifiers, repeats: false)
        return true
    }

    private func handleReturn(in editor: NSTextView, modifiers: NSEvent.ModifierFlags, repeats: Bool) {
        switch modifiers.intersection([.command, .control, .shift, .option]) {
        case []:
            if !repeats { onSubmit?() }
        case [.shift], [.option]:
            let range = editor.selectedRange()
            guard editor.isEditable, editor.shouldChangeText(in: range, replacementString: "\n") else { return }
            editor.replaceCharacters(in: range, with: "\n")
            editor.setSelectedRange(NSRange(location: range.location + 1, length: 0))
            editor.didChangeText()
            onLayout?()
        default:
            break
        }
    }
}

extension Companion {
    func requestComposerDiscard() {
        guard !draftEditFenceActive, let draft = composerState.draft else { return }
        guard !composerDraftText.isEmpty else { closeComposer(); return }
        guard let panel = directoryPanel, panel.attachedSheet == nil else { return }
        let alert = NSAlert()
        alert.messageText = "Discard this draft?"
        alert.informativeText = pendingComposer == nil ? "Your unsent text will be removed." :
            "Your editable text will be removed. This will not cancel the message already submitted."
        alert.addButton(withTitle: "Keep Editing").keyEquivalent = "\u{1b}"
        let discard = alert.addButton(withTitle: "Discard Draft")
        discard.hasDestructiveAction = true
        alert.beginSheetModal(for: panel) { [weak self] response in
            guard let self, response == .alertSecondButtonReturn,
                  self.composerState.draft?.intent.key == draft.intent.key else { return }
            self.closeComposer()
        }
    }
}
