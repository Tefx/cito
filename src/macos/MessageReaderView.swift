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
        // Foundation folds escaped hard breaks and some inline spans into
        // logical source lines. Corrections are local to the enclosing block.
        var positionedIntent: PresentationIntent?
        var lineCorrection = 0
        var physicalLine = 0
        var logicalLine = 0
        var columnCorrection = 0
        var literalBlocks = Set<PresentationIntent?>()
        var unboundedLiteralBlocks = Set<PresentationIntent?>()
        func markUnbounded() {
            literalBlocks.insert(positionedIntent)
            unboundedLiteralBlocks.insert(positionedIntent)
        }
        // Foundation positions the label, not the destination, title or reference.
        // Only prove closure on this line; leave Markdown interpretation to Foundation.
        func afterClosedTail(_ tail: Substring) -> Substring? {
            var s = tail.dropFirst()
            func consume(through end: Character, rejecting nested: Character? = nil) -> Bool {
                while let c = s.popFirst() {
                    if c == "\\" { _ = s.popFirst() }
                    else if c == nested { return false }
                    else if c == end { return true }
                }
                return false
            }
            // Quotes and angle brackets are ordinary characters in a reference name.
            if tail.first == "[" { return consume(through: "]", rejecting: "[") ? s : nil }
            guard tail.first == "(" else { return nil }
            s = s.drop { $0 == " " || $0 == "\t" }
            if s.first == "<" {
                s = s.dropFirst()
                guard consume(through: ">", rejecting: "<") else { return nil }
            } else {
                var parens = 0
                while let c = s.first, c != " " && c != "\t" {
                    s = s.dropFirst()
                    if c == "\\" { _ = s.popFirst() }
                    else if c == "(" { parens += 1 }
                    else if c == ")" {
                        if parens == 0 { return s }
                        parens -= 1
                    }
                }
                guard parens == 0 else { return nil }
            }
            let beforeSpace = s.startIndex
            s = s.drop { $0 == " " || $0 == "\t" }
            if s.first == ")" { return s.dropFirst() }
            guard s.startIndex != beforeSpace, let quote = s.popFirst(), "\"'(".contains(quote),
                  consume(through: quote == "(" ? ")" : quote, rejecting: quote == "(" ? "(" : nil) else { return nil }
            s = s.drop { $0 == " " || $0 == "\t" }
            return s.first == ")" ? s.dropFirst() : nil
        }
        let tick = UInt8(ascii: "`")
        func closingTicks(in bytes: Substring.UTF8View, count: Int) -> Range<String.Index>? {
            var suffix = bytes
            while let delimiter = suffix.firstIndex(of: tick) {
                let closing = suffix[delimiter...].prefix { $0 == tick }
                if closing.count == count { return delimiter..<closing.endIndex }
                suffix = suffix[closing.endIndex...]
            }
            return nil
        }
        func hasSameLineFollower(after index: Int, on line: Int) -> Bool {
            for next in runs.dropFirst(index + 1) {
                guard next.presentationIntent == positionedIntent,
                      (next.inlinePresentationIntent ?? []).intersection([.lineBreak, .softBreak]).isEmpty else { break }
                if let position = next.markdownSourcePosition { return position.startLine == line }
            }
            return false
        }
        func afterLabel(_ suffix: Substring, allowAutolink: Bool) -> Substring? {
            var rest = suffix
            while let c = rest.popFirst() {
                if c == "\\" { _ = rest.popFirst() }
                else if c == "`" {
                    let more = rest.prefix { $0 == "`" }
                    rest = rest[more.endIndex...]
                    if let closing = closingTicks(in: rest.utf8, count: more.count + 1) {
                        rest = rest[closing.upperBound...]
                    }
                } else if c == ">", allowAutolink { return rest }
                else if c == "]" {
                    return rest.first == "(" || rest.first == "[" ? afterClosedTail(rest) : rest
                }
            }
            return nil
        }
        // Empty labels vanish from Foundation's runs. Only inspect source not
        // owned by a positioned run; positionless images have their own pass.
        func checkElidedTrailingLinks(_ suffix: Substring) -> Bool {
            var rest = suffix
            while let c = rest.popFirst() {
                if c == "\\" { _ = rest.popFirst() }
                else if c == "!", rest.first == "[" { rest = rest.dropFirst() }
                else if c == "[" {
                    guard rest.popFirst() == "]", let after = afterClosedTail(rest) else { return false }
                    literalBlocks.insert(positionedIntent)
                    rest = after
                }
            }
            return true
        }
        var lineOriginAnchor = (line: 0, byteOffset: 0, column: 1)
        var lineFloor = (line: 0, index: source.startIndex)
        var blockOpeningLine: [PresentationIntent?: Int] = [:]
        var literalRuns: [Int: String] = [:]
        var positions = [ClosedRange<Int>?](repeating: nil, count: runs.count)
        for (index, run) in runs.enumerated() {
            if positionedIntent != run.presentationIntent {
                positionedIntent = run.presentationIntent
                lineCorrection = 0
                logicalLine = 0
            }
            let inline = run.inlinePresentationIntent ?? []
            guard let position = run.markdownSourcePosition else {
                if inline.contains(.lineBreak), lines.indices.contains(physicalLine - 1),
                   lines[physicalLine - 1].last == "\\" { lineCorrection += 1 }
                if inline.contains(.lineBreak) || inline.contains(.softBreak) {
                    physicalLine += 1
                } else if positionedIntent?.components.first?.kind != .thematicBreak,
                          run.imageURL == nil || literalBlocks.contains(positionedIntent) ||
                          positionedIntent?.components.first?.kind != .paragraph ||
                          String(String.UnicodeScalarView(parsed[run.range].unicodeScalars)) != "\u{FFFC}" {
                    markUnbounded()
                }
                continue
            }
            // A literal block can still have a proven physical extent. Keep
            // positioning its remaining runs unless a boundary was lost.
            guard !unboundedLiteralBlocks.contains(positionedIntent) else { continue }
            defer { if positions[index] == nil { markUnbounded() } }
            let start = position.startLine + lineCorrection
            var end = position.endLine + lineCorrection
            guard start > 0, start <= end, end <= lines.count else { continue }
            if logicalLine != position.startLine { columnCorrection = 0 }
            logicalLine = position.endLine
            var runUpperBoundOnEnd: String.Index?
            if start == end, inline.contains(.inlineHTML) {
                let raw = String(String.UnicodeScalarView(parsed[run.range].unicodeScalars))
                let parts = raw.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
                if parts.count > 1, let tail = parts.last {
                    end = start + parts.count - 1
                    guard end <= lines.count, let closing = lines[end - 1].range(of: tail, options: .literal) else { continue }
                    // A tab can invalidate the byte column without losing the physical tail.
                    let opening = lines[start - 1].utf8
                    let column = position.startColumn - 1 + columnCorrection
                    if column >= 0, let lower = opening.index(opening.startIndex, offsetBy: column, limitedBy: opening.endIndex),
                       lower < opening.endIndex, opening[lower] == UInt8(ascii: "<") {
                        literalRuns[index] = String(source[lower..<closing.upperBound])
                    } else {
                        literalBlocks.insert(positionedIntent)
                    }
                    runUpperBoundOnEnd = closing.upperBound
                    let bytes = lines[end - 1].utf8
                    let afterHTML = bytes.distance(from: bytes.startIndex, to: closing.upperBound)
                    columnCorrection = afterHTML - position.endColumn
                    lineOriginAnchor = (end, afterHTML, position.endColumn + 1)
                }
            } else if start == end, inline.contains(.code) {
                // Code text has already replaced newlines with spaces. Use
                // the parser's opening column and the matching raw backticks
                // only to recover its end line, not to reparse its contents.
                let opening = lines[start - 1].utf8
                func delimiter(at correction: Int) -> (String.Index, Int)? {
                    let column = position.startColumn - 1 + correction
                    guard column > 0, let index = opening.index(opening.startIndex, offsetBy: column, limitedBy: opening.endIndex),
                          index == opening.endIndex || opening[index] != tick else { return nil }
                    let count = opening[..<index].reversed().prefix(while: { $0 == tick }).count
                    return count > 0 ? (index, count) : nil
                }
                // Paragraph continuation lines may have had indentation
                // removed before Foundation measured inline columns.
                let direct = delimiter(at: columnCorrection)
                if direct == nil, columnCorrection == 0 {
                    columnCorrection = opening.prefix(while: { $0 == 32 || $0 == 9 }).count
                }
                guard let (contentStart, ticks) = direct ?? delimiter(at: columnCorrection) else { continue }
                var closing: Range<String.Index>?
                while end <= lines.count {
                    let bytes = lines[end - 1].utf8
                    closing = closingTicks(in: bytes[(end == start ? contentStart : bytes.startIndex)...], count: ticks)
                    if closing != nil { break }
                    end += 1
                }
                guard let closing else { continue }
                let bytes = lines[end - 1].utf8
                runUpperBoundOnEnd = closing.upperBound
                let afterTicksByte = bytes.distance(from: bytes.startIndex, to: closing.upperBound)
                if end > start {
                    // Foundation counts every closing tick before the next run.
                    columnCorrection = afterTicksByte - ticks - position.endColumn
                    lineOriginAnchor = (end, afterTicksByte, position.endColumn + ticks + 1)
                } else if afterTicksByte - ticks != position.endColumn + columnCorrection { continue }
            }
            let line = lines[end - 1]
            let hasLabel = run.link != nil || run.imageURL != nil
            if lineOriginAnchor.line != end {
                // Continuation indentation may have been stripped before inline
                // columns were measured. Rebase once at the first run on the line.
                let prefix = line.utf8.prefix { $0 == 32 || $0 == 9 || $0 == 62 }.count
                let column = start == end ? position.startColumn : 1
                let offset = start == end && hasLabel && prefix > 0 && line.dropFirst(prefix).first == "["
                    ? prefix + 1 : max(prefix, column - 1)
                lineOriginAnchor = (end, offset, column)
            }
            if lineFloor.line != end { lineFloor = (end, line.startIndex) }
            func sourceIndex(at column: Int) -> String.Index {
                let offset = lineOriginAnchor.byteOffset + max(0, column - lineOriginAnchor.column)
                let index = line.utf8.index(line.startIndex, offsetBy: offset, limitedBy: line.endIndex) ?? line.endIndex
                return max(lineFloor.index, index)
            }
            var myAfterIndex = runUpperBoundOnEnd ?? sourceIndex(at: position.endColumn + 1)
            // A follower can share the logical line even across a multiline title.
            // Prove the label's physical tail before considering any following run.
            if hasLabel {
                let endsLabel = index + 1 == runs.count || runs[index + 1].presentationIntent != positionedIntent ||
                    runs[index + 1].link != run.link || runs[index + 1].imageURL != run.imageURL
                if endsLabel {
                    guard let after = afterLabel(line[myAfterIndex...], allowAutolink: start == end && run.imageURL == nil) else { continue }
                    myAfterIndex = after.startIndex
                }
            }
            if !hasSameLineFollower(after: index, on: position.endLine) {
                var rest = line[myAfterIndex...]
                if !hasLabel, start == end, !inline.contains(.inlineHTML), !inline.contains(.blockHTML), runUpperBoundOnEnd == nil {
                    // Plain runs own literal brackets too. Advance over the raw
                    // spelling of escaped punctuation and decoded entities.
                    rest = line[sourceIndex(at: position.startColumn)...]
                    for _ in String(String.UnicodeScalarView(parsed[run.range].unicodeScalars)) {
                        guard let c = rest.popFirst() else { break }
                        if c == "\\", let next = rest.first, next.isASCII && (next.isPunctuation || next.isSymbol) {
                            _ = rest.popFirst()
                        } else if c == "&", let stop = rest.firstIndex(where: { !$0.isLetter && !$0.isNumber && $0 != "#" }),
                                  rest[stop] == ";" { rest = rest[rest.index(after: stop)...] }
                    }
                }
                guard checkElidedTrailingLinks(rest) else { continue }
            }
            lineFloor.index = myAfterIndex
            if position.startLine == position.endLine { lineCorrection += end - start }
            physicalLine = end
            positions[index] = start...end
            if blockOpeningLine[positionedIntent] == nil { blockOpeningLine[positionedIntent] = start }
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
        var imageLines = IndexSet()
        var checkedImageGap: (range: Range<Int>, bounded: Bool)?
        var precedingLine: Int?
        for (index, (position, followingLine)) in zip(positions, followingLines).enumerated() {
            if let position { precedingLine = position.upperBound }
            guard runs[index].imageURL != nil, !literalBlocks.contains(runs[index].presentationIntent) else { continue }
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
                        literalRuns[index] = String(gap[start.lowerBound...end])
                        continue
                    }
                }
            }
            if let position { imageLines.insert(integersIn: position) }
            else {
                // Multiple positionless images can share one gap. Scan it once;
                // a closed neighbor cannot prove a multiline image's extent.
                let lower = precedingLine ?? 0
                let gap = lower..<max(lower, min(lines.count, followingLine - 1))
                if checkedImageGap?.range != gap {
                    var bounded: Bool?
                    for line in gap where lines[line].contains("![") {
                        imageLines.insert(line + 1)
                        var rest = lines[line]
                        while bounded != false, let bang = rest.range(of: "![") {
                            let afterBang = rest[bang.upperBound...]
                            guard afterBang.first == "]" else { bounded = false; break }
                            let tail = afterBang.dropFirst()
                            if tail.first == "(" || tail.first == "[" {
                                guard let after = afterClosedTail(tail) else { bounded = false; break }
                                rest = after
                            } else { rest = tail }
                            bounded = true
                        }
                    }
                    checkedImageGap = (gap, bounded == true)
                }
                if checkedImageGap?.bounded != true {
                    literalBlocks.insert(runs[index].presentationIntent)
                    unboundedLiteralBlocks.insert(runs[index].presentationIntent)
                }
            }
        }
        // If a literal image shares a folded span whose columns are no
        // longer reliable, do not mix raw and rendered text on those lines.
        if !imageLines.isEmpty {
            for (run, position) in zip(runs, positions) {
                if let position, position.lowerBound < position.upperBound, imageLines.intersects(integersIn: position) {
                    literalBlocks.insert(run.presentationIntent)
                }
            }
        }
        func listTail(_ content: Substring, ordered: Bool) -> Substring? {
            var marker = content
            if ordered {
                // Foundation renumbers repeated or skipped source ordinals.
                let digits = content.prefix { $0.isASCII && $0.isNumber }
                marker = content[digits.endIndex...]
                guard !digits.isEmpty, let separator = marker.first, ".)".contains(separator) else { return nil }
            } else if let first = content.first, !"-+*".contains(first) { return nil }
            let tail = marker.dropFirst()
            return tail.first == " " || tail.first == "\t" ? tail : nil
        }
        func hasSetextUnderline(_ intent: PresentationIntent?, openingLine: Int, afterEndLine endLine: Int) -> Bool {
            guard let intent, case let .header(level) = intent.components.first?.kind, level <= 2,
                  openingLine > 0, endLine > 0, endLine < lines.count else { return false }
            var opening = lines[openingLine - 1]
            var underline = lines[endLine]
            for component in intent.components.dropFirst().reversed() {
                opening = opening.drop { $0 == " " || $0 == "\t" }
                switch component.kind {
                case .blockQuote:
                    underline = underline.drop { $0 == " " || $0 == "\t" }
                    guard opening.first == ">", underline.first == ">" else { return false }
                    opening = opening.dropFirst()
                    underline = underline.dropFirst()
                case .unorderedList, .orderedList:
                    opening = listTail(opening, ordered: component.kind == .orderedList) ?? opening
                default: break
                }
            }
            opening = opening.drop { $0 == " " || $0 == "\t" }
            let hashes = opening.prefix { $0 == "#" }
            let rest = opening[hashes.endIndex...]
            if (1...6).contains(hashes.count), rest.isEmpty || rest.first == " " || rest.first == "\t" { return false }
            let trimmed = underline.trimmingCharacters(in: .whitespaces)
            return !trimmed.isEmpty && trimmed.allSatisfy { $0 == (level == 1 ? "=" : "-") }
        }
        // Only a fully bounded block may release later lines to a positionless rule.
        var literalBlockEndLine: [PresentationIntent?: Int] = [:]
        if !literalBlocks.isEmpty {
            for (run, position) in zip(runs, positions) {
                let intent = run.presentationIntent
                guard let position, literalBlocks.contains(intent), !unboundedLiteralBlocks.contains(intent) else { continue }
                literalBlockEndLine[intent] = max(literalBlockEndLine[intent] ?? 0, position.upperBound)
            }
            for (intent, endLine) in literalBlockEndLine where
                hasSetextUnderline(intent, openingLine: blockOpeningLine[intent] ?? endLine, afterEndLine: endLine) {
                literalBlockEndLine[intent] = endLine + 1
            }
        }
        func appendLiteral(_ value: String) {
            result.append(NSAttributedString(string: value, attributes: [.font: base, .foregroundColor: NSColor.labelColor]))
        }
        let lineBreak = NSAttributedString(string: "\n", attributes: [.font: base])
        var previous: PresentationIntent?
        var lastLine = 0
        var unboundedLiteralPending = false
        // Emit unclaimed source, including parser-elided reference definitions.
        // Keep physical line breaks, but not empty block quote markers.
        func advance(to line: Int, quoted: Bool = false) {
            defer { unboundedLiteralPending = false }
            while lastLine < min(line, lines.count + 1) - 1 {
                if lastLine > 0 { result.append(lineBreak) }
                let raw = lines[lastLine]
                if unboundedLiteralPending || !quoted || !raw.allSatisfy({ $0.isWhitespace || $0 == ">" }) { appendLiteral(String(raw)) }
                lastLine += 1
            }
        }
        func beginLine(_ line: Int, quoted: Bool) {
            advance(to: line, quoted: quoted)
            if line > lastLine, lastLine > 0 { result.append(lineBreak) }
        }
        // Foundation positions code blocks but gives rules only container identities.
        // Elided lines cannot establish which list item owns a later rule.
        var openedListItems = Set<Int>()
        func recordListItems(_ intent: PresentationIntent?) {
            guard let intent else { return }
            for component in intent.components {
                if case .listItem = component.kind { openedListItems.insert(component.identity) }
            }
        }
        func ruleStart(_ line: Substring, _ containers: ArraySlice<PresentationIntent.IntentType>,
                       mustOpenNested: Bool = false) -> String.Index? {
            let content = line.drop { $0 == " " || $0 == "\t" }
            guard let first = content.first else { return nil }
            guard let container = containers.first else {
                guard "-*_".contains(first) else { return nil }
                var count = 0
                for c in content where c != " " && c != "\t" {
                    guard c == first else { return nil }
                    count += 1
                }
                return count >= 3 ? content.startIndex : nil
            }
            let rest = containers.dropFirst()
            switch container.kind {
            case .blockQuote:
                guard first == ">" else { return nil }
                return ruleStart(content.dropFirst(), rest, mustOpenNested: mustOpenNested)
            case .unorderedList, .orderedList:
                guard let item = rest.first, case .listItem = item.kind else { return nil }
                let nested = rest.dropFirst()
                // A continuation may follow an elided opening. Once a marker is
                // consumed, all deeper items must also open on this line.
                if !mustOpenNested, let start = ruleStart(content, nested) { return start }
                guard !openedListItems.contains(item.identity),
                      let tail = listTail(content, ordered: container.kind == .orderedList) else { return nil }
                return ruleStart(tail, nested, mustOpenNested: true)
            default: return nil
            }
        }
        func ruleCount(_ text: AttributedString) -> Int {
            text.runs.count { $0.presentationIntent?.components.first?.kind == .thematicBreak }
        }
        let totalRules = ruleCount(parsed)
        func provenRule(before end: Int, containers: ArraySlice<PresentationIntent.IntentType>) -> Int? {
            guard !unboundedLiteralPending, lastLine < end else { return nil }
            let candidates = (lastLine..<end).compactMap { index in
                ruleStart(lines[index], containers).map { (index, $0) }
            }
            guard let first = candidates.first else { return nil }
            if candidates.count == 1, !lines[lastLine..<first.0].contains(where: { $0.contains("[") }) { return first.0 }
            // A marker inside an elided title is not a rule. Ask Foundation
            // with only the candidate marker removed, preserving its containers.
            for (index, start) in candidates {
                var probe = source
                probe.replaceSubrange(start..<lines[index].endIndex, with: "<!--c-->")
                if let check = try? AttributedString(markdown: probe, options: options), ruleCount(check) < totalRules { return index }
            }
            return nil
        }
        for (index, (run, followingLine)) in zip(runs, followingLines).enumerated() {
            let intent = run.presentationIntent
            if literalBlocks.contains(intent) {
                if index == 0 || runs[index - 1].presentationIntent != intent {
                    recordListItems(intent)
                    if let end = literalBlockEndLine[intent] { advance(to: end + 1) }
                    else { unboundedLiteralPending = true }
                    previous = nil
                }
                continue
            }
            let endsBlock = index + 1 == runs.count || runs[index + 1].presentationIntent != intent
            let literalRun = literalRuns[index]
            let position = positions[index]
            let inline = run.inlinePresentationIntent ?? []
            let quoted = intent?.components.contains { $0.kind == .blockQuote } == true
            // Positioned runs own line boundaries. A positionless break must
            // not claim the next source line (which might contain only an image).
            if position == nil, inline.contains(.lineBreak) || inline.contains(.softBreak) { continue }
            var value = literalRun ?? String(String.UnicodeScalarView(parsed[run.range].unicodeScalars))

            if let intent, intent.components.first?.kind == .thematicBreak {
                let end = min(lines.count, followingLine - 1)
                let containers = Array(intent.components.dropFirst().reversed())[...]
                if let index = provenRule(before: end, containers: containers) {
                    beginLine(index + 1, quoted: quoted)
                    appendLiteral(value)
                    lastLine = index + 1
                    recordListItems(intent)
                }
                previous = nil
                continue
            }
            if let position {
                recordListItems(intent)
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
                    let underline = endsBlock && hasSetextUnderline(intent, openingLine: blockOpeningLine[intent] ?? start, afterEndLine: literalEnd)
                    advance(to: literalEnd + (underline ? 2 : 1))
                    previous = nil
                    continue
                }
            }
            guard run.imageURL == nil || literalRun != nil, let intent, let block = intent.components.first else { continue }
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
                            advance(to: position.upperBound + 1)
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
                case .header where endsBlock && lastLine == position.upperBound:
                    if hasSetextUnderline(intent, openingLine: blockOpeningLine[intent] ?? position.lowerBound, afterEndLine: lastLine) {
                        lastLine += 1
                    }
                default: break
                }
            }
            if excerpt {
                result.append(NSAttributedString(string: value))
                continue
            }
            if literalRun != nil || inline.contains(.inlineHTML) {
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

    func show(_ item: ActivityItem?, waiting: Bool, commands: [Action], owner: ActionOwner? = nil, list: NSView?) {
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
        let nextIDs = commands.map(\.id)
        let removed = actions.subviews.filter { !nextIDs.contains($0.identifier?.rawValue ?? "") }
        let focusedAction = (window?.firstResponder as? MenuControl).flatMap { button in
            button.superview === actions ? button : nil
        }
        let disabling = focusedAction.flatMap { button in
            commands.contains { $0.id == button.identifier?.rawValue && !$0.enabled } ? button : nil
        }
        if actionIDs != nextIDs {
            actionIDs = nextIDs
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
            if control !== disabling { control.isEnabled = command.enabled }
            control.menu = command.menu
            // Rebind on authority/visit changes so a press cannot cross them.
            // Same-owner refreshes keep the press; the command reads the live selection.
            if ownerChanged || control.pressed == nil {
                control.pressed = { [weak control, run = command.run] in if let control { run(control) } }
            }
        }
        if let window, let focusedAction, window.firstResponder === focusedAction,
           disabling != nil || removed.contains(focusedAction) {
            // AppKit can drop the responder on disable as well as removal.
            // Only hand off focus owned by the retiring action.
            let copy = identity.flatMap { copyButton(for: $0) }
            let candidates: [NSView] = [copy].compactMap { $0 } + actionIDs.compactMap(commandControl) +
                [back, list, text].compactMap { $0 }
            _ = candidates.contains { $0 !== focusedAction && window.focusIfAvailable($0) }
        }
        disabling?.isEnabled = false
        removed.forEach { $0.removeFromSuperview() }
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
