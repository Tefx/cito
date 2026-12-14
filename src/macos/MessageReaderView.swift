import AppKit

final class MessageReaderView: NSView {
    private let scroll = NSScrollView()
    private let text = NSTextView()
    private let actions = NSView()
    let back = MenuControl("Back to Inbox", frame: .zero, leadingSymbol: "chevron.left")
    private var identity: ActivityIdentity?
    private var renderedText: NSAttributedString?
    private var actionIDs: [String] = []

    override init(frame: NSRect) {
        super.init(frame: frame)
        identifier = NSUserInterfaceItemIdentifier("message_reader")
        back.identifier = NSUserInterfaceItemIdentifier("reader_back")
        back.toolTip = "Back to the message list"
        addSubview(back)
        scroll.identifier = NSUserInterfaceItemIdentifier("reader_body_scroll")
        scroll.borderType = .noBorder
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        scroll.documentView = text
        text.identifier = NSUserInterfaceItemIdentifier("reader_text")
        text.setAccessibilityLabel("Message content")
        text.isEditable = false
        text.isSelectable = true
        text.isRichText = false
        text.drawsBackground = false
        text.textContainerInset = NSSize(width: 16, height: 12)
        text.isVerticallyResizable = true
        text.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        text.autoresizingMask = [.width]
        text.textContainer?.widthTracksTextView = true
        addSubview(scroll)
        addSubview(actions)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        layoutReader()
    }

    func layoutReader() {
        let buttons = actionIDs.compactMap { id in actions.subviews.first { $0.identifier?.rawValue == id } as? MenuControl }
        let available = max(0, bounds.width - 24)
        let gap: CGFloat = 4
        var rows: [[MenuControl]] = []
        var remaining: CGFloat = 0
        for button in buttons {
            let width = button.unfittedWidth
            if rows.isEmpty || width > remaining {
                rows.append([])
                remaining = available
            }
            rows[rows.count - 1].append(button)
            remaining -= width + gap
        }
        let footer: CGFloat = rows.isEmpty ? 0 : 8 + CGFloat(rows.count) * 28
        actions.isHidden = rows.isEmpty
        let header: CGFloat = back.isHidden ? 0 : 34
        actions.frame = NSRect(x: 0, y: 0, width: bounds.width, height: footer)
        for (index, row) in rows.reversed().enumerated() {
            fitActionRow(row, width: available, spacing: gap)
            layoutBar(in: actions, insetLeft: 12, insetRight: 12, y: 6 + CGFloat(index) * 28, height: 24, spacing: gap, leading: row)
        }
        back.frame = NSRect(x: 12, y: bounds.height - 32, width: back.reservedWidth, height: 24)
        scroll.frame = NSRect(x: 0, y: footer, width: bounds.width, height: max(0, bounds.height - header - footer))
        text.frame.size.width = scroll.contentSize.width
        text.sizeToFit()
    }

    func copyButton(for identity: ActivityIdentity) -> MenuControl? {
        guard self.identity == identity else { return nil }
        return actions.subviews.first { $0.identifier?.rawValue == "reader_copy:\(identity.controlID)" } as? MenuControl
    }

    struct Action {
        let title: String
        let id: String
        var enabled = true
        var style: MenuControl.Style = .neutral
        let run: (MenuControl) -> Void
    }

    func show(_ item: ActivityItem?, waiting: Bool, commands: [Action]) {
        let changed = identity != item?.activityIdentity
        identity = item?.activityIdentity
        toolTip = item?.activityHeldReason.map { "Held: \($0)" }
        let content = NSMutableAttributedString(string: "")
        func line(_ value: String, size: CGFloat, weight: NSFont.Weight = .regular, color: NSColor = .labelColor) {
            content.append(NSAttributedString(string: value, attributes: [.font: NSFont.systemFont(ofSize: size, weight: weight), .foregroundColor: color]))
        }
        if let item {
            line("\(item.readerSender)\n", size: 15, weight: .semibold)
            let time = activityDate(item.created_at)?.formatted(date: .abbreviated, time: .shortened) ?? item.created_at
            line("To: \(item.readerDestination)\n\(item.hub) · \(time)\n", size: 12, color: CitoPalette.secondaryText)
            if !item.from_host_name.isEmpty {
                line("From device: \(item.from_host_name)\n", size: 12, color: CitoPalette.secondaryText)
            }
            if let context = item.reply_preview ?? item.in_reply_to?.wrappedValue {
                line("\nIn reply to: \(context)\n", size: 12, color: CitoPalette.secondaryText)
            }
            if let held = item.activityHeldReason {
                line("\nHeld: \(held)\nCheck the destination and connection before retrying.\n", size: 12, color: CitoPalette.warningText)
            }
            if item.replyUnavailable {
                line("\nNo authorized reply route. Check Hub access in Details or ask the sender to reconnect.\n", size: 12, color: CitoPalette.warningText)
            }
            line("\n", size: CitoMetrics.readerText)
            if item.isIncomingHuman {
                let bodyStart = item.message.firstIndex(where: \.isNewline) ?? item.message.endIndex
                line(String(item.message[..<bodyStart]), size: CitoMetrics.questionText, weight: .medium)
                line(String(item.message[bodyStart...]), size: CitoMetrics.readerText)
            } else {
                line(item.message, size: CitoMetrics.readerText)
            }
            if item.message_truncated == true {
                line(waiting ? "\n\nLoading the full message…" : "\n\nThis is a preview. Choose Load Full Message to retrieve the original.", size: 12, color: CitoPalette.secondaryText)
            }
        } else {
            line("Select a message", size: CitoMetrics.questionText, weight: .semibold)
        }
        if changed || content != renderedText {
            let offset = scroll.contentView.bounds.origin
            text.textStorage?.setAttributedString(content)
            renderedText = content
            if changed { text.setSelectedRange(NSRange(location: 0, length: 0)) }
            if let container = text.textContainer { text.layoutManager?.ensureLayout(for: container) }
            scroll.contentView.scroll(to: changed ? .zero : offset)
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        if actionIDs != commands.map(\.id) {
            actionIDs = commands.map(\.id)
            actions.subviews.filter { view in !actionIDs.contains(view.identifier?.rawValue ?? "") }.forEach { $0.removeFromSuperview() }
            for command in commands where !actions.subviews.contains(where: { $0.identifier?.rawValue == command.id }) {
                let control = MenuControl(command.title, frame: NSRect(x: 0, y: 0, width: 0, height: 24), paddingX: 6)
                control.identifier = NSUserInterfaceItemIdentifier(command.id)
                control.style = command.style
                if command.id.hasPrefix("reader_copy:") {
                    control.setAccessibilityLabel("Copy message")
                    control.reservedTitles = [(command.title, nil), ("✓ Copied", nil)]
                }
                control.frame.size.width = control.reservedWidth
                actions.addSubview(control)
            }
        }
        for command in commands {
            guard let control = actions.subviews.first(where: { $0.identifier?.rawValue == command.id }) as? MenuControl else { continue }
            if control.label.stringValue != command.title && control.label.stringValue != "✓ Copied" {
                control.clearFeedback(title: command.title, accessibilityLabel: command.title)
            }
            control.isEnabled = command.enabled
            // The selected identity is part of the control ID. Only a new
            // command may replace the press target while the mouse is down.
            if control.pressed == nil {
                control.pressed = { [weak control] in if let control { command.run(control) } }
            }
        }
        layoutReader()
    }
}

extension ActivityItem {
    var readerSender: String {
        if outbound == true { return "You" }
        let user = from_user.isEmpty ? "" : "@\(from_user)"
        let name = [display_from_title ?? "", user].filter { !$0.isEmpty }.joined(separator: " · ")
        return name.isEmpty ? "Unknown sender" : name
    }

    var readerDestination: String {
        let title = target_title.singleLineActivityText
        guard target_harness == "human" else { return title.isEmpty ? "Agent" : title }
        let address = target_display_address?.singleLineActivityText ?? ""
        let scoped = target_scoped_id?.trimmedWhitespace ?? ""
        if !address.isEmpty, address != scoped, address.hasPrefix("@") || address.contains(":@") {
            return address
        }
        guard outbound == true else { return "You" }
        return !title.isEmpty && title != address && title != scoped ? title : "Human"
    }

    var replyUnavailable: Bool { isIncomingHuman && replyTarget == nil }

    var activityHeldReason: String? {
        guard let reason = held_reason, !reason.isEmpty else { return nil }
        return ["stale_generation":"App reloaded", "driver_unavailable":"App unavailable",
                "session_switched":"Conversation changed", "unlistened":"Listening paused",
                "unlistened_before_dispatch":"Listening paused", "fenced_before_dispatch":"Connection changed",
                "sender_ack_timeout":"Awaiting acknowledgment", "card_oversize":"Message too large",
                "authority_mismatch":"Sender authority changed"][reason] ?? "Delivery delayed"
    }
}
