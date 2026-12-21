import AppKit

extension RemotePeer {
    var directoryControlID: String { OpaqueString(wrappedValue: scoped_id).controlComponent }
    var copyFeedbackKey: TransientFeedbackStore.Key {
        .init(.directoryCopy, directoryControlID, authority: OpaqueString(wrappedValue: directoryCopyAddress).controlComponent)
    }
}

extension String {
    var singleLineActivityText: String {
        components(separatedBy: .newlines).lazy.map(\.trimmedWhitespace).first { !$0.isEmpty } ?? ""
    }
}

extension ActivityItem {
    var copyFeedbackKey: TransientFeedbackStore.Key { .init(.activityCopy, activityIdentity.controlID) }

    var senderPrefix: String { readerSender + " → " }

    var isIncomingHuman: Bool { outbound != true && target_harness == "human" }
    var isUnreadHuman: Bool { unread && isIncomingHuman }

    var replyTarget: String? {
        guard isIncomingHuman, can_reply == true,
              let from_scoped_id, !from_scoped_id.trimmedWhitespace.isEmpty else { return nil }
        return from_scoped_id
    }
}

// AppKit reserves table hits on NSControls for row selection. Candidate
// enrollment is the only in-row control; it does not act as a message route.
final class DirectoryActionHitView: NSView {
    private let controls: [MenuControl]

    init(_ controls: [MenuControl], frame: NSRect) {
        self.controls = controls
        super.init(frame: frame)
        autoresizingMask = [.width, .height]
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func control(at point: NSPoint) -> MenuControl? {
        guard frame.contains(point) else { return nil }
        return controls.first { $0.isEnabled && $0.pressed != nil && $0.hitTest(point) === $0 }
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        control(at: point) == nil ? nil : self
    }

    override func mouseDown(with event: NSEvent) {
        guard let parent = superview else { return }
        control(at: parent.convert(event.locationInWindow, from: nil))?.mouseDown(with: event)
    }
}

class DirectoryResultCellView: NSTableCellView {
    override var backgroundStyle: NSView.BackgroundStyle {
        didSet {
            guard oldValue != backgroundStyle else { return }
            for field in subviews.compactMap({ $0 as? NSTextField }) {
                field.textColor = rowTextColor(secondary: field.font?.pointSize != CitoMetrics.rowText)
            }
            for case let control as MenuControl in subviews { control.applyVisualState() }
        }
    }

    // Both list rows use the same native text measurements, including when
    // a legacy scroller narrows the table column.
    func layoutLabels(_ title: NSTextField, _ detail: NSTextField, right: CGFloat) {
        let left: CGFloat = 52
        let width = max(0, right - left)
        let titleHeight = title.measuredIntrinsicHeight
        let detailHeight = detail.measuredIntrinsicHeight
        let gap = CitoMetrics.inlineGap
        let y = floor((bounds.height - titleHeight - detailHeight - gap) / 2)
        title.frame = NSRect(x: left, y: y + detailHeight + gap, width: width, height: titleHeight)
        detail.frame = NSRect(x: left, y: y, width: width, height: detailHeight)
    }

    func rowTextColor(secondary: Bool = false) -> NSColor {
        if backgroundStyle == .emphasized { return .alternateSelectedControlTextColor }
        return secondary ? CitoPalette.secondaryText : .labelColor
    }
}

final class DirectoryCandidateCellView: DirectoryResultCellView {
    private let titleLabel = textLabel("", .zero, size: CitoMetrics.rowText, weight: .semibold)
    private let detailLabel = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
    private enum Action {
        case listen(MenuControl)
        case copyReload(MenuControl)
        case recover(MenuControl, HubReadiness.Recovery, signingIn: Bool)

        var control: MenuControl {
            switch self {
            case .listen(let control), .copyReload(let control), .recover(let control, _, _): return control
            }
        }
    }
    private var action: Action?

    init(_ candidate: DirectoryCandidate, visual: HarnessVisual, width: CGFloat, blockedRoute: HubReadiness?,
         recoveryControl: MenuControl?, onListen: @escaping () -> Void,
         onCopy: @escaping (String, MenuControl) -> Void) {
        let session = "\(candidate.hub):\(candidate.harness):\(candidate.session_id)"
        let id = candidate.endpoint_pid.map { "\(session)@\($0)" } ?? session
        if let blockedRoute {
            action = recoveryControl.map { .recover($0, blockedRoute.recovery ?? .hubSettings, signingIn: false) }
        } else if candidate.needs_reload, let command = candidate.reload_command, !command.isEmpty {
            let pill = MenuControl(command, frame: .zero, leadingSymbol: "doc.on.doc")
            pill.identifier = NSUserInterfaceItemIdentifier("copy_reload:\(id)")
            pill.label.font = .monospacedSystemFont(ofSize: 11, weight: .medium)
            pill.maximumWidth = 190
            pill.reservedTitles = [(command, "doc.on.doc"), ("✓ Copied", nil)]
            pill.toolTip = "Copy \(command)"
            pill.setAccessibilityLabel("Copy \(command)")
            pill.pressed = { [weak pill] in if let pill { onCopy(command, pill) } }
            action = .copyReload(pill)
        } else if candidate.canListen {
            let button = MenuControl("+ Listen", frame: .zero)
            button.identifier = NSUserInterfaceItemIdentifier("listen_directory:\(id)")
            button.toolTip = "Listen to this session"
            button.pressed = onListen
            action = .listen(button)
        } else {
            action = nil
        }
        super.init(frame: NSRect(x: 0, y: 0, width: width, height: 52))
        identifier = NSUserInterfaceItemIdentifier("dir_row:candidate:\(id)")
        let badge = roundedView(NSRect(x: 14, y: 12, width: 28, height: 28), radius: 7, color: .clear)
        let icon = NSImageView(frame: NSRect(x: 6, y: 6, width: 16, height: 16))
        badge.addSubview(icon)
        configureBadge(badge, icon: icon, id: candidate.harness, iconPath: visual.iconPath, symbol: visual.symbol,
                       title: candidate.harness_label, tint: visual.tint, inset: 6)
        addSubview(badge)
        titleLabel.stringValue = candidate.title.isEmpty ? candidate.harness_label : candidate.title
        titleLabel.identifier = NSUserInterfaceItemIdentifier("dir_candidate_title:\(id)")
        titleLabel.lineBreakMode = .byTruncatingMiddle
        titleLabel.toolTip = titleLabel.stringValue
        if let blockedRoute {
            detailLabel.stringValue = [blockedRoute.availabilityLabel, candidate.hub].filter { !$0.isEmpty }.joined(separator: " · ")
        } else if candidate.needs_reload {
            if let command = candidate.reload_command, !command.isEmpty {
                detailLabel.stringValue = "Run \(command) in \(candidate.harness_label) before listening."
            } else {
                detailLabel.stringValue = "Reload \(candidate.harness_label) before listening."
            }
        } else {
            let context = (candidate.repo.isEmpty ? compactHomePath(candidate.cwd) : candidate.repo) + sessionBranchSuffix(candidate.branch)
            detailLabel.stringValue = [candidate.canListen ? "" : "Session endpoint not ready", candidate.harness_label, context]
                .filter { !$0.isEmpty }.joined(separator: " · ")
        }
        detailLabel.identifier = NSUserInterfaceItemIdentifier("dir_candidate_detail:\(id)")
        detailLabel.lineBreakMode = .byTruncatingTail
        detailLabel.toolTip = detailLabel.stringValue
        addSubview(titleLabel)
        addSubview(detailLabel)
        if let control = action?.control {
            addSubview(control)
            addSubview(DirectoryActionHitView([control], frame: bounds))
        }
        layoutRowContents()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func updateActionAvailability(current: Bool, canListen: Bool, signingIn: Bool) {
        switch action {
        case .listen(let control): control.isEnabled = canListen
        case .copyReload(let control): control.isEnabled = current
        case .recover(let control, let recovery, let wasSigningIn):
            let pending = recovery.hubAction != nil && signingIn
            if pending != wasSigningIn {
                if pending { control.setPending("Signing In…") }
                else {
                    control.clearFeedback(title: recovery.title, accessibilityLabel: recovery.title)
                    control.toolTip = recovery.title
                }
                action = .recover(control, recovery, signingIn: pending)
                layoutRowContents()
            }
            control.isEnabled = current && !pending
        case nil: break
        }
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if oldSize != bounds.size { layoutRowContents() }
    }

    private func layoutRowContents() {
        var right = bounds.width - CitoMetrics.sectionGap
        if let action = action?.control {
            let width = action.reservedWidth
            action.frame = NSRect(x: right - width, y: floor((bounds.height - 22) / 2), width: width, height: 22)
            action.layoutContents()
            right = action.frame.minX - CitoMetrics.relatedGap
        }
        layoutLabels(titleLabel, detailLabel, right: right)
    }
}

class DirectoryPeerCellView: DirectoryResultCellView {
    let title = textLabel("", .zero, size: CitoMetrics.rowText, weight: .semibold)
    let subtitle = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
    private let badge = roundedView(NSRect(x: 14, y: 12, width: 28, height: 28), radius: 7, color: .clear)
    private let icon = NSImageView(frame: NSRect(x: 6, y: 6, width: 16, height: 16))
    var inspectionId = ""
    var activityItem: ActivityItem? { nil }
    var currentMenu: (() -> NSMenu?)?

    override func menu(for event: NSEvent) -> NSMenu? { menu }

    override var menu: NSMenu? {
        get { if let currentMenu { return currentMenu() }; return super.menu }
        set { super.menu = newValue }
    }

    override init(frame: NSRect) {
        super.init(frame: frame)
        badge.addSubview(icon)
        addSubview(badge)
        for field in [title, subtitle] {
            field.lineBreakMode = .byTruncatingTail
            field.maximumNumberOfLines = 1
            field.autoresizingMask = [.width]
            addSubview(field)
        }
        layoutLabels(title, subtitle, right: bounds.width - CitoMetrics.groupGap)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if oldSize != bounds.size { layoutRowContents() }
    }

    func layoutRowContents() {
        layoutLabels(title, subtitle, right: bounds.width - CitoMetrics.groupGap)
    }

    func setLabels(title headline: String, subtitle detail: String, titleID: String, detailID: String,
                   harness: String, visual: HarnessVisual) {
        configureBadge(badge, icon: icon, id: harness, iconPath: visual.iconPath, symbol: visual.symbol,
                       title: visual.name, tint: visual.tint, inset: 6)
        title.stringValue = headline
        title.toolTip = headline
        title.identifier = NSUserInterfaceItemIdentifier(titleID)
        subtitle.stringValue = detail
        subtitle.toolTip = detail
        subtitle.identifier = NSUserInterfaceItemIdentifier(detailID)
        layoutLabels(title, subtitle, right: bounds.width - CitoMetrics.groupGap)
    }
}

final class DirectoryNetworkPeerCellView: DirectoryPeerCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("DirectoryPeerCell")

    func configure(with peer: RemotePeer, harnesses: [String: HarnessMeta], showHub: Bool,
                   sessionMenu: @escaping () -> NSMenu?) {
        let id = peer.directoryControlID
        identifier = Self.reuseID
        inspectionId = "dir_peer:\(id)"
        let visual = resolveHarnessVisual(peer.harness, harnesses: harnesses)
        let displayTitle = normalizedSessionTitle(peer.title, displayTitle: peer.display_title,
            useAppTitle: peer.use_app_title, appName: visual.name)
        let cwd = peer.harness == "human" ? "" : compactHomePath(peer.cwd ?? "")
        let context = ((peer.repo ?? "").isEmpty ? cwd : peer.repo ?? "") + sessionBranchSuffix(peer.branch)
        var hosts = Set<String>()
        let devices = displayAttachments((peer.attachments ?? []).filter { $0.location == "device" })
            .map { cleanHostDisplay($0.display_name) }.filter { !$0.isEmpty && hosts.insert($0).inserted }
        let host = devices.isEmpty ? cleanHostDisplay(peer.host_name) : devices.joined(separator: ", ")
        let meta = [peer.user.isEmpty ? "" : "@\(peer.user)", visual.name, showHub ? peer.hub ?? "" : "", host, context, peer.display_about ?? ""]
            .filter { !$0.isEmpty }.joined(separator: " · ")
        setLabels(title: displayTitle.isEmpty ? visual.name : displayTitle, subtitle: meta, titleID: "dir_title:\(id)",
                  detailID: "dir_meta:\(id)", harness: peer.harness, visual: visual)
        title.toolTip = [title.stringValue, meta, peer.directoryCopyAddress].filter { !$0.isEmpty }.joined(separator: " · ")
        title.setAccessibilityHelp(title.toolTip)
        currentMenu = sessionMenu
    }
}

final class DirectoryActivityCellView: DirectoryPeerCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("DirectoryActivityCell")
    private var item: ActivityItem?
    private var excerpt = ActivityExcerpt()
    private let held = textLabel("", .zero, size: CitoMetrics.supportingText, weight: .semibold, color: CitoPalette.secondaryText)
    private let time = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
    private let unreadDot = roundedView(.zero, radius: 3, color: CitoPalette.infoText)
    override var activityItem: ActivityItem? { item }

    override init(frame: NSRect) {
        super.init(frame: frame)
        title.lineBreakMode = .byTruncatingMiddle
        time.alignment = .right
        time.maximumNumberOfLines = 1
        addSubview(time)
        unreadDot.setAccessibilityElement(true)
        unreadDot.setAccessibilityRole(.staticText)
        unreadDot.setAccessibilityLabel("Unread")
        unreadDot.toolTip = "Unread"
        addSubview(unreadDot)
        held.maximumNumberOfLines = 1
        held.lineBreakMode = .byTruncatingTail
        held.setAccessibilityElement(true)
        held.setAccessibilityRole(.staticText)
        addSubview(held)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    override var backgroundStyle: NSView.BackgroundStyle {
        didSet { unreadDot.fillColor = backgroundStyle == .emphasized ? .alternateSelectedControlTextColor : CitoPalette.infoText }
    }

    override func layoutRowContents() {
        let right = bounds.width - CitoMetrics.groupGap
        layoutLabels(title, subtitle, right: right)
        let timeWidth = ceil(time.requiredSingleLineWidth) + 2
        time.frame = NSRect(x: right - timeWidth, y: title.frame.minY, width: timeWidth, height: time.measuredIntrinsicHeight)
        title.frame.size.width = max(0, time.frame.minX - CitoMetrics.relatedGap - title.frame.minX)
        let start = subtitle.frame.minX
        unreadDot.frame = NSRect(x: start, y: floor(subtitle.frame.midY - 3), width: 6, height: 6)
        let leading = unreadDot.isHidden ? start : unreadDot.frame.maxX + CitoMetrics.relatedGap
        let heldWidth = held.isHidden ? 0 : min(ceil(held.requiredSingleLineWidth) + 2, max(0, right - leading - 48))
        held.frame = NSRect(x: leading, y: subtitle.frame.minY, width: heldWidth, height: subtitle.frame.height)
        subtitle.frame.origin.x = held.isHidden ? leading : held.frame.maxX + CitoMetrics.relatedGap
        subtitle.frame.size.width = max(0, right - subtitle.frame.minX)
    }

    func configure(with item: ActivityItem, harnesses: [String: HarnessMeta]) {
        self.item = item
        identifier = Self.reuseID
        let id = item.activityIdentity.controlID
        inspectionId = "activity_row:\(id)"
        let harness = item.from_harness ?? item.target_harness
        let headline = "\(item.senderPrefix)\(item.readerDestination) · \(item.hub)"
        setLabels(title: headline, subtitle: excerpt.display(item.message), titleID: "act_title:\(id)", detailID: "act_msg:\(id)",
                  harness: harness, visual: resolveHarnessVisual(harness, harnesses: harnesses))
        time.identifier = NSUserInterfaceItemIdentifier("act_time:\(id)")
        time.stringValue = relativeTime(item.created_at)
        let timestamp = activityDate(item.created_at)?.formatted(date: .abbreviated, time: .shortened) ?? item.created_at
        time.toolTip = timestamp
        unreadDot.identifier = NSUserInterfaceItemIdentifier("act_unread:\(id)")
        unreadDot.isHidden = !item.isUnreadHuman
        let reason = item.activityHeldReason.map { "Held: \($0)" }
        held.identifier = NSUserInterfaceItemIdentifier("act_held:\(id)")
        held.stringValue = reason ?? ""
        held.toolTip = reason
        held.setAccessibilityLabel(reason)
        held.isHidden = reason == nil
        subtitle.toolTip = item.message.isEmpty ? nil : item.message
        title.setAccessibilityHelp([item.hub, cleanHostDisplay(item.from_host_name)].filter { !$0.isEmpty }.joined(separator: " · "))
        title.font = .systemFont(ofSize: CitoMetrics.rowText, weight: item.isUnreadHuman ? .semibold : .medium)
        layoutRowContents()
    }
}
