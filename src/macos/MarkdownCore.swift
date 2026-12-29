import AppKit

// Rendering only. The caller owns view state and retains source for Copy.
enum MarkdownCore {
    struct Rendered {
        /// Copy and Details use the original bytes, not the display string.
        let rawSource: String
        let text: NSAttributedString
    }

    struct Document: Sendable {
        struct Segment: Sendable {
            enum Style: Sendable {
                case literal, lineBreak, prefix, plain
                case markdown(size: CGFloat, bold: Bool, code: Bool, italic: Bool, quote: Bool, strike: Bool, link: URL?)
            }
            let value: String
            let style: Style
        }
        let rawSource: String
        let segments: [Segment]
        var string: String { segments.map(\.value).joined() }
    }

    static func render(_ source: String, truncated: Bool = false) -> Rendered {
        render(parse(source, truncated: truncated))
    }

    static func render(_ document: Document) -> Rendered {
        let base = NSFont.systemFont(ofSize: CitoTokens.readerSize)
        let text = NSMutableAttributedString(string: "")
        for segment in document.segments {
            let attributes: [NSAttributedString.Key: Any]
            switch segment.style {
            case .literal: attributes = [.font: base, .foregroundColor: NSColor.labelColor]
            case .lineBreak: attributes = [.font: base]
            case .prefix: attributes = [.font: base, .foregroundColor: CitoTokens.secondaryInk]
            case .plain: attributes = [:]
            case .markdown(let size, let bold, let code, let italic, let quote, let strike, let link):
                let weight: NSFont.Weight = bold ? .bold : .regular
                let font = code ? NSFont.monospacedSystemFont(ofSize: size - 1, weight: weight) : NSFont.systemFont(ofSize: size, weight: weight)
                var styled: [NSAttributedString.Key: Any] = [
                    .font: italic ? NSFontManager.shared.convert(font, toHaveTrait: .italicFontMask) : font,
                    .foregroundColor: quote ? CitoTokens.secondaryInk : NSColor.labelColor
                ]
                if code { styled[.backgroundColor] = NSColor.labelColor.withAppearanceAlpha(0.07) }
                if strike { styled[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
                if let link { styled[.link] = link }
                attributes = styled
            }
            text.append(NSAttributedString(string: segment.value, attributes: attributes))
        }
        return .init(rawSource: document.rawSource, text: text)
    }

    static func parseOffMain(_ source: String, truncated: Bool = false) async -> Document? {
        let task = Task.detached(priority: .userInitiated) { () -> Document? in
            guard !Task.isCancelled else { return nil }
            dispatchPrecondition(condition: .notOnQueue(.main))
            return parse(source, truncated: truncated)
        }
        return await withTaskCancellationHandler { await task.value } onCancel: { task.cancel() }
    }

    // Foundation's code-block extent can include the first line outside a
    // container, and at EOF includes a fence-looking line that was really code.
    // Consume only container prefixes; Foundation still parses the document.
    private struct FenceLine {
        private var bytes: Substring.UTF8View.SubSequence
        private(set) var column = 0

        init(_ line: Substring) { bytes = line.utf8[...] }

        var first: UInt8? { bytes.first }

        mutating func indent(upTo limit: Int) {
            while column < limit {
                switch first {
                case 32: column += 1; bytes = bytes.dropFirst()
                case 9:
                    column += 1
                    if column.isMultiple(of: 4) { bytes = bytes.dropFirst() }
                default: return
                }
            }
        }

        mutating func consume() { bytes = bytes.dropFirst(); column += 1 }

        mutating func quote() -> Bool {
            indent(upTo: column + 3)
            guard first == 62 else { return false }
            consume()
            indent(upTo: column + 1)
            return true
        }

        mutating func openListItem(ordered: Bool) -> Int? {
            let start = column
            indent(upTo: column + 3)
            if ordered {
                let digits = bytes.prefix { (48...57).contains($0) }.count
                guard (1...9).contains(digits) else { return nil }
                bytes = bytes.dropFirst(digits)
                column += digits
                guard first == 46 || first == 41 else { return nil }
            } else {
                guard first == 45 || first == 43 || first == 42 else { return nil }
            }
            consume()
            let markerEnd = column
            var padded = self
            padded.indent(upTo: column + 5)
            guard padded.column > markerEnd else { return nil }
            if padded.column < markerEnd + 5 { self = padded }
            else { indent(upTo: column + 1) }
            return column - start
        }

        var fence: (marker: UInt8, count: Int, whitespaceTail: Bool)? {
            guard let marker = first, marker == 96 || marker == 126 else { return nil }
            let run = bytes.prefix { $0 == marker }
            guard run.count >= 3 else { return nil }
            return (marker, run.count, bytes[run.endIndex...].allSatisfy { $0 == 32 || $0 == 9 })
        }
    }

    // Foundation flattens blocks and replaces soft breaks with spaces. Rebuild
    // their boundaries from the parser's intents, importing no HTML or attachments.
    static func messageBody(_ source: String, excerpt: Bool = false, truncated: Bool = false) -> NSAttributedString {
        render(parse(source, excerpt: excerpt, truncated: truncated)).text
    }

    static func parse(_ source: String, excerpt: Bool = false, truncated: Bool = false) -> Document {
        func literal() -> Document { .init(rawSource: source, segments: [.init(value: source, style: .literal)]) }
        let options = AttributedString.MarkdownParsingOptions(allowsExtendedAttributes: false, interpretedSyntax: .full,
            failurePolicy: .throwError, appliesSourcePositionAttributes: true)
        guard !truncated, !source.utf8.contains(0), let parsed = try? AttributedString(markdown: source, options: options),
              parsed.runs.contains(where: { run in
                  let components = run.presentationIntent?.components
                  return components?.count != 1 || components?.first?.kind != .paragraph || run.link != nil ||
                      run.imageURL != nil || !(run.inlinePresentationIntent ?? []).subtracting(.softBreak).isEmpty
              }) else { return literal() }
        let lines = source.split(omittingEmptySubsequences: false) { $0 == "\n" || $0 == "\r" || $0 == "\r\n" }
        var result: [Document.Segment] = []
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
        // Foundation can fold an elided multiline title into one logical line.
        // Probe that block individually, including any shared fence at the
        // suspect endpoint, without disqualifying unrelated blocks.
        var invalidBlocks = Set<PresentationIntent?>()
        var invalidLines = Set<Int>()
        for (run, extent) in zip(runs, positions) {
            guard let position = run.markdownSourcePosition else { continue }
            if !lines.indices.contains(position.endLine - 1) || position.endColumn > lines[position.endLine - 1].utf8.count {
                invalidBlocks.insert(run.presentationIntent)
                invalidLines.insert(position.endLine)
                if let extent { invalidLines.insert(extent.upperBound) }
            }
        }
        struct Fence: Hashable {
            let line, block, depth: Int
        }
        func verifies(_ fences: ArraySlice<Fence>) -> Bool {
            var probe = String()
            var start = source.startIndex
            for fence in fences {
                let end = lines[fence.line - 1].endIndex
                probe += source[start..<end]
                probe += fenceInsertion(depth: fence.depth)
                start = end
            }
            probe += source[start...]
            guard let check = try? AttributedString(markdown: probe, options: fastOptions) else { return false }
            var fenceIndex = fences.startIndex
            var runIndex = 0
            var ordinal = 0
            var previous: PresentationIntent?
            for run in check.runs {
                var text = String(String.UnicodeScalarView(check[run.range].unicodeScalars))
                if run.inlinePresentationIntent?.contains(.blockHTML) == true && text.contains(fenceToken) {
                    // Foundation coalesces adjacent HTML blocks. Strip only whole
                    // marker lines, retaining every original LF (even blank lines).
                    guard text.last == "\n" else { return false }
                    var original = ""
                    for line in text.dropLast().split(separator: "\n", omittingEmptySubsequences: false) {
                        if line == fenceToken {
                            guard fenceIndex < fences.endIndex, fences[fenceIndex].block == ordinal else { return false }
                            fenceIndex += 1
                        } else {
                            original += line
                            original += "\n"
                        }
                    }
                    if original.isEmpty { continue }
                    text = original
                }
                if ordinal == 0 || previous != run.presentationIntent {
                    ordinal += 1
                    previous = run.presentationIntent
                }
                guard runIndex < baseline.count, signature(run, block: ordinal, text: text) == baseline[runIndex] else { return false }
                runIndex += 1
            }
            return fenceIndex == fences.endIndex && runIndex == baseline.count
        }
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
        struct BlockCheck {
            let intent: PresentationIntent
            let ordinal, closeLine: Int
            let span: Substring
            let upper, lower: Fence?
        }
        var checks: [BlockCheck] = []
        var ordinal = 0
        var first = 0
        while first < runs.count {
            let intent = runs[first].presentationIntent
            let end = runs[(first + 1)...].firstIndex { $0.presentationIntent != intent } ?? runs.count
            defer { first = end }
            ordinal += 1
            let extent = positions[first..<end].lazy.compactMap { $0 }
            guard !unboundedLiteralBlocks.contains(intent), let openLine = extent.first?.lowerBound,
                  let maxEnd = extent.map(\.upperBound).max() else { continue }
            blockOpeningLine[intent] = openLine
            let closeLine = maxEnd + (hasSetextUnderline(intent, openingLine: openLine, afterEndLine: maxEnd) ? 1 : 0)
            if let intent {
                switch intent.components.first?.kind {
                case .paragraph, .header:
                    let span = source[lines[openLine - 1].startIndex..<lines[closeLine - 1].endIndex]
                    if span.contains("[") || runs[first..<end].contains(where: { $0.link != nil || $0.imageURL != nil }) {
                        let depth = quoteDepth(intent)
                        let upper = closeLine < lines.count ? Fence(line: closeLine, block: ordinal, depth: depth) : nil
                        let lower = runs[first].markdownSourcePosition == nil && openLine > 1
                            ? Fence(line: openLine - 1, block: ordinal - 1, depth: depth) : nil
                        checks.append(BlockCheck(intent: intent, ordinal: ordinal, closeLine: closeLine, span: span,
                                                 upper: upper, lower: lower))
                        continue
                    }
                default: break
                }
            }
            if literalBlocks.contains(intent) { literalBlockEndLine[intent] = closeLine }
        }
        lazy var provenBatchFences: Set<Fence> = {
            // Physical line order, excluding uncertain or conflicting placements.
            var candidates = [Set<Fence>](repeating: [], count: lines.count)
            for block in checks where !invalidBlocks.contains(block.intent) &&
                block.intent.components.dropFirst().allSatisfy({ $0.kind == .blockQuote }) {
                if let upper = block.upper, !invalidLines.contains(upper.line) { candidates[upper.line].insert(upper) }
                if let lower = block.lower, !invalidLines.contains(lower.line) { candidates[lower.line].insert(lower) }
            }
            let fences = candidates.compactMap { $0.count == 1 ? $0.first : nil }
            let maxProbes = 32
            var probes = 0
            var proven = Set<Fence>()
            func certify(_ batch: ArraySlice<Fence>) {
                guard !batch.isEmpty, probes < maxProbes else { return }
                probes += 1
                if verifies(batch) {
                    proven.formUnion(batch)
                } else if batch.count > 1 && probes < maxProbes {
                    let mid = batch.startIndex + batch.count / 2
                    certify(batch[..<mid])
                    certify(batch[mid...])
                }
            }
            certify(fences[...])
            return proven
        }()
        for block in checks {
            func preservesBlock(_ fence: Fence?) -> Bool {
                guard let fence, invalidBlocks.contains(block.intent) || !provenBatchFences.contains(fence) else { return true }
                guard let check = fenceProbe(afterLine: fence.line, quoteDepth: fence.depth) else { return false }
                return signatures(of: check, throughBlock: block.ordinal, beforeFence: fence.line == block.closeLine)
                    .elementsEqual(baseline.prefix { $0.block <= block.ordinal })
            }
            guard preservesBlock(block.upper), preservesBlock(block.lower) else {
                markUnbounded(block.intent)
                continue
            }
            if !literalBlocks.contains(block.intent), block.span.contains("[]"), hasElidedLink(in: block.span) {
                literalBlocks.insert(block.intent)
            }
            if literalBlocks.contains(block.intent) { literalBlockEndLine[block.intent] = block.closeLine }
        }
        func appendLiteral(_ value: String) {
            result.append(.init(value: value, style: .literal))
        }
        let lineBreak = Document.Segment(value: "\n", style: .lineBreak)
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
        var listPrefixes: [Int: (line: Int, width: Int)] = [:]
        func fenceContent(_ line: Int, in intent: PresentationIntent, recordOpeners: Bool) -> FenceLine? {
            let containers = Array(intent.components.dropFirst().reversed())
            var cursor = FenceLine(lines[line - 1])
            for (index, container) in containers.enumerated() {
                switch container.kind {
                case .blockQuote:
                    guard cursor.quote() else { return nil }
                case .orderedList, .unorderedList:
                    guard index + 1 < containers.count else { return nil }
                    let item = containers[index + 1].identity
                    let prefix = listPrefixes[item]
                    if (recordOpeners && prefix == nil) || prefix?.line == line {
                        guard let width = cursor.openListItem(ordered: container.kind == .orderedList) else { return nil }
                        listPrefixes[item] = (line, width)
                    } else if let prefix {
                        let end = cursor.column + prefix.width
                        cursor.indent(upTo: end)
                        guard cursor.column == end else { return nil }
                    } else { return nil }
                case .listItem: break
                default: return nil
                }
            }
            return cursor
        }
        func recordListItems(_ intent: PresentationIntent?, at line: Int? = nil) {
            if let line, let intent,
               intent.components.contains(where: { if case .listItem = $0.kind { return true }; return false }) {
                _ = fenceContent(line, in: intent, recordOpeners: true)
            }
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
            if containers.isEmpty, !invalidLines.contains(lastLine),
               let next = (lastLine..<end).first(where: { !blank(lines[$0]) }), !invalidLines.contains(next + 1) {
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
                    recordListItems(intent, at: blockOpeningLine[intent])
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
                    recordListItems(intent, at: lastLine)
                }
                previous = nil
                continue
            }
            if let position {
                let start = position.lowerBound
                let end = position.upperBound
                if previous != intent { recordListItems(intent, at: start) }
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
            var size = CitoTokens.readerSize
            var bold = inline.contains(.stronglyEmphasized)
            var code = inline.contains(.code)
            switch block.kind {
            case .header(let level):
                size = level == 1 ? CitoTokens.readerHeadingSize : level == 2 ? CitoTokens.questionSize : CitoTokens.primaryTextSize
                bold = true
            case .codeBlock:
                code = true
                // Require a physical closer in the same containers, at most
                // three columns past their prefix. A real closer is not part
                // of the code run; Foundation emits one LF per interior line.
                guard let position else { continue }
                let opening = position.lowerBound
                let closing = position.upperBound
                if var start = fenceContent(opening, in: intent, recordOpeners: false) {
                    start.indent(upTo: start.column + 3)
                    if let fence = start.fence {
                        var end = fenceContent(closing, in: intent, recordOpeners: false)
                        if let column = end?.column { end?.indent(upTo: column + 3) }
                        guard closing > opening, let closer = end?.fence, closer.marker == fence.marker,
                              closer.count >= fence.count, closer.whitespaceTail,
                              value.utf8.count(where: { $0 == 10 }) == closing - opening - 1 else {
                            advance(to: closing + 1)
                            previous = nil
                            continue
                        }
                    }
                } else {
                    advance(to: closing + 1)
                    previous = nil
                    continue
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
                    result.append(.init(value: prefix, style: .prefix))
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
                result.append(.init(value: value, style: .plain))
                continue
            }
            if literalRun != nil || inline.contains(.inlineHTML) {
                appendLiteral(value)
                continue
            }
            let link = run.link.flatMap { url -> URL? in
                guard let scheme = url.scheme?.lowercased(), ["http", "https"].contains(scheme), url.host?.isEmpty == false else { return nil }
                return url
            }
            result.append(.init(value: value, style: .markdown(size: size, bold: bold, code: code,
                italic: inline.contains(.emphasized), quote: quoted, strike: inline.contains(.strikethrough), link: link)))
        }
        advance(to: lines.count + 1)
        return result.contains { !$0.value.isEmpty } ? .init(rawSource: source, segments: result) : literal()
    }
}

struct ActivityExcerpt {
    private static let cache: NSCache<NSData, NSString> = {
        let cache = NSCache<NSData, NSString>()
        cache.countLimit = 320
        cache.totalCostLimit = 2 * 1024 * 1024
        return cache
    }()

    mutating func display(_ source: String) -> String { Self.excerpt(source) }

    private static func excerpt(_ source: String) -> String {
        let key = Data(source.utf8) as NSData
        if let cached = cache.object(forKey: key) { return cached as String }
        let rendered = MarkdownCore.parse(source, excerpt: true).string
        let text = String(rendered.singleLineActivityText.prefix(256))
        cache.setObject(text as NSString, forKey: key, cost: key.length + text.utf8.count)
        return text
    }

    static func prefill(_ rows: [ActivityItem]) -> Task<Void, Never> {
        let sources = rows.map(\.message)
        return Task.detached(priority: .utility) {
            for source in sources {
                guard !Task.isCancelled else { return }
                _ = excerpt(source)
            }
        }
    }
}

extension ActivityItem {
    var readerSender: String {
        if sent_by_me == true { return "You" }
        let user = from_user.singleLineActivityText
        let title = [display_from_title, from_title].compactMap { $0?.singleLineActivityText }
            .first { !$0.isEmpty && $0 != "You" }
        let name = [title ?? "", user.isEmpty ? "" : "@\(user)"].filter { !$0.isEmpty }.joined(separator: " · ")
        return name.isEmpty ? (from_harness == nil ? "CLI" : "Unknown sender") : name
    }

    var readerDestination: String {
        if for_me == true { return "You" }
        let title = target_title.singleLineActivityText
        guard target_harness == "human" else { return title.isEmpty || title == "You" ? "Agent" : title }
        let address = target_display_address?.singleLineActivityText ?? ""
        let scoped = target_scoped_id?.trimmedWhitespace ?? ""
        if !address.isEmpty, address != scoped, address.hasPrefix("@") || address.contains(":@") {
            return address
        }
        return !title.isEmpty && title != "You" && title != address && title != scoped ? title : "Human"
    }

    private var recipientAlias: String { target_display_address?.singleLineActivityText ?? "" }
    private var projectedRecipientID: String? {
        guard let id = target_scoped_id?.singleLineActivityText, !id.isEmpty else { return nil }
        return id
    }

    func fullRecipient(disambiguating collisions: Set<String> = []) -> String {
        let title = readerDestination
        let alias = recipientAlias
        let id = projectedRecipientID
        let address = alias.isEmpty ? id : alias
        let description = address.flatMap { $0 == title ? nil : "\(title) · \($0)" } ?? title
        if collisions.contains(alias), let id, id != title, id != address {
            return "\(description) · \(id)"
        }
        return description
    }

    // Only a shared alias for distinct IDs needs disambiguation, not repeated messages.
    static func recipientAliasCollisions(in rows: [ActivityItem]) -> Set<String> {
        let aliases = Dictionary(grouping: rows, by: \.recipientAlias)
        return Set(aliases.compactMap { alias, group in
            !alias.isEmpty && Set(group.compactMap(\.projectedRecipientID)).count > 1 ? alias : nil
        })
    }

    var senderAddress: String? {
        [from_scoped_id, from_display_address].compactMap { $0 }.first { !$0.trimmedWhitespace.isEmpty }
    }

    var activitySenderIconID: String? { from_harness == "human" ? nil : from_harness }

    static func recipientDiscriminators(in rows: [ActivityItem]) -> [ActivityRowID: String] {
        let sent = rows.filter { $0.sent_by_me == true }
        var result: [ActivityRowID: String] = [:]
        for group in Dictionary(grouping: sent, by: \.readerDestination).values {
            let destinations = Dictionary(grouping: group, by: \.recipientIdentity).compactMapValues(\.first)
            guard destinations.count > 1 else { continue }
            func distinct(_ labels: [OpaqueString: String]) -> Bool {
                labels.values.allSatisfy { !$0.isEmpty && $0.count <= 8 } && Set(labels.values).count == labels.count
            }
            var labels = destinations.mapValues(\.shortRecipientAddress)
            if !distinct(labels) { labels = destinations.mapValues { $0.target_harness.singleLineActivityText } }
            if !distinct(labels) {
                // Start at the first differing character, not the shared Hub/owner prefix.
                let ids = destinations.keys.sorted { $0.wrappedValue.utf8.lexicographicallyPrecedes($1.wrappedValue.utf8) }
                let shared = ids[0].wrappedValue.commonPrefix(with: ids[ids.count - 1].wrappedValue).count
                labels = destinations.mapValues { "…" + $0.recipientIdentity.wrappedValue.dropFirst(shared).prefix(6) }
                // Multiple clusters may differ at widely separated positions. Keep
                // the short cues distinct and independent of message order.
                if !distinct(labels) {
                    for (index, id) in ids.enumerated() { labels[id] = "#\(index + 1)" }
                }
            }
            for row in group { result[.init(row)] = labels[row.recipientIdentity] }
        }
        return result
    }

    private var recipientIdentity: OpaqueString {
        .init(wrappedValue: target_scoped_id ?? "\(hub):\(listener_id)")
    }

    private var shortRecipientAddress: String {
        let display = target_display_address?.singleLineActivityText ?? ""
        if display.hasPrefix("@") { return display }
        if let index = display.lastIndex(of: "#"), display.distance(from: index, to: display.endIndex) > 1 {
            return String(display[index...])
        }
        return "#\(recipientIdentity.wrappedValue.singleLineActivityText.suffix(8))"
    }

    var deliveryReceiptLabel: String? {
        switch delivery_hint {
        case "live_stream": "Accepted · live stream"
        case "push_queued": "Accepted · wake queued"
        case "inbox_only": "Accepted · stored in inbox"
        default: nil
        }
    }

    var activityHeldReason: String? {
        guard let reason = held_reason, !reason.isEmpty else { return nil }
        return ["stale_generation":"App reloaded", "driver_unavailable":"App unavailable",
                "session_switched":"Conversation changed", "unlistened":"Listening paused",
                "unlistened_before_dispatch":"Listening paused", "fenced_before_dispatch":"Connection changed",
                "sender_ack_timeout":"Awaiting acknowledgment", "card_oversize":"Message too large",
                "authority_mismatch":"Sender account changed"][reason] ?? "Delivery delayed"
    }
}
