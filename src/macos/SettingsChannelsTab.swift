import AppKit

// Manifest copy can exceed a whole action row. Keep the complete title in
// accessibility and help, and use a short operation name at every width.
private func channelActionTitle(_ title: String, fallback: String, symbol: String? = nil) -> String {
    MenuControl.intrinsicWidth(title, leadingSymbol: symbol) <= 130 ? title : fallback
}

private func channelTestResult(_ channel: ChannelSetupItem, ui: ChannelUiState?) -> ChannelUiState.TestResult? {
    guard channel.warning != true || ui?.testResultIsLatest == true else { return nil }
    return ui?.testResult
}

private func channelDetailColor(_ channel: ChannelSetupItem?, result: ChannelUiState.TestResult?) -> NSColor {
    if result?.tone == .failure { return CitoPalette.dangerText }
    if result?.tone == .advisory || channel?.warning == true { return CitoPalette.warningText }
    return CitoPalette.secondaryText
}

private func channelStatus(_ channel: ChannelSetupItem?, testFailed: Bool, readiness: HubReadiness,
                           freshness: ChannelInventoryStatus) -> (String, CitoPalette.Status) {
    guard readiness == .connected else { return (readiness.availabilityLabel, .neutral) }
    guard freshness == .current, let channel else { return ("Status Unknown", .neutral) }
    if channel.has_hub_service == true, channel.hub_ready != true, channel.can_unpair == true {
        return ("Service Not Ready", .warning)
    }
    switch testFailed ? "error" : channel.status {
    case "ready": return ("Connected", .success)
    case "paused": return ("Paused", .warning)
    case "pairing_pending": return ("Pairing…", .information)
    case "error": return ("Error", .danger)
    default: return (channel.hub_provided || channel.status == "hub_ready" ? "Account Not Paired" : "Not Set Up", .neutral)
    }
}

private func updateChannelStatus(_ label: NSTextField, _ text: String, _ status: CitoPalette.Status) {
    label.stringValue = text
    label.toolTip = text
    label.setAccessibilityLabel(text)
    label.textColor = status.textColor
    label.frame.size.width = label.requiredSingleLineWidth
}

private enum HubServiceState {
    case hidden, readOnly, summary, editor

    init(_ channel: ChannelSetupItem, editing: Bool) {
        if channel.has_hub_service == true, channel.can_configure_hub == true {
            self = editing || channel.hub_ready != true ? .editor : .summary
        } else if channel.has_hub_service == true || channel.supports_outbound_only == true,
                  channel.hub_ready == true || channel.error_origin == "hub" {
            self = .readOnly
        } else {
            self = .hidden
        }
    }

    func title(_ channel: ChannelSetupItem) -> String {
        let name = channel.service_label.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 } ?? channel.display_name
        guard channel.hub_ready == true else { return "\(channel.display_name) Service" }
        let delivery = channel.projectedDeliveryMode == .outboundOnly ? "Alerts only" : "Replies enabled"
        let editingMode = self == .editor && channel.supports_outbound_only == true
        return editingMode ? "\(name) · Current: \(delivery)" : "\(name) · \(delivery)"
    }

    func status(_ channel: ChannelSetupItem?, readiness: HubReadiness,
                freshness: ChannelInventoryStatus) -> (String, CitoPalette.Status)? {
        // Cached rows may keep an editor mounted, but do not prove service health.
        guard readiness == .connected, freshness == .current, let channel else { return nil }
        if channel.error_origin == "hub" { return ("Service needs attention", .danger) }
        guard self == .editor, channel.hub_ready != true else { return nil }
        return ("Service Token Required", .neutral)
    }
}

enum ChannelDeliveryMode: String, CaseIterable {
    case primary
    case outboundOnly = "outbound_only"

    var title: String { self == .primary ? "Replies & Alerts (Primary)" : "Alerts Only (Shared Bot)" }
}

extension ChannelSetupItem {
    fileprivate var projectedDeliveryMode: ChannelDeliveryMode { inbound_mode.flatMap(ChannelDeliveryMode.init(rawValue:)) ?? .primary }

    func editorDeliveryMode(_ ui: ChannelUiState?) -> ChannelDeliveryMode {
        ui?.deliveryMode ?? projectedDeliveryMode
    }
}

// The mounted document owns its editor routing until AppKit releases it.
final class ChannelsSettingsView: NSView, NSTextFieldDelegate {
    let hub: String
    var channels: [ChannelSetupItem] { builtPresentation.inventory }
    private let authority: Hub?
    private var principal: String { authority?.channelEditorPrincipal ?? "local" }
    var settlementFocus: [String]?
    private weak var companion: Companion?
    private var actionRefreshes: [() -> Void] = []
    private var inboxRefresh: ((ChannelsPresentation) -> Void)?
    private weak var inboxFooter: NSView?
    fileprivate private(set) var displayedInbox: ChannelsPresentation?
    private var builtPresentation: ChannelsPresentation

    fileprivate func bindInbox(_ inbox: ChannelsPresentation, footer: NSView, refresh: @escaping (ChannelsPresentation) -> Void) {
        inboxFooter = footer
        displayedInbox = inbox
        inboxRefresh = refresh
        refresh(inbox)
    }

    fileprivate func canRetainInbox(for inbox: ChannelsPresentation, in companion: Companion) -> Bool {
        let built = builtPresentation
        return ownsAuthority(in: companion) && settlementFocus == nil && inboxFooter != nil && built.user == inbox.user &&
            built.enabledHubs == inbox.enabledHubs && built.scopeListener == inbox.scopeListener && (built.thisMac == nil) == (inbox.thisMac == nil)
    }

    fileprivate func replaceDestinationsIfNeeded(_ inbox: ChannelsPresentation) -> CGFloat? {
        let built = builtPresentation
        guard built.inventory != inbox.inventory || built.editors != inbox.editors ||
              built.feedbackDeadlines != inbox.feedbackDeadlines else { return nil }
        // Keep the account controls mounted. Destination actions must bind to
        // the new revision, including when only an enabled flag changed.
        actionRefreshes.removeAll()
        for view in subviews.reversed() {
            if view === inboxFooter { break }
            view.removeFromSuperview()
        }
        builtPresentation = inbox
        displayedInbox = inbox
        inboxRefresh?(inbox)
        return inboxFooter?.frame.minY
    }

    init(inbox: ChannelsPresentation, authority: Hub?, companion: Companion) {
        self.hub = inbox.hub
        self.authority = authority
        self.builtPresentation = inbox
        self.companion = companion
        super.init(frame: NSRect(x: 0, y: 0, width: 520, height: 368))
    }

    required init?(coder: NSCoder) { nil }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        // A legacy scroller can retile the document after its scroll view has
        // completed layout. Settle the native separators at the new width.
        if oldSize.width != bounds.width { layoutSubtreeIfNeeded() }
    }

    func documentHeight(for viewportHeight: CGFloat) -> CGFloat {
        let bottomCard = subviews.map { $0.frame.minY }.min() ?? bounds.height
        // Match the top inset and reserve the gap inside the account card.
        return max(viewportHeight, bounds.height - bottomCard + CitoMetrics.gap)
    }

    func channelField(_ id: String) -> (ChannelSetupItem, ChannelFieldItem)? {
        for channel in channels {
            if let field = channel.fields.first(where: { id == "channel_field:\(channel.id):\($0.key)" }) {
                return (channel, field)
            }
        }
        return nil
    }

    func control(_ control: NSControl, textShouldBeginEditing fieldEditor: NSText) -> Bool {
        companion?.control(control, textShouldBeginEditing: fieldEditor) ?? false
    }

    func controlTextDidChange(_ notification: Notification) {
        guard let selfUI = companion,
              let field = notification.object as? NSTextField, let id = field.identifier?.rawValue,
              let (channel, schema) = channelField(id) else { return }
        updateDraft(field.stringValue, channel: channel, schema: schema, in: selfUI)
    }

    @objc func toggleBooleanField(_ sender: NSButton) {
        guard let selfUI = companion,
              let id = sender.identifier?.rawValue,
              let (channel, schema) = channelField(id) else { return }
        updateDraft(sender.state == .on ? "true" : "false", channel: channel, schema: schema, in: selfUI)
    }

    @objc func toggleInboxAcknowledgement(_ sender: SettingsCheckbox) {
        guard let companion else { return }
        let enabled = sender.state == .on
        guard let inbox = displayedInbox else { return }
        // The Hub receipt, not the local click, owns the committed value.
        sender.state = inbox.ackOnDelivery ? .on : .off
        guard inbox.inboxCurrent, ownsAuthority(in: companion) else { return }
        companion.updateInbox(ackOnDelivery: enabled, from: inbox)
    }

    fileprivate func ownsAuthority(in companion: Companion) -> Bool {
        guard companion.effectiveChannelHub == hub else { return false }
        let current = companion.channelHubMetadata(hub)
        guard let authority else { return current == nil }
        return authority.sharesChannelAuthority(with: current)
    }

    // Document rows are top-pinned. Move the lower rows down first; fitting the
    // document to its content then leaves those rows anchored at the bottom.
    private func reserveSpace(_ delta: CGFloat, below y: CGFloat) {
        guard delta != 0 else { return }
        for row in subviews where row.frame.minY < y { row.frame.origin.y -= delta }
    }

    fileprivate func refreshInventoryDiagnostic(_ inbox: ChannelsPresentation, allowance: CGFloat) {
        guard let companion, let heading: NSTextField = companion.findView(in: self, id: "external_channels_heading") else { return }
        let diagnostic = inbox.error.flatMap { error -> String? in
            guard let request = error.testRequestID else { return error.message }
            // bindCard has already refreshed the mounted detail, even during an editor freeze.
            let owned = inbox.inventory.contains { channel in
                guard let result = channelTestResult(channel, ui: inbox.editors[editorKey(channel.id, in: companion)]),
                      result.tone == .advisory, result.requestID == request,
                      let label: NSTextField = companion.findView(in: self, id: "settings_channel_detail:\(channel.id)") else { return false }
                return !label.isHiddenOrHasHiddenAncestor
            }
            return owned ? nil : error.message
        }
        if let retry = subviews.first(where: { $0.identifier?.rawValue == "retry_channel_inventory" }) as? MenuControl {
            let wasHidden = retry.isHidden
            retry.isHidden = inbox.freshness != .error && (inbox.error?.testRequestID != nil || inbox.error == nil)
            retry.isEnabled = ownsAuthority(in: companion) && companion.settingsChannels.subscription?.request == nil
            if wasHidden != retry.isHidden { window?.recalculateKeyViewLoop() }
        }
        let id = diagnostic == nil ? "channels_managed_notice" : "channel_inventory_error"
        let message = diagnostic ?? inbox.inventoryNotice
        let existing = subviews.compactMap { $0 as? NSTextField }.first {
            $0.identifier?.rawValue == "channel_inventory_error" || $0.identifier?.rawValue == "channels_managed_notice"
        }
        guard existing?.stringValue != message || (existing != nil && existing?.identifier?.rawValue != id) else { return }
        let oldSpace = existing.map { $0.frame.height + CitoMetrics.relatedGap } ?? 0
        existing?.removeFromSuperview()
        let width = bounds.width - 2 * CitoMetrics.settingsInset
        let height = message.map { measureWrappedHeight($0, width: width - allowance, font: .systemFont(ofSize: CitoMetrics.supportingText)) }
        reserveSpace((height.map { $0 + CitoMetrics.relatedGap } ?? 0) - oldSpace, below: heading.frame.minY)
        if let message, let height {
            let notice = textLabel(message, NSRect(x: heading.frame.minX, y: heading.frame.minY - CitoMetrics.inlineGap - height, width: width, height: height),
                                   size: CitoMetrics.supportingText, color: diagnostic == nil ? CitoPalette.secondaryText : CitoPalette.dangerText)
            notice.identifier = NSUserInterfaceItemIdentifier(id)
            notice.autoresizingMask = [.width, .minYMargin]
            notice.maximumNumberOfLines = 0; notice.lineBreakMode = .byWordWrapping
            notice.toolTip = message
            addSubview(notice, positioned: .above, relativeTo: heading)
        }
    }

    func refreshMountedInbox() {
        guard let companion else { return }
        let inbox = companion.channelsPresentation(hub: hub)
        displayedInbox = inbox
        inboxRefresh?(inbox)
        if let scroll = enclosingScrollView {
            refreshInventoryDiagnostic(inbox, allowance: settingsScrollerAllowance(scroll))
            frame.size.height = documentHeight(for: scroll.contentSize.height)
        }
        window?.recalculateKeyViewLoop()
    }

    private func editorKey(_ id: String, in companion: Companion) -> String {
        companion.channelEditorKey(hub: hub, principal: principal, channel: id)
    }

    fileprivate func currentChannel(_ id: String, in companion: Companion) -> ChannelSetupItem? {
        guard ownsAuthority(in: companion) else { return nil }
        return companion.settingsChannels.inventory[hub]?.first { $0.id == id }
    }

    fileprivate func canAct(in companion: Companion) -> Bool {
        ownsAuthority(in: companion) && companion.channelValidity(hub).allowsActions
    }

    // A retained row may describe an editor, but cannot retarget a mutation.
    fileprivate func matchesTarget(_ displayed: ChannelSetupItem, _ current: ChannelSetupItem) -> Bool {
        displayed.channel_authority == current.channel_authority &&
            displayed.channel_binding_revision == current.channel_binding_revision &&
            displayed.service_identity == current.service_identity
    }

    fileprivate func channelAction(_ op: String, on displayed: ChannelSetupItem) -> [String: Any] {
        var action: [String: Any] = ["op": op, "hub": hub, "channel_id": displayed.id]
        action["expected_authority"] = displayed.channel_authority?.wireValue
        action["expected_channel_binding"] = displayed.channel_binding_revision
        action["expected_service_identity"] = displayed.service_identity
        return action
    }

    fileprivate func pending(_ op: String, channel id: String, in companion: Companion) -> Bool {
        let target = Companion.ControlTarget(hub: hub, authority: authority.map(Companion.ControlAuthority.init),
                                             op: op, object: .channel(id))
        return companion.pendingControls.values.contains { $0.bannerOwner.control == target }
    }

    fileprivate func bindLocalDraftAction(_ control: MenuControl) {
        actionRefreshes.append { [weak self, weak control] in
            guard let self, let companion else { return }
            control?.isEnabled = ownsAuthority(in: companion) && !companion.draftEditFenceActive
        }
    }

    fileprivate func bindInventoryControl(_ control: NSControl, channel id: String,
                                          allows: @escaping (ChannelSetupItem, Companion) -> Bool) {
        actionRefreshes.append { [weak self, weak control] in
            guard let self, let control, let companion else { return }
            control.isEnabled = canAct(in: companion) && currentChannel(id, in: companion).map { allows($0, companion) } == true
        }
    }

    fileprivate func canEditDeliveryMode(_ row: ChannelSetupItem, in companion: Companion) -> Bool {
        canAct(in: companion) && !companion.draftEditFenceActive && row.can_configure_hub == true &&
            row.supports_outbound_only == true && !pending("save_hub_service", channel: row.id, in: companion)
    }

    fileprivate func bindDeliveryMode(_ picker: InventoryPicker, channel id: String) {
        actionRefreshes.append { [weak self, weak picker] in
            guard let self, let picker, let companion else { return }
            guard let current = currentChannel(id, in: companion) else { picker.isEnabled = false; return }
            let ui = companion.settingsChannels.editors[editorKey(id, in: companion)]
            let target = current.editorDeliveryMode(ui).rawValue
            if picker.selectedItem?.identifier?.rawValue != target {
                picker.select(picker.itemArray.first { $0.identifier?.rawValue == target })
            }
            picker.isEnabled = canEditDeliveryMode(current, in: companion)
        }
    }

    fileprivate func bindAction(_ control: MenuControl, channel id: String, operation: String? = nil,
                                pendingTitle: String? = nil, allows: @escaping (ChannelSetupItem, Companion) -> Bool) {
        let pressed = control.pressed
        let title = control.label.stringValue, tooltip = control.toolTip, label = control.accessibilityLabel(), symbol = control.symbolName
        let refresh: () -> Void = { [weak self, weak control] in
            guard let self, let control, let companion else { return }
            if let operation, let pendingTitle, pending(operation, channel: id, in: companion) {
                if control.label.stringValue != pendingTitle { control.setPending(pendingTitle) }
                return
            }
            if let pendingTitle, control.label.stringValue == pendingTitle {
                control.clearFeedback(title: title, accessibilityLabel: label)
                control.setLeadingSymbol(symbol)
                control.toolTip = tooltip
            }
            control.isEnabled = canAct(in: companion) && currentChannel(id, in: companion).map { current in
                self.channels.first { $0.id == id }.map { self.matchesTarget($0, current) } == true && allows(current, companion)
            } == true
        }
        control.pressed = { [weak control] in
            refresh()
            if control?.isEnabled == true { pressed?() }
        }
        actionRefreshes.append(refresh)
    }

    fileprivate func bindServiceStatus(_ label: NSTextField, title: NSTextField, channel id: String, state: HubServiceState,
                                       layout: @escaping (Bool) -> Void) {
        actionRefreshes.append { [weak self, weak label] in
            guard let self, let companion, let label else { return }
            let current = currentChannel(id, in: companion)
            if let current {
                title.stringValue = state.title(current)
                title.toolTip = title.stringValue
                makeAccessible(title, role: .staticText, name: title.stringValue)
            }
            let status = state.status(current, readiness: companion.channelHubReadiness(hub),
                                      freshness: companion.channelFreshness(hub))
            label.isHidden = status == nil
            if let (text, tone) = status { updateChannelStatus(label, text, tone) }
            layout(current?.can_configure_hub == true)
        }
    }

    func fieldText(channel: ChannelSetupItem, schema: ChannelFieldItem, in companion: Companion) -> String {
        companion.settingsChannels.editors[editorKey(channel.id, in: companion)]?.drafts[companion.channelDraftKey(scope: schema.scope, key: schema.key)] ?? schema.value ?? ""
    }

    func updateDraft(_ value: String, channel: ChannelSetupItem, schema: ChannelFieldItem, in companion: Companion) {
        guard !companion.draftEditFenceActive, ownsAuthority(in: companion) else { return }
        let key = editorKey(channel.id, in: companion)
        let draftKey = companion.channelDraftKey(scope: schema.scope, key: schema.key)
        companion.settingsChannels.editors[key, default: ChannelUiState()].drafts[draftKey] = value
        companion.feedback.expire(companion.channelSaveFeedbackKey(key, scope: schema.scope))
        refreshSaveControl(channel: channel.id, scope: schema.scope)
        refreshTestControl(channel: channel.id, in: companion)
    }

    private func candidate(_ channel: ChannelSetupItem, scope: String? = nil, in companion: Companion)
        -> (values: [String: Any], complete: Bool) {
        let drafts = companion.settingsChannels.editors[editorKey(channel.id, in: companion)]?.drafts ?? [:]
        var values: [String: Any] = [:]
        var complete = true
        for field in channel.fields where field.hidden != true && (scope == nil || field.scope == scope) {
            let input: NSControl? = companion.findView(in: self, id: "channel_field:\(channel.id):\(field.key)")
            let draft = input?.isHiddenOrHasHiddenAncestor == false ? drafts[companion.channelDraftKey(scope: field.scope, key: field.key)] : nil
            let value = draft ?? field.value ?? ""
            let trimmed = value.trimmedWhitespace
            if field.type == "boolean" {
                values[field.key] = trimmed.lowercased() == "true"
            } else if field.type == "secret" && field.configured {
                if let draft, !trimmed.isEmpty, draft != field.value { values[field.key] = draft }
            } else {
                values[field.key] = value
                if field.required && trimmed.isEmpty { complete = false }
            }
        }
        return (values, complete)
    }

    private func testBlockReason(_ channel: ChannelSetupItem, in companion: Companion) -> String? {
        if companion.draftEditFenceActive { return "Cito is preparing to restart." }
        if companion.channelHubReadiness(hub) != .connected { return "Connect to this Hub before sending a test." }
        if !canAct(in: companion) || channels.first(where: { $0.id == channel.id }).map({ matchesTarget($0, channel) }) != true {
            return "Reload the channel settings before sending a test."
        }
        if channel.hub_ready != true { return "Configure the shared Hub service first." }
        if channel.can_test != true { return "This destination does not currently allow a test." }
        if !candidate(channel, in: companion).complete { return "Fill in the required channel fields before sending a test." }
        return nil
    }

    private func refreshTestControl(channel id: String, in companion: Companion) {
        guard let test: MenuControl = companion.findView(in: self, id: "test_channel:\(id)") else { return }
        let reason: String?
        if pending("channel_test", channel: id, in: companion) {
            test.setPending("Testing…")
            reason = "A test is already in progress for this channel."
        } else {
            test.clearFeedback(title: "Send Test", accessibilityLabel: "Send Test")
            if let channel = currentChannel(id, in: companion) { reason = testBlockReason(channel, in: companion) }
            else { reason = "This channel is no longer available here." }
            test.isEnabled = reason == nil
        }
        test.toolTip = reason ?? "Send Test"
        test.setAccessibilityHelp(reason)
    }

    func refreshSaveControl(channel id: String, scope: String) {
        let gateway = scope == "hub"
        guard let companion, let channel = channels.first(where: { $0.id == id }),
              let save: MenuControl = companion.findView(in: self, id: (gateway ? "save_hub_service:" : "save_channel:") + id) else { return }
        if pending(gateway ? "save_hub_service" : "channel_save", channel: id, in: companion) {
            save.setPending("Saving…")
            return
        }
        let name = gateway ? channel.serviceSaveTitle : "Save"
        let title = channelActionTitle(name, fallback: "Save Service")
        let key = companion.channelSaveFeedbackKey(editorKey(id, in: companion), scope: scope)
        if save.feedbackKey != key { save.clearFeedback(title: title, accessibilityLabel: name) }
        save.toolTip = name
        save.isEnabled = currentChannel(id, in: companion).map { saveAllowed($0, scope: scope, in: companion) } == true
        save.showFeedback("✓ Saved", key: key)
    }

    private func saveAllowed(_ channel: ChannelSetupItem, scope: String, in companion: Companion) -> Bool {
        !companion.draftEditFenceActive && canAct(in: companion) &&
            channels.first(where: { $0.id == channel.id }).map { matchesTarget($0, channel) } == true &&
            (scope == "hub" ? channel.can_configure_hub == true :
            channel.hub_ready == true && channel.can_edit_personal == true) && candidate(channel, scope: scope, in: companion).complete
    }

    fileprivate func bindCard(_ card: NSView, detail label: NSTextField, channel id: String, allowance: CGFloat) {
        actionRefreshes.append { [weak self] in
            guard let self, let companion else { return }
            refreshSaveControl(channel: id, scope: "hub")
            refreshSaveControl(channel: id, scope: "user")
            refreshTestControl(channel: id, in: companion)
            let current = currentChannel(id, in: companion)
            let ui = companion.settingsChannels.editors[editorKey(id, in: companion)]
            let result = current.flatMap { channelTestResult($0, ui: ui) }
            let (text, tone) = channelStatus(current, testFailed: result?.tone == .failure,
                                             readiness: companion.channelHubReadiness(hub), freshness: companion.channelFreshness(hub))
            if let status: NSTextField = companion.findView(in: card, id: "settings_channel_status:\(id)"),
               let title = card.subviews.first(where: { $0.identifier?.rawValue == "settings_channel_title" }) {
                updateChannelStatus(status, text, tone)
                let more = card.subviews.first { $0.identifier?.rawValue == "more_channel:\(id)" }
                layoutBar(in: card, insetLeft: 44, insetRight: CitoMetrics.groupGap, y: card.bounds.height - 34, height: 24,
                          flexible: title, trailing: [status] + [more].compactMap { $0 })
            }
            let detail = result?.detail ?? (current?.warning == true ? current?.detail : nil)
            let shown = detail?.isEmpty == false
            let inset = enclosingScrollView.map(settingsScrollerAllowance) ?? allowance
            let oldHeight = label.frame.height
            let detailBottom = card.bounds.height - 34 - oldHeight
            label.stringValue = detail ?? ""
            label.toolTip = detail
            let height = shown ? label.measuredHeight(forWidth: card.bounds.width - 56 - inset) : 0
            let delta = height - oldHeight
            if delta != 0 {
                reserveSpace(delta, below: card.frame.maxY)
                card.frame.size.height += delta
                if let scroll = enclosingScrollView {
                    frame.size.height = documentHeight(for: scroll.contentSize.height)
                }
            }
            // Adjusting the document height can tile a legacy scrollbar, so
            // use the resulting card width, not the pre-layout measurement width.
            label.frame = NSRect(x: 44, y: detailBottom, width: card.bounds.width - 56, height: height)
            guard shown else { label.removeFromSuperview(); return }
            label.textColor = channelDetailColor(current, result: result)
            if label.superview == nil { card.addSubview(label) }
        }
    }

    func refreshMountedActions() {
        actionRefreshes.forEach { $0() }
    }

    enum Action { case saveGateway, savePersonal, pair, test }

    func submit(_ actionKind: Action, channel id: String) {
        guard let companion, canAct(in: companion), let channel = currentChannel(id, in: companion),
              let displayed = channels.first(where: { $0.id == id }), matchesTarget(displayed, channel) else { return }
        var action = channelAction("", on: displayed)
        switch actionKind {
        case .saveGateway, .savePersonal:
            let scope = actionKind == .saveGateway ? "hub" : "user"
            guard saveAllowed(channel, scope: scope, in: companion) else { return }
            let op = scope == "hub" ? "save_hub_service" : "channel_save"
            guard !pending(op, channel: id, in: companion) else { return }
            action["op"] = op
            action["values"] = candidate(channel, scope: scope, in: companion).values
            if scope == "hub" {
                action["scope"] = scope
                if channel.supports_outbound_only == true {
                    let ui = companion.settingsChannels.editors[editorKey(id, in: companion)]
                    action["inbound_mode"] = channel.editorDeliveryMode(ui).rawValue
                }
            } else {
                action["enabled"] = true
                if let service = channel.service_identity, !service.isEmpty { action["expected_service_identity"] = service }
            }
        case .pair:
            guard channel.hub_ready == true, channel.can_pair == true,
                  !pending("channel_pair", channel: id, in: companion) else { return }
            action["op"] = "channel_pair"
            action["values"] = candidate(channel, scope: "user", in: companion).values
        case .test:
            guard testBlockReason(channel, in: companion) == nil, !pending("channel_test", channel: id, in: companion) else { return }
            action["op"] = "channel_test"
            action["values"] = candidate(channel, in: companion).values
        }
        companion.emit(action)
        if companion.mountedChannelsSettings === self { refreshMountedActions() }
    }

    fileprivate enum ResetIntent {
        case clearService, unpair

        var operation: String { self == .clearService ? "disconnect_human_channel" : "channel_unpair" }
        func title(_ row: ChannelSetupItem) -> String {
            self == .clearService ? row.service_clear_label ?? "Clear Service" : "Unpair"
        }

        func allowed(_ row: ChannelSetupItem, _ app: Companion) -> Bool {
            !app.draftEditFenceActive && row.channel_authority != nil &&
                (self == .clearService ? row.can_clear_hub == true : row.can_unpair == true)
        }
    }

    fileprivate func makeResetMenu(_ intent: ResetIntent, for row: ChannelSetupItem, id: String) -> MenuControl {
        let more = MenuControl("More", frame: NSRect(x: 0, y: 0, width: 0, height: intent == .clearService ? 22 : 24), paddingX: 8)
        more.identifier = NSUserInterfaceItemIdentifier(id)
        more.setAccessibilityLabel("More actions for \(row.display_name)\(intent == .clearService ? " service" : " destination")")
        let menu = NSMenu()
        menu.addCommand(intent.title(row), help: intent == .clearService ? "Clear the shared service for everyone on this Hub." :
                        "Remove this personal destination without clearing the shared service.") { [weak self, weak more] in
            guard let self, let more else { return }
            confirmReset(intent, displayed: row, invoker: more)
        }
        more.menu = menu
        more.pressed = { [weak self, weak more, weak menu] in
            guard self?.companion?.headless == false, let more, let menu else { return }
            more.popUpActionMenu(menu)
        }
        bindAction(more, channel: row.id) { [weak self] current, app in
            intent.allowed(current, app) && self?.pending(intent.operation, channel: row.id, in: app) == false
        }
        return more
    }

    fileprivate func confirmReset(_ intent: ResetIntent, displayed: ChannelSetupItem, invoker: MenuControl) {
        guard let companion, let window = companion.settingsPanel else { return }
        let id = displayed.id
        let hub = self.hub
        let title = intent.title(displayed)
        let target = "\(displayed.display_name) on \(hub)"
        let account = companion.channelsPresentation(hub: hub).user
        let detail = intent == .clearService
            ? "Clear the shared service configuration for \(target) for everyone on this Hub. The service stops until configured again. Personal bindings are kept."
            : "Remove the personal binding for @\(account) from \(target). The shared Hub service and other accounts are not changed."
        let binding = ConfirmationSheet.Binding(isCurrent: { [weak self, weak companion] in
            guard let self, let companion, companion.mountedChannelsSettings === self, companion.settingsVisible,
                  companion.activeSettingsTab == .channels, companion.mountedUpdates == nil, canAct(in: companion),
                  !pending(intent.operation, channel: id, in: companion),
                  let current = currentChannel(id, in: companion) else { return false }
            return matchesTarget(displayed, current) && intent.allowed(current, companion)
        }, showStaleNotice: { [weak companion] in
            guard let companion, companion.settingsVisible, companion.activeSettingsTab == .channels else { return }
            // A passive Hub retirement can change the selected Hub underneath
            // the sheet. Keep the explanation on Channels, not the old scope.
            let owner = companion.bannerOwner(surface: .settings, op: intent.operation, hub: hub, target: id)
            companion.updateActionBanner("The channel changed. Review the current destination or service before trying again.", owner: owner)
            companion.rebuildSettingsPanel(tabs: [.channels])
        })
        var action = channelAction(intent.operation, on: displayed)
        action["reset_hub"] = intent == .clearService
        action["reset_user"] = intent == .unpair
        action["expected_service_identity"] = displayed.service_identity as Any? ?? NSNull()
        companion.presentConfirmationSheet(companion.makeConfirmationAlert(title: "\(title): \(target)?",
            detail: detail, confirm: title, destructive: true), over: window, from: invoker, binding: binding) { [weak companion] confirmed in
            if confirmed { companion?.emit(action, from: .settings) }
        }
    }

    func settleFocus(channel id: String, scope: String) {
        guard let responder = window?.firstResponder else { return }
        let gateway = scope == "hub"
        let field = (responder as? NSTextView)?.delegate as? NSTextField
        let submittedField = field?.identifier.flatMap { channelField($0.rawValue) }
        let submittedButton = (responder as? NSView)?.identifier?.rawValue == (gateway ? "save_hub_service:" : "save_channel:") + id
        guard submittedButton || (submittedField?.0.id == id && submittedField?.1.scope == scope) else { return }
        settlementFocus = [(gateway ? "edit_hub_service:" : "edit_user_channel:") + id,
                           "test_channel:\(id)", "toggle_channel:\(id)", "settings_tab:channels"]
    }

    func controlTextDidEndEditing(_ notification: Notification) {
        companion?.controlTextDidEndEditing(notification)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        companion?.control(control, textView: textView, doCommandBy: selector) ?? false
    }
}

struct ChannelsPresentation: Equatable {
    let hub: String
    let enabledHubs: [String]
    let inventory: [ChannelSetupItem]
    struct Validity: Equatable {
        let readiness: HubReadiness
        let freshness: ChannelInventoryStatus
        var allowsActions: Bool { readiness == .connected && freshness == .current }
    }
    let validity: Validity
    var freshness: ChannelInventoryStatus { validity.freshness }
    var readiness: HubReadiness { validity.readiness }
    let readyReuseChannels: Set<String>
    let error: ChannelInventoryFailure?
    let editors: [String: ChannelUiState]
    let feedbackDeadlines: [TransientFeedbackStore.Key: Date]
    let user: String
    let principalID: String?
    let paused: Bool
    let ackOnDelivery: Bool
    let attachments: [ChannelAttachment]
    let actionAuthority: ChannelAuthority?
    let inboxNode: String?
    let thisMac: ThisMacHuman?
    let pendingThisMacAttach: Bool?
    let signingIn: Bool
    let inboxCurrent: Bool
    let scope: String
    let revision: Int
    let scopeListener: String?

    var visibleChannels: [ChannelSetupItem] {
        inventory.filter { $0.can_configure_hub == true || $0.hub_ready == true || $0.can_unpair == true }
    }

    var inventoryNotice: String? {
        switch freshness {
        case .unfetched: return "Loading external channels…"
        case .stale: return "Waiting for updated channel settings…"
        case .error: return error == nil ? "Could not load external channels." : nil
        case .current:
            if inventory.isEmpty { return "No external channel plugins are available on this Hub." }
            if !inventory.contains(where: { $0.can_configure_hub == true || $0.hub_ready == true }) {
                return "Not yet enabled by Hub administrator"
            }
            return nil
        }
    }

    var statusSummary: (text: String, tooltip: String, tone: CitoPalette.Status) {
        if inboxCurrent {
            let delivery = inboxDeliveryDetail(attachments)
            return (delivery.summary, delivery.tooltip, paused ? .warning : .success)
        }
        switch readiness {
        case .connected: return ("Waiting for inbox status…", "Waiting for inbox status…", .warning)
        case .offline(let detail):
            return (readiness.availabilityLabel, detail ?? readiness.availabilityLabel, .neutral)
        default:
            let text = readiness.availabilityLabel
            return (text, readiness.requiresAuthentication ? readiness.labelAndDetail : text, readiness.requiresAuthentication ? .warning : .neutral)
        }
    }
}

struct PairingClipboard {
    let editor: String
    let text: String
    let changeCount: Int
}

// A target read can prove source recovery without turning it into a read of
// the source tab. Record that distinct evidence in local frame order, not by
// comparing revision counters or timestamps owned by different Hubs.
private final class ReuseRecoveryEvidence {
    nonisolated(unsafe) static var association: UInt8 = 0
    var recovered: [String: ChannelAuthority] = [:]
}

extension Companion {
    private var reuseRecovery: ReuseRecoveryEvidence {
        if let evidence = objc_getAssociatedObject(self, &ReuseRecoveryEvidence.association) as? ReuseRecoveryEvidence {
            return evidence
        }
        let evidence = ReuseRecoveryEvidence()
        objc_setAssociatedObject(self, &ReuseRecoveryEvidence.association, evidence, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        return evidence
    }

    // Called before the visibility gate: a copied pairing command can outlive
    // the Settings window, but it must not outlive its account or code.
    func reconcilePairingClipboard(receivedChannel: String?) {
        guard let root = settingsRoot else { return }
        if let owned = root.pairingClipboard {
            let pairing = settingsChannels.editors[owned.editor]?.pairing
            if (pairing?.command ?? pairing?.instruction) != owned.text {
                if appPasteboard.changeCount == owned.changeCount { appPasteboard.clearContents() }
                root.pairingClipboard = nil
            }
        }
        guard let receivedChannel else { return }
        let editor = channelEditorKey(hub: effectiveChannelHub, channel: receivedChannel)
        guard let pairing = settingsChannels.editors[editor]?.pairing, case .displayed = pairing.origin,
              let command = pairing.command, feedback.contains(.init(.channelPair, editor)),
              readPasteboardString().utf8.elementsEqual(command.utf8) else { return }
        root.pairingClipboard = .init(editor: editor, text: command, changeCount: appPasteboard.changeCount)
    }

    func hubMatchesMountedChannels(_ action: [String: Any]) -> Bool {
        (action["hub"] as? String ?? effectiveChannelHub) == effectiveChannelHub
    }

    fileprivate func channelHubMetadata(_ hub: String, in payload: SettingsPayload? = nil) -> Hub? {
        (payload ?? settings)?.hubs.first { $0.name == hub } ?? hubs.first { $0.name == hub }
    }

    func channelPrincipal(for hub: String, in payload: SettingsPayload? = nil) -> String {
        channelHubMetadata(hub, in: payload)?.channelEditorPrincipal ?? "local"
    }

    func channelEditorKey(hub: String, principal: String? = nil, channel: String) -> String {
        "\(hub)|\(principal ?? channelPrincipal(for: hub))|\(channel)"
    }

    func channelDraftKey(scope: String, key: String) -> String {
        "\(scope)|\(key)"
    }

    func channelHubReadiness(_ hub: String) -> HubReadiness {
        let config = settings?.hubs.first { $0.name == hub }
        let live = hubs.first { $0.name == hub }
        // A state-only loss of readiness must veto a cached Settings projection.
        if let config, !config.enabled { return config.readiness }
        if let live, live.readiness != .connected { return live.readiness }
        if let config, let live, config.action_authority != nil, live.action_authority != nil,
           !config.sharesChannelAuthority(with: live) { return .offline(nil) }
        if let config, let principal = live?.authenticatedPrincipal, config.authenticatedPrincipal != principal { return .offline(nil) }
        return (config ?? live)?.readiness ?? .offline(nil)
    }

    private func normalizedChannelFieldValue(_ raw: String?, type: String) -> String {
        let value = raw ?? ""
        guard type == "boolean" else { return value }
        return value.trimmedWhitespace.lowercased() == "true" ? "true" : "false"
    }

    fileprivate func channelFreshness(_ hub: String) -> ChannelInventoryStatus {
        if let status = settingsChannels.inventoryStatus[hub] { return status }
        // Older daemons omit the envelope; an actual inventory (not connectivity)
        // is their evidence of a completed read.
        if settingsChannels.errors[hub] != nil { return .error }
        return settingsChannels.inventory[hub] == nil ? .unfetched : .current
    }

    fileprivate func channelValidity(_ hub: String) -> ChannelsPresentation.Validity {
        .init(readiness: channelHubReadiness(hub), freshness: channelFreshness(hub))
    }

    private func canReuseChannel(_ binding: ReusableChannelBinding) -> Bool {
        let source = binding.source_hub
        guard let authority = binding.source_authority, channelHubReadiness(source) == .connected,
              authority.hub == source,
              channelHubMetadata(source)?.action_authority.map({ $0 == authority }) != false,
              hubs.first(where: { $0.name == source })?.action_authority.map({ $0 == authority }) != false else { return false }
        if reuseRecovery.recovered[source] == authority { return true }
        return settingsChannels.inventoryStatus[source].map { $0 == .current } ?? (settingsChannels.errors[source] == nil)
    }

    func channelsPresentation(hub target: String? = nil) -> ChannelsPresentation {
        let hub = target ?? effectiveChannelHub
        let metadata = channelHubMetadata(hub)
        let runtimeHub = hubs.first { $0.name == hub }
        let inventory = settingsChannels.inventory[hub] ?? []
        let user = metadata?.user ?? "local"
        let validity = channelValidity(hub)
        let readiness = validity.readiness
        let scopeEnabled = metadata?.supports_workspace_scope == true && metadata?.human_can_set_scope == true
        let editors = settingsChannels.editors.filter { $0.key.hasPrefix("\(hub)|\(channelPrincipal(for: hub))|") }
        var feedbackDeadlines: [TransientFeedbackStore.Key: Date] = [:]
        for editor in editors.keys {
            for key in [TransientFeedbackStore.Key(.channelPair, editor),
                        channelSaveFeedbackKey(editor, scope: "user"), channelSaveFeedbackKey(editor, scope: "hub")] {
                feedbackDeadlines[key] = feedback.deadline(key)
            }
        }
        let readyReuse = inventory.filter { $0.reusable_binding.map(canReuseChannel) == true }
        return ChannelsPresentation(hub: hub, enabledHubs: enabledChannelHubs, inventory: inventory,
            validity: validity, readyReuseChannels: Set(readyReuse.map(\.id)),
            error: settingsChannels.errors[hub], editors: editors, feedbackDeadlines: feedbackDeadlines,
            user: user, principalID: metadata?.principal_id, paused: metadata?.human_paused ?? false,
            ackOnDelivery: metadata?.human_ack_on_delivery ?? runtimeHub?.human_ack_on_delivery ?? true,
            attachments: metadata?.attachments ?? [], actionAuthority: metadata?.action_authority ?? runtimeHub?.action_authority,
            inboxNode: metadata?.human_listener_id ?? runtimeHub?.human_listener_id,
            thisMac: thisMacHumanHub(hub)?.this_mac_human,
            pendingThisMacAttach: pendingControls.values.first { $0.hub == hub && $0.op == "set_human_device" }?.submitted.attach,
            signingIn: hubSignInPending(hub),
            inboxCurrent: readiness == .connected && metadata?.human_state_status == "current" &&
                runtimeHub?.human_state_status != "stale" && runtimeHub?.human_state_status != "unknown",
            scope: metadata?.human_scope ?? "self", revision: metadata?.human_control_revision ?? 1,
            scopeListener: scopeEnabled ? metadata?.human_listener_id : nil)
    }

    func channelSaveFeedbackKey(_ editor: String, scope: String) -> TransientFeedbackStore.Key {
        // A gateway confirmation belongs only to the Save button when its editor survives.
        scope == "hub" ? .init(.control, "gateway-save", authority: editor) : .init(.channelSave, editor)
    }

    func reconcileChannelSettings(_ value: SettingsPayload, target: String, channelSave: PendingControl?, sourceOp: String?) {
        let previousChannels = settingsChannels.inventory[target]
        let legacyFailure = value.channel_inventory_status == nil && value.inventoryFailure != nil
        let readFailed = value.channel_inventory_status == .error || legacyFailure
        if legacyFailure {
            // A legacy read can return retained rows together with its error.
            // Do not let an earlier subscription settlement's .current linger.
            settingsChannels.inventoryStatus[target] = value.channels?.isEmpty == false || previousChannels?.isEmpty == false ? .stale : .error
        }
        if readFailed, settingsChannels.subscription?.hub == target,
           settingsChannels.subscription?.request != nil {
            settingsChannels.failedSubscriptionHub = target
        }
        let evidence = reuseRecovery
        evidence.recovered = evidence.recovered.filter { source, authority in
            enabledChannelHubs.contains(source) && channelHubMetadata(source)?.action_authority.map { $0 == authority } != false
        }
        if readFailed || value.channel_inventory_status == .stale { evidence.recovered[target] = nil }
        guard let channels = value.channels else { return }
        if !readFailed && channelFreshness(target) == .current {
            for row in channels {
                if let reuse = row.reusable_binding, let authority = reuse.source_authority, reuse.source_hub != target,
                   authority.hub == reuse.source_hub,
                   enabledChannelHubs.contains(reuse.source_hub) {
                    evidence.recovered[reuse.source_hub] = authority
                }
            }
        }
        settingsChannels.inventory[target] = channels
        let principal = channelPrincipal(for: target, in: value)
        for channel in channels {
            let key = channelEditorKey(hub: target, principal: principal, channel: channel.id)
            var ui = settingsChannels.editors[key] ?? ChannelUiState()
            let previous = previousChannels?.first { $0.id == channel.id }
            let preservePairing = sourceOp == "channel_pair" || value.channel_inventory_error != nil
            if sourceOp != "channel_test" && (previous?.status != channel.status || previous?.detail != channel.detail ||
                previous?.warning != channel.warning || previous?.error_origin != channel.error_origin || previous?.hub_ready != channel.hub_ready) {
                ui.testResult = nil
                ui.testResultIsLatest = false
            }
            // An older acknowledgement cannot clear a newer draft or a failed
            // save, and test/pair result refreshes are not save acknowledgements.
            var acknowledged: (scope: String, values: [String: String], unchanged: Bool)?
            if previousChannels != nil, let pending = channelSave, pending.target == channel.id, pending.hub == target,
               let entry = pending.channelSave {
                let unchanged = channel.fields.filter { $0.scope == entry.scope }.allSatisfy { field in
                    let draft = ui.drafts[channelDraftKey(scope: field.scope, key: field.key)]
                    let current = normalizedChannelFieldValue(draft ?? field.value, type: field.type)
                    if let sent = entry.values[field.key] {
                        return current == normalizedChannelFieldValue(sent, type: field.type)
                    }
                    return draft == nil || current == normalizedChannelFieldValue(field.value, type: field.type)
                }
                let modeUnchanged = ui.deliveryMode == nil || ui.deliveryMode == entry.deliveryMode
                if entry.scope == "hub", modeUnchanged { ui.deliveryMode = nil }
                acknowledged = (scope: entry.scope, values: entry.values, unchanged: unchanged && (entry.scope != "hub" || modeUnchanged))
            }
            for field in channel.fields {
                let draftKey = channelDraftKey(scope: field.scope, key: field.key)
                let submitted = acknowledged?.scope == field.scope ? acknowledged?.values[field.key] : nil
                if let sent = submitted, let draft = ui.drafts[draftKey],
                   normalizedChannelFieldValue(draft, type: field.type) == normalizedChannelFieldValue(sent, type: field.type) {
                    ui.drafts.removeValue(forKey: draftKey)
                } else if submitted == nil && field.type != "secret" &&
                            ui.drafts[draftKey] != nil &&
                            normalizedChannelFieldValue(ui.drafts[draftKey], type: field.type) == normalizedChannelFieldValue(field.value, type: field.type) {
                    ui.drafts.removeValue(forKey: draftKey)
                }
            }
            let personalSave = acknowledged?.scope == "user"
            if channel.configured && channel.status != "pairing_pending" && (personalSave || (!preservePairing &&
                (previous?.configured == false || (!ui.pairingInstruction.isEmpty && (channel.pairing_instruction ?? "").isEmpty)))) {
                if channel.fields.contains(where: { $0.scope == "user" && ui.drafts[channelDraftKey(scope: $0.scope, key: $0.key)] != nil }) || (personalSave && acknowledged?.unchanged == false) {
                    ui.editingPersonal = true
                } else {
                    ui.resetPersonal(preservePendingPair: ui.waitingForPairCode)
                    feedback.expire(.init(.channelPair, key))
                    feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
                }
            }
            if let acknowledged, acknowledged.scope == "hub" {
                ui.editingGateway = !acknowledged.unchanged || channel.hub_ready != true
            }
            if !preservePairing, let instruction = channel.pairing_instruction, !instruction.isEmpty {
                ui.pairingInstruction = instruction
                ui.pairingCommand = channel.pairing_command ?? channel.pairing_code
                ui.pairingURL = channel.pairing_url
            } else if !preservePairing && channel.status != "pairing_pending" && !ui.waitingForPairCode {
                ui.pairing = nil
                ui.clearPairingInstructions()
                feedback.expire(.init(.channelPair, key))
            }
            settingsChannels.editors[key] = ui
            if let acknowledged {
                let gateway = acknowledged.scope == "hub"
                let collapsed = gateway ? channel.hub_ready == true && !ui.editingGateway :
                    isPersonalChannelCollapsed(channel, ui: ui)
                if !gateway || !collapsed {
                    feedback.set(channelSaveFeedbackKey(key, scope: acknowledged.scope),
                                 until: acknowledged.unchanged ? Date().addingTimeInterval(1.5) : nil)
                }
                if acknowledged.unchanged && collapsed, settingsVisible, activeSettingsTab == .channels,
                   let mounted = mountedChannelsSettings, mounted.hub == target, mounted.ownsAuthority(in: self) {
                    mounted.settleFocus(channel: channel.id, scope: acknowledged.scope)
                }
            }
        }
    }

    private func isPersonalChannelCollapsed(_ channel: ChannelSetupItem, ui: ChannelUiState) -> Bool {
        channel.hub_ready == true && channel.configured && !ui.editingPersonal && ui.pairingInstruction.isEmpty
    }

    var enabledChannelHubs: [String] {
        settings?.hubs.filter(\.enabled).map(\.name) ?? hubs.filter { $0.enabled != false }.map(\.name)
    }
    var effectiveChannelHub: String {
        let inventory = enabledChannelHubs
        if !settingsChannels.selectedHub.isEmpty { return inventory.contains(settingsChannels.selectedHub) ? settingsChannels.selectedHub : inventory.first ?? "local" }
        return resolvedDefaultHub(requireEnabled: true) ?? inventory.first ?? "local"
    }
    var mountedChannelsSettings: ChannelsSettingsView? {
        settingsPanel?.contentView?.subviews.lazy.compactMap { ($0 as? NSScrollView)?.documentView as? ChannelsSettingsView }.first
    }
    func cancelChannelEditing(in view: ChannelsSettingsView, focused: NSView?) -> Bool {
        guard let focused, focused.isDescendant(of: view) else { return false }
        var ancestor: NSView? = focused
        while let node = ancestor, node !== view {
            for scope in ["hub", "user"] {
                if let row = view.channels.first(where: { node.identifier?.rawValue == "stratum_\(scope):\($0.id)" }) {
                    cancelChannelEditing(in: view, channel: row, scope: scope)
                    return true
                }
            }
            ancestor = node.superview
        }
        return false
    }

    private func cancelChannelEditing(in view: ChannelsSettingsView, channel: ChannelSetupItem, scope: String) {
        guard !draftEditFenceActive, let window = settingsPanel, view.ownsAuthority(in: self),
              allowPanelKey("escape", in: window) else { return }
        syncLiveDraftEditors()
        let hub = view.hub
        let key = channelEditorKey(hub: hub, channel: channel.id)
        let ui = settingsChannels.editors[key]
        let hasDraft = ui?.drafts.keys.contains { $0.hasPrefix(scope + "|") } == true ||
            (scope == "hub" && ui?.deliveryMode != nil)
        guard hasDraft || (scope == "hub" ? ui?.editingGateway : ui?.editingPersonal) == true else { return }
        let discard = { [weak self, weak window] in
            guard let self, let window, settingsVisible, activeSettingsTab == .channels,
                  view.ownsAuthority(in: self), !draftEditFenceActive,
                  window.makeFirstResponder(nil) else { return }
            clearChannelDrafts(channel, scope: scope, hub: hub)
            if scope == "hub" { settingsChannels.editors[key]?.resetGateway() }
            else { settingsChannels.editors[key]?.resetPersonal() }
            rebuildSettingsPanel(syncFields: false, tabs: [.channels])
        }
        if hasDraft {
            let target = scope == "hub" ? "shared service" : "personal destination"
            let alert = makeConfirmationAlert(title: "Discard \(target) draft?",
                detail: "Unsaved changes to \(channel.display_name) on \(hub) will be lost.",
                confirm: "Discard Draft", destructive: true)
            presentConfirmationSheet(alert, over: window) { if $0 { discard() } }
        } else { discard() }
    }

    func clearChannelDrafts(_ channel: ChannelSetupItem, scope: String, hub: String) {
        let key = channelEditorKey(hub: hub, channel: channel.id)
        if scope == "hub" { settingsChannels.editors[key]?.deliveryMode = nil }
        if scope == "user" {
            feedback.expire(.init(.channelPair, key))
            feedback.expire(channelSaveFeedbackKey(key, scope: scope))
        }
        for field in channel.fields where field.scope == scope {
            settingsChannels.editors[key, default: ChannelUiState()].drafts.removeValue(forKey: channelDraftKey(scope: field.scope, key: field.key))
        }
    }
    fileprivate func inboxUpdatePending(hub: String) -> Bool {
        isPending("human_inbox_update", hub: hub, target: "paused") ||
            isPending("human_inbox_update", hub: hub, target: "scope") ||
            isPending("human_inbox_update", hub: hub, target: "ack_on_delivery")
    }

    fileprivate func updateInbox(paused: Bool? = nil, scope: String? = nil, ackOnDelivery: Bool? = nil, from inbox: ChannelsPresentation) {
        let current = channelsPresentation(hub: inbox.hub)
        guard effectiveChannelHub == inbox.hub, current.inboxCurrent, current.principalID == inbox.principalID,
              current.actionAuthority == inbox.actionAuthority, current.inboxNode == inbox.inboxNode,
              (inbox.principalID != nil || current.user == inbox.user), current.revision == inbox.revision,
              !inboxUpdatePending(hub: inbox.hub), !draftEditFenceActive else { return }
        var action: [String: Any] = ["op": "human_inbox_update", "hub": inbox.hub, "expected_control_revision": inbox.revision]
        action["principal_id"] = inbox.principalID
        action["expected_authority"] = inbox.actionAuthority?.wireValue
        action["expected_node_id"] = inbox.inboxNode
        if let paused { action["paused"] = paused }
        if let scope { action["scope"] = scope }
        if let ackOnDelivery { action["ack_on_delivery"] = ackOnDelivery }
        emit(action)
    }

    func mountChannelHubBar(in root: NSView, top: CGFloat, renderedHub: String) {
        let hubs = enabledChannelHubs
        guard hubs.count > 1 else { return }
        let height = CitoMetrics.settingsHubBarHeight
        let bar = NSView(frame: NSRect(x: 0, y: top - height, width: root.bounds.width, height: height))
        bar.identifier = NSUserInterfaceItemIdentifier("settings_channel_hub_bar")
        let inset = CitoMetrics.settingsInset
        let label = textLabel("Hub", NSRect(x: inset, y: (height - 14) / 2, width: 30, height: 14),
                              size: 11, weight: .semibold, color: CitoPalette.secondaryText)
        label.identifier = NSUserInterfaceItemIdentifier("settings_channel_hub_label")
        bar.addSubview(label)
        let divider = separator(NSRect(x: 0, y: 0, width: bar.bounds.width, height: 2))
        divider.autoresizingMask = [.width]
        bar.addSubview(divider)
        let x = inset + 34
        let picker = InventoryPicker(frame: NSRect(x: x, y: (height - 24) / 2, width: bar.bounds.width - x - inset, height: 24),
            id: "channel_hub_picker", label: "Settings Hub",
            choices: hubs.map { .init($0, $0) }, selected: renderedHub) { [weak self] name in
            guard let self, effectiveChannelHub != name, enabledChannelHubs.contains(name),
                  let window = settingsPanel else { return }
            let leaving = effectiveChannelHub
            let mounted = mountedChannelsSettings
            if let editor = window.firstResponder as? NSTextView,
               let secure = editor.delegate as? NSSecureTextField,
               let mounted, secure.isDescendant(of: mounted) {
                editor.unmarkText()
                editor.string = ""
                editor.undoManager?.removeAllActions()
                secure.stringValue = ""
            }
            guard window.makeFirstResponder(nil) else { return }
            disarmSettingsConfirmations()
            let retiring = mounted.flatMap { $0.hub == leaving ? $0.channels : nil } ?? settingsChannels.inventory[leaving] ?? []
            for channel in retiring {
                let key = channelEditorKey(hub: leaving, channel: channel.id)
                for field in channel.fields where field.type == "secret" {
                    settingsChannels.editors[key]?.drafts.removeValue(forKey: channelDraftKey(scope: field.scope, key: field.key))
                }
            }
            settingsChannels.selectedHub = name
            emit(["op": "open_settings", "hub": name])
            rebuildSettingsPanel(preservingEditor: false, tabs: [.channels])
        }
        picker.autoresizingMask = [.width]
        bar.addSubview(picker)
        root.addSubview(bar)
    }

    private func makeInboxScopeControl(id: String, inbox: ChannelsPresentation, document: ChannelsSettingsView) -> MenuControl {
        let workspace = inbox.scope == "workspace"
        let choices = [("self", "Only Me", "lock", "Your own sessions and Macs on '\(inbox.hub)'"),
                       ("workspace", "Everyone", "person.2", "Any signed-in member on this Hub can find and message you")]
        let (_, title, symbol, detail) = choices[workspace ? 1 : 0]
        let scope = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 22), leadingSymbol: symbol, radius: 11, paddingX: 18)
        let selected = inbox.scope
        let menu = NSMenu()
        for (value, title, _, subtitle) in choices {
            let item = menu.addCommand(title, id: value, state: value == selected ? .on : .off,
                                       help: subtitle) { [weak self, weak scope, weak document] in
                guard let self, let scope, let document, let displayed = document.displayedInbox,
                      scope.window != nil, scope.isEnabled, !scope.isHiddenOrHasHiddenAncestor,
                      settingsVisible, value != displayed.scope, displayed.scopeListener == id else { return }
                updateInbox(scope: value, from: displayed)
            }
            item.representedObject = value
            if #available(macOS 14.4, *) { item.subtitle = subtitle }
        }
        scope.identifier = NSUserInterfaceItemIdentifier("scope:\(id)")
        scope.toolTip = "\(title) — \(detail). Choose who can find and message your inbox."
        scope.menu = menu
        scope.reservedTitles = choices.map { ($0.1, $0.2) } + [("Updating…", nil)]
        scope.frame.size.width = scope.reservedWidth
        let chevron = NSImageView(frame: NSRect(x: scope.bounds.width - 17, y: 7, width: 9, height: 8))
        chevron.image = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: nil)
        scope.addSubview(chevron)
        scope.accessorySymbolView = chevron
        scope.label.alignment = .left
        scope.layoutContents()
        if workspace, let icon = scope.leadingSymbolView {
            icon.symbolConfiguration = NSImage.SymbolConfiguration(paletteColors: [CitoPalette.infoText])
        }
        scope.pressed = { [weak self, weak scope] in
            guard self?.headless == false, let scope else { return }
            scope.popUpActionMenu(menu)
        }
        return scope
    }

    private func mountInbox(_ inbox: ChannelsPresentation, in document: ChannelsSettingsView, frame: NSRect) -> CGFloat {
        let hub = inbox.hub
        let inset = CitoMetrics.cardInset
        let gap = CitoMetrics.relatedGap
        let buttonHeight = CitoMetrics.majorSectionGap
        let bar = roundedView(frame, radius: CitoMetrics.cardRadius, color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
        bar.autoresizingMask = [.width, .minYMargin]
        bar.identifier = NSUserInterfaceItemIdentifier("inbox_control_bar")
        document.addSubview(bar)

        let context = "Inbox · @\(inbox.user)"
        let title = textLabel(inbox.enabledHubs.count > 1 ? context : "\(context) on \(hub)", .zero,
                              size: CitoMetrics.primaryText, weight: .semibold)
        title.identifier = NSUserInterfaceItemIdentifier("inbox_control_title")
        title.toolTip = "\(context) on \(hub)"
        title.setAccessibilityLabel(title.toolTip)
        title.lineBreakMode = .byTruncatingMiddle
        let detail = textLabel(inbox.statusSummary.text, .zero, size: CitoMetrics.supportingText)
        detail.identifier = NSUserInterfaceItemIdentifier("inbox_control_summary")
        detail.cell?.wraps = false
        bar.addSubview(title); bar.addSubview(detail)

        let toggle = MenuControl("Pause Inbox", frame: NSRect(x: 0, y: 0, width: 0, height: buttonHeight))
        toggle.identifier = NSUserInterfaceItemIdentifier("toggle_inbox")
        toggle.reservedTitles = ["Pause Inbox", "Resume Inbox", "Pausing…", "Resuming…"].map { ($0, nil) }
        toggle.pressed = { [weak self, weak document] in
            guard let displayed = document?.displayedInbox else { return }
            self?.updateInbox(paused: !displayed.paused, from: displayed)
        }
        var recoveryButton: MenuControl?
        var recoveryKind: HubReadiness.Recovery?
        let scope = inbox.scopeListener.map { makeInboxScopeControl(id: $0, inbox: inbox, document: document) }
        if let scope { bar.addSubview(scope) }
        bar.addSubview(toggle)
        let titleHeight = title.measuredIntrinsicHeight
        let detailHeight = detail.measuredIntrinsicHeight
        let summaryHeight = titleHeight + CitoMetrics.inlineGap + detailHeight
        let height = max(CitoMetrics.inboxCardHeight, max(summaryHeight, buttonHeight) + 2 * CitoMetrics.inlineGap)
        bar.frame = NSRect(x: frame.minX, y: frame.maxY - height, width: frame.width, height: height)
        detail.frame = NSRect(x: inset, y: (height - summaryHeight) / 2, width: 0, height: detailHeight)
        title.frame = NSRect(x: inset, y: detail.frame.maxY + CitoMetrics.inlineGap, width: 0, height: titleHeight)
        for label in [title, detail] { label.autoresizingMask = [.width] }

        let macRow = NSView(frame: NSRect(x: frame.minX, y: bar.frame.minY - CitoMetrics.inlineGap - buttonHeight,
                                          width: frame.width, height: buttonHeight))
        macRow.identifier = NSUserInterfaceItemIdentifier("this_mac_row")
        macRow.isHidden = inbox.thisMac == nil
        macRow.autoresizingMask = [.width, .minYMargin]
        document.addSubview(macRow)
        let mac = textLabel("This Mac", .zero, size: CitoMetrics.rowText, weight: .semibold)
        let attachment = textLabel("Attachment unavailable", .zero, size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
        attachment.identifier = NSUserInterfaceItemIdentifier("this_mac_attachment")
        let attach = MenuControl("Attach This Mac", frame: NSRect(x: 0, y: 0, width: 0, height: buttonHeight))
        attach.identifier = NSUserInterfaceItemIdentifier("toggle_this_mac")
        attach.reservedTitles = ["Attach This Mac", "Detach This Mac…", "Attaching…", "Detaching…"].map { ($0, nil) }
        for item in [mac, attachment, attach] { macRow.addSubview(item) }
        mac.frame.size = NSSize(width: mac.requiredSingleLineWidth, height: mac.measuredIntrinsicHeight)
        attachment.frame.size.height = attachment.measuredIntrinsicHeight
        layoutBar(in: macRow, y: 0, height: buttonHeight, spacing: gap, leading: [mac], flexible: attachment, trailing: [attach])

        let ackTitle = "Mark read when delivered to an external channel"
        let ack = SettingsCheckbox(title: ackTitle, target: document, action: #selector(ChannelsSettingsView.toggleInboxAcknowledgement(_:)))
        ack.identifier = NSUserInterfaceItemIdentifier("inbox_ack_on_delivery")
        ack.toolTip = "Mark an inbox message read after all eligible external deliveries settle and at least one succeeds. This does not mark earlier messages read."
        ack.setAccessibilityLabel(ackTitle)
        let attachmentBottom = macRow.isHidden ? bar.frame.minY : macRow.frame.minY
        ack.frame.origin = NSPoint(x: frame.minX + inset, y: attachmentBottom - CitoMetrics.inlineGap - ack.frame.height)
        document.addSubview(ack)

        var displayedMac: Hub?
        document.bindInbox(inbox, footer: ack) { [weak self, weak document, attach] current in
            guard let self, let document else { return }
            let usable = document.ownsAuthority(in: self) && !draftEditFenceActive
            let inboxEnabled = usable && current.inboxCurrent && !inboxUpdatePending(hub: hub)
            let status = current.statusSummary
            detail.stringValue = status.text
            detail.toolTip = status.tooltip
            detail.setAccessibilityLabel(current.readiness.requiresAuthentication ? status.tooltip : status.text)
            detail.textColor = status.tone.textColor
            let paused = current.inboxCurrent && current.paused
            let toggleTitle = current.paused ? "Resume Inbox" : "Pause Inbox"
            if current.inboxCurrent && isPending("human_inbox_update", hub: hub, target: "paused") {
                toggle.setPending(current.paused ? "Resuming…" : "Pausing…")
            } else {
                toggle.clearFeedback(title: toggleTitle, accessibilityLabel: toggleTitle)
                toggle.isEnabled = inboxEnabled
            }
            toggle.toolTip = "\(toggleTitle) on \(hub) across all devices and external channels. Individual destinations stay paired."
            bar.fillColor = paused ? CitoPalette.warningSurface : CitoPalette.channelCardFill
            bar.strokeColor = paused ? CitoPalette.warningBorder : CitoPalette.channelCardBorder
            if let scope {
                let workspace = current.scope == "workspace"
                let scopeTitle = workspace ? "Everyone" : "Only Me"
                if isPending("human_inbox_update", hub: hub, target: "scope") { scope.setPending("Updating…") }
                else {
                    scope.clearFeedback(title: scopeTitle, accessibilityLabel: scopeTitle)
                    scope.setLeadingSymbol(workspace ? "person.2" : "lock")
                    scope.isEnabled = inboxEnabled && current.scopeListener == inbox.scopeListener
                    scope.toolTip = workspace ? "Any signed-in member can find and message your inbox" : "Only your own sessions and Macs can find and message your inbox"
                }
                for item in scope.menu?.items ?? [] { item.state = item.representedObject as? String == current.scope ? .on : .off }
            }
            let recovery = current.readiness.recovery
            let editUsername = recovery == nil && channelHubMetadata(hub).map { $0.auth_mode != "oidc" } == true
            let recoveryID = recovery.map { $0.hubAction != nil ? "sign_in_inbox" : $0 == .editHub ? "edit_inbox_hub" : "open_inbox_hub_settings" }
                ?? (editUsername ? "edit_inbox_handle" : nil)
            if recoveryID != recoveryButton?.identifier?.rawValue || recoveryKind != recovery {
                recoveryButton?.removeFromSuperview()
                recoveryButton = nil
                recoveryKind = recovery
                if let recoveryID {
                    let control = makeHubRecoveryControl(hub: hub, recovery: recovery ?? .editHub, id: recoveryID,
                        frame: NSRect(x: 0, y: 0, width: 0, height: buttonHeight), from: .settings) { [weak self] in
                            self?.effectiveChannelHub == hub && self?.channelHubReadiness(hub).recovery == recovery &&
                                self?.draftEditFenceActive == false
                        }
                    if editUsername { control.clearFeedback(title: "Edit Username…", accessibilityLabel: "Edit Inbox Username") }
                    bar.addSubview(control)
                    recoveryButton = control
                }
            }
            if let recoveryButton {
                recoveryButton.isEnabled = usable && !current.signingIn
                if current.signingIn { recoveryButton.setPending("Signing In…") }
                else if let recovery { recoveryButton.clearFeedback(title: recovery.title, accessibilityLabel: recovery.title) }
            }
            scope?.isHidden = !current.inboxCurrent || current.scopeListener != inbox.scopeListener
            let actions = [recoveryButton, scope, toggle].compactMap { $0 }.filter { !$0.isHidden }
            layoutBar(in: bar, y: (bar.bounds.height - buttonHeight) / 2, height: buttonHeight, spacing: gap, trailing: actions)
            let labelWidth = max(0, (actions.first?.frame.minX ?? bar.bounds.width - inset) - inset - gap)
            title.frame.size.width = labelWidth
            detail.frame.size.width = labelWidth
            ack.state = current.ackOnDelivery ? .on : .off
            ack.isEnabled = inboxEnabled

            let displayed = thisMacHumanHub(hub)
            let binding = current.thisMac
            let attached = binding?.state == .attached
            attachment.stringValue = attached ? "Attached" : binding?.state == .detached ?
                (binding?.cleanup_pending == true ? "Detached here · Hub cleanup pending" : "Detached") : "Attachment unavailable"
            attachment.toolTip = attachment.stringValue
            let attachmentTitle = attached ? "Detach This Mac…" : "Attach This Mac"
            if let pending = current.pendingThisMacAttach { attach.setPending(pending ? "Attaching…" : "Detaching…") }
            else {
                attach.clearFeedback(title: attachmentTitle, accessibilityLabel: attachmentTitle)
                attach.isEnabled = usable && displayed?.action_authority != nil &&
                    (attached ? binding?.can_detach == true : binding?.state == .detached && binding?.can_attach == true)
            }
            attach.toolTip = attached ? "Stop receiving this Inbox on this Mac only." : "Receive this Inbox on this Mac. Other devices and destinations are unchanged."
            if displayedMac?.action_authority != displayed?.action_authority || displayedMac?.this_mac_human != displayed?.this_mac_human {
                // Do not invalidate a native press just because an unrelated
                // Inbox projection arrived while AppKit was tracking it.
                displayedMac = displayed
                attach.pressed = { [weak self, weak document, weak attach] in
                    guard let self, let document, let attach, let displayed, let window = document.window,
                          activeSettingsTab == .channels, mountedUpdates == nil, document.ownsAuthority(in: self) else { return }
                    setHumanDevice(attach: !attached, on: displayed, from: .settings, confirmingIn: window, invoker: attach)
                }
            }
        }
        return ack.frame.minY
    }

    func buildChannelsTab(in scroll: NSScrollView, renderedHub: String) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = scroll.contentSize.width - 2 * inset
        let stratumWidth = cardWidth - 24
        let stratumTextWidth = stratumWidth - 24
        let allowance = settingsScrollerAllowance(scroll)
        let inbox = channelsPresentation(hub: renderedHub)
        let inventoryCurrent = inbox.freshness == .current
        let visibleChannels = inbox.visibleChannels
        let channelsView: ChannelsSettingsView
        let inboxBottom: CGFloat
        if let mounted = scroll.documentView as? ChannelsSettingsView, mounted.hub == renderedHub,
           !channelsAuthorityInvalidated, mounted.canRetainInbox(for: inbox, in: self) {
            guard let bottom = mounted.replaceDestinationsIfNeeded(inbox) else {
                // SettingsSurface clears the registry before delegating a tab build.
                for channel in mounted.channels {
                    let ids = channel.fields.map { "channel_field:\(channel.id):\($0.key)" } + ["pairing_instruction:\(channel.id)"]
                    for id in ids { settingsFieldControls[id] = findView(in: mounted, id: id, as: NSTextField.self) }
                }
                mounted.refreshMountedActions()
                mounted.refreshMountedInbox()
                return
            }
            channelsView = mounted
            inboxBottom = bottom
        } else {
            channelsView = ChannelsSettingsView(inbox: inbox, authority: channelHubMetadata(renderedHub), companion: self)
            channelsView.frame.size.width = scroll.contentSize.width
            channelsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.channels.scrollId)
            inboxBottom = mountInbox(inbox, in: channelsView, frame: NSRect(x: inset,
                y: channelsView.bounds.height - CitoMetrics.inlineGap, width: cardWidth, height: 0))
        }
        let section = textLabel("Personal Destinations", .zero, size: CitoMetrics.rowText, weight: .semibold)
        let headingHeight = section.measuredIntrinsicHeight
        section.frame = NSRect(x: inset, y: inboxBottom - CitoMetrics.groupGap - headingHeight, width: cardWidth, height: headingHeight)
        section.identifier = NSUserInterfaceItemIdentifier("external_channels_heading")
        makeAccessible(section, role: .staticText, name: section.stringValue)
        section.autoresizingMask = [.width]
        channelsView.addSubview(section)
        let retry = MenuControl("Retry", frame: NSRect(x: 0, y: section.frame.minY, width: 0, height: headingHeight + 2))
        retry.identifier = NSUserInterfaceItemIdentifier("retry_channel_inventory")
        retry.setAccessibilityLabel("Retry loading external channels")
        retry.frame.size.width = retry.reservedWidth
        retry.frame.origin.x = section.frame.maxX - retry.frame.width
        section.frame.size.width -= retry.frame.width + CitoMetrics.relatedGap
        retry.autoresizingMask = [.minXMargin, .minYMargin]
        retry.isHidden = true
        retry.pressed = { [weak self, weak channelsView] in
            guard let self, let channelsView, channelsView.ownsAuthority(in: self),
                  settingsChannels.subscription?.request == nil else { return }
            emit(["op": "open_settings", "hub": renderedHub], from: .settings)
            channelsView.refreshMountedInbox()
        }
        channelsView.addSubview(retry)
        var chCursorY = section.frame.minY - CitoMetrics.inlineGap
        var serviceRows: [NSView] = []
        for (index, ch) in visibleChannels.enumerated() {
            if index > 0 { chCursorY -= CitoMetrics.relatedGap }
            let visibleFields = ch.fields.filter { $0.hidden != true }
            let channelKey = channelEditorKey(hub: renderedHub, channel: ch.id)
            let channelUi = inbox.editors[channelKey] ?? ChannelUiState()
            let instruction = channelUi.pairingInstruction
            let instructionFont = NSFont.monospacedSystemFont(ofSize: CitoMetrics.supportingText, weight: .semibold)
            let instructionHeight = instruction.isEmpty ? 0 : max(16, measureWrappedHeight(instruction, width: stratumTextWidth - allowance, font: instructionFont))
            let guide = (ch.setup_guide ?? []).joined(separator:"\n")
            let hubFields = visibleFields.filter { $0.scope == "hub" && ch.can_configure_hub == true }
            let disclosure = ch.can_edit_personal == true && ch.pairing_supported && ch.can_pair == true && ch.pairing_manual_disclosure == true
            let manualExpanded = channelUi.manualEntry
            let userFields = visibleFields.filter { $0.scope != "hub" }
            let gatewayActive = ch.hub_ready == true
            let canUnpair = ch.can_unpair == true
            let formFields = !gatewayActive || ch.can_edit_personal != true || (disclosure && !manualExpanded) ? [] : userFields
            let service = HubServiceState(ch, editing: channelUi.editingGateway)
            let showHubStratum = service != .hidden
            let hubFieldsH = CGFloat(hubFields.count) * 26
            let userFieldsH = CGFloat(formFields.count) * 26 + (gatewayActive && disclosure ? 24 : 0)
            let hubGatewayExpanded = service == .editor
            let deliveryModeHeight: CGFloat = hubGatewayExpanded && ch.supports_outbound_only == true ? 30 : 0
            let personalCollapsed = isPersonalChannelCollapsed(ch, ui: channelUi)
            let reusableBinding = inventoryCurrent && !personalCollapsed && gatewayActive && instruction.isEmpty && !manualExpanded ? ch.reusable_binding : nil
            let showPersonalGuide = !hubGatewayExpanded && gatewayActive && !ch.configured
            let showGuide = hubGatewayExpanded || showPersonalGuide
            let guideH: CGFloat = showGuide && !guide.isEmpty ? measureWrappedHeight(guide, width: stratumTextWidth - allowance, font: .systemFont(ofSize: CitoMetrics.rowText)) : 0
            let guideURL = showGuide ? ch.setupGuideUrl : nil
            let guideLinkHeight: CGFloat = guideURL == nil ? 0 : 26
            let guideSpace = guideH + guideLinkHeight
            let personalGuideSpace = showPersonalGuide ? guideSpace : 0
            let currentUser = inbox.user
            let gatewayHasClear = ch.can_configure_hub == true && ch.can_clear_hub == true
            let hubTitleText = service.title(ch)
            let gatewayStatus = statusLabel("", frame: NSRect(x: 0, y: 0, width: stratumTextWidth, height: 16), status: .neutral, size: CitoMetrics.supportingText)
            let hubTitle = textLabel(hubTitleText, .zero, size: CitoMetrics.rowText, weight: .semibold)
            hubTitle.maximumNumberOfLines = 0
            hubTitle.cell?.wraps = true
            hubTitle.lineBreakMode = .byWordWrapping
            let manageWidth = service == .summary ? MenuControl.intrinsicWidth("Manage Service…", paddingX: 7) + CitoMetrics.inlineGap : 0
            let moreWidth = gatewayHasClear && !hubGatewayExpanded ? MenuControl.intrinsicWidth("More", paddingX: 8) + CitoMetrics.inlineGap : 0
            let statusWidth = service.status(ch, readiness: inbox.readiness, freshness: inbox.freshness).map {
                measureTextWidth($0.0, font: .systemFont(ofSize: CitoMetrics.supportingText, weight: .medium)) + CitoMetrics.relatedGap
            } ?? 0
            let titleWidth = stratumTextWidth - allowance - manageWidth - moreWidth - statusWidth - CitoMetrics.relatedGap
            let serviceHeaderHeight = max(22, hubTitle.measuredHeight(forWidth: titleWidth))
            // Mode-only rows use the compact summary spacing, without a Manage button.
            let serviceInset: CGFloat = service == .summary || ch.has_hub_service != true ? 4 : 7
            let hubStratumH: CGFloat = !showHubStratum ? 0 : hubGatewayExpanded
                ? 40 + serviceHeaderHeight + guideSpace + hubFieldsH + deliveryModeHeight : serviceHeaderHeight + 2 * serviceInset
            let collapsedSummary = ch.display_label ?? userFields.first?.value ?? "Paired"
            let confirmedSummary = collapsedSummary + " · ✓ Saved"
            let collapsedSummaryHeight = measureWrappedHeight(confirmedSummary, width: stratumTextWidth - allowance,
                                                               font: .systemFont(ofSize: CitoMetrics.supportingBodyText))
            // Only a configured account has header actions above the fields.
            let userHeaderHeight: CGFloat = ch.configured ? 60 : 28
            let collapsedActionsY: CGFloat = 2
            let collapsedSummaryY = collapsedActionsY + 24 + CitoMetrics.inlineGap
            let userStratumH: CGFloat = !gatewayActive ? 0 : (personalCollapsed ? collapsedSummaryY + collapsedSummaryHeight : userHeaderHeight + personalGuideSpace + userFieldsH + (instructionHeight > 0 ? instructionHeight + 34 : 0) + 34)
            let channelResult = channelTestResult(ch, ui: channelUi)
            let showDetail = ch.warning == true || channelResult != nil
            let detail = channelResult?.detail ?? ch.detail
            let detailHeight = showDetail ? measureWrappedHeight(detail, width: cardWidth - 56 - allowance, font: .systemFont(ofSize: CitoMetrics.supportingText)) : 0
            let headerHeight: CGFloat = 34 + detailHeight
            let personalInset = gatewayActive ? CitoMetrics.inlineGap : CitoMetrics.relatedGap
            let cardHeight = headerHeight + userStratumH + personalInset
            chCursorY -= cardHeight
            let chCard = roundedView(NSRect(x: inset, y: chCursorY, width: cardWidth, height: cardHeight), radius: 10,
                color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
            chCard.autoresizingMask = [.width]
            chCard.identifier = NSUserInterfaceItemIdentifier("settings_channel:\(ch.id)")

            let chBadge = roundedView(NSRect(x: 12, y: cardHeight - 34, width: 24, height: 24), radius: 6,
                color: CitoPalette.badgeFill(ch.tint), border: .white.withAlphaComponent(0.18))
            let chIcon = NSImageView(frame: NSRect(x: 5, y: 5, width: 14, height: 14))
            configureBadge(chBadge,icon:chIcon,id:ch.id,iconPath:ch.icon_path,symbol:ch.sf_symbol,title:ch.display_name,tint:CitoPalette.badgeFill(ch.tint),inset:5)
            chBadge.identifier = NSUserInterfaceItemIdentifier("settings_channel_badge:\(ch.id)")
            chBadge.addSubview(chIcon)
            chCard.addSubview(chBadge)

            let chTitle = textLabel(ch.display_name, NSRect(x: 44, y: 0, width: 0, height: 0), size: CitoMetrics.rowText, weight: .semibold)
            chTitle.lineBreakMode = .byTruncatingMiddle; chTitle.toolTip = ch.display_name
            chTitle.identifier = NSUserInterfaceItemIdentifier("settings_channel_title")
            makeAccessible(chTitle, role: .staticText, name: ch.display_name)
            chCard.addSubview(chTitle)
            let chStatusLabel = statusLabel("", frame: NSRect(x: 0, y: 0, width: stratumTextWidth, height: 16), status: .neutral, size: CitoMetrics.supportingText)
            chStatusLabel.identifier = NSUserInterfaceItemIdentifier("settings_channel_status:\(ch.id)")
            chCard.addSubview(chStatusLabel)
            var headerActions: [NSView] = [chStatusLabel]

            let chDetail = textLabel("", NSRect(x: 0, y: 0, width: 0, height: detailHeight), size: CitoMetrics.supportingText)
            chDetail.maximumNumberOfLines = 0
            chDetail.cell?.wraps = true
            chDetail.lineBreakMode = .byWordWrapping
            chDetail.autoresizingMask = [.width]
            chDetail.identifier = NSUserInterfaceItemIdentifier("settings_channel_detail:\(ch.id)")
            channelsView.bindCard(chCard, detail: chDetail, channel: ch.id, allowance: allowance)
            let chId = ch.id

            let hubStratum = WidthRelayoutView(frame: NSRect(x: inset + 12, y: 0, width: stratumWidth, height: hubStratumH))
            hubStratum.autoresizingMask = [.width]
            hubStratum.identifier=NSUserInterfaceItemIdentifier("stratum_hub:\(ch.id)")
            var gatewayTop: [MenuControl] = [], gatewayLeading: [MenuControl] = [], gatewayTrailing: [MenuControl] = []
            var personalActions: [MenuControl] = [], pairingActions: [MenuControl] = []
            hubTitle.identifier=NSUserInterfaceItemIdentifier("stratum_hub_title:\(ch.id)")
            hubStratum.addSubview(hubTitle)
            gatewayStatus.identifier=NSUserInterfaceItemIdentifier("stratum_hub_status:\(ch.id)")
            gatewayStatus.isHidden = true
            hubStratum.addSubview(gatewayStatus)
            if gatewayHasClear {
                let more = channelsView.makeResetMenu(.clearService, for: ch, id: "more_channel_service:\(chId)")
                hubStratum.addSubview(more)
                if hubGatewayExpanded { gatewayLeading.append(more) }
                else { gatewayTop.append(more) }
            }
            let userStratum = NSView(frame: NSRect(x: 12, y: personalInset, width: stratumWidth, height: userStratumH))
            userStratum.autoresizingMask = [.width]
            userStratum.identifier=NSUserInterfaceItemIdentifier("stratum_user:\(ch.id)")
            let userTitle = textLabel("Personal Account (@\(currentUser))", NSRect(x: 12, y: userStratumH - 24, width: stratumTextWidth, height: 0),
                                      size: CitoMetrics.supportingBodyText, weight: .semibold, color: CitoPalette.secondaryText)
            userTitle.lineBreakMode = .byTruncatingMiddle; userTitle.toolTip = userTitle.stringValue
            userTitle.autoresizingMask = [.width]
            userTitle.identifier=NSUserInterfaceItemIdentifier("stratum_user_title:\(ch.id)")
            if !personalCollapsed { userStratum.addSubview(userTitle) }
            if showGuide {
                let container = showPersonalGuide ? userStratum : hubStratum
                let top = showPersonalGuide ? userStratumH - userHeaderHeight : hubStratumH - serviceHeaderHeight - 8
                if guideH > 0 {
                    let box = textLabel(guide, NSRect(x: 12, y: top - guideH, width: stratumTextWidth, height: guideH),
                        size: CitoMetrics.rowText, color: CitoPalette.secondaryText)
                    box.identifier = NSUserInterfaceItemIdentifier("channel_setup_guide:\(ch.id)")
                    box.maximumNumberOfLines = 0; box.lineBreakMode = .byWordWrapping
                    box.autoresizingMask = [.width]
                    container.addSubview(box)
                }
                if let guideURL {
                    let link = MenuControl("Setup Guide ↗", frame: NSRect(x: 12, y: top - guideH - 24, width: 104, height: 22))
                    link.identifier = NSUserInterfaceItemIdentifier("open_channel_setup_guide:\(ch.id)")
                    link.setAccessibilityRole(.link)
                    link.toolTip = guideURL
                    link.pressed = { [weak self] in self?.openExternalHTTPS(guideURL) }
                    container.addSubview(link)
                    layoutBar(in: container, y: top - guideH - 24, height: 22, trailing: [link])
                }
            }
            // Keep manual fields near Save even when the pairing instructions exceed the viewport.
            let manualBelowInstruction = disclosure && manualExpanded && !instruction.isEmpty && !formFields.isEmpty
            let personalFieldsTop = userStratumH - userHeaderHeight - personalGuideSpace - (manualBelowInstruction ? instructionHeight + 4 : 0)
            for (container, fields, top) in [(hubStratum,hubGatewayExpanded ? hubFields : [],hubStratumH-serviceHeaderHeight-12-guideSpace),(userStratum,gatewayActive && !personalCollapsed ? formFields : [],personalFieldsTop)] {
                let fieldFont = NSFont.systemFont(ofSize: CitoMetrics.rowText, weight: .medium)
                let labelW = max(56, min(134, (fields.map { ceil(measureTextWidth($0.label, font: fieldFont)) }.max() ?? 56) + CitoMetrics.inlineGap))
                let inputX = 12 + labelW + 10
                let inputW = container.bounds.width - 12 - inputX
                var fieldY=top-22
                for f in fields {
                    let fieldId="channel_field:\(ch.id):\(f.key)"
                    let labelView = textLabel(f.label, NSRect(x: 12, y: fieldY + 2, width: labelW, height: 0), size: CitoMetrics.rowText, weight: .medium)
                    labelView.toolTip=f.label; container.addSubview(labelView)
                    let initialVal = channelsView.fieldText(channel: ch, schema: f, in: self)
                    if f.type == "boolean" {
                        let toggle = SettingsCheckbox(title: "", target: channelsView, action: #selector(ChannelsSettingsView.toggleBooleanField(_:)))
                        toggle.frame = NSRect(x: inputX, y: fieldY + 2, width: 22, height: 18)
                        toggle.identifier = NSUserInterfaceItemIdentifier(fieldId)
                        toggle.setAccessibilityLabel(f.label)
                        toggle.toolTip = f.help_text
                        toggle.state = initialVal.trimmedWhitespace.lowercased() == "true" ? .on : .off
                        channelsView.bindInventoryControl(toggle, channel: chId) { row, app in
                            !app.draftEditFenceActive && (f.scope == "hub" ? row.can_configure_hub == true : row.can_edit_personal == true && row.hub_ready == true)
                        }
                        container.addSubview(toggle)
                    } else {
                        let inputField=makeEditableField(fieldId,frame:NSRect(x:inputX,y:fieldY,width:inputW,height:22),placeholder:f.type=="secret" && f.configured ? (f.configured_placeholder ?? "•••••••• (Saved — enter new value to replace)") : f.placeholder,value:initialVal,secret:f.type=="secret",accessibilityLabel:f.label)
                        inputField.autoresizingMask = [.width]
                        inputField.font = .systemFont(ofSize: CitoMetrics.rowText)
                        inputField.delegate = channelsView
                        inputField.toolTip=f.help_text; container.addSubview(inputField)
                    }
                    fieldY-=26
                }
            }
            if gatewayActive { chCard.addSubview(userStratum) }
            if showHubStratum {
                let rule = separator(NSRect(x: 12, y: hubStratumH - 2, width: stratumTextWidth, height: 2))
                rule.autoresizingMask = [.width]
                hubStratum.addSubview(rule)
                serviceRows.append(hubStratum)
            }
            if !instruction.isEmpty {
                let instructionTop = userStratumH - userHeaderHeight - personalGuideSpace - (manualBelowInstruction ? 0 : CGFloat(formFields.count) * 26)
                let instrLabel = textLabel(instruction, NSRect(x: 12, y: instructionTop - instructionHeight, width: stratumTextWidth, height: instructionHeight), size: 10.5, weight: .semibold, color: CitoPalette.infoText)
                instrLabel.autoresizingMask = [.width]
                instrLabel.maximumNumberOfLines = 0
                instrLabel.lineBreakMode = .byWordWrapping
                instrLabel.isSelectable = true
                instrLabel.toolTip = instruction
                instrLabel.font = instructionFont
                let instructionId = "pairing_instruction:\(ch.id)"
                instrLabel.identifier = NSUserInterfaceItemIdentifier(instructionId)
                instrLabel.delegate = self
                settingsFieldControls[instructionId] = instrLabel
                userStratum.addSubview(instrLabel)
            }

            if !hubFields.isEmpty || ch.supports_outbound_only == true || ch.can_clear_hub == true {
                if hubGatewayExpanded {
                    let title = channelActionTitle(ch.serviceSaveTitle, fallback: "Save Service")
                    let save = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 24))
                    save.identifier = NSUserInterfaceItemIdentifier("save_hub_service:\(ch.id)"); save.style = .prominent
                    save.reservedTitles = [title, "Saving…", "✓ Saved"].map { ($0, nil) }
                    save.pressed = { [weak channelsView] in channelsView?.submit(.saveGateway, channel: chId) }
                    if !hubFields.isEmpty || ch.supports_outbound_only == true {
                        hubStratum.addSubview(save); gatewayTrailing.append(save)
                    }
                    if gatewayActive {
                        let cancel=MenuControl("Cancel",frame:NSRect(x:232,y:6,width:66,height:24))
                        channelsView.bindLocalDraftAction(cancel)
                        cancel.identifier=NSUserInterfaceItemIdentifier("cancel_edit_hub_service:\(ch.id)")
                        cancel.pressed = { [weak self, weak channelsView] in
                            guard let channelsView else { return }
                            self?.cancelChannelEditing(in: channelsView, channel: ch, scope: "hub")
                        }
                        hubStratum.addSubview(cancel); gatewayTrailing.insert(cancel, at: 0)
                    }
                } else if service == .summary {
                    let edit=MenuControl("Manage Service…",frame:NSRect(x:0,y:7,width:0,height:22),paddingX:7)
                    edit.style = .neutral
                    edit.toolTip = ch.service_change_label ?? "Manage Service…"
                    edit.identifier=NSUserInterfaceItemIdentifier("edit_hub_service:\(ch.id)")
                    edit.pressed = { [weak self] in
                        guard let self else { return }
                        settingsChannels.editors[channelKey, default: ChannelUiState()].editingGateway = true
                        rebuildSettingsPanel(tabs: [.channels])
                        guard let document = mountedChannelsSettings,
                              let editor: NSView = findView(in: document, id: "stratum_hub:\(chId)") else { return }
                        // If the editor exceeds the viewport, keep Save reachable.
                        let height = editor.enclosingScrollView?.contentSize.height ?? editor.bounds.height
                        let target = NSRect(x: 0, y: 0, width: editor.bounds.width, height: min(height, editor.bounds.height))
                        editor.scrollToVisible(target)
                    }
                    channelsView.bindAction(edit, channel: chId) { row, ui in !ui.draftEditFenceActive && row.can_configure_hub == true }
                    hubStratum.addSubview(edit); gatewayTop.insert(edit, at: 0)
                }
            }
            if deliveryModeHeight > 0 {
                let selected = ch.editorDeliveryMode(channelUi)
                let picker = InventoryPicker(frame: NSRect(x: 12, y: 35, width: stratumTextWidth, height: 24),
                    id: "channel_delivery_mode:\(chId)", label: "Delivery Mode", values: ChannelDeliveryMode.allCases,
                    selected: selected, title: { $0.title }) { [weak self, weak channelsView] mode in
                    guard let self, let channelsView, let row = channelsView.currentChannel(chId, in: self),
                          channelsView.canEditDeliveryMode(row, in: self) else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].deliveryMode = mode == row.projectedDeliveryMode ? nil : mode
                    feedback.expire(channelSaveFeedbackKey(channelKey, scope: "hub"))
                    channelsView.refreshSaveControl(channel: chId, scope: "hub")
                }
                picker.autoresizingMask = [.width]
                picker.scrollReceiver = scroll
                channelsView.bindDeliveryMode(picker, channel: chId)
                hubStratum.addSubview(picker)
            }
            if disclosure && !personalCollapsed && gatewayActive {
                let hideTitle = "▾ Hide manual entry"
                let fullTitle = "▸ Enter \(userFields.first?.label ?? "account") manually…"
                let enterTitle = channelActionTitle(fullTitle, fallback: "▸ Enter account manually…")
                let title = manualExpanded ? hideTitle : enterTitle
                let manual = MenuControl(title,frame:NSRect(x:12,y:instruction.isEmpty ? 38 : 66,width:0,height:22),paddingX:0)
                manual.reservedTitles = [(hideTitle, nil), (enterTitle, nil)]
                manual.frame.size.width = manual.reservedWidth + CitoMetrics.relatedGap
                manual.toolTip = manualExpanded ? hideTitle : fullTitle
                manual.setAccessibilityLabel(manual.toolTip)
                manual.label.alignment = .left; manual.layoutContents()
                manual.style = .subtleHeader; manual.identifier=NSUserInterfaceItemIdentifier("manual_channel:\(ch.id)")
                channelsView.bindLocalDraftAction(manual)
                manual.pressed = { [weak self, weak channelsView] in
                    guard let self, !draftEditFenceActive, channelsView?.ownsAuthority(in: self) == true else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].manualEntry.toggle()
                    rebuildSettingsPanel(revealChannel: ch.id, revealEditorScope: "user", tabs: [.channels])
                }
                userStratum.addSubview(manual)
            }
            let showPair = ch.can_pair == true && (!personalCollapsed || ch.can_edit_personal != true) && gatewayActive && instruction.isEmpty
            // A collapsed read-only binding can show Test, Re-pair, Pause and More on one row.
            let pairingActionPadding: CGFloat = personalCollapsed ? 8 : 11
            if showPair {
                let pairTitle = ch.configured ? "Re-pair…" : (ch.pairing_action_label ?? "Pair Account…")
                let pairSymbol = personalCollapsed ? nil : "link"
                let title = channelActionTitle(pairTitle, fallback: "Pair Account…", symbol: pairSymbol)
                let pairBtn = MenuControl(title, frame: NSRect(x: 12, y: 6, width: 0, height: 24), leadingSymbol: pairSymbol, radius: 6, paddingX: pairingActionPadding)
                pairBtn.reservedTitles = [(title, pairSymbol), ("Pairing…", nil)]
                pairBtn.toolTip = ch.pairing_help_text ?? pairTitle
                pairBtn.setAccessibilityLabel(pairTitle)
                pairBtn.identifier = NSUserInterfaceItemIdentifier("pair_channel:\(ch.id)")
                pairBtn.pressed = { [weak channelsView] in channelsView?.submit(.pair, channel: chId) }
                channelsView.bindAction(pairBtn, channel: chId, operation: "channel_pair", pendingTitle: "Pairing…") { row, _ in
                    row.hub_ready == true && row.can_pair == true
                }
                pairBtn.style = ch.configured || reusableBinding != nil ? .neutral : .prominent
                userStratum.addSubview(pairBtn); personalActions.append(pairBtn)
            }

            if !instruction.isEmpty {
                let copy=MenuControl("Copy Command",frame:NSRect(x:0,y:0,width:0,height:22),leadingSymbol:"doc.on.doc",radius:6)
                copy.identifier=NSUserInterfaceItemIdentifier("copy_pair_command:\(ch.id)")
                copy.reservedTitles = [("Copy Command", "doc.on.doc"), ("✓ Copied", nil)]
                let key = TransientFeedbackStore.Key(.channelPair, channelKey)
                copy.pressed = { [weak self, weak copy] in
                    guard let self, let live = settingsChannels.editors[channelKey],
                          live.pairingInstruction == instruction, live.pairingCommand == channelUi.pairingCommand else { return }
                    let text = live.pairingCommand ?? instruction
                    if copyText(text, control: copy, key: key) {
                        settingsRoot?.pairingClipboard = .init(editor: channelKey, text: text, changeCount: appPasteboard.changeCount)
                    }
                }
                channelsView.bindAction(copy, channel: chId) { _, companion in
                    companion.settingsChannels.editors[channelKey]?.pairingInstruction == instruction
                }
                copy.showFeedback(key: key)
                if let raw = channelUi.pairingURL, safeHTTPSURL(raw) != nil {
                    let label = ch.pairing_open_url_label ?? "Open Pairing Link ↗"
                    let open = MenuControl(channelActionTitle(label, fallback: "Open Pairing Link ↗"), frame: NSRect(x: 0, y: 0, width: 0, height: 22))
                    open.toolTip = label
                    open.setAccessibilityLabel(label)
                    open.identifier=NSUserInterfaceItemIdentifier("open_pair_url:\(ch.id)"); open.style = .prominent
                    open.pressed = { [weak self] in self?.openExternalHTTPS(raw) }
                    channelsView.bindAction(open, channel: chId) { _, companion in
                        companion.settingsChannels.editors[channelKey]?.pairingURL == raw
                    }
                    userStratum.addSubview(open); pairingActions.append(open)
                }
                userStratum.addSubview(copy); pairingActions.append(copy)
                let cancel=MenuControl("Cancel",frame:NSRect(x:386,y:42,width:0,height:22),radius:6)
                cancel.reservedTitles = [("Cancel", nil), ("Cancelling…", nil)]
                cancel.identifier=NSUserInterfaceItemIdentifier("cancel_pair_channel:\(ch.id)")
                cancel.pressed = { [weak self, weak channelsView] in
                    guard let self, let channelsView else { return }
                    emit(channelsView.channelAction("channel_cancel_pair", on: ch), from: .settings)
                }
                channelsView.bindAction(cancel, channel: chId, operation: "channel_cancel_pair", pendingTitle: "Cancelling…") { _, companion in
                    companion.settingsChannels.editors[channelKey]?.pairingInstruction == instruction
                }
                userStratum.addSubview(cancel); pairingActions.append(cancel)
            }
            if ch.configured || canUnpair {
                if ch.configured {
                    let pauseTitle = "Pause " + ch.display_name
                    let resumeTitle = "Resume " + ch.display_name
                    let pausingTitle = "Pausing…"
                    let resumingTitle = "Resuming…"
                    let toggleTitle = ch.enabled ? pauseTitle : resumeTitle
                    let toggle = MenuControl(ch.enabled ? "Pause" : "Resume", frame: NSRect(x: 0, y: 6, width: 0, height: 24),
                                             radius: 6, paddingX: personalCollapsed ? 6 : 11)
                    toggle.toolTip = "\(toggleTitle) for your personal destination only. Other channels and accounts are unchanged."
                    toggle.setAccessibilityLabel(toggleTitle)
                    toggle.reservedTitles = ["Pause", "Resume", pausingTitle, resumingTitle].map { ($0, nil) }
                    toggle.identifier=NSUserInterfaceItemIdentifier("toggle_channel:\(ch.id)")
                    toggle.style = ch.enabled ? .neutral : .prominent
                    toggle.pressed = { [weak self, weak channelsView] in
                        guard let self, let channelsView else { return }
                        var action = channelsView.channelAction("channel_toggle", on: ch)
                        action["enabled"] = !ch.enabled
                        emit(action, from: .settings)
                    }
                    channelsView.bindAction(toggle, channel: chId, operation: "channel_toggle", pendingTitle: ch.enabled ? pausingTitle : resumingTitle) { row, _ in
                        row.hub_ready == true && row.configured && row.enabled == ch.enabled
                    }
                    userStratum.addSubview(toggle); personalActions.append(toggle)
                }
                if canUnpair {
                    let more = channelsView.makeResetMenu(.unpair, for: ch, id: "more_channel:\(chId)")
                    if gatewayActive {
                        userStratum.addSubview(more); personalActions.append(more)
                    } else {
                        // A retained binding can be removed without mounting an unusable personal form.
                        chCard.addSubview(more); headerActions.append(more)
                    }
                }
            }
            for header in [chBadge, chTitle] + headerActions { header.autoresizingMask.insert(.minYMargin) }
            layoutBar(in: chCard, insetLeft: 44, insetRight: CitoMetrics.groupGap, y: cardHeight - 34, height: 24, flexible: chTitle, trailing: headerActions)
            let testBtn = MenuControl("Send Test", frame: NSRect(x: 290, y: 6, width: MenuControl.intrinsicWidth("Send Test"), height: 24), radius: 6)
            testBtn.identifier = NSUserInterfaceItemIdentifier("test_channel:\(ch.id)")
            testBtn.reservedTitles = [("Send Test", nil), ("Testing…", nil)]
            testBtn.pressed = { [weak channelsView] in channelsView?.submit(.test, channel: chId) }
            testBtn.isHidden = !gatewayActive || ch.can_test != true || (disclosure && !ch.configured && !manualExpanded)
            // Mounted refreshes find visible controls only. A newly built
            // hidden action must not start out enabled.
            testBtn.isEnabled = false
            (gatewayActive || !canUnpair ? userStratum : chCard).addSubview(testBtn)

            let saveBtn = MenuControl("Save", frame: NSRect(x: 376, y: 6, width: 68, height: 24), radius: 6)
            saveBtn.identifier = NSUserInterfaceItemIdentifier("save_channel:\(ch.id)")
            saveBtn.reservedTitles = ["Save", "Saving…", "✓ Saved"].map { ($0, nil) }
            saveBtn.style = .prominent
            saveBtn.pressed = { [weak channelsView] in channelsView?.submit(.savePersonal, channel: chId) }
            if ch.can_edit_personal == true && !personalCollapsed && gatewayActive && (!disclosure || manualExpanded) { userStratum.addSubview(saveBtn) } else { saveBtn.isHidden=true }

            if showHubStratum {
                let topActions = gatewayTop
                hubStratum.layoutForWidth = { container in
                    layoutBar(in: container, y: hubStratumH - serviceHeaderHeight - serviceInset, height: serviceHeaderHeight,
                              flexible: hubTitle, trailing: [gatewayStatus] + topActions)
                }
                channelsView.bindServiceStatus(gatewayStatus, title: hubTitle, channel: chId, state: service) { [weak hubStratum] canConfigure in
                    guard let hubStratum else { return }
                    let focused = hubStratum.window?.focusedView
                    for case let control as NSControl in hubStratum.subviews
                        where control !== hubTitle && control !== gatewayStatus && control !== focused {
                        control.isHidden = !canConfigure && service != .readOnly
                    }
                    hubStratum.layoutForWidth?(hubStratum)
                }
            }
            if hubGatewayExpanded {
                layoutBar(in: hubStratum, y: 8, height: 24, leading: gatewayLeading, trailing: gatewayTrailing)
            }
            if personalCollapsed {
                let key = channelSaveFeedbackKey(channelKey, scope: "user")
                let saved = feedback.deadline(key) != nil
                let summary = textLabel(saved ? confirmedSummary : collapsedSummary,
                    NSRect(x: 12, y: collapsedSummaryY, width: stratumTextWidth, height: collapsedSummaryHeight), size: CitoMetrics.supportingBodyText, color: CitoPalette.secondaryText)
                summary.identifier = NSUserInterfaceItemIdentifier("channel_summary:\(ch.id)")
                summary.toolTip = summary.stringValue; summary.lineBreakMode = .byWordWrapping; summary.maximumNumberOfLines = 0
                if saved {
                    feedback.observe(key) { [weak summary] in
                        summary?.stringValue = collapsedSummary
                        summary?.toolTip = collapsedSummary
                    }
                }
                summary.autoresizingMask = [.width]
                userStratum.addSubview(summary)
                let edit = MenuControl("Edit…",frame:NSRect(x:0,y:6,width:MenuControl.intrinsicWidth("Edit…"),height:24))
                edit.identifier = NSUserInterfaceItemIdentifier("edit_user_channel:\(ch.id)"); edit.style = .neutral
                edit.pressed = { [weak self] in
                    guard let self else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].editingPersonal = true
                    settingsChannels.editors[channelKey, default: ChannelUiState()].manualEntry = true
                    rebuildSettingsPanel(revealChannel: chId, revealEditorScope: "user", tabs: [.channels])
                }
                channelsView.bindAction(edit, channel: chId) { row, ui in !ui.draftEditFenceActive && row.hub_ready == true && row.can_edit_personal == true }
                edit.isHidden = ch.can_edit_personal != true
                userStratum.addSubview(edit)
                let actions = [testBtn, edit] + personalActions
                layoutBar(in: userStratum, y: collapsedActionsY, height: 24, spacing: CitoMetrics.relatedGap, trailing: actions)
            } else if gatewayActive {
                var topActions: [MenuControl] = []
                if ch.configured {
                    topActions = personalActions.filter { $0.identifier?.rawValue.hasPrefix("toggle_channel:") == true || $0.identifier?.rawValue.hasPrefix("more_channel:") == true }
                    personalActions.removeAll { view in topActions.contains { $0 === view } }
                    layoutBar(in:userStratum,y:userStratumH-54,height:24,trailing:topActions)
                }
                var trailing = [testBtn, saveBtn]
                if channelUi.editingPersonal && ch.configured {
                    let cancel=MenuControl("Cancel",frame:NSRect(x:0,y:8,width:62,height:24))
                    channelsView.bindLocalDraftAction(cancel)
                    cancel.identifier=NSUserInterfaceItemIdentifier("cancel_edit_user_channel:\(ch.id)")
                    cancel.pressed = { [weak self, weak channelsView] in
                        guard let channelsView else { return }
                        self?.cancelChannelEditing(in: channelsView, channel: ch, scope: "user")
                    }
                    userStratum.addSubview(cancel); trailing.insert(cancel,at:0)
                }
                if let reuse = reusableBinding, let serviceId = ch.service_identity, !serviceId.isEmpty {
                    let title = "Link \(reuse.display_label) (from '\(reuse.source_hub)')"
                    let link = MenuControl("Link…", frame: NSRect(x: 0, y: 8, width: 0, height: 24), leadingSymbol: "link")
                    link.identifier = NSUserInterfaceItemIdentifier("reuse_channel_binding:\(ch.id)")
                    link.style = .prominent; link.toolTip = title; link.setAccessibilityLabel(title)
                    link.reservedTitles = [("Link…", "link"), ("Linking…", nil)]
                    link.pressed = { [weak self, weak channelsView] in
                        guard let self, let channelsView, let source = reuse.source_authority else { return }
                        var action = channelsView.channelAction("channel_save", on: ch)
                        action["scope"] = "user"
                        action["enabled"] = true
                        action["values"] = reuse.values
                        action["display_label"] = reuse.display_label
                        action["expected_reuse_source"] = source.wireValue
                        emit(action, from: .settings)
                    }
                    channelsView.bindAction(link, channel: chId, operation: "channel_save", pendingTitle: "Linking…") { row, companion in
                        !companion.draftEditFenceActive && row.hub_ready == true && row.can_edit_personal == true && row.service_identity == serviceId && row.reusable_binding == reuse &&
                            companion.canReuseChannel(reuse)
                    }
                    userStratum.addSubview(link)
                    layoutBar(in: userStratum, y: 8, height: 24, leading: [link], trailing: personalActions + trailing)
                } else {
                    if trailing.allSatisfy(\.isHidden) {
                        layoutBar(in:userStratum,y:8,height:24,trailing:personalActions)
                    } else {
                        layoutBar(in:userStratum,y:8,height:24,leading:personalActions,trailing:trailing)
                    }
                }
                if !pairingActions.isEmpty {
                    layoutBar(in: userStratum, y: 40, height: 22, trailing: pairingActions)
                }
            }
            channelsView.addSubview(chCard)
        }
        if !serviceRows.isEmpty {
            chCursorY -= headingHeight + CitoMetrics.groupGap
            let heading = textLabel("Hub Services", NSRect(x: inset, y: chCursorY, width: cardWidth, height: headingHeight),
                                    size: CitoMetrics.rowText, weight: .semibold)
            heading.identifier = NSUserInterfaceItemIdentifier("hub_services_heading")
            makeAccessible(heading, role: .staticText, name: heading.stringValue)
            heading.autoresizingMask = [.width]
            channelsView.addSubview(heading)
            chCursorY -= CitoMetrics.inlineGap
            for row in serviceRows {
                chCursorY -= row.frame.height
                row.frame.origin.y = chCursorY
                channelsView.addSubview(row)
                chCursorY -= CitoMetrics.relatedGap
            }
        }
        channelsView.refreshMountedActions()
        channelsView.refreshInventoryDiagnostic(inbox, allowance: allowance)
        channelsView.isHidden = activeSettingsTab != .channels
        mountSettingsCards(channelsView, on: scroll)

    }

}
