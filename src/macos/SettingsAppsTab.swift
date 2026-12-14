import AppKit

private final class AgentAppCard: SurfaceView {
    var layoutHeader: ((NSView) -> Void)? { didSet { layoutHeader?(self) } }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if bounds.width != oldSize.width { layoutHeader?(self) }
    }
}

private struct ConnectorHub: Equatable {
    let name: String
    let url: String
}

private final class RemoteMCPCard: SurfaceView {
    static let height: CGFloat = 161
    let hubLabel = textLabel("", NSRect(x: 0, y: 0, width: 0, height: 16), size: 11, weight: .medium, color: CitoPalette.secondaryText)
    let chooseHub = MenuControl("Choose Hub…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
    var choices: [ConnectorHub] = []
    let endpoint = textLabel("", NSRect(x: 0, y: 0, width: 0, height: 16), size: 11.5, weight: .medium)
    let copy = makeMCPCopyControl(id: "copy_connector_mcp_url")
    let instructions = textLabel("", .zero, size: 11, color: CitoPalette.secondaryText)
    let configure = MenuControl("Configure Hub…", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
    let guide = MenuControl("Setup Guide ↗", frame: NSRect(x: 0, y: 0, width: 0, height: 24))

    func setEndpoint(_ url: String?) {
        let usable = url != nil
        if endpoint.stringValue != (url ?? "") {
            copy.clearFeedback(title: copyMCPTitle, accessibilityLabel: copyMCPTitle)
        }
        endpoint.stringValue = url ?? ""
        endpoint.toolTip = url
        endpoint.isHidden = !usable
        copy.isHidden = !usable
        copy.isEnabled = usable
        instructions.stringValue = usable ? """
            1. Add the /mcp URL as a custom HTTP MCP connector.
            2. Sign in with OAuth on Team Sign-In Hubs or a Bearer token on Token Hubs.
            3. Run cito_listen in the chat.
            """ : "Remote connectors need a reachable Hub /mcp endpoint. Connect to a remote MCP-enabled Hub or share this Mac."
        let title = usable ? "Hubs & Network…" : "Configure Hub…"
        configure.clearFeedback(title: title, accessibilityLabel: title)
        configure.toolTip = title
        layoutRows()
    }

    func layoutRows() {
        let endpointY = bounds.height - 51
        let hubY = endpointY - 24
        layoutBar(in: self, insetLeft: 14, insetRight: 14, y: hubY, height: 22, flexible: hubLabel, trailing: [chooseHub])
        layoutBar(in: self, insetLeft: 14, insetRight: 14, y: endpointY, height: 24, flexible: endpoint, trailing: [copy])
        layoutBar(in: self, insetRight: 14, y: 8, height: 24, trailing: [configure, guide])
        let width = bounds.width - 28
        let height = instructions.measuredHeight(forWidth: width)
        instructions.frame = NSRect(x: 14, y: hubY + (endpoint.isHidden ? 25 : 0) - height, width: width, height: height)
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        if bounds.width != oldSize.width { layoutRows() }
    }
}

extension Companion {
    var remoteMCPGuideDestination: URL? {
        guard !headless else { return nil }
        return URL(string: "https://tefx.github.io/cito/docs/guide.html#cloud-chat")
    }

    private var connectorHubs: [ConnectorHub] {
        var choices = resolvedSettingsHubs.compactMap { hub -> ConnectorHub? in
            guard hub.readiness == .connected, let url = hub.advertisedMCPURL else { return nil }
            return ConnectorHub(name: hub.name, url: url)
        }
        if let index = choices.firstIndex(where: { $0.name == resolvedDefaultHub(requireEnabled: true) }) {
            choices.insert(choices.remove(at: index), at: 0)
        }
        if let host = settings?.host_hub, host.enabled, host.running, let url = nonemptyMCPURL(host.mcp_url),
           !choices.contains(where: { $0.url == url }) {
            choices.append(ConnectorHub(name: "This Mac (Shared Hub)", url: url))
        }
        return choices
    }

    private func updateConnectorCard(_ card: RemoteMCPCard) {
        let choices = connectorHubs
        if !choices.contains(where: { $0.name == settingsRoot?.connectorHub }) { settingsRoot?.connectorHub = nil }
        let selected = choices.first(where: { $0.name == settingsRoot?.connectorHub }) ?? choices.first
        let menu = NSMenu()
        menu.autoenablesItems = false
        for choice in choices {
            let item = ActionMenuItem(title: choice.name, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
            item.target = item
            item.state = choice == selected ? .on : .off
            item.selected = { [weak self, weak card] in
                guard let self, let card, card.window === settingsPanel, !card.isHiddenOrHasHiddenAncestor else { return }
                settingsRoot?.connectorHub = choice.name
                updateConnectorCard(card)
            }
            menu.addItem(item)
        }
        let copyHadFocus = card.window?.firstResponder === card.copy || card.window?.firstResponder === card.chooseHub
        card.chooseHub.menu = menu
        card.chooseHub.isHidden = choices.count < 2
        card.choices = choices
        card.hubLabel.isHidden = selected == nil
        card.hubLabel.stringValue = selected.map { "Hub: \($0.name)" } ?? ""
        card.hubLabel.toolTip = card.hubLabel.stringValue
        card.setEndpoint(selected?.url)
        if copyHadFocus && card.copy.isHidden { card.window?.makeFirstResponder(card.configure) }
        else if card.window?.firstResponder === card.chooseHub && card.chooseHub.isHidden { card.window?.makeFirstResponder(card.copy) }
        card.window?.recalculateKeyViewLoop()
    }

    func refreshMountedRemoteMCPCard(in root: NSView) {
        guard let card: RemoteMCPCard = findView(in: root, id: "remote_mcp_connectors"), card.choices != connectorHubs else { return }
        updateConnectorCard(card)
    }

    var activeAppSessionCounts: [String: Int] {
        Dictionary(grouping: listeners, by: \.harness).mapValues { Set($0.map(\.session_id)).count }
    }

    private func makeRemoteMCPCard(frame: NSRect) -> NSView {
        let card = RemoteMCPCard(frame: frame, radius: 10, color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
        card.identifier = NSUserInterfaceItemIdentifier("remote_mcp_connectors")
        card.autoresizingMask = [.width]
        let title = textLabel("Remote MCP Connectors", NSRect(x: 14, y: frame.height - 25, width: frame.width - 28, height: 17), size: 13, weight: .semibold)
        title.identifier = NSUserInterfaceItemIdentifier("remote_mcp_title")
        title.autoresizingMask = [.width]
        card.endpoint.identifier = NSUserInterfaceItemIdentifier("remote_mcp_endpoint")
        card.endpoint.lineBreakMode = .byTruncatingMiddle
        card.instructions.identifier = NSUserInterfaceItemIdentifier("remote_mcp_instructions")
        card.instructions.maximumNumberOfLines = 0
        card.instructions.lineBreakMode = .byWordWrapping
        card.configure.identifier = NSUserInterfaceItemIdentifier("configure_remote_mcp_hub")
        card.guide.identifier = NSUserInterfaceItemIdentifier("open_remote_mcp_guide")
        card.guide.setAccessibilityRole(.link)
        card.hubLabel.identifier = NSUserInterfaceItemIdentifier("remote_mcp_hub")
        card.hubLabel.lineBreakMode = .byTruncatingMiddle
        card.chooseHub.identifier = NSUserInterfaceItemIdentifier("choose_remote_mcp_hub")
        card.chooseHub.pressed = { [weak self, weak card] in
            guard self?.headless == false, let button = card?.chooseHub else { return }
            button.menu?.popUp(positioning: nil, at: .zero, in: button)
        }
        card.copy.pressed = { [weak self, weak card] in
            guard let self, let card, !card.endpoint.stringValue.isEmpty else { return }
            copyText(card.endpoint.stringValue, control: card.copy, feedback: copiedMCPTitle)
        }
        card.configure.pressed = { [weak self] in self?.openSettingsPanel(tab: .hubs) }
        card.guide.pressed = { [weak self] in self?.openExternalHTTPS(self?.remoteMCPGuideDestination?.absoluteString) }
        for view in [title, card.hubLabel, card.chooseHub, card.endpoint, card.copy, card.instructions, card.configure, card.guide] as [NSView] { card.addSubview(view) }
        updateConnectorCard(card)
        return card
    }

    var resolvedSettingsApps: [AppSetupItem] {
        settings?.apps ?? harnesses.map { h in
            AppSetupItem(id: h.id, display_name: h.display_name, tier: h.tier,
                configured: nil, needs_reload: nil, status: "checking", detail: "", paths: [], surfaces: h.surfaces)
        }
    }

    func appReloadHint(for app: AppSetupItem) -> String {
        if let command = harnesses.first(where: { $0.id == app.id })?.reload_command, !command.isEmpty {
            return "Run \(command) in \(app.display_name), or restart the app."
        }
        return "Reload or restart the app to pick up setup."
    }

    func buildAppsTab(in scroll: NSScrollView) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = scroll.contentSize.width - 2 * inset
        let counts = activeAppSessionCounts
        let allowance = settingsScrollerAllowance(scroll)
        let appsView = NSView(frame: NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: 368))
        appsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.apps.scrollId)
        appsView.isHidden = activeSettingsTab != .apps

        let map = harnessMap
        let shortcut = makeGlobalShortcutRow(frame: NSRect(x: inset, y: 326, width: cardWidth, height: 34))
        appsView.addSubview(shortcut)
        let cardGap: CGFloat = 5
        var appTop = shortcut.frame.minY - cardGap
        if let guide = makeFirstSignalGuide(width: cardWidth, allowance: allowance) {
            appTop -= guide.frame.height
            guide.setFrameOrigin(NSPoint(x: inset, y: appTop))
            appsView.addSubview(guide)
            appTop -= CitoMetrics.gap
        }
        for app in resolvedSettingsApps {
            let surfaces = app.surfaces.flatMap { $0.isEmpty ? nil : $0 }
            let cardHeight: CGFloat = surfaces == nil ? 68 : 73
            appTop -= cardHeight
            let card = AgentAppCard(frame: NSRect(x:inset,y:appTop,width:cardWidth,height:cardHeight),radius:10,
                color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
            card.autoresizingMask = [.width]
            card.identifier = NSUserInterfaceItemIdentifier("settings_app:\(app.id)")
            let barY: CGFloat = cardHeight - 34
            card.addSubview(makeHarnessBadge(NSRect(x:12,y:barY-2,width:28,height:28),radius:7,iconInset:6,harness:app.id,harnesses:map))
            let titleW = min(app.isConfigured ? 184 : 180, ceil(measureTextWidth(app.display_name,font:.systemFont(ofSize:13,weight:.semibold))) + 6)
            let title = textLabel(app.display_name,NSRect(x:50,y:barY+3.5,width:titleW,height:17),size:13,weight:.semibold)
            title.toolTip = app.display_name; title.lineBreakMode = .byTruncatingMiddle
            card.addSubview(title)
            let tier: NSView?
            if app.tier == "experimental" {
                let badge = makePillBadge("Experimental", id: "settings_app_tier:\(app.id)", textColor: CitoPalette.warningText, fill: CitoPalette.warningSurface, border: CitoPalette.warningBorder, minWidth:0)
                card.addSubview(badge); tier = badge
            } else { tier = nil }
            if let surfaces {
                let label = textLabel(surfaces, NSRect(x:50,y:23,width:cardWidth-62,height:14), size:10.5, color:CitoPalette.secondaryText)
                label.identifier = NSUserInterfaceItemIdentifier("settings_app_surfaces:\(app.id)")
                label.autoresizingMask = [.width]
                label.toolTip = surfaces
                card.addSubview(label)
            }
            let checking = app.status == "checking"
            let canDisconnect = app.isConfigured || app.status == "repair_needed"
            let checkingTitle = "Checking…"
            let statusText: String
            let statusColor: NSColor
            switch app.status {
            case "checking": (statusText, statusColor) = (checkingTitle, CitoPalette.secondaryText)
            case "error": (statusText, statusColor) = ("Inspection failed", CitoPalette.dangerText)
            case "repair_needed": (statusText, statusColor) = ("Repair Needed", CitoPalette.warningText)
            case _ where app.isConfigured && app.needs_reload == true:
                (statusText, statusColor) = ("Reload Needed", CitoPalette.warningText)
            default:
                (statusText, statusColor) = app.isConfigured ? ("Connected", CitoPalette.successText) : ("Not Set Up", CitoPalette.warningText)
            }
            let statusY: CGFloat = surfaces == nil ? 10 : 6
            let statusHeight: CGFloat = surfaces == nil ? 18 : 16
            let dot=roundedView(NSRect(x:50,y:statusY+(statusHeight-6)/2,width:6,height:6),radius:3,color:statusColor)
            dot.identifier=NSUserInterfaceItemIdentifier("settings_app_status_dot:\(app.id)"); card.addSubview(dot)
            let detailText = checking ? "" : app.hasCleanInspection
                ? (app.needs_reload == true ? appReloadHint(for: app) : "\(counts[app.id] ?? 0) active") : app.detail
            let status=textLabel(statusText + (detailText.isEmpty || detailText == statusText ? "" : " · " + detailText),NSRect(x:62,y:statusY,width:cardWidth-74,height:statusHeight),size:11,color:statusColor)
            status.autoresizingMask = [.width]
            status.identifier=NSUserInterfaceItemIdentifier("settings_app_status:\(app.id)"); status.lineBreakMode = .byTruncatingMiddle
            status.toolTip=([detailText]+app.paths).filter { !$0.isEmpty }.joined(separator:"\n"); card.addSubview(status)
            let checkTitle = "Check & Repair", repairTitle = "Repair", setupTitle = "Set Up", checkedTitle = "✓ Checked"
            let settingUpTitle = "Setting Up…", repairingTitle = "Repairing…"
            let (actionTitle, pendingTitle): (String, String)
            switch app.status {
            case "checking": (actionTitle, pendingTitle) = (checkingTitle, checkingTitle)
            case "repair_needed": (actionTitle, pendingTitle) = (repairTitle, repairingTitle)
            case "error": (actionTitle, pendingTitle) = (checkTitle, checkingTitle)
            default:
                (actionTitle, pendingTitle) = app.isConfigured ? (checkTitle, checkingTitle) : (setupTitle, settingUpTitle)
            }
            let applying = isPending("setup_apply", target: app.id)
            let disconnecting = isPending("setup_remove_app", target: app.id)
            let actionable = !checking && !applying && !disconnecting && !isPending("setup_disconnect_all")
            let apply = { [weak self] in
                guard let self, let current = resolvedSettingsApps.first(where: { $0.id == app.id }),
                      current.status != "checking", !isPending("setup_disconnect_all"), !isPending("setup_apply", target: app.id),
                      !isPending("setup_remove_app", target: app.id) else { return }
                if current.status == "not_configured", case .setup = firstSignalStep,
                   !resolvedSettingsApps.contains(where: { self.isPending("setup_apply", target: $0.id) }) {
                    settingsRoot?.firstSignal = FirstSignalFlow(app: current.id)
                }
                feedback.expire(.init(.appCheck, current.id))
                emit(["op":"setup_apply","harness":current.id], appCheck: current.hasCleanInspection)
            }
            let disconnect = { [weak self] in
                guard let self, let current = resolvedSettingsApps.first(where: { $0.id == app.id }),
                      current.isConfigured || current.status == "repair_needed", !isPending("setup_apply", target: app.id),
                      !isPending("setup_remove_app", target: app.id), !isPending("setup_disconnect_all") else { return }
                emit(["op":"setup_remove_app","harness":app.id])
            }
            var trailing: [NSView] = []
            if app.hasCleanInspection {
                let overflow = MenuControl("…", frame: NSRect(x: 0, y: 0, width: 24, height: 24), symbol: "ellipsis")
                overflow.identifier = NSUserInterfaceItemIdentifier("app_maintenance:\(app.id)")
                let checkKey = TransientFeedbackStore.Key(.appCheck, app.id)
                let detail = applying ? pendingTitle : disconnecting ? "Disconnecting…"
                    : feedback.contains(checkKey) ? checkedTitle : "Manage \(app.display_name)"
                overflow.toolTip = detail
                overflow.setAccessibilityLabel("Manage \(app.display_name)")
                overflow.setAccessibilityHelp(detail)
                overflow.setAccessibilityRole(.menuButton)
                overflow.isEnabled = actionable
                let menu = NSMenu()
                for (title, action) in [(checkTitle, apply), ("Disconnect", disconnect)] {
                    let item = ActionMenuItem(title: title, action: #selector(ActionMenuItem.choose), keyEquivalent: "")
                    item.target = item
                    item.selected = action
                    menu.addItem(item)
                }
                overflow.menu = menu
                overflow.pressed = { [weak overflow] in
                    guard let overflow else { return }
                    menu.popUp(positioning: nil, at: NSPoint(x: 0, y: -2), in: overflow)
                }
                card.addSubview(overflow)
                trailing.append(overflow)
                if applying || disconnecting || feedback.contains(checkKey) {
                    let feedback = textLabel(detail, NSRect(x: 0, y: 0, width: measureTextWidth(detail, font: .systemFont(ofSize: 11)) + 6, height: 16),
                        color: applying || disconnecting ? CitoPalette.secondaryText : CitoPalette.successText)
                    feedback.identifier = NSUserInterfaceItemIdentifier("app_maintenance_feedback:\(app.id)")
                    card.addSubview(feedback)
                    trailing.insert(feedback, at: 0)
                }
            } else {
                let btn = MenuControl(actionTitle, frame: NSRect(x: 0, y: 0, width: 0, height: 24), paddingX: 6)
                btn.identifier = NSUserInterfaceItemIdentifier("setup_app:\(app.id)")
                btn.style = .prominent
                btn.reservedTitles = [checkTitle, repairTitle, setupTitle, checkingTitle, settingUpTitle, repairingTitle].map { ($0, nil) }
                btn.isEnabled = actionable
                if applying { btn.setPending(pendingTitle) }
                btn.pressed = apply
                card.addSubview(btn)
                trailing.append(btn)
            }
            if canDisconnect && !app.hasCleanInspection {
                let remove = MenuControl("Disconnect",frame:NSRect(x:0,y:0,width:0,height:24),paddingX:6)
                remove.identifier = NSUserInterfaceItemIdentifier("remove_app:\(app.id)"); remove.style = .destructiveHover
                remove.isEnabled = actionable
                remove.reservedTitles = [("Disconnect", nil), ("Disconnecting…", nil)]
                if disconnecting { remove.setPending("Disconnecting…") }
                remove.pressed = disconnect
                card.addSubview(remove); trailing.append(remove)
            }
            card.layoutHeader = { [trailing] card in
                let spacing: CGFloat = 5
                layoutBar(in: card, insetLeft: 50, y: barY, height: 24, spacing: spacing, trailing: trailing)
                let right = trailing[0].frame.minX - spacing
                let tierWidth = tier.map { $0.frame.width + spacing } ?? 0
                title.frame.size.width = max(0, min(titleW, right - title.frame.minX - tierWidth))
                if let tier { tier.frame.origin = NSPoint(x: title.frame.maxX + spacing, y: barY + (24 - tier.frame.height) / 2) }
            }
            appsView.addSubview(card); appTop -= cardGap
        }
        appsView.addSubview(makeRemoteMCPCard(frame: NSRect(x: inset, y: appTop - RemoteMCPCard.height,
                                                            width: cardWidth, height: RemoteMCPCard.height)))
        let disconnect = MenuControl("Disconnect Agent Apps…", frame: NSRect(x: inset, y: appTop - RemoteMCPCard.height - 32,
            width: MenuControl.intrinsicWidth("Disconnect Agent Apps…"), height: 24))
        disconnect.identifier = NSUserInterfaceItemIdentifier("open_uninstall_confirm")
        disconnect.style = .destructiveHover
        disconnect.isEnabled = !isPending("setup_disconnect_all")
        disconnect.pressed = { [weak self] in self?.presentUninstallAlert() }
        appsView.addSubview(disconnect)
        mountSettingsCards(appsView, on: scroll)
    }

    private func makeGlobalShortcutRow(frame: NSRect) -> NSView {
        let row = WidthRelayoutView(frame: frame)
        row.autoresizingMask = [.width]
        row.identifier = NSUserInterfaceItemIdentifier("global_shortcut_row")
        let title = textLabel("Global Shortcut", NSRect(x: 0, y: 0, width: 96, height: 0), size: 11, weight: .semibold)
        let preferenceText: String
        switch globalHotKeyPreference {
        case .default:
            let standard = GlobalHotKey.Binding.standard.title
            preferenceText = activeGlobalHotKeyBinding == nil ? "Off · Reset to \(standard)" : "Default · \(standard)"
        case .disabled: preferenceText = "Disabled · Off"
        case .custom(let binding): preferenceText = "\(binding.title) · Open Directory"
        }
        let error = recordingGlobalHotKey ? globalHotKeyError : globalHotKeyRegistrationConflict
        let detail = error ?? (recordingGlobalHotKey ? "Press a shortcut or Esc to cancel." : preferenceText)
        let summary = textLabel(detail, .zero, size: 10,
                                color: error == nil ? CitoPalette.secondaryText : CitoPalette.dangerText)
        summary.identifier = NSUserInterfaceItemIdentifier("global_shortcut_status")
        summary.maximumNumberOfLines = 2
        summary.lineBreakMode = .byWordWrapping
        summary.cell?.truncatesLastVisibleLine = true
        summary.toolTip = detail
        let recordTitles = ["Record…", "Change…", "Recording…"]
        let recordTitle = recordingGlobalHotKey ? "Recording…" : activeGlobalHotKeyBinding == nil ? "Record…" : "Change…"
        let record = MenuControl(recordTitle, frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        record.identifier = NSUserInterfaceItemIdentifier("record_global_shortcut")
        record.isEnabled = !draftEditFenceActive
        record.reservedTitles = recordTitles.map { ($0, nil) }
        record.setAccessibilityLabel(recordingGlobalHotKey ? "Recording Global Shortcut" : "Record Global Shortcut")
        record.toolTip = "Record a shortcut with Command, Option, or Control. Press Esc to cancel."
        record.pressed = { [weak self, weak record] in
            guard let self, !draftEditFenceActive, activeSettingsTab == .apps, !recordingGlobalHotKey else { return }
            recordingGlobalHotKey = true
            settingsPanel?.makeFirstResponder(record)
            rebuildSettingsPanel(tabs: [.apps])
        }
        let clear = MenuControl("Clear", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        clear.identifier = NSUserInterfaceItemIdentifier("clear_global_shortcut")
        clear.setAccessibilityLabel("Clear Global Shortcut")
        clear.isEnabled = activeGlobalHotKeyBinding != nil || recordingGlobalHotKey || globalHotKeyError != nil
        clear.pressed = { [weak self] in
            guard let self else { return }
            clearGlobalHotKey()
            settingsPanel?.makeFirstResponder(record)
            rebuildSettingsPanel(tabs: [.apps])
        }
        let reset = MenuControl("Reset", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        reset.identifier = NSUserInterfaceItemIdentifier("reset_global_shortcut")
        reset.setAccessibilityLabel("Reset Global Shortcut to Default")
        reset.toolTip = "Restore the default shortcut (\(GlobalHotKey.Binding.standard.title))"
        reset.isHidden = globalHotKeyPreference == .default && activeGlobalHotKeyBinding != nil
        reset.pressed = { [weak self] in
            guard let self else { return }
            setGlobalHotKeyDefault()
            settingsPanel?.makeFirstResponder(record)
            rebuildSettingsPanel(tabs: [.apps])
        }
        for control in [title, summary, record, clear, reset] as [NSView] { row.addSubview(control) }
        row.layoutForWidth = { row in
            layoutBar(in: row, insetLeft: 0, insetRight: 0, y: 0, height: row.bounds.height,
                      spacing: 6, leading: [title], flexible: summary, trailing: [record, clear, reset])
        }
        return row
    }

    func presentUninstallAlert() {
        guard let window = settingsPanel, activeUninstallAlert == nil, !isPending("setup_disconnect_all") else { return }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = "Disconnect Agent Apps?"
        alert.informativeText = "This disconnects all Agent Apps from Cito. Local data and Hub settings are kept unless you choose to delete them."
        let cancel = alert.addButton(withTitle: "Cancel")
        cancel.identifier = NSUserInterfaceItemIdentifier("cancel_uninstall_all")
        cancel.keyEquivalent = "\u{1b}"
        let confirm = alert.addButton(withTitle: "Disconnect Apps")
        confirm.identifier = NSUserInterfaceItemIdentifier("confirm_disconnect_all")
        confirm.keyEquivalent = ""
        confirm.hasDestructiveAction = true
        confirm.toolTip = "Disconnect all Agent Apps and keep Cito running"
        alert.showsSuppressionButton = true
        if let purge = alert.suppressionButton {
            purge.identifier = NSUserInterfaceItemIdentifier("uninstall_purge_data")
            purge.title = "Also delete local data and Hub settings"
            purge.state = .off
            purge.target = self
            purge.action = #selector(updateUninstallPurge(_:))
        }
        guard window.makeFirstResponder(nil) else { return }
        activeUninstallAlert = alert
        if headless {
            alert.window.appearance = testAppearance
            alert.layout()
            alert.window.layoutIfNeeded()
            alert.window.contentView?.layoutSubtreeIfNeeded()
            alert.window.contentView?.identifier = NSUserInterfaceItemIdentifier("uninstall_alert_sheet")
            for button in alert.buttons {
                button.target = self
                button.action = #selector(pressOffscreenAlertButton(_:))
            }
        } else {
            alert.beginSheetModal(for: window) { [weak self, weak alert] response in
                if let alert { self?.finishUninstallAlert(alert, confirmed: response == .alertSecondButtonReturn) }
            }
        }
    }

    @objc private func updateUninstallPurge(_ sender: NSButton) {
        guard let alert = activeUninstallAlert, sender === alert.suppressionButton else { return }
        let purge = sender.state == .on
        let confirm = alert.buttons[1]
        confirm.title = purge ? "Disconnect & Delete Data" : "Disconnect Apps"
        confirm.toolTip = purge ? "Disconnect all Agent Apps and delete local data and Hub settings" : "Disconnect all Agent Apps and keep Cito running"
        alert.layout()
        alert.window.layoutIfNeeded()
        alert.window.contentView?.layoutSubtreeIfNeeded()
    }

    @objc private func pressOffscreenAlertButton(_ sender: NSButton) {
        guard let alert = activeUninstallAlert else { return }
        finishUninstallAlert(alert, confirmed: sender === alert.buttons[1])
    }

    func finishUninstallAlert(_ alert: NSAlert, confirmed: Bool) {
        guard activeUninstallAlert === alert else { return }
        activeUninstallAlert = nil
        if confirmed && !isPending("setup_disconnect_all") {
            emit(["op": "setup_disconnect_all", "purge_data": alert.suppressionButton?.state == .on])
            rebuildSettingsPanel(preservingEditor: true, tabs: [.apps])
        }
        if settingsVisible, let request = draftRestartRequest,
           updateState?.progress == .staged, updateState?.restart_request == request {
            showUpdates(openSettings: false)
        }
    }

}
