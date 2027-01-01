import AppKit
import Darwin
import os

// Text, run, and excerpt expectations ported from the v0.34.1 inbox Markdown
// tests in crates/cito-native/tests/support/ui/{directory,render_stability}.rs.
private struct MarkdownCase: Decodable {
    struct Link: Decodable, Equatable { let label: String, url: String }
    struct Style: Decodable {
        enum Mode: String, Decodable { case exact, contains, joined, suffix, trimmed, count, linked }
        let text: String, size: Int, bold: Int, mono: Int, mode: Mode, count: Int
    }
    let source: String, rendered: String?, excerpt: String?, links: [Link]?, styles: [Style]?
    // Required DTO fields and original bodies captured from the daemon's
    // query_directory / read_activity_message frames on an isolated local Hub.
    let activity: ActivityItem?
}

private struct Run {
    let text: String, font: NSFont?, link: URL?, attachment: Bool, strike: Bool
    var bold: Bool { font?.fontDescriptor.symbolicTraits.contains(.bold) == true }
    var italic: Bool { font?.fontDescriptor.symbolicTraits.contains(.italic) == true }
    var mono: Bool { font?.isFixedPitch == true }
}

private func runs(_ text: NSAttributedString) -> [Run] {
    var runs: [Run] = []
    let string = text.string as NSString
    text.enumerateAttributes(in: NSRange(location: 0, length: text.length)) { fields, range, _ in
        runs.append(.init(text: string.substring(with: range), font: fields[.font] as? NSFont,
                          link: fields[.link] as? URL, attachment: fields[.attachment] != nil,
                          strike: fields[.strikethroughStyle] != nil))
    }
    return runs
}

@MainActor
func markdownOffMain() async throws {
    let source = "# Deployment review\n\n**Approved** · [Details](https://id.example.com/review)"
    guard let document = await MarkdownCore.parseOffMain(source) else { throw TestFailure(description: "No worker document") }
    try expect(document.string == "Deployment review\n\nApproved · Details")
    let display = MarkdownCore.render(document)
    try expect(display.rawSource == source && display.text.string == document.string)
    let styled = runs(display.text)
    try expect(styled.contains { $0.text == "Approved" && $0.bold })
    try expect(styled.contains { $0.text == "Details" && $0.link?.host == "id.example.com" })
}

func markdownCorpus(path: String) throws -> Int {
    let corpus = try JSONDecoder().decode([MarkdownCase].self, from: Data(contentsOf: URL(fileURLWithPath: path)))
    var excerpt = ActivityExcerpt()
    for (index, row) in corpus.enumerated() {
        let label = "Markdown corpus case \(index + 1): \(row.source.debugDescription)"
        if let item = row.activity {
            let truncated = item.message_truncated == true
            let preview = MarkdownCore.render(item.message, truncated: truncated)
            try expect(preview.text.string.utf8.elementsEqual(item.message.utf8), label + " (literal preview)")
            try expect(runs(preview.text).allSatisfy { $0.link == nil && !$0.attachment })
            let prefix = preview.expandedPrefix(in: row.source, truncated: truncated)
            let original = MarkdownCore.render(row.source)
            try expect(original.rawSource.utf8.elementsEqual(row.source.utf8))
            if item.message.utf8.elementsEqual(row.source.utf8) {
                try expect(!truncated && prefix == nil && original.text.string.hasSuffix("…"))
            } else {
                try expect(truncated && item.message.utf8.count == 512 && prefix?.hasSuffix("…> ") == true)
                try expect(original.text.string.hasSuffix("…> Docs\n\nFull text retained."))
                try expect(runs(original.text).compactMap(\.link).map(\.absoluteString) == ["https://docs.example.com/review"])
            }
        }
        if let rendered = row.rendered {
            let result = MarkdownCore.render(row.source)
            try expect(result.rawSource.utf8.elementsEqual(row.source.utf8), label + " (raw source)")
            try expect(result.text.string.utf8.elementsEqual(rendered.utf8), label + " (body: \(result.text.string.debugDescription))")
            let runs = runs(result.text)
            try expect(!runs.contains(where: \.attachment), label + " (attachment)")
            let linked = runs.compactMap { run in run.link.map { MarkdownCase.Link(label: run.text, url: $0.absoluteString) } }
            // The baseline's check_tail groups runs that share a target.
            if let link = row.links?.first, row.links?.count == 1 {
                try expect(linked.allSatisfy { $0.url == link.url } && linked.map(\.label).joined() == link.label, label + " (link)")
            } else { try expect(linked == row.links, label + " (links)") }
            for style in row.styles ?? [] {
                let matching = runs.filter { run in
                    (style.size == 0 || run.font?.pointSize == CGFloat(style.size)) &&
                    (style.bold < 0 || run.bold == (style.bold == 1)) && (style.mono < 0 || run.mono == (style.mono == 1))
                }
                let matched: Bool = switch style.mode {
                case .exact: matching.contains { $0.text == style.text }
                case .count: matching.count(where: { $0.text == style.text }) == style.count
                case .contains: matching.contains { $0.text.contains(style.text) }
                case .joined: matching.map(\.text).joined() == style.text
                case .suffix: matching.contains { $0.text.hasSuffix(style.text) }
                case .trimmed: matching.contains { $0.text.trimmedWhitespace == style.text }
                case .linked: matching.filter { $0.link != nil }.map(\.text).joined() == style.text
                }
                try expect(matched, label + " (style: \(style.text.debugDescription) \(style.mode))")
            }
        }
        if let expected = row.excerpt {
            try expect(excerpt.display(row.source).utf8.elementsEqual(expected.utf8), label + " (excerpt)")
        }
    }
    print("PASS \(corpus.count) Markdown corpus cases (\(corpus.compactMap(\.activity).count) captured Activity previews)")
    return corpus.count
}

func markdownPreviews() throws {
    let truncated = "**unfinished [Docs](https://id.example.com"
    let literal = MarkdownCore.render(truncated, truncated: true)
    try expect(literal.text.string == truncated)
    try expect(runs(literal.text).allSatisfy { $0.link == nil && !$0.attachment })
    let balanced = "# Heading\n\n**bold** [Docs](https://id.example.com)\n\n> `code`"
    let preview = MarkdownCore.render(balanced, truncated: true)
    try expect(preview.text.string.utf8.elementsEqual(balanced.utf8))
    try expect(runs(preview.text).allSatisfy { $0.link == nil && !$0.bold && !$0.mono })
    let complete = MarkdownCore.render(balanced)
    try expect(complete.text.string != preview.text.string && runs(complete.text).contains { $0.link != nil })
    let unicode = "**Review** 👩‍💻 e\u{301}\r\n\r\n---\r\n"
    try expect(MarkdownCore.render(unicode).rawSource.utf8.elementsEqual(unicode.utf8))
    let inline = runs(MarkdownCore.render("**bold** *italic* ~~strike~~ `code` [http](http://id.example.com)").text)
    try expect(inline.contains { $0.bold && $0.text == "bold" })
    try expect(inline.contains { $0.italic && $0.text == "italic" })
    try expect(inline.contains { $0.strike && $0.text == "strike" })
    try expect(inline.contains { $0.mono && $0.text == "code" })
    try expect(inline.contains { $0.link?.scheme == "http" && $0.text == "http" })

    let targets = ["https://id.example.com/review", "HTTP://id.example.com/@alice", "https://@id.example.com",
                   "http://alice@id.example.com", "https://:@id.example.com", "https://alice%40id.example.com",
                   "https:/relative", "mailto:alice@example.com", "file:///review"]
    for (index, target) in targets.enumerated() {
        let url = URL(string: target)!
        let expected = index < 2 ? url : nil
        let label = MarkdownCore.render("[Review](\(target))")
        try expect(label.text.string == "Review" && runs(label.text).map(\.link) == [expected], "Rendered URL \(index)")
        try expect(MarkdownCore.actionableLink(url) == expected, "Opened URL \(index)")
    }
    let prefix = "> - **Review** 👩‍💻 [Docs](https://id.example.com)\r\n\r\n9. one\n1. e\u{301} two…"
    let original = prefix + " followed by more text"
    let marked = MarkdownCore.render(prefix + "…", truncated: true)
    try expect(marked.expandedPrefix(in: original, truncated: true)?.utf8.elementsEqual(prefix.utf8) == true)
    try expect(marked.expandedPrefix(in: "different", truncated: true) == nil)
    try expect(MarkdownCore.render(prefix).expandedPrefix(in: original, truncated: false) == nil)
    let document = MarkdownCore.parse(original)
    let visible = document.string
    let parts = [">", "-", "Review", "👩‍💻", "Docs", "one", "e\u{301}", "two…"]
    var selections = parts.map { (prefix as NSString).range(of: $0) }
    selections[3] = NSRange(location: selections[3].location + 1, length: 1)
    selections[6].length = 1
    selections[7].length += 1 // Selection extends across the generated suffix.
    let mapped = document.selections(selections, from: prefix, in: visible)
    try expect(mapped.allSatisfy { Range($0, in: visible) != nil })
    try expect(mapped.map { (visible as NSString).substring(with: $0) } == ["▎", "•"] + Array(parts.dropFirst(2)),
               "Preview selections in \(visible.debugDescription): \(mapped)")
    try expect(MarkdownCore.render(document).rawSource.utf8.elementsEqual(original.utf8))

    for prefix in ["**&copy;copy**", "**&#169;copy**", "**&#xA9;copy**"] {
        let expanded = MarkdownCore.parse(prefix + " followed by more text")
        let display = expanded.string
        let selection = (prefix as NSString).range(of: "copy", options: .backwards)
        try expect(display.hasPrefix("©copy") &&
                   expanded.selections([selection], from: prefix, in: display) == [NSRange(location: 1, length: 4)],
                   "Selecting the word after an entity must preserve the whole word: \(prefix)")
    }

    let cut = "**One** 👩"
    let joined = MarkdownCore.parse(cut + "‍💻 done")
    let partial = NSRange(location: cut.utf16.count - 2, length: 2)
    let marker = NSRange(location: cut.utf16.count, length: 1)
    let moved = joined.selections([partial, marker], from: cut, in: joined.string)
    try expect(moved == [(joined.string as NSString).range(of: "👩‍💻"), NSRange(location: 9, length: 0)])
    let bare = "https://id.example.com/1\r\rhttps://id.example.com/2\r\r***"
    let result = MarkdownCore.render(bare)
    try expect(result.text.string.hasSuffix("\n\n⸻") && runs(result.text).compactMap(\.link).count == 2)
}

func activityHeldReasons() throws {
    let fixture: [String: Any] = ["hub": "work", "signal_id": "signal", "listener_id": "inbox", "from_user": "alice",
                                  "from_host_name": "Desktop", "target_harness": "human", "target_title": "Inbox",
                                  "message": "Review", "created_at": "2030-01-01T00:00:00Z", "unread": true]
    let cases: [(String?, String?)] = [
        ("stale_generation", "App reloaded"), ("driver_unavailable", "App unavailable"),
        ("session_switched", "Conversation changed"), ("unlistened", "Listening paused"),
        ("unlistened_before_dispatch", "Listening paused"), ("fenced_before_dispatch", "Connection changed"),
        ("sender_ack_timeout", "Awaiting acknowledgment"), ("card_oversize", "Message too large"),
        ("authority_mismatch", "Sender account changed"), ("future_reason", "Delivery delayed"), ("", nil), (nil, nil)
    ]
    for (reason, expected) in cases {
        var fields = fixture
        fields["held_reason"] = reason
        try expect(try decode(ActivityItem.self, fields).activityHeldReason == expected, "Held reason: \(reason ?? "none")")
    }
}

private struct ScalingFamily {
    let name: String, before: String, prefix: String, displayPrefix: String, separator: String, displaySeparator: String, after: String
    let c5Position: Int?

    init(_ name: String, _ before: String = "", _ prefix: String = "", _ displayPrefix: String = "",
         _ separator: String, _ displaySeparator: String, _ after: String = "", c5Position: Int? = nil) {
        self.name = name; self.before = before; self.prefix = prefix; self.displayPrefix = displayPrefix
        self.separator = separator; self.displaySeparator = displaySeparator; self.after = after; self.c5Position = c5Position
    }
}

func markdownScaling() throws -> Int {
    let note = "\n\n<!-- note -->\n\n", rule = "\n⸻\n"
    let malformed = "> [one](https://example.com)[]()\n[](<https://example.com> \"a\n    ***\nb\")\n    ---"
    let c5 = malformed + "\n3. [three](https://example.com)\n>\n>    ***"
    let c5Rendered = malformed + "\n3. three\n\n⸻"
    let families: [ScalingFamily] = [
        .init("standalone", "", "", "", "\n***\n", rule),
        .init("quoted", "", "> ", "▎ ", "\n\n", "\n\n"),
        .init("nested", "", ">> ", "▎ ", "\n>>\n", "\n\n"),
        .init("html", "<!-- note -->\n\n", "> ", "▎ ", "\n\n", "\n\n"),
        .init("stars", "", "> ", "▎ ", "\n> ***\n", rule),
        .init("underscores", "", "> ", "▎ ", "\n> ___\n", rule),
        .init("comments", "<!-- a -->\n<!-- b -->\n\n", ">> ", "▎ ", "\n>> ***\n", rule, "\n\n<!-- c -->\n<!-- d -->"),
        .init("dashes", "", "> ", "▎ ", "\n>\n> - - -\n", "\n\n⸻\n"),
        .init("interleaved", "", "", "", note, note),
        .init("quoted-interleaved", "", "> ", "▎ ", note, note),
        .init("headings", "", "> Details\n> ", "▎ Details\n", "\n# Heading\n", "\nHeading\n"),
        .init("setext", "", "> ", "▎ ", "\n> ---\n", "\n"),
        .init("c5-prefix", "", "> ", "▎ ", "\n\n", "\n\n", c5Position: 0),
        .init("c5-middle", "", "> ", "▎ ", "\n\n", "\n\n", c5Position: 1),
        .init("c5-suffix", "", "> ", "▎ ", "\n\n", "\n\n", c5Position: 2)
    ]
    // No italic runs on these workloads: the parser never touches the shared
    // NSFontManager here. Each worker owns its documents and CPU measurements.
    let results = OSAllocatedUnfairLock(initialState: [Int: Result<String, Error>]())
    let workers = min(8, ProcessInfo.processInfo.activeProcessorCount)
    DispatchQueue.concurrentPerform(iterations: workers) { worker in
        for index in stride(from: worker, to: families.count, by: workers) {
            let result = Result { try measure(families[index], c5: c5, c5Rendered: c5Rendered) }
            results.withLock { $0[index] = result }
        }
    }
    for index in families.indices {
        guard let result = results.withLock({ $0[index] }) else { throw TestFailure(description: "Missing scaling result") }
        print(try result.get())
    }
    // The original families use batch-friendly links. Also exercise the
    // previously quadratic list, image, empty-link, rule and title paths.
    let link = "[Docs](https://id.example.com)"
    let folded = "[Docs](https://id.example.com \"a\n    ***\nb\")"
    let source = ["- \(link)", "\(link)![](x)", "\(link)[]()", "> ***", "> ***", folded].joined(separator: "\n\n")
    let display = ["• Docs", "Docs![](x)", "\(link)[]()", "⸻", "⸻", folded].joined(separator: "\n\n")
    var samples: [Double] = []
    for count in [16, 128] {
        let input = Array(repeating: source, count: count).joined(separator: "\n\n")
        let start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)
        let result = MarkdownCore.render(input)
        samples.append(Double(clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start) / 1e6)
        try expect(result.rawSource.utf8.elementsEqual(input.utf8))
        try expect(result.text.string == Array(repeating: display, count: count).joined(separator: "\n\n"), "Mixed blocks \(count)")
        let styled = runs(result.text)
        try expect(!styled.contains(where: \.attachment) && styled.compactMap(\.link).map(\.absoluteString) ==
                   Array(repeating: "https://id.example.com", count: 2 * count))
    }
    let report = String(format: "Markdown mixed blocks CPU 16/128: %.3f / %.3f ms", samples[0], samples[1])
    try expect(samples[1] < 16 * samples[0], report)
    print("PASS " + report)
    return families.count + 1
}

private func measure(_ family: ScalingFamily, c5: String, c5Rendered: String) throws -> String {
        var times: [Double] = []
        for count in [128, 512, 1024] {
            var raw = (0..<count).map { "\(family.prefix)[link\($0)](https://id.example.com/\($0))" }
            var display = (0..<count).map { "\(family.displayPrefix)link\($0)" }
            var links = (0..<count).map { MarkdownCase.Link(label: "link\($0)", url: "https://id.example.com/\($0)") }
            if let position = family.c5Position {
                let at = count * position / 2
                raw.insert(c5, at: at)
                display.insert(c5Rendered, at: at)
                links.insert(.init(label: "three", url: "https://example.com"), at: at)
            }
            let source = family.before + raw.joined(separator: family.separator) + family.after
            let expected = family.before + display.joined(separator: family.displaySeparator) + family.after
            let start = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID)
            let result = MarkdownCore.render(source)
            let duration = clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) - start
            times.append(Double(duration) / 1e6)
            try expect(result.rawSource.utf8.elementsEqual(source.utf8) && result.text.string.utf8.elementsEqual(expected.utf8), "\(family.name)/\(count) render")
            let styled = runs(result.text)
            try expect(!styled.contains(where: \.attachment), "\(family.name)/\(count) attachment")
            try expect(styled.compactMap { run in run.link.map { MarkdownCase.Link(label: run.text, url: $0.absoluteString) } } == links,
                       "\(family.name)/\(count) links")
        }
        let medium = times[1] / times[0], large = times[2] / times[0]
        let report = String(format: "Markdown %@ CPU 128/512/1024: %.3f / %.3f / %.3f ms; 128→512 %.3f×, 128→1024 %.3f×",
                            family.name, times[0], times[1], times[2], medium, large)
        try expect(medium < 8 && large < 16, report)
        return "PASS " + report
}
