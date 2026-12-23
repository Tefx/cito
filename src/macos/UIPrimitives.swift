import AppKit
import Darwin

final class ActionMenuItem: NSMenuItem {
    var selected: (() -> Void)?
    @objc func choose() { if isEnabled { selected?() } }
}

extension NSMenu {
    /// Add a native command to a menu whose caller owns command availability.
    @discardableResult
    func addCommand(_ title: String, id: String? = nil, enabled: Bool = true,
                    state: NSControl.StateValue = .off, help: String? = nil,
                    perform: @escaping () -> Void) -> NSMenuItem {
        autoenablesItems = false
        let item = ActionMenuItem(title: title, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
        item.identifier = id.map(NSUserInterfaceItemIdentifier.init(rawValue:))
        item.target = item
        item.isEnabled = enabled
        item.state = state
        item.toolTip = help
        item.setAccessibilityHelp(help)
        item.selected = perform
        addItem(item)
        return item
    }
}

/// Present untrusted text as a single line without preserving bidi formatting
/// or allowing control characters to inject new UI rows.
func singleLineDisplayText(_ raw: String) -> String {
    var clean = String.UnicodeScalarView()
    for scalar in raw.unicodeScalars {
        if CharacterSet.newlines.contains(scalar) || scalar == "\t" {
            if clean.last != " " { clean.append(" ") }
        } else if !CharacterSet.controlCharacters.contains(scalar) {
            clean.append(scalar)
        }
    }
    return String(clean).trimmedWhitespace
}

func safeHTTPSURL(_ raw: String?) -> URL? {
    guard let raw, let url = URL(string: raw), url.scheme?.lowercased() == "https",
          let host = url.host, !host.isEmpty, url.user == nil, url.password == nil else { return nil }
    return url
}

extension Companion {
    func openExternalHTTPS(_ raw: String?) {
        guard !headless, let url = safeHTTPSURL(raw) else { return }
        NSWorkspace.shared.open(url)
    }

    func makeHubRecoveryControl(hub: String, recovery: HubReadiness.Recovery, id: String,
                                frame: NSRect, paddingX: CGFloat = 11, from surface: ActionSurface,
                                displayedHub: Hub? = nil, isCurrent: @escaping () -> Bool = { true }) -> MenuControl {
        let control = MenuControl(recovery.title, frame: frame, radius: 6, paddingX: paddingX)
        control.identifier = NSUserInterfaceItemIdentifier(id)
        if recovery.hubAction != nil {
            control.reservedTitles = [(recovery.title, nil), ("Signing In…", nil)]
            if hubSignInPending(hub) { control.setPending("Signing In…") }
        }
        control.pressed = { [weak self] in
            guard let self, isCurrent() else { return }
            if let action = recovery.hubAction {
                var fields: [String: Any] = ["op":"hub_action", "hub":hub, "action":action]
                fields["expected_profile_generation"] = displayedHub?.profile_generation
                self.emit(fields, from: surface)
            } else {
                if surface == .menu { self.closeStatusPopover() }
                else if surface == .directory { self.closeDirectoryPanel() }
                self.openHubSettings(hub: hub, edit: recovery == .editHub)
            }
        }
        return control
    }
}

extension NSWindow {
    /// The field editor is transient; capture the text field that owns it.
    var focusedView: NSView? {
        if let editor = firstResponder as? NSTextView, editor.isFieldEditor {
            return editor.delegate as? NSTextField
        }
        return firstResponder as? NSView
    }

    @discardableResult
    func focusIfAvailable(_ view: NSView?) -> Bool {
        guard let view, view.window === self, !view.isHiddenOrHasHiddenAncestor,
              (view as? NSControl)?.isEnabled != false, view.acceptsFirstResponder else { return false }
        return makeFirstResponder(view)
    }
}

extension NSView {
    /// Keep the invoking control focused while AppKit tracks the menu. A menu
    /// command may open a sheet or deliberately move focus, so don't reset it afterward.
    func popUpActionMenu(_ menu: NSMenu) {
        guard let window, window.focusIfAvailable(self) else { return }
        let bottom = isFlipped ? bounds.maxY : bounds.minY
        menu.popUp(positioning: nil, at: NSPoint(x: bounds.minX, y: bottom), in: self)
    }
}

// NSAlert replaces attributed titles during layout. Keep its native button,
// target and keyboard handling, but draw a contrast-safe fill and label together.
private final class DestructiveConfirmationCell: NSButtonCell {
    override func draw(withFrame frame: NSRect, in controlView: NSView) {
        (isHighlighted ? CitoPalette.destructivePressedFill : CitoPalette.destructiveFill).setFill()
        NSBezierPath(roundedRect: frame, xRadius: frame.height / 2, yRadius: frame.height / 2).fill()
        let label = NSAttributedString(string: title, attributes: [
            .font: NSFont.systemFont(ofSize: CitoMetrics.rowText, weight: .medium), .foregroundColor: NSColor.white
        ])
        let size = label.size()
        label.draw(at: NSPoint(x: frame.midX - size.width / 2, y: frame.midY - size.height / 2))
    }
}

final class ConfirmationSheet {
    struct Binding {
        /// Compare the captured target and authority with the live projection.
        let isCurrent: () -> Bool
        /// Present a visible cancellation notice on the originating surface.
        let showStaleNotice: () -> Void
    }

    let alert: NSAlert
    weak var parent: NSWindow?
    private(set) weak var invoker: NSView?
    let binding: Binding?
    let finish: (Bool) -> Void

    init(alert: NSAlert, parent: NSWindow, invoker: NSView?, binding: Binding?, finish: @escaping (Bool) -> Void) {
        self.alert = alert
        self.parent = parent
        self.invoker = invoker ?? parent.focusedView
        self.binding = binding
        self.finish = finish
    }
}

/// An exact pre-image, not a count or a display label. Build it from current
/// authority-owned records; an unknown incarnation is not a valid snapshot.
struct DeviceStopSnapshot: Equatable {
    enum Incarnation: Hashable {
        case local(LocalBinding)
        case remote(OpaqueString)
    }
    struct Attachment: Hashable {
        @OpaqueString var listenerID: String
        let incarnation: Incarnation
    }
    struct AutoListen: Equatable {
        let enabled: Bool?
        let desiredRevision: Int64?
        let stopAllRevision: Int64?
    }

    let authority: ChannelAuthority
    @OpaqueString var hostID: String
    let deviceIncarnation: Incarnation
    let affected: Set<Attachment>
    let autoListen: AutoListen

    static func remote(authority: ChannelAuthority, status: DeviceControlStatus) -> Self? {
        guard let device = status.device_incarnation, !device.isEmpty,
              let enrollments = status.affected_enrollments,
              let enabled = status.desired_auto_listen ?? status.reported_auto_listen,
              enabled || !enrollments.isEmpty, status.desired_revision >= 0, status.stop_all_revision >= 0 else { return nil }
        var affected = Set<Attachment>()
        var ids = Set<OpaqueString>()
        for entry in enrollments {
            guard !entry.listener_id.isEmpty, !entry.stamp.isEmpty,
                  ids.insert(.init(wrappedValue: entry.listener_id)).inserted else { return nil }
            affected.insert(.init(listenerID: entry.listener_id, incarnation: .remote(.init(wrappedValue: entry.stamp))))
        }
        return .init(authority: authority, hostID: status.host_id, deviceIncarnation: .remote(.init(wrappedValue: device)),
                     affected: affected, autoListen: .init(enabled: enabled, desiredRevision: status.desired_revision,
                                                         stopAllRevision: status.stop_all_revision))
    }

    var remoteAction: [String: Any]? {
        guard case .remote(let device) = deviceIncarnation, let enabled = autoListen.enabled,
              let desired = autoListen.desiredRevision, let stopped = autoListen.stopAllRevision else { return nil }
        var enrollments: [[String: String]] = []
        for entry in affected.sorted(by: { $0.listenerID.utf8.lexicographicallyPrecedes($1.listenerID.utf8) }) {
            guard case .remote(let stamp) = entry.incarnation else { return nil }
            enrollments.append(["listener_id":entry.listenerID, "stamp":stamp.wrappedValue])
        }
        let review: [String: Any] = ["device_incarnation":device.wrappedValue, "affected_enrollments":enrollments,
                                    "auto_listen":enabled, "desired_revision":desired, "stop_all_revision":stopped]
        return ["op":"control", "command":["kind":"device", "host_id":hostID, "action":"stop_all"],
                "expected_revision":max(desired, stopped), "expected_stop":review]
    }
}

private enum ConfirmationButton: String {
    case cancel = "confirmation_cancel"
    case accept = "confirmation_accept"

    var identifier: NSUserInterfaceItemIdentifier { NSUserInterfaceItemIdentifier(rawValue) }
}

extension Companion {
    /// Use a stable parent window, not transient popover contents. A stale
    /// snapshot cancels on refresh and is also checked at acceptance.
    func confirmStopAll(on parent: NSWindow, from invoker: NSView? = nil, deviceName: String,
                        snapshot: DeviceStopSnapshot, current: @escaping () -> DeviceStopSnapshot?,
                        showStaleNotice: @escaping () -> Void, perform: @escaping (DeviceStopSnapshot) -> Void) {
        let name = singleLineDisplayText(deviceName)
        let device = name.isEmpty ? "this device" : name
        let count = snapshot.affected.count
        let detail = "This turns off Auto-Listen on \(device) and stops \(count) \(count == 1 ? "session" : "sessions") on that device. Other devices are unchanged."
        let alert = makeConfirmationAlert(title: "Stop All Sessions on \(device)?", detail: detail,
                                          confirm: "Stop All", destructive: true)
        presentConfirmationSheet(alert, over: parent, from: invoker,
                                 binding: .init(isCurrent: { current() == snapshot }, showStaleNotice: showStaleNotice)) { accepted in
            if accepted { perform(snapshot) }
        }
    }

    func makeConfirmationAlert(title: String, detail: String, confirm: String, destructive: Bool) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = destructive ? .warning : .informational
        alert.messageText = title
        let detailFont = NSFont.systemFont(ofSize: CitoMetrics.rowText)
        if measureWrappedHeight(detail, width: 370, font: detailFont) > 200 {
            // A long list of affected accounts must not push the buttons offscreen.
            let scroll = NSTextView.scrollableTextView()
            scroll.frame = NSRect(x: 0, y: 0, width: 390, height: 200)
            if let text = scroll.documentView as? NSTextView {
                text.string = detail
                text.font = detailFont
                text.isEditable = false
                text.setAccessibilityLabel("Confirmation scope")
            }
            alert.accessoryView = scroll
        } else {
            alert.informativeText = detail
        }
        let order: [ConfirmationButton] = destructive ? [.cancel, .accept] : [.accept, .cancel]
        for (index, role) in order.enumerated() {
            let button = alert.addButton(withTitle: role == .cancel ? "Cancel" : confirm)
            if destructive && role == .accept {
                let cell = DestructiveConfirmationCell(textCell: confirm)
                cell.bezelStyle = button.bezelStyle
                cell.target = button.target
                cell.action = button.action
                button.cell = cell
                button.hasDestructiveAction = true
            }
            button.identifier = role.identifier
            button.keyEquivalent = index == 0 ? "\r" : role == .cancel ? "\u{1b}" : ""
        }
        return alert
    }

    func presentConfirmationSheet(_ alert: NSAlert, over parent: NSWindow, from invoker: NSView? = nil,
                                  binding: ConfirmationSheet.Binding? = nil, finish: @escaping (Bool) -> Void) {
        guard confirmationSheet == nil, parent.attachedSheet == nil else { return }
        if let binding, !binding.isCurrent() {
            finish(false)
            binding.showStaleNotice()
            if parent === directoryPanel { loadVisibleActivityBody() }
            return
        }
        let sheet = ConfirmationSheet(alert: alert, parent: parent, invoker: invoker, binding: binding, finish: finish)
        guard parent.makeFirstResponder(nil) else { return }
        confirmationSheet = sheet
        let primary = alert.buttons[0]
        if headless {
            alert.window.appearance = testAppearance
            alert.layout()
            alert.window.layoutIfNeeded()
            alert.window.contentView?.layoutSubtreeIfNeeded()
            for button in alert.buttons {
                button.target = self
                button.action = #selector(pressOffscreenConfirmationButton(_:))
            }
        } else {
            let acceptResponse: NSApplication.ModalResponse = primary.identifier == ConfirmationButton.accept.identifier
                ? .alertFirstButtonReturn : .alertSecondButtonReturn
            alert.beginSheetModal(for: parent) { [weak self, weak sheet] response in
                if let sheet { self?.completeConfirmationSheet(sheet, accepted: response == acceptResponse) }
            }
        }
        alert.window.contentView?.identifier = NSUserInterfaceItemIdentifier("confirmation_sheet")
        alert.window.defaultButtonCell = primary.cell as? NSButtonCell
        alert.window.recalculateKeyViewLoop()
        alert.window.initialFirstResponder = primary
        alert.window.makeFirstResponder(primary)
    }

    func handleConfirmationKey(_ event: NSEvent, in window: NSWindow?) -> Bool {
        guard let sheet = confirmationSheet, let window, window === sheet.alert.window else { return false }
        let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
        if event.keyCode == 53, flags.isEmpty,
           let cancel = sheet.alert.buttons.first(where: { $0.identifier == ConfirmationButton.cancel.identifier }) {
            cancel.performClick(nil)
            return true
        }
        if event.keyCode == 48, flags.isEmpty || flags == [.shift] {
            var controls: [NSView] = sheet.alert.buttons
            if sheet.alert.showsSuppressionButton, let button = sheet.alert.suppressionButton { controls.append(button) }
            if let detail = (sheet.alert.accessoryView as? NSScrollView)?.documentView { controls.append(detail) }
            let current = controls.firstIndex { $0 === window.firstResponder } ?? 0
            let step = flags.isEmpty ? 1 : -1
            window.makeFirstResponder(controls[(current + controls.count + step) % controls.count])
            return true
        }
        return false
    }

    @objc private func pressOffscreenConfirmationButton(_ sender: NSButton) {
        guard let sheet = confirmationSheet, sheet.alert.buttons.contains(where: { $0 === sender }) else { return }
        completeConfirmationSheet(sheet, accepted: sender.identifier == ConfirmationButton.accept.identifier)
    }

    func cancelConfirmationSheet(for parent: NSWindow?) {
        guard let parent, let sheet = confirmationSheet, sheet.parent === parent else { return }
        settleConfirmationSheet(sheet, as: .cancelled, endAttachedSheet: true)
    }

    /// Call after applying a new projection; unrelated updates leave the sheet and its focus alone.
    func revalidateConfirmationSheet(for parent: NSWindow?) {
        guard let parent, let sheet = confirmationSheet, sheet.parent === parent,
              sheet.binding?.isCurrent() == false else { return }
        settleConfirmationSheet(sheet, as: .stale, endAttachedSheet: true)
    }

    private enum ConfirmationOutcome { case confirmed, cancelled, stale }

    private func completeConfirmationSheet(_ sheet: ConfirmationSheet, accepted: Bool) {
        guard confirmationSheet === sheet else { return }
        // Recheck at acceptance even if no refresh explicitly revalidated the sheet.
        let outcome: ConfirmationOutcome = accepted ? (sheet.binding?.isCurrent() == false ? .stale : .confirmed) : .cancelled
        settleConfirmationSheet(sheet, as: outcome)
    }

    private func settleConfirmationSheet(_ sheet: ConfirmationSheet, as outcome: ConfirmationOutcome,
                                         endAttachedSheet: Bool = false) {
        guard confirmationSheet === sheet else { return }
        confirmationSheet = nil // Ignore the native completion of a sheet ended below.
        if let parent = sheet.parent {
            if endAttachedSheet, parent.attachedSheet === sheet.alert.window {
                parent.endSheet(sheet.alert.window, returnCode: .abort)
            }
            parent.focusIfAvailable(sheet.invoker)
        }
        sheet.finish(outcome == .confirmed)
        if outcome == .stale { sheet.binding?.showStaleNotice() }
        // A projection may have selected another preview while the sheet
        // blocked reads. Settle stale notices before issuing a new request.
        if outcome != .confirmed, let parent = sheet.parent, parent === directoryPanel {
            loadVisibleActivityBody()
        }
    }
}

import QuartzCore

enum StatusIconState: Hashable { case active, idle, warning }
func makeCitoStatusIcon(_ state: StatusIconState) -> NSImage {
    let image = NSImage(size: NSSize(width: 20, height: 20), flipped: false) { _ in
        let center = NSPoint(x: 9.2, y: 10.0)
        let arc = NSBezierPath()
        arc.appendArc(withCenter: center, radius: 7.45, startAngle: 42, endAngle: 318, clockwise: false)
        arc.lineWidth = 2.15; arc.lineCapStyle = .round
        NSColor.black.setStroke(); arc.stroke()
        NSColor.black.withAlphaComponent(state == .active ? 1 : 0.40).setFill()
        NSBezierPath(ovalIn: NSRect(x: 7.05, y: 7.85, width: 4.3, height: 4.3)).fill()
        let wave = NSBezierPath()
        wave.appendArc(withCenter: center, radius: 9.55, startAngle: -28, endAngle: 28, clockwise: false)
        wave.lineWidth = 2.00; wave.lineCapStyle = .round
        NSColor.black.withAlphaComponent(state == .active ? 1 : 0.40).setStroke(); wave.stroke()
        if state == .warning, let context = NSGraphicsContext.current?.cgContext {
            context.saveGState(); context.setBlendMode(.destinationOut)
            NSColor.black.setFill()
            NSBezierPath(ovalIn: NSRect(x: 11.8, y: 0.4, width: 7.8, height: 7.8)).fill()
            context.setBlendMode(.normal)
            NSBezierPath(ovalIn: NSRect(x: 13.1, y: 1.7, width: 5.2, height: 5.2)).fill()
            context.restoreGState()
        }
        return true
    }
    image.isTemplate = true
    return image
}

func formatStatusButton(_ button: NSButton, unreadCount: Int, image: NSImage?) {
    button.image = image
    let title = unreadCount > 0 ? (unreadCount > 99 ? " 99+" : " \(unreadCount)") : ""
    button.title = ""
    button.imagePosition = title.isEmpty ? .imageOnly : .imageLeading
    if !title.isEmpty {
        button.attributedTitle = NSAttributedString(string: title,
            attributes: [.font: NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .semibold)])
    }
}

/// Repack children after native autoresizing changes the available width.
final class WidthRelayoutView: NSView {
    var layoutForWidth: ((NSView) -> Void)? { didSet { layoutForWidth?(self) } }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if bounds.width != oldSize.width { layoutForWidth?(self) }
    }
}

/// Pack intrinsic or fixed-width items from each edge, leaving the interval
/// between them to flexible content. Tight bars may give up title padding.
func layoutBar(in container: NSView, insetLeft: CGFloat = CitoMetrics.cardInset, insetRight: CGFloat = CitoMetrics.cardInset,
               y: CGFloat, height: CGFloat, spacing: CGFloat = CitoMetrics.gap,
               leading: [NSView] = [], flexible: NSView? = nil, trailing: [NSView] = []) {
    let leftItems = leading.filter { !$0.isHidden }
    let rightItems = trailing.filter { !$0.isHidden }
    let edges = leftItems + rightItems
    let flexible = flexible.flatMap { $0.isHidden ? nil : $0 }
    let available = container.bounds.width - insetLeft - insetRight
    let gaps = max(0, edges.count + (flexible == nil ? 0 : 1) - 1)
    var controls: [MenuControl] = []
    for view in edges {
        if let control = view as? MenuControl, control.fitsBarByTitle {
            control.frame.size.width = control.reservedWidth
            controls.append(control)
        } else if let picker = view as? InventoryPicker, picker.sizesToContent {
            picker.frame.size.width = ceil(picker.intrinsicContentSize.width)
        }
    }
    // Reclaim decorative padding before truncating a title. The container is
    // already the available viewport (including a legacy scroller, if any).
    let overflow = edges.reduce(CGFloat(gaps) * spacing) { $0 + $1.frame.width } - available
    if overflow > 0 {
        let trims = controls.map { max(0, $0.frame.width - $0.minimumTitleWidth) }
        let padding = trims.reduce(0, +)
        if padding > 0 {
            let trimFraction = min(1, overflow / padding)
            for (control, trim) in zip(controls, trims) {
                control.frame.size.width -= trim * trimFraction
            }
        }
    }
    for control in controls { control.layoutContents() }
    var left = insetLeft
    var right = container.bounds.width - insetRight
    func place(_ view: NSView, x: CGFloat) {
        view.frame.origin = NSPoint(x: x, y: y + (height - view.frame.height) / 2)
    }
    for view in leftItems {
        view.autoresizingMask.subtract([.width, .minXMargin])
        place(view, x: left); left += view.frame.width + spacing
    }
    for view in rightItems.reversed() {
        view.autoresizingMask.remove(.width)
        view.autoresizingMask.insert(.minXMargin)
        right -= view.frame.width; place(view, x: right); right -= spacing
    }
    if let view = flexible {
        view.autoresizingMask.remove(.minXMargin)
        view.autoresizingMask.insert(.width)
        let width = max(0, right - left)
        var itemHeight = view.frame.height
        if let field = view as? NSTextField, !field.isEditable, field.cell?.wraps == true {
            itemHeight = min(height, field.measuredHeight(forWidth: width))
        }
        view.frame = NSRect(x: left, y: y + (height - itemHeight) / 2, width: width, height: itemHeight)
    }
}

/// Fit a single action row before edge packing. Short actions keep their
/// intrinsic widths; oversized actions share the remainder.
func fitActionRow(_ controls: [MenuControl], width: CGFloat, spacing: CGFloat = CitoMetrics.gap) {
    let visible = controls.filter { !$0.isHidden }.map { (control: $0, width: $0.unfittedWidth) }
        .sorted { $0.width < $1.width }
    var remaining = max(0, width - CGFloat(max(0, visible.count - 1)) * spacing)
    for (index, item) in visible.enumerated() {
        let budget = remaining / CGFloat(visible.count - index)
        let width = min(item.width, floor(budget))
        item.control.maximumWidth = width < item.width ? width : .greatestFiniteMagnitude
        remaining -= width
    }
}

/// Fixed choices only. Every segment owns its entire slice of the bar.
final class SegmentBar: NSView {
    private(set) weak var selected: MenuControl?

    @discardableResult
    static func mount(in container: NSView, frame: NSRect, id: String,
                      segments: [MenuControl], selected: MenuControl?) -> SegmentBar {
        let width = min(frame.width, segments.reduce(0) { $0 + $1.frame.width })
        let bar = SegmentBar(frame: NSRect(x: frame.minX, y: frame.minY, width: width, height: frame.height))
        bar.identifier = NSUserInterfaceItemIdentifier(id)
        var x: CGFloat = 0
        for (index, segment) in segments.enumerated() {
            segment.maximumWidth = min(segment.frame.width, width - x)
            segment.frame = NSRect(x: x, y: 0, width: segment.maximumWidth, height: frame.height)
            segment.layoutContents()
            x += segment.frame.width
            bar.addSubview(segment)
            segment.setAccessibilityRole(.radioButton)
            let action = segment.pressed
            segment.pressed = { [weak bar, weak segment] in
                if let segment { bar?.select(segment) }
                action?()
            }
            segment.segmentArrow = { [weak bar] direction in
                guard let bar else { return }
                for offset in 1..<bar.subviews.count {
                    let nextIndex = (index + bar.subviews.count + offset * direction) % bar.subviews.count
                    guard let next = bar.subviews[nextIndex] as? MenuControl, next.isEnabled else { continue }
                    next.window?.makeFirstResponder(next)
                    next.performClick(nil)
                    return
                }
            }
        }
        container.addSubview(bar)
        bar.select(selected)
        return bar
    }

    func select(_ segment: MenuControl?) {
        let prior = selected
        selected = segment
        for case let option as MenuControl in subviews {
            option.style = option === segment ? .prominent : .subtleHeader
            option.setAccessibilityValue(option === segment ? 1 : 0)
        }
        if let prior, prior.window?.firstResponder === prior, let segment, segment.canBecomeKeyView {
            segment.window?.makeFirstResponder(segment)
        }
    }
}

/// Menu items keep their full titles and identities even when the button is narrow.
final class InventoryPicker: NSPopUpButton {
    struct Choice: Equatable {
        let id: String
        let title: String
        let help: String?

        init(_ id: String, _ title: String, help: String? = nil) {
            self.id = id
            self.title = title
            self.help = help
        }
    }

    weak var scrollReceiver: NSScrollView?
    fileprivate let sizesToContent: Bool
    private var onChoice: ((String) -> Void)?

    init(frame: NSRect, id: String, label: String, choices: [Choice], selected: String,
         onChoice: @escaping (String) -> Void) {
        sizesToContent = frame.width == 0
        super.init(frame: frame, pullsDown: false)
        identifier = NSUserInterfaceItemIdentifier(id)
        setAccessibilityLabel(label)
        controlSize = .small
        font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        cell?.lineBreakMode = .byTruncatingMiddle
        target = self
        action = #selector(chooseItem)
        self.onChoice = onChoice
        replaceChoices(choices, selected: selected)
    }

    convenience init<Value: RawRepresentable>(frame: NSRect, id: String, label: String,
        values: [Value], selected: Value, title: (Value) -> String, help: (Value) -> String? = { _ in nil },
        onChoice: @escaping (Value) -> Void) where Value.RawValue == String {
        self.init(frame: frame, id: id, label: label,
                  choices: values.map { Choice($0.rawValue, title($0), help: help($0)) },
                  selected: selected.rawValue) { id in
            if let value = Value(rawValue: id) { onChoice(value) }
        }
    }

    required init?(coder: NSCoder) { nil }

    override var acceptsFirstResponder: Bool { isEnabled && !isHiddenOrHasHiddenAncestor }
    override var canBecomeKeyView: Bool { acceptsFirstResponder }

    func replaceChoices(_ choices: [Choice], selected: String) {
        if itemArray.count != choices.count || !zip(itemArray, choices).allSatisfy({
            $0.identifier?.rawValue == $1.id && $0.title == $1.title && $0.toolTip == $1.help
        }) {
            removeAllItems()
            for choice in choices {
                let item = NSMenuItem(title: choice.title, action: nil, keyEquivalent: "")
                item.identifier = NSUserInterfaceItemIdentifier(choice.id)
                item.toolTip = choice.help
                menu?.addItem(item)
            }
        }
        select(itemArray.first { $0.identifier?.rawValue == selected })
        invalidateIntrinsicContentSize()
    }

    override func select(_ item: NSMenuItem?) {
        super.select(item)
        updateSelectionHelp()
    }

    override func accessibilityValue() -> Any? { selectedItem?.title }

    private func updateSelectionHelp() {
        toolTip = selectedItem.map { item in
            guard let help = item.toolTip, help != item.title else { return item.title }
            return item.title + "\n" + help
        }
        setAccessibilityHelp(selectedItem?.toolTip)
    }

    @objc private func chooseItem() {
        updateSelectionHelp()
        if let id = selectedItem?.identifier?.rawValue { onChoice?(id) }
    }

    override func scrollWheel(with event: NSEvent) {
        if let scrollReceiver, !scrollReceiver.isHiddenOrHasHiddenAncestor { scrollReceiver.scrollWheel(with: event) }
        else { nextResponder?.scrollWheel(with: event) }
    }
}

func makeAccessible(_ element: NSView, role: NSAccessibility.Role, name: String, value: String? = nil) {
    element.setAccessibilityElement(true)
    element.setAccessibilityRole(role)
    element.setAccessibilityLabel(name)
    if let value { element.setAccessibilityValue(value) }
}

extension NSControl {
    /// Measure a native control or single-line field after setting its font and content.
    /// Fit wrapped labels with `measuredHeight(forWidth:)` instead.
    var measuredIntrinsicHeight: CGFloat {
        let height = intrinsicContentSize.height
        return ceil(height == NSView.noIntrinsicMetric ? fittingSize.height : height)
    }
}

func textLabel(_ title: String, _ frame: NSRect, size: CGFloat = CitoMetrics.supportingText, weight: NSFont.Weight = .regular,
               color: NSColor = .labelColor) -> NSTextField {
    let label = NSTextField(labelWithString: title)
    label.frame = frame; label.font = .systemFont(ofSize: size, weight: weight); label.textColor = color
    label.lineBreakMode = .byTruncatingTail; label.maximumNumberOfLines = 1
    // An empty zero-height label can be an unallocated diagnostic slot.
    if frame.height == 0 && !title.isEmpty { label.frame.size.height = label.measuredIntrinsicHeight }
    return label
}

// Keep AppKit's native cells, field editors, and text services. Paint over the
// faint system bezel; the extra inset replaces field-fill pixels on focus.
class EntryField: NSTextField {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        drawEntryOutline()
    }
}

final class SecureEntryField: NSSecureTextField {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        drawEntryOutline()
    }
}

extension NSTextField {
    func setEntryPlaceholder(_ text: String) {
        let placeholder = NSAttributedString(string: text, attributes: [
            .foregroundColor: CitoPalette.secondaryText, .font: font ?? NSFont.systemFont(ofSize: 12)
        ])
        if placeholderAttributedString != placeholder { placeholderAttributedString = placeholder }
    }

    func drawEntryOutline() {
        guard isEnabled else { return }
        let focused = currentEditor() != nil || window?.firstResponder === self
        let width: CGFloat = focused ? 3 : 1
        let rect = bounds.insetBy(dx: width / 2, dy: width / 2)
        let radius = (self is NSSearchField ? bounds.height / 2 : 6) - width / 2
        let path = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)
        path.lineWidth = width
        (focused ? CitoPalette.segmentFocus : CitoPalette.controlOutline).setStroke()
        path.stroke()
    }

    func measuredHeight(forWidth width: CGFloat) -> CGFloat {
        // A height-constrained cell query can return the constraint rather than a full line box.
        let bounds = NSRect(x: 0, y: 0, width: max(1, width), height: .greatestFiniteMagnitude)
        return ceil(cell?.cellSize(forBounds: bounds).height ?? 0)
    }

    var requiredSingleLineWidth: CGFloat {
        // The native cell can retain a narrower cached width after an appearance update.
        ceil(max(cell?.cellSize.width ?? 0, attributedStringValue.size().width))
    }
}

class SurfaceView: NSView {
    var fillColor: NSColor { didSet { needsDisplay = true; applyLayerColors() } }
    var strokeColor: NSColor? { didSet { needsDisplay = true; applyLayerColors() } }
    var strokeWidth: CGFloat = 1 { didSet { applyLayerColors() } }
    var cornerRadiusValue: CGFloat { didSet { layer?.cornerRadius = cornerRadiusValue; needsDisplay = true } }
    override var wantsUpdateLayer: Bool { true }

    init(frame: NSRect, radius: CGFloat, color: NSColor, border: NSColor? = nil) {
        fillColor = color; strokeColor = border; cornerRadiusValue = radius
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = radius
        layer?.cornerCurve = .continuous
        applyLayerColors()
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
    func applyLayerColors() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = fillColor.cgColor
            layer?.borderColor = strokeColor?.cgColor
            layer?.borderWidth = strokeColor == nil ? 0 : strokeWidth
        }
    }
    override func updateLayer() { applyLayerColors() }
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyLayerColors()
    }
}
func roundedView(_ frame: NSRect, radius: CGFloat, color: NSColor, border: NSColor? = nil) -> SurfaceView {
    SurfaceView(frame: frame, radius: radius, color: color, border: border)
}
func separator(_ frame: NSRect) -> SurfaceView {
    // The caller supplies the entire rule frame, including its thickness.
    // NSBox centers a separate rule subview that can extend outside a 1pt frame.
    roundedView(frame, radius: 0, color: .separatorColor)
}

func statusLabel(_ text: String, frame: NSRect, status: CitoPalette.Status,
                 size: CGFloat = CitoMetrics.supportingText) -> NSTextField {
    let label = textLabel(text, frame, size: size, weight: .medium, color: status.textColor)
    label.frame.size.width = min(frame.width, label.requiredSingleLineWidth)
    label.toolTip = text
    label.setAccessibilityLabel(text)
    return label
}

func measureTextWidth(_ text: String, font: NSFont) -> CGFloat {
    let label = NSTextField(labelWithString: text)
    label.font = font
    return ceil(label.fittingSize.width)
}

struct PluginIconVersion: Equatable {
    private let device: dev_t, inode: ino_t, size: off_t
    private let modifiedSeconds: Int, modifiedNanos: Int, changedSeconds: Int, changedNanos: Int

    init?(path: String) {
        var info = stat()
        guard stat(path, &info) == 0, info.st_mode & S_IFMT == S_IFREG else { return nil }
        (device, inode, size) = (info.st_dev, info.st_ino, info.st_size)
        (modifiedSeconds, modifiedNanos) = (info.st_mtimespec.tv_sec, info.st_mtimespec.tv_nsec)
        (changedSeconds, changedNanos) = (info.st_ctimespec.tv_sec, info.st_ctimespec.tv_nsec)
    }
}

private final class PluginIcon {
    let image: NSImage
    let version: PluginIconVersion
    init(_ image: NSImage, version: PluginIconVersion) { self.image = image; self.version = version }
}

private let pluginIconCache: NSCache<NSString, PluginIcon> = {
    let cache = NSCache<NSString, PluginIcon>()
    cache.countLimit = 64
    return cache
}()

private func pluginIconImage(at path: String?) -> NSImage? {
    guard let path, let version = PluginIconVersion(path: path) else { return nil }
    let key = path as NSString
    if let cached = pluginIconCache.object(forKey: key), cached.version == version { return cached.image }
    guard let image = NSImage(contentsOfFile: path), image.isValid else { return nil }
    if PluginIconVersion(path: path) == version { pluginIconCache.setObject(PluginIcon(image, version: version), forKey: key) }
    return image
}

func configureBadge(_ badge: SurfaceView, icon: NSImageView, id: String, iconPath: String?, symbol: String, title: String, tint: NSColor, inset: CGFloat) {
    if let image = pluginIconImage(at: iconPath) {
        badge.fillColor = .clear
        badge.strokeColor = nil
        badge.layer?.masksToBounds = true
        icon.frame = badge.bounds
        icon.imageScaling = .scaleProportionallyUpOrDown
        icon.image = image
        icon.identifier = NSUserInterfaceItemIdentifier("plugin_icon:\(id)")
        icon.contentTintColor = nil
    } else {
        badge.fillColor = tint
        badge.strokeColor = .white.withAlphaComponent(0.18)
        badge.layer?.masksToBounds = false
        icon.frame = badge.bounds.insetBy(dx:inset,dy:inset)
        icon.imageScaling = .scaleProportionallyDown
        icon.image = NSImage(systemSymbolName:symbol,accessibilityDescription:title)
        icon.identifier = NSUserInterfaceItemIdentifier("plugin_symbol:\(id)")
        icon.contentTintColor = .white
    }
}

func makeHarnessBadge(_ frame: NSRect, radius: CGFloat, iconInset: CGFloat, harness: String, harnesses: [String: HarnessMeta]) -> SurfaceView {
    let visual = resolveHarnessVisual(harness, harnesses: harnesses)
    let badge = roundedView(frame, radius: radius, color: visual.tint,
        border: .white.withAlphaComponent(0.18))
    let icon = NSImageView(frame: badge.bounds.insetBy(dx: iconInset, dy: iconInset))
    configureBadge(badge,icon:icon,id:harness,iconPath:visual.iconPath,symbol:visual.symbol,title:visual.name,tint:visual.tint,inset:iconInset)
    badge.addSubview(icon)
    return badge
}

func makePillBadge(_ text: String, id: String, height: CGFloat = 20,
                   font: NSFont = .systemFont(ofSize: 9.5, weight: .semibold),
                   textColor: NSColor, fill: NSColor, border: NSColor? = nil, paddingX: CGFloat = 8, minWidth: CGFloat = 0) -> SurfaceView {
    let label = textLabel(text, .zero, color: textColor)
    label.font = font; label.alignment = .center
    let size = label.cell?.cellSize ?? NSSize(width: measureTextWidth(text, font: font), height: 12)
    let w = max(minWidth, ceil(size.width) + paddingX * 2)
    let h = max(12, ceil(size.height))
    let pill = roundedView(NSRect(x: 0, y: 0, width: w, height: height), radius: height / 2, color: fill, border: border)
    pill.identifier = NSUserInterfaceItemIdentifier(id)
    pill.setAccessibilityElement(true); pill.setAccessibilityRole(.staticText); pill.setAccessibilityLabel(text)
    label.frame = NSRect(x: 0, y: floor((height - h) / 2), width: w, height: h)
    pill.addSubview(label)
    return pill
}

private let ansiPrintableKeys: [UInt16: String] = [
    0: "a", 1: "s", 2: "d", 3: "f", 4: "h", 5: "g", 6: "z", 7: "x", 8: "c", 9: "v", 11: "b",
    12: "q", 13: "w", 14: "e", 15: "r", 16: "y", 17: "t", 18: "1", 19: "2", 20: "3", 21: "4",
    22: "6", 23: "5", 24: "=", 25: "9", 26: "7", 27: "-", 28: "8", 29: "0", 30: "]", 31: "o",
    32: "u", 33: "[", 34: "i", 35: "p", 37: "l", 38: "j", 39: "'", 40: "k", 41: ";", 42: "\\",
    43: ",", 44: "/", 45: "n", 46: "m", 47: ".", 50: "`"
]

private let ansiKeypadKeys: [UInt16: String] = [
    65: ".", 67: "*", 69: "+", 75: "/", 78: "-", 81: "=", 82: "0", 83: "1", 84: "2", 85: "3",
    86: "4", 87: "5", 88: "6", 89: "7", 91: "8", 92: "9"
]

private let specialShortcutKeys: [UInt16: String] = {
    var labels: [UInt16: String] = [
        49: "Space", 36: "↩", 76: "↩", 48: "⇥", 51: "⌫", 117: "⌦",
        123: "←", 124: "→", 125: "↓", 126: "↑"
    ]
    let functionKeys: [UInt16] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90]
    for (index, keyCode) in functionKeys.enumerated() { labels[keyCode] = "F\(index + 1)" }
    return labels
}()

func shortcutKeyLabel(keyCode: UInt16, layoutCharacters: String?) -> String? {
    if let label = specialShortcutKeys[keyCode] { return label }
    if let characters = layoutCharacters?.precomposedStringWithCanonicalMapping,
       characters.range(of: #"\A[\x21-\x7E\p{Latin}]\z"#, options: .regularExpression) != nil {
        return characters.uppercased()
    }
    return (ansiPrintableKeys[keyCode] ?? ansiKeypadKeys[keyCode])?.uppercased()
}

private let panelShortcutCharacters: Set<String> = ["v", "c", "x", "a", "z", "w", "m", "k", ",", "1", "2", "3"]

func panelShortcutCharacter(_ event: NSEvent) -> String? {
    let raw = event.charactersIgnoringModifiers?.lowercased()
    let character = raw == "，" ? "," : raw
    if let character, panelShortcutCharacters.contains(character) { return character }
    return ansiPrintableKeys[event.keyCode].flatMap { panelShortcutCharacters.contains($0) ? $0 : nil }
}

func panelShortcutKey(_ event: NSEvent, includingNative: Bool) -> String? {
    let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
    guard flags == [.command] || flags == [.command, .shift], let key = panelShortcutCharacter(event) else { return nil }
    if !includingNative && ![",", "k", "1", "2", "3"].contains(key) { return nil }
    if flags.contains(.shift) { return key == "z" ? "shift-command-z" : nil }
    return key == "," ? "command-comma" : "command-" + key
}

func makeKeyWindow(title: String, width: CGFloat, height: CGFloat, headerHeight: CGFloat, appearance: NSAppearance?) -> KeyWindow {
    let window = KeyWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: height),
                           styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
    window.headerHeight = headerHeight
    window.title = title
    window.titleVisibility = .hidden
    window.titlebarAppearsTransparent = true
    for type in KeyWindow.chromeButtons {
        window.standardWindowButton(type)?.isHidden = false
        window.standardWindowButton(type)?.isEnabled = true
    }
    window.appearance = appearance
    window.level = .normal
    window.isOpaque = false
    window.updateAccessibilityBackdrop()
    window.hasShadow = true
    window.isMovableByWindowBackground = true
    return window
}

final class KeyWindow: NSWindow {
    static let chromeButtons: [NSWindow.ButtonType] = [.closeButton, .miniaturizeButton, .zoomButton]
    var headerHeight: CGFloat?
    var onKey: ((String) -> Void)?
    var handlesNativeShortcuts = false

    func updateAccessibilityBackdrop() {
        let workspace = NSWorkspace.shared
        let solid = workspace.accessibilityDisplayShouldReduceTransparency || workspace.accessibilityDisplayShouldIncreaseContrast
        backgroundColor = solid ? .windowBackgroundColor : .clear
        isOpaque = solid
        for case let material as NSVisualEffectView in contentView?.subviews ?? [] {
            material.isHidden = solid
            material.autoresizingMask = [.width, .height]
        }
    }

    func restorePlacement(named name: NSWindow.FrameAutosaveName,
                          visibleFrames: [NSRect] = NSScreen.screens.map(\.visibleFrame),
                          fallback: NSRect? = NSScreen.main?.visibleFrame) {
        let size = frame.size
        let placement: NSRect?
        if setFrameUsingName(name, force: true) {
            // These panels have fixed layouts; restore placement, not an old layout's size.
            let saved = NSRect(x: frame.minX, y: frame.maxY - size.height, width: size.width, height: size.height)
            placement = Self.usablePlacement(saved, visibleFrames: visibleFrames, fallback: fallback)
        } else {
            placement = nil
        }
        // AppKit reapplies the saved frame when the autosave name is registered.
        setFrameAutosaveName(name)
        if let placement {
            if placement != frame { setFrame(placement, display: false) }
        } else {
            center()
        }
    }

    private static func usablePlacement(_ saved: NSRect, visibleFrames: [NSRect], fallback: NSRect?) -> NSRect {
        func coverage(_ area: NSRect) -> CGFloat {
            let overlap = area.intersection(saved)
            return overlap.isEmpty ? 0 : overlap.width * overlap.height
        }
        if visibleFrames.contains(where: { $0.contains(saved) }) { return saved }
        let best = visibleFrames.max { coverage($0) < coverage($1) }
        guard let area = best.flatMap({ coverage($0) > 0 ? $0 : nil }) ?? fallback ?? best else { return saved }
        let width = min(saved.width, area.width), height = min(saved.height, area.height)
        return NSRect(x: max(area.minX, min(saved.minX, area.maxX - width)),
                      y: max(area.minY, min(saved.minY, area.maxY - height)), width: width, height: height)
    }

    func layoutWindowButtons() {
        guard let headerHeight, let content = contentView else { return }
        for (index, type) in Self.chromeButtons.enumerated() {
            guard let button = standardWindowButton(type), let parent = button.superview else { continue }
            let center = NSPoint(x: 14 + CGFloat(index) * 20 + button.frame.width / 2,
                                 y: content.bounds.maxY - headerHeight / 2)
            let point = parent.convert(center, from: content)
            button.setFrameOrigin(NSPoint(x: point.x - button.frame.width / 2, y: point.y - button.frame.height / 2))
        }
    }

    override func becomeKey() {
        super.becomeKey()
        layoutWindowButtons()
    }
    override init(contentRect: NSRect, styleMask style: NSWindow.StyleMask, backing backingStoreType: NSWindow.BackingStoreType, defer flag: Bool) {
        super.init(contentRect: contentRect, styleMask: style, backing: backingStoreType, defer: flag)
        isReleasedWhenClosed = false
        autorecalculatesKeyViewLoop = true
    }
    override var contentView: NSView? {
        didSet { updateAccessibilityBackdrop() }
    }
    override func resignKey() {
        super.resignKey()
        MenuControl.clearHoverWhere { $0.window === self }
    }
    @discardableResult
    override func makeFirstResponder(_ responder: NSResponder?) -> Bool {
        let accepted = super.makeFirstResponder(responder)
        if accepted {
            let editor = (responder as? NSTextField)?.currentEditor() as? NSTextView ?? firstResponder as? NSTextView
            editor?.inputContext?.activate()
        }
        return accepted
    }
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if let onKey, let key = panelShortcutKey(event, includingNative: handlesNativeShortcuts) {
            onKey(key)
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}


final class MenuTitleField: NSTextField {
    override var stringValue: String { didSet { (superview as? MenuControl)?.setAccessibilityLabel(stringValue) } }
}
final class MenuControl: NSControl {
    let label: NSTextField
    let inlineBadge: NSTextField?
    var titleInsets: (leading: CGFloat, trailing: CGFloat)? { didSet { layoutContents() } }
    private(set) var exteriorFocusRing: CALayer?

    enum Style { case neutral, prominent, subtleHeader, destructiveHover, destructive }
    override var frame: NSRect { didSet { if oldValue.size != frame.size { layoutContents() } } }
    static func intrinsicWidth(_ title: String, font: NSFont = .systemFont(ofSize: 11, weight: .medium),
                               leadingSymbol: String? = nil, paddingX: CGFloat = 11, minWidth: CGFloat = 0) -> CGFloat {
        let padding = 2 * paddingX
        // The icon can share the title's padding, but the label must start
        // after the icon even when all discretionary padding is removed.
        let chrome = leadingSymbol == nil ? padding : max(leadingTitleInset, padding + symbolSize + CitoMetrics.gap + 1)
        return max(minWidth, measureTextWidth(title, font: font) + chrome)
    }
    private static let symbolSize: CGFloat = 12
    private static let leadingPadding: CGFloat = 6
    private static let leadingTitleInset = leadingPadding + symbolSize + 1

    func layoutContents() {
        exteriorFocusRing?.frame = bounds.insetBy(dx: -2, dy: -2)
        let cellH = label.measuredIntrinsicHeight
        let labelY = floor((bounds.height - cellH) / 2)
        let width = bounds.width
        let symbolSize = min(Self.symbolSize, width)
        centerSymbolView?.frame = NSRect(x: floor((width - symbolSize) / 2), y: floor((bounds.height - symbolSize) / 2), width: symbolSize, height: symbolSize)
        if !label.isHidden, let icon = leadingSymbolView, !icon.isHidden {
            // Reserve the badge slot even when hidden, so a count update needs no layout.
            let badgeSpace = inlineBadge.map { $0.frame.width + CitoMetrics.gap } ?? 0
            let textW = max(0, min(width - Self.leadingTitleInset - badgeSpace, label.requiredSingleLineWidth))
            let preferredX = label.alignment == .left ? Self.leadingPadding :
                max(Self.leadingPadding, floor((width - (textW + badgeSpace + symbolSize + 1)) / 2))
            let startX = min(preferredX, width - symbolSize)
            icon.frame = NSRect(x: startX, y: floor((bounds.height - symbolSize) / 2), width: symbolSize, height: symbolSize)
            let textX = min(width, startX + symbolSize + 1)
            label.frame = NSRect(x: textX, y: labelY, width: min(textW, width - textX), height: cellH)
            if let inlineBadge {
                inlineBadge.frame.origin = NSPoint(x: label.frame.maxX + CitoMetrics.gap,
                    y: floor((bounds.height - inlineBadge.frame.height) / 2))
            }
        } else if let titleInsets {
            label.frame = NSRect(x: titleInsets.leading, y: labelY,
                                 width: max(0, width - titleInsets.leading - titleInsets.trailing), height: cellH)
        } else {
            // Leave room for the native cell's text insets, including in fixed-width controls.
            let inset = min(paddingX, max(0, (width - label.requiredSingleLineWidth) / 2))
            label.frame = NSRect(x: inset, y: labelY, width: width - 2 * inset, height: cellH)
        }
    }
    let paddingX: CGFloat
    var leadingSymbolView: NSImageView?
    var centerSymbolView: NSImageView?
    var accessorySymbolView: NSImageView? { didSet { applyVisualState() } }
    var symbolName: String?
    private var gestureToken: UInt64 = 0
    var pressed: (() -> Void)? { didSet { invalidatePress() } }
    func invalidatePress() { gestureToken &+= 1; isPressed = false }
    var style: Style = .neutral { didSet { layoutContents(); applyVisualState() } }
    var normalColor: NSColor = .labelColor { didSet { applyVisualState() } }
    var outlineColor: NSColor? { didSet { applyVisualState() } }
    var reservedTitles: [(title: String, symbol: String?)] = []
    var maximumWidth: CGFloat = .greatestFiniteMagnitude
    var reservedWidth: CGFloat { min(maximumWidth, unfittedWidth) }
    var unfittedWidth: CGFloat { titleWidth(padding: paddingX) }
    fileprivate var minimumTitleWidth: CGFloat { titleWidth(padding: 0) }
    fileprivate var fitsBarByTitle: Bool {
        !label.isHidden && subviews.allSatisfy { $0 === label || $0 === leadingSymbolView }
    }

    private func titleWidth(padding: CGFloat) -> CGFloat {
        let font = label.font ?? .systemFont(ofSize: 11, weight: .medium)
        let restingSymbol = leadingSymbolView == nil ? nil : symbolName
        let titles = reservedTitles + [(label.stringValue, leadingSymbolView?.isHidden == false ? restingSymbol : nil)]
            + (restingTitle.map { [($0, restingSymbol)] } ?? [])
        return titles.map { Self.intrinsicWidth($0.0, font: font, leadingSymbol: $0.1, paddingX: padding) }.max() ?? 0
    }
    func setPending(_ title: String) {
        var pendingFrame = frame
        let minimum = max(frame.width, reservedWidth)
        clearFeedback(title: title, accessibilityLabel: title)
        isEnabled = false
        setLeadingSymbol(nil)
        toolTip = title
        pendingFrame.size.width = min(maximumWidth, max(minimum, reservedWidth))
        if autoresizingMask.contains(.minXMargin) { pendingFrame.origin.x = frame.maxX - pendingFrame.width }
        frame = pendingFrame
    }
    private(set) var feedbackKey: TransientFeedbackStore.Key?
    var segmentArrow: ((Int) -> Void)?
    var restingTitle: String?
    var restingAccessibilityLabel: String?
    private(set) var isHovered = false
    /// Called once after hover clears and the shared tracking state is updated.
    var onHoverExit: ((MenuControl) -> Void)?
    private(set) var isPressed = false { didSet {
        if oldValue != isPressed {
            layer?.removeAnimation(forKey: "hover-backgroundColor")
            applyVisualState()
        }
    } }
    private var trackingArea: NSTrackingArea?
    static weak var activeHovered: MenuControl?
    static var headlessReduceMotion: Bool?
    static var allowsMotion: Bool {
        if let headlessReduceMotion { return !headlessReduceMotion }
        return !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
    override var wantsUpdateLayer: Bool { true }
    init(_ title: String, frame: NSRect, symbol: String? = nil, leadingSymbol: String? = nil, inlineBadge: NSTextField? = nil,
         color: NSColor = .labelColor, radius: CGFloat = 6, paddingX: CGFloat = 11) {
        self.paddingX = paddingX
        self.inlineBadge = inlineBadge
        label = MenuTitleField(labelWithString:title)
        symbolName = leadingSymbol ?? symbol
        super.init(frame: frame)
        wantsLayer = true; layer?.cornerRadius = radius
        layer?.cornerCurve = .continuous
        focusRingType = .none
        layer?.masksToBounds = false
        label.font = .systemFont(ofSize:11,weight:.medium)
        label.lineBreakMode = .byTruncatingTail; label.maximumNumberOfLines = 1
        label.alignment = .center; label.textColor = color; normalColor = color
        addSubview(label)
        if let leadingSymbol = leadingSymbol {
            let image = NSImageView(frame: NSRect(x: 6, y: (frame.height - 12) / 2, width: 12, height: 12))
            image.image = NSImage(systemSymbolName: leadingSymbol, accessibilityDescription: nil)
            image.contentTintColor = color; addSubview(image); leadingSymbolView = image
        }
        if let inlineBadge { addSubview(inlineBadge) }
        if let symbol = symbol {
            let image = NSImageView(frame: bounds.insetBy(dx: 5, dy: 5))
            image.image = NSImage(systemSymbolName: symbol, accessibilityDescription: title)
            image.contentTintColor = color; addSubview(image); centerSymbolView = image; label.isHidden = true
        }
        toolTip = title
        setAccessibilityElement(true); setAccessibilityRole(.button); setAccessibilityLabel(title)
        layoutContents()
        applyVisualState()
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
    func setLeadingSymbol(_ name: String?) {
        symbolName = name
        if let name = name {
            if leadingSymbolView == nil {
                let image = NSImageView(frame: NSRect(x: 6, y: (bounds.height - 12) / 2, width: 12, height: 12))
                image.contentTintColor = normalColor
                addSubview(image)
                leadingSymbolView = image
            }
            leadingSymbolView?.image = NSImage(systemSymbolName: name, accessibilityDescription: nil)
            leadingSymbolView?.isHidden = false
        } else {
            leadingSymbolView?.isHidden = true
        }
        layoutContents()
        applyVisualState()
    }
    func setHelp(_ help: String) {
        toolTip = help
        setAccessibilityHelp(help)
    }
    override var acceptsFirstResponder: Bool {
        isEnabled && pressed != nil && !isHiddenOrHasHiddenAncestor
    }
    override var canBecomeKeyView: Bool { acceptsFirstResponder }
    override func becomeFirstResponder() -> Bool {
        guard super.becomeFirstResponder() else { return false }
        applyVisualState(focused: true)
        return true
    }
    override func resignFirstResponder() -> Bool {
        guard super.resignFirstResponder() else { return false }
        applyVisualState(focused: false)
        return true
    }
    override func hitTest(_ point: NSPoint) -> NSView? {
        guard !isHiddenOrHasHiddenAncestor && alphaValue > 0.01 else { return nil }
        return frame.contains(point) ? self : nil
    }
    override func mouseDown(with event: NSEvent) {
        guard let window, bounds.intersection(visibleRect).contains(convert(event.locationInWindow, from: nil)) else { return }
        trackWindowPress {
            window.nextEvent(matching: [.leftMouseDragged, .leftMouseUp], until: .distantFuture, inMode: .eventTracking, dequeue: true)
        }
    }
    func trackWindowPress(nextEvent: () -> NSEvent?) {
        guard isEnabled, pressed != nil, let trackingWindow = window else { return }
        let capturedToken = gestureToken
        // Ordinary form actions leave the field editor attached. Settlement
        // moves focus explicitly if the action removes the edited form.
        let fieldEditor = (trackingWindow.firstResponder as? NSTextView)?.isFieldEditor == true
        if !fieldEditor || segmentArrow != nil {
            trackingWindow.makeFirstResponder(self)
        }
        isPressed = true
        defer { isPressed = false }
        while let event = nextEvent(), event.windowNumber == trackingWindow.windowNumber,
              window === trackingWindow, isEnabled, !isHiddenOrHasHiddenAncestor {
            let inside = bounds.intersection(visibleRect).contains(convert(event.locationInWindow, from: nil))
            if event.type == .leftMouseUp {
                isPressed = false
                if capturedToken == gestureToken && inside { performClick(nil) }
                return
            }
            isPressed = capturedToken == gestureToken && inside
        }
    }
    override func keyDown(with event: NSEvent) {
        let modifiers = event.modifierFlags.intersection([.command, .control, .option, .shift])
        if let segmentArrow, [123, 124].contains(event.keyCode), modifiers.isEmpty {
            segmentArrow(event.keyCode == 123 ? -1 : 1)
        } else if modifiers.isEmpty && [36, 49, 76].contains(event.keyCode) {
            if !event.isARepeat { performClick(nil) }
        } else {
            super.keyDown(with: event)
        }
    }
    override func performClick(_ sender: Any?) {
        if isEnabled { pressed?() }
    }
    override func accessibilityPerformPress() -> Bool {
        guard isEnabled, pressed != nil else { return false }
        performClick(nil)
        return true
    }
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if trackingArea == nil {
            let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self)
            trackingArea = area
            addTrackingArea(area)
        }
    }
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window == nil && isHovered { setHovered(false) }
    }
    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        if superview == nil { setHovered(false) }
    }
    override func mouseEntered(with event: NSEvent) { setHovered(true) }
    override func mouseExited(with event: NSEvent) { setHovered(false) }
    func setHovered(_ hovered: Bool) {
        let hovered = hovered && isEnabled
        guard isHovered != hovered else { return }
        let previous = Self.activeHovered
        isHovered = hovered
        if hovered { Self.activeHovered = self }
        else if previous === self { Self.activeHovered = nil }
        applyVisualState(animateHover: !isPressed && Self.allowsMotion)
        if hovered { previous?.setHovered(false) }
        else { onHoverExit?(self) }
    }
    static func clearHoverWhere(_ predicate: (MenuControl) -> Bool) {
        if let control = activeHovered, predicate(control) { control.setHovered(false) }
    }
    override var isEnabled: Bool {
        didSet {
            if oldValue != isEnabled {
                invalidatePress()
                if !isEnabled && isHovered { setHovered(false) }
            }
            applyVisualState()
        }
    }
    func applyVisualState(animateHover: Bool = false, focused: Bool? = nil) {
        alphaValue = isEnabled ? 1 : 0.45
        let emphasized = (superview as? NSTableCellView)?.backgroundStyle == .emphasized
        let visual = ControlVisuals(style: style, normal: normalColor, hovered: isHovered, pressed: isPressed, emphasized: emphasized)
        let isCopied = feedbackKey.map(TransientFeedbackStore.shared.contains) == true
        label.textColor = isCopied ? CitoPalette.successText : visual.foreground
        leadingSymbolView?.contentTintColor = visual.symbol
        centerSymbolView?.contentTintColor = visual.symbol
        accessorySymbolView?.contentTintColor = visual.accessory
        effectiveAppearance.performAsCurrentDrawingAppearance {
            guard let layer else { return }
            let presentation = layer.presentation() ?? layer
            let oldFill = presentation.backgroundColor
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            layer.borderColor = outlineColor?.cgColor
            layer.borderWidth = outlineColor == nil ? 0 : 1
            // Composite copied ink against a canonical opaque surface, not stacked card tints.
            if isCopied, let fill = CitoPalette.copiedFill.usingColorSpace(.sRGB) {
                let alpha = fill.alphaComponent + (isPressed ? 0.04 : 0)
                layer.backgroundColor = (CitoPalette.surfaceBackground.blended(withFraction: alpha,
                    of: fill.withAlphaComponent(1)) ?? CitoPalette.surfaceBackground).cgColor
            } else {
                layer.backgroundColor = visual.fill.cgColor
            }
            if (focused ?? (window?.firstResponder === self)) && isEnabled {
                let ring = exteriorFocusRing ?? CALayer()
                if exteriorFocusRing == nil { layer.addSublayer(ring); exteriorFocusRing = ring }
                ring.frame = bounds.insetBy(dx: -2, dy: -2)
                ring.cornerCurve = layer.cornerCurve
                ring.cornerRadius = layer.cornerRadius + 2
                ring.borderColor = (emphasized ? NSColor.white : CitoPalette.controlFocus).cgColor
                ring.borderWidth = 1.5
            } else {
                exteriorFocusRing?.removeFromSuperlayer()
                exteriorFocusRing = nil
            }
            // Destructive hover switches the foreground and fill atomically for contrast.
            if animateHover && style != .destructiveHover, let oldFill, oldFill != layer.backgroundColor {
                let fade = CABasicAnimation(keyPath: "backgroundColor")
                fade.fromValue = oldFill
                fade.duration = CitoMetrics.controlHoverDuration
                layer.add(fade, forKey: "hover-backgroundColor")
            }
            CATransaction.commit()
        }
    }
    override func updateLayer() { applyVisualState() }
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyVisualState()
    }
    func clearFeedback(title: String, accessibilityLabel: String?) {
        if let key = feedbackKey {
            TransientFeedbackStore.shared.unobserve(key, owner: self)
            if key.action == .control { TransientFeedbackStore.shared.set(key, until: nil) }
            if symbolName != nil { leadingSymbolView?.isHidden = false }
            feedbackKey = nil
        }
        restingTitle = nil
        restingAccessibilityLabel = nil
        label.stringValue = title
        setAccessibilityLabel(accessibilityLabel)
        layoutContents()
        applyVisualState()
    }
    func copied(_ message: String = "✓ Copied", for seconds: TimeInterval = 1.2, key: TransientFeedbackStore.Key? = nil) {
        let key = key ?? feedbackKey ?? .init(.control, UUID().uuidString)
        TransientFeedbackStore.shared.set(key, until: Date().addingTimeInterval(seconds))
        showFeedback(message, key: key)
    }
    func showFeedback(_ message: String = "✓ Copied", key: TransientFeedbackStore.Key) {
        let store = TransientFeedbackStore.shared
        guard store.contains(key) else { return }
        if let previous = feedbackKey, previous != key {
            clearFeedback(title: restingTitle ?? label.stringValue, accessibilityLabel: restingAccessibilityLabel)
        }
        if feedbackKey == nil {
            restingTitle = label.stringValue
            restingAccessibilityLabel = accessibilityLabel()
        }
        feedbackKey = key
        leadingSymbolView?.isHidden = true
        label.stringValue = message
        layoutContents()
        store.observe(key, owner: self) { [weak self] in
            guard let self else { return }
            self.clearFeedback(title: self.restingTitle ?? self.label.stringValue, accessibilityLabel: self.restingAccessibilityLabel)
        }
        applyVisualState()
    }
}

private struct ControlVisuals {
    let fill: NSColor
    let foreground: NSColor
    let symbol: NSColor
    let accessory: NSColor

    init(style: MenuControl.Style, normal: NSColor, hovered: Bool, pressed: Bool, emphasized: Bool) {
        let resolved = style == .destructiveHover && (hovered || pressed) ? MenuControl.Style.destructive : style
        if emphasized && (resolved == .neutral || resolved == .destructiveHover || resolved == .subtleHeader) {
            fill = .black.withAlphaComponent(pressed ? 0.36 : hovered ? 0.28 : 0.20)
            foreground = .alternateSelectedControlTextColor; symbol = foreground; accessory = foreground
            return
        }
        switch resolved {
        case .prominent, .destructive:
            let destructive = resolved == .destructive
            fill = destructive ? (pressed ? CitoPalette.destructivePressedFill : CitoPalette.destructiveFill)
                : (pressed ? CitoPalette.prominentPressedFill : CitoPalette.prominentFill)
            foreground = .white; symbol = .white; accessory = .white
        case .subtleHeader:
            fill = pressed || hovered ? .labelColor.withAppearanceAlpha(pressed ? 0.18 : 0.10) : .clear
            foreground = hovered ? .labelColor : normal
            symbol = hovered ? .labelColor : CitoPalette.secondaryText
            accessory = symbol
        case .neutral, .destructiveHover:
            fill = pressed || hovered ? .labelColor.withAppearanceAlpha(pressed ? 0.18 : 0.10) : .clear
            foreground = hovered ? .labelColor : normal
            symbol = foreground
            accessory = hovered ? .labelColor : CitoPalette.secondaryText
        }
    }
}

final class FlippedView: NSView {
    override var isFlipped: Bool { true }
}
