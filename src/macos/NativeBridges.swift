import AppKit
import Carbon.HIToolbox
import SwiftUI

/// Mounted only on the selected row while its list has focus.
@MainActor
struct KeyboardRowMenu: NSViewRepresentable {
    struct Command {
        let title: String
        let enabled: Bool
        let separates: Bool
        let perform: () -> Void
    }

    final class Anchor: NSView {
        var commands: () -> [Command] = { [] }
        var onShiftReturn: (() -> Bool)?
        private var monitor: Any?

        override func hitTest(_ point: NSPoint) -> NSView? { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            stopMonitoring()
            guard window != nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard let self, let window, event.window === window, window.isKeyWindow, !event.isARepeat,
                      event.modifierFlags.intersection([.command, .control, .option, .shift]) == .shift else { return event }
                switch Int(event.keyCode) {
                case kVK_F10: return showMenu() ? nil : event
                case kVK_Return, kVK_ANSI_KeypadEnter: return onShiftReturn?() == true ? nil : event
                default: return event
                }
            }
        }

        func stopMonitoring() {
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
        }

        private func showMenu() -> Bool {
            let commands = commands()
            let rect = visibleRect
            guard !rect.isEmpty, !commands.isEmpty else { return false }
            let menu = NSMenu(title: "Message Actions")
            menu.autoenablesItems = false
            for command in commands {
                if command.separates { menu.addItem(.separator()) }
                let item = menu.addItem(withTitle: command.title, action: #selector(invoke(_:)), keyEquivalent: "")
                item.target = self
                item.representedObject = command
                item.isEnabled = command.enabled
            }
            menu.popUp(positioning: nil, at: .init(x: rect.minX, y: isFlipped ? rect.maxY : rect.minY), in: self)
            return true
        }

        @objc private func invoke(_ item: NSMenuItem) {
            (item.representedObject as? Command)?.perform()
        }
    }

    var onShiftReturn: (() -> Bool)? = nil
    let commands: () -> [Command]

    func makeNSView(context: Context) -> Anchor { Anchor() }
    func updateNSView(_ view: Anchor, context: Context) {
        view.commands = commands
        view.onShiftReturn = onShiftReturn
    }
    static func dismantleNSView(_ view: Anchor, coordinator: ()) { view.stopMonitoring() }
}

/// Tracks the native clip view without replacing SwiftUI's scrolling or focus.
struct SettingsScrollAnchor: NSViewRepresentable {
    let store: SettingsStore
    let tab: SettingsStore.Tab

    final class Probe: NSView {
        weak var store: SettingsStore?
        let tab: SettingsStore.Tab
        private var boundsObserver: NSObjectProtocol?
        private weak var observedClip: NSClipView?

        init(store: SettingsStore, tab: SettingsStore.Tab) {
            self.store = store
            self.tab = tab
            super.init(frame: .zero)
        }
        required init?(coder: NSCoder) { nil }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil { stop(); return }
            DispatchQueue.main.async { [weak self] in self?.attach() }
        }

        func attach() {
            guard window != nil, let store, let scroll = enclosingScrollView, scroll.contentView !== observedClip else { return }
            stop()
            scroll.layoutSubtreeIfNeeded()
            let clip = scroll.contentView
            if let origin = store.scrollOrigin(for: tab) {
                var bounds = clip.bounds
                bounds.origin = origin
                clip.scroll(to: clip.constrainBoundsRect(bounds).origin)
                scroll.reflectScrolledClipView(clip)
            }
            observedClip = clip
            clip.postsBoundsChangedNotifications = true
            boundsObserver = NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification,
                object: clip, queue: .main) { [weak self, weak clip] _ in
                MainActor.assumeIsolated {
                    guard let self, let clip, let store = self.store, store.tab == self.tab else { return }
                    store.recordScrollOrigin(clip.bounds.origin, for: self.tab)
                }
            }
        }

        func stop() {
            if let boundsObserver { NotificationCenter.default.removeObserver(boundsObserver) }
            boundsObserver = nil
            observedClip = nil
        }
    }

    func makeNSView(context: Context) -> Probe { .init(store: store, tab: tab) }
    func updateNSView(_ view: Probe, context: Context) {}
    static func dismantleNSView(_ view: Probe, coordinator: ()) { view.stop() }
}

private func textScrollView(_ text: NSTextView) -> NSScrollView {
    let scroll = NSScrollView()
    scroll.hasVerticalScroller = true
    scroll.drawsBackground = false
    text.frame.size.width = scroll.contentSize.width
    text.autoresizingMask = [.width]
    text.isVerticallyResizable = true
    text.isHorizontallyResizable = false
    text.textContainer?.widthTracksTextView = true
    text.textContainer?.containerSize = .init(width: scroll.contentSize.width, height: .greatestFiniteMagnitude)
    text.drawsBackground = false
    scroll.documentView = text
    return scroll
}

struct SelectableAttributedText: NSViewRepresentable {
    let source: String
    var truncated = false
    let target: WorkspaceStore.ActivityBodyTarget
    var pasteboard: NSPasteboard = .general
    var canCopyRaw = true
    var onCopyRaw: (() -> Void)?

    final class TextView: NSTextView, NSTextViewDelegate {
        var rendered: MarkdownCore.Rendered?
        var renderTask: Task<Void, Never>?
        var requested: OpaqueString?
        var target: WorkspaceStore.ActivityBodyTarget?
        var truncated = false
        var pasteboard: NSPasteboard?
        var canCopyRaw = true
        var onCopyRaw: (() -> Void)?

        @objc func copyRaw(_ sender: Any?) {
            guard canCopyRaw else { return }
            if let onCopyRaw { onCopyRaw() }
            else if !truncated, let requested, let pasteboard { copyToPasteboard(requested.wrappedValue, using: pasteboard) }
        }

        override func menu(for event: NSEvent) -> NSMenu? {
            let menu = NSMenu()
            let selection = menu.addItem(withTitle: "Copy Selection", action: #selector(copy(_:)), keyEquivalent: "")
            selection.target = self
            selection.isEnabled = canCopyRaw && selectedRanges.contains { $0.rangeValue.length > 0 }
            let raw = menu.addItem(withTitle: "Copy Raw Message", action: #selector(copyRaw(_:)), keyEquivalent: "")
            raw.target = self
            raw.isEnabled = canCopyRaw && (!truncated || onCopyRaw != nil)
            menu.autoenablesItems = false
            return menu
        }

        override func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
            if menuItem.action == #selector(copy(_:)), !canCopyRaw { return false }
            return super.validateMenuItem(menuItem)
        }

        override func validateUserInterfaceItem(_ item: any NSValidatedUserInterfaceItem) -> Bool {
            if item.action == #selector(copy(_:)), !canCopyRaw { return false }
            return super.validateUserInterfaceItem(item)
        }

        override func copy(_ sender: Any?) {
            guard canCopyRaw else { return }
            let ranges = selectedRanges.map(\.rangeValue).filter { $0.length > 0 }
            if ranges.isEmpty { copyRaw(sender) }
            else if let pasteboard {
                let visible = string as NSString
                copyToPasteboard(ranges.map { visible.substring(with: $0) }.joined(separator: "\n"), using: pasteboard)
            }
        }

        var openLink: (URL) -> Void = { NSWorkspace.shared.open($0) }

        func textView(_ textView: NSTextView, clickedOnLink link: Any, at charIndex: Int) -> Bool {
            let url = link as? URL ?? (link as? String).flatMap { URL(string: $0) }
            if let safe = url.flatMap(MarkdownCore.actionableLink) { openLink(safe) }
            // Never pass an unreviewed URL on to NSTextView's default handler.
            return true
        }
    }

    private static let readingParagraph: NSParagraphStyle = {
        let style = NSMutableParagraphStyle()
        style.lineHeightMultiple = CitoTokens.readingLineHeight
        return style.copy() as! NSParagraphStyle
    }()

    func makeNSView(context: Context) -> NSScrollView {
        let text = TextView(frame: .zero)
        text.isEditable = false
        text.isSelectable = true
        text.delegate = text
        text.textContainerInset = .init(width: 6, height: 6)
        text.setAccessibilityLabel("Message")
        return textScrollView(text)
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let text = scroll.documentView as? TextView else { return }
        text.pasteboard = pasteboard
        text.canCopyRaw = canCopyRaw
        text.onCopyRaw = onCopyRaw
        let requested = OpaqueString(wrappedValue: source)
        guard text.requested != requested || text.truncated != truncated || text.target != target else { return }
        text.renderTask?.cancel()
        let prefix = !truncated && text.target == target
            ? text.rendered?.expandedPrefix(in: source, truncated: text.truncated) : nil
        text.requested = requested
        text.truncated = truncated
        text.target = target
        if truncated {
            // The bounded literal preview needs no parser or worker turn.
            text.renderTask = nil
            Self.commit(MarkdownCore.parse(source, truncated: true), to: text, scroll: scroll, prefix: nil)
            return
        }
        if prefix == nil, text.rendered != nil {
            text.rendered = nil
            text.textStorage?.setAttributedString(NSAttributedString(string: ""))
        }
        text.renderTask = Task { [weak scroll, weak text] in
            guard let document = await MarkdownCore.parseOffMain(source), !Task.isCancelled,
                  let text, let scroll else { return }
            Self.commit(document, to: text, scroll: scroll, prefix: prefix)
            text.renderTask = nil
        }
    }

    static func dismantleNSView(_ scroll: NSScrollView, coordinator: ()) {
        (scroll.documentView as? TextView)?.renderTask?.cancel()
    }

    private static func commit(_ document: MarkdownCore.Document, to text: TextView, scroll: NSScrollView, prefix: String?) {
        let rendered = MarkdownCore.render(document)
        let ranges = prefix.map { document.selections(text.selectedRanges.map(\.rangeValue), from: $0, in: rendered.text.string) }
        let origin = prefix == nil ? .zero : scroll.contentView.bounds.origin
        text.rendered = rendered
        if let storage = text.textStorage {
            storage.beginEditing()
            storage.setAttributedString(rendered.text)
            // Style only the display buffer; preserve rendered and raw source for copying.
            storage.addAttribute(.paragraphStyle, value: Self.readingParagraph, range: NSRange(location: 0, length: storage.length))
            storage.endEditing()
        }
        text.selectedRanges = (ranges ?? [NSRange(location: 0, length: 0)]).map(NSValue.init(range:))
        if let container = text.textContainer { text.layoutManager?.ensureLayout(for: container) }
        let clip = scroll.contentView
        var bounds = clip.bounds
        bounds.origin = origin
        clip.scroll(to: clip.constrainBoundsRect(bounds).origin)
        scroll.reflectScrolledClipView(clip)
    }
}

struct ComposerField: NSViewRepresentable {
    static let font = NSFont.systemFont(ofSize: CitoTokens.uiSize)

    let editor: UUID
    @Binding var text: String
    let isEditable: Bool
    let onSubmit: () -> Void
    var onCancel: (() -> Void)? = nil

    final class TextView: NSTextView {
        var submit: (() -> Void)?
        var cancel: (() -> Void)?
        var commitMarkedText: (() -> Void)?
        var editor: UUID?
        var modelText: String?
        var applying = false

        override func keyDown(with event: NSEvent) {
            if hasMarkedText() {
                super.keyDown(with: event)
                if !hasMarkedText() { commitMarkedText?() }
                return
            }
            let modifiers = event.modifierFlags.intersection([.command, .control, .shift, .option])
            if event.keyCode == 53, modifiers.isEmpty, let cancel {
                if !event.isARepeat { cancel() }
                return
            }
            guard [36, 76].contains(event.keyCode), isEditable else {
                super.keyDown(with: event)
                return
            }
            switch modifiers {
            case []:
                if !event.isARepeat { submit?() }
            case [.shift], [.option]: insertNewline(nil)
            default: super.keyDown(with: event)
            }
        }
    }

    final class Coordinator: NSObject, NSTextViewDelegate {
        var text: Binding<String>
        init(text: Binding<String>) { self.text = text }

        func sync(_ view: TextView) {
            guard !view.applying, !view.hasMarkedText(), view.modelText?.utf8.elementsEqual(view.string.utf8) != true else { return }
            view.modelText = view.string
            text.wrappedValue = view.string
        }

        func textDidChange(_ notification: Notification) {
            if let view = notification.object as? TextView { sync(view) }
        }

        func textDidEndEditing(_ notification: Notification) { textDidChange(notification) }
    }

    func makeCoordinator() -> Coordinator { .init(text: $text) }

    func makeNSView(context: Context) -> NSScrollView {
        let view = TextView(frame: .zero)
        view.delegate = context.coordinator
        view.commitMarkedText = { [weak view, weak coordinator = context.coordinator] in
            if let view { coordinator?.sync(view) }
        }
        view.font = Self.font
        view.isRichText = false
        view.importsGraphics = false
        view.allowsUndo = true
        view.textContainerInset = .init(width: 6, height: 6)
        view.setAccessibilityLabel("Message draft")
        let scroll = textScrollView(view)
        scroll.borderType = .bezelBorder
        scroll.focusRingType = .exterior
        scroll.drawsBackground = true
        scroll.backgroundColor = .textBackgroundColor
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let view = scroll.documentView as? TextView else { return }
        context.coordinator.text = $text
        view.submit = onSubmit
        view.cancel = onCancel
        view.isEditable = isEditable
        // Text Services owns the marked range until the original key event
        // commits it. Unrelated published state does not write through here.
        guard !view.hasMarkedText() else { return }
        let changedEditor = view.editor != editor
        guard changedEditor || view.modelText?.utf8.elementsEqual(text.utf8) != true else { return }
        view.editor = editor
        view.modelText = text
        guard changedEditor || !view.string.utf8.elementsEqual(text.utf8) else { return }
        view.applying = true
        defer { view.applying = false }
        view.string = text
        if changedEditor {
            view.breakUndoCoalescing()
            view.undoManager?.removeAllActions(withTarget: view)
            view.setSelectedRange(NSRange(location: text.utf16.count, length: 0))
        }
    }
}

struct ShortcutRecorderView: NSViewRepresentable {
    let isRecording: Bool
    let onRecord: (Result<GlobalHotKey.Binding, GlobalHotKey.Binding.Rejection>) -> Void
    let onCancel: () -> Void

    final class Recorder: NSView {
        var recording = false
        var onRecord: ((Result<GlobalHotKey.Binding, GlobalHotKey.Binding.Rejection>) -> Void)?
        var onCancel: (() -> Void)?
        override var acceptsFirstResponder: Bool { recording }

        override func keyDown(with event: NSEvent) {
            guard recording else { super.keyDown(with: event); return }
            guard !event.isARepeat else { return }
            if event.keyCode == 53 { onCancel?(); return }
            do { onRecord?(.success(try .init(event: event))) }
            catch { onRecord?(.failure(error)) }
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if recording { window?.makeFirstResponder(self) }
        }
    }

    func makeNSView(context: Context) -> Recorder {
        let view = Recorder()
        view.setAccessibilityLabel("Record global shortcut")
        return view
    }

    func updateNSView(_ view: Recorder, context: Context) {
        let started = isRecording && !view.recording
        view.recording = isRecording
        view.onRecord = onRecord
        view.onCancel = onCancel
        if started { view.window?.makeFirstResponder(view) }
        if !isRecording, view.window?.firstResponder === view { view.window?.makeFirstResponder(nil) }
    }
}
