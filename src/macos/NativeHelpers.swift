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

// Semantic foregrounds retain WCAG AA contrast on both translucent surface backdrops.
enum CitoPalette {
    private static func adaptive(_ light: NSColor, _ dark: NSColor) -> NSColor {
        NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? dark : light
        }
    }
    static let secondaryText = CitoTokens.secondaryInk
    static let connectedMark = adaptive(
        NSColor(srgbRed: 0.17, green: 0.40, blue: 0.25, alpha: 1),
        NSColor(srgbRed: 0.38, green: 0.81, blue: 0.53, alpha: 1))
}

enum CitoMetrics {
    static let readerText: CGFloat = 16
    static let questionText: CGFloat = 20
    static let primaryText: CGFloat = 17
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

/// Foregrounds follow the system; the fixed gray only compensates for the dark
/// vibrancy treatment drawn on a white backdrop, not ordinary body text.
enum NativeSurfaceTokens {
    static let material: Material = .regularMaterial
    static let opaqueSurface = Color(nsColor: .windowBackgroundColor)
    static let primary = Color.primary
    static let secondary = Color(nsColor: CitoPalette.secondaryText)
    static let darkVibrancyOnWhite = Color(red: 126.0 / 255, green: 126.0 / 255, blue: 126.0 / 255)

    static func background(reduceTransparency: Bool) -> AnyShapeStyle {
        reduceTransparency ? AnyShapeStyle(opaqueSurface) : AnyShapeStyle(material)
    }

    // Opaque pairs, independent of the material behind the badge.
    static let urgentForeground = Color.white
    static let urgentBackground = Color(red: 0.48, green: 0.10, blue: 0.13)

    static func isUrgent(expiresAt: Date, now: Date) -> Bool {
        let remaining = expiresAt.timeIntervalSince(now)
        return remaining > 0 && remaining < 60
    }
}

struct LegibleDisclosureStyle: DisclosureGroupStyle {
    func makeBody(configuration: Configuration) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Button { configuration.isExpanded.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: configuration.isExpanded ? "chevron.down" : "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(NativeSurfaceTokens.secondary)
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

extension View {
    // Wave 3 cleanup after the remaining Wave 2 callers adopt native control styling.
    func searchFieldOutline() -> some View {
        overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(NativeSurfaceTokens.secondary).allowsHitTesting(false))
    }
}

/// SwiftUI's inactive-window switches and checkboxes can lose their outlines.
/// Keep the same state marks in key and non-key windows, and expose a native toggle to accessibility.
struct OutlinedToggleStyle: ToggleStyle {
    enum Mark { case checkbox, `switch` }
    let mark: Mark
    @Environment(\.isEnabled) private var isEnabled

    func makeBody(configuration: Configuration) -> some View {
        Button { configuration.isOn.toggle() } label: {
            HStack(spacing: 6) {
                if mark == .checkbox { checkbox(configuration.isOn) }
                configuration.label
                if mark == .switch { track(configuration.isOn) }
            }
            .foregroundStyle(NativeSurfaceTokens.primary)
            .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .opacity(isEnabled ? 1 : 0.55)
        .accessibilityRepresentation {
            Toggle(isOn: configuration.$isOn) { configuration.label }.toggleStyle(.checkbox)
        }
    }

    private func checkbox(_ isOn: Bool) -> some View {
        RoundedRectangle(cornerRadius: 3).strokeBorder(NativeSurfaceTokens.secondary, lineWidth: 1.5)
            .frame(width: 14, height: 14)
            .overlay {
                if isOn {
                    Image(systemName: "checkmark").font(.system(size: 9, weight: .bold))
                        .foregroundStyle(NativeSurfaceTokens.primary)
                }
            }
    }

    private func track(_ isOn: Bool) -> some View {
        let ink = NativeSurfaceTokens.secondary
        return Capsule().fill(isOn ? ink : NativeSurfaceTokens.opaqueSurface)
            .overlay { Capsule().strokeBorder(ink, lineWidth: 1.5) }
            .overlay(alignment: isOn ? .trailing : .leading) {
                Circle().fill(isOn ? NativeSurfaceTokens.opaqueSurface : ink).frame(width: 10, height: 10).padding(3)
            }
            .frame(width: 32, height: 16)
    }
}

func describeConsequence(_ approval: ManagementApproval) -> String {
    // The Hub derives this from the typed command and frozen target, not requester copy.
    approval.consequence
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
