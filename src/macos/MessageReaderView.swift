import AppKit

final class MessageReaderView: NSView {
    private let scroll = NSScrollView()
    private let text = NSTextView()
    private let actions = NSView()
    let back = MenuControl("Back", frame: .zero, leadingSymbol: "chevron.left", paddingX: 6)
    private var identity: ActivityIdentity?
    private var transferNotice: String?
    private var renderedBody: (source: String, text: NSAttributedString)?
    private var parentExcerpt = ActivityExcerpt()
    #if CITO_HEADLESS_ORACLE
    private(set) var userTextRanges: [NSRange] = []
    #endif
    private var actionIDs: [String] = []
    private var actionOwner: ActionOwner?

    struct ActionOwner: Equatable {
        let visit: Int
        let scopeRevision: Int
        let hub: Hub?

        static func == (lhs: Self, rhs: Self) -> Bool {
            lhs.visit == rhs.visit && lhs.scopeRevision == rhs.scopeRevision &&
                (lhs.hub.map { $0.sharesChannelAuthority(with: rhs.hub) } ?? (rhs.hub == nil))
        }
    }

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
        text.isRichText = true
        text.importsGraphics = false
        text.isAutomaticLinkDetectionEnabled = false
        text.linkTextAttributes = [.foregroundColor: CitoPalette.infoText, .underlineStyle: NSUnderlineStyle.single.rawValue]
        text.drawsBackground = false
        text.textContainerInset = NSSize(width: CitoMetrics.groupGap, height: CitoMetrics.groupGap)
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
        let inset = CitoMetrics.groupGap
        let available = max(0, bounds.width - 2 * inset)
        let gap = CitoMetrics.inlineGap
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
        let buttonHeight: CGFloat = 24
        let rowHeight = buttonHeight + gap
        let footer: CGFloat = rows.isEmpty ? 0 : CitoMetrics.relatedGap + CGFloat(rows.count) * rowHeight
        actions.isHidden = rows.isEmpty
        let header: CGFloat = back.isHidden ? 0 : 28
        actions.frame = NSRect(x: 0, y: 0, width: bounds.width, height: footer)
        for (index, row) in rows.reversed().enumerated() {
            fitActionRow(row, width: available, spacing: gap)
            layoutBar(in: actions, insetLeft: inset, insetRight: inset, y: gap + CGFloat(index) * rowHeight,
                      height: buttonHeight, spacing: gap, leading: row)
        }
        back.frame = NSRect(x: inset, y: bounds.height - rowHeight, width: back.reservedWidth, height: buttonHeight)
        scroll.frame = NSRect(x: 0, y: footer, width: bounds.width, height: max(0, bounds.height - header - footer))
        let width = scroll.contentSize.width
        if text.frame.width != width {
            text.frame.size.width = width
            text.sizeToFit()
        }
    }

    func commandControl(_ id: String) -> MenuControl? {
        actions.subviews.first { $0.identifier?.rawValue == id } as? MenuControl
    }

    func copyButton(for identity: ActivityIdentity) -> MenuControl? {
        guard self.identity == identity else { return nil }
        return commandControl("reader_copy:\(identity.controlID)")
    }

    func setTransferNotice(_ message: String?, for identity: ActivityIdentity) {
        guard self.identity == identity else { return }
        transferNotice = message
    }

    struct Action {
        let title: String
        let id: String
        var enabled = true
        var style: MenuControl.Style = .neutral
        var menu: NSMenu? = nil
        let run: (MenuControl) -> Void
    }

    // Foundation flattens blocks and replaces soft breaks with spaces. Rebuild
    // their boundaries from the parser's intents, importing no HTML or attachments.
    fileprivate static func messageBody(_ source: String, excerpt: Bool = false) -> NSAttributedString {
        let base = NSFont.systemFont(ofSize: CitoMetrics.readerText)
        func literal() -> NSAttributedString {
            NSAttributedString(string: source, attributes: [.font: base, .foregroundColor: NSColor.labelColor])
        }
        let options = AttributedString.MarkdownParsingOptions(allowsExtendedAttributes: false, interpretedSyntax: .full,
            failurePolicy: .throwError, appliesSourcePositionAttributes: true)
        guard !source.utf8.contains(0), let parsed = try? AttributedString(markdown: source, options: options),
              parsed.runs.contains(where: { run in
                  let components = run.presentationIntent?.components
                  return components?.count != 1 || components?.first?.kind != .paragraph || run.link != nil ||
                      run.imageURL != nil || !(run.inlinePresentationIntent ?? []).subtracting(.softBreak).isEmpty
              }) else { return literal() }
        let lines = source.split(omittingEmptySubsequences: false) { $0 == "\n" || $0 == "\r" || $0 == "\r\n" }
        let result = NSMutableAttributedString(string: "")
        let runs = Array(parsed.runs)
        // Foundation counts escaped hard breaks as part of the same source
        // line within a paragraph. Align its positions to physical lines.
        var positionedIntent: PresentationIntent?
        var lineCorrection = 0
        var physicalLine = 0
        let positions = runs.map { run -> ClosedRange<Int>? in
            if positionedIntent != run.presentationIntent {
                positionedIntent = run.presentationIntent
                lineCorrection = 0
            }
            guard let position = run.markdownSourcePosition else {
                let inline = run.inlinePresentationIntent ?? []
                if inline.contains(.lineBreak), lines.indices.contains(physicalLine - 1),
                   lines[physicalLine - 1].last == "\\" { lineCorrection += 1 }
                if inline.contains(.lineBreak) || inline.contains(.softBreak) { physicalLine += 1 }
                return nil
            }
            let start = position.startLine + lineCorrection
            let end = position.endLine + lineCorrection
            guard start > 0, start <= end, end <= lines.count else { return nil }
            physicalLine = end
            return start...end
        }
        // Positionless runs cannot claim lines owned by a later block.
        var nextLine = lines.count + 1
        let followingLines = positions.reversed().map { position in
            defer { if let position { nextLine = position.lowerBound } }
            return nextLine
        }.reversed()
        // Image positions only cover alt text. Where neighboring runs bound
        // the syntax on this line, take the literal image between them. Keep
        // whole source lines when the parser doesn't give us those boundaries.
        var inlineImages: [Int: String] = [:]
        var imageLines = IndexSet()
        var precedingLine: Int?
        for (index, (position, followingLine)) in zip(positions, followingLines).enumerated() {
            if let position { precedingLine = position.upperBound }
            guard runs[index].imageURL != nil else { continue }
            let before = index > 0 ? runs[index - 1] : nil
            let after = index + 1 < runs.count ? runs[index + 1] : nil
            let leftLine = index > 0 ? positions[index - 1]?.upperBound : nil
            let rightLine = index + 1 < runs.count ? positions[index + 1]?.lowerBound : nil
            if let line = position?.lowerBound, position?.upperBound == line,
               runs[index].markdownSourcePosition?.startLine == line,
               leftLine == line || rightLine == line, before?.imageURL == nil, after?.imageURL == nil {
                let bytes = lines[line - 1].utf8
                // Foundation columns are one-based UTF-8 byte columns, and
                // endColumn is inclusive. Only slice between proven neighbors.
                let lower = leftLine == line ? before?.markdownSourcePosition?.endColumn ?? 0 : 0
                let upper = rightLine == line ? (after?.markdownSourcePosition?.startColumn ?? 1) - 1 : bytes.count
                if lower >= 0, lower < upper, upper <= bytes.count {
                    let gap = String(decoding: bytes.dropFirst(lower).prefix(upper - lower), as: UTF8.self)
                    if let start = gap.range(of: "!["), let end = gap.lastIndex(where: { $0 == ")" || $0 == "]" }),
                       start.upperBound <= end, gap[gap.index(after: end)...].allSatisfy({ "*_~#".contains($0) || $0.isWhitespace }) {
                        inlineImages[index] = String(gap[start.lowerBound...end])
                        continue
                    }
                }
            }
            if let position { imageLines.insert(integersIn: position) }
            else {
                for line in [precedingLine, followingLine].compactMap({ $0 })
                    where lines.indices.contains(line - 1) && lines[line - 1].contains("![") {
                    imageLines.insert(line)
                }
            }
        }
        func appendLiteral(_ value: String) {
            result.append(NSAttributedString(string: value, attributes: [.font: base, .foregroundColor: NSColor.labelColor]))
        }
        let lineBreak = NSAttributedString(string: "\n", attributes: [.font: base])
        var previous: PresentationIntent?
        var lastLine = 0
        // Emit unclaimed source, including parser-elided reference definitions.
        // Keep physical line breaks, but not empty block quote markers.
        func advance(to line: Int, quoted: Bool = false) {
            while lastLine < min(line, lines.count + 1) - 1 {
                if lastLine > 0 { result.append(lineBreak) }
                let raw = lines[lastLine]
                if !quoted || !raw.allSatisfy({ $0.isWhitespace || $0 == ">" }) { appendLiteral(String(raw)) }
                lastLine += 1
            }
        }
        func beginLine(_ line: Int, quoted: Bool) {
            advance(to: line, quoted: quoted)
            if line > lastLine, lastLine > 0 { result.append(lineBreak) }
        }
        for (index, (run, followingLine)) in zip(runs, followingLines).enumerated() {
            let image = inlineImages[index]
            let position = positions[index]
            let inline = run.inlinePresentationIntent ?? []
            let intent = run.presentationIntent
            let quoted = intent?.components.contains { $0.kind == .blockQuote } == true
            // Positioned runs own line boundaries. A positionless break must
            // not claim the next source line (which might contain only an image).
            if position == nil, inline.contains(.lineBreak) || inline.contains(.softBreak) { continue }
            var value = image ?? String(String.UnicodeScalarView(parsed[run.range].unicodeScalars))

            if intent?.components.first?.kind == .thematicBreak {
                // Foundation supplies the rule glyph but no source position.
                let end = min(lines.count, followingLine - 1)
                if lastLine < end, let index = lines[lastLine..<end].firstIndex(where: { raw in
                    let marker = raw.filter { !$0.isWhitespace && (!quoted || $0 != ">") }
                    return marker.count >= 3 && marker.first.map { first in
                        "-*_".contains(first) && marker.allSatisfy { $0 == first }
                    } == true
                }) {
                    beginLine(index + 1, quoted: quoted)
                    appendLiteral(value)
                    lastLine = index + 1
                }
                previous = nil
                continue
            }
            if let position {
                let start = position.lowerBound
                let end = position.upperBound
                let blockHTML = inline.contains(.blockHTML)
                // The HTML source position may stop before the closing tag.
                let literalEnd = blockHTML ? min(lines.count, start + value.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline).count - (value.last?.isNewline == true ? 2 : 1)) : end
                if blockHTML || intent?.components.first.map({ block in
                    switch block.kind {
                    case .header, .paragraph, .codeBlock: return false
                    default: return true
                    }
                }) != false || imageLines.intersects(integersIn: start...end) {
                    advance(to: literalEnd + 1)
                    previous = nil
                    continue
                }
            }
            guard run.imageURL == nil || image != nil, let intent, let block = intent.components.first else { continue }
            var size = CitoMetrics.readerText
            var bold = inline.contains(.stronglyEmphasized)
            var code = inline.contains(.code)
            switch block.kind {
            case .header(let level):
                size = level == 1 ? 21 : level == 2 ? CitoMetrics.questionText : CitoMetrics.primaryText
                bold = true
            case .codeBlock:
                code = true
                // CommonMark accepts EOF as a closing fence. Keep incomplete input literal.
                guard let position, let column = run.markdownSourcePosition?.startColumn, column > 0 else { continue }
                let openingLine = lines[position.lowerBound - 1]
                let leading = openingLine.prefix(column - 1)
                let indented = intent.components.count == 1 && leading.allSatisfy(\.isWhitespace) &&
                    (leading.count >= 4 || leading.contains("\t"))
                let start = openingLine.dropFirst(leading.count)
                if !indented, let marker = start.first, marker == "`" || marker == "~" {
                    let fence = start.prefix(while: { $0 == marker })
                    if fence.count >= 3 {
                        let end = lines[position.upperBound - 1].drop(while: { $0.isWhitespace || (quoted && $0 == ">") })
                        let closing = end.prefix(while: { $0 == marker })
                        guard position.upperBound > position.lowerBound, closing.count >= fence.count,
                              end.dropFirst(closing.count).allSatisfy(\.isWhitespace) else {
                            // Leave the unfinished block to the source-line gap.
                            previous = nil
                            continue
                        }
                    }
                }
                if value.last == "\n" { value.removeLast() }
            case .paragraph: break
            default: continue
            }
            if let position { beginLine(position.lowerBound, quoted: quoted) }
            if previous != intent {
                var prefix = quoted ? "▎ " : ""
                for (item, list) in zip(intent.components, intent.components.dropFirst()) {
                    guard case let .listItem(ordinal) = item.kind else { continue }
                    if previous?.components.contains(item) == true { prefix = "  " + prefix }
                    else { prefix += list.kind == .orderedList ? "\(ordinal). " : "• " }
                }
                if !excerpt && !prefix.isEmpty {
                    result.append(NSAttributedString(string: prefix, attributes: [.font: base, .foregroundColor: CitoPalette.secondaryText]))
                }
                previous = intent
            }
            if let position {
                lastLine = max(lastLine, position.upperBound)
                switch block.kind {
                case .codeBlock:
                    // Indented code spans trailing blank lines that aren't in its text.
                    while lastLine > position.lowerBound && lines[lastLine - 1].allSatisfy(\.isWhitespace) { lastLine -= 1 }
                case .header(let level) where lastLine < lines.count &&
                    !lines[position.lowerBound - 1].prefix(max(0, (run.markdownSourcePosition?.startColumn ?? 1) - 1)).contains("#"):
                    let underline = lines[lastLine].trimmingCharacters(in: .whitespaces)
                    if !underline.isEmpty && underline.allSatisfy({ $0 == (level == 1 ? "=" : "-") }) { lastLine += 1 }
                default: break
                }
            }
            if excerpt {
                result.append(NSAttributedString(string: value))
                continue
            }
            if image != nil || inline.contains(.inlineHTML) {
                appendLiteral(value)
                continue
            }
            let weight: NSFont.Weight = bold ? .bold : .regular
            let font = code ? NSFont.monospacedSystemFont(ofSize: size - 1, weight: weight) : NSFont.systemFont(ofSize: size, weight: weight)
            var attributes: [NSAttributedString.Key: Any] = [
                .font: inline.contains(.emphasized) ? NSFontManager.shared.convert(font, toHaveTrait: .italicFontMask) : font,
                .foregroundColor: quoted ? CitoPalette.secondaryText : NSColor.labelColor
            ]
            if code { attributes[.backgroundColor] = NSColor.labelColor.withAppearanceAlpha(0.07) }
            if inline.contains(.strikethrough) { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            if let url = run.link, let scheme = url.scheme?.lowercased(), ["http", "https"].contains(scheme),
               url.host?.isEmpty == false { attributes[.link] = url }
            result.append(NSAttributedString(string: value, attributes: attributes))
        }
        advance(to: lines.count + 1)
        return result.length > 0 ? result : literal()
    }

    func show(_ item: ActivityItem?, waiting: Bool, commands: [Action], owner: ActionOwner? = nil) {
        let changed = identity != item?.activityIdentity
        let ownerChanged = actionOwner != owner
        actionOwner = owner
        identity = item?.activityIdentity
        if changed { transferNotice = nil }
        toolTip = item?.activityHeldReason.map { "Held: \($0)" }
        if changed { renderedBody = nil }
        #if CITO_HEADLESS_ORACLE
        userTextRanges.removeAll(keepingCapacity: true)
        #endif
        let content = NSMutableAttributedString(string: "")
        func userText(_ append: () -> Void) {
            #if CITO_HEADLESS_ORACLE
            let start = content.length
            #endif
            append()
            #if CITO_HEADLESS_ORACLE
            if content.length > start { userTextRanges.append(NSRange(location: start, length: content.length - start)) }
            #endif
        }
        func line(_ value: String, size: CGFloat, weight: NSFont.Weight = .regular, color: NSColor = .labelColor) {
            content.append(NSAttributedString(string: value, attributes: [.font: NSFont.systemFont(ofSize: size, weight: weight), .foregroundColor: color]))
        }
        if let item {
            line("\(item.senderPrefix)\(item.readerDestination)\n", size: CitoMetrics.primaryText, weight: .semibold)
            let time = activityDate(item.created_at)?.formatted(date: .abbreviated, time: .shortened) ?? item.created_at
            let metadata = [item.hub, item.from_host_name.singleLineActivityText, time].filter { !$0.isEmpty }
            line(metadata.joined(separator: " · ") + "\n", size: CitoMetrics.supportingBodyText, color: CitoPalette.secondaryText)
            let header = NSMutableParagraphStyle()
            header.lineBreakMode = .byWordWrapping
            header.paragraphSpacing = CitoMetrics.inlineGap
            content.addAttribute(.paragraphStyle, value: header, range: NSRange(location: 0, length: content.length))
            let context = item.reply_preview.map { parentExcerpt.display($0) }.flatMap { $0.isEmpty ? nil : $0 }
                ?? item.in_reply_to?.wrappedValue
            if let context {
                line("\nIn reply to: ", size: 12, color: CitoPalette.secondaryText)
                userText { line(context, size: 12, color: CitoPalette.secondaryText) }
                line("\n", size: 12, color: CitoPalette.secondaryText)
            }
            if let held = item.activityHeldReason {
                line("\nHeld: \(held)\nCheck the destination and connection before retrying.\n", size: 12, color: CitoPalette.Status.warning.textColor)
            }
            if item.replyUnavailable {
                line("\nNo authorized reply route. Check Hub access in Details or ask the sender to reconnect.\n", size: 12, color: CitoPalette.Status.warning.textColor)
            }
            if let transferNotice {
                line("\n\(transferNotice)\n", size: 12, color: CitoPalette.Status.danger.textColor)
            }
            // Space the body after the routing metadata and any delivery notice.
            let bodySpacing = NSMutableParagraphStyle()
            bodySpacing.paragraphSpacing = CitoMetrics.relatedGap
            content.append(NSAttributedString(string: "\n", attributes: [
                .font: NSFont.systemFont(ofSize: CitoMetrics.supportingText), .paragraphStyle: bodySpacing
            ]))
            if renderedBody?.source.utf8.elementsEqual(item.message.utf8) != true {
                renderedBody = (item.message, Self.messageBody(item.message))
            }
            if let renderedBody { userText { content.append(renderedBody.text) } }
            if item.message_truncated == true {
                line(waiting ? "\n\nLoading the full message…" : "\n\nThis is a preview. Choose Load Full Message to retrieve the original.", size: 12, color: CitoPalette.secondaryText)
            }
        } else {
            line("Select a message", size: CitoMetrics.primaryText, weight: .semibold)
        }
        if changed || text.textStorage?.isEqual(to: content) != true {
            let offset = scroll.contentView.bounds.origin
            let selection = text.selectedRange()
            text.textStorage?.setAttributedString(content)
            text.setSelectedRange(changed || NSMaxRange(selection) > content.length ? NSRange(location: 0, length: 0) : selection)
            text.sizeToFit()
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
            guard let control = commandControl(command.id) else { continue }
            if control.label.stringValue != command.title && control.label.stringValue != "✓ Copied" {
                control.clearFeedback(title: command.title, accessibilityLabel: command.title)
            }
            control.isEnabled = command.enabled
            control.menu = command.menu
            // Rebind on authority/visit changes so a press cannot cross them.
            // Same-owner refreshes keep the press; the command reads the live selection.
            if ownerChanged || control.pressed == nil {
                control.pressed = { [weak control, run = command.run] in if let control { run(control) } }
            }
        }
        layoutReader()
    }
}

// Keep a single byte-keyed projection per mounted cell (or parent preview).
// Restrict the display after parsing so cutting a line never invents Markdown.
struct ActivityExcerpt {
    private var cached: (source: String, text: String)?

    mutating func display(_ source: String) -> String {
        if let cached, cached.source.utf8.elementsEqual(source.utf8) { return cached.text }
        let rendered = MessageReaderView.messageBody(source, excerpt: true).string
        let text = String(rendered.singleLineActivityText.prefix(256))
        cached = (source, text)
        return text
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
