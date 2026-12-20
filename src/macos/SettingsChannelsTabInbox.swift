import AppKit

extension Companion {
    fileprivate func inboxUpdatePending(hub: String) -> Bool {
        isPending("human_inbox_update", hub: hub, target: "paused") ||
            isPending("human_inbox_update", hub: hub, target: "scope") ||
            isPending("human_inbox_update", hub: hub, target: "ack_on_delivery")
    }

    func updateInbox(paused: Bool? = nil, scope: String? = nil, ackOnDelivery: Bool? = nil, from inbox: ChannelsPresentation) {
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

    func mountInbox(_ inbox: ChannelsPresentation, in document: ChannelsSettingsView, frame: NSRect) -> CGFloat {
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
}
