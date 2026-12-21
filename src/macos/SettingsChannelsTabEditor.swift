import AppKit

// The mounted document owns its editor routing until AppKit releases it.
final class ChannelsSettingsView: NSView, NSTextFieldDelegate {
    let hub: String
    var channels: [ChannelSetupItem] { builtPresentation.inventory }
    let authority: Hub?
    var principal: String { authority?.channelEditorPrincipal ?? "local" }
    var settlementFocus: [String]?
    private weak var companion: Companion?
    private var actionRefreshes: [() -> Void] = []
    private var inboxRefresh: ((ChannelsPresentation) -> Void)?
    private weak var inboxFooter: NSView?
    private(set) var displayedInbox: ChannelsPresentation?
    private var builtPresentation: ChannelsPresentation

    func bindInbox(_ inbox: ChannelsPresentation, footer: NSView, refresh: @escaping (ChannelsPresentation) -> Void) {
        inboxFooter = footer
        displayedInbox = inbox
        inboxRefresh = refresh
        refresh(inbox)
    }

    func canRetainInbox(for inbox: ChannelsPresentation, in companion: Companion) -> Bool {
        let built = builtPresentation
        return ownsAuthority(in: companion) && settlementFocus == nil && inboxFooter != nil && built.user == inbox.user &&
            built.enabledHubs == inbox.enabledHubs && built.scopeListener == inbox.scopeListener && (built.thisMac == nil) == (inbox.thisMac == nil)
    }

    func replaceDestinationsIfNeeded(_ inbox: ChannelsPresentation) -> CGFloat? {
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
            if let field = channel.fields.first(where: { id == channel.settingsFieldID($0) }) {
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

    func ownsAuthority(in companion: Companion) -> Bool {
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

    func refreshInventoryDiagnostic(_ inbox: ChannelsPresentation, allowance: CGFloat) {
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
            retry.isEnabled = ownsAuthority(in: companion) && !inbox.refreshPending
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

    func currentChannel(_ id: String, in companion: Companion) -> ChannelSetupItem? {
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

    func channelAction(_ op: String, on displayed: ChannelSetupItem) -> [String: Any] {
        var action: [String: Any] = ["op": op, "hub": hub, "channel_id": displayed.id]
        action["expected_authority"] = displayed.channel_authority?.wireValue
        action["expected_channel_binding"] = displayed.channel_binding_revision
        action["expected_service_identity"] = displayed.service_identity
        return action
    }

    func pending(_ op: String, channel id: String, in companion: Companion) -> Bool {
        let target = Companion.ControlTarget(hub: hub, authority: authority.map(Companion.ControlAuthority.init),
                                             op: op, object: .channel(id))
        return companion.pendingControls.values.contains { $0.bannerOwner.control == target }
    }

    func bindLocalDraftAction(_ control: MenuControl) {
        actionRefreshes.append { [weak self, weak control] in
            guard let self, let companion else { return }
            control?.isEnabled = ownsAuthority(in: companion) && !companion.draftEditFenceActive
        }
    }

    func bindInventoryControl(_ control: NSControl, channel id: String,
                                          allows: @escaping (ChannelSetupItem, Companion) -> Bool) {
        actionRefreshes.append { [weak self, weak control] in
            guard let self, let control, let companion else { return }
            control.isEnabled = canAct(in: companion) && currentChannel(id, in: companion).map { allows($0, companion) } == true
        }
    }

    func canEditDeliveryMode(_ row: ChannelSetupItem, in companion: Companion) -> Bool {
        canAct(in: companion) && !companion.draftEditFenceActive && row.can_configure_hub == true &&
            row.supports_outbound_only == true && !pending("save_hub_service", channel: row.id, in: companion)
    }

    func bindDeliveryMode(_ picker: InventoryPicker, channel id: String) {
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

    func bindAction(_ control: MenuControl, channel id: String, operation: String? = nil,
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

    func bindServiceStatus(_ label: NSTextField, title: NSTextField, channel id: String, state: HubServiceState,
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
        let previous = fieldText(channel: channel, schema: schema, in: companion)
        guard Data(previous.utf8) != Data(value.utf8) else { return }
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
            let input: NSControl? = companion.findView(in: self, id: channel.settingsFieldID(field))
            let draft = input?.isHiddenOrHasHiddenAncestor == false ? drafts[companion.channelDraftKey(scope: field.scope, key: field.key)] : nil
            let value = draft ?? field.value ?? ""
            let trimmed = value.trimmedWhitespace
            if field.type == "boolean" {
                values[field.key] = trimmed.lowercased() == "true"
            } else if field.type == "secret" && field.configured {
                if let draft, !trimmed.isEmpty, Data(draft.utf8) != field.value.map({ Data($0.utf8) }) { values[field.key] = draft }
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
        guard let test: MenuControl = companion.findView(in: self, id: channelTestControlID(id)) else { return }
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

    func bindCard(_ card: NSView, detail label: NSTextField, channel id: String, allowance: CGFloat) {
        actionRefreshes.append { [weak self] in
            guard let self, let companion else { return }
            refreshSaveControl(channel: id, scope: "hub")
            refreshSaveControl(channel: id, scope: "user")
            refreshTestControl(channel: id, in: companion)
            let current = currentChannel(id, in: companion)
            let key = editorKey(id, in: companion)
            let ui = companion.settingsChannels.editors[key]
            if builtPresentation.editors[key]?.pairing?.isExpired == true, ui?.pairingInstruction.isEmpty != false {
                // The tab can defer replacing a document while another field owns its editor.
                for id in ["pairing_instruction:", "copy_pair_command:", "open_pair_url:", "cancel_pair_channel:"].map({ $0 + id }) {
                    let control: NSView? = companion.findView(in: card, id: id)
                    control?.isHidden = true
                }
            }
            let result = current.flatMap { channelTestResult($0, ui: ui) }
            let (text, tone) = channelStatus(current, readiness: companion.channelHubReadiness(hub), freshness: companion.channelFreshness(hub))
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
            }
            // Editing a destination must not also resume it. The Hub defaults
            // new bindings to enabled and retains the flag for existing ones.
        case .pair:
            guard channel.hub_ready == true, channel.can_pair == true,
                  !pending("channel_pair", channel: id, in: companion) else { return }
            action["op"] = "channel_pair"
        case .test:
            guard testBlockReason(channel, in: companion) == nil, !pending("channel_test", channel: id, in: companion) else { return }
            action["op"] = "channel_test"
            action["values"] = candidate(channel, in: companion).values
        }
        companion.emit(action)
        if companion.mountedChannelsSettings === self { refreshMountedActions() }
    }

    enum ResetIntent {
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

    func makeResetMenu(_ intent: ResetIntent, for row: ChannelSetupItem, id: String) -> MenuControl {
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
            return matchesTarget(displayed, current) && intent.allowed(current, companion) &&
                (intent != .clearService || displayed.service_config_generation == current.service_config_generation)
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
        if intent == .clearService { action["expected_service_config_generation"] = displayed.service_config_generation }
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
                           channelTestControlID(id), "toggle_channel:\(id)", "settings_tab:channels"]
    }

    func controlTextDidEndEditing(_ notification: Notification) {
        companion?.controlTextDidEndEditing(notification)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        if selector == #selector(NSResponder.cancelOperation(_:)) {
            guard !textView.hasMarkedText(), window?.firstResponder === textView,
                  textView.delegate === control else { return false }
            return companion?.cancelChannelEditing(in: self, focused: control) ?? false
        }
        return companion?.control(control, textView: textView, doCommandBy: selector) ?? false
    }
}
