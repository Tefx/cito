import AppKit
import SwiftUI

enum CitoTone: CaseIterable { case success, warning, danger, accent, muted }

/// Opaque system-appearance surfaces, with independent ink and fill roles.
enum CitoPalette {
    static let canvas = adaptive(0xFAF9F6, 0x171615)
    static let card = adaptive(0xFFFFFF, 0x201F1D)
    static let inset = adaptive(0xF2EFEA, 0x292724)
    static var hairline: NSColor { CitoTokens.hairlineInk }
    static let primaryFill = adaptive(0x2563EB, 0x3B82F6)
    static let primaryInk = adaptive(0xFFFFFF, 0x171615)

    /// For a non-text state mark. Use `CitoTokens.foreground` for adjacent text.
    static func mark(_ tone: CitoTone) -> NSColor {
        switch tone {
        case .accent: primaryFill
        case .success: adaptive(0x16A34A, 0x22C55E)
        case .warning: adaptive(0xD97706, 0xF59E0B)
        case .danger: adaptive(0xDC2626, 0xEF4444)
        case .muted: CitoTokens.secondaryInk
        }
    }

    fileprivate static func rgb(_ value: UInt32, alpha: CGFloat = 1) -> NSColor {
        NSColor(srgbRed: CGFloat(value >> 16) / 255, green: CGFloat((value >> 8) & 255) / 255,
                blue: CGFloat(value & 255) / 255, alpha: alpha)
    }

    fileprivate static func adaptive(_ light: UInt32, _ dark: UInt32, alpha: CGFloat = 1) -> NSColor {
        let light = rgb(light, alpha: alpha), dark = rgb(dark, alpha: alpha)
        return NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua ? dark : light
        }
    }
}

enum CitoTokens {
    struct Palette {
        let ink: NSColor
        let surface: NSColor
        let outline: NSColor
        var foreground: Color { Color(nsColor: ink) }
        var background: Color { Color(nsColor: surface) }
        var border: Color { Color(nsColor: outline) }
    }

    private static let palettes: [CitoTone: Palette] = {
        func pair(_ ink: (UInt32, UInt32), _ surface: (UInt32, UInt32), _ outline: (UInt32, UInt32)) -> Palette {
            .init(ink: CitoPalette.adaptive(ink.0, ink.1), surface: CitoPalette.adaptive(surface.0, surface.1),
                  outline: CitoPalette.adaptive(outline.0, outline.1))
        }
        return [
            .success: pair((0x086526, 0x72DB92), (0xE2F2E6, 0x1B3627), (0x3F7950, 0x5ABB77)),
            .warning: pair((0x873900, 0xFFC572), (0xFFF0DA, 0x42301A), (0x9A6326, 0xD8A054)),
            .danger: pair((0xAD202B, 0xFFA09C), (0xFBE5E5, 0x44272A), (0xA9575F, 0xDF7775)),
            .accent: pair((0x204FC2, 0x93B9FF), (0xE9EFFD, 0x232F48), (0x4C72C3, 0x679AF3)),
            .muted: pair((0x514D48, 0xC9C3B9), (0xECE8E1, 0x302E2A), (0x736C63, 0x9B958D))
        ]
    }()

    static func palette(_ tone: CitoTone) -> Palette { palettes[tone]! }
    static var danger: Palette { palette(.danger) }
    static var urgentApprovalBadge: Palette { danger }
    static let approvalUrgencyInterval: TimeInterval = 60

    static func isUrgent(expiresAt: Date, now: Date) -> Bool {
        expiresAt > now && expiresAt.timeIntervalSince(now) < approvalUrgencyInterval
    }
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
        case "blue", "accent": 0x2563EB
        default: 0x514D48
        }
        return Color(nsColor: CitoPalette.rgb(color))
    }

    enum Spacing {
        static let tiny: CGFloat = 4
        static let small: CGFloat = 8
        static let medium: CGFloat = 12
        static let large: CGFloat = 16
        static let page: CGFloat = 20
    }
    enum Radius {
        static let checkbox: CGFloat = 3
        static let field: CGFloat = 6
        static let card: CGFloat = 10
        static let editorial: CGFloat = 12
    }
    static let hairlineInk = CitoPalette.adaptive(0x000000, 0xFFFFFF, alpha: 0.08)
    static let hairline = Color(nsColor: hairlineInk)
    static let strokeWidth: CGFloat = 1
    struct Hairline: View {
        var axis: Axis = .horizontal

        var body: some View {
            Rectangle().fill(hairline)
                .frame(width: axis == .vertical ? strokeWidth : nil, height: axis == .horizontal ? strokeWidth : nil)
                .accessibilityHidden(true)
        }
    }
    static let surfaceMaterial: Material = .regularMaterial
    static let surfaceBackground = Color(nsColor: CitoPalette.canvas)
    static let primary = Color.primary
    static let fieldSurface = Color(nsColor: CitoPalette.adaptive(0xFFFFFF, 0x1A1917))
    static var fieldOutline: NSColor { palette(.muted).outline }
    static var fieldFocusOutline: NSColor { CitoPalette.primaryFill }
    static var checkboxFill: NSColor { palette(.success).ink }
    static var checkboxCheckmark: NSColor { CitoPalette.primaryInk }
    static let uiSize: CGFloat = 13
    static let primaryTextSize: CGFloat = 17
    static let readerHeadingSize: CGFloat = 21
    static let title: Font = .system(size: 18, weight: .semibold)
    static let questionSize: CGFloat = 20
    static let question: Font = .system(size: questionSize, weight: .semibold)
    static let readerSize: CGFloat = 16
    static let reading: Font = .system(size: readerSize)
    static let body: Font = .system(size: uiSize)
    static let sessionTitle = Font.system(size: uiSize, weight: .regular)
    static let deviceHeader = Font.system(size: uiSize, weight: .semibold)
    static var selectedSegment: Palette { palette(.accent) }
    static let secondary: Font = .system(size: 12)
    static let meta: Font = .system(size: 11)
    static func tabular(_ font: Font = meta) -> Font { font.monospacedDigit() }
    static let opaqueValue: Font = .system(size: 11, design: .monospaced)
    static var secondaryInk: NSColor { palette(.muted).ink }
    static func fieldPrompt(_ title: String) -> Text {
        Text(verbatim: title).foregroundColor(foreground(.muted))
    }

    static let readingLineHeight: CGFloat = 1.55
    static let readingMeasure: CGFloat = 64 * ("0" as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: readerSize)]).width
    static let sidebarWidth: CGFloat = 184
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

/// The binding remains authoritative even for policies applied asynchronously.
struct CitoSegmentedPicker<Value: Hashable>: View {
    let label: String
    let options: [Value]
    @Binding var selection: Value
    let title: (Value) -> String
    @Environment(\.isEnabled) private var enabled
    @Environment(\.layoutDirection) private var direction

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options, id: \.self) { option in
                Button(title(option)) { choose(option) }
                    .buttonStyle(CitoSegmentStyle(selected: selection == option))
                    .focusable(false)
                    .accessibilityAddTraits(selection == option ? .isSelected : [])
            }
        }.padding(2)
            .background(Color(nsColor: CitoPalette.inset), in: RoundedRectangle(cornerRadius: 6))
            .focusable(enabled)
            .onMoveCommand { movement in
                guard enabled, let index = options.firstIndex(of: selection),
                      movement == .left || movement == .right else { return }
                let forward = (movement == .right) == (direction == .leftToRight)
                let next = index + (forward ? 1 : -1)
                guard options.indices.contains(next) else { return }
                choose(options[next])
            }
            .accessibilityRepresentation {
                Picker(label, selection: $selection) {
                    ForEach(options, id: \.self) { Text(verbatim: title($0)).tag($0) }
                }.pickerStyle(.segmented).labelsHidden()
            }
    }

    private func choose(_ value: Value) {
        if enabled && selection != value { selection = value }
    }
}

private struct CitoSegmentStyle: ButtonStyle {
    let selected: Bool
    @Environment(\.isEnabled) private var enabled
    @Environment(\.controlSize) private var size

    func makeBody(configuration: Configuration) -> some View {
        let palette = CitoTokens.selectedSegment
        let shape = RoundedRectangle(cornerRadius: 4)
        let highlighted = selected || (enabled && configuration.isPressed)
        configuration.label.font((size == .small ? CitoTokens.secondary : CitoTokens.body).weight(selected ? .semibold : .regular))
            .fixedSize()
            .padding(.horizontal, CitoTokens.Spacing.small)
            .frame(minWidth: 42, minHeight: size == .small ? 18 : 24)
            .foregroundStyle(highlighted ? palette.foreground : CitoTokens.foreground(.muted))
            .background(highlighted ? palette.background : .clear, in: shape)
            .overlay { if highlighted { shape.strokeBorder(palette.border).allowsHitTesting(false) } }
            .contentShape(shape)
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

private struct SettingsScrollStoreKey: EnvironmentKey {
    static let defaultValue: SettingsStore? = nil
}

extension EnvironmentValues {
    var settingsScrollStore: SettingsStore? {
        get { self[SettingsScrollStoreKey.self] }
        set { self[SettingsScrollStoreKey.self] = newValue }
    }
}

@MainActor
struct CitoSettingsPage<Content: View>: View {
    @Environment(\.settingsScrollStore) private var store
    @ViewBuilder let content: () -> Content

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.large, content: content)
                .frame(maxWidth: 640, alignment: .leading)
                .padding(CitoTokens.Spacing.page)
                .frame(maxWidth: .infinity)
                .background {
                    if let store, store.tab != .updates {
                        SettingsScrollAnchor(store: store, tab: store.tab)
                            .id(store.tab).frame(width: 0, height: 0).accessibilityHidden(true)
                    }
                }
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
                    if let subtitle { Text(verbatim: subtitle).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted)) }
                }
                Spacer(minLength: 0)
                trailing()
            }
            content()
        }
    }
}

struct CitoCard<Content: View>: View {
    var tone: CitoTone?
    private let header: AnyView?
    private let fillsRow: Bool
    @ViewBuilder let content: () -> Content

    init(tone: CitoTone? = nil, fillsRow: Bool = false, @ViewBuilder content: @escaping () -> Content) {
        self.tone = tone
        self.header = nil
        self.fillsRow = fillsRow
        self.content = content
    }

    init<Header: View>(tone: CitoTone? = nil, @ViewBuilder header: () -> Header, @ViewBuilder content: @escaping () -> Content) {
        self.tone = tone
        self.header = AnyView(header())
        self.fillsRow = false
        self.content = content
    }

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.card, style: .continuous)
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            header
            content()
        }
        .padding(CitoTokens.Spacing.medium)
        .frame(maxWidth: .infinity, maxHeight: fillsRow ? .infinity : nil, alignment: .topLeading)
        .background(tone.map(CitoTokens.background) ?? Color(nsColor: CitoPalette.card), in: shape)
        .overlay { shape.strokeBorder(Color(nsColor: CitoPalette.hairline)).allowsHitTesting(false) }
    }
}

/// A vertical stack with one optional height-flexible child (typically a
/// ScrollView). Other children keep their intrinsic height and stay mounted.
struct CitoFittedHeightLayout: Layout {
    var maxHeight: CGFloat = .infinity

    private struct FlexibleHeight: LayoutValueKey { static let defaultValue = false }

    static func flexible<Content: View>(_ content: Content) -> some View {
        content.layoutValue(key: FlexibleHeight.self, value: true)
    }

    private func measure(_ subviews: Subviews, width: CGFloat?, limit: CGFloat) -> (width: CGFloat, heights: [CGFloat]) {
        let sizes = subviews.map { $0.sizeThatFits(.init(width: width, height: nil)) }
        var heights = sizes.map(\.height)
        if let index = subviews.firstIndex(where: { $0[FlexibleHeight.self] }) {
            let chrome = heights.indices.reduce(CGFloat.zero) { $0 + ($1 == index ? 0 : heights[$1]) }
            heights[index] = min(heights[index], max(0, limit - chrome))
        }
        return (width ?? sizes.map(\.width).max() ?? 0, heights)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width.flatMap { $0.isFinite ? $0 : nil }
        let fit = measure(subviews, width: width, limit: min(maxHeight, proposal.height ?? .infinity))
        return .init(width: fit.width, height: fit.heights.reduce(0, +))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let fit = measure(subviews, width: bounds.width, limit: min(maxHeight, bounds.height))
        var y = bounds.minY
        for (subview, height) in zip(subviews, fit.heights) {
            subview.place(at: .init(x: bounds.midX, y: y), anchor: .top,
                          proposal: .init(width: bounds.width, height: height))
            y += height
        }
    }
}

@MainActor
enum CitoContentSizing {
    /// Measure an already configured host before presenting its popover or sheet.
    static func fittedSize<Content: View>(of host: NSHostingController<Content>, width: CGFloat,
                                          minHeight: CGFloat = 0, maxHeight: CGFloat) -> NSSize {
        let size = host.sizeThatFits(in: .init(width: width, height: maxHeight))
        return .init(width: width, height: min(maxHeight, max(minHeight, ceil(size.height))))
    }
}

/// The caller supplies the interactive header, including any disclosure action.
struct CitoCollapsibleCard<Header: View, Content: View>: View {
    let isExpanded: Bool
    var bottomInset: CGFloat = CitoTokens.Spacing.small
    @ViewBuilder let header: () -> Header
    @ViewBuilder let content: () -> Content

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.card, style: .continuous)
        VStack(alignment: .leading, spacing: 0) {
            header().frame(height: 32)
            if isExpanded { content().padding(.bottom, bottomInset) }
        }
        .padding(.horizontal, CitoTokens.Spacing.medium)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(nsColor: CitoPalette.card), in: shape)
        .overlay { shape.strokeBorder(Color(nsColor: CitoPalette.hairline)).allowsHitTesting(false) }
    }
}

struct CitoFilterMenu<Content: View>: View {
    let title: String
    let accessibilityTitle: String
    let isActive: Bool
    // The legacy Workspace wrapper already owns a fill. Once that fill is
    // removed, opt in here; do not apply a second background at the call site.
    var showsActiveBackground = false
    @ViewBuilder let content: () -> Content

    var body: some View {
        let pill = RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
        Menu(content: content) {
            Text(verbatim: title).lineLimit(1)
                .font(CitoTokens.secondary.weight(isActive ? .semibold : .regular))
                .foregroundStyle(CitoTokens.foreground(isActive ? .accent : .muted))
        }
        .menuStyle(.borderlessButton).controlSize(.small)
        .padding(.horizontal, showsActiveBackground ? CitoTokens.Spacing.tiny : 0)
        .padding(.vertical, CitoTokens.Spacing.tiny)
        .background(isActive && showsActiveBackground ? CitoTokens.background(.accent) : .clear, in: pill)
        .overlay {
            if isActive { pill.strokeBorder(CitoTokens.border(.accent), lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
        }
        .accessibilityLabel(Text(verbatim: accessibilityTitle))
        .accessibilityValue(Text(verbatim: title))
    }
}

/// SwiftUI's Section headers use AppKit's faint disabled ink. Give headings
/// their own static label while letting NSMenu track and dispatch every choice.
struct CitoSectionedFilterMenu<Value: Hashable>: NSViewRepresentable {
    let title: String
    let accessibilityTitle: String
    let isActive: Bool
    let reset: CitoFilterMenuModel<Value>.Choice
    let sections: [CitoFilterMenuModel<Value>.Section]
    let selected: Value
    let select: (Value) -> Void

    final class Coordinator: NSObject, NSMenuDelegate {
        var populate: ((NSMenu, Coordinator) -> Void)?

        func menuNeedsUpdate(_ menu: NSMenu) {
            // Leave the hidden pull-down title alone. Snapshot fresh choices at
            // the start of tracking, not on each background SwiftUI update.
            while menu.numberOfItems > 1 { menu.removeItem(at: menu.numberOfItems - 1) }
            populate?(menu, self)
        }

        @objc func choose(_ sender: NSMenuItem) {
            (sender.representedObject as? () -> Void)?()
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator() }

    func makeNSView(context: Context) -> NSPopUpButton {
        let button = NSPopUpButton(frame: .zero, pullsDown: true)
        button.isBordered = false
        button.controlSize = .small
        button.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.addItem(NSMenuItem()) // Pull-down's hidden title item.
        menu.delegate = context.coordinator
        button.menu = menu
        return button
    }

    func updateNSView(_ button: NSPopUpButton, context: Context) {
        button.font = .systemFont(ofSize: 12, weight: isActive ? .semibold : .regular)
        button.setAccessibilityLabel(accessibilityTitle)
        button.setAccessibilityValue(title)
        context.coordinator.populate = addChoices
        if let titleItem = button.menu?.item(at: 0), titleItem.title != title {
            titleItem.title = title
            button.synchronizeTitleAndSelectedItem()
        }
    }

    func addChoices(to menu: NSMenu, target: Coordinator) {
        func addChoice(_ choice: CitoFilterMenuModel<Value>.Choice) {
            let item = menu.addItem(withTitle: choice.title, action: #selector(Coordinator.choose(_:)), keyEquivalent: "")
            item.target = target
            item.representedObject = { select(choice.id) }
            item.state = choice.id == selected ? .on : .off
        }
        addChoice(reset)
        for section in sections {
            menu.addItem(.separator())
            if let title = section.title { menu.addItem(Self.heading(title)) }
            section.choices.forEach(addChoice)
        }
    }

    private static func heading(_ title: String) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.isEnabled = false
        let label = NSTextField(labelWithString: title)
        label.font = .systemFont(ofSize: 11, weight: .semibold)
        label.textColor = .labelColor
        let size = label.fittingSize
        let inset: CGFloat = 14
        label.frame = .init(x: inset, y: 2, width: size.width, height: size.height)
        let row = NSView(frame: .init(x: 0, y: 0, width: size.width + 2 * inset, height: size.height + 4))
        row.addSubview(label)
        item.view = row
        return item
    }
}

struct CitoHelpButton: View {
    let title: String
    let explanation: String
    let consequence: String
    @State private var isPresented = false

    var body: some View {
        Button { isPresented.toggle() } label: {
            Image(systemName: "questionmark.circle")
                .font(.system(size: 13)).foregroundStyle(CitoTokens.foreground(.muted))
                .frame(width: 24, height: 24).contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .accessibilityLabel(Text(verbatim: "Help: \(title)"))
        .help(title)
        .popover(isPresented: $isPresented, arrowEdge: .bottom) { popoverContent }
    }

    var popoverContent: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.small) {
            Text(verbatim: title).font(CitoTokens.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
            Text(verbatim: explanation)
            Text(verbatim: consequence).foregroundStyle(CitoTokens.foreground(.muted))
        }
        .font(CitoTokens.secondary)
        .fixedSize(horizontal: false, vertical: true)
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(CitoTokens.Spacing.large)
        .frame(width: 260)
        .background(Color(nsColor: CitoPalette.card))
    }
}

struct CitoInlineRow<Leading: View, Trailing: View>: View {
    let title: String
    var subtitle: String? = nil
    var showsSeparator = false
    @ViewBuilder let leading: () -> Leading
    @ViewBuilder let trailing: () -> Trailing

    init(title: String, subtitle: String? = nil, showsSeparator: Bool = false,
         @ViewBuilder leading: @escaping () -> Leading = { EmptyView() },
         @ViewBuilder trailing: @escaping () -> Trailing = { EmptyView() }) {
        self.title = title
        self.subtitle = subtitle
        self.showsSeparator = showsSeparator
        self.leading = leading
        self.trailing = trailing
    }

    var body: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            leading()
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                Text(verbatim: title).font(CitoTokens.body.weight(.medium))
                if let subtitle { Text(verbatim: subtitle).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted)) }
            }
            Spacer(minLength: 0)
            trailing()
        }
        .overlay(alignment: .bottom) {
            if showsSeparator {
                Rectangle().fill(Color(nsColor: CitoPalette.hairline)).frame(height: 1)
                    .padding(.horizontal, CitoTokens.Spacing.small).allowsHitTesting(false).accessibilityHidden(true)
            }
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

    private let verticalPadding: CGFloat

    init(verticalPadding: CGFloat = CitoTokens.Spacing.small, @ViewBuilder leading: @escaping () -> Leading = { EmptyView() },
         @ViewBuilder trailing: @escaping () -> Trailing) {
        self.verticalPadding = verticalPadding
        self.leading = leading
        self.trailing = trailing
    }

    var body: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            leading()
            Spacer(minLength: 0)
            trailing()
        }.padding(.vertical, verticalPadding)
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
                Text(verbatim: value).font(CitoTokens.opaqueValue).textSelection(.enabled)
                Spacer(minLength: 0)
                Button(feedback.result(for: key) == .copied ? "Copied" : "Copy") {
                    feedback.perform(key) { copy?() ?? copyToPasteboard(value) }
                }
            }
            if feedback.result(for: key) == .failed {
                Text("Could not copy automatically. Select and copy the value above.")
                    .font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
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
                    HStack(spacing: CitoTokens.Spacing.small) { actions }
                }
            }
        }.font(CitoTokens.secondary).foregroundStyle(palette.foreground)
            .frame(maxWidth: .infinity, alignment: .leading).padding(CitoTokens.Spacing.medium)
            .background(palette.background, in: shape)
            .overlay { shape.strokeBorder(palette.border).allowsHitTesting(false) }
    }

    @ViewBuilder private var actions: some View {
        if let primary { Button(primary.title, action: primary.perform).buttonStyle(CitoPrimaryActionStyle()) }
        if let secondary {
            Button(secondary.title, action: secondary.perform).buttonStyle(CitoGhostActionStyle(tone: tone))
        }
    }
}

struct CitoPrimaryActionStyle: ButtonStyle {
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label.font(CitoTokens.body.weight(.semibold))
            .fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, CitoTokens.Spacing.medium).padding(.vertical, CitoTokens.Spacing.tiny)
            .frame(minHeight: 28)
            .foregroundStyle(enabled ? Color(nsColor: CitoPalette.primaryInk) : CitoTokens.foreground(.muted))
            .background(enabled ? Color(nsColor: CitoPalette.primaryFill) : CitoTokens.background(.muted),
                        in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .overlay {
                if enabled && configuration.isPressed {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .strokeBorder(Color(nsColor: CitoPalette.primaryInk), lineWidth: 1).allowsHitTesting(false)
                }
            }
    }
}

struct CitoGhostActionStyle: ButtonStyle {
    @Environment(\.isEnabled) private var enabled
    var tone: CitoTone = .muted

    func makeBody(configuration: Configuration) -> some View {
        configuration.label.font(CitoTokens.body.weight(.medium)).fixedSize(horizontal: false, vertical: true)
            .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
            .foregroundStyle(CitoTokens.foreground(enabled ? tone : .muted))
            .opacity(enabled ? 1 : 0.55)
            .background(configuration.isPressed ? Color(nsColor: CitoPalette.inset) : .clear,
                        in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .contentShape(Rectangle())
    }
}

/// Keep the state mark legible on warm cards as well as inactive native hosts.
/// The accessibility representation remains a platform toggle, not a push button.
struct CitoToggleStyle: ToggleStyle {
    enum Shape { case checkbox, slider }
    let shape: Shape
    var showsLabel = true
    @Environment(\.isEnabled) private var enabled
    @Environment(\.colorScheme) private var scheme

    func makeBody(configuration: Configuration) -> some View {
        let ink = CitoTokens.foreground(configuration.isOn ? .success : .muted)
        let inverse = scheme == .dark ? Color(nsColor: CitoPalette.canvas) : .white
        return Button { configuration.isOn.toggle() } label: {
            HStack(spacing: CitoTokens.Spacing.tiny) {
                if shape == .checkbox {
                    let box = RoundedRectangle(cornerRadius: CitoTokens.Radius.checkbox)
                    if configuration.isOn {
                        box.fill(Color(nsColor: CitoTokens.checkboxFill))
                            .overlay {
                                Image(systemName: "checkmark").font(.system(size: 9, weight: .bold))
                                    .foregroundStyle(Color(nsColor: CitoTokens.checkboxCheckmark))
                            }.frame(width: 15, height: 15).accessibilityHidden(true)
                    } else {
                        box.fill(CitoTokens.surfaceBackground)
                            .overlay { box.strokeBorder(Color(nsColor: CitoTokens.fieldOutline), lineWidth: CitoTokens.strokeWidth) }
                            .frame(width: 15, height: 15).accessibilityHidden(true)
                    }
                }
                if showsLabel { configuration.label }
                if shape == .slider {
                    Capsule().fill(ink).frame(width: 32, height: 16)
                        .overlay(alignment: configuration.isOn ? .trailing : .leading) {
                            Circle().fill(inverse).frame(width: 12, height: 12).padding(.horizontal, 2)
                        }
                }
            }.contentShape(Rectangle())
        }.buttonStyle(.plain)
            .opacity(enabled ? 1 : 0.55)
            .accessibilityRepresentation {
                let toggle = Toggle(isOn: configuration.$isOn) { configuration.label }
                if shape == .checkbox { toggle.toggleStyle(.checkbox) }
                else { toggle.toggleStyle(.switch) }
            }
    }
}

/// Layout only: the caller owns selection, any draft state, and the available actions.
struct CitoSidebarPreferencesShell<Sidebar: View, Footer: View, Content: View>: View {
    @ViewBuilder let sidebar: () -> Sidebar
    @ViewBuilder let footer: () -> Footer
    @ViewBuilder let content: () -> Content

    var body: some View {
        GeometryReader { geometry in
            let wide = geometry.size.width >= CitoTokens.sidebarWidth + 320
            let layout = wide ? AnyLayout(HStackLayout(spacing: 0)) : AnyLayout(VStackLayout(spacing: 0))
            layout {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.medium) {
                    sidebar()
                    if wide { Spacer(minLength: 0) }
                    footer()
                }
                .padding(CitoTokens.Spacing.medium)
                .frame(maxWidth: .infinity, alignment: .leading)
                .frame(width: wide ? CitoTokens.sidebarWidth : nil)
                .background(Color(nsColor: CitoPalette.inset))
                Rectangle().fill(Color(nsColor: CitoPalette.hairline))
                    .frame(width: wide ? 1 : nil, height: wide ? nil : 1).accessibilityHidden(true)
                content().frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
        }
        .background(Color(nsColor: CitoPalette.canvas))
    }
}

struct CitoHealthDot: View {
    let tone: CitoTone
    let label: String

    var body: some View {
        Image(systemName: tone == .warning || tone == .danger ? "exclamationmark.circle.fill" : "circle.fill")
            .font(.system(size: 8)).foregroundStyle(CitoTokens.foreground(tone))
            .accessibilityLabel(Text(verbatim: label))
    }
}

struct CitoDisclosureRow<Label: View, Content: View>: View {
    @Binding var isExpanded: Bool
    @ViewBuilder let content: () -> Content
    @ViewBuilder let label: () -> Label

    var body: some View {
        DisclosureGroup(isExpanded: $isExpanded, content: content, label: label)
            .disclosureGroupStyle(LegibleDisclosureStyle())
    }
}

struct CitoEmptyState: View {
    let icon: String
    let title: String
    let description: String
    var action: CitoBanner.Action? = nil

    var body: some View {
        VStack(spacing: CitoTokens.Spacing.small) {
            Image(systemName: icon).font(.title2).foregroundStyle(CitoTokens.foreground(.muted)).accessibilityHidden(true)
            Text(verbatim: title).font(CitoTokens.title).accessibilityAddTraits(.isHeader)
            Text(verbatim: description).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
            if let action { Button(action.title, action: action.perform) }
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: .infinity).padding(CitoTokens.Spacing.page)
    }
}
