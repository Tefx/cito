import AppKit
import SwiftUI

// Semantic ink and opaque tint pairs are independent of the material behind them.
enum CitoTone: CaseIterable { case success, warning, danger, accent, muted }

enum CitoTokens {
    struct Palette {
        let ink: NSColor
        let surface: NSColor
        let outline: NSColor
        var foreground: Color { Color(nsColor: ink) }
        var background: Color { Color(nsColor: surface) }
        var border: Color { Color(nsColor: outline) }
    }

    private static func rgb(_ value: UInt32) -> NSColor {
        NSColor(srgbRed: CGFloat(value >> 16) / 255, green: CGFloat((value >> 8) & 255) / 255,
                blue: CGFloat(value & 255) / 255, alpha: 1)
    }

    private static func adaptive(_ light: UInt32, _ dark: UInt32) -> NSColor {
        let light = rgb(light), dark = rgb(dark)
        return NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? dark : light
        }
    }

    private static let palettes: [CitoTone: Palette] = [
        .success: .init(ink: adaptive(0x086526, 0x72DB92), surface: adaptive(0xE2F2E6, 0x1B3627), outline: adaptive(0x3F7950, 0x5ABB77)),
        .warning: .init(ink: adaptive(0x873900, 0xFFC572), surface: adaptive(0xFFF0DA, 0x42301A), outline: adaptive(0x9A6326, 0xD8A054)),
        .danger: .init(ink: adaptive(0xAD202B, 0xFFA09C), surface: adaptive(0xFBE5E5, 0x44272A), outline: adaptive(0xA9575F, 0xDF7775)),
        .accent: .init(ink: adaptive(0x004CA6, 0x8ACBFF), surface: adaptive(0xE3EEFC, 0x20364D), outline: adaptive(0x4C79AA, 0x65A8DD)),
        .muted: .init(ink: adaptive(0x474A4F, 0xC7C9D1), surface: adaptive(0xECEFF3, 0x26282D), outline: adaptive(0x6E747E, 0x9298A3))
    ]

    static func palette(_ tone: CitoTone) -> Palette { palettes[tone]! }
    static func foreground(_ tone: CitoTone) -> Color { palette(tone).foreground }
    static func background(_ tone: CitoTone) -> Color { palette(tone).background }
    static func border(_ tone: CitoTone) -> Color { palette(tone).border }

    static func badgeFill(tint: String?) -> Color {
        let color: UInt32 = switch tint?.trimmedWhitespace.lowercased() {
        case "green", "success": 0x086526
        case "teal": 0x006B70
        case "orange", "amber", "yellow", "warning": 0x945000
        case "red", "danger": 0xAD202B
        case "pink": 0xA52956
        case "purple", "indigo": 0x6247AB
        case "blue", "accent": 0x004CA6
        default: 0x505663
        }
        return Color(nsColor: rgb(color))
    }

    enum Spacing {
        static let tiny: CGFloat = 4
        static let small: CGFloat = 8
        static let medium: CGFloat = 12
        static let large: CGFloat = 16
        static let page: CGFloat = 20
    }
    static let title: Font = .title3.weight(.semibold)
    static let body: Font = .body
    static let secondary: Font = .callout
    static let meta: Font = .caption
    static func tabular(_ font: Font = meta) -> Font { font.monospacedDigit() }
    static let secondaryInk = adaptive(0x474A4F, 0xC7C9D1)
}

/// Process-local URL cache. An icon path is stable for the lifetime of the process.
/// Cache misses (including absent files) are loaded off the main actor and never in a view body.
@MainActor
final class CitoEntityIconCache {
    static let shared = CitoEntityIconCache()
    private enum Entry { case image(NSImage), missing }
    private var entries: [URL: Entry] = [:]
    private var recency: [URL] = []
    private struct Load {
        let id = UUID()
        let task: Task<Data?, Never>
    }
    private var loads: [URL: Load] = [:]
    private let capacity: Int

    init(capacity: Int = 64) { self.capacity = max(1, capacity) }

    func image(at path: String?) async -> NSImage? {
        guard let path, path.hasPrefix("/") else { return nil }
        let url = URL(fileURLWithPath: path).standardizedFileURL
        if let entry = entries[url] {
            touch(url)
            if case .image(let image) = entry { return image }
            return nil
        }
        let load: Load
        if let pending = loads[url] { load = pending }
        else {
            load = .init(task: Task.detached(priority: .utility) { try? Data(contentsOf: url) })
            loads[url] = load
        }
        let data = await load.task.value
        // An earlier waiter may already have installed the decoded image.
        if let entry = entries[url] {
            touch(url)
            if case .image(let image) = entry { return image }
            return nil
        }
        let image = data.flatMap(NSImage.init(data:))
        guard loads[url]?.id == load.id else { return image }
        loads[url] = nil
        entries[url] = image.map(Entry.image) ?? .missing
        touch(url)
        if recency.count > capacity { entries[recency.removeFirst()] = nil }
        return image
    }

    private func touch(_ url: URL) {
        recency.removeAll { $0 == url }
        recency.append(url)
    }
}

@MainActor
struct CitoEntityIcon: View {
    let iconPath: String?
    let title: String
    var tint: String? = nil
    var systemImage: String? = nil
    var size: CGFloat = 24
    @State private var loaded: (path: String, image: NSImage)?

    var body: some View {
        Group {
            if let loaded, loaded.path == iconPath {
                Image(nsImage: loaded.image).resizable().scaledToFit()
            } else {
                ZStack {
                    RoundedRectangle(cornerRadius: size / 4, style: .continuous).fill(CitoTokens.badgeFill(tint: tint))
                    if let systemImage { Image(systemName: systemImage) }
                    else {
                        let initials = displayInitials(title)
                        if initials.isEmpty { Image(systemName: "person.crop.square") }
                        else { Text(verbatim: initials) }
                    }
                }.font(.system(size: size * 0.44, weight: .semibold)).foregroundStyle(.white)
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
        .task(id: iconPath) {
            let path = iconPath
            let image = await CitoEntityIconCache.shared.image(at: path)
            guard !Task.isCancelled else { return }
            loaded = path.flatMap { path in image.map { (path, $0) } }
        }
    }
}

struct CitoStatusPill: View {
    let tone: CitoTone
    let text: String

    var body: some View {
        let palette = CitoTokens.palette(tone)
        let shape = RoundedRectangle(cornerRadius: 8, style: .continuous)
        HStack(spacing: CitoTokens.Spacing.tiny) {
            Circle().frame(width: 6, height: 6).accessibilityHidden(true)
            Text(verbatim: text).font(CitoTokens.tabular().weight(.semibold))
        }
        .foregroundStyle(palette.foreground)
        .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
        .background(palette.background, in: shape)
        .overlay { shape.strokeBorder(palette.border).allowsHitTesting(false) }
    }
}

struct CitoSettingsPage<Content: View>: View {
    @ViewBuilder let content: () -> Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.large, content: content)
                .frame(maxWidth: 640, alignment: .leading)
                .padding(CitoTokens.Spacing.page)
                .frame(maxWidth: .infinity)
        }
    }
}

struct CitoSection<Trailing: View, Content: View>: View {
    let title: String
    var subtitle: String? = nil
    @ViewBuilder let trailing: () -> Trailing
    @ViewBuilder let content: () -> Content

    init(title: String, subtitle: String? = nil, @ViewBuilder trailing: @escaping () -> Trailing = { EmptyView() },
         @ViewBuilder content: @escaping () -> Content) {
        self.title = title
        self.subtitle = subtitle
        self.trailing = trailing
        self.content = content
    }

    var body: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            HStack(alignment: .firstTextBaseline, spacing: CitoTokens.Spacing.small) {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    Text(verbatim: title).font(CitoTokens.title).accessibilityAddTraits(.isHeader)
                    if let subtitle { Text(verbatim: subtitle).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary) }
                }
                Spacer(minLength: 0)
                trailing()
            }
            content()
        }
    }
}

struct CitoCard<Content: View>: View {
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    var tone: CitoTone? = nil
    @ViewBuilder let content: () -> Content

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small, content: content)
            .padding(CitoTokens.Spacing.medium)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(tone.map { AnyShapeStyle(CitoTokens.background($0)) }
                ?? NativeSurfaceTokens.background(reduceTransparency: reduceTransparency), in: shape)
            .overlay { shape.strokeBorder(tone.map(CitoTokens.border) ?? Color(nsColor: .separatorColor)).allowsHitTesting(false) }
    }
}

struct CitoInlineRow<Leading: View, Trailing: View>: View {
    let title: String
    var subtitle: String? = nil
    @ViewBuilder let leading: () -> Leading
    @ViewBuilder let trailing: () -> Trailing

    init(title: String, subtitle: String? = nil, @ViewBuilder leading: @escaping () -> Leading = { EmptyView() },
         @ViewBuilder trailing: @escaping () -> Trailing = { EmptyView() }) {
        self.title = title
        self.subtitle = subtitle
        self.leading = leading
        self.trailing = trailing
    }

    var body: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            leading()
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                Text(verbatim: title).font(CitoTokens.body.weight(.medium))
                if let subtitle { Text(verbatim: subtitle).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary) }
            }
            Spacer(minLength: 0)
            trailing()
        }
    }
}

struct CitoOverflowMenu<Content: View>: View {
    var label = "More actions"
    @ViewBuilder let content: () -> Content

    var body: some View {
        Menu(content: content) { Image(systemName: "ellipsis").accessibilityLabel(Text(verbatim: label)) }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
    }
}

struct CitoActionBar<Leading: View, Trailing: View>: View {
    @ViewBuilder let leading: () -> Leading
    @ViewBuilder let trailing: () -> Trailing

    init(@ViewBuilder leading: @escaping () -> Leading = { EmptyView() }, @ViewBuilder trailing: @escaping () -> Trailing) {
        self.leading = leading
        self.trailing = trailing
    }

    var body: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            leading()
            Spacer(minLength: 0)
            trailing()
        }.padding(.vertical, CitoTokens.Spacing.small)
    }
}

@MainActor
struct CitoCopyableValue: View {
    let value: String
    let key: CopyFeedbackKey
    @ObservedObject var feedback: CopyFeedback
    var copy: (() -> Bool)? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            HStack(spacing: CitoTokens.Spacing.small) {
                Text(verbatim: value).font(CitoTokens.meta.monospaced()).textSelection(.enabled)
                Spacer(minLength: 0)
                Button(feedback.result(for: key) == .copied ? "Copied" : "Copy") {
                    feedback.perform(key) { copy?() ?? copyToPasteboard(value) }
                }
            }
            if feedback.result(for: key) == .failed {
                Text("Could not copy automatically. Select and copy the value above.")
                    .font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary)
            }
        }
    }
}

struct CitoBanner: View {
    struct Action { let title: String; let perform: () -> Void }
    let tone: CitoTone
    let message: String
    var primary: Action? = nil
    var secondary: Action? = nil

    private var symbol: String {
        switch tone {
        case .success: "checkmark.circle"
        case .warning: "exclamationmark.triangle"
        case .danger: "exclamationmark.circle"
        case .accent, .muted: "info.circle"
        }
    }

    var body: some View {
        let palette = CitoTokens.palette(tone)
        let shape = RoundedRectangle(cornerRadius: 8, style: .continuous)
        HStack(alignment: .firstTextBaseline, spacing: CitoTokens.Spacing.small) {
            Image(systemName: symbol).accessibilityHidden(true)
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
                // On macOS 27 selectable text inserted into a hidden Settings
                // window can reopen upside down. Keep diagnostics copyable
                // without installing a selectable text view in the banner.
                Text(verbatim: message)
                    .contextMenu { Button("Copy Message") { copyToPasteboard(message) } }
                if primary != nil || secondary != nil {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: CitoTokens.Spacing.small) { actions }
                        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) { actions }
                    }
                }
            }
        }.font(CitoTokens.secondary).foregroundStyle(palette.foreground)
            .frame(maxWidth: .infinity, alignment: .leading).padding(CitoTokens.Spacing.medium)
            .background(palette.background, in: shape)
            .overlay { shape.strokeBorder(palette.border).allowsHitTesting(false) }
    }

    @ViewBuilder private var actions: some View {
        if let primary { Button(primary.title, action: primary.perform).buttonStyle(.borderedProminent) }
        if let secondary {
            Button(action: secondary.perform) {
                Text(verbatim: secondary.title).foregroundStyle(CitoTokens.foreground(tone))
            }.buttonStyle(.borderless)
        }
    }
}

struct CitoEmptyState: View {
    let icon: String
    let title: String
    let description: String
    var action: CitoBanner.Action? = nil

    var body: some View {
        VStack(spacing: CitoTokens.Spacing.small) {
            Image(systemName: icon).font(.title2).foregroundStyle(NativeSurfaceTokens.secondary).accessibilityHidden(true)
            Text(verbatim: title).font(CitoTokens.title).accessibilityAddTraits(.isHeader)
            Text(verbatim: description).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
            if let action { Button(action.title, action: action.perform) }
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity).padding(CitoTokens.Spacing.page)
    }
}
