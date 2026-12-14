import AppKit

private func channelTestResult(_ channel: ChannelSetupItem, ui: ChannelUiState?) -> ChannelUiState.TestResult? {
    channel.warning == true && ui?.testResultIsLatest != true ? nil : ui?.testResult
}

private func channelDetailColor(_ channel: ChannelSetupItem?, result: ChannelUiState.TestResult?) -> NSColor {
    if result?.tone == .failure { return CitoPalette.dangerText }
    if result?.tone == .advisory || channel?.warning == true { return CitoPalette.warningText }
    return CitoPalette.secondaryText
}

private func channelStatus(_ channel: ChannelSetupItem?, testFailed: Bool, connected: Bool) -> (String, NSColor, Bool) {
    guard connected else { return ("Offline", CitoPalette.secondaryText, false) }
    guard let channel else { return ("Unavailable", CitoPalette.secondaryText, false) }
    let status = testFailed ? "error" : (channel.status == "ready" ?
        (channel.inbox_paused == true ? "inbox_paused" : (channel.inbound_mode == "outbound_only" ? "outbound_only" : "ready")) : channel.status)
    let filled = channel.status == "ready" && status != "outbound_only"
    switch status {
    case "ready": return ("Connected", CitoPalette.successText, filled)
    case "outbound_only": return ("Outbound Only", CitoPalette.infoText, filled)
    case "paused": return ("Paused", CitoPalette.warningText, filled)
    case "inbox_paused": return ("Inbox paused", CitoPalette.warningText, filled)
    case "pairing_pending": return ("◌ Pairing…", CitoPalette.infoText, filled)
    case "error": return ("⚠ Error", CitoPalette.dangerText, filled)
    default: return (channel.hub_provided || channel.status == "hub_ready" ? "Account Not Paired" : "Not Set Up", CitoPalette.secondaryText, filled)
    }
}

private enum HubServiceState {
    case hidden, readOnly, summary, editor

    init(_ channel: ChannelSetupItem, editing: Bool) {
        guard channel.has_hub_service == true else { self = .hidden; return }
        if channel.can_configure_hub == true {
            self = editing || channel.hub_ready != true ? .editor : .summary
        } else {
            self = channel.hub_ready == true || channel.error_origin == "hub" ? .readOnly : .hidden
        }
    }

    func badge(_ channel: ChannelSetupItem?, connected: Bool) -> (text: String, color: NSColor, filled: Bool)? {
        guard connected else { return ("Service Offline", CitoPalette.secondaryText, false) }
        guard let channel else { return ("Service Unavailable", CitoPalette.secondaryText, false) }
        let ready = channel.hub_ready == true
        if channel.error_origin == "hub" { return ("Service needs attention", CitoPalette.dangerText, ready) }
        if self == .summary || self == .readOnly { return nil }
        return ready ? ("Service Ready", CitoPalette.successText, true) : ("Service Token Required", CitoPalette.secondaryText, false)
    }
}

enum ChannelDeliveryMode: String, CaseIterable {
    case primary
    case outboundOnly = "outbound_only"

    var title: String { self == .primary ? "Replies & Alerts (Primary)" : "Alerts Only (Shared Bot)" }
}

private extension ChannelSetupItem {
    var projectedDeliveryMode: ChannelDeliveryMode { inbound_mode.flatMap(ChannelDeliveryMode.init(rawValue:)) ?? .primary }
}

private let hubServiceStatusFrame = NSRect(x: 0, y: 0, width: 164, height: 14)

// The mounted document owns its editor routing until AppKit releases it.
final class ChannelsSettingsView: NSView, NSTextFieldDelegate {
    let hub: String
    let channels: [ChannelSetupItem]
    private let authority: Hub?
    private var principal: String { authority?.channelEditorPrincipal ?? "local" }
    var settlementFocus: [String]?
    private weak var companion: Companion?
    private var actionRefreshes: [() -> Void] = []

    init(hub: String, authority: Hub?, channels: [ChannelSetupItem], companion: Companion) {
        self.hub = hub
        self.authority = authority
        self.channels = channels
        self.companion = companion
        super.init(frame: NSRect(x: 0, y: 0, width: 520, height: 368))
    }

    required init?(coder: NSCoder) { nil }

    func documentHeight(for viewportHeight: CGFloat) -> CGFloat {
        let bottomCard = subviews.map { $0.frame.minY }.min() ?? bounds.height
        return max(viewportHeight, bounds.height - bottomCard + 8)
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
        let inbox = companion.channelsPresentation(hub: hub)
        // The Hub receipt, not the local click, owns the committed value.
        sender.state = inbox.ackOnDelivery ? .on : .off
        guard inbox.current, ownsInbox(inbox, in: companion) else { return }
        companion.updateInbox(ackOnDelivery: enabled, from: inbox)
    }

    fileprivate func ownsAuthority(in companion: Companion) -> Bool {
        guard companion.effectiveChannelHub == hub else { return false }
        let current = companion.channelHubMetadata(hub)
        guard let authority else { return current == nil }
        return authority.sharesChannelAuthority(with: current)
    }

    private func ownsInbox(_ inbox: ChannelsPresentation, in companion: Companion) -> Bool {
        inbox.hub == hub && ownsAuthority(in: companion)
    }

    // Document rows are top-pinned. Move the lower rows down first; fitting the
    // document to its content then leaves those rows anchored at the bottom.
    private func reserveSpace(_ delta: CGFloat, below y: CGFloat) {
        guard delta != 0 else { return }
        for row in subviews where row.frame.minY < y { row.frame.origin.y -= delta }
    }

    fileprivate func refreshInventoryDiagnostic(_ inbox: ChannelsPresentation, allowance: CGFloat) {
        guard let companion, let heading: NSTextField = companion.findView(in: self, id: "external_channels_heading") else { return }
        let message = inbox.inventoryDiagnostic.flatMap { error -> String? in
            let warning = error.trimmedWhitespace
            let owned = inbox.inventory.contains { channel in
                guard let result = channelTestResult(channel, ui: inbox.editors[editorKey(channel.id, in: companion)]),
                      result.tone == .advisory, result.warning == warning,
                      let label: NSTextField = companion.findView(in: self, id: "settings_channel_detail:\(channel.id)") else { return false }
                return !label.isHiddenOrHasHiddenAncestor && label.textColor == CitoPalette.warningText && label.stringValue == result.detail
            }
            return owned ? nil : error
        }
        let existing: NSTextField? = companion.findView(in: self, id: "channel_inventory_error")
        guard existing?.stringValue != message else { return }
        let oldSpace = existing.map { $0.frame.height + 12 } ?? 0
        existing?.removeFromSuperview()
        let width = heading.frame.width
        let height = message.map { max(16, measureWrappedHeight($0, width: width - allowance, font: .systemFont(ofSize: 11))) }
        reserveSpace((height.map { $0 + 12 } ?? 0) - oldSpace, below: heading.frame.minY)
        if let message, let height {
            let diagnostic = textLabel(message, NSRect(x: heading.frame.minX, y: heading.frame.minY - 7 - height, width: width, height: height), size: 11, color: CitoPalette.dangerText)
            diagnostic.identifier = NSUserInterfaceItemIdentifier("channel_inventory_error")
            diagnostic.autoresizingMask = [.width, .minYMargin]
            diagnostic.maximumNumberOfLines = 0; diagnostic.lineBreakMode = .byWordWrapping
            diagnostic.toolTip = message
            addSubview(diagnostic)
        }
    }

    func refreshMountedInbox() {
        guard let companion,
              let bar: NSView = companion.findView(in: self, id: "inbox_control_bar"),
              let ack: SettingsCheckbox = companion.findView(in: self, id: "inbox_ack_on_delivery") else { return }
        let inbox = companion.channelsPresentation(hub: hub)
        if let scroll = enclosingScrollView {
            refreshInventoryDiagnostic(inbox, allowance: settingsScrollerAllowance(scroll))
            frame.size.height = documentHeight(for: scroll.contentSize.height)
        }
        // The fixed-height card contains no editor; replace it without disturbing the field editor.
        MenuControl.clearHoverWhere { $0.isDescendant(of: bar) }
        replaceSubview(bar, with: companion.makeInboxBar(inbox, frame: bar.frame))
        ack.state = inbox.ackOnDelivery ? .on : .off
        ack.isEnabled = ownsInbox(inbox, in: companion) && inbox.current && !companion.inboxUpdatePending(hub: hub)
        window?.recalculateKeyViewLoop()
    }

    private func editorKey(_ id: String, in companion: Companion) -> String {
        companion.channelEditorKey(hub: hub, principal: principal, channel: id)
    }

    private func currentChannel(_ id: String, in companion: Companion) -> ChannelSetupItem? {
        guard ownsAuthority(in: companion) else { return nil }
        return companion.settingsChannels.inventory[hub]?.first { $0.id == id }
    }

    private func canAct(in companion: Companion) -> Bool {
        ownsAuthority(in: companion) && companion.channelHubReadiness(hub) == .connected &&
            (companion.settingsChannels.errors[hub] ?? "").isEmpty
    }

    fileprivate func bindAction(_ control: MenuControl, channel id: String, operation: String? = nil,
                                pendingTitle: String? = nil, allows: @escaping (ChannelSetupItem, Companion) -> Bool) {
        let pressed = control.pressed
        let title = control.label.stringValue, tooltip = control.toolTip, label = control.accessibilityLabel(), symbol = control.symbolName
        let refresh: () -> Void = { [weak self, weak control] in
            guard let self, let control, let companion else { return }
            if let operation, let pendingTitle, companion.isPending(operation, hub: hub, target: id) {
                if control.label.stringValue != pendingTitle { control.setPending(pendingTitle) }
                return
            }
            if let pendingTitle, control.label.stringValue == pendingTitle {
                control.clearFeedback(title: title, accessibilityLabel: label)
                control.setLeadingSymbol(symbol)
                control.toolTip = tooltip
            }
            control.isEnabled = canAct(in: companion) && currentChannel(id, in: companion).map { allows($0, companion) } == true
        }
        control.pressed = { [weak control] in
            refresh()
            if control?.isEnabled == true { pressed?() }
        }
        actionRefreshes.append(refresh)
    }

    fileprivate func bindServiceStatus(_ badge: SurfaceView, channel id: String, state: HubServiceState,
                                       layout: @escaping (SurfaceView) -> Void) {
        var status = badge
        actionRefreshes.append { [weak self] in
            guard let self, let companion, let stratum = status.superview else { return }
            let current = currentChannel(id, in: companion)
            let connected = canAct(in: companion)
            guard let (text, color, filled) = state.badge(current, connected: connected) else {
                if !status.isHidden { status.isHidden = true; layout(status) }
                return
            }
            if let dot = status.subviews.first as? SurfaceView, status.toolTip == text,
               (dot.strokeColor == nil) == filled, !status.isHidden { return }
            let replacement = statusLabel(text, frame: hubServiceStatusFrame, color: color, filled: filled, size: 9)
            replacement.identifier = status.identifier
            stratum.replaceSubview(status, with: replacement)
            status = replacement
            layout(status)
        }
    }

    func fieldText(channel: ChannelSetupItem, schema: ChannelFieldItem, in companion: Companion) -> String {
        companion.settingsChannels.editors[editorKey(channel.id, in: companion)]?.drafts[companion.channelDraftKey(scope: schema.scope, key: schema.key)] ?? schema.value ?? ""
    }

    func updateDraft(_ value: String, channel: ChannelSetupItem, schema: ChannelFieldItem, in companion: Companion) {
        guard !companion.draftEditFenceActive, currentChannel(channel.id, in: companion) != nil else { return }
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
        if !canAct(in: companion) { return "Reload the channel settings before sending a test." }
        if channel.hub_ready != true { return "Configure the shared Hub service first." }
        if channel.can_test != true { return "This destination does not currently allow a test." }
        if !candidate(channel, in: companion).complete { return "Fill in the required channel fields before sending a test." }
        return nil
    }

    private func refreshTestControl(channel id: String, in companion: Companion) {
        guard let test: MenuControl = companion.findView(in: self, id: "test_channel:\(id)") else { return }
        let reason: String?
        if companion.isPending("channel_test", hub: hub, target: id) {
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
        if companion.channelSavePending(gateway ? "save_hub_service" : "channel_save", hub: hub, channel: id, scope: scope) {
            save.setPending("Saving…")
            return
        }
        let title = gateway ? channel.serviceSaveTitle : "Save"
        let key = companion.channelSaveFeedbackKey(editorKey(id, in: companion), scope: scope)
        if save.feedbackKey != key { save.clearFeedback(title: title, accessibilityLabel: title) }
        save.toolTip = title
        save.isEnabled = currentChannel(id, in: companion).map { saveAllowed($0, scope: scope, in: companion) } == true
        save.showFeedback("✓ Saved", key: key)
    }

    private func saveAllowed(_ channel: ChannelSetupItem, scope: String, in companion: Companion) -> Bool {
        !companion.draftEditFenceActive && canAct(in: companion) && (scope == "hub" ? channel.can_configure_hub == true :
            channel.hub_ready == true && channel.can_edit_personal == true) && candidate(channel, scope: scope, in: companion).complete
    }

    fileprivate func bindCard(_ card: NSView, detail label: NSTextField, channel id: String, reservesLine: Bool) {
        actionRefreshes.append { [weak self] in
            guard let self, let companion else { return }
            refreshSaveControl(channel: id, scope: "hub")
            refreshSaveControl(channel: id, scope: "user")
            refreshTestControl(channel: id, in: companion)
            let current = currentChannel(id, in: companion)
            let ui = companion.settingsChannels.editors[editorKey(id, in: companion)]
            let result = current.flatMap { channelTestResult($0, ui: ui) }
            let (text, color, filled) = channelStatus(current, testFailed: result?.tone == .failure, connected: canAct(in: companion))
            if let status: SurfaceView = companion.findView(in: card, id: "settings_channel_status:\(id)"),
               let dot = status.subviews.first as? SurfaceView, status.toolTip != text || (dot.strokeColor == nil) != filled,
               let title = card.subviews.first(where: { $0.identifier?.rawValue == "settings_channel_title" }) {
                let replacement = statusLabel(text, frame: NSRect(x: 0, y: 0, width: 226, height: 16), color: color, filled: filled)
                replacement.identifier = status.identifier
                replacement.autoresizingMask = status.autoresizingMask
                card.replaceSubview(status, with: replacement)
                let unpair = card.subviews.first { $0.identifier?.rawValue == "unpair_channel:\(id)" }
                layoutBar(in: card, insetLeft: 44, insetRight: 14, y: card.bounds.height - 30, height: 16,
                          flexible: title, trailing: [replacement] + [unpair].compactMap { $0 })
            }
            let detail = result?.detail ?? (current?.warning == true ? current?.detail : nil)
            let shown = detail?.isEmpty == false
            let height = shown ? max(14, label.frame.height) : (reservesLine ? 14 : 0)
            let delta = height - label.frame.height
            if delta != 0 {
                reserveSpace(delta, below: card.frame.maxY)
                card.frame.size.height += delta
                if let scroll = enclosingScrollView {
                    frame.size.height = documentHeight(for: scroll.contentSize.height)
                }
            }
            label.frame = NSRect(x: 44, y: card.bounds.height - 32 - height, width: card.bounds.width - 58, height: height)
            guard shown, let detail else { label.removeFromSuperview(); return }
            if label.stringValue != detail || label.superview == nil {
                let wraps = measureWrappedHeight(detail, width: label.frame.width, font: .systemFont(ofSize: 10.5)) <= height
                label.maximumNumberOfLines = wraps ? 0 : 1
                label.lineBreakMode = wraps ? .byWordWrapping : .byTruncatingTail
                label.stringValue = detail
                label.toolTip = detail
            }
            label.textColor = channelDetailColor(current, result: result)
            if label.superview == nil { card.addSubview(label) }
        }
    }

    func refreshMountedActions() {
        actionRefreshes.forEach { $0() }
    }

    enum Action { case saveGateway, savePersonal, pair, test }

    func submit(_ actionKind: Action, channel id: String) {
        guard let companion, canAct(in: companion), let channel = currentChannel(id, in: companion) else { return }
        var action: [String: Any] = ["hub": hub, "channel_id": id]
        switch actionKind {
        case .saveGateway, .savePersonal:
            let scope = actionKind == .saveGateway ? "hub" : "user"
            guard saveAllowed(channel, scope: scope, in: companion) else { return }
            let op = scope == "hub" ? "save_hub_service" : "channel_save"
            guard !companion.channelSavePending(op, hub: hub, channel: id, scope: scope) else { return }
            action["op"] = op
            action["values"] = candidate(channel, scope: scope, in: companion).values
            if scope == "hub" {
                action["scope"] = scope
                if channel.supports_outbound_only == true {
                    let draft = companion.settingsChannels.editors[editorKey(id, in: companion)]?.deliveryMode
                    action["inbound_mode"] = (draft ?? channel.projectedDeliveryMode).rawValue
                }
            } else {
                action["enabled"] = true
                if let service = channel.service_identity, !service.isEmpty { action["expected_service_identity"] = service }
            }
        case .pair:
            guard channel.hub_ready == true, channel.can_pair == true,
                  !companion.isPending("channel_pair", hub: hub, target: id) else { return }
            action["op"] = "channel_pair"
            action["values"] = candidate(channel, scope: "user", in: companion).values
        case .test:
            guard testBlockReason(channel, in: companion) == nil, !companion.isPending("channel_test", hub: hub, target: id) else { return }
            action["op"] = "channel_test"
            action["values"] = candidate(channel, in: companion).values
        }
        companion.emit(action)
        if companion.mountedChannelsSettings === self { refreshMountedActions() }
    }

    fileprivate enum ResetIntent {
        case clearService, unpair

        var operation: String { self == .clearService ? "disconnect_human_channel" : "channel_unpair" }
        var title: String { self == .clearService ? "Clear Service" : "Unpair" }

        func allowed(_ row: ChannelSetupItem, _ app: Companion) -> Bool {
            !app.draftEditFenceActive && row.channel_authority != nil &&
                (self == .clearService ? row.can_clear_hub == true : row.can_unpair == true)
        }
    }

    fileprivate func confirmReset(_ intent: ResetIntent, channel id: String) {
        guard let companion, let window = companion.settingsPanel,
              companion.mountedChannelsSettings === self, companion.settingsVisible,
              companion.activeSettingsTab == .channels, companion.mountedUpdates == nil, canAct(in: companion),
              let row = currentChannel(id, in: companion), intent.allowed(row, companion),
              let captured = row.channel_authority else { return }
        let serviceIdentity = row.service_identity
        let account = companion.channelsPresentation(hub: hub).user
        let target = "\(row.display_name) on \(hub)"
        let scope = intent == .clearService
            ? "Clear the shared service configuration for \(target) for everyone on this Hub. The service stops until configured again. Personal bindings are kept."
            : "Remove the personal binding for @\(account) from \(target). The shared Hub service and other accounts are not changed."
        let hub = self.hub
        companion.presentConfirmationSheet(companion.makeConfirmationAlert(title: "\(intent.title): \(target)?",
            detail: scope, confirm: intent.title, destructive: true), over: window) { [weak companion] confirmed in
            guard let companion, confirmed, companion.settingsVisible,
                  companion.activeSettingsTab == .channels, companion.mountedUpdates == nil,
                  let mounted = companion.mountedChannelsSettings, mounted.hub == hub, mounted.canAct(in: companion), !companion.isPending(intent.operation, hub: hub, target: id),
                  let current = mounted.currentChannel(id, in: companion), intent.allowed(current, companion),
                  current.channel_authority == captured, current.service_identity == serviceIdentity else { return }
            companion.emit(["op": intent.operation, "hub": hub, "channel_id": id,
                            "reset_hub": intent == .clearService, "reset_user": intent == .unpair,
                            "expected_authority": captured.wireValue,
                            "expected_service_identity": serviceIdentity as Any? ?? NSNull()])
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
    let inventoryLoaded: Bool
    let readyReuseSources: Set<String>
    let error: String?
    let editors: [String: ChannelUiState]
    let feedbackDeadlines: [TransientFeedbackStore.Key: Date]
    let user: String
    let principalID: String?
    let paused: Bool
    let ackOnDelivery: Bool
    let attachments: [ChannelAttachment]
    let readiness: HubReadiness
    let representedAuthDiagnostic: String?
    let signingIn: Bool
    let current: Bool
    let scope: String
    let revision: Int
    let scopeListener: String?

    var visibleChannels: [ChannelSetupItem] {
        inventory.filter { $0.can_configure_hub == true || $0.hub_ready == true || $0.can_unpair == true }
    }

    func representsBanner(_ diagnostic: Companion.Diagnostic) -> Bool {
        // A post-commit warning belongs to its receipt, even if a projection
        // happens to carry the same text. Leave it in the amber Settings banner.
        guard let owner = diagnostic.owner, owner.requestID == nil, !diagnostic.advisory,
              owner.scope.hub == hub, owner.hub.isEmpty || owner.hub == hub else { return false }
        let text = diagnostic.message.trimmedWhitespace
        return representsStatus(text) || inventoryDiagnostic == text ||
            visibleChannels.contains { $0.warning == true && $0.detail == text }
    }

    var inventoryDiagnostic: String? {
        guard let error, !error.isEmpty else { return nil }
        return representsStatus(error.trimmedWhitespace) ? nil : error
    }

    private func representsStatus(_ text: String) -> Bool {
        let summary = statusSummary
        return [summary.text, summary.tooltip, readiness.label, representedAuthDiagnostic].contains(text) ||
            (readiness.requiresAuthentication && text == readiness.detail)
    }

    var statusSummary: (text: String, tooltip: String, color: NSColor) {
        if current {
            let delivery = inboxDeliveryDetail(attachments)
            return (delivery.summary, delivery.tooltip, paused ? CitoPalette.warningText : CitoPalette.successText)
        }
        switch readiness {
        case .connected: return ("Waiting for inbox status…", "Waiting for inbox status…", CitoPalette.warningText)
        case .offline(let detail):
            // If the inventory reports the same failure, keep it readable in the inbox summary.
            let unavailable = readiness.availabilityLabel
            let text = detail == error ? (detail ?? unavailable) : unavailable
            return (text, detail ?? text, readiness.color)
        default:
            let text = readiness.availabilityLabel
            return (text, readiness.requiresAuthentication ? readiness.labelAndDetail : text, readiness.color)
        }
    }
}

struct PairingClipboard {
    let editor: String
    let text: String
    let changeCount: Int
}

extension Companion {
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
        channelReadinessRow(hub)?.readiness ?? .offline(nil)
    }

    private func channelReadinessRow(_ hub: String) -> Hub? {
        let config = settings?.hubs.first { $0.name == hub }
        let live = hubs.first { $0.name == hub }
        // A state-only loss of readiness must veto a cached Settings projection.
        if let config, !config.enabled { return config }
        if let live, live.readiness != .connected { return live }
        if let config, let principal = live?.authenticatedPrincipal, config.authenticatedPrincipal != principal { return nil }
        return config ?? live
    }

    private func normalizedChannelFieldValue(_ raw: String?, type: String) -> String {
        let value = raw ?? ""
        guard type == "boolean" else { return value }
        return value.trimmedWhitespace.lowercased() == "true" ? "true" : "false"
    }

    func channelsPresentation(hub target: String? = nil) -> ChannelsPresentation {
        let hub = target ?? effectiveChannelHub
        let metadata = channelHubMetadata(hub)
        let runtimeHub = hubs.first { $0.name == hub }
        let inventory = settingsChannels.inventory[hub] ?? []
        let user = metadata?.user ?? "local"
        let readinessRow = channelReadinessRow(hub)
        let readiness = readinessRow?.readiness ?? .offline(nil)
        let scopeEnabled = metadata?.supports_workspace_scope == true && metadata?.human_can_set_scope == true
        let editors = settingsChannels.editors.filter { $0.key.hasPrefix("\(hub)|\(channelPrincipal(for: hub))|") }
        var feedbackDeadlines: [TransientFeedbackStore.Key: Date] = [:]
        for editor in editors.keys {
            for key in [TransientFeedbackStore.Key(.channelPair, editor),
                        channelSaveFeedbackKey(editor, scope: "user"), channelSaveFeedbackKey(editor, scope: "hub")] {
                feedbackDeadlines[key] = feedback.deadline(key)
            }
        }
        let reuseSources = Set(inventory.compactMap { $0.reusable_binding?.source_hub })
        return ChannelsPresentation(hub: hub, enabledHubs: enabledChannelHubs, inventory: inventory,
            inventoryLoaded: settingsChannels.inventory[hub] != nil, readyReuseSources: reuseSources.filter { channelHubReadiness($0) == .connected }, error: settingsChannels.errors[hub], editors: editors, feedbackDeadlines: feedbackDeadlines,
            user: user, principalID: metadata?.principal_id, paused: metadata?.human_paused ?? false,
            ackOnDelivery: metadata?.human_ack_on_delivery ?? runtimeHub?.human_ack_on_delivery ?? true,
            attachments: metadata?.attachments ?? [], readiness: readiness,
            representedAuthDiagnostic: readiness.requiresAuthentication ? readinessRow?.diagnostic : nil,
            signingIn: hubSignInPending(hub),
            current: readiness == .connected && metadata?.human_state_status == "current" &&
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
        if value.channels != nil || value.channel_inventory_error != nil {
            settingsChannels.errors[target] = value.channel_inventory_error
        }
        if value.channels?.isEmpty != false, previousChannels?.isEmpty != false,
           let error = value.channel_inventory_error, !error.isEmpty {
            settingsChannels.failedSubscription = (target, error)
        }
        guard let channels = value.channels else { return }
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
            if ui.deliveryMode == channel.projectedDeliveryMode { ui.deliveryMode = nil }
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

    func channelSavePending(_ op: String, hub: String, channel: String, scope: String) -> Bool {
        pendingControls.values.contains { pending in
            guard pending.op == op && pending.hub == hub && pending.target == channel,
                  pending.channelEditor == channelEditorKey(hub: hub, channel: channel), let sent = pending.channelSave, sent.scope == scope else { return false }
            let row = settingsChannels.inventory[hub]?.first { $0.id == channel }
            let ui = pending.channelEditor.flatMap { settingsChannels.editors[$0] }
            if let mode = sent.deliveryMode, (ui?.deliveryMode ?? row?.projectedDeliveryMode) != mode { return false }
            let fields = row?.fields ?? []
            let drafts = ui?.drafts ?? [:]
            return fields.filter { $0.scope == scope }.allSatisfy { field in
                let draft = drafts[channelDraftKey(scope: field.scope, key: field.key)]
                return normalizedChannelFieldValue(draft ?? field.value, type: field.type) ==
                    normalizedChannelFieldValue(sent.values[field.key] ?? field.value, type: field.type)
            }
        }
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
        guard effectiveChannelHub == inbox.hub, current.current, current.principalID == inbox.principalID,
              current.user == inbox.user, current.revision == inbox.revision, !inboxUpdatePending(hub: inbox.hub) else { return }
        var action: [String: Any] = ["op": "human_inbox_update", "hub": inbox.hub, "expected_control_revision": inbox.revision]
        action["principal_id"] = inbox.principalID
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
        let divider = roundedView(NSRect(x: 0, y: 0, width: bar.bounds.width, height: 1), radius: 0,
                                   color: .labelColor.withAppearanceAlpha(0.08))
        divider.autoresizingMask = [.width]
        bar.addSubview(divider)
        let x = inset + 34
        let picker = InventoryPicker(frame: NSRect(x: x, y: (height - 24) / 2, width: bar.bounds.width - x - inset, height: 24),
            id: "channel_hub_picker", label: "Settings Hub",
            choices: hubs.map { .init($0, $0) }, selected: renderedHub) { [weak self] name in
            guard let self, effectiveChannelHub != name, enabledChannelHubs.contains(name) else { return }
            disarmSettingsConfirmations()
            settingsChannels.selectedHub = name
            emit(["op": "open_settings", "hub": name])
            rebuildSettingsPanel(preservingEditor: false, tabs: [.channels])
        }
        picker.autoresizingMask = [.width]
        bar.addSubview(picker)
        root.addSubview(bar)
    }

    private func makeInboxScopeControl(id: String, inbox: ChannelsPresentation, enabled: Bool, pending: Bool) -> MenuControl {
        let workspace = inbox.scope == "workspace"
        let choices = [("self", "Only Me", "lock", "Your own sessions and Macs on '\(inbox.hub)'"),
                       ("workspace", "Everyone", "person.2", "Any signed-in member on this Hub can find and message you")]
        let (_, title, symbol, detail) = choices[workspace ? 1 : 0]
        let scope = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 22), leadingSymbol: symbol, radius: 11, paddingX: 18)
        let selected = inbox.scope
        let menu = NSMenu()
        menu.autoenablesItems = false
        for (value, title, _, subtitle) in choices {
            let item = ActionMenuItem(title: title, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
            item.target = item
            item.representedObject = value
            item.state = value == inbox.scope ? .on : .off
            item.isEnabled = enabled
            item.toolTip = subtitle
            if #available(macOS 14.4, *) { item.subtitle = subtitle }
            item.selected = { [weak self, weak scope] in
                guard let self, let scope, scope.window != nil, scope.isEnabled, !scope.isHiddenOrHasHiddenAncestor,
                      settingsVisible, value != selected, channelsPresentation(hub: inbox.hub).scopeListener == id else { return }
                updateInbox(scope: value, from: inbox)
            }
            menu.addItem(item)
        }
        scope.identifier = NSUserInterfaceItemIdentifier("scope:\(id)")
        scope.isEnabled = enabled
        scope.toolTip = "\(title) — \(detail). Choose who can find and message your inbox."
        scope.menu = menu
        scope.reservedTitles = choices.map { ($0.1, $0.2) } + [("Updating…", nil)]
        scope.frame.size.width = scope.reservedWidth
        if pending { scope.setPending("Updating…") }
        let chevron = NSImageView(frame: NSRect(x: scope.bounds.width - 17, y: 7, width: 9, height: 8))
        chevron.image = NSImage(systemSymbolName: "chevron.down", accessibilityDescription: nil)
        chevron.isHidden = pending
        scope.addSubview(chevron)
        scope.accessorySymbolView = chevron
        scope.label.alignment = .left
        scope.layoutContents()
        if workspace && !pending, let icon = scope.leadingSymbolView {
            icon.symbolConfiguration = NSImage.SymbolConfiguration(paletteColors: [CitoPalette.infoText])
        }
        scope.pressed = { [weak self, weak scope] in
            guard self?.headless == false, let scope else { return }
            menu.popUp(positioning: nil, at: .zero, in: scope)
        }
        return scope
    }

    fileprivate func makeInboxBar(_ inbox: ChannelsPresentation, frame: NSRect) -> NSView {
        let inboxHub = inbox.hub
        let inboxPaused = inbox.paused
        let pausePending = isPending("human_inbox_update", hub: inboxHub, target: "paused")
        let scopePending = isPending("human_inbox_update", hub: inboxHub, target: "scope")
        let inboxEnabled = inbox.current && !inboxUpdatePending(hub: inboxHub) && effectiveChannelHub == inboxHub
        let delivery = inbox.statusSummary
        let pausedAppearance = inbox.current && inboxPaused
        let inboxBar = roundedView(frame, radius: CitoMetrics.cardRadius,
            color: pausedAppearance ? CitoPalette.warningSurface : CitoPalette.channelCardFill,
            border: pausedAppearance ? CitoPalette.warningBorder : CitoPalette.channelCardBorder)
        inboxBar.autoresizingMask = [.width, .minYMargin]
        inboxBar.identifier = NSUserInterfaceItemIdentifier("inbox_control_bar")
        let dot = roundedView(NSRect(x: 12, y: 30, width: 6, height: 6), radius: 3,
            color: delivery.color)
        dot.identifier = NSUserInterfaceItemIdentifier("inbox_control_dot")
        inboxBar.addSubview(dot)
        let inboxTitle = textLabel("Inbox · @\(inbox.user)", .zero, size: 11, weight: .semibold)
        inboxTitle.identifier = NSUserInterfaceItemIdentifier("inbox_control_title")
        let inboxContext = "\(inboxTitle.stringValue) on \(inboxHub)"
        inboxTitle.toolTip = inboxTitle.stringValue
        inboxTitle.setAccessibilityLabel(inboxPaused ? inboxContext + " (Paused)" : inboxContext)
        inboxTitle.lineBreakMode = .byTruncatingMiddle
        let inboxDetail = textLabel(delivery.text, .zero, size: 10, color: pausedAppearance || !inbox.current ? delivery.color : CitoPalette.secondaryText)
        inboxDetail.identifier = NSUserInterfaceItemIdentifier("inbox_control_summary")
        inboxDetail.toolTip = delivery.tooltip
        inboxDetail.setAccessibilityLabel(inbox.readiness.requiresAuthentication ? delivery.tooltip : delivery.text)
        inboxDetail.maximumNumberOfLines = 1
        inboxDetail.lineBreakMode = .byTruncatingTail
        inboxDetail.cell?.wraps = false
        inboxBar.addSubview(inboxTitle); inboxBar.addSubview(inboxDetail)
        let resumeInboxTitle = "Resume Inbox", pauseInboxTitle = "Pause Inbox"
        let resumingInboxTitle = "Resuming…", pausingInboxTitle = "Pausing…"
        let inboxToggle = MenuControl(inboxPaused ? resumeInboxTitle : pauseInboxTitle,frame:NSRect(x:0,y:22,width:0,height:22))
        inboxToggle.reservedTitles = [resumeInboxTitle, pauseInboxTitle, resumingInboxTitle, pausingInboxTitle].map { ($0, nil) }
        inboxToggle.identifier = NSUserInterfaceItemIdentifier("toggle_inbox")
        inboxToggle.isEnabled = inboxEnabled
        inboxToggle.toolTip = inboxPaused ? "Resume your Hub inbox on \(inboxHub) across all devices and external channels" : "Pause your Hub inbox on \(inboxHub) across all devices and external channels; individual destinations stay paired"
        inboxToggle.pressed = { [weak self] in self?.updateInbox(paused: !inboxPaused, from: inbox) }
        if inbox.current && pausePending { inboxToggle.setPending(inboxPaused ? resumingInboxTitle : pausingInboxTitle) }
        inboxBar.addSubview(inboxToggle)
        var inboxActions: [NSView] = []
        if let recovery = inbox.readiness.recovery {
            let id = recovery.hubAction != nil ? "sign_in_inbox" : recovery == .editHub ? "edit_inbox_hub" : "open_inbox_hub_settings"
            let button = makeHubRecoveryControl(hub: inboxHub, recovery: recovery, id: id,
                frame: NSRect(x: 0, y: 0, width: 0, height: 22), from: .settings) { [weak self] in
                    self?.effectiveChannelHub == inboxHub && self?.channelHubReadiness(inboxHub).recovery == recovery
                }
            button.isEnabled = button.isEnabled && effectiveChannelHub == inboxHub
            inboxBar.addSubview(button); inboxActions.append(button)
        }
        if inbox.readiness.recovery == nil, let hub = channelHubMetadata(inboxHub), hub.auth_mode != "oidc" {
            let edit = makeHubRecoveryControl(hub: inboxHub, recovery: .editHub, id: "edit_inbox_handle",
                frame: NSRect(x: 0, y: 0, width: 0, height: 22), from: .settings) { [weak self] in
                    self?.effectiveChannelHub == inboxHub && self?.draftEditFenceActive == false
                }
            edit.clearFeedback(title: "Edit Username…", accessibilityLabel: "Edit Inbox Username")
            edit.isEnabled = !draftEditFenceActive
            inboxBar.addSubview(edit); inboxActions.append(edit)
        }
        if inbox.current, let id = inbox.scopeListener {
            let scope = makeInboxScopeControl(id: id, inbox: inbox, enabled: inboxEnabled, pending: scopePending)
            inboxBar.addSubview(scope); inboxActions.append(scope)
        }
        inboxActions.append(inboxToggle)
        layoutBar(in: inboxBar, y: (frame.height - 22) / 2, height: 22, trailing: inboxActions)
        let textRight = inboxActions[0].frame.minX - 10
        inboxTitle.frame = NSRect(x: 24, y: 26, width: textRight - 24, height: 14)
        inboxTitle.autoresizingMask = [.width]
        inboxDetail.frame = NSRect(x: 12, y: 10, width: textRight - 12, height: 13)
        inboxDetail.autoresizingMask = [.width]
        return inboxBar
    }

    func buildChannelsTab(in scroll: NSScrollView, renderedHub: String) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = scroll.contentSize.width - 2 * inset
        let stratumWidth = cardWidth - 24
        let stratumTextWidth = stratumWidth - 24
        let allowance = settingsScrollerAllowance(scroll)
        let inbox = channelsPresentation(hub: renderedHub)
        let resolvedChannels = inbox.inventory
        let inventoryStale = inbox.readiness != .connected || !(inbox.error ?? "").isEmpty
        let visibleChannels = inbox.visibleChannels
        let channelsView = ChannelsSettingsView(hub: renderedHub, authority: channelHubMetadata(renderedHub), channels: resolvedChannels, companion: self)
        channelsView.frame.size.width = scroll.contentSize.width
        channelsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.channels.scrollId)
        let inboxHeight = CitoMetrics.inboxCardHeight
        let inboxBar = makeInboxBar(inbox, frame: NSRect(x: inset, y: channelsView.bounds.height - 4 - inboxHeight, width: cardWidth, height: inboxHeight))
        channelsView.addSubview(inboxBar)

        let ackTitle = "Mark read when delivered to an external channel"
        let ack = SettingsCheckbox(title: ackTitle, target: channelsView,
                                   action: #selector(ChannelsSettingsView.toggleInboxAcknowledgement(_:)))
        ack.identifier = NSUserInterfaceItemIdentifier("inbox_ack_on_delivery")
        ack.toolTip = "Mark an inbox message read after all eligible external deliveries settle and at least one succeeds. This does not mark earlier messages read."
        ack.setAccessibilityLabel(ackTitle)
        ack.state = inbox.ackOnDelivery ? .on : .off
        ack.isEnabled = inbox.current && !inboxUpdatePending(hub: renderedHub)
        ack.frame.origin = NSPoint(x: inboxBar.frame.minX + CitoMetrics.cardInset,
                                   y: inboxBar.frame.minY - 4 - ack.frame.height)
        channelsView.addSubview(ack)

        let headingHeight: CGFloat = 14
        let section = textLabel("EXTERNAL CHANNELS", NSRect(x: inset, y: ack.frame.minY - 10 - headingHeight, width: cardWidth, height: headingHeight),
                                size: 10, weight: .semibold, color: CitoPalette.secondaryText)
        section.identifier = NSUserInterfaceItemIdentifier("external_channels_heading")
        section.autoresizingMask = [.width]
        channelsView.addSubview(section)
        var cursorY = section.frame.minY - 5

        let inventoryNotice: String?
        if inbox.error != nil { inventoryNotice = nil }
        else if !inbox.inventoryLoaded { inventoryNotice = "Loading external channels…" }
        else if resolvedChannels.isEmpty { inventoryNotice = "No external channel plugins are available on this Hub." }
        else if !resolvedChannels.contains(where: { $0.can_configure_hub == true || $0.hub_ready == true }) {
            inventoryNotice = "Not yet enabled by Hub administrator"
        } else { inventoryNotice = nil }
        if let message = inventoryNotice {
            let height = max(16, measureWrappedHeight(message, width: cardWidth - allowance, font: .systemFont(ofSize: 11)))
            let notice = textLabel(message, NSRect(x:inset,y:cursorY-height-6,width:cardWidth,height:height),size:11,color:CitoPalette.secondaryText)
            notice.autoresizingMask = [.width]
            notice.identifier = NSUserInterfaceItemIdentifier("channels_managed_notice")
            notice.maximumNumberOfLines = 0; notice.lineBreakMode = .byWordWrapping
            channelsView.addSubview(notice); cursorY -= height + 12
        }
        var chCursorY: CGFloat = cursorY
        for ch in visibleChannels {
            let visibleFields = ch.fields.filter { $0.hidden != true }
            let channelKey = channelEditorKey(hub: renderedHub, channel: ch.id)
            let channelUi = inbox.editors[channelKey] ?? ChannelUiState()
            let instruction = channelUi.pairingInstruction
            let instructionFont = NSFont.monospacedSystemFont(ofSize: 10.5, weight: .semibold)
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
            let isOutboundOnly = ch.inbound_mode == ChannelDeliveryMode.outboundOnly.rawValue
            let deliveryModeHeight: CGFloat = hubGatewayExpanded && ch.supports_outbound_only == true ? 30 : 0
            let personalCollapsed = isPersonalChannelCollapsed(ch, ui: channelUi)
            let reusableBinding = !personalCollapsed && gatewayActive && instruction.isEmpty && !manualExpanded ? ch.reusable_binding : nil
            let showPersonalGuide = !hubGatewayExpanded && gatewayActive && !ch.configured
            let showGuide = hubGatewayExpanded || showPersonalGuide
            let guideH: CGFloat = showGuide && !guide.isEmpty ? max(13, measureWrappedHeight(guide, width: stratumTextWidth - allowance, font: .systemFont(ofSize: 10))) : 0
            let guideURL = showGuide ? ch.setupGuideUrl : nil
            let guideLinkHeight: CGFloat = guideURL == nil ? 0 : 26
            let guideSpace = guideH + guideLinkHeight
            let personalGuideSpace = showPersonalGuide ? guideSpace : 0
            let currentUser = inbox.user
            let gatewayHasClear = hubGatewayExpanded && ch.can_clear_hub == true
            let serviceLabel = ch.service_label.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 }
            let delivery = isOutboundOnly ? (service == .readOnly ? "Outbound Only · Alerts only" : "Alerts only") : "Replies enabled"
            let hubTitleText = service == .editor ? "Hub Service" : "\(serviceLabel ?? "Hub Service") · \(delivery)"
            let badge = service.badge(ch, connected: !inventoryStale)
            let (gatewayText, gatewayColor, gatewayFilled) = badge ?? ("", CitoPalette.secondaryText, false)
            let gatewayStatus = statusLabel(gatewayText, frame: hubServiceStatusFrame, color: gatewayColor, filled: gatewayFilled, size: 9)
            let titleWidth = stratumWidth - 2 * CitoMetrics.cardInset
            let clearTitle = ch.service_clear_label ?? "Clear Service"
            let clearingTitle = "Clearing…"
            let hubStratumH: CGFloat = !showHubStratum ? 0 : hubGatewayExpanded
                ? 62 + guideSpace + hubFieldsH + deliveryModeHeight : 36
            let collapsedSummary = "Paired · \(ch.display_label ?? userFields.first?.value ?? "")"
            let confirmedSummary = collapsedSummary + " · ✓ Saved"
            let collapsedSummaryHeight = max(16, measureWrappedHeight(confirmedSummary, width: stratumTextWidth - allowance, font: .systemFont(ofSize: 10)))
            // Only a configured account has header actions above the fields.
            let userHeaderHeight: CGFloat = ch.configured ? 64 : 32
            let userStratumH: CGFloat = !gatewayActive ? 0 : (personalCollapsed ? 44 + collapsedSummaryHeight : userHeaderHeight + personalGuideSpace + userFieldsH + (instructionHeight > 0 ? instructionHeight + 34 : 0) + 34)
            let channelResult = channelTestResult(ch, ui: channelUi)
            let showDetail = ch.warning == true || channelResult != nil
            let detail = channelResult?.detail ?? ch.detail
            // Keep one diagnostic line available while an editor is mounted.
            let canFocusEditor = (hubGatewayExpanded && !hubFields.isEmpty) ||
                (!personalCollapsed && !formFields.isEmpty) || !instruction.isEmpty
            let detailHeight = showDetail ? max(14, measureWrappedHeight(detail, width: cardWidth - 58 - allowance, font: .systemFont(ofSize: 10.5))) : (canFocusEditor ? 14 : 0)
            let headerHeight: CGFloat = 38 + detailHeight
            let cardHeight: CGFloat = headerHeight + hubStratumH + (showHubStratum && gatewayActive ? CitoMetrics.gap : 0) + userStratumH + 8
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

            let chTitle = textLabel(ch.display_name, NSRect(x: 44, y: cardHeight - 26, width: 180, height: 16), size: 12.5, weight: .semibold)
            chTitle.lineBreakMode = .byTruncatingMiddle; chTitle.toolTip = ch.display_name
            chTitle.identifier = NSUserInterfaceItemIdentifier("settings_channel_title")
            chCard.addSubview(chTitle)
            let (chStatusText, chStatusColor, filled) = channelStatus(ch, testFailed: channelResult?.tone == .failure, connected: !inventoryStale)
            let chStatusLabel = statusLabel(chStatusText,frame:NSRect(x:240,y:cardHeight-26,width:226,height:16),color:chStatusColor,filled:filled)
            chStatusLabel.identifier = NSUserInterfaceItemIdentifier("settings_channel_status:\(ch.id)")
            chCard.addSubview(chStatusLabel)
            var headerActions: [NSView] = [chStatusLabel]

            let chDetail = textLabel("", NSRect(x: 0, y: 0, width: 0, height: detailHeight), size: 10.5)
            chDetail.cell?.wraps = true
            chDetail.autoresizingMask = [.width]
            chDetail.identifier = NSUserInterfaceItemIdentifier("settings_channel_detail:\(ch.id)")
            channelsView.bindCard(chCard, detail: chDetail, channel: ch.id, reservesLine: canFocusEditor)
            let chId = ch.id

            let hubStratum = roundedView(NSRect(x:12,y:8+userStratumH+(gatewayActive ? 6 : 0),width:stratumWidth,height:hubStratumH),radius:8,
                color:.labelColor.withAppearanceAlpha(0.035),border:nil)
            hubStratum.autoresizingMask = [.width]
            hubStratum.identifier=NSUserInterfaceItemIdentifier("stratum_hub:\(ch.id)")
            var gatewayTop: [MenuControl] = [], gatewayLeading: [MenuControl] = [], gatewayTrailing: [MenuControl] = []
            var personalActions: [MenuControl] = [], pairingActions: [MenuControl] = []
            let titleRoom = titleWidth - allowance - (service == .summary ? MenuControl.intrinsicWidth("Manage Service…", paddingX: 7) + CitoMetrics.gap : 0)
                - (badge == nil ? 0 : gatewayStatus.frame.width + CitoMetrics.gap)
            let compactTitle = compactAddressLabel(hubTitleText, maxWidth: titleRoom - 6, font: .systemFont(ofSize: 10.5, weight: .semibold), paddingX: 0, leadingSymbol: nil)
            let hubTitle=textLabel(compactTitle,NSRect(x:0,y:0,width:titleWidth,height:14),size:10.5,weight:.semibold,color:CitoPalette.secondaryText)
            hubTitle.lineBreakMode = .byTruncatingMiddle
            hubTitle.identifier=NSUserInterfaceItemIdentifier("stratum_hub_title:\(ch.id)")
            hubTitle.toolTip = hubTitleText
            hubStratum.addSubview(hubTitle)
            gatewayStatus.identifier=NSUserInterfaceItemIdentifier("stratum_hub_status:\(ch.id)")
            gatewayStatus.isHidden = badge == nil
            hubStratum.addSubview(gatewayStatus)
            if gatewayHasClear {
                let clear=MenuControl(clearTitle,frame:NSRect(x:0,y:7,width:0,height:22),radius:6,paddingX:7)
                clear.label.font = .systemFont(ofSize: 10.5)
                clear.reservedTitles = [(clearTitle, nil), (clearingTitle, nil)]
                clear.style = .destructiveHover
                clear.identifier=NSUserInterfaceItemIdentifier("clear_channel_service:\(ch.id)")
                clear.pressed = { [weak channelsView] in channelsView?.confirmReset(.clearService, channel: chId) }
                channelsView.bindAction(clear, channel: chId, operation: ChannelsSettingsView.ResetIntent.clearService.operation, pendingTitle: clearingTitle,
                                        allows: ChannelsSettingsView.ResetIntent.clearService.allowed)
                hubStratum.addSubview(clear)
                gatewayLeading.append(clear)
            }
            let userStratum=roundedView(NSRect(x:12,y:8,width:stratumWidth,height:userStratumH),radius:8,
                color:.labelColor.withAppearanceAlpha(0.035),border:nil)
            userStratum.autoresizingMask = [.width]
            userStratum.identifier=NSUserInterfaceItemIdentifier("stratum_user:\(ch.id)")
            let userTitle=textLabel("Your Personal Account (@\(currentUser))",NSRect(x:12,y:userStratumH-21,width:stratumTextWidth,height:13),size:9.5,weight:.bold,color:CitoPalette.secondaryText)
            userTitle.lineBreakMode = .byTruncatingMiddle; userTitle.toolTip = userTitle.stringValue
            userTitle.autoresizingMask = [.width]
            userTitle.identifier=NSUserInterfaceItemIdentifier("stratum_user_title:\(ch.id)")
            if !personalCollapsed { userStratum.addSubview(userTitle) }
            if showGuide {
                let container = showPersonalGuide ? userStratum : hubStratum
                let top = showPersonalGuide ? userStratumH - userHeaderHeight : hubStratumH - 30
                if guideH > 0 {
                    let box = textLabel(guide, NSRect(x: 12, y: top - guideH, width: stratumTextWidth, height: guideH),
                        size: 10, color: CitoPalette.secondaryText)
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
            for (container, fields, top) in [(hubStratum,hubGatewayExpanded ? hubFields : [],hubStratumH-34-guideSpace),(userStratum,gatewayActive && !personalCollapsed ? formFields : [],personalFieldsTop)] {
                let labelW = max(56, min(110, (fields.map { ceil(measureTextWidth($0.label, font: .systemFont(ofSize: 11, weight: .medium))) }.max() ?? 56) + 6))
                let inputX = 12 + labelW + 10
                let inputW = container.bounds.width - 12 - inputX
                var fieldY=top-22
                for f in fields {
                    let fieldId="channel_field:\(ch.id):\(f.key)"
                    let labelView=textLabel(f.label,NSRect(x:12,y:fieldY+3,width:labelW,height:15),size:11,weight:.medium)
                    labelView.toolTip=f.label; container.addSubview(labelView)
                    let initialVal = channelsView.fieldText(channel: ch, schema: f, in: self)
                    if f.type == "boolean" {
                        let toggle = SettingsCheckbox(title: "", target: channelsView, action: #selector(ChannelsSettingsView.toggleBooleanField(_:)))
                        toggle.frame = NSRect(x: inputX, y: fieldY + 2, width: 22, height: 18)
                        toggle.identifier = NSUserInterfaceItemIdentifier(fieldId)
                        toggle.setAccessibilityLabel(f.label)
                        toggle.toolTip = f.help_text
                        toggle.state = initialVal.trimmedWhitespace.lowercased() == "true" ? .on : .off
                        toggle.isEnabled = !draftEditFenceActive && !inventoryStale
                        container.addSubview(toggle)
                    } else {
                        let inputField=makeEditableField(fieldId,frame:NSRect(x:inputX,y:fieldY,width:inputW,height:22),placeholder:f.type=="secret" && f.configured ? (f.configured_placeholder ?? "•••••••• (Saved — enter new value to replace)") : f.placeholder,value:initialVal,secret:f.type=="secret",accessibilityLabel:f.label)
                        inputField.autoresizingMask = [.width]
                        inputField.delegate = channelsView
                        inputField.toolTip=f.help_text; container.addSubview(inputField)
                    }
                    fieldY-=26
                }
            }
            if showHubStratum { chCard.addSubview(hubStratum) }
            if gatewayActive { chCard.addSubview(userStratum) }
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
                    let save = MenuControl(ch.serviceSaveTitle,frame:NSRect(x:304,y:6,width:140,height:24))
                    save.identifier=NSUserInterfaceItemIdentifier("save_hub_service:\(ch.id)"); save.style = .prominent
                    save.reservedTitles = [ch.serviceSaveTitle, "Saving…", "✓ Saved"].map { ($0, nil) }
                    save.pressed = { [weak channelsView] in channelsView?.submit(.saveGateway, channel: chId) }
                    if !hubFields.isEmpty || ch.supports_outbound_only == true {
                        hubStratum.addSubview(save); gatewayTrailing.append(save)
                    }
                    if gatewayActive {
                        let cancel=MenuControl("Cancel",frame:NSRect(x:232,y:6,width:66,height:24))
                        cancel.isEnabled = !draftEditFenceActive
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
                    edit.label.font = .systemFont(ofSize: 10.5)
                    edit.toolTip = ch.service_change_label ?? "Manage Service…"
                    edit.identifier=NSUserInterfaceItemIdentifier("edit_hub_service:\(ch.id)")
                    edit.pressed={ [weak self] in guard let self else { return }; settingsChannels.editors[channelKey, default: ChannelUiState()].editingGateway = true; rebuildSettingsPanel(revealChannel: chId) }
                    channelsView.bindAction(edit, channel: chId) { row, ui in !ui.draftEditFenceActive && row.can_configure_hub == true }
                    hubStratum.addSubview(edit); gatewayTop.insert(edit, at: 0)
                }
            }
            if deliveryModeHeight > 0 {
                let selected = channelUi.deliveryMode ?? ch.projectedDeliveryMode
                let pills = ChannelDeliveryMode.allCases.map { mode in
                    let pill = MenuControl(mode.title, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(mode.title), height: 22))
                    pill.identifier = NSUserInterfaceItemIdentifier("channel_delivery_mode:\(ch.id):\(mode.rawValue)")
                    pill.pressed = { [weak self, weak channelsView] in
                        guard let self, channelsView?.ownsAuthority(in: self) == true else { return }
                        settingsChannels.editors[channelKey, default: ChannelUiState()].deliveryMode = mode == ch.projectedDeliveryMode ? nil : mode
                        feedback.expire(channelSaveFeedbackKey(channelKey, scope: "hub"))
                        channelsView?.refreshSaveControl(channel: chId, scope: "hub")
                    }
                    channelsView.bindAction(pill, channel: chId) { row, ui in
                        !ui.draftEditFenceActive && !ui.isPending("save_hub_service", hub: renderedHub, target: chId) &&
                            row.can_configure_hub == true && row.supports_outbound_only == true
                    }
                    return pill
                }
                SegmentBar.mount(in: hubStratum, frame: NSRect(x: 12, y: 35, width: stratumTextWidth - allowance, height: 26),
                    id: "channel_delivery_mode_track:\(ch.id)", segments: pills,
                    selected: pills.first { $0.identifier?.rawValue == "channel_delivery_mode:\(ch.id):\(selected.rawValue)" })
            }
            if disclosure && !personalCollapsed && gatewayActive {
                let hideTitle = "▾ Hide manual entry"
                let enterTitle = "▸ Enter \(userFields.first?.label ?? "account") manually…"
                let title = manualExpanded ? hideTitle : enterTitle
                let manual = MenuControl(title,frame:NSRect(x:12,y:instruction.isEmpty ? 38 : 66,width:0,height:22),paddingX:0)
                manual.reservedTitles = [(hideTitle, nil), (enterTitle, nil)]
                manual.frame.size.width = min(userStratum.bounds.width - 24 - allowance, manual.reservedWidth + 8)
                manual.label.alignment = .left; manual.layoutContents()
                manual.style = .subtleHeader; manual.identifier=NSUserInterfaceItemIdentifier("manual_channel:\(ch.id)")
                manual.isEnabled = !draftEditFenceActive
                manual.pressed = { [weak self, weak channelsView] in
                    guard let self, channelsView?.ownsAuthority(in: self) == true else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].manualEntry.toggle()
                    rebuildSettingsPanel(revealChannel: ch.id, revealEditorScope: "user")
                }
                userStratum.addSubview(manual)
            }
            let showPair = ch.can_pair == true && (!personalCollapsed || ch.can_edit_personal != true) && gatewayActive && instruction.isEmpty
            // A collapsed read-only binding can show Test, Re-pair, Pause and Unpair on one row.
            let pairingActionPadding: CGFloat = personalCollapsed ? 8 : 11
            if showPair {
                let pairTitle = ch.configured ? "Re-pair…" : (ch.pairing_action_label ?? "Pair Account…")
                let pairSymbol = personalCollapsed ? nil : "link"
                let pairBtn = MenuControl(pairTitle, frame: NSRect(x: 12, y: 6, width: 0, height: 24), leadingSymbol: pairSymbol, radius: 6, paddingX: pairingActionPadding)
                if personalCollapsed { pairBtn.label.font = .systemFont(ofSize: 10.5) }
                pairBtn.reservedTitles = [(pairTitle, pairSymbol), ("Pairing…", nil)]
                pairBtn.toolTip = ch.pairing_help_text ?? pairTitle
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
                copy.label.font = .systemFont(ofSize:10.5)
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
                    let open=MenuControl(ch.pairing_open_url_label ?? "Open Pairing Link ↗",frame:NSRect(x:12,y:42,width:150,height:22))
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
                cancel.pressed = { [weak self] in self?.emit(["op":"channel_cancel_pair","hub":renderedHub,"channel_id":chId]) }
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
                    let toggleFont: NSFont = personalCollapsed ? .systemFont(ofSize: 10.5) : .systemFont(ofSize: 11, weight: .medium)
                    let toggleWidth: CGFloat = 170
                    func compact(_ title: String) -> String {
                        compactAddressLabel(title, maxWidth: toggleWidth, font: toggleFont, paddingX: 11, leadingSymbol: nil)
                    }
                    let pause = compact(pauseTitle), resume = compact(resumeTitle)
                    let toggle = MenuControl(ch.enabled ? pause : resume, frame: NSRect(x: 130, y: 6, width: 0, height: 24),
                                             radius: 6, paddingX: personalCollapsed ? 6 : 11)
                    toggle.label.font = toggleFont
                    toggle.toolTip = "\(toggleTitle) for your personal destination only. Other channels and accounts are unchanged."
                    toggle.setAccessibilityLabel(toggleTitle)
                    toggle.reservedTitles = [pause, resume, pausingTitle, resumingTitle].map { ($0, nil) }
                    toggle.identifier=NSUserInterfaceItemIdentifier("toggle_channel:\(ch.id)")
                    toggle.style = ch.enabled ? .neutral : .prominent
                    toggle.pressed = { [weak self] in self?.emit(["op":"channel_toggle","hub":renderedHub,"channel_id":chId,"enabled":!ch.enabled]) }
                    channelsView.bindAction(toggle, channel: chId, operation: "channel_toggle", pendingTitle: ch.enabled ? pausingTitle : resumingTitle) { row, _ in
                        row.hub_ready == true && row.configured && row.enabled == ch.enabled
                    }
                    userStratum.addSubview(toggle); personalActions.append(toggle)
                }
                let unpair=MenuControl("Unpair",frame:NSRect(x:196,y:6,width:0,height:24),radius:6,paddingX:pairingActionPadding)
                if personalCollapsed { unpair.label.font = .systemFont(ofSize: 10.5) }
                unpair.reservedTitles = [("Unpair", nil), ("Unpairing…", nil)]
                unpair.style = .destructiveHover
                unpair.toolTip = "Remove your personal destination without clearing the shared Hub service."
                unpair.identifier=NSUserInterfaceItemIdentifier("unpair_channel:\(ch.id)")
                unpair.pressed = { [weak channelsView] in channelsView?.confirmReset(.unpair, channel: chId) }
                unpair.isHidden = !canUnpair
                channelsView.bindAction(unpair, channel: chId, operation: ChannelsSettingsView.ResetIntent.unpair.operation, pendingTitle: "Unpairing…",
                                        allows: ChannelsSettingsView.ResetIntent.unpair.allowed)
                if gatewayActive {
                    userStratum.addSubview(unpair); personalActions.append(unpair)
                } else {
                    // A retained binding can be removed without mounting an unusable personal form.
                    chCard.addSubview(unpair); headerActions.append(unpair)
                }
            }
            for header in [chBadge, chTitle] + headerActions { header.autoresizingMask.insert(.minYMargin) }
            layoutBar(in:chCard,insetLeft:44,insetRight:14,y:cardHeight-30,height:16,flexible:chTitle,trailing:headerActions)
            let testBtn = MenuControl("Send Test", frame: NSRect(x: 290, y: 6, width: MenuControl.intrinsicWidth("Send Test"), height: 24), radius: 6)
            testBtn.identifier = NSUserInterfaceItemIdentifier("test_channel:\(ch.id)")
            testBtn.reservedTitles = [("Send Test", nil), ("Testing…", nil)]
            testBtn.pressed = { [weak channelsView] in channelsView?.submit(.test, channel: chId) }
            testBtn.isHidden = !gatewayActive || ch.can_test != true || (disclosure && !ch.configured && !manualExpanded)
            (gatewayActive || !canUnpair ? userStratum : chCard).addSubview(testBtn)

            let saveBtn = MenuControl("Save", frame: NSRect(x: 376, y: 6, width: 68, height: 24), radius: 6)
            saveBtn.identifier = NSUserInterfaceItemIdentifier("save_channel:\(ch.id)")
            saveBtn.reservedTitles = ["Save", "Saving…", "✓ Saved"].map { ($0, nil) }
            saveBtn.style = .prominent
            saveBtn.pressed = { [weak channelsView] in channelsView?.submit(.savePersonal, channel: chId) }
            if ch.can_edit_personal == true && !personalCollapsed && gatewayActive && (!disclosure || manualExpanded) { userStratum.addSubview(saveBtn) } else { saveBtn.isHidden=true }

            func layoutGatewayStatus(_ status: SurfaceView) {
                layoutBar(in: hubStratum, y: hubStratumH-29, height: 22, flexible: hubTitle, trailing: [status] + gatewayTop)
            }
            layoutGatewayStatus(gatewayStatus)
            if showHubStratum {
                channelsView.bindServiceStatus(gatewayStatus, channel: chId, state: service, layout: layoutGatewayStatus)
            }
            if hubGatewayExpanded {
                fitActionRow(gatewayLeading + gatewayTrailing, width: stratumTextWidth - allowance)
                layoutBar(in: hubStratum, y: 8, height: 24, leading: gatewayLeading, trailing: gatewayTrailing)
            }
            if personalCollapsed {
                let key = channelSaveFeedbackKey(channelKey, scope: "user")
                let saved = feedback.deadline(key) != nil
                let summary = textLabel(saved ? confirmedSummary : collapsedSummary,
                    NSRect(x: 12, y: 38, width: stratumTextWidth, height: collapsedSummaryHeight), size: 10, color: CitoPalette.secondaryText)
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
                    rebuildSettingsPanel(revealChannel: chId, revealEditorScope: "user")
                }
                channelsView.bindAction(edit, channel: chId) { row, ui in !ui.draftEditFenceActive && row.hub_ready == true && row.can_edit_personal == true }
                edit.isHidden = ch.can_edit_personal != true
                userStratum.addSubview(edit)
                testBtn.label.font = .systemFont(ofSize: 10.5)
                edit.label.font = .systemFont(ofSize: 10.5)
                let actions = [testBtn] + personalActions.dropLast() + [edit] + personalActions.suffix(1)
                fitActionRow(actions, width: stratumTextWidth + 12 - allowance, spacing: 4)
                layoutBar(in: userStratum, insetLeft: 6, insetRight: 6, y: 7, height: 24, spacing: 4, trailing: actions)
            } else if gatewayActive {
                var topActions: [MenuControl] = []
                if ch.configured {
                    topActions = personalActions.filter { $0.identifier?.rawValue.hasPrefix("toggle_channel:") == true || $0.identifier?.rawValue.hasPrefix("unpair_channel:") == true }
                    personalActions.removeAll { view in topActions.contains { $0 === view } }
                    layoutBar(in:userStratum,y:userStratumH-54,height:24,trailing:topActions)
                }
                var trailing = [testBtn, saveBtn]
                if channelUi.editingPersonal && ch.configured {
                    let cancel=MenuControl("Cancel",frame:NSRect(x:0,y:8,width:62,height:24))
                    cancel.isEnabled = !draftEditFenceActive
                    cancel.identifier=NSUserInterfaceItemIdentifier("cancel_edit_user_channel:\(ch.id)")
                    cancel.pressed = { [weak self, weak channelsView] in
                        guard let channelsView else { return }
                        self?.cancelChannelEditing(in: channelsView, channel: ch, scope: "user")
                    }
                    userStratum.addSubview(cancel); trailing.insert(cancel,at:0)
                }
                let actions = personalActions + trailing
                let actionBudget = stratumTextWidth - allowance
                if let reuse = reusableBinding, let serviceId = ch.service_identity, !serviceId.isEmpty {
                    // Reserve a readable leading link even when the pairing title is long.
                    let linkReserve = MenuControl.intrinsicWidth("Link…", leadingSymbol: "link") + CitoMetrics.gap
                    fitActionRow(actions, width: actionBudget - linkReserve)
                    layoutBar(in:userStratum,y:8,height:24,trailing:actions)
                    let right = actions.filter { !$0.isHidden }.map { $0.frame.minX - CitoMetrics.gap }.min() ?? (userStratum.bounds.width - CitoMetrics.cardInset)
                    let title = "Link \(reuse.display_label) (from '\(reuse.source_hub)')"
                    let maxWidth = max(0, right - CitoMetrics.cardInset - allowance)
                    let shown = compactAddressLabel(title, maxWidth:maxWidth - 17, font:.systemFont(ofSize:11,weight:.medium), paddingX:11)
                    let link = MenuControl(shown,frame:NSRect(x:0,y:8,width:0,height:24),leadingSymbol:"link")
                    link.maximumWidth = maxWidth
                    link.identifier = NSUserInterfaceItemIdentifier("reuse_channel_binding:\(ch.id)")
                    link.style = .prominent; link.toolTip = title; link.setAccessibilityLabel(title)
                    link.reservedTitles = [(shown, "link"), ("Linking…", nil)]
                    link.pressed = { [weak self] in
                        self?.emit(["op":"channel_save","hub":renderedHub,"channel_id":chId,"scope":"user","enabled":true,
                                    "expected_service_identity":serviceId,"values":reuse.values,"display_label":reuse.display_label])
                    }
                    channelsView.bindAction(link, channel: chId, operation: "channel_save", pendingTitle: "Linking…") { row, companion in
                        !companion.draftEditFenceActive && row.hub_ready == true && row.can_edit_personal == true && row.service_identity == serviceId && row.reusable_binding == reuse &&
                            companion.channelHubReadiness(reuse.source_hub) == .connected
                    }
                    userStratum.addSubview(link)
                    layoutBar(in:userStratum,insetRight:userStratum.bounds.width-right,y:8,height:24,trailing:[link])
                } else {
                    fitActionRow(actions, width: actionBudget)
                    if trailing.allSatisfy(\.isHidden) {
                        layoutBar(in:userStratum,y:8,height:24,trailing:personalActions)
                    } else {
                        layoutBar(in:userStratum,y:8,height:24,leading:personalActions,trailing:trailing)
                    }
                }
                if !pairingActions.isEmpty {
                    fitActionRow(pairingActions, width: actionBudget)
                    layoutBar(in: userStratum, y: 40, height: 22, trailing: pairingActions)
                }
            }
            channelsView.addSubview(chCard)
            chCursorY -= 10
        }
        channelsView.refreshMountedActions()
        channelsView.refreshInventoryDiagnostic(inbox, allowance: allowance)
        channelsView.isHidden = activeSettingsTab != .channels
        mountSettingsCards(channelsView, on: scroll)

    }

}
