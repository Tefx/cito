import AppKit

extension RemotePeer {
    var copyFeedbackKey: TransientFeedbackStore.Key { .init(.directoryCopy, scoped_id, authority: directoryCopyAddress) }
}

extension String {
    var singleLineActivityText: String {
        components(separatedBy: .newlines).lazy.map(\.trimmedWhitespace).first { !$0.isEmpty } ?? ""
    }
}

extension ActivityItem {
    // Hub names cannot contain colons; the entire suffix is the opaque signal ID.
    var activityIdentity: String { "\(hub):\(signal_id)" }
    var copyFeedbackKey: TransientFeedbackStore.Key { .init(.activityCopy, activityIdentity) }

    // [DEFER_TO_CONSOLIDATE] HeadlessOracle uses the list's sender prefix
    // to distinguish authored text from presentation diagnostics.
    func senderPrefix(showHub _: Bool) -> String { readerSender + " → " }

    var isUnreadHuman: Bool { unread && outbound != true && target_harness == "human" }

    var replyTarget: String? {
        guard outbound != true, target_harness == "human", can_reply == true,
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

    func rowTextColor(secondary: Bool = false) -> NSColor {
        if backgroundStyle == .emphasized { return .alternateSelectedControlTextColor }
        return secondary ? CitoPalette.secondaryText : .labelColor
    }
}

final class DirectoryCandidateCellView: DirectoryResultCellView {
    private let titleLabel = textLabel("", .zero, size: CitoMetrics.rowText, weight: .semibold)
    private let detailLabel = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
    private let action: MenuControl?
    let candidateHub: String
    private let recovery: HubReadiness.Recovery?

    init(_ candidate: DirectoryCandidate, visual: HarnessVisual, width: CGFloat, blockedRoute: HubReadiness?,
         recoveryControl: MenuControl?, onListen: @escaping () -> Void,
         onCopy: @escaping (String, MenuControl) -> Void) {
        let session = "\(candidate.hub):\(candidate.harness):\(candidate.session_id)"
        let id = candidate.endpoint_pid.map { "\(session)@\($0)" } ?? session
        candidateHub = candidate.hub
        recovery = blockedRoute.map { $0.recovery ?? .hubSettings }
        if blockedRoute != nil {
            action = recoveryControl
        } else if candidate.needs_reload, let command = candidate.reload_command, !command.isEmpty {
            let pill = MenuControl(command, frame: .zero, leadingSymbol: "doc.on.doc")
            pill.identifier = NSUserInterfaceItemIdentifier("copy_reload:\(id)")
            pill.label.font = .monospacedSystemFont(ofSize: 11, weight: .medium)
            pill.maximumWidth = 190
            pill.reservedTitles = [(command, "doc.on.doc"), ("✓ Copied", nil)]
            pill.toolTip = "Copy \(command)"
            pill.setAccessibilityLabel("Copy \(command)")
            pill.pressed = { [weak pill] in if let pill { onCopy(command, pill) } }
            action = pill
        } else if candidate.canListen {
            let button = MenuControl("+ Listen", frame: .zero)
            button.identifier = NSUserInterfaceItemIdentifier("listen_directory:\(id)")
            button.toolTip = "Listen to this session"
            button.pressed = onListen
            action = button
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
        if let action {
            addSubview(action)
            addSubview(DirectoryActionHitView([action], frame: bounds))
        }
        layoutRowContents()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func updateRecoveryPending(_ pending: Bool) {
        guard let recovery, recovery.hubAction != nil, let action, action.isEnabled == pending else { return }
        if pending {
            action.setPending("Signing In…")
        } else {
            action.clearFeedback(title: recovery.title, accessibilityLabel: recovery.title)
            action.toolTip = recovery.title
            action.isEnabled = true
        }
        layoutRowContents()
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if oldSize != bounds.size { layoutRowContents() }
    }

    private func layoutRowContents() {
        var right = bounds.width - 16
        if let action {
            let width = action.reservedWidth
            action.frame = NSRect(x: right - width, y: 15, width: width, height: 22)
            action.layoutContents()
            right = action.frame.minX - 8
        }
        let width = max(0, right - 52)
        titleLabel.frame = NSRect(x: 52, y: 26, width: width, height: 18)
        detailLabel.frame = NSRect(x: 52, y: 7, width: width, height: 16)
    }
}

class DirectoryPeerCellView: DirectoryResultCellView {
    let title = textLabel("", .zero, size: CitoMetrics.rowText, weight: .semibold)
    let subtitle = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
    private let badge = roundedView(NSRect(x: 14, y: 12, width: 28, height: 28), radius: 7, color: .clear)
    private let icon = NSImageView(frame: NSRect(x: 6, y: 6, width: 16, height: 16))
    // [DEFER_TO_CONSOLIDATE] Receipt and inspection callers still bind to
    // this base class. The activity list no longer mounts row actions.
    private let unmountedCopy = MenuControl("Copy", frame: .zero)
    var copyControl: MenuControl { unmountedCopy }
    var inspectionId = ""
    var activityItem: ActivityItem? { nil }
    var deleteControl: MenuControl? { nil }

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
        title.frame = NSRect(x: 52, y: 26, width: max(0, bounds.width - 64), height: 18)
        subtitle.frame = NSRect(x: 52, y: 7, width: max(0, bounds.width - 64), height: 16)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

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
    }
}

final class DirectoryNetworkPeerCellView: DirectoryPeerCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("DirectoryPeerCell")

    func configure(with peer: RemotePeer, harnesses: [String: HarnessMeta], showHub: Bool, sessionMenu: NSMenu?) {
        let id = peer.scoped_id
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
        title.toolTip = [title.stringValue, meta].filter { !$0.isEmpty }.joined(separator: " · ")
        title.setAccessibilityHelp(title.toolTip)
        menu = sessionMenu
    }
}

final class DirectoryActivityCellView: DirectoryPeerCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("DirectoryActivityCell")
    private var item: ActivityItem?
    override var activityItem: ActivityItem? { item }
    weak var reader: MessageReaderView?
    override var copyControl: MenuControl { item.flatMap { reader?.copyButton(for: $0.activityIdentity) } ?? super.copyControl }

    func configure(with item: ActivityItem, harnesses: [String: HarnessMeta]) {
        self.item = item
        identifier = Self.reuseID
        let id = item.activityIdentity
        inspectionId = "activity_row:\(id)"
        let harness = item.from_harness ?? item.target_harness
        let headline = [item.senderPrefix(showHub: true) + item.readerDestination,
                        item.hub, relativeTime(item.created_at)].joined(separator: " · ")
        let excerpt = (item.isUnreadHuman ? "Unread · " : "") + item.message.singleLineActivityText
        setLabels(title: headline, subtitle: excerpt, titleID: "act_title:\(id)", detailID: "act_msg:\(id)",
                  harness: harness, visual: resolveHarnessVisual(harness, harnesses: harnesses))
        let host = cleanHostDisplay(item.from_host_name)
        if !host.isEmpty {
            subtitle.toolTip = "\(item.hub) · \(host)"
            title.setAccessibilityHelp(subtitle.toolTip)
        } else {
            title.setAccessibilityHelp(nil)
        }
        title.font = .systemFont(ofSize: CitoMetrics.rowText, weight: item.isUnreadHuman ? .semibold : .medium)
    }
}
