import AppKit

// Rendering only. The caller owns view state and retains source for Copy.
enum MarkdownCore {
    static func actionableLink(_ url: URL) -> URL? {
        guard let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http",
              let host = url.host, !host.isEmpty, !host.contains("@"), url.user == nil, url.password == nil else { return nil }
        return url
    }

    struct Rendered {
        /// Copy and Details use the original bytes, not the display string.
        let rawSource: String
        let text: NSAttributedString

        // Only a truncated Activity DTO carries a generated final scalar. A
        // preceding literal ellipsis (or part of a grapheme) belongs to the body.
        func expandedPrefix(in original: String, truncated: Bool) -> String? {
            guard truncated, rawSource.unicodeScalars.last == "…" else { return nil }
            let prefix = String(rawSource.unicodeScalars.dropLast())
            guard !prefix.isEmpty, original.utf8.starts(with: prefix.utf8) else { return nil }
            return prefix
        }
    }

    struct Document: Sendable {
        struct Segment: Sendable {
            enum Style: Sendable {
                case literal, lineBreak, prefix, plain
                case markdown(size: CGFloat, bold: Bool, code: Bool, italic: Bool, quote: Bool, strike: Bool, link: URL?)
            }
            let value: String
            let style: Style
            var sourceStart: String.Index? = nil
        }
        let rawSource: String
        let segments: [Segment]
        var string: String { segments.map(\.value).joined() }

        // The preview is literal, so its offsets are source offsets. Match
        // within that prefix only, starting each run at Foundation's source
        // coordinate (a URL or markup can repeat the selected label). Track
        // both sides in UTF-16, snapping partial clusters outwards on selection.
        func selections(_ ranges: [NSRange], from prefix: String, in display: String) -> [NSRange] {
            let raw = rawSource as NSString
            let limit = prefix.utf16.count
            let visible = display as NSString
            var cursor = 0, output = 0
            var spans: [(source: NSRange, display: NSRange)] = []
            for (index, segment) in segments.enumerated() {
                if let start = segment.sourceStart { cursor = max(cursor, start.utf16Offset(in: rawSource)) }
                guard cursor < limit else { break }
                // Renumbering 9., 1. as 9., 10. can widen a prefix. Never
                // consume even one character belonging to the next run.
                let next = index + 1 < segments.count ? segments[index + 1].sourceStart : nil
                let boundary = min(limit, next?.utf16Offset(in: rawSource) ?? limit)
                for character in segment.value {
                    guard cursor < limit else { break }
                    guard cursor < boundary else { output += character.utf16.count; continue }
                    let range = NSRange(location: output, length: character.utf16.count)
                    output = NSMaxRange(range)
                    let available = NSRange(location: cursor, length: boundary - cursor)
                    let match: NSRange
                    switch segment.style {
                    case .prefix: match = raw.rangeOfComposedCharacterSequence(at: cursor)
                    case .lineBreak: match = raw.rangeOfCharacter(from: .newlines, range: available)
                    default: match = raw.range(of: String(character), options: .literal, range: available)
                    }
                    // Decoded entities, rules and clusters cut by the producer
                    // may have no exact counterpart in the literal prefix.
                    var matchedSource = match
                    if match.location == NSNotFound, raw.character(at: cursor) == 38 { // &
                        matchedSource = raw.range(of: #"&(?:#[0-9]{1,7}|#[xX][0-9A-Fa-f]{1,6}|[A-Za-z][A-Za-z0-9]{1,31});"#,
                                                  options: [.regularExpression, .anchored], range: available)
                    }
                    let source = raw.rangeOfComposedCharacterSequences(for: matchedSource.location == NSNotFound
                        ? NSRange(location: cursor, length: 1) : matchedSource)
                    spans.append((source, visible.rangeOfComposedCharacterSequences(for: range)))
                    cursor = NSMaxRange(source)
                }
            }
            var result: [NSRange] = []
            for range in ranges {
                let start = spans.first { min(limit, NSMaxRange($0.source)) > range.location }?.display.location ?? output
                let end = spans.last { $0.source.location < NSMaxRange(range) }.map { NSMaxRange($0.display) } ?? start
                let selection = NSRange(location: start, length: range.length == 0 ? 0 : max(0, end - start))
                if let last = result.last, NSMaxRange(last) > start || last.location == start {
                    result[result.count - 1] = NSUnionRange(last, selection)
                } else { result.append(selection) }
            }
            return result
        }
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

    static func parseOffMain(_ source: String) async -> Document? {
        let task = Task.detached(priority: .userInitiated) { () -> Document? in
            guard !Task.isCancelled else { return nil }
            dispatchPrecondition(condition: .notOnQueue(.main))
            return parse(source)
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
                          lines.indices.contains(line - 1), lines[line - 1].contains(urlText),
                          // A presumed bare URL may instead be a multiline label.
                          line <= physicalLine + 1 || !lines[line - 2].contains("[") else {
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
        // Foundation elides empty link labels and gives empty image placeholders
        // no coordinates. Name all such labels in ONE auxiliary parse. Only labels
        // returned by the parser (not lookalikes in titles, HTML or code) count.
        var emptyImages: [(url: URL, start: String.Index, line: Int)?] = []
        var emptyLinks = IndexSet()
        if source.contains("[]") {
            var tag = "citoEmpty"
            while source.contains(tag) || parsed.unicodeScalars.contains(tag.unicodeScalars) { tag += tag }
            var probe = ""
            var cursor = source.startIndex
            var labels: [String: (index: String.Index, line: Int)] = [:]
            for (index, line) in lines.enumerated() {
                for pair in line.ranges(of: "[]") {
                    let name = tag + String(labels.count)
                    labels[name] = (pair.lowerBound, index + 1)
                    probe += source[cursor..<pair.lowerBound] + "[\(name)]"
                    cursor = pair.upperBound
                }
            }
            probe += source[cursor...]
            if let check = try? AttributedString(markdown: probe, options: options) {
                for run in check.runs {
                    let value = String(String.UnicodeScalarView(check[run.range].unicodeScalars))
                    if let image = run.imageURL {
                        if let label = labels[value], label.index > source.startIndex {
                            emptyImages.append((image, source.index(before: label.index), label.line))
                        } else if run.markdownSourcePosition == nil {
                            emptyImages.append(contentsOf: repeatElement(nil, count: value.unicodeScalars.count))
                        }
                    } else if let label = labels[value],
                              (run.inlinePresentationIntent ?? []).intersection([.code, .inlineHTML, .blockHTML]).isEmpty {
                        emptyLinks.insert(label.line)
                    }
                }
            }
        }
        // Identical adjacent placeholders can coalesce into a single run.
        var imageStarts = [Int: String.Index]()
        var emptyIndex = 0
        for (index, run) in runs.enumerated() where run.imageURL != nil && run.markdownSourcePosition == nil {
            let end = emptyIndex + parsed[run.range].unicodeScalars.count
            defer { emptyIndex = end }
            guard end <= emptyImages.count, let image = emptyImages[emptyIndex],
                  emptyImages[emptyIndex..<end].allSatisfy({ $0?.url == run.imageURL && $0?.line == image.line }) else {
                markUnbounded(run.presentationIntent)
                continue
            }
            imageStarts[index] = image.start
            positions[index] = image.line...image.line
        }
        var following = [Int](repeating: lines.count + 1, count: runs.count)
        var nextLine = lines.count + 1
        for index in positions.indices.reversed() {
            following[index] = nextLine
            if let p = positions[index] { nextLine = p.lowerBound }
        }
        // The image label starts immediately after ![. Use the actual source
        // column, or the named placeholder above, never a title's nested ![.
        func imageSlice(_ group: ClosedRange<Int>, line: Substring, gap: Substring,
                        correction: Int, after: AttributedString.Runs.Run?) -> String? {
            guard let end = gap.lastIndex(where: { $0 == ")" || $0 == "]" }),
                  gap[gap.index(after: end)...].allSatisfy({
                      $0.isWhitespace || "*_~#".contains($0) ||
                          (after?.link != nil && "[<".contains($0)) ||
                          ((after?.inlinePresentationIntent ?? []).contains(.code) && $0 == "`")
                  }) else { return nil }
            let first = runs[group.lowerBound]
            let alt = first.markdownSourcePosition.map { $0.startColumn - 1 + correction }
            guard let start = gap[..<end].ranges(of: "![").first(where: { opener in
                if let alt { return line.utf8.distance(from: line.startIndex, to: opener.upperBound) == alt }
                return imageStarts[group.lowerBound] == opener.lowerBound
            }) else { return nil }
            return String(gap[start.lowerBound...end])
        }
        // Keep whole source lines when the parser doesn't give us boundaries.
        var imageLines = IndexSet()
        var idx = 0
        while idx < runs.count {
            let intent = runs[idx].presentationIntent
            var endIdx = idx
            defer { idx = endIdx + 1 }
            guard runs[idx].imageURL != nil, !literalBlocks.contains(intent) else { continue }
            // Adjacent images share one source slice. A positioned space, like
            // any other non-image run, bounds two independent slices.
            while endIdx + 1 < runs.count, runs[endIdx + 1].imageURL != nil,
                  runs[endIdx + 1].presentationIntent == intent { endIdx += 1 }
            let group = idx...endIdx
            let before = idx > 0 ? runs[idx - 1] : nil
            let after = endIdx + 1 < runs.count ? runs[endIdx + 1] : nil
            let leftLine = before.flatMap { $0.presentationIntent == intent ? positions[idx - 1]?.upperBound : nil }
            let rightLine = after.flatMap { $0.presentationIntent == intent ? positions[endIdx + 1]?.lowerBound : nil }
            if let line = leftLine ?? rightLine, rightLine == nil || rightLine == line,
               group.allSatisfy({ k in
                   guard let position = positions[k] else { return true }
                   return position == line...line && (imageStarts[k] != nil || runs[k].markdownSourcePosition?.startLine == line || hardBreakColumns[line] != nil)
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
        // A title may span more physical lines than the source positions claim.
        // Split all uncertain boundaries together, then compare only the block
        // at each inserted line. A failed split cannot poison the next block or
        // force a document reparse for each list item, link, or malformed title.
        var checks = [Int: Range<Int>]()
        var splitBefore = IndexSet()
        // Only a fully bounded block may release later lines to a positionless rule.
        var blockOpeningLine: [PresentationIntent?: Int] = [:]
        var literalBlockEndLine: [PresentationIntent?: Int] = [:]
        var first = 0
        while first < runs.count {
            let intent = runs[first].presentationIntent
            let end = runs[(first + 1)...].firstIndex { $0.presentationIntent != intent } ?? runs.count
            defer { first = end }
            let extent = positions[first..<end].lazy.compactMap { $0 }
            guard !unboundedLiteralBlocks.contains(intent), let openLine = extent.first?.lowerBound,
                  let maxEnd = extent.map(\.upperBound).max() else { continue }
            blockOpeningLine[intent] = openLine
            let closeLine = maxEnd + (hasSetextUnderline(intent, openingLine: openLine, afterEndLine: maxEnd) ? 1 : 0)
            if let intent {
                switch intent.components.first?.kind {
                case .paragraph, .header:
                    if emptyLinks.intersects(integersIn: openLine...closeLine) { literalBlocks.insert(intent) }
                    let provisional = runs[first].markdownSourcePosition == nil && runs[first].link != nil
                    let gap = closeLine < lines.count && !blank(lines[closeLine]) && following[end - 1] > closeLine + 1
                    if provisional || (gap && (lines[openLine - 1..<closeLine].contains { $0.contains("[") } ||
                        runs[first..<end].contains { $0.link != nil || $0.imageURL != nil })) {
                        // Isolate the next block from a preceding broken title;
                        // otherwise its tail can swallow a non-1 list opener.
                        if openLine > 1 { splitBefore.insert(openLine - 1) }
                        checks[closeLine] = first..<end
                    }
                default: break
                }
            }
            if literalBlocks.contains(intent) { literalBlockEndLine[intent] = closeLine }
        }
        if !checks.isEmpty {
            var probe = ""
            var pending = [Int: Range<Int>]()
            var addedLines = 0
            // Normalize breaks only in the probe so CR + inserted LF cannot
            // coalesce into a single line and shift later coordinates.
            for (line, raw) in lines.enumerated() {
                if line > 0 { probe += "\n" }
                if splitBefore.contains(line) { probe += "\n"; addedLines += 1 }
                probe += raw
                guard let block = checks[line + 1] else { continue }
                pending[line + 3 + addedLines] = block
                probe += "\n\n<!--boundary-->\n"
                addedLines += 3
            }
            if let check = try? AttributedString(markdown: probe, options: options) {
                let observed = Array(check.runs)
                var blockStart = 0
                for index in observed.indices {
                    let run = observed[index]
                    guard index > 0, observed[index - 1].presentationIntent != run.presentationIntent else { continue }
                    defer { blockStart = index }
                    guard run.inlinePresentationIntent?.contains(.blockHTML) == true,
                          let line = run.markdownSourcePosition?.startLine, let block = pending[line],
                          observed[blockStart..<index].elementsEqual(runs[block], by: { a, b in
                              a.presentationIntent?.components.first?.kind == b.presentationIntent?.components.first?.kind &&
                              a.inlinePresentationIntent == b.inlinePresentationIntent && a.link == b.link && a.imageURL == b.imageURL &&
                              check[a.range].unicodeScalars.elementsEqual(parsed[b.range].unicodeScalars)
                          }) else { continue }
                    pending[line] = nil
                }
            }
            for block in pending.values {
                let intent = runs[block.lowerBound].presentationIntent
                markUnbounded(intent)
                literalBlockEndLine[intent] = nil
            }
        }
        func appendLiteral(_ value: String, at start: String.Index? = nil) {
            result.append(.init(value: value, style: .literal, sourceStart: start))
        }
        var previous: PresentationIntent?
        var lastLine = 0
        var unboundedLiteralPending = false
        var lineBreak: Document.Segment {
            .init(value: "\n", style: .lineBreak, sourceStart: lines[lastLine - 1].endIndex)
        }
        // Emit unclaimed source, including parser-elided reference definitions.
        // Keep physical line breaks, but not empty block quote markers.
        func advance(to line: Int, quoted: Bool = false) {
            defer { unboundedLiteralPending = false }
            while lastLine < min(line, lines.count + 1) - 1 {
                if lastLine > 0 { result.append(lineBreak) }
                let raw = lines[lastLine]
                if unboundedLiteralPending || !quoted || !raw.allSatisfy({ $0.isWhitespace || $0 == ">" }) { appendLiteral(String(raw), at: raw.startIndex) }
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
        func matchesRule(_ line: Substring, _ containers: ArraySlice<PresentationIntent.IntentType>,
                         mustOpenNested: Bool = false) -> Bool {
            let content = line.drop { $0 == " " || $0 == "\t" }
            guard let first = content.first else { return false }
            guard let container = containers.first else { return ruleMarker(content) }
            let rest = containers.dropFirst()
            switch container.kind {
            case .blockQuote:
                return first == ">" && matchesRule(content.dropFirst(), rest, mustOpenNested: mustOpenNested)
            case .unorderedList, .orderedList:
                guard let item = rest.first, case .listItem = item.kind else { return false }
                let nested = rest.dropFirst()
                // A continuation may follow an elided opening. Once a marker is
                // consumed, all deeper items must also open on this line.
                if !mustOpenNested, matchesRule(content, nested) { return true }
                guard !openedListItems.contains(item.identity),
                      let tail = listTail(content, ordered: container.kind == .orderedList) else { return false }
                return matchesRule(tail, nested, mustOpenNested: true)
            default: return false
            }
        }
        // A rule-shaped line inside an elided reference title does not produce
        // a block. Give candidate markers source positions in one Foundation
        // pass; only consult this when an opener precedes the candidate.
        lazy var standaloneMarkers: IndexSet = {
            var probe = ""
            var cursor = source.startIndex
            var marked = IndexSet()
            for (index, line) in lines.enumerated() {
                guard let marker = line.last(where: { !$0.isWhitespace }), "-*_".contains(marker) else { continue }
                let start = line.lastIndex(where: { !$0.isWhitespace && $0 != marker }).map { line.index(after: $0) } ?? line.startIndex
                let tail = line[start...].drop(while: \.isWhitespace)
                guard ruleMarker(tail) else { continue }
                probe += source[cursor..<tail.startIndex]
                probe += "<!--rule-->"
                cursor = line.endIndex
                marked.insert(index)
            }
            probe += source[cursor...]
            guard let check = try? AttributedString(markdown: probe, options: options) else { return [] }
            return IndexSet(check.runs.compactMap { run in
                guard run.inlinePresentationIntent?.contains(.blockHTML) == true,
                      let line = run.markdownSourcePosition?.startLine, marked.contains(line - 1) else { return nil }
                return line - 1
            })
        }()
        func provenRule(before end: Int, containers: ArraySlice<PresentationIntent.IntentType>) -> Int? {
            guard !unboundedLiteralPending, lastLine < end else { return nil }
            var ambiguous = false
            for index in lastLine..<end {
                if lines[index].contains("[") { ambiguous = true }
                if matchesRule(lines[index], containers), !ambiguous || standaloneMarkers.contains(index) { return index }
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
            // A named placeholder proves the opener, not a new paragraph or
            // a physical closer. Emit its unclaimed source with the next line.
            if imageStarts[index] != nil && literalRun == nil { continue }
            let position = positions[index]
            let inline = run.inlinePresentationIntent ?? []
            let quoted = intent?.components.contains { $0.kind == .blockQuote } == true
            // Positioned runs own line boundaries. A positionless break must
            // not claim the next source line (which might contain only an image).
            if position == nil, inline.contains(.lineBreak) || inline.contains(.softBreak) { continue }
            var value = literalRun ?? String(String.UnicodeScalarView(parsed[run.range].unicodeScalars))

            if let intent, intent.components.first?.kind == .thematicBreak {
                let end = next - 1
                let containers = Array(intent.components.dropFirst().reversed())[...]
                if let index = provenRule(before: end, containers: containers) {
                    beginLine(index + 1, quoted: quoted)
                    appendLiteral(value, at: lines[index].startIndex)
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
            var codeStart: String.Index?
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
                        if opening < closing { codeStart = lines[opening].startIndex }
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
                    result.append(.init(value: prefix, style: .prefix, sourceStart: position.map { lines[$0.lowerBound - 1].startIndex }))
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
            let start = codeStart ?? position.flatMap { extent -> String.Index? in
                let line = lines[extent.lowerBound - 1].utf8
                guard let coordinate = run.markdownSourcePosition, coordinate.startLine == extent.lowerBound,
                      coordinate.startColumn > 0 else { return nil }
                return line.index(line.startIndex, offsetBy: coordinate.startColumn - 1, limitedBy: line.endIndex)
                    .flatMap { String.Index($0, within: source) }
            }
            result.append(.init(value: value, style: .markdown(size: size, bold: bold, code: code,
                italic: inline.contains(.emphasized), quote: quoted, strike: inline.contains(.strikethrough),
                link: run.link.flatMap(actionableLink)), sourceStart: start))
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
