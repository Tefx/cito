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
        func markUnbounded(_ intent: PresentationIntent?) {
            literalBlocks.insert(intent)
            unboundedLiteralBlocks.insert(intent)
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
        var hardBreakColumns: [Int: Int] = [:]
        var literalRuns: [Int: String] = [:]
        var positions = [ClosedRange<Int>?](repeating: nil, count: runs.count)
        var followingSourceLine = [Int](repeating: lines.count + 1, count: runs.count)
        var nextSourceLine = lines.count + 1
        for index in runs.indices.reversed() {
            followingSourceLine[index] = nextSourceLine
            if let position = runs[index].markdownSourcePosition { nextSourceLine = position.startLine }
        }
        for (index, run) in runs.enumerated() {
            if positionedIntent != run.presentationIntent {
                positionedIntent = run.presentationIntent
                lineCorrection = 0
                logicalLine = 0
                columnCorrection = 0
            }
            guard !unboundedLiteralBlocks.contains(positionedIntent) else { continue }
            let inline = run.inlinePresentationIntent ?? []
            guard let position = run.markdownSourcePosition else {
                if inline.contains(.lineBreak), physicalLine > 0, physicalLine < lines.count,
                   lines[physicalLine - 1].last == "\\" {
                    let prevEndCol = lines[physicalLine - 1].utf8.count - columnCorrection
                    let nextPrefix = lines[physicalLine].utf8.prefix { $0 == 32 || $0 == 9 || $0 == 62 }.count
                    lineCorrection += 1
                    columnCorrection = nextPrefix - (prevEndCol + 1)
                    hardBreakColumns[physicalLine + 1] = columnCorrection
                }
                if inline.contains(.lineBreak) || inline.contains(.softBreak) { continue }
                if run.link != nil, run.imageURL == nil {
                    // A leading GFM autolink can lack coordinates. Treat a text
                    // match as provisional until both block fences are proven.
                    let urlText = String(String.UnicodeScalarView(parsed[run.range].unicodeScalars))
                    let following = runs[(index + 1)...]
                    let candidate: Int?
                    if let next = following.first, next.presentationIntent == positionedIntent,
                       let nextPos = next.markdownSourcePosition {
                        candidate = nextPos.startLine + lineCorrection
                    } else {
                        let upper = min(lines.count, followingSourceLine[index] - 1)
                        candidate = (physicalLine..<max(physicalLine, upper)).first { lines[$0].contains(urlText) }.map { $0 + 1 }
                    }
                    guard !urlText.isEmpty, !urlText.contains(where: \.isNewline), let line = candidate,
                          lines.indices.contains(line - 1), lines[line - 1].contains(urlText) else {
                        markUnbounded(positionedIntent)
                        continue
                    }
                    physicalLine = line
                    logicalLine = line - lineCorrection
                    positions[index] = line...line
                } else if positionedIntent?.components.first?.kind != .thematicBreak,
                          run.imageURL == nil || literalBlocks.contains(positionedIntent) ||
                          positionedIntent?.components.first?.kind != .paragraph ||
                          !parsed[run.range].unicodeScalars.allSatisfy({ $0 == "\u{FFFC}" }) {
                    markUnbounded(positionedIntent)
                }
                continue
            }
            defer { if positions[index] == nil { markUnbounded(positionedIntent) } }
            let start = position.startLine + lineCorrection
            var end = position.endLine + lineCorrection
            guard start > 0, start <= end, end <= lines.count else { continue }
            if logicalLine != position.startLine { columnCorrection = 0 }
            logicalLine = position.endLine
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
                    let bytes = lines[end - 1].utf8
                    columnCorrection = bytes.distance(from: bytes.startIndex, to: closing.upperBound) - position.endColumn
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
                let afterTicksByte = bytes.distance(from: bytes.startIndex, to: closing.upperBound)
                if end > start {
                    // Foundation counts every closing tick before the next run.
                    columnCorrection = afterTicksByte - ticks - position.endColumn
                } else if afterTicksByte - ticks != position.endColumn + columnCorrection { continue }
            }
            if position.startLine == position.endLine { lineCorrection += end - start }
            physicalLine = end
            positions[index] = start...end
        }
        // Foundation alone decides whether a boundary splits Markdown syntax.
        var fastOptions = options
        fastOptions.appliesSourcePositionAttributes = false
        var fenceToken = "<!--cito-fence-->"
        var suffix = 0
        // Signatures see decoded text, including entities and escaped punctuation.
        // Scalar matching also covers run boundaries inside a grapheme cluster.
        while source.utf8.contains(fenceToken.utf8) || parsed.unicodeScalars.contains(fenceToken.unicodeScalars) {
            suffix += 1
            fenceToken = "<!--cito-fence-\(suffix)-->"
        }
        func quoteDepth(_ intent: PresentationIntent?) -> Int {
            intent?.components.count { $0.kind == .blockQuote } ?? 0
        }
        func fenceInsertion(depth: Int) -> String {
            let q = String(repeating: "> ", count: depth)
            return "\n\(q)\n\(q)\(fenceToken)\n\(q)\n"
        }
        func fenceProbe(afterLine k: Int, quoteDepth: Int) -> AttributedString? {
            var probe = source
            probe.insert(contentsOf: fenceInsertion(depth: quoteDepth), at: lines[k - 1].endIndex)
            return try? AttributedString(markdown: probe, options: fastOptions)
        }
        // Positionless runs cannot claim lines owned by a later block.
        typealias Boundary = (line: Int, index: Int, intent: PresentationIntent?)
        var nextPositioned: Boundary?
        var following = [Boundary?](repeating: nil, count: runs.count)
        for index in positions.indices.reversed() {
            following[index] = nextPositioned
            if let p = positions[index] { nextPositioned = (p.lowerBound, index, runs[index].presentationIntent) }
        }
        func hasBreak(between first: Int, and second: Int) -> Bool {
            runs[(first + 1)..<second].contains {
                !($0.inlinePresentationIntent ?? []).intersection([.softBreak, .lineBreak]).isEmpty
            }
        }
        // Dropping positions coalesces adjacent runs just as fastOptions does.
        // Equal destinations can share a run, so losing a placeholder need not
        // change the run count.
        lazy var normalized: AttributedString = {
            var value = parsed
            value.markdownSourcePosition = nil
            return value
        }()
        lazy var images = normalized.runs.filter { $0.imageURL != nil }
        func sameImage(_ check: AttributedString, _ probe: AttributedString.Runs.Run,
                       _ original: AttributedString.Runs.Run) -> Bool {
            probe.imageURL == original.imageURL &&
                check[probe.range].unicodeScalars.elementsEqual(normalized[original.range].unicodeScalars)
        }
        var provenImageFences: [Int: Int] = [:]
        func preservesImages(after line: Int, depth: Int) -> Bool {
            if line == 0 || line == lines.count || provenImageFences[line] == depth { return true }
            guard let check = fenceProbe(afterLine: line, quoteDepth: depth) else { return false }
            let matches = check.runs.lazy.filter { $0.imageURL != nil }.elementsEqual(images) { probe, original in
                sameImage(check, probe, original)
            }
            if matches { provenImageFences[line] = depth }
            return matches
        }
        lazy var hasLinks = runs.contains { $0.link != nil }
        func nonImageContent(_ text: AttributedString) -> (scalars: [Unicode.Scalar], links: [(URL, [Unicode.Scalar])]) {
            var scalars: [Unicode.Scalar] = []
            var links: [(URL, [Unicode.Scalar])] = []
            for run in text.runs where run.imageURL == nil {
                let value = text[run.range].unicodeScalars
                scalars.append(contentsOf: value)
                if let link = run.link { links.append((link, Array(value))) }
            }
            return (scalars, links)
        }
        lazy var originalContent = nonImageContent(parsed)
        // Preserve emphasis delimiter flanking. Omitting images can join
        // previously separate text into a token, so check that stream too.
        lazy var imageToken: String = {
            var suffix = 0
            var token = ",citoimg0,"
            while source.contains(token) || parsed.unicodeScalars.contains(token.unicodeScalars) ||
                  originalContent.scalars.contains(token.unicodeScalars) {
                suffix += 1
                token = ",citoimg\(suffix),"
            }
            return token
        }()
        func imageSlice(_ group: ClosedRange<Int>, line: Substring, gap: Substring,
                        correction: Int, after: AttributedString.Runs.Run?) -> String? {
            guard let end = gap.lastIndex(where: { $0 == ")" || $0 == "]" }),
                  gap[gap.index(after: end)...].allSatisfy({
                      $0.isWhitespace || "*_~#".contains($0) ||
                          (after?.link != nil && "[<".contains($0)) ||
                          ((after?.inlinePresentationIntent ?? []).contains(.code) && $0 == "`")
                  }) else { return nil }
            let first = runs[group.lowerBound]
            let alt = first.markdownSourcePosition.map { $0.startColumn - 1 + correction } ?? line.utf8.count
            // Each image run needs at least one opener, even when several
            // identical empty images were coalesced into a single run.
            for start in gap[..<end].ranges(of: "![").reversed().dropFirst(group.count - 1) {
                guard line.utf8.distance(from: line.startIndex, to: start.upperBound) <= alt else { continue }
                let candidate = gap[start.lowerBound...end]
                // Complete inline images need no document reparse. A group
                // ending in one may still start with a reference image.
                if !candidate.hasSuffix("]"), candidate.startIndex == gap.startIndex,
                   candidate.endIndex == gap.endIndex, !hasLinks {
                    let expected = normalized[first.range.lowerBound..<runs[group.upperBound].range.upperBound].runs
                    if let check = try? AttributedString(markdown: String(candidate), options: fastOptions),
                       check.runs.elementsEqual(expected, by: { sameImage(check, $0, $1) }) {
                        return String(candidate)
                    }
                }
                // Only the full document resolves references and determines which
                // syntax belongs to a neighboring link. Retain source positions
                // so adjacent images with equal destinations stay distinct.
                var probe = source
                probe.replaceSubrange(candidate.startIndex..<candidate.endIndex, with: imageToken)
                let remaining = runs.indices.lazy.filter { !group.contains($0) && runs[$0].imageURL != nil }
                guard let check = try? AttributedString(markdown: probe, options: options),
                      check.runs.lazy.filter({ $0.imageURL != nil }).elementsEqual(remaining, by: {
                          sameImage(check, $0, runs[$1])
                      }) else { continue }
                var content = nonImageContent(check)
                guard content.links.elementsEqual(originalContent.links, by: ==),
                      let token = content.scalars.firstRange(of: imageToken.unicodeScalars) else { continue }
                content.scalars.removeSubrange(token)
                guard content.scalars == originalContent.scalars else { continue }
                return String(candidate)
            }
            return nil
        }
        // Keep whole source lines when the parser doesn't give us boundaries.
        var imageLines = IndexSet()
        var checkedImageGap: (range: Range<Int>, depth: Int, bounded: Bool)?
        var preceding: Boundary?
        var idx = 0
        while idx < runs.count {
            let intent = runs[idx].presentationIntent
            var endIdx = idx
            defer {
                for k in idx...endIdx {
                    if let position = positions[k] { preceding = (position.upperBound, k, intent) }
                }
                idx = endIdx + 1
            }
            guard runs[idx].imageURL != nil, !literalBlocks.contains(intent) else { continue }
            // Adjacent images share one source slice. A positioned space, like
            // any other non-image run, bounds two independent slices.
            while endIdx + 1 < runs.count, runs[endIdx + 1].imageURL != nil,
                  runs[endIdx + 1].presentationIntent == intent { endIdx += 1 }
            let group = idx...endIdx
            let hasEmptyAlt = group.contains { positions[$0] == nil }
            let depth = quoteDepth(intent)
            let before = idx > 0 ? runs[idx - 1] : nil
            let after = endIdx + 1 < runs.count ? runs[endIdx + 1] : nil
            let leftLine = before.flatMap { $0.presentationIntent == intent ? positions[idx - 1]?.upperBound : nil }
            let rightLine = after.flatMap { $0.presentationIntent == intent ? positions[endIdx + 1]?.lowerBound : nil }
            if let line = leftLine ?? rightLine, rightLine == nil || rightLine == line,
               group.allSatisfy({ k in
                   guard let position = positions[k] else { return true }
                   return position == line...line && (runs[k].markdownSourcePosition?.startLine == line || hardBreakColumns[line] != nil)
               }) {
                let bytes = lines[line - 1].utf8
                // Foundation columns are one-based UTF-8 byte columns, and
                // endColumn is inclusive. Only slice between proven neighbors.
                let correction = hardBreakColumns[line] ?? 0
                let lower = leftLine == line ? (before?.markdownSourcePosition?.endColumn ?? 0) + correction : 0
                let upper = rightLine == line ? (after?.markdownSourcePosition?.startColumn ?? 1) - 1 + correction : bytes.count
                let raw = lines[line - 1]
                if lower >= 0, lower < upper, upper <= bytes.count,
                   let start = String.Index(bytes.index(bytes.startIndex, offsetBy: lower), within: raw),
                   let end = String.Index(bytes.index(bytes.startIndex, offsetBy: upper), within: raw),
                   !hasEmptyAlt || (preservesImages(after: line, depth: depth) &&
                       (leftLine == line || preservesImages(after: line - 1, depth: depth))),
                   let slice = imageSlice(group, line: raw, gap: raw[start..<end], correction: correction,
                                          after: rightLine == line ? after : nil) {
                    literalRuns[idx] = slice
                    for k in group {
                        positions[k] = line...line
                        if k > idx { literalRuns[k] = "" }
                    }
                    continue
                }
            }
            for case let position? in positions[group] { imageLines.insert(integersIn: position) }
            if hasEmptyAlt {
                // A parser break excludes the positioned endpoint. Without a
                // break, a multiline image can still share either endpoint.
                let next = following[endIdx]
                let leftSep = preceding.map { $0.intent != intent || hasBreak(between: $0.index, and: idx) } ?? true
                let rightSep = next.map { $0.intent != intent || hasBreak(between: endIdx, and: $0.index) } ?? true
                let lower = preceding.map { $0.line - (leftSep ? 0 : 1) } ?? 0
                let upper = next.map { $0.line - (rightSep ? 1 : 0) } ?? lines.count
                let gap = lower..<max(lower, upper)
                if checkedImageGap?.range != gap || checkedImageGap?.depth != depth {
                    let candidates = gap.filter { lines[$0].contains("![") }
                    for line in candidates { imageLines.insert(line + 1) }
                    let bounded = !candidates.isEmpty && candidates.allSatisfy { line in
                        lines[line].contains("![]") && preservesImages(after: line + 1, depth: depth)
                    }
                    checkedImageGap = (gap, depth, bounded)
                }
                if checkedImageGap?.bounded != true { markUnbounded(intent) }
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
        func blank(_ line: Substring) -> Bool { line.allSatisfy { $0 == " " || $0 == "\t" } }
        func ruleMarker(_ content: Substring) -> Bool {
            guard let first = content.first, "-*_".contains(first) else { return false }
            var count = 0
            for c in content where c != " " && c != "\t" {
                guard c == first else { return false }
                count += 1
            }
            return count >= 3
        }
        struct Signature: Equatable {
            let block: Int
            let kind: PresentationIntent.Kind?
            let text: String
            let inline: InlinePresentationIntent
            let link, image: URL?
        }
        func signature(_ run: AttributedString.Runs.Run, block: Int, text: String) -> Signature {
            Signature(block: block, kind: run.presentationIntent?.components.first?.kind, text: text,
                      inline: run.inlinePresentationIntent ?? [], link: run.link, image: run.imageURL)
        }
        func signatures(of attr: AttributedString, throughBlock limit: Int, beforeFence: Bool = false) -> [Signature] {
            var result: [Signature] = []
            var previous: PresentationIntent?
            var ordinal = 0
            for run in attr.runs {
                let text = String(String.UnicodeScalarView(attr[run.range].unicodeScalars))
                if text.contains(fenceToken) {
                    // A URL in an elided definition can precede the actual autolink.
                    // An upper fence must not count runs beyond that candidate.
                    if beforeFence { break }
                    continue
                }
                if ordinal == 0 || previous != run.presentationIntent {
                    ordinal += 1
                    if ordinal > limit { break }
                    previous = run.presentationIntent
                }
                result.append(signature(run, block: ordinal, text: text))
            }
            return result
        }
        lazy var baseline = signatures(of: normalized, throughBlock: .max)
        // Foundation can fold an elided multiline title into one logical line
        // in a lazy continuation. A column outside the physical line is not a
        // safe place to compose otherwise independent document probes.
        lazy var canBatch = runs.allSatisfy { run in
            guard let position = run.markdownSourcePosition else { return true }
            return lines.indices.contains(position.endLine - 1) &&
                position.endColumn <= lines[position.endLine - 1].utf8.count
        }
        var blockRuns: [Range<Int>] = []
        var nextBlock = 0
        while nextBlock < runs.count {
            let intent = runs[nextBlock].presentationIntent
            let end = runs[(nextBlock + 1)...].firstIndex { $0.presentationIntent != intent } ?? runs.count
            blockRuns.append(nextBlock..<end)
            nextBlock = end
        }
        func afterQuotePrefix(_ line: Substring, depth: Int) -> Substring? {
            var tail = line
            for _ in 0..<depth {
                let indent = tail.prefix(while: { $0 == " " })
                guard indent.count <= 3, tail[indent.endIndex...].first == ">" else { return nil }
                tail = tail[indent.endIndex...].dropFirst()
                if tail.first == " " { tail = tail.dropFirst() }
            }
            return tail
        }
        func standaloneLine(_ line: Int, first: Int, end: Int, depth: Int) -> Bool {
            func separates(_ line: Substring, _ neighbor: AttributedString.Runs.Run?) -> Bool {
                if blank(line) { return true }
                guard let tail = afterQuotePrefix(line, depth: depth) else { return false }
                if blank(tail) { return true }
                // A dash line may also be a Setext underline at any quote depth.
                let marker = tail.drop { $0 == " " }
                return neighbor?.presentationIntent?.components.first?.kind == .thematicBreak &&
                    quoteDepth(neighbor?.presentationIntent) == depth && marker.first != "-" && ruleMarker(marker)
            }
            return (line == 1 || separates(lines[line - 2], first > 0 ? runs[first - 1] : nil)) &&
                   (line == lines.count || separates(lines[line], end < runs.count ? runs[end] : nil))
        }
        // Compose isolated paragraph boundaries at their original quote depth.
        // A missing, displaced, or interfering fence invalidates the batch.
        struct Fence: Hashable {
            let line, block, depth: Int
        }
        lazy var batchFences: Set<Fence> = {
            guard canBatch else { return [] }
            var fences: [Fence] = []
            for (index, block) in blockRuns.enumerated() {
                let first = block.lowerBound, end = block.upperBound
                let intent = runs[first].presentationIntent
                guard let components = intent?.components, components.first?.kind == .paragraph,
                      components.dropFirst().allSatisfy({ $0.kind == .blockQuote }),
                      !unboundedLiteralBlocks.contains(intent), let line = positions[first]?.lowerBound else { continue }
                let depth = components.count - 1
                guard afterQuotePrefix(lines[line - 1], depth: depth) != nil,
                      standaloneLine(line, first: first, end: end, depth: depth),
                      block.allSatisfy({ positions[$0] == line...line && runs[$0].imageURL == nil }),
                      lines[line - 1].contains("[") || runs[block].contains(where: { $0.link != nil }) else { continue }
                // A comment may merge with an adjacent HTML run. Leave only
                // that boundary to the individual Foundation probe.
                if runs[first].markdownSourcePosition == nil && line > 1,
                   first == 0 || runs[first - 1].inlinePresentationIntent?.contains(.blockHTML) != true {
                    let lower = Fence(line: line - 1, block: index, depth: depth)
                    if let last = fences.last, last.line >= lower.line {
                        guard last == lower else { return [] }
                    } else { fences.append(lower) }
                }
                if line < lines.count, end == runs.count || runs[end].inlinePresentationIntent?.contains(.blockHTML) != true {
                    guard line > (fences.last?.line ?? 0) else { return [] }
                    fences.append(Fence(line: line, block: index + 1, depth: depth))
                }
            }
            guard !fences.isEmpty else { return [] }
            var probe = String()
            var start = source.startIndex
            for fence in fences {
                let end = lines[fence.line - 1].endIndex
                probe += source[start..<end]
                probe += fenceInsertion(depth: fence.depth)
                start = end
            }
            probe += source[start...]
            guard let check = try? AttributedString(markdown: probe, options: fastOptions) else { return [] }
            var fenceIndex = 0
            var runIndex = 0
            var ordinal = 0
            var previous: PresentationIntent?
            for run in check.runs {
                let text = String(String.UnicodeScalarView(check[run.range].unicodeScalars))
                if run.inlinePresentationIntent?.contains(.blockHTML) == true && text.contains(fenceToken) {
                    // Foundation can coalesce consecutive HTML comments into
                    // one run, including an upper and a lower fence.
                    for marker in text.split(separator: "\n") {
                        guard marker == fenceToken, fenceIndex < fences.count,
                              fences[fenceIndex].block == ordinal else { return [] }
                        fenceIndex += 1
                    }
                    continue
                }
                if ordinal == 0 || previous != run.presentationIntent {
                    ordinal += 1
                    previous = run.presentationIntent
                }
                guard runIndex < baseline.count, signature(run, block: ordinal, text: text) == baseline[runIndex] else { return [] }
                runIndex += 1
            }
            guard fenceIndex == fences.count, runIndex == baseline.count else { return [] }
            return Set(fences)
        }()
        func plainScalars(_ attr: AttributedString) -> Int {
            attr.runs.reduce(0) { count, run in
                let inline = run.inlinePresentationIntent ?? []
                return inline.intersection([.code, .inlineHTML, .blockHTML]).isEmpty
                    ? count + attr[run.range].unicodeScalars.count : count
            }
        }
        lazy var originalScalars = plainScalars(parsed)
        func hasElidedLink(in span: Substring) -> Bool {
            func escaped(_ index: String.Index) -> Bool {
                !span[..<index].reversed().prefix { $0 == "\\" }.count.isMultiple(of: 2)
            }
            var probe = source
            for match in span.ranges(of: "[]").reversed() {
                let start = match.lowerBound
                if escaped(start) { continue }
                if start > span.startIndex, span[span.index(before: start)] == "!", !escaped(span.index(before: start)) { continue }
                probe.insert("\\", at: start)
            }
            guard probe.utf8.count > source.utf8.count,
                  let check = try? AttributedString(markdown: probe, options: fastOptions) else { return false }
            return plainScalars(check) > originalScalars
        }
        // Only a fully bounded block may release later lines to a positionless rule.
        var blockOpeningLine: [PresentationIntent?: Int] = [:]
        var literalBlockEndLine: [PresentationIntent?: Int] = [:]
        for (index, block) in blockRuns.enumerated() {
            let first = block.lowerBound, end = block.upperBound
            let intent = runs[first].presentationIntent
            let ordinal = index + 1
            let extent = positions[block].lazy.compactMap { $0 }
            guard !unboundedLiteralBlocks.contains(intent), let openLine = extent.first?.lowerBound,
                  let maxEnd = extent.map(\.upperBound).max() else { continue }
            blockOpeningLine[intent] = openLine
            let closeLine = maxEnd + (hasSetextUnderline(intent, openingLine: openLine, afterEndLine: maxEnd) ? 1 : 0)
            let span = source[lines[openLine - 1].startIndex..<lines[closeLine - 1].endIndex]
            switch intent?.components.first?.kind {
            case .paragraph, .header:
                if span.contains("[") || runs[first..<end].contains(where: { $0.link != nil || $0.imageURL != nil }) {
                    func preservesBlock(after line: Int) -> Bool {
                        let depth = quoteDepth(intent)
                        if openLine == closeLine,
                           batchFences.contains(Fence(line: line, block: line == closeLine ? ordinal : index, depth: depth)) { return true }
                        guard let check = fenceProbe(afterLine: line, quoteDepth: depth) else { return false }
                        return signatures(of: check, throughBlock: ordinal, beforeFence: line == closeLine)
                            .elementsEqual(baseline.prefix { $0.block <= ordinal })
                    }
                    guard closeLine == lines.count || preservesBlock(after: closeLine),
                          runs[first].markdownSourcePosition != nil || openLine == 1 || preservesBlock(after: openLine - 1) else {
                        markUnbounded(intent)
                        continue
                    }
                    if !literalBlocks.contains(intent), span.contains("[]"), hasElidedLink(in: span) { literalBlocks.insert(intent) }
                }
            default: break
            }
            if literalBlocks.contains(intent) { literalBlockEndLine[intent] = closeLine }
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
                return ruleMarker(content) ? content.startIndex : nil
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
            // A top-level marker at the first unclaimed nonblank line has
            // no intervening reference opener. Do not rescan a run of rules.
            if canBatch, containers.isEmpty, let next = (lastLine..<end).first(where: { !blank(lines[$0]) }) {
                let raw = lines[next]
                let indent = raw.prefix { $0 == " " }
                if indent.count <= 3, ruleMarker(raw[indent.endIndex...]) { return next }
            }
            let candidates = (lastLine..<end).compactMap { index in
                ruleStart(lines[index], containers).map { (index, $0) }
            }
            guard let first = candidates.first else { return nil }
            if candidates.count == 1, !lines[lastLine..<first.0].contains(where: { $0.contains("[") }) { return first.0 }
            // A marker inside an elided title is not a rule. Ask Foundation
            // with only the candidate marker removed, preserving its containers.
            for (index, start) in candidates {
                var probe = source
                probe.replaceSubrange(start..<lines[index].endIndex, with: fenceToken)
                if let check = try? AttributedString(markdown: probe, options: options), ruleCount(check) < totalRules { return index }
            }
            return nil
        }
        for (index, (run, next)) in zip(runs, following).enumerated() {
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
                let end = next.map { $0.line - 1 } ?? lines.count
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
        #if CITO_HEADLESS_ORACLE
        // Measure uncached AppKit work, excluding scheduling delays and snapshot IPC.
        let start = Companion.isHeadless && changed && item != nil ? clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) : nil
        defer {
            if let start { diagnostic("reader-show-ns \(clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start)") }
        }
        #endif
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
