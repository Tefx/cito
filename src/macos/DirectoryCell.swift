import AppKit

extension RemotePeer {
    var copyFeedbackKey: TransientFeedbackStore.Key { .init(.directoryCopy, scoped_id, authority: directoryCopyAddress) }
}

extension ActivityItem {
    // Hub names cannot contain colons; the entire suffix is the opaque signal ID.
    var activityIdentity: String { "\(hub):\(signal_id)" }
    var copyFeedbackKey: TransientFeedbackStore.Key { .init(.activityCopy, activityIdentity) }

    func senderPrefix(showHub _: Bool) -> String {
        "@\(from_user)" + (display_from_title.map { " (\($0))" } ?? "") + " → "
    }

    var replyTarget: String? {
        // A sender address identifies a target, but does not grant permission to reply.
        guard can_reply == true, let from_scoped_id, !from_scoped_id.isEmpty else { return nil }
        return from_scoped_id
    }
}

// AppKit reserves table hits on custom NSControls for row selection. Give the
// existing row actions an ordinary view target without intercepting row hits.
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
            updateRowTextColors()
            for case let control as MenuControl in subviews { control.applyVisualState() }
        }
    }

    func rowTextColor(secondary: Bool = false) -> NSColor {
        if backgroundStyle == .emphasized { return .alternateSelectedControlTextColor }
        return secondary ? CitoPalette.secondaryText : .labelColor
    }

    func updateRowTextColors() {}
}

final class DirectoryCandidateCellView: DirectoryResultCellView {
    private let titleLabel = textLabel("", .zero, size: 13, weight: .semibold)
    private let detailLabel = textLabel("", .zero, size: 11.5, color: CitoPalette.secondaryText)
    private let action: MenuControl?

    init(_ candidate: DirectoryCandidate, visual: HarnessVisual, width: CGFloat, blockedRoute: HubReadiness?,
         onRecover: @escaping (HubReadiness.Recovery) -> Void, onListen: @escaping () -> Void,
         onCopy: @escaping (String, MenuControl) -> Void) {
        let session = "\(candidate.hub):\(candidate.harness):\(candidate.session_id)"
        let id = candidate.endpoint_pid.map { "\(session)@\($0)" } ?? session
        if let blockedRoute {
            let recovery = blockedRoute.recovery ?? .hubSettings
            let button = MenuControl(recovery.title, frame: .zero)
            button.identifier = NSUserInterfaceItemIdentifier("recover_directory:\(id)")
            button.toolTip = candidate.hub.isEmpty ? recovery.title : "\(recovery.title) · \(candidate.hub)"
            button.pressed = { onRecover(recovery) }
            action = button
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
        updateRowTextColors()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    override func updateRowTextColors() {
        titleLabel.textColor = rowTextColor()
        detailLabel.textColor = rowTextColor(secondary: true)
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

final class DirectoryPeerCellView: DirectoryResultCellView {
    let badgeView: SurfaceView
    let unreadAccentBar = roundedView(.zero, radius: 1.5, color: CitoPalette.infoText)
    let rowDivider = roundedView(.zero, radius: 0, color: .labelColor.withAppearanceAlpha(0.05))
    let deleteControl = MenuControl("Delete message", frame: NSRect(x:0,y:0,width:24,height:22), symbol:"xmark")
    var inspectionId = ""
    private(set) var activityItem: ActivityItem?
    private var copyAction: ((MenuControl) -> Void)?
    private var messageAction: (() -> Void)?
    private var deleteAction: (() -> Void)?
    private var heldBadge: SurfaceView?
    private var activityPanelWidth: CGFloat = 0
    private let activityHostLabel = textLabel("", .zero, size: 10.5, color: CitoPalette.secondaryText)
    let badgeIcon: NSImageView
    let line1TitleLabel: NSTextField
    let line1RepoLabel: NSTextField
    let line2UserLabel: NSTextField
    let line2MetaLabel: NSTextField
    let msgControl: MenuControl
    let copyControl: MenuControl

    override init(frame frameRect: NSRect) {
        badgeView = roundedView(NSRect(x: 14, y: 12, width: 28, height: 28), radius: 7, color: .clear)
        badgeIcon = NSImageView(frame: NSRect(x: 6, y: 6, width: 16, height: 16))
        badgeView.addSubview(badgeIcon)
        line1TitleLabel = textLabel("", NSRect(x: 52, y: 26, width: 180, height: 18), size: 13, weight: .semibold, color: .labelColor)
        line1RepoLabel = textLabel("", NSRect(x: 232, y: 26, width: 180, height: 18), size: 11.5, weight: .regular, color: CitoPalette.secondaryText)
        line2UserLabel = textLabel("", NSRect(x: 52, y: 7, width: 80, height: 16), size: 11.5, weight: .medium, color: .labelColor)
        line2MetaLabel = textLabel("", NSRect(x: 132, y: 7, width: 220, height: 16), size: 11.5, weight: .regular, color: CitoPalette.secondaryText)
        msgControl = MenuControl("Message", frame: NSRect(x: 356, y: 16, width: 78, height: 22), leadingSymbol: "bubble.left")
        copyControl = MenuControl("", frame: NSRect(x: 440, y: 16, width: 104, height: 22), leadingSymbol: "doc.on.doc")
        super.init(frame: frameRect)
        identifier = NSUserInterfaceItemIdentifier("DirectoryPeerCell")
        addSubview(badgeView)
        unreadAccentBar.identifier = NSUserInterfaceItemIdentifier("unread_accent_bar")
        rowDivider.identifier = NSUserInterfaceItemIdentifier("activity_row_divider")
        addSubview(unreadAccentBar); addSubview(rowDivider)
        deleteControl.style = .subtleHeader
        addSubview(deleteControl)
        addSubview(line1TitleLabel)
        addSubview(line1RepoLabel)
        activityHostLabel.lineBreakMode = .byTruncatingMiddle
        activityHostLabel.isHidden = true
        addSubview(activityHostLabel)
        addSubview(line2UserLabel)
        addSubview(line2MetaLabel)
        addSubview(msgControl)
        addSubview(copyControl)
        addSubview(DirectoryActionHitView([deleteControl, msgControl, copyControl], frame: bounds))
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    override func updateRowTextColors() {
        let read = activityItem?.unread == false
        line1TitleLabel.textColor = rowTextColor(secondary: read)
        line1RepoLabel.textColor = rowTextColor(secondary: true)
        line2UserLabel.textColor = rowTextColor()
        line2MetaLabel.textColor = rowTextColor(secondary: activityItem?.unread != true)
        activityHostLabel.textColor = rowTextColor(secondary: true)
    }

    private static func activityMessageWidth(_ rowWidth: CGFloat) -> CGFloat { max(0, rowWidth - 68) }

    static func selectedActivityHeight(_ message: String, rowWidth: CGFloat) -> CGFloat {
        let width = activityMessageWidth(rowWidth)
        let font = NSFont.systemFont(ofSize: 12)
        guard measureTextWidth(message, font: font) > width || message.contains("\n") else { return 60 }
        return min(108, max(60, 44 + measureWrappedHeight(message, width: width, font: font)))
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if oldSize != bounds.size { layoutRowContents() }
    }

    private func layoutRowContents() {
        let right = bounds.width - 16
        if let item = activityItem {
            let height = bounds.height
            let expanded = height > 60
            badgeView.frame.origin.y = height - 40
            deleteControl.frame.origin.y = height - 30
            copyControl.frame.origin.y = height - 30
            msgControl.frame.origin.y = height - 30
            line1TitleLabel.frame.origin.y = height - 28
            line1RepoLabel.frame.origin.y = height - 28
            unreadAccentBar.frame.size.height = max(0, height - 16)
            deleteControl.frame.origin.x = right - deleteControl.frame.width
            copyControl.frame.origin.x = deleteControl.frame.minX - 6 - copyControl.frame.width
            msgControl.frame.origin.x = copyControl.frame.minX - 6 - msgControl.frame.width
            var titleRight = (msgControl.isHidden ? copyControl.frame.minX : msgControl.frame.minX) - 6
            // Use the panel width, not the narrower column left by a legacy scroller.
            let panelWidth = enclosingScrollView?.bounds.width ?? activityPanelWidth
            let titleFloor = 140 + 80 * min(1, max(0, (panelWidth - 560) / (736 - 560)))
            let chipBoundary = line1TitleLabel.frame.minX + titleFloor
            let chipGap: CGFloat = 4
            // Allocate from the trailing edge; clip metadata, never borrow from the title.
            func placeChip(_ view: NSView, width: CGFloat, y: CGFloat, reserving: CGFloat = 0) {
                let available = min(width, titleRight - chipBoundary - chipGap - reserving)
                view.isHidden = available < 24
                guard !view.isHidden else { return }
                view.frame.origin = NSPoint(x: titleRight - available, y: y)
                view.frame.size.width = available
                titleRight = view.frame.minX - chipGap
            }
            let chipFont = NSFont.systemFont(ofSize: 10.5)
            let timeWidth = measureTextWidth(line1RepoLabel.stringValue, font: chipFont) + 4
            placeChip(line1RepoLabel, width: min(72, timeWidth), y: height - 28)
            let host = activityHostLabel.stringValue
            let hostWidth = host.isEmpty ? 0 : max(24, measureTextWidth(host, font: chipFont))
            if let heldBadge, let label = heldBadge.subviews.first as? NSTextField, let detail = heldBadge.toolTip {
                let fullWidth = measureTextWidth(detail, font: label.font ?? .systemFont(ofSize: 8.5)) + 10
                let hostAllowance = hostWidth > 0 ? 24 + chipGap : 0
                let fitsDetail = fullWidth <= min(160, titleRight - chipBoundary - chipGap - hostAllowance)
                let title = fitsDetail ? detail : "Held"
                let badgeWidth = fitsDetail ? fullWidth : 32
                placeChip(heldBadge, width: badgeWidth, y: height - 27, reserving: hostAllowance)
                label.frame.size.width = heldBadge.frame.width
                if label.stringValue != title { label.stringValue = title }
            }
            if hostWidth > 0 { placeChip(activityHostLabel, width: min(104, hostWidth), y: height - 28) }
            else { activityHostLabel.isHidden = true }
            line1TitleLabel.frame.size.width = max(0, titleRight - line1TitleLabel.frame.minX)
            line1TitleLabel.setAccessibilityHelp(activityHostLabel.isHidden ? activityHostLabel.toolTip : nil)
            let messageHeight = expanded ? height - 42 : 18
            line2MetaLabel.maximumNumberOfLines = expanded ? 4 : 1
            line2MetaLabel.lineBreakMode = expanded ? .byWordWrapping : .byTruncatingTail
            line2MetaLabel.cell?.truncatesLastVisibleLine = true
            line2MetaLabel.stringValue = expanded ? item.message : item.message.replacingOccurrences(of:"\\s*\\n+\\s*",with:"  ",options:.regularExpression)
            line2MetaLabel.frame = NSRect(x:52,y:height - 34 - messageHeight,width:Self.activityMessageWidth(bounds.width),height:messageHeight)
            rowDivider.frame.size.width = bounds.width
        } else {
            msgControl.frame.origin.x = right - msgControl.frame.width
            let copyRight = msgControl.isHidden ? right : msgControl.frame.minX - 6
            copyControl.frame.origin.x = copyRight - copyControl.frame.width
            let textRight = copyControl.frame.minX - 8
            let left = line1TitleLabel.frame.minX
            let room = max(0, textRight - left)
            line1TitleLabel.frame.size.width = min(room, measureTextWidth(line1TitleLabel.stringValue, font: .systemFont(ofSize: 13, weight: .semibold)) + 4)
            line1RepoLabel.frame.origin.x = line1TitleLabel.frame.maxX
            line1RepoLabel.frame.size.width = max(0, textRight - line1RepoLabel.frame.minX)
            line2UserLabel.frame.size.width = min(room, measureTextWidth(line2UserLabel.stringValue, font: .systemFont(ofSize: 11.5, weight: .medium)) + 2)
            line2MetaLabel.frame.origin.x = line2UserLabel.isHidden ? left : line2UserLabel.frame.maxX
            line2MetaLabel.frame.size.width = max(0, textRight - line2MetaLabel.frame.minX)
        }
    }

    func configure(with peer: RemotePeer, harnesses: [String: HarnessMeta], showHub: Bool, onCopy: @escaping (MenuControl) -> Void, onMessage: (() -> Void)? = nil) {
        let samePeer = inspectionId == "dir_peer:\(peer.scoped_id)"
        if !samePeer {
            copyControl.setHovered(false); msgControl.setHovered(false); deleteControl.setHovered(false)
            for control in [deleteControl, msgControl, copyControl] { control.invalidatePress() }
        }
        activityItem = nil
        copyAction = onCopy
        messageAction = onMessage
        deleteAction = nil
        heldBadge?.isHidden = true
        activityHostLabel.isHidden = true
        badgeView.frame.origin.y = 12
        unreadAccentBar.isHidden = true; deleteControl.isHidden = true; rowDivider.isHidden = true
        if deleteControl.pressed != nil { deleteControl.pressed = nil }
        line1TitleLabel.font = .systemFont(ofSize:13,weight:.semibold)
        line2MetaLabel.font = .systemFont(ofSize:11.5)
        updateRowTextColors()
        msgControl.style = .neutral; copyControl.style = .neutral
        line2MetaLabel.maximumNumberOfLines = 1
        line2MetaLabel.lineBreakMode = .byTruncatingTail
        line2MetaLabel.cell?.truncatesLastVisibleLine = false
        inspectionId = "dir_peer:\(peer.scoped_id)"
        let visual = resolveHarnessVisual(peer.harness, harnesses: harnesses)
        configureBadge(badgeView,icon:badgeIcon,id:peer.harness,iconPath:visual.iconPath,symbol:visual.symbol,title:visual.name,tint:visual.tint,inset:6)

        let short = peer.display_address
        let copyAccessibilityLabel = "Copy address \(peer.directoryCopyAddress)"
        let copyFont = NSFont.monospacedSystemFont(ofSize: 11, weight: .medium)
        let shownAddress = compactAddressLabel(short,maxWidth:190,font:copyFont,paddingX:11)
        copyControl.isHidden = false
        copyControl.label.font = copyFont
        copyControl.setLeadingSymbol("doc.on.doc")
        copyControl.clearFeedback(title: shownAddress, accessibilityLabel: copyAccessibilityLabel)
        copyControl.reservedTitles = [(shownAddress, "doc.on.doc"), ("✓ Copied", nil)]
        copyControl.maximumWidth = 190
        copyControl.frame = NSRect(x: 0, y: 15, width: copyControl.reservedWidth, height: 22)
        copyControl.showFeedback(key: peer.copyFeedbackKey)
        copyControl.toolTip = peer.directoryCopyAddress
        copyControl.identifier = NSUserInterfaceItemIdentifier("copy_dir:\(peer.scoped_id)")
        if !samePeer || copyControl.pressed == nil {
            copyControl.pressed = { [weak self, weak copyControl] in
                if let control = copyControl { self?.copyAction?(control) }
            }
        }

        let msgWidth: CGFloat = MenuControl.intrinsicWidth("Message", leadingSymbol:"bubble.left")
        msgControl.isHidden = onMessage == nil
        msgControl.frame = NSRect(x: 0, y: 15, width: msgWidth, height: 22)
        msgControl.setLeadingSymbol("bubble.left")
        msgControl.label.font = .systemFont(ofSize: 11, weight: .medium)
        msgControl.label.stringValue = "Message"
        msgControl.setAccessibilityLabel("Message")
        msgControl.toolTip = "Message \(peer.display_address)"
        msgControl.identifier = NSUserInterfaceItemIdentifier("msg_dir:\(peer.scoped_id)")
        if !samePeer || (onMessage != nil) != (msgControl.pressed != nil) {
            msgControl.pressed = onMessage == nil ? nil : { [weak self] in self?.messageAction?() }
        }

        let displayTitle = normalizedSessionTitle(peer.title, displayTitle: peer.display_title,
            useAppTitle: peer.use_app_title, appName: visual.name)
        line1TitleLabel.stringValue = displayTitle
        line1TitleLabel.frame = NSRect(x: 52, y: 26, width: 0, height: 18)
        line1TitleLabel.identifier = NSUserInterfaceItemIdentifier("dir_title:\(peer.scoped_id)")

        let branchSuffix = sessionBranchSuffix(peer.branch)
        let cwd = peer.cwd ?? ""
        let shortCwd = compactHomePath(cwd)
        let context = (peer.repo ?? "").isEmpty ? (peer.harness == "human" ? "" : shortCwd) : peer.repo ?? ""
        let repoText = (context.isEmpty ? "" : " · \(context)") + branchSuffix
        line1RepoLabel.font = .systemFont(ofSize:11)
        line1RepoLabel.isHidden = false
        let description = displayTitle + repoText + (showHub ? peer.hub.map { " · \($0)" } ?? "" : "")
        line1TitleLabel.toolTip = description
        line1TitleLabel.setAccessibilityHelp(description)
        line1TitleLabel.lineBreakMode = .byTruncatingMiddle
        line1RepoLabel.toolTip = repoText.isEmpty ? nil : repoText
        line1RepoLabel.setAccessibilityHelp(line1RepoLabel.toolTip)
        line1RepoLabel.lineBreakMode = .byTruncatingMiddle
        line1RepoLabel.stringValue = repoText
        line1RepoLabel.frame = NSRect(x: 0, y: 26, width: 0, height: 18)
        line1RepoLabel.identifier = NSUserInterfaceItemIdentifier("dir_repo:\(peer.scoped_id)")

        let userText = "@\(peer.user)"
        line2UserLabel.isHidden = false
        line2UserLabel.toolTip = userText
        line2UserLabel.stringValue = userText
        line2UserLabel.frame = NSRect(x: 52, y: 7, width: 0, height: 16)
        line2UserLabel.identifier = NSUserInterfaceItemIdentifier("dir_user:\(peer.scoped_id)")

        var seenHosts = Set<String>()
        let devices = displayAttachments((peer.attachments ?? []).filter { $0.location == "device" })
        let hosts = devices.map { cleanHostDisplay($0.display_name) }
            .filter { !$0.isEmpty && seenHosts.insert($0).inserted }
        let hostText = hosts.isEmpty ? cleanHostDisplay(peer.host_name) : hosts.joined(separator: ", ")
        let segments = [visual.name, hostText, peer.display_about ?? ""].filter { !$0.isEmpty }
        line2MetaLabel.stringValue = " · " + segments.joined(separator: " · ")
        line2MetaLabel.frame = NSRect(x: 0, y: 7, width: 0, height: 16)
        line2MetaLabel.identifier = NSUserInterfaceItemIdentifier("dir_meta:\(peer.scoped_id)")
        line2MetaLabel.toolTip = line2MetaLabel.stringValue
        layoutRowContents()
        copyControl.layoutContents(); msgControl.layoutContents()
    }

    func configureActivity(with item: ActivityItem, panelWidth: CGFloat, harnesses: [String: HarnessMeta], showHub: Bool, canDelete: Bool, onCopy: @escaping (MenuControl) -> Void, onDelete: @escaping () -> Void, onReply: @escaping () -> Void) {
        let sameItem = activityItem?.hub == item.hub && activityItem?.signal_id == item.signal_id
        if !sameItem {
            copyControl.setHovered(false); msgControl.setHovered(false); deleteControl.setHovered(false)
            for control in [deleteControl, msgControl, copyControl] { control.invalidatePress() }
        }
        copyAction = onCopy
        deleteAction = onDelete
        messageAction = onReply
        activityItem = item
        activityPanelWidth = panelWidth
        let identity = item.activityIdentity
        inspectionId = "activity_row:\(identity)"
        let harness = item.from_harness ?? item.target_harness
        let visual = resolveHarnessVisual(harness, harnesses:harnesses)
        configureBadge(badgeView,icon:badgeIcon,id:harness,iconPath:visual.iconPath,symbol:visual.symbol,title:visual.name,tint:visual.tint,inset:6)
        let canReply = item.replyTarget != nil
        let copyFont = NSFont.systemFont(ofSize: 11, weight: .medium)
        let replyW = MenuControl.intrinsicWidth("Reply", font:copyFont, leadingSymbol:"arrowshape.turn.up.left")
        unreadAccentBar.isHidden = !item.unread
        unreadAccentBar.frame = NSRect(x:4,y:8,width:3,height:0)
        rowDivider.isHidden = false; rowDivider.frame = NSRect(x:0,y:0,width:bounds.width,height:1)
        deleteControl.isHidden = false
        deleteControl.isEnabled = canDelete
        deleteControl.frame = NSRect(x:0,y:0,width:24,height:22)
        deleteControl.identifier = NSUserInterfaceItemIdentifier("delete_activity:\(identity)")
        deleteControl.toolTip = "Delete message"
        if !sameItem || deleteControl.pressed == nil {
            deleteControl.pressed = { [weak self] in self?.deleteAction?() }
        }
        msgControl.isHidden = !canReply
        msgControl.style = .neutral
        msgControl.frame = NSRect(x:0,y:0,width:replyW,height:22)
        msgControl.setLeadingSymbol("arrowshape.turn.up.left")
        msgControl.label.stringValue = "Reply"
        msgControl.setAccessibilityLabel("Reply")
        msgControl.toolTip = "Reply"
        msgControl.identifier = NSUserInterfaceItemIdentifier("reply_activity:\(identity)")
        if !sameItem || canReply != (msgControl.pressed != nil) {
            msgControl.pressed = canReply ? { [weak self] in self?.messageAction?() } : nil
        }
        copyControl.isHidden = false
        copyControl.style = .neutral
        copyControl.label.font = copyFont
        copyControl.setLeadingSymbol("doc.on.doc")
        copyControl.clearFeedback(title: "Copy", accessibilityLabel: "Copy message")
        copyControl.reservedTitles = [("Copy", "doc.on.doc"), ("✓ Copied", nil)]
        copyControl.maximumWidth = .greatestFiniteMagnitude
        copyControl.frame = NSRect(x: 0, y: 0, width: max(66, copyControl.reservedWidth), height: 22)
        copyControl.showFeedback(key: item.copyFeedbackKey)
        copyControl.toolTip = "Copy message"
        copyControl.identifier = NSUserInterfaceItemIdentifier("copy_activity_msg:\(identity)")
        if !sameItem || copyControl.pressed == nil {
            copyControl.pressed = { [weak self, weak copyControl] in
                if let control = copyControl { self?.copyAction?(control) }
            }
        }
        copyControl.applyVisualState()
        let held = item.held_reason.flatMap { reason in
            reason.isEmpty ? nil : ["stale_generation":"App reloaded","driver_unavailable":"App unavailable",
                "session_switched":"Conversation changed","unlistened":"Listening paused",
                "unlistened_before_dispatch":"Listening paused","fenced_before_dispatch":"Connection changed",
                "sender_ack_timeout":"Awaiting acknowledgment","card_oversize":"Message too large",
                "authority_mismatch":"Sender authority changed"][reason] ?? "Delivery delayed"
        }
        line1TitleLabel.stringValue = item.senderPrefix(showHub: showHub) + (item.target_harness == "human" ? "You" : item.target_title)
        line1TitleLabel.font = .systemFont(ofSize:12.5,weight:item.unread ? .semibold : .medium)
        updateRowTextColors()
        line1TitleLabel.frame = NSRect(x:52,y:0,width:0,height:18)
        line1TitleLabel.lineBreakMode = .byTruncatingMiddle
        line1TitleLabel.toolTip = line1TitleLabel.stringValue
        line1TitleLabel.setAccessibilityHelp(nil)
        line1TitleLabel.identifier = NSUserInterfaceItemIdentifier("act_title:\(identity)")
        line1RepoLabel.stringValue = relativeTime(item.created_at)
        line1RepoLabel.toolTip = nil
        line1RepoLabel.setAccessibilityHelp(nil)
        line1RepoLabel.font = .systemFont(ofSize: 10.5)
        line1RepoLabel.lineBreakMode = .byTruncatingTail
        line1RepoLabel.frame = NSRect(x: 0, y: 0, width: 0, height: 18)
        line1RepoLabel.identifier = NSUserInterfaceItemIdentifier("act_time:\(identity)")
        let host = cleanHostDisplay(item.from_host_name)
        activityHostLabel.stringValue = (showHub ? [item.hub, host] : [host]).filter { !$0.isEmpty }.joined(separator: " · ")
        activityHostLabel.toolTip = activityHostLabel.stringValue.isEmpty ? nil : activityHostLabel.stringValue
        activityHostLabel.frame.size.height = 18
        activityHostLabel.identifier = NSUserInterfaceItemIdentifier("act_host:\(identity)")
        heldBadge?.removeFromSuperview(); heldBadge=nil
        if let reason=held {
            let badge=makePillBadge("Held: " + reason,id:"act_held:\(identity)",height:16,font:.systemFont(ofSize:8.5,weight:.medium),textColor:CitoPalette.warningText,fill:CitoPalette.warningSurface,border:CitoPalette.warningBorder,paddingX:5,minWidth:0)
            badge.toolTip = "Held: " + reason
            (badge.subviews.first as? NSTextField)?.lineBreakMode = .byTruncatingTail
            addSubview(badge); heldBadge=badge
        }
        line2UserLabel.isHidden = true
        line2MetaLabel.toolTip = item.message
        line2MetaLabel.font = .systemFont(ofSize:12)
        layoutRowContents()
        msgControl.layoutContents(); copyControl.layoutContents()
        line2MetaLabel.identifier = NSUserInterfaceItemIdentifier("act_msg:\(identity)")
    }
}
