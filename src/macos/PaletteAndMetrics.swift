import AppKit

enum CitoMetrics {
    static let gap: CGFloat = 4
    static let supportingText: CGFloat = 11
    static let rowText: CGFloat = 13
    static let readerText: CGFloat = 16
    static let questionText: CGFloat = 20
    static let menuWidth: CGFloat = 380
    static let menuInset: CGFloat = 12
    static let menuRailWidth = menuWidth - 2 * menuInset
    static let sessionCardHeight: CGFloat = 42
    static let sessionRowGap: CGFloat = 4
    static let sessionActionsHeight: CGFloat = 28
    static let sessionViewportHeight = 5 * (sessionCardHeight + sessionRowGap)
    static let settingsInset: CGFloat = 20
    static let settingsHubBarHeight: CGFloat = 38
    static let inboxCardHeight: CGFloat = 50
    static let cardInset: CGFloat = 12
    static let cardRadius: CGFloat = 10
    static let hubSegments = PillTrackGeometry(pillHeight: 22, pillRadius: 11)
    static let segmentRailHitHeight: CGFloat = 5
    static let segmentRailMinimumThumb: CGFloat = 12
    static let segmentFocusWidth: CGFloat = 2
    static let segmentSlideDuration: TimeInterval = 0.18
    static let controlHoverDuration: TimeInterval = 0.09
}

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
    static let secondaryText = adaptive(
        NSColor(srgbRed: 0.28, green: 0.29, blue: 0.31, alpha: 1),
        NSColor(srgbRed: 0.78, green: 0.79, blue: 0.82, alpha: 1))
    static let successText = adaptive(
        NSColor(srgbRed: 0.04, green: 0.43, blue: 0.16, alpha: 1),
        NSColor(srgbRed: 0.28, green: 0.85, blue: 0.44, alpha: 1))
    static let warningText = adaptive(
        NSColor(srgbRed: 0.61, green: 0.26, blue: 0.00, alpha: 1),
        NSColor(srgbRed: 1.00, green: 0.70, blue: 0.25, alpha: 1))
    static let dangerText = adaptive(
        NSColor(srgbRed: 0.74, green: 0.10, blue: 0.14, alpha: 1),
        NSColor(srgbRed: 1.00, green: 0.44, blue: 0.42, alpha: 1))
    static let infoText = adaptive(
        NSColor(srgbRed: 0.00, green: 0.34, blue: 0.75, alpha: 1),
        NSColor(srgbRed: 0.40, green: 0.74, blue: 1.00, alpha: 1))
    static let copiedFill = adaptive(
        NSColor(srgbRed: 0.04, green: 0.43, blue: 0.16, alpha: 0.14),
        NSColor(srgbRed: 0.19, green: 0.82, blue: 0.35, alpha: 0.22))
    static let copiedBorder = adaptive(
        NSColor(srgbRed: 0.04, green: 0.43, blue: 0.16, alpha: 0.34),
        NSColor(srgbRed: 0.19, green: 0.82, blue: 0.35, alpha: 0.45))
    static let warningFill = adaptive(
        NSColor(srgbRed: 0.64, green: 0.28, blue: 0.00, alpha: 0.14),
        NSColor(srgbRed: 1.00, green: 0.62, blue: 0.04, alpha: 0.18))
    // Warning chips use an opaque text-surface base, avoiding stacked tint losses.
    static let warningSurface = NSColor(name: nil) { appearance in
        var color = NSColor.clear
        appearance.performAsCurrentDrawingAppearance {
            let fill = warningFill.usingColorSpace(.sRGB)
            color = surfaceBackground.blended(withFraction: fill?.alphaComponent ?? 0,
                of: fill?.withAlphaComponent(1) ?? .clear) ?? surfaceBackground
        }
        return color
    }
    static let warningBorder = adaptive(
        NSColor(srgbRed: 0.64, green: 0.28, blue: 0.00, alpha: 0.32),
        NSColor(srgbRed: 1.00, green: 0.62, blue: 0.04, alpha: 0.40))
    static let surfaceBackground = adaptive(
        NSColor(srgbRed: 236/255, green: 239/255, blue: 243/255, alpha: 1),
        NSColor(srgbRed: 30/255, green: 32/255, blue: 36/255, alpha: 1))
    static let channelCardFill = NSColor.clear
    static let channelCardBorder = NSColor.separatorColor
    // Filled controls keep white titles, so their fill stays dark in either appearance.
    static let prominentFill = NSColor(srgbRed: 0, green: 87.0/255, blue: 191.0/255, alpha: 1)
    static let destructiveFill = NSColor(srgbRed: 189.0/255, green: 25.0/255, blue: 36.0/255, alpha: 1)
    // Give small status indicators headroom over the track's stacked hover tint.
    static func segmentInk(_ color: NSColor) -> NSColor {
        NSColor(name: nil) { appearance in
            let dark = appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
            var ink = color
            appearance.performAsCurrentDrawingAppearance {
                ink = color.blended(withFraction: 0.22, of: dark ? .white : .black) ?? color
            }
            return ink
        }
    }
    static let segmentFocus = infoText
    static let prominentPressedFill = NSColor(srgbRed: 0, green: 64.0/255, blue: 145.0/255, alpha: 1)
    static let destructivePressedFill = NSColor(srgbRed: 151.0/255, green: 20.0/255, blue: 29.0/255, alpha: 1)
    // Opaque badge fills guarantee white-symbol contrast in both appearances.
    static func badgeFill(_ name: String) -> NSColor {
        switch name.lowercased() {
        case "green", "human": return NSColor(srgbRed:0.04,green:0.43,blue:0.16,alpha:1)
        case "teal": return NSColor(srgbRed:0.00,green:0.45,blue:0.48,alpha:1)
        case "orange", "amber", "yellow": return NSColor(srgbRed:0.66,green:0.36,blue:0.00,alpha:1)
        case "red": return destructiveFill
        case "pink": return NSColor(srgbRed:0.72,green:0.18,blue:0.39,alpha:1)
        case "purple", "indigo": return NSColor(srgbRed:0.40,green:0.29,blue:0.72,alpha:1)
        case "gray": return NSColor(srgbRed:0.43,green:0.44,blue:0.46,alpha:1)
        default: return prominentFill
        }
    }
}

/// Project a menu chip relative to its Hub, without changing the clipboard address.
func menuAddressLabel(_ address: String, hub: String, fingerprintOnly: Bool = false) -> String {
    let prefix = hub + ":"
    let relative = !hub.isEmpty && address.hasPrefix(prefix) ? address.dropFirst(prefix.count) : address[...]
    if fingerprintOnly, let hash = relative.lastIndex(of: "#"), relative.index(after: hash) < relative.endIndex {
        return String(relative[hash...])
    }
    return String(relative)
}

/// Compact only the chip presentation; callers retain the full address for copying.
func compactAddressLabel(_ address: String, maxWidth: CGFloat, font: NSFont, paddingX: CGFloat,
                         leadingSymbol: String? = "doc.on.doc") -> String {
    func fits(_ title: String) -> Bool {
        MenuControl.intrinsicWidth(title, font: font, leadingSymbol: leadingSymbol, paddingX: paddingX) <= maxWidth
    }
    if fits(address) { return address }
    for count in stride(from: max(1, address.count - 1), through: 1, by: -1) {
        let text = String(address.prefix((count+1)/2)) + "…" + String(address.suffix(count/2))
        if fits(text) { return text }
    }
    return "…"
}

func sessionBranchSuffix(_ raw: String?) -> String {
    let branch = (raw ?? "").trimmedWhitespace
    return branch.isEmpty || branch == "HEAD" ? "" : " · \(branch)"
}

func normalizedSessionTitle(_ title: String, displayTitle: String?, useAppTitle: Bool?, appName: String) -> String {
    useAppTitle == true ? appName : displayTitle ?? title
}

func compactSessionPath(_ shortCwd: String, branchSuffix: String, maxWidth: CGFloat,
                        font: NSFont = .systemFont(ofSize: 10.5)) -> String {
    let full = shortCwd + branchSuffix
    guard measureTextWidth(full, font: font) > maxWidth else { return full }
    let segments = shortCwd.split(separator: "/")
    guard segments.count >= 3, let leaf = segments.last else { return full }
    let prefix = shortCwd.hasPrefix("~") ? "~/…/" : "/…/"
    let parentAndLeaf = prefix + segments.suffix(2).joined(separator: "/") + branchSuffix
    if measureTextWidth(parentAndLeaf, font: font) <= maxWidth { return parentAndLeaf }
    return prefix + leaf + branchSuffix
}

func measureWrappedHeight(_ text: String, width: CGFloat, font: NSFont,
                          lineBreakMode: NSLineBreakMode = .byWordWrapping) -> CGFloat {
    let label = NSTextField(wrappingLabelWithString: text)
    label.font = font
    label.lineBreakMode = lineBreakMode
    return label.measuredHeight(forWidth: width)
}

func cleanHostDisplay(_ raw: String) -> String {
    guard let suffix = raw.range(of: ".local", options: [.caseInsensitive, .anchored, .backwards]) else { return raw }
    return String(raw[..<suffix.lowerBound])
}
func diagnostic(_ message: String) {
    FileHandle.standardError.write(Data(("cito-ui: " + message + "\n").utf8))
}

func displayAttachments(_ attachments: [ChannelAttachment]) -> [ChannelAttachment] {
    var unique: [String: [String: ChannelAttachment]] = [:]
    for item in attachments where ["ACTIVE", "DISCONNECTED_RETAINED"].contains(item.availability) {
        let host = item.host_id.flatMap { $0.isEmpty ? nil : $0 }
        let identity = (item.location == "device" ? host ?? item.channel_id : item.channel_id ?? host)
            ?? "\(item.is_local ? "local" : "remote")|\(item.display_name)"
        if let old = unique[item.location]?[identity], (old.is_local ? 2 : 0) + (old.availability == "ACTIVE" ? 1 : 0) >= (item.is_local ? 2 : 0) + (item.availability == "ACTIVE" ? 1 : 0) { continue }
        unique[item.location, default: [:]][identity] = item
    }
    return unique.values.flatMap(\.values).sorted { ($0.location, $0.display_name) < ($1.location, $1.display_name) }
}

func inboxDeliveryDetail(_ attachments: [ChannelAttachment]) -> (summary: String, tooltip: String) {
    let displayed = displayAttachments(attachments)
    let external = displayed.filter { $0.location == "hub" }.map { cleanHostDisplay($0.display_name) }
    let devices = displayed.filter { $0.location == "device" }
    let local = devices.filter(\.is_local)
    let remote = devices.filter { !$0.is_local }
    let activity: String
    if remote.isEmpty {
        activity = local.isEmpty ? "Activity" : "Activity on this Mac"
    } else if !local.isEmpty {
        activity = "Activity · This Mac + \(remote.count) other \(remote.count == 1 ? "Mac" : "Macs")"
    } else {
        activity = "Activity · \(remote.count) \(remote.count == 1 ? "Mac" : "Macs")"
    }
    let full = external + ["Activity"] + (local + remote).map(\.display_name)
    return ((external + [activity]).joined(separator: " · "),
            full.joined(separator: " · ") + "\nExternal channels deliver alerts even when this Mac is offline.")
}

private enum ActivityDateFormatters {
    static let fractional: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter
    }()
    static let whole: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        return formatter
    }()
}

func activityDate(_ timestamp: String) -> Date? {
    ActivityDateFormatters.fractional.date(from: timestamp) ?? ActivityDateFormatters.whole.date(from: timestamp)
}

func relativeTime(_ timestamp: String) -> String {
    let date = activityDate(timestamp)
    guard let date = date else { return "Just now" }
    let seconds = max(0, Date().timeIntervalSince(date))
    if seconds < 60 { return "Just now" }
    if seconds < 3600 { return "\(Int(seconds / 60))m ago" }
    if seconds < 86400 { return "\(Int(seconds / 3600))h ago" }
    return "\(Int(seconds / 86400))d ago"
}
