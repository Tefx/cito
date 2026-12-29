import AppKit
import Carbon
import Combine
import SwiftUI

func compactHomePath(_ path: String, home: String = NSHomeDirectory()) -> String {
    path == home ? "~" : path.hasPrefix(home + "/") ? "~" + path.dropFirst(home.count) : path
}

extension String {
    // Match the daemon’s Unicode White_Space trimming on authored input.
    var trimmedWhitespace: String {
        replacingOccurrences(of: #"\A\p{White_Space}+|\p{White_Space}+\z"#,
                             with: "", options: .regularExpression)
    }
}

extension NSColor {
    // Applying alpha eagerly snapshots semantic RGB values; defer it until appearance resolution.
    func withAppearanceAlpha(_ alpha: CGFloat) -> NSColor {
        NSColor(name: nil) { appearance in
            var resolved = self
            appearance.performAsCurrentDrawingAppearance { resolved = self.withAlphaComponent(alpha) }
            return resolved
        }
    }
}

enum CitoMetrics {
    static let readerText = CitoTokens.readerSize
    static let questionText = CitoTokens.questionSize
    static let primaryText = CitoTokens.primaryTextSize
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

enum GlobalHotKey {
    enum Preference: Equatable {
        case `default`
        case disabled
        case custom(Binding)

        var binding: Binding? {
            switch self {
            case .default: Binding.standard
            case .disabled: nil
            case .custom(let binding): binding
            }
        }

        var title: String { binding?.title ?? "Off" }
    }

    struct Binding: Codable, Equatable {
        let keyCode: UInt32
        let modifiers: UInt32
        let title: String

        private static let requiredModifiers = UInt32(cmdKey | optionKey | controlKey)
        private static let supportedModifiers = requiredModifiers | UInt32(shiftKey)
        static let standard = Binding(validatedKeyCode: UInt32(kVK_ANSI_K), modifiers: UInt32(controlKey | optionKey))

        enum Rejection: String, Error {
            case invalidKey = "Use a key with Command, Option, or Control."
            case reservedDirectoryShortcut = "⌘K is reserved for Directory in Cito."
        }

        private static func validate(keyCode: UInt32, modifiers: UInt32, logicalK: Bool = false) throws(Rejection) {
            guard keyCode <= UInt32(UInt16.max), modifiers & requiredModifiers != 0,
                  modifiers & ~supportedModifiers == 0 else { throw .invalidKey }
            // Both the physical and logical in-app Directory equivalents are reserved.
            if modifiers == UInt32(cmdKey), keyCode == UInt32(kVK_ANSI_K) || logicalK {
                throw .reservedDirectoryShortcut
            }
        }

        private init(validatedKeyCode keyCode: UInt32, modifiers: UInt32, label: String? = nil) {
            self.keyCode = keyCode
            self.modifiers = modifiers
            let key = UInt16(keyCode)
            let keyLabel = label ?? shortcutKeyLabel(keyCode: key, layoutCharacters: nil) ?? "Key \(keyCode)"
            title = (modifiers & UInt32(controlKey) != 0 ? "⌃" : "") + (modifiers & UInt32(optionKey) != 0 ? "⌥" : "")
                + (modifiers & UInt32(shiftKey) != 0 ? "⇧" : "") + (modifiers & UInt32(cmdKey) != 0 ? "⌘" : "") + keyLabel
        }

        init(keyCode: UInt32, modifiers: UInt32, layoutCharacters: String? = nil,
             charactersIgnoringModifiers: String? = nil) throws(Rejection) {
            let logicalK = layoutCharacters?.lowercased() == "k" || charactersIgnoringModifiers?.lowercased() == "k"
            try Self.validate(keyCode: keyCode, modifiers: modifiers, logicalK: logicalK)
            self.init(validatedKeyCode: keyCode, modifiers: modifiers,
                      label: shortcutKeyLabel(keyCode: UInt16(keyCode), layoutCharacters: layoutCharacters))
        }

        private enum CodingKeys: String, CodingKey { case keyCode, modifiers, title }
        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            try self.init(keyCode: fields.decode(UInt32.self, forKey: .keyCode),
                          modifiers: fields.decode(UInt32.self, forKey: .modifiers))
        }
    }
}

func validatedReleaseURL(_ raw: String?, releases: URL) -> URL {
    let prefix = releases.path + "/"
    guard let url = safeHTTPSURL(raw), url.host == releases.host, url.port == releases.port,
          url.path.hasPrefix(prefix), (url.path as NSString).standardizingPath.hasPrefix(prefix) else { return releases }
    return url
}

/// AppKit screens use global bottom-left coordinates. Fit before clamping the origin.
func upperThirdWindowFrame(size: CGSize, visibleFrame: CGRect) -> CGRect {
    let width = min(max(0, size.width), visibleFrame.width)
    let height = min(max(0, size.height), visibleFrame.height)
    let y = visibleFrame.minY + 0.62 * visibleFrame.height - height / 2
    return CGRect(x: visibleFrame.midX - width / 2,
                  y: min(max(y, visibleFrame.minY), visibleFrame.maxY - height), width: width, height: height)
}

// Compatibility for views migrating to CitoTokens.
typealias CitoHairline = CitoTokens.Hairline

enum NativeSurfaceTokens {
    static let material = CitoTokens.surfaceMaterial
    static let opaqueSurface = CitoTokens.surfaceBackground
    static let primary = CitoTokens.primary
    static let secondary = CitoTokens.foreground(.muted)

    // Managed workspaces use the same opaque canvas with or without Reduce Transparency.
    static func background(reduceTransparency _: Bool) -> AnyShapeStyle { AnyShapeStyle(opaqueSurface) }

    static var urgentForeground: Color { CitoTokens.urgentApprovalBadge.foreground }
    static var urgentBackground: Color { CitoTokens.urgentApprovalBadge.background }

    static func isUrgent(expiresAt: Date, now: Date) -> Bool {
        CitoTokens.isUrgent(expiresAt: expiresAt, now: now)
    }
}

struct LegibleDisclosureStyle: DisclosureGroupStyle {
    func makeBody(configuration: Configuration) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Button { configuration.isExpanded.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: configuration.isExpanded ? "chevron.down" : "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(CitoTokens.foreground(.muted))
                        .frame(width: 12).accessibilityHidden(true)
                    configuration.label.foregroundStyle(NativeSurfaceTokens.primary)
                }.frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .accessibilityValue(configuration.isExpanded ? "Expanded" : "Collapsed")
            if configuration.isExpanded { configuration.content }
        }
    }
}

struct CitoSearchField: View {
    let title: String
    @Binding var text: String
    @FocusState private var focused: Bool

    var body: some View {
        TextField(title, text: $text, prompt: CitoTokens.fieldPrompt(title))
            .textFieldStyle(.plain)
            .focused($focused)
            .padding(.horizontal, CitoTokens.Spacing.small)
            .padding(.vertical, CitoTokens.Spacing.tiny)
            .citoSearchFieldChrome(focused: focused)
    }
}

extension View {
    /// Use with a plain text field; only this chrome draws the input border.
    func citoSearchFieldChrome(focused: Bool) -> some View {
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
        return background(CitoTokens.fieldSurface, in: shape)
            .overlay {
                shape.strokeBorder(Color(nsColor: focused ? CitoTokens.fieldFocusOutline : CitoTokens.fieldOutline),
                                   lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false)
            }
    }
}

struct CitoPlaceholder: View {
    let title: String
    init(_ title: String) { self.title = title }

    var body: some View {
        Text(title).foregroundStyle(NativeSurfaceTokens.secondary).frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

func describeConsequence(_ approval: ManagementApproval) -> String {
    // The Hub derives this from the typed command and frozen target, not requester copy.
    approval.consequence
}

enum SurfaceHealth: Equatable {
    case neutral, pending, healthy, attention

    var tone: CitoTone {
        switch self {
        case .neutral, .pending: .muted
        case .healthy: .success
        case .attention: .warning
        }
    }
}

extension Hub {
    var connectionHealth: SurfaceHealth {
        switch readiness {
        case .disabled: .neutral
        case .connecting: .pending
        case .connected: diagnostic == nil ? .healthy : .attention
        default: .attention
        }
    }
}

func deviceDisplayName(_ raw: String) -> String {
    let name = singleLineDisplayText(raw)
    return name.lowercased().hasSuffix(".local") ? String(name.dropLast(6)) : name
}

extension DeviceName {
    var displayName: String {
        // The .local cleanup is for reported hostnames, not user-authored labels.
        custom_host_name.map(singleLineDisplayText) ?? deviceDisplayName(host_name)
    }
}

func deviceTitleWithSuffix(_ name: String, id: OpaqueString, collides: Bool) -> String {
    let suffix = String(id.wrappedValue.suffix(8))
    if name.isEmpty { return suffix }
    return collides ? "\(name) · \(suffix)" : name
}

func preferredCopyAddress(copy: String?, display: String) -> String { copy ?? display }

func workspaceLocation(repo: String?, branch: String?, cwd: String?) -> String {
    let repo = singleLineDisplayText(repo ?? "")
    let branch = singleLineDisplayText(branch ?? "")
    let location = repo.isEmpty ? compactHomePath(singleLineDisplayText(cwd ?? "")) : repo
    return [location, branch].filter { !$0.isEmpty }.joined(separator: repo.isEmpty ? " · " : " @ ")
}

struct SessionPresentation {
    static func title(projected: String?, raw: String?, useAppTitle: Bool?, appName: String?) -> String {
        let preferred = useAppTitle == true ? appName : projected
        return [preferred, raw, appName, "Session"].compactMap { $0.map(singleLineDisplayText) }.first { !$0.isEmpty } ?? "Session"
    }

    static func sessionTitle(projected: String? = nil, raw: String?, useAppTitle: Bool? = nil, appName: String?,
                             harness: String, id: String, address: String = "", custom: Bool? = nil) -> String {
        let name = title(projected: projected, raw: raw, useAppTitle: useAppTitle, appName: appName)
        let app = singleLineDisplayText(appName ?? "")
        let missing = [projected, raw].allSatisfy { singleLineDisplayText($0 ?? "").isEmpty }
        guard useAppTitle == true || missing || (custom != true && [app, harness].contains(where: {
            $0.caseInsensitiveCompare(name) == .orderedSame
        })) else { return name }
        let label = app.isEmpty ? "Session" : "\(app) session"
        return [label, addressSuffix(address, listenerID: id)].filter { !$0.isEmpty }.joined(separator: " ")
    }

    static func addressSuffix(_ address: String, listenerID: String) -> String {
        // Agent handles carry the precise collision-safe prefix chosen by the Hub.
        if let hash = address.lastIndex(of: "#"), hash < address.index(before: address.endIndex) {
            return singleLineDisplayText(String(address[hash...]))
        }
        let identity = listenerID.hasPrefix("c_") ? String(listenerID.dropFirst(2).prefix(4)) : String(listenerID.suffix(4))
        return identity.isEmpty ? "" : "#" + singleLineDisplayText(identity)
    }

    struct Label {
        let title: String
        let about: String?
        let branch: String?
        let address: String
        let listenerID: String
    }

    /// Inline descriptions for duplicate titles, in the same order as their rows.
    static func disambiguations(_ labels: [Label]) -> [String?] {
        struct Key: Hashable { let title: String; let text: String }
        let titles = labels.map { $0.title.lowercased() }
        let options = labels.map { label in
            [label.about, label.branch].compactMap { $0.map(singleLineDisplayText) }.filter { !$0.isEmpty }
        }
        var titleCounts: [String: Int] = [:]
        var optionCounts: [Key: Int] = [:]
        for (title, row) in zip(titles, options) {
            titleCounts[title, default: 0] += 1
            for option in Set(row.map { $0.lowercased() }) { optionCounts[.init(title: title, text: option), default: 0] += 1 }
        }
        return labels.indices.map { index in
            let title = titles[index]
            guard titleCounts[title, default: 0] > 1 else { return nil }
            let row = labels[index]
            return options[index].first { optionCounts[.init(title: title, text: $0.lowercased())] == 1 }
                ?? addressSuffix(row.address, listenerID: row.listenerID)
        }
    }

    static func fleetLabel(_ row: FleetEntry, harnessDisplayName: String?) -> Label {
        .init(title: row.menuTitle(harnessDisplayName: harnessDisplayName), about: row.display_about ?? row.about,
              branch: row.branch, address: row.display_address, listenerID: row.listener_id)
    }

    static func directoryLabel(_ row: RemotePeer, harnessDisplayName: String?) -> Label {
        .init(title: row.directoryTitle(harnessDisplayName: harnessDisplayName), about: row.display_about ?? row.about,
              branch: row.branch, address: row.display_address, listenerID: row.listener_id)
    }
}

extension FleetEntry {
    func menuTitle(harnessDisplayName: String?) -> String {
        SessionPresentation.sessionTitle(projected: display_title, raw: title, useAppTitle: use_app_title,
                                         appName: harnessDisplayName, harness: harness, id: listener_id,
                                         address: display_address, custom: custom_title)
    }
}

extension RemotePeer {
    func directoryTitle(harnessDisplayName: String?) -> String {
        SessionPresentation.sessionTitle(projected: display_title, raw: title, useAppTitle: use_app_title,
                                         appName: harnessDisplayName, harness: harness, id: listener_id,
                                         address: display_address, custom: custom_title)
    }
}

enum ApprovalHeadline: Equatable {
    case decision(String)
    case review(String)

    var text: String {
        switch self { case .decision(let text), .review(let text): text }
    }

    var canApproveDirectly: Bool {
        if case .decision = self { return true }
        return false
    }

    // Redaction only. Identity comes from the frozen target and Hub-scoped fleet, never key shape.
    private static let opaqueKey = #/c_[0-9a-f]{16}|c_[a-z2-7]{12}\b|[0-9A-Fa-f]{8}-(?:[0-9A-Fa-f]{4}-){3}[0-9A-Fa-f]{12}/#

    static func requester(_ raw: String?) -> String? {
        guard let title = raw.map(singleLineDisplayText), !title.isEmpty, !title.contains(opaqueKey) else { return nil }
        return title
    }

    private static func uniqueLabel<Row>(_ rows: [Row], id: String, matches: (Row) -> Bool,
                                         isIdentifying: (Row) -> Bool = { _ in true },
                                         title: (Row) -> String) -> String? {
        let targets = rows.filter(matches)
        guard !id.isEmpty, targets.count == 1, let target = targets.first, isIdentifying(target) else { return nil }
        let label = title(target)
        guard !label.isEmpty, label != id, !label.contains(opaqueKey),
              rows.filter({ title($0).caseInsensitiveCompare(label) == .orderedSame }).count == 1 else { return nil }
        return label
    }

    init(_ approval: ManagementApproval, devices: [MenuStore.Device], harnessByID: [String: HarnessMeta]) {
        let consequence = approval.consequence
        let listener: String?
        let host: String?
        switch approval.target {
        case .node(let id, _): (listener, host) = (id, nil)
        case .attachment(let id, let device, _): (listener, host) = (id, device)
        case .device(let device, _, _): (listener, host) = (nil, device)
        }

        var needsReview = false
        var headline = consequence
        if let host {
            let label = Self.uniqueLabel(devices, id: host, matches: {
                $0.hostID == OpaqueString(wrappedValue: host)
            }, title: { $0.title == "Remote Device" ? "" : $0.title })
            needsReview = label == nil
            if !host.isEmpty, let range = headline.range(of: " on \(host) ", options: .literal) {
                headline.replaceSubrange(range, with: " on \(label ?? "an unrecognized device") ")
            }
        }
        if let listener {
            // An attachment must belong to this device. A node has no host to disambiguate it.
            let sessions = devices.filter { device in
                host.map { device.hostID == OpaqueString(wrappedValue: $0) } ?? true
            }.flatMap(\.sessions)
            let label = Self.uniqueLabel(sessions, id: listener, matches: {
                $0.listener_id.utf8.elementsEqual(listener.utf8)
            }, isIdentifying: {
                // App-name fallbacks count as collisions, but cannot identify the target.
                $0.use_app_title != true && ($0.display_title != nil || $0.title != nil)
            }, title: { row in
                // A display discriminator must never turn an app-name collision into authorization.
                SessionPresentation.title(projected: row.display_title, raw: row.title, useAppTitle: row.use_app_title,
                                          appName: harnessByID[row.harness]?.display_name)
            })
            needsReview = needsReview || label == nil
            // The Hub puts the listener immediately after the verb. Never rewrite a rename's new title.
            if !listener.isEmpty, let start = headline.firstIndex(of: " "),
               let range = headline.range(of: " \(listener) ", options: [.anchored, .literal], range: start..<headline.endIndex) {
                headline.replaceSubrange(range, with: " \(label ?? "a session listener") ")
            }
        }
        if headline.contains(Self.opaqueKey) {
            needsReview = true
            headline = headline.replacing(Self.opaqueKey, with: "[ID in Technical Details]")
        }
        if headline.trimmedWhitespace.isEmpty {
            self = .review("Review management request")
        } else {
            self = needsReview ? .review(headline) : .decision(headline)
        }
    }
}

func activityDateLabel(_ raw: String) -> String {
    let format = Date.ISO8601FormatStyle()
    let date = (try? format.parse(raw)) ?? (try? format.time(includingFractionalSeconds: true).parse(raw))
    return date?.formatted(date: .abbreviated, time: .shortened) ?? raw
}

func displayInitials(_ title: String) -> String {
    String(singleLineDisplayText(title).split(whereSeparator: \.isWhitespace).prefix(2)
        .compactMap(\.first).map(String.init).joined().uppercased().prefix(2))
}

struct CopyFeedbackKey: Hashable {
    enum Endpoint: Hashable {
        case url(OpaqueString), peer(OpaqueString), hub(String), channel(hub: String, id: String)
        case activity(ActivityIdentity, outbound: Bool), signal(OpaqueString)
    }
    enum Action: Hashable { case address, mcpURL, inviteCommand, pairingCommand, message, reference, field(String) }
    let endpoint: Endpoint
    let action: Action
}

@MainActor
final class CopyFeedback: ObservableObject {
    enum Result { case copied, failed }
    private struct Event {
        let key: CopyFeedbackKey
        let result: Result
    }

    @Published private var event: Event?
    private var expiration: Timer?

    deinit { expiration?.invalidate() }

    func result(for key: CopyFeedbackKey) -> Result? { event?.key == key ? event?.result : nil }

    @discardableResult
    func perform(_ key: CopyFeedbackKey, copy: () -> Bool) -> Bool {
        let copied = copy()
        expiration?.invalidate()
        event = .init(key: key, result: copied ? .copied : .failed)
        let timer = Timer(timeInterval: 2, repeats: false) { [weak self] fired in
            MainActor.assumeIsolated {
                guard let self, self.expiration === fired else { return }
                self.event = nil
                self.expiration = nil
            }
        }
        expiration = timer
        RunLoop.main.add(timer, forMode: .common)
        return copied
    }
}

@MainActor
@discardableResult
func copyToPasteboard(_ text: String, using pasteboard: NSPasteboard = .general) -> Bool {
    pasteboard.clearContents()
    return pasteboard.setString(text, forType: .string)
}

@MainActor
@discardableResult
func openExternalHTTPS(_ raw: String?) -> Bool {
    guard let url = safeHTTPSURL(raw) else { return false }
    return NSWorkspace.shared.open(url)
}
