import AppKit

final class ActionMenuItem: NSMenuItem {
    var selected: (() -> Void)?
    @objc func choose() { selected?() }
}

func safeHTTPSURL(_ raw: String?) -> URL? {
    guard let raw, let url = URL(string: raw), url.scheme?.lowercased() == "https",
          let host = url.host, !host.isEmpty, url.user == nil, url.password == nil else { return nil }
    return url
}

extension Companion {
    func openExternalHTTPS(_ raw: String?) {
        guard !headless, let url = safeHTTPSURL(raw) else { return }
        NSWorkspace.shared.open(url)
    }

    func makeHubRecoveryControl(hub: String, recovery: HubReadiness.Recovery, id: String,
                                frame: NSRect, paddingX: CGFloat = 11, from surface: ActionSurface,
                                isCurrent: @escaping () -> Bool = { true }) -> MenuControl {
        let control = MenuControl(recovery.title, frame: frame, radius: 6, paddingX: paddingX)
        control.identifier = NSUserInterfaceItemIdentifier(id)
        if recovery.hubAction != nil {
            control.reservedTitles = [(recovery.title, nil), ("Signing In…", nil)]
            if hubSignInPending(hub) { control.setPending("Signing In…") }
        }
        control.pressed = { [weak self] in
            guard let self, isCurrent() else { return }
            if let action = recovery.hubAction {
                self.emit(["op":"hub_action", "hub":hub, "action":action], from: surface)
            } else {
                if surface == .menu { self.cardMenu.cancelTracking() }
                else if surface == .directory { self.closeDirectoryPanel() }
                self.openHubSettings(hub: hub, edit: recovery == .editHub)
            }
        }
        return control
    }
}
import QuartzCore

enum StatusIconState: Hashable { case active, idle, warning }
func makeCitoStatusIcon(_ state: StatusIconState) -> NSImage {
    let image = NSImage(size: NSSize(width: 20, height: 20), flipped: false) { _ in
        let center = NSPoint(x: 9.2, y: 10.0)
        let arc = NSBezierPath()
        arc.appendArc(withCenter: center, radius: 7.45, startAngle: 42, endAngle: 318, clockwise: false)
        arc.lineWidth = 2.15; arc.lineCapStyle = .round
        NSColor.black.setStroke(); arc.stroke()
        NSColor.black.withAlphaComponent(state == .active ? 1 : 0.40).setFill()
        NSBezierPath(ovalIn: NSRect(x: 7.05, y: 7.85, width: 4.3, height: 4.3)).fill()
        let wave = NSBezierPath()
        wave.appendArc(withCenter: center, radius: 9.55, startAngle: -28, endAngle: 28, clockwise: false)
        wave.lineWidth = 2.00; wave.lineCapStyle = .round
        NSColor.black.withAlphaComponent(state == .active ? 1 : 0.40).setStroke(); wave.stroke()
        if state == .warning, let context = NSGraphicsContext.current?.cgContext {
            context.saveGState(); context.setBlendMode(.destinationOut)
            NSColor.black.setFill()
            NSBezierPath(ovalIn: NSRect(x: 11.8, y: 0.4, width: 7.8, height: 7.8)).fill()
            context.setBlendMode(.normal)
            NSBezierPath(ovalIn: NSRect(x: 13.1, y: 1.7, width: 5.2, height: 5.2)).fill()
            context.restoreGState()
        }
        return true
    }
    image.isTemplate = true
    return image
}

func formatStatusButton(_ button: NSButton, unreadCount: Int, image: NSImage?) {
    button.image = image
    let title = unreadCount > 0 ? (unreadCount > 99 ? " 99+" : " \(unreadCount)") : ""
    button.title = ""
    button.imagePosition = title.isEmpty ? .imageOnly : .imageLeading
    if !title.isEmpty {
        button.attributedTitle = NSAttributedString(string: title,
            attributes: [.font: NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .semibold)])
    }
}

/// Repack children after native autoresizing changes the available width.
final class WidthRelayoutView: NSView {
    var layoutForWidth: ((NSView) -> Void)? { didSet { layoutForWidth?(self) } }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if bounds.width != oldSize.width { layoutForWidth?(self) }
    }
}

/// Edge packing is the only authority for horizontal bar positions. Item widths
/// remain intrinsic; flexible content owns the interval between the two edges.
func layoutBar(in container: NSView, insetLeft: CGFloat = CitoMetrics.cardInset, insetRight: CGFloat = CitoMetrics.cardInset,
               y: CGFloat, height: CGFloat, spacing: CGFloat = CitoMetrics.gap,
               leading: [NSView] = [], flexible: NSView? = nil, trailing: [NSView] = []) {
    let leftItems = leading.filter { !$0.isHidden }
    let rightItems = trailing.filter { !$0.isHidden }
    for case let control as MenuControl in leftItems + rightItems where !control.label.isHidden
        && control.subviews.allSatisfy({ $0 === control.label || $0 === control.leadingSymbolView || $0 === control.centerSymbolView }) {
        control.frame.size.width = control.reservedWidth
        control.layoutContents()
    }
    var left = insetLeft
    var right = container.bounds.width - insetRight
    func place(_ view: NSView, x: CGFloat) {
        view.frame.origin = NSPoint(x: x, y: y + (height - view.frame.height) / 2)
    }
    for view in leftItems {
        view.autoresizingMask.subtract([.width, .minXMargin])
        place(view, x: left); left += view.frame.width + spacing
    }
    for view in rightItems.reversed() {
        view.autoresizingMask.remove(.width)
        view.autoresizingMask.insert(.minXMargin)
        right -= view.frame.width; place(view, x: right); right -= spacing
    }
    if let view = flexible, !view.isHidden {
        view.autoresizingMask.remove(.minXMargin)
        view.autoresizingMask.insert(.width)
        let width = max(0, right - left)
        var itemHeight = view.frame.height
        if let field = view as? NSTextField, !field.isEditable,
           field.maximumNumberOfLines != 1, field.lineBreakMode == .byWordWrapping {
            itemHeight = min(height, field.measuredHeight(forWidth: width))
        }
        view.frame = NSRect(x: left, y: y + (height - itemHeight) / 2, width: width, height: itemHeight)
    }
}

/// Fit a single action row before edge packing. Short actions keep their
/// intrinsic widths; oversized actions share the remainder and retain full tooltips.
func fitActionRow(_ controls: [MenuControl], width: CGFloat, spacing: CGFloat = CitoMetrics.gap) {
    let visible = controls.filter { !$0.isHidden }.map { (control: $0, width: $0.reservedWidth) }
        .sorted { $0.width < $1.width }
    var remaining = max(0, width - CGFloat(max(0, visible.count - 1)) * spacing)
    for (index, item) in visible.enumerated() {
        let budget = remaining / CGFloat(visible.count - index)
        let width = min(item.width, floor(budget))
        if width < item.width {
            item.control.maximumWidth = width
            let title = item.control.label.stringValue
            if let detail = item.control.toolTip, !detail.isEmpty, detail != title {
                item.control.toolTip = title + " — " + detail
            } else {
                item.control.toolTip = title
            }
        }
        remaining -= width
    }
}

struct PillTrackGeometry {
    static let inset: CGFloat = 2

    let pillHeight: CGFloat
    let pillRadius: CGFloat

    var trackHeight: CGFloat { pillHeight + 2 * Self.inset }
    var trackRadius: CGFloat { pillRadius + Self.inset }

    static func trailingWidth(widths: [CGFloat], spacing: CGFloat) -> CGFloat {
        guard !widths.isEmpty else { return 0 }
        return widths.reduce(0, +) + CGFloat(widths.count - 1) * spacing + 2 * inset
    }
}

enum PillAlignment { case leading, trailing }

private func placePillStrip(_ scroll: NSScrollView, in container: NSView, frame: NSRect, id: String,
                            alignment: PillAlignment, spacing: CGFloat, trackRadius: CGFloat, pills: [MenuControl]) {
    let visible = pills.filter { !$0.isHidden }
    let totalWidth = PillTrackGeometry.trailingWidth(widths: visible.map { $0.frame.width }, spacing: spacing)
    let trackWidth = min(frame.width, totalWidth)
    let scrollFrame = NSRect(x: alignment == .trailing ? frame.maxX - trackWidth : frame.minX,
                             y: frame.minY, width: trackWidth, height: frame.height)
    scroll.automaticallyAdjustsContentInsets = false
    scroll.frame = scrollFrame
    scroll.identifier = NSUserInterfaceItemIdentifier(id)
    scroll.drawsBackground = false
    scroll.hasHorizontalScroller = false; scroll.hasVerticalScroller = false
    scroll.wantsLayer = true
    scroll.backgroundColor = .labelColor.withAppearanceAlpha(0.06)
    scroll.drawsBackground = true
    scroll.layer?.cornerRadius = trackRadius
    scroll.layer?.cornerCurve = .continuous
    scroll.layer?.masksToBounds = true
    let doc = NSView(frame: NSRect(x: 0, y: 0, width: max(trackWidth, totalWidth), height: frame.height))
    var cursorX = PillTrackGeometry.inset
    for pill in visible {
        pill.frame.origin = NSPoint(x: cursorX, y: (frame.height - pill.frame.height) / 2)
        doc.addSubview(pill); cursorX += pill.frame.width + spacing
    }
    scroll.documentView = doc; container.addSubview(scroll)
}

/// The scroll document and thumb share a coordinate space, independent of track alignment.
final class SegmentedPillStrip: NSScrollView {
    struct Handoff {
        fileprivate let offset: NSPoint
        fileprivate let selectedID: NSUserInterfaceItemIdentifier?
        fileprivate let focusedID: NSUserInterfaceItemIdentifier?
        fileprivate let rect: NSRect?
        fileprivate let motion: Motion?
    }
    fileprivate struct Motion {
        let from: NSRect
        let to: NSRect
        let start: TimeInterval
        let duration: TimeInterval
        var end: TimeInterval { start + duration }
    }

    private let pills: [MenuControl]
    private let geometry: PillTrackGeometry
    private(set) weak var selected: MenuControl?
    private var overlay: CALayer?
    private var motion: Motion?
    private var overflowButtons: [MenuControl] = []
    private let overflowThumb = CALayer()
    var isSliding: Bool { overlay != nil }

    private init(pills: [MenuControl], geometry: PillTrackGeometry) {
        self.pills = pills; self.geometry = geometry
        super.init(frame: .zero)
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    static func mount(in container: NSView, frame: NSRect, id: String, alignment: PillAlignment = .leading,
                      spacing: CGFloat = 4, geometry: PillTrackGeometry, pills: [MenuControl],
                      selected: MenuControl?, handoff: Handoff? = nil, clipView: NSClipView? = nil) -> SegmentedPillStrip {
        let visible = pills.filter { !$0.isHidden }
        let stripWidth = max(0, frame.width)
        let pillLimit = max(0, stripWidth - 2 * PillTrackGeometry.inset)
        for pill in visible {
            pill.maximumWidth = min(pill.maximumWidth, pillLimit)
            if pill.frame.width > pill.maximumWidth {
                pill.label.lineBreakMode = .byTruncatingTail
                if (pill.toolTip ?? "").isEmpty { pill.toolTip = pill.label.stringValue }
            }
            pill.setFrameSize(NSSize(width: min(pill.frame.width, pill.maximumWidth), height: geometry.pillHeight))
            pill.layoutContents()
            pill.layer?.cornerRadius = geometry.pillRadius
            pill.focusRingType = .none
        }
        let trackFrame = NSRect(x: frame.minX, y: frame.midY - geometry.trackHeight / 2,
                                width: stripWidth, height: geometry.trackHeight)
        let strip = SegmentedPillStrip(pills: visible, geometry: geometry)
        if let clipView { strip.contentView = clipView }
        placePillStrip(strip, in: container, frame: trackFrame, id: id, alignment: alignment,
                       spacing: spacing, trackRadius: geometry.trackRadius, pills: visible)
        if visible.count > 1 { strip.installOverflowButtons(id: id) }
        for pill in visible {
            let action = pill.pressed
            pill.pressed = { [weak strip, weak pill] in
                if let pill { strip?.select(pill, userInitiated: true) }
                action?()
            }
            if visible.count > 1 {
                pill.segmentArrow = { [weak strip, weak pill] direction in
                    guard let pill else { return }
                    strip?.selectAdjacent(direction, from: pill)
                }
            }
        }
        if let handoff, let doc = strip.documentView {
            if let id = handoff.focusedID, let focused = visible.first(where: { $0.identifier == id }) {
                let target: MenuControl
                if let selected, handoff.selectedID != selected.identifier, selected.canBecomeKeyView {
                    target = selected
                } else {
                    target = focused
                }
                target.window?.makeFirstResponder(target)
            }
            // Restoring the responder can reveal it. Restore the old offset
            // before applying the selection's reveal policy below.
            let x = max(0, min(handoff.offset.x, doc.bounds.width - strip.contentView.bounds.width))
            strip.scrollHorizontally(to: x)
        }
        strip.selected = selected
        strip.applySelection()
        if let selected {
            if handoff?.selectedID != selected.identifier || handoff == nil { strip.reveal(selected) }
            if handoff?.selectedID == selected.identifier, let motion = handoff?.motion {
                if motion.to == selected.frame { strip.slide(motion) }
                else if let rect = handoff?.rect {
                    let now = CACurrentMediaTime()
                    strip.slide(Motion(from: rect, to: selected.frame, start: now, duration: motion.end - now))
                }
            }
        }
        return strip
    }

    func capture() -> Handoff {
        Handoff(offset: contentView.bounds.origin, selectedID: selected?.identifier,
                focusedID: pills.first { $0.window?.firstResponder === $0 }?.identifier,
                rect: thumbRect, motion: motion)
    }

    private var thumbRect: NSRect? {
        guard let mask = overlay?.mask else { return selected?.frame }
        return mask.presentation()?.frame ?? motion?.from
    }

    func select(_ pill: MenuControl, userInitiated: Bool = false) {
        guard pills.contains(where: { $0 === pill }) else { return }
        if selected !== pill || userInitiated { reveal(pill) }
        if pill.canBecomeKeyView, let window = pill.window,
           pills.contains(where: { $0 !== pill && window.firstResponder === $0 }) {
            window.makeFirstResponder(pill)
        }
        guard selected !== pill else { return }
        let previous = thumbRect
        finishSlide()
        selected = pill
        applySelection()
        if userInitiated, let previous {
            slide(Motion(from: previous, to: pill.frame, start: CACurrentMediaTime(), duration: CitoMetrics.segmentSlideDuration))
        }
    }

    @discardableResult
    func selectAdjacent(_ direction: Int, from focused: MenuControl? = nil) -> Bool {
        let count = pills.count
        guard count > 0 else { return false }
        let step = direction < 0 ? -1 : 1
        let anchor = focused ?? selected
        let index = pills.firstIndex { $0 === anchor }
        let start = index ?? (step > 0 ? count - 1 : 0)
        let limit = index == nil ? count : count - 1
        for distance in 0..<limit {
            let next = pills[(start + count + step * (distance + 1)) % count]
            guard next.isEnabled else { continue }
            if next.canBecomeKeyView { next.window?.makeFirstResponder(next) }
            next.performClick(nil)
            return true
        }
        return false
    }

    private func installOverflowButtons(id: String) {
        overflowButtons = [-1, 1].map { direction in
            let leading = direction < 0
            let title = leading ? "Scroll to Previous Options" : "Scroll to More Options"
            let button = MenuControl(title, frame: .zero, radius: 0)
            button.label.isHidden = true
            button.style = .subtleHeader
            button.identifier = NSUserInterfaceItemIdentifier(id + (leading ? ":previous" : ":next"))
            button.pressed = { [weak self] in self?.step(direction) }
            addSubview(button, positioned: .above, relativeTo: nil)
            return button
        }
        overflowThumb.zPosition = 1
        overflowThumb.cornerRadius = 1
        layer?.addSublayer(overflowThumb)
        updateOverflowButtons()
    }

    override func tile() {
        super.tile()
        updateOverflowButtons()
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateOverflowButtons()
    }

    override func reflectScrolledClipView(_ clipView: NSClipView) {
        super.reflectScrolledClipView(clipView)
        if clipView === contentView { updateOverflowButtons() }
    }

    private func updateOverflowButtons() {
        guard overflowButtons.count == 2 else { return }
        let viewport = documentVisibleRect
        let documentWidth = documentView?.bounds.width ?? 0
        let overflow = viewport.width > 0 && documentWidth > viewport.width + 0.5
        let rail = bounds.insetBy(dx: geometry.trackRadius, dy: 0)
        let half = max(0, floor(rail.width / 2))
        let y = isFlipped ? bounds.maxY - CitoMetrics.segmentRailHitHeight : bounds.minY
        for (index, button) in overflowButtons.enumerated() {
            let hidden = !overflow || half == 0
            let frame = NSRect(x: rail.minX + CGFloat(index) * half, y: y,
                               width: half, height: CitoMetrics.segmentRailHitHeight)
            let enabled = index == 0 ? viewport.minX > 0.5 : viewport.maxX < documentWidth - 0.5
            if button.isHidden != hidden { button.isHidden = hidden }
            if button.frame != frame { button.frame = frame }
            if button.isEnabled != enabled { button.isEnabled = enabled }
        }
        // The rail lives below the label ink, so even a pill as wide as the
        // viewport remains fully readable. Its thumb also tracks native pan.
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        overflowThumb.isHidden = !overflow || half == 0
        if !overflowThumb.isHidden {
            let fraction = min(1, viewport.width / documentWidth)
            let progress = max(0, min(1, viewport.minX / (documentWidth - viewport.width)))
            let width = min(rail.width, max(CitoMetrics.segmentRailMinimumThumb, fraction * rail.width))
            overflowThumb.frame = NSRect(x: rail.minX + progress * (rail.width - width),
                                         y: isFlipped ? bounds.maxY - 2 : y, width: width, height: 2)
            effectiveAppearance.performAsCurrentDrawingAppearance {
                overflowThumb.backgroundColor = NSColor.secondaryLabelColor.cgColor
            }
        }
        CATransaction.commit()
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        let local = convert(point, from: superview)
        guard !isHiddenOrHasHiddenAncestor, bounds.contains(local) else { return nil }
        // Keep the rail's hit targets above the scroll document.
        if let button = overflowButtons.first(where: { $0.isEnabled && $0.hitTest(local) != nil }) { return button }
        return super.hitTest(point)
    }

    override func scrollWheel(with event: NSEvent) {
        // A conventional mouse wheel can browse the strip as well as a trackpad.
        if event.scrollingDeltaX == 0, event.scrollingDeltaY != 0, overflowButtons.last?.isHidden == false {
            if event.hasPreciseScrollingDeltas {
                scrollHorizontally(to: contentView.bounds.minX - event.scrollingDeltaY)
            } else {
                step(event.scrollingDeltaY < 0 ? 1 : -1)
            }
        } else {
            super.scrollWheel(with: event)
        }
    }

    private func step(_ direction: Int) {
        guard let doc = documentView else { return }
        let viewport = documentVisibleRect
        let inset = PillTrackGeometry.inset
        let target: CGFloat
        if direction < 0 {
            target = pills.last { $0.frame.minX - inset < viewport.minX - 0.5 }
                .map { max(viewport.minX - viewport.width, $0.frame.minX - inset) } ?? doc.bounds.minX
        } else {
            target = pills.first { $0.frame.maxX + inset > viewport.maxX + 0.5 }
                .map { min(viewport.maxX, $0.frame.maxX + inset - viewport.width) } ?? doc.bounds.maxX
        }
        scrollHorizontally(to: target)
    }

    private func scrollHorizontally(to x: CGFloat) {
        let clip = contentView
        let maximum = max(0, (documentView?.bounds.width ?? 0) - clip.bounds.width)
        clip.scroll(to: NSPoint(x: max(0, min(x, maximum)), y: 0))
        reflectScrolledClipView(clip)
    }

    fileprivate func reveal(_ pill: MenuControl) {
        let viewport = contentView.bounds
        let target = pill.frame.insetBy(dx: -PillTrackGeometry.inset, dy: 0)
        let x = min(target.minX, max(viewport.minX, target.maxX - viewport.width))
        if x != viewport.minX || viewport.minY != 0 { scrollHorizontally(to: x) }
    }

    private func applySelection() {
        for pill in pills {
            let active = pill === selected
            if pills.count > 1 {
                pill.style = active ? .prominent : .subtleHeader
                pill.setAccessibilityRole(.radioButton)
                pill.setAccessibilityValue(active ? 1 : 0)
            }
            pill.applyVisualState()
        }
    }

    private func slide(_ motion: Motion) {
        guard MenuControl.allowsMotion, pills.count > 1, motion.end > CACurrentMediaTime(),
              motion.from != motion.to, let doc = documentView else { return }
        // The opaque mask hides the resting ink exactly where the moving blue fill
        // paints white ink. Neither a color crossfade nor a whole-label switch can
        // maintain contrast as a leading/trailing edge crosses the glyphs.
        doc.wantsLayer = true
        let overlay = CALayer()
        overlay.frame = doc.bounds
        overlay.zPosition = 1
        overlay.backgroundColor = CitoPalette.prominentFill.cgColor
        let mask = CALayer()
        mask.backgroundColor = NSColor.black.cgColor
        mask.cornerRadius = geometry.pillRadius; mask.cornerCurve = .continuous
        mask.frame = motion.to
        overlay.mask = mask
        let border = CALayer()
        border.frame = motion.to
        border.cornerRadius = geometry.pillRadius; border.cornerCurve = .continuous
        effectiveAppearance.performAsCurrentDrawingAppearance { border.borderColor = CitoPalette.controlOutline.cgColor }
        border.borderWidth = 1
        overlay.addSublayer(border)
        for pill in pills {
            func addInk(_ view: NSView, whiteInk: () -> Void, restore: () -> Void) {
                guard !view.isHidden, !view.bounds.isEmpty,
                      let bitmap = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
                whiteInk()
                view.cacheDisplay(in: view.bounds, to: bitmap)
                restore()
                let ink = CALayer(); ink.frame = doc.convert(view.bounds, from: view)
                ink.contents = bitmap.cgImage
                overlay.addSublayer(ink)
            }
            let label = pill.label
            let textColor = label.textColor
            addInk(label, whiteInk: { label.textColor = .white }, restore: { label.textColor = textColor })
            if let symbol = pill.leadingSymbolView {
                let tint = symbol.contentTintColor
                addInk(symbol, whiteInk: { symbol.contentTintColor = .white }, restore: { symbol.contentTintColor = tint })
            }
            if let indicator = pill.segmentIndicator {
                let dot = CALayer(); dot.frame = doc.convert(indicator.bounds, from: indicator)
                dot.cornerRadius = indicator.cornerRadiusValue; dot.cornerCurve = .continuous
                dot.backgroundColor = pill.selectedSegmentIndicatorColor.cgColor
                overlay.addSublayer(dot)
            }
            pill.paintsSegmentThumb = false
        }
        self.overlay = overlay
        self.motion = motion
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        CATransaction.setCompletionBlock { [weak self, weak overlay] in
            if let self, let overlay, self.overlay === overlay { self.finishSlide() }
        }
        doc.layer?.addSublayer(overlay)
        let position = CABasicAnimation(keyPath: "position")
        position.fromValue = NSPoint(x: motion.from.midX, y: motion.from.midY)
        position.toValue = NSPoint(x: motion.to.midX, y: motion.to.midY)
        let bounds = CABasicAnimation(keyPath: "bounds")
        bounds.fromValue = NSRect(origin: .zero, size: motion.from.size)
        bounds.toValue = NSRect(origin: .zero, size: motion.to.size)
        for component in [position, bounds] {
            component.duration = motion.duration
            component.timingFunction = CAMediaTimingFunction(name: .linear)
        }
        let animation = CAAnimationGroup()
        animation.animations = [position, bounds]
        animation.duration = motion.duration
        animation.timingFunction = CAMediaTimingFunction(controlPoints: 0.18, 1, 0.32, 1)
        animation.fillMode = .backwards
        for layer in [mask, border] {
            animation.beginTime = layer.convertTime(motion.start, from: nil)
            layer.add(animation, forKey: "slide")
        }
        CATransaction.commit()
    }

    private func finishSlide() {
        overlay?.removeFromSuperlayer()
        overlay = nil; motion = nil
        for pill in pills { pill.paintsSegmentThumb = true }
    }
}

func makeAccessible(_ element: NSView, role: NSAccessibility.Role, name: String, value: String? = nil) {
    element.setAccessibilityElement(true)
    element.setAccessibilityRole(role)
    element.setAccessibilityLabel(name)
    if let value { element.setAccessibilityValue(value) }
}

func textLabel(_ title: String, _ frame: NSRect, size: CGFloat = CitoMetrics.supportingText, weight: NSFont.Weight = .regular,
               color: NSColor = .labelColor) -> NSTextField {
    let label = NSTextField(labelWithString: title)
    label.frame = frame; label.font = .systemFont(ofSize: size, weight: weight); label.textColor = color
    label.lineBreakMode = .byTruncatingTail; label.maximumNumberOfLines = 1
    // An empty zero-height label can be an unallocated diagnostic slot.
    if frame.height == 0 && !title.isEmpty { label.frame.size.height = ceil(label.cell?.cellSize.height ?? 0) }
    return label
}

// Keep AppKit's native cells, field editors, and text services. Paint over the
// faint system bezel; the extra inset replaces field-fill pixels on focus.
class EntryField: NSTextField {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        drawEntryOutline()
    }
}

final class SecureEntryField: NSSecureTextField {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        drawEntryOutline()
    }
}

extension NSTextField {
    func setEntryPlaceholder(_ text: String) {
        let placeholder = NSAttributedString(string: text, attributes: [
            .foregroundColor: CitoPalette.secondaryText, .font: font ?? NSFont.systemFont(ofSize: 12)
        ])
        if placeholderAttributedString != placeholder { placeholderAttributedString = placeholder }
    }

    func drawEntryOutline() {
        guard isEnabled else { return }
        let focused = currentEditor() != nil || window?.firstResponder === self
        let width: CGFloat = focused ? 3 : 1
        let rect = bounds.insetBy(dx: width / 2, dy: width / 2)
        let radius = (self is NSSearchField ? bounds.height / 2 : 6) - width / 2
        let path = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)
        path.lineWidth = width
        (focused ? CitoPalette.segmentFocus : CitoPalette.controlOutline).setStroke()
        path.stroke()
    }

    func measuredHeight(forWidth width: CGFloat) -> CGFloat {
        // A height-constrained cell query can return the constraint rather than a full line box.
        let bounds = NSRect(x: 0, y: 0, width: max(1, width), height: .greatestFiniteMagnitude)
        return ceil(cell?.cellSize(forBounds: bounds).height ?? 0)
    }

    var requiredSingleLineWidth: CGFloat {
        // The native cell can retain a narrower cached width after an appearance update.
        max(cell?.cellSize.width ?? 0, attributedStringValue.size().width)
    }
}

class SurfaceView: NSView {
    var fillColor: NSColor { didSet { needsDisplay = true; applyLayerColors() } }
    var strokeColor: NSColor? { didSet { needsDisplay = true; applyLayerColors() } }
    var strokeWidth: CGFloat = 1 { didSet { applyLayerColors() } }
    var cornerRadiusValue: CGFloat { didSet { layer?.cornerRadius = cornerRadiusValue; needsDisplay = true } }
    override var wantsUpdateLayer: Bool { true }

    init(frame: NSRect, radius: CGFloat, color: NSColor, border: NSColor? = nil) {
        fillColor = color; strokeColor = border; cornerRadiusValue = radius
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = radius
        layer?.cornerCurve = .continuous
        applyLayerColors()
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
    func applyLayerColors() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = fillColor.cgColor
            layer?.borderColor = strokeColor?.cgColor
            layer?.borderWidth = strokeColor == nil ? 0 : strokeWidth
        }
    }
    override func updateLayer() { applyLayerColors() }
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyLayerColors()
    }
}
func roundedView(_ frame: NSRect, radius: CGFloat, color: NSColor, border: NSColor? = nil) -> SurfaceView {
    SurfaceView(frame: frame, radius: radius, color: color, border: border)
}
func statusLabel(_ text: String, frame: NSRect, color: NSColor, filled: Bool = true, size: CGFloat = 11) -> SurfaceView {
    var frame=frame
    frame.size.width=min(frame.width,ceil(measureTextWidth(text,font:.systemFont(ofSize:size,weight:.medium)))+16)
    let row=roundedView(frame,radius:0,color:.clear)
    let dot=roundedView(NSRect(x:0,y:floor((frame.height-6)/2),width:6,height:6),radius:3,color:filled ? color : .clear,border:filled ? nil : color)
    let label=textLabel(text,NSRect(x:12,y:0,width:max(0,frame.width-12),height:frame.height),size:size,weight:.medium,color:color)
    label.lineBreakMode = .byTruncatingMiddle
    row.addSubview(dot); row.addSubview(label); row.toolTip=text
    makeAccessible(row, role: .staticText, name: text)
    return row
}
func measureTextWidth(_ text: String, font: NSFont) -> CGFloat {
    // A borderless label cell reserves two points on each horizontal edge.
    return ceil((text as NSString).size(withAttributes: [.font: font]).width + 4)
}

private let pluginIconCache: NSCache<NSString, NSImage> = {
    let cache = NSCache<NSString, NSImage>()
    cache.countLimit = 64
    return cache
}()

private func pluginIconImage(at path: String?) -> NSImage? {
    guard let path, FileManager.default.isReadableFile(atPath: path) else { return nil }
    let key = path as NSString
    if let image = pluginIconCache.object(forKey: key) { return image }
    guard let image = NSImage(contentsOfFile: path), image.isValid else { return nil }
    pluginIconCache.setObject(image, forKey: key)
    return image
}

func configureBadge(_ badge: SurfaceView, icon: NSImageView, id: String, iconPath: String?, symbol: String, title: String, tint: NSColor, inset: CGFloat) {
    if let image = pluginIconImage(at: iconPath) {
        badge.fillColor = .clear
        badge.strokeColor = nil
        badge.layer?.masksToBounds = true
        icon.frame = badge.bounds
        icon.imageScaling = .scaleProportionallyUpOrDown
        icon.image = image
        icon.identifier = NSUserInterfaceItemIdentifier("plugin_icon:\(id)")
        icon.contentTintColor = nil
    } else {
        badge.fillColor = tint
        badge.strokeColor = .white.withAlphaComponent(0.18)
        badge.layer?.masksToBounds = false
        icon.frame = badge.bounds.insetBy(dx:inset,dy:inset)
        icon.imageScaling = .scaleProportionallyDown
        icon.image = NSImage(systemSymbolName:symbol,accessibilityDescription:title)
        icon.identifier = NSUserInterfaceItemIdentifier("plugin_symbol:\(id)")
        icon.contentTintColor = .white
    }
}

func makeHarnessBadge(_ frame: NSRect, radius: CGFloat, iconInset: CGFloat, harness: String, harnesses: [String: HarnessMeta]) -> SurfaceView {
    let visual = resolveHarnessVisual(harness, harnesses: harnesses)
    let badge = roundedView(frame, radius: radius, color: visual.tint,
        border: .white.withAlphaComponent(0.18))
    let icon = NSImageView(frame: badge.bounds.insetBy(dx: iconInset, dy: iconInset))
    configureBadge(badge,icon:icon,id:harness,iconPath:visual.iconPath,symbol:visual.symbol,title:visual.name,tint:visual.tint,inset:iconInset)
    badge.addSubview(icon)
    return badge
}

func makePillBadge(_ text: String, id: String, height: CGFloat = 20,
                   font: NSFont = .systemFont(ofSize: 9.5, weight: .semibold),
                   textColor: NSColor, fill: NSColor, border: NSColor? = nil, paddingX: CGFloat = 8, minWidth: CGFloat = 0) -> SurfaceView {
    let label = textLabel(text, .zero, color: textColor)
    label.font = font; label.alignment = .center
    let size = label.cell?.cellSize ?? NSSize(width: measureTextWidth(text, font: font), height: 12)
    let w = max(minWidth, ceil(size.width) + paddingX * 2)
    let h = max(12, ceil(size.height))
    let pill = roundedView(NSRect(x: 0, y: 0, width: w, height: height), radius: height / 2, color: fill, border: border)
    pill.identifier = NSUserInterfaceItemIdentifier(id)
    pill.setAccessibilityElement(true); pill.setAccessibilityRole(.staticText); pill.setAccessibilityLabel(text)
    label.frame = NSRect(x: 0, y: floor((height - h) / 2), width: w, height: h)
    pill.addSubview(label)
    return pill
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

private let panelShortcutCharacters: Set<String> = ["v", "c", "x", "a", "z", "w", "m", "k", ",", "1", "2", "3"]

func panelShortcutCharacter(_ event: NSEvent) -> String? {
    let raw = event.charactersIgnoringModifiers?.lowercased()
    let character = raw == "，" ? "," : raw
    if let character, panelShortcutCharacters.contains(character) { return character }
    return ansiPrintableKeys[event.keyCode].flatMap { panelShortcutCharacters.contains($0) ? $0 : nil }
}

func panelShortcutKey(_ event: NSEvent, includingNative: Bool) -> String? {
    let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
    guard flags == [.command] || flags == [.command, .shift], let key = panelShortcutCharacter(event) else { return nil }
    if !includingNative && ![",", "k", "1", "2", "3"].contains(key) { return nil }
    if flags.contains(.shift) { return key == "z" ? "shift-command-z" : nil }
    return key == "," ? "command-comma" : "command-" + key
}

func makeKeyWindow(title: String, width: CGFloat, height: CGFloat, headerHeight: CGFloat, appearance: NSAppearance?) -> KeyWindow {
    let window = KeyWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: height),
                           styleMask: [.titled, .closable, .miniaturizable, .fullSizeContentView], backing: .buffered, defer: false)
    window.headerHeight = headerHeight
    window.title = title
    window.titleVisibility = .hidden
    window.titlebarAppearsTransparent = true
    for type in KeyWindow.chromeButtons {
        window.standardWindowButton(type)?.isHidden = false
        window.standardWindowButton(type)?.isEnabled = type != .zoomButton
    }
    window.appearance = appearance
    window.level = .normal
    window.isOpaque = false
    window.updateAccessibilityBackdrop()
    window.hasShadow = true
    window.isMovableByWindowBackground = true
    return window
}

final class KeyWindow: NSWindow {
    static let chromeButtons: [NSWindow.ButtonType] = [.closeButton, .miniaturizeButton, .zoomButton]
    var headerHeight: CGFloat?
    var onKey: ((String) -> Void)?
    var handlesNativeShortcuts = false

    func updateAccessibilityBackdrop() {
        let workspace = NSWorkspace.shared
        let solid = workspace.accessibilityDisplayShouldReduceTransparency || workspace.accessibilityDisplayShouldIncreaseContrast
        backgroundColor = solid ? .windowBackgroundColor : .clear
        isOpaque = solid
        for case let material as NSVisualEffectView in contentView?.subviews ?? [] {
            material.isHidden = solid
            material.autoresizingMask = [.width, .height]
        }
    }

    func restorePlacement(named name: NSWindow.FrameAutosaveName,
                          visibleFrames: [NSRect] = NSScreen.screens.map(\.visibleFrame),
                          fallback: NSRect? = NSScreen.main?.visibleFrame) {
        let size = frame.size
        let placement: NSRect?
        if setFrameUsingName(name, force: true) {
            // These panels have fixed layouts; restore placement, not an old layout's size.
            let saved = NSRect(x: frame.minX, y: frame.maxY - size.height, width: size.width, height: size.height)
            placement = Self.usablePlacement(saved, visibleFrames: visibleFrames, fallback: fallback)
        } else {
            placement = nil
        }
        // AppKit reapplies the saved frame when the autosave name is registered.
        setFrameAutosaveName(name)
        if let placement {
            if placement != frame { setFrame(placement, display: false) }
        } else {
            center()
        }
    }

    private static func usablePlacement(_ saved: NSRect, visibleFrames: [NSRect], fallback: NSRect?) -> NSRect {
        func coverage(_ area: NSRect) -> CGFloat {
            let overlap = area.intersection(saved)
            return overlap.isEmpty ? 0 : overlap.width * overlap.height
        }
        if visibleFrames.contains(where: { $0.contains(saved) }) { return saved }
        let best = visibleFrames.max { coverage($0) < coverage($1) }
        guard let area = best.flatMap({ coverage($0) > 0 ? $0 : nil }) ?? fallback ?? best else { return saved }
        let width = min(saved.width, area.width), height = min(saved.height, area.height)
        return NSRect(x: max(area.minX, min(saved.minX, area.maxX - width)),
                      y: max(area.minY, min(saved.minY, area.maxY - height)), width: width, height: height)
    }

    func layoutWindowButtons() {
        guard let headerHeight, let content = contentView else { return }
        for (index, type) in Self.chromeButtons.enumerated() {
            guard let button = standardWindowButton(type), let parent = button.superview else { continue }
            let center = NSPoint(x: 14 + CGFloat(index) * 20 + button.frame.width / 2,
                                 y: content.bounds.maxY - headerHeight / 2)
            let point = parent.convert(center, from: content)
            button.setFrameOrigin(NSPoint(x: point.x - button.frame.width / 2, y: point.y - button.frame.height / 2))
        }
    }

    override func becomeKey() {
        super.becomeKey()
        layoutWindowButtons()
    }
    override init(contentRect: NSRect, styleMask style: NSWindow.StyleMask, backing backingStoreType: NSWindow.BackingStoreType, defer flag: Bool) {
        super.init(contentRect: contentRect, styleMask: style, backing: backingStoreType, defer: flag)
        isReleasedWhenClosed = false
        autorecalculatesKeyViewLoop = true
    }
    override var contentView: NSView? {
        didSet { updateAccessibilityBackdrop() }
    }
    override func resignKey() {
        super.resignKey()
        MenuControl.clearHoverWhere { $0.window === self }
    }
    @discardableResult
    override func makeFirstResponder(_ responder: NSResponder?) -> Bool {
        let accepted = super.makeFirstResponder(responder)
        if accepted {
            let editor = (responder as? NSTextField)?.currentEditor() as? NSTextView ?? firstResponder as? NSTextView
            editor?.inputContext?.activate()
        }
        return accepted
    }
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if let onKey, let key = panelShortcutKey(event, includingNative: handlesNativeShortcuts) {
            onKey(key)
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

private enum HoverCoordinator {
    static private var monitor: Any?

    static func update() {
        if MenuControl.tracksPhysicalPointer && MenuControl.activeHovered != nil {
            guard monitor == nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: [.mouseMoved, .leftMouseDragged, .scrollWheel, .mouseExited, .leftMouseDown, .rightMouseDown]) { event in
                MenuControl.reconcileActiveHover()
                return event
            }
        } else if let installed = monitor {
            monitor = nil
            NSEvent.removeMonitor(installed)
        }
    }
}

/** Menu controls own their clicks so copy and scope changes keep native tracking open. */
final class MenuTitleField: NSTextField {
    override var stringValue: String { didSet { (superview as? MenuControl)?.setAccessibilityLabel(stringValue) } }
}
final class MenuControl: NSControl {
    let label: NSTextField
    private(set) var innerOutline: CALayer?
    weak var nativeMenuCommand: NSMenuItem?

    func syncNativeMenuCommand() {
        guard let item = nativeMenuCommand else { return }
        item.title = accessibilityLabel() ?? label.stringValue
        item.toolTip = toolTip
        item.isEnabled = isEnabled
    }

    override func setAccessibilityLabel(_ accessibilityLabel: String?) {
        super.setAccessibilityLabel(accessibilityLabel)
        syncNativeMenuCommand()
    }

    enum Style { case neutral, prominent, subtleHeader, destructiveHover, destructive }
    override var frame: NSRect { didSet { if oldValue.size != frame.size { layoutContents() } } }
    static func intrinsicWidth(_ title: String, font: NSFont = .systemFont(ofSize: 11, weight: .medium),
                               leadingSymbol: String? = nil, paddingX: CGFloat = 11, minWidth: CGFloat = 0) -> CGFloat {
        max(minWidth, ceil(measureTextWidth(title, font: font)) + paddingX * 2 + (leadingSymbol == nil ? 0 : 17))
    }
    func layoutContents() {
        innerOutline?.frame = bounds.insetBy(dx: 1, dy: 1)
        let font = label.font ?? .systemFont(ofSize: 11)
        let cellH = ceil(label.cell?.cellSize.height ?? (font.ascender - font.descender + font.leading))
        let labelY = floor((bounds.height - cellH) / 2)
        let width = bounds.width
        let symbolSize = min(12, width)
        centerSymbolView?.frame = NSRect(x: floor((width - symbolSize) / 2), y: floor((bounds.height - symbolSize) / 2), width: symbolSize, height: symbolSize)
        if let dot = segmentIndicator {
            let size = min(6, width)
            dot.frame = NSRect(x: min(8, width - size), y: (bounds.height - size) / 2, width: size, height: size)
            label.frame = NSRect(x: min(16, width), y: labelY, width: max(0, width - 20), height: cellH)
        } else if !label.isHidden, let icon = leadingSymbolView, !icon.isHidden {
            let textW = max(0, min(width - 17, ceil(label.requiredSingleLineWidth) + 4))
            let preferredX: CGFloat = label.alignment == .left ? 6 : max(6, floor((width - (textW + 9)) / 2))
            let startX = min(preferredX, width - symbolSize)
            icon.frame = NSRect(x: startX, y: floor((bounds.height - symbolSize) / 2), width: symbolSize, height: symbolSize)
            let textX = min(width, startX + symbolSize + 1)
            label.frame = NSRect(x: textX, y: labelY, width: min(textW, width - textX), height: cellH)
        } else {
            // Leave room for the native cell's text insets, including in fixed-width controls.
            let inset = min(paddingX, width / 2, max(4, floor((width - label.requiredSingleLineWidth) / 2)))
            label.frame = NSRect(x: inset, y: labelY, width: width - 2 * inset, height: cellH)
        }
    }
    let paddingX: CGFloat
    var leadingSymbolView: NSImageView?
    var centerSymbolView: NSImageView?
    var accessorySymbolView: NSImageView? { didSet { applyVisualState() } }
    var symbolName: String?
    private var gestureToken: UInt64 = 0
    var pressed: (() -> Void)? { didSet { invalidatePress() } }
    func invalidatePress() { gestureToken &+= 1; isPressed = false }
    var style: Style = .neutral { didSet { layoutContents(); applyVisualState() } }
    var normalColor: NSColor = .labelColor { didSet { applyVisualState() } }
    var reservedTitles: [(title: String, symbol: String?)] = []
    var maximumWidth: CGFloat = .greatestFiniteMagnitude
    var reservedWidth: CGFloat {
        let font = label.font ?? .systemFont(ofSize: 11, weight: .medium)
        let restingSymbol = leadingSymbolView == nil ? nil : symbolName
        let titles = reservedTitles + [(label.stringValue, leadingSymbolView?.isHidden == false ? restingSymbol : nil)]
            + (restingTitle.map { [($0, restingSymbol)] } ?? [])
        let width = titles.map { Self.intrinsicWidth($0.0, font: font, leadingSymbol: $0.1, paddingX: paddingX) }.max() ?? 0
        return min(maximumWidth, width)
    }
    func setPending(_ title: String) {
        var pendingFrame = frame
        let minimum = max(frame.width, reservedWidth)
        clearFeedback(title: title, accessibilityLabel: title)
        isEnabled = false
        setLeadingSymbol(nil)
        toolTip = title
        pendingFrame.size.width = min(maximumWidth, max(minimum, reservedWidth))
        if autoresizingMask.contains(.minXMargin) { pendingFrame.origin.x = frame.maxX - pendingFrame.width }
        frame = pendingFrame
    }
    private(set) var feedbackKey: TransientFeedbackStore.Key?
    var segmentArrow: ((Int) -> Void)?
    var segmentIndicator: SurfaceView? { didSet { layoutContents(); applyVisualState() } }
    var segmentIndicatorColor: NSColor = .labelColor
    var selectedSegmentIndicatorColor: NSColor = .white
    var paintsSegmentThumb = true { didSet { if oldValue != paintsSegmentThumb { applyVisualState() } } }
    var restingTitle: String?
    var restingAccessibilityLabel: String?
    private(set) var isHovered = false
    private(set) var isPressed = false { didSet {
        if oldValue != isPressed {
            layer?.removeAnimation(forKey: "hover-backgroundColor")
            layer?.removeAnimation(forKey: "hover-borderColor")
            applyVisualState()
        }
    } }
    private var trackingArea: NSTrackingArea?
    static weak var activeHovered: MenuControl?
    private static var hoverWatchTimer: Timer?
    static var hoverWatchActive: Bool { hoverWatchTimer != nil }
    static var menuTracking = false { didSet { updateHoverWatchTimer() } }
    // Headless hooks exercise logical transitions without a visible window or physical pointer.
    static var tracksPhysicalPointer = true
    static var headlessReduceMotion: Bool?
    static var allowsMotion: Bool {
        if let headlessReduceMotion { return !headlessReduceMotion }
        return tracksPhysicalPointer && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }
    override var wantsUpdateLayer: Bool { true }
    init(_ title: String, frame: NSRect, symbol: String? = nil, leadingSymbol: String? = nil, color: NSColor = .labelColor, radius: CGFloat = 6, paddingX: CGFloat = 11) {
        self.paddingX = paddingX
        label = MenuTitleField(labelWithString:title)
        symbolName = leadingSymbol ?? symbol
        super.init(frame: frame)
        wantsLayer = true; layer?.cornerRadius = radius
        layer?.cornerCurve = .continuous
        focusRingType = .default
        label.font = .systemFont(ofSize:11,weight:.medium)
        label.lineBreakMode = .byTruncatingTail; label.maximumNumberOfLines = 1
        label.alignment = .center; label.textColor = color; normalColor = color
        addSubview(label)
        if let leadingSymbol = leadingSymbol {
            let image = NSImageView(frame: NSRect(x: 6, y: (frame.height - 12) / 2, width: 12, height: 12))
            image.image = NSImage(systemSymbolName: leadingSymbol, accessibilityDescription: nil)
            image.contentTintColor = color; addSubview(image); leadingSymbolView = image
        }
        if let symbol = symbol {
            let image = NSImageView(frame: bounds.insetBy(dx: 5, dy: 5))
            image.image = NSImage(systemSymbolName: symbol, accessibilityDescription: title)
            image.contentTintColor = color; addSubview(image); centerSymbolView = image; label.isHidden = true
        }
        toolTip = title
        setAccessibilityElement(true); setAccessibilityRole(.button); setAccessibilityLabel(title)
        layoutContents()
        applyVisualState()
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }
    func setLeadingSymbol(_ name: String?) {
        symbolName = name
        if let name = name {
            if leadingSymbolView == nil {
                let image = NSImageView(frame: NSRect(x: 6, y: (bounds.height - 12) / 2, width: 12, height: 12))
                image.contentTintColor = normalColor
                addSubview(image)
                leadingSymbolView = image
            }
            leadingSymbolView?.image = NSImage(systemSymbolName: name, accessibilityDescription: nil)
            leadingSymbolView?.isHidden = false
        } else {
            leadingSymbolView?.isHidden = true
        }
        layoutContents()
        applyVisualState()
    }
    override var acceptsFirstResponder: Bool {
        enclosingMenuItem == nil && isEnabled && pressed != nil && !isHiddenOrHasHiddenAncestor
    }
    override var canBecomeKeyView: Bool { acceptsFirstResponder }
    override func becomeFirstResponder() -> Bool {
        guard super.becomeFirstResponder() else { return false }
        if let strip = enclosingScrollView as? SegmentedPillStrip { strip.reveal(self) }
        needsDisplay = true
        return true
    }
    override func resignFirstResponder() -> Bool {
        guard super.resignFirstResponder() else { return false }
        needsDisplay = true
        return true
    }
    override var focusRingMaskBounds: NSRect { bounds }
    override func drawFocusRingMask() {
        let radius = layer?.cornerRadius ?? 0
        NSBezierPath(roundedRect: bounds, xRadius: radius, yRadius: radius).fill()
    }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { enclosingMenuItem != nil }
    override func hitTest(_ point: NSPoint) -> NSView? {
        guard !isHiddenOrHasHiddenAncestor && alphaValue > 0.01 else { return nil }
        return frame.contains(point) ? self : nil
    }
    override func mouseDown(with event: NSEvent) {
        guard let window, visibleRect.contains(convert(event.locationInWindow, from: nil)) else { return }
        // Capture the release in the custom view rather than letting the menu select the item.
        trackWindowPress {
            window.nextEvent(matching: [.leftMouseDragged, .leftMouseUp], until: .distantFuture, inMode: .eventTracking, dequeue: true)
        }
    }
    func trackWindowPress(nextEvent: () -> NSEvent?) {
        guard isEnabled, pressed != nil, let trackingWindow = window else { return }
        let capturedToken = gestureToken
        // Ordinary form actions leave the field editor attached. Settlement
        // moves focus explicitly if the action removes the edited form.
        let fieldEditor = (trackingWindow.firstResponder as? NSTextView)?.isFieldEditor == true
        if enclosingMenuItem == nil && (!fieldEditor || segmentArrow != nil) {
            trackingWindow.makeFirstResponder(self)
        }
        isPressed = true
        defer { isPressed = false }
        while let event = nextEvent(), event.windowNumber == trackingWindow.windowNumber,
              window === trackingWindow, isEnabled, !isHiddenOrHasHiddenAncestor, enclosingMenuItem?.isHidden != true {
            let inside = visibleRect.contains(convert(event.locationInWindow, from: nil))
            if event.type == .leftMouseUp {
                isPressed = false
                if capturedToken == gestureToken && inside { performClick(nil) }
                return
            }
            isPressed = capturedToken == gestureToken && inside
        }
    }
    override func keyDown(with event: NSEvent) {
        if enclosingMenuItem == nil, let segmentArrow, [123, 124].contains(event.keyCode),
           event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty {
            segmentArrow(event.keyCode == 123 ? -1 : 1)
        } else if enclosingMenuItem == nil, event.characters == " ",
           event.modifierFlags.intersection([.command, .control, .option]).isEmpty {
            if !event.isARepeat { performClick(nil) }
        } else {
            super.keyDown(with: event)
        }
    }
    override func performClick(_ sender: Any?) {
        if isEnabled { pressed?() }
    }
    override func accessibilityPerformPress() -> Bool {
        guard isEnabled, pressed != nil else { return false }
        performClick(nil)
        return true
    }
    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if trackingArea == nil {
            let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self)
            trackingArea = area
            addTrackingArea(area)
        }
        if isHovered { MenuControl.reconcileActiveHover() }
    }
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window == nil && isHovered { setHovered(false) }
    }
    override func mouseEntered(with event: NSEvent) { setHovered(true) }
    override func mouseExited(with event: NSEvent) { setHovered(false) }
    func setHovered(_ hovered: Bool) {
        let hovered = hovered && isEnabled
        if hovered {
            if let previous = MenuControl.activeHovered, previous !== self { previous.setHovered(false) }
            MenuControl.activeHovered = self
        } else if MenuControl.activeHovered === self {
            MenuControl.activeHovered = nil
        }
        let changed = isHovered != hovered
        isHovered = hovered
        if changed { applyVisualState(animateHover: !isPressed && Self.allowsMotion) }
        HoverCoordinator.update()
        MenuControl.updateHoverWatchTimer()
    }
    static func clearHoverWhere(_ predicate: (MenuControl) -> Bool) {
        if let control = activeHovered, predicate(control) { control.setHovered(false) }
        updateHoverWatchTimer()
    }
    static func reconcileActiveHover() {
        guard let control = activeHovered else { HoverCoordinator.update(); updateHoverWatchTimer(); return }
        guard tracksPhysicalPointer else { return }
        guard let window = control.window, window.isVisible, !control.isHiddenOrHasHiddenAncestor,
              control.enclosingMenuItem?.isHidden != true else { control.setHovered(false); return }
        let windowPoint = window.convertPoint(fromScreen: NSEvent.mouseLocation)
        let localPoint = control.convert(windowPoint, from: nil)
        if !control.visibleRect.contains(localPoint) { control.setHovered(false) }
    }
    private static func updateHoverWatchTimer() {
        // NSMenu tracking can lose exit events. Panels use mouseExited/resignKey.
        guard menuTracking, activeHovered?.enclosingMenuItem != nil else {
            hoverWatchTimer?.invalidate()
            hoverWatchTimer = nil
            return
        }
        guard hoverWatchTimer == nil else { return }
        let timer = Timer(timeInterval: 0.08, repeats: true) { _ in reconcileActiveHover() }
        hoverWatchTimer = timer
        RunLoop.main.add(timer, forMode: .eventTracking)
    }
    override var isEnabled: Bool {
        didSet {
            if oldValue != isEnabled {
                invalidatePress()
                if !isEnabled && isHovered { setHovered(false) }
            }
            syncNativeMenuCommand()
            applyVisualState()
        }
    }
    func applyVisualState(animateHover: Bool = false) {
        alphaValue = isEnabled ? 1 : 0.45
        let renderedStyle = style == .prominent && !paintsSegmentThumb ? .subtleHeader : style
        let emphasized = (superview as? NSTableCellView)?.backgroundStyle == .emphasized
        let visual = ControlVisuals(style: renderedStyle, normal: normalColor, hovered: isHovered, pressed: isPressed, emphasized: emphasized)
        let isCopied = feedbackKey.map(TransientFeedbackStore.shared.contains) == true
        label.textColor = isCopied ? CitoPalette.successText : visual.foreground
        leadingSymbolView?.contentTintColor = visual.symbol
        centerSymbolView?.contentTintColor = visual.symbol
        accessorySymbolView?.contentTintColor = visual.accessory
        segmentIndicator?.fillColor = renderedStyle == .prominent ? selectedSegmentIndicatorColor : segmentIndicatorColor
        effectiveAppearance.performAsCurrentDrawingAppearance {
            guard let layer else { return }
            let presentation = layer.presentation() ?? layer
            let oldFill = presentation.backgroundColor
            let oldBorder = presentation.borderColor
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            // Composite copied ink against a canonical opaque surface, not stacked card tints.
            if isCopied, let fill = CitoPalette.copiedFill.usingColorSpace(.sRGB) {
                let alpha = fill.alphaComponent + (isPressed ? 0.04 : 0)
                layer.backgroundColor = (CitoPalette.surfaceBackground.blended(withFraction: alpha,
                    of: fill.withAlphaComponent(1)) ?? CitoPalette.surfaceBackground).cgColor
            } else {
                layer.backgroundColor = visual.fill.cgColor
            }
            let focused = window?.firstResponder === self && isEnabled && !isPressed
            let inner = isCopied ? (emphasized ? CitoPalette.controlOutline : nil) : visual.innerBorder
            let increasedContrast = NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast
            var border = isCopied && !emphasized ? CitoPalette.controlOutline : visual.border
            if increasedContrast, border != nil, !emphasized { border = .labelColor }
            if focused, inner == nil, !emphasized { border = CitoPalette.segmentFocus }
            layer.borderColor = border?.cgColor
            layer.borderWidth = focused && inner == nil ? CitoMetrics.segmentFocusWidth : (border == nil ? 0 : 1)
            // A single stroke cannot separate both cobalt and the light track.
            // The inverse also applies to copied feedback on an emphasized row.
            // Keep the outside edge and grow the inset over the fill on focus.
            if let inner {
                let inset = innerOutline ?? CALayer()
                if innerOutline == nil { layer.addSublayer(inset); innerOutline = inset }
                inset.frame = bounds.insetBy(dx: 1, dy: 1)
                inset.cornerCurve = layer.cornerCurve
                inset.cornerRadius = max(0, layer.cornerRadius - 1)
                inset.borderColor = inner.cgColor
                inset.borderWidth = focused ? 1 + CitoMetrics.segmentFocusWidth : 1
            } else {
                innerOutline?.removeFromSuperlayer()
                innerOutline = nil
            }
            // Destructive hover switches the foreground and fill atomically for contrast.
            if animateHover && style != .destructiveHover {
                for (property, old, new) in [("backgroundColor", oldFill, layer.backgroundColor), ("borderColor", oldBorder, layer.borderColor)] {
                    guard let old, let new, old != new else { continue }
                    let fade = CABasicAnimation(keyPath: property)
                    fade.fromValue = old
                    fade.duration = CitoMetrics.controlHoverDuration
                    layer.add(fade, forKey: "hover-" + property)
                }
            }
            CATransaction.commit()
        }
    }
    override func updateLayer() { applyVisualState() }
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyVisualState()
    }
    func clearFeedback(title: String, accessibilityLabel: String?) {
        if let key = feedbackKey {
            TransientFeedbackStore.shared.unobserve(key, owner: self)
            if key.action == .control { TransientFeedbackStore.shared.set(key, until: nil) }
            if symbolName != nil { leadingSymbolView?.isHidden = false }
            feedbackKey = nil
        }
        restingTitle = nil
        restingAccessibilityLabel = nil
        label.stringValue = title
        setAccessibilityLabel(accessibilityLabel)
        layoutContents()
        applyVisualState()
    }
    func copied(_ message: String = "✓ Copied", for seconds: TimeInterval = 1.2, key: TransientFeedbackStore.Key? = nil) {
        let key = key ?? feedbackKey ?? .init(.control, UUID().uuidString)
        TransientFeedbackStore.shared.set(key, until: Date().addingTimeInterval(seconds))
        showFeedback(message, key: key)
    }
    func showFeedback(_ message: String = "✓ Copied", key: TransientFeedbackStore.Key) {
        let store = TransientFeedbackStore.shared
        guard store.contains(key) else { return }
        if let previous = feedbackKey, previous != key {
            clearFeedback(title: restingTitle ?? label.stringValue, accessibilityLabel: restingAccessibilityLabel)
        }
        if feedbackKey == nil {
            restingTitle = label.stringValue
            restingAccessibilityLabel = accessibilityLabel()
        }
        feedbackKey = key
        leadingSymbolView?.isHidden = true
        label.stringValue = message
        layoutContents()
        store.observe(key, owner: self) { [weak self] in
            guard let self else { return }
            self.clearFeedback(title: self.restingTitle ?? self.label.stringValue, accessibilityLabel: self.restingAccessibilityLabel)
        }
        applyVisualState()
    }
}

private struct ControlVisuals {
    let fill: NSColor
    let border: NSColor?
    var innerBorder: NSColor?
    let foreground: NSColor
    let symbol: NSColor
    let accessory: NSColor

    init(style: MenuControl.Style, normal: NSColor, hovered: Bool, pressed: Bool, emphasized: Bool) {
        let resolved = style == .destructiveHover && (hovered || pressed) ? MenuControl.Style.destructive : style
        if emphasized && (resolved == .neutral || resolved == .destructiveHover || resolved == .subtleHeader) {
            fill = .black.withAlphaComponent(pressed ? 0.36 : hovered ? 0.28 : 0.20)
            border = resolved == .subtleHeader ? nil : .white
            foreground = .alternateSelectedControlTextColor; symbol = foreground; accessory = foreground
            return
        }
        switch resolved {
        case .prominent, .destructive:
            let destructive = resolved == .destructive
            fill = destructive ? (pressed ? CitoPalette.destructivePressedFill : CitoPalette.destructiveFill)
                : (pressed ? CitoPalette.prominentPressedFill : CitoPalette.prominentFill)
            border = CitoPalette.controlOutline
            innerBorder = .white
            foreground = .white; symbol = .white; accessory = .white
        case .subtleHeader:
            fill = pressed || hovered ? .labelColor.withAppearanceAlpha(pressed ? 0.18 : 0.10) : .clear
            border = nil
            foreground = hovered ? .labelColor : normal
            symbol = hovered ? .labelColor : CitoPalette.secondaryText
            accessory = symbol
        case .neutral, .destructiveHover:
            fill = .labelColor.withAppearanceAlpha(pressed ? 0.24 : hovered ? 0.16 : 0.08)
            border = CitoPalette.controlOutline
            foreground = hovered ? .labelColor : normal
            symbol = foreground
            accessory = hovered ? .labelColor : CitoPalette.secondaryText
        }
    }
}

final class FlippedView: NSView {
    override var isFlipped: Bool { true }
}
