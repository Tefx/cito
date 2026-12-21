import AppKit

extension Companion {
    func makeSharingCard(inset: CGFloat, cardWidth: CGFloat, allowance: CGFloat) -> NSView {
        let fieldWidth = cardWidth - 28
        let hostHub = settings?.host_hub ?? HostHubSummary(
            enabled: false, running: false, port: 4291,
            endpoint_url: "http://127.0.0.1:4291", token: "",
            invite_command: "cito setup --hub lan --url http://127.0.0.1:4291 --default", auth_mode: nil, error: nil
        )
        let hasAddressChoice = hostHub.tailscale_url != nil && hostHub.lan_url != nil && hostHub.tailscale_url != hostHub.lan_url
        let primary = hostHub.enabled || hostHub.running
        let addressSpace: CGFloat = primary ? (hasAddressChoice ? 58 : 30) : 0
        let optionSpace: CGFloat = hostOptionsVisible ? 164 : 0
        let hostHeight = 3 * CitoMetrics.majorSectionGap + addressSpace + optionSpace
        let hostCard = roundedView(NSRect(x: inset, y: 0, width: cardWidth, height: hostHeight), radius: 10,
            color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
        hostCard.autoresizingMask = [.width]
        hostCard.identifier = NSUserInterfaceItemIdentifier("host_hub_card")
        let hostTitle = textLabel("Share This Mac as a Hub", .zero, size: CitoMetrics.sectionFont.pointSize, weight: .semibold)
        let liveStatus = textLabel("Stopped", .zero, size: CitoMetrics.supportingText, weight: .medium)
        liveStatus.identifier = NSUserInterfaceItemIdentifier("host_hub_live_state")
        hostTitle.identifier = NSUserInterfaceItemIdentifier("host_hub_title")
        let header = NSView(frame: NSRect(x: 0, y: hostHeight - 36, width: cardWidth, height: 36))
        header.identifier = NSUserInterfaceItemIdentifier("host_hub_header")
        header.autoresizingMask = [.width]
        header.addSubview(hostTitle)
        header.addSubview(liveStatus)
        hostCard.addSubview(header)

        let startTitle = "Start Sharing", stopTitle = "Stop Sharing"
        let startingTitle = "Starting…", stoppingTitle = "Stopping…"
        let toggleTitle = hostHub.enabled ? stopTitle : startTitle
        let toggleHostBtn = MenuControl(toggleTitle, frame: NSRect(x:0,y:0,width:MenuControl.intrinsicWidth(toggleTitle),height:24),radius:6)
        toggleHostBtn.reservedTitles = [startTitle, stopTitle, startingTitle, stoppingTitle].map { ($0, nil) }
        toggleHostBtn.identifier = NSUserInterfaceItemIdentifier("toggle_host_hub")
        toggleHostBtn.style = .neutral
        toggleHostBtn.toolTip = hostHub.enabled
            ? "Stop network sharing. This Mac's local Hub and its data stay available."
            : "Start network sharing using the saved port (\(hostHub.port))."
        let nextHostEnabled = !hostHub.enabled
        toggleHostBtn.pressed = { [weak self] in
            guard let self, !self.isPending("set_host_hub", target: "sharing") else { return }
            let committedPort = self.settings?.host_hub.port ?? hostHub.port
            guard !nextHostEnabled || self.validHostPort("\(committedPort)") != nil else { return }
            self.emit(["op": "set_host_hub", "enabled": nextHostEnabled])
        }
        if isPending("set_host_hub", target: "sharing") { toggleHostBtn.setPending(hostHub.enabled ? stoppingTitle : startingTitle) }
        header.addSubview(toggleHostBtn)
        layoutSharingHeader(header, title: hostTitle, status: liveStatus, toggle: toggleHostBtn, host: hostHub)

        let optionsTitle = hostOptionsVisible ? "▾ Sharing Options" : "▸ Sharing Options"
        let options = MenuControl(optionsTitle, frame: NSRect(x: 14, y: CitoMetrics.relatedGap + optionSpace, width: 0, height: 22))
        options.label.font = .systemFont(ofSize: CitoMetrics.supportingBodyText, weight: .semibold)
        options.frame.size.width = options.reservedWidth
        options.setAccessibilityLabel("Sharing Options")
        options.setAccessibilityValue(hostOptionsVisible ? "Expanded" : "Collapsed")
        options.identifier = NSUserInterfaceItemIdentifier("host_hub_options")
        options.isEnabled = !hostPort.pending
        options.pressed = { [weak self] in
            guard let self, !hostPort.pending, settingsPanel?.makeFirstResponder(nil) == true else { return }
            settingsRoot?.sharingOptionsExpanded = !hostOptionsVisible
            rebuildSettingsPanel(tabs: [.hubs])
            if let root = settingsRoot, let replacement: MenuControl = findView(in: root, id: "host_hub_options") {
                settingsPanel?.makeFirstResponder(replacement)
            }
        }
        hostCard.addSubview(options)
        let selectedLan = hostHubAddress == "lan" || hostHub.tailscale_url == nil
        let optionsPane = NSView(frame: NSRect(x: 0, y: 0, width: cardWidth, height: optionSpace))
        optionsPane.identifier = NSUserInterfaceItemIdentifier("host_hub_options_pane")
        optionsPane.autoresizingMask = [.width]
        if hostOptionsVisible {
        hostCard.addSubview(optionsPane)
        mountTrustPills(in: optionsPane, id: "host_hub_trust", title: "Prompt Guard", x: 96, y: 136,
                        allowance: allowance, selected: HubTrust(projected: hostHub.trust)) { [weak self, weak hostCard] trust in
            guard let self, let hostCard else { return }
            let committed = HubTrust(projected: self.settings?.host_hub.trust)
            guard trust != committed, !self.isPending("set_host_hub", target: "trust") else {
                self.selectMountedTrust(in: hostCard, id: "host_hub_trust", trust: committed)
                return
            }
            self.emit(["op": "set_host_hub", "target": "trust", "trust": trust.rawValue])
        }
        }
        let addressBar = NSView(frame: NSRect(x: 0, y: 32 + optionSpace, width: cardWidth, height: addressSpace))
        addressBar.identifier = NSUserInterfaceItemIdentifier("host_hub_address_bar")
        addressBar.autoresizingMask = [.width]
        if primary { hostCard.addSubview(addressBar) }
        if primary && hasAddressChoice {
            let pills = [("tailscale", "Tailscale"), ("lan", "Local IP")].map { mode, title in
                let pill = MenuControl(title, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(title), height: 22))
                pill.identifier = NSUserInterfaceItemIdentifier("host_hub_addr:\(mode)")
                pill.pressed = { [weak self] in
                    guard let self, hostHubAddress != mode else { return }
                    hostHubAddress = mode
                    rebuildSettingsPanel(tabs: [.hubs])
                }
                return pill
            }
            SegmentBar.mount(in: addressBar, frame: NSRect(x: 14, y: 28, width: fieldWidth - allowance, height: 26),
                id: "host_hub_addr_track", segments: pills,
                selected: pills[selectedLan ? 1 : 0])
        }
        let authMode=hostHub.auth_mode ?? (hostHub.token.isEmpty ? "none" : "token")
        let endpointLabel = textLabel("", NSRect(x: 0, y: 0, width: 0, height: 16), size: 11.5, weight: .medium)
        endpointLabel.font = .monospacedSystemFont(ofSize: 11.5, weight: .medium)
        endpointLabel.lineBreakMode = .byTruncatingMiddle
        endpointLabel.identifier = NSUserInterfaceItemIdentifier("host_hub_endpoint")
        addressBar.addSubview(endpointLabel)

        let copyMCP = makeMCPCopyControl(id: "copy_host_hub_mcp_url")
        let copyInvite = MenuControl("Copy Invite Code", frame: NSRect(x: 0, y: 48, width: MenuControl.intrinsicWidth("Copy Invite Code", leadingSymbol:"doc.on.doc"), height: 24), leadingSymbol: "doc.on.doc", radius: 6)
        copyInvite.identifier = NSUserInterfaceItemIdentifier("copy_hub_invite")
        copyInvite.reservedTitles = [("Copy Invite Code", "doc.on.doc"), ("✓ Invite Copied", nil)]
        updateHostAddressActions(hostHub, endpoint: endpointLabel, mcp: copyMCP, invite: copyInvite)
        addressBar.addSubview(copyInvite)
        layoutBar(in: addressBar, insetLeft: 14, insetRight: 14, y: 2, height: 24,
                  flexible: endpointLabel, trailing: [copyInvite])
        if hostOptionsVisible {
        optionsPane.addSubview(copyMCP)
        let portLabel = textLabel("Port:",NSRect(x:0,y:12,width:ceil(measureTextWidth("Port:", font:.systemFont(ofSize:11))) + 4,height:15),size:11)
        let portField = makeEditableField("host_hub_port",frame:NSRect(x:0,y:12,width:58,height:24),placeholder:"Port",value:hostPort.draft ?? "\(hostHub.port)",accessibilityLabel:"Host Hub port")
        optionsPane.addSubview(portLabel); optionsPane.addSubview(portField)
        let accessLabel = textLabel("Access", NSRect(x: 14, y: 100, width: 70, height: 0),
                                    size: CitoMetrics.supportingBodyText, weight: .semibold)
        optionsPane.addSubview(accessLabel)
        for (id, text, y) in [("host_prompt_guard_help", "How Cito treats messages before waking agents.", 120.0),
                              ("host_access_help", "Who can connect to this Hub over the network.", 78.0)] {
            let info = textLabel(text, NSRect(x: 14, y: y, width: fieldWidth, height: 0),
                                 size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
            info.identifier = NSUserInterfaceItemIdentifier(id)
            info.autoresizingMask = [.width]
            optionsPane.addSubview(info)
        }
        let authPills = [("none", "No Auth"), ("token", "Token")].map { mode, title in
            let pill = MenuControl(title, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(title), height: 22))
            pill.identifier = NSUserInterfaceItemIdentifier("host_hub_auth:\(mode)")
            pill.isEnabled = !isPending("set_host_hub", target: "access")
            pill.pressed = { [weak self, weak hostCard] in
                guard let self, let hostCard, !isPending("set_host_hub", target: "access") else { return }
                let host = settings?.host_hub ?? hostHub
                let current = host.auth_mode ?? (host.token.isEmpty ? "none" : "token")
                if let track: SegmentBar = findView(in: hostCard, id: "host_hub_auth_track"),
                   let committed: MenuControl = findView(in: track, id: "host_hub_auth:\(current)") { track.select(committed) }
                if mode != current { emit(["op":"set_host_hub", "auth_mode":mode]) }
            }
            return pill
        }
        SegmentBar.mount(in: optionsPane, frame: NSRect(x: 96, y: 94, width: fieldWidth - 82 - allowance, height: 26),
            id: "host_hub_auth_track", segments: authPills,
            selected: authPills[authMode == "token" ? 1 : 0])
        let apply=MenuControl("Apply Port",frame:NSRect(x:394,y:12,width:0,height:24),radius:6)
        apply.identifier=NSUserInterfaceItemIdentifier("apply_host_hub_port")
        apply.reservedTitles = [("Apply Port", nil), ("Applying…", nil), ("✓ Saved", nil)]
        updateHostPortApply(apply, committedPort: hostHub.port)
        apply.pressed={ [weak self] in
            guard let self, !draftEditFenceActive, !hostPort.pending else { return }
            let committedPort = settings?.host_hub.port ?? hostHub.port
            guard let port = self.validHostPort(hostPortText(committedPort: committedPort)), port != committedPort else { return }
            let requestId = UUID().uuidString
            self.hostPort.error = nil
            feedback.expire(.init(.hostPort))
            self.hostPort.submission = HostHubSubmission(requestId: requestId, port: port)
            self.emit(["op":"set_host_hub","port":port,"request_id":requestId])
        }
        optionsPane.addSubview(apply)
        let copyToken=MenuControl("Copy Token",frame:NSRect(x:0,y:12,width:90,height:24))
        copyToken.identifier = NSUserInterfaceItemIdentifier("copy_host_hub_token")
        copyToken.reservedTitles = [("Copy Token", nil), ("✓ Copied", nil)]
        copyToken.pressed = { [weak self, weak copyToken] in
            guard let self, let host = settings?.host_hub, !host.token.isEmpty,
                  host.auth_mode == "token" || host.auth_mode == nil else { return }
            copyText(host.token, control: copyToken)
        }
        optionsPane.addSubview(copyToken)
        layoutBar(in: optionsPane, insetLeft: 14, y: 38, height: 24, leading: [portLabel, portField, apply])
        layoutHostCopyActions(in: optionsPane, host: hostHub, token: copyToken, mcp: copyMCP)
        }
        updateSharingNotice(in: hostCard, allowance: allowance)
        return hostCard
    }

    func refreshMountedHostPortFeedback() {
        guard let root = settingsPanel?.contentView,
              let card: NSView = findView(in: root, id: "host_hub_card"),
              let options: MenuControl = findView(in: card, id: "host_hub_options") else { return }
        options.isEnabled = !hostPort.pending
        if let host = settings?.host_hub {
            let endpoint: NSTextField? = findView(in: card, id: "host_hub_endpoint")
            let mcp: MenuControl? = findView(in: card, id: "copy_host_hub_mcp_url")
            let invite: MenuControl? = findView(in: card, id: "copy_hub_invite")
            updateHostAddressActions(host, endpoint: endpoint, mcp: mcp, invite: invite)
            if let title: NSTextField = findView(in: card, id: "host_hub_title"),
               let status: NSTextField = findView(in: card, id: "host_hub_live_state"),
               let toggle: MenuControl = findView(in: card, id: "toggle_host_hub"), let header = title.superview {
                layoutSharingHeader(header, title: title, status: status, toggle: toggle, host: host)
            }
            if let mcp, let token: MenuControl = findView(in: card, id: "copy_host_hub_token"),
               let pane = mcp.superview {
                layoutHostCopyActions(in: pane, host: host, token: token, mcp: mcp)
            }
        }
        selectMountedTrust(in: card, id: "host_hub_trust", trust: HubTrust(projected: settings?.host_hub.trust))
        if let access: SegmentBar = findView(in: card, id: "host_hub_auth_track"), let host = settings?.host_hub {
            let current = host.auth_mode ?? (host.token.isEmpty ? "none" : "token")
            for mode in ["none", "token"] {
                if let pill: MenuControl = findView(in: access, id: "host_hub_auth:\(mode)") {
                    pill.isEnabled = !isPending("set_host_hub", target: "access")
                    if mode == current { access.select(pill) }
                }
            }
        }
        let apply: MenuControl? = findView(in: card, id: "apply_host_hub_port")
        if let apply { updateHostPortApply(apply, committedPort: settings?.host_hub.port ?? 4291) }
        if let scroll = card.enclosingScrollView, let document = scroll.documentView,
           updateSharingNotice(in: card, allowance: settingsScrollerAllowance(scroll)) {
            preserveHubViewport(in: scroll, fitting: document)
        }
    }

    @discardableResult
    func updateSharingNotice(in card: NSView, allowance: CGFloat) -> Bool {
        let existing: NSTextField? = findView(in: card, id: "host_hub_error")
        let oldSpace = existing.map { $0.frame.height + CitoMetrics.relatedGap } ?? 0
        let label: NSTextField?
        if let error = hostError {
            let notice = existing ?? NSTextField(wrappingLabelWithString: error.message)
            notice.identifier = NSUserInterfaceItemIdentifier("host_hub_error")
            notice.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
            notice.stringValue = error.message
            notice.toolTip = error.message
            notice.textColor = error.advisory ? CitoPalette.warningText : CitoPalette.dangerText
            let width = card.bounds.width - 28
            notice.frame = NSRect(x: 14, y: CitoMetrics.relatedGap, width: width,
                                  height: notice.measuredHeight(forWidth: width - allowance))
            notice.autoresizingMask = [.width]
            label = notice
        } else {
            existing?.removeFromSuperview()
            label = nil
        }
        let delta = (label.map { $0.frame.height + CitoMetrics.relatedGap } ?? 0) - oldSpace
        if delta != 0 {
            card.frame = NSRect(x: card.frame.minX, y: card.frame.minY - delta, width: card.frame.width, height: card.frame.height + delta)
            for child in card.subviews where child !== label { child.frame.origin.y += delta }
        }
        if existing == nil, let label { card.addSubview(label) }
        return delta != 0
    }

    func layoutSharingHeader(_ header: NSView, title: NSTextField, status: NSTextField, toggle: MenuControl, host: HostHubSummary) {
        let starting = host.enabled && !host.running && host.error?.trimmedWhitespace.isEmpty != false
        title.stringValue = starting ? "Share This Mac as a Hub · Starting…" : "Share This Mac as a Hub"
        status.isHidden = starting
        let state: (String, CitoPalette.Status) = host.running ? ("Running", .success)
            : host.enabled ? ("Unavailable", .danger) : ("Stopped", .neutral)
        status.stringValue = state.0
        status.textColor = state.1.textColor
        status.frame.size.width = status.requiredSingleLineWidth
        layoutBar(in: header, insetLeft: 14, insetRight: 14, y: 2, height: 24, flexible: title, trailing: [status, toggle])
    }

    func updateHostAddressActions(_ host: HostHubSummary, endpoint: NSTextField?, mcp: MenuControl?, invite: MenuControl?) {
        let selectedLan = hostHubAddress == "lan" || host.tailscale_url == nil
        let address = (selectedLan ? host.lan_url : host.tailscale_url) ?? host.endpoint_url
        let inviteCode = (selectedLan ? host.lan_invite_command : host.tailscale_invite_command) ?? host.invite_command
        endpoint?.stringValue = address; endpoint?.toolTip = address
        endpoint?.textColor = host.enabled ? .labelColor : CitoPalette.secondaryText
        let running = host.enabled && host.running
        let url = running ? nonemptyMCPURL(selectedLan ? host.lan_mcp_url : host.tailscale_mcp_url)
            ?? nonemptyMCPURL(host.mcp_url) : nil
        mcp?.isEnabled = url != nil
        mcp?.toolTip = url != nil ? copyMCPTitle : (running ? "No MCP URL is available" : "Start sharing to copy the MCP URL")
        mcp?.pressed = { [weak self, weak mcp] in
            if let url { self?.copyText(url, control: mcp, feedback: copiedMCPTitle) }
        }
        invite?.isEnabled = running
        // A rejected mutation is a receipt diagnostic, not listener health.
        let unavailable = !running || host.error?.trimmedWhitespace.isEmpty == false
        invite?.style = unavailable ? .neutral : .prominent
        invite?.toolTip = !host.enabled ? "Enable sharing and apply the port before inviting other Macs"
            : unavailable ? "Hub sharing is unavailable. This invite will work after the server recovers." : nil
        invite?.pressed = { [weak self, weak invite] in self?.copyText(inviteCode, control: invite, feedback: "✓ Invite Copied") }
    }

    func layoutHostCopyActions(in pane: NSView, host: HostHubSummary, token: MenuControl, mcp: MenuControl) {
        token.isHidden = host.token.isEmpty || (host.auth_mode != nil && host.auth_mode != "token")
        layoutBar(in: pane, insetRight: 14, y: 8, height: 24, trailing: [token, mcp])
    }

    private func hostPortText(committedPort: Int) -> String {
        settingsFieldControls["host_hub_port"]?.currentEditor()?.string ?? hostPort.draft ?? "\(committedPort)"
    }

    func updateHostPortApply(_ apply: MenuControl, committedPort: Int) {
        if hostPort.pending { apply.setPending("Applying…"); return }
        apply.clearFeedback(title: "Apply Port", accessibilityLabel: "Apply Port")
        apply.toolTip = "Apply Port"
        apply.isEnabled = !draftEditFenceActive && Int(hostPortText(committedPort: committedPort).trimmedWhitespace) != committedPort
        if !apply.isEnabled { apply.showFeedback("✓ Saved", key: .init(.hostPort)) }
    }

    func validHostPort(_ raw: String) -> Int? {
        guard let port = Int(raw.trimmedWhitespace), (1...65535).contains(port) else {
            let owner = bannerOwner(surface: .settings, op: "set_host_hub", target: "port", inlineTarget: .hostPort)
            updateActionBanner("Port must be an integer from 1 to 65535.", owner: owner)
            feedback.expire(.init(.hostPort))
            rebuildSettingsPanel(preservingEditor: true, tabs: [.hubs])
            return nil
        }
        return port
    }

    func makeHostNameRow(frame: NSRect, projection: HostNameSettings, delegate: SettingsHubsView) -> NSView {
        let row = WidthRelayoutView(frame: frame)
        row.autoresizingMask = [.width]
        row.identifier = NSUserInterfaceItemIdentifier("host_name_row")
        let title = textLabel("This Mac · Host Name", .zero, size: 11, weight: .semibold)
        title.frame.size.width = ceil(title.requiredSingleLineWidth) + 8
        row.addSubview(title)
        if projection.env_override {
            let value = textLabel(projection.effective, .zero, size: 11)
            value.identifier = NSUserInterfaceItemIdentifier("host_name_override_value")
            value.isSelectable = true
            value.maximumNumberOfLines = 2
            value.lineBreakMode = .byWordWrapping
            value.cell?.truncatesLastVisibleLine = true
            value.toolTip = projection.effective
            value.setAccessibilityLabel("Host Name: \(projection.effective)")
            let explanation = "CITO_HOST_NAME override"
            let width = ceil(measureTextWidth(explanation, font: .systemFont(ofSize: 10))) + 6
            let override = textLabel(explanation, NSRect(x: 0, y: 0, width: width, height: 0), size: 10, color: CitoPalette.secondaryText)
            override.identifier = NSUserInterfaceItemIdentifier("host_name_env_override")
            override.toolTip = "The host name is read-only while CITO_HOST_NAME is set."
            row.addSubview(value); row.addSubview(override)
            row.layoutForWidth = { row in
                layoutBar(in: row, insetLeft: 0, insetRight: 0, y: 0, height: row.bounds.height,
                          leading: [title], flexible: value, trailing: [override])
            }
            return row
        }

        let field = makeEditableField("host_name", frame: NSRect(x: 0, y: 0, width: 0, height: 24),
                                      placeholder: "System name", value: hostNameEditor.draft ?? projection.configured ?? "",
                                      accessibilityLabel: "Host Name")
        field.delegate = delegate
        let error = textLabel("", .zero, size: 10, color: CitoPalette.dangerText)
        error.identifier = NSUserInterfaceItemIdentifier("host_name_error")
        error.maximumNumberOfLines = 2
        error.lineBreakMode = .byWordWrapping
        error.cell?.truncatesLastVisibleLine = true
        let save = MenuControl("Save", frame: NSRect(x: 0, y: 0, width: 0, height: 24))
        save.identifier = NSUserInterfaceItemIdentifier("save_host_name")
        save.reservedTitles = ["Save", "Saving…", "✓ Saved"].map { ($0, nil) }
        save.pressed = { [weak self] in
            guard let self else { return }
            saveHostName()
            rebuildSettingsPanel(preservingEditor: true, tabs: [.hubs])
        }
        row.addSubview(field); row.addSubview(error); row.addSubview(save)
        updateHostNameFeedback(field: field, save: save, title: title, error: error, in: row, projection: projection)
        return row
    }

    func refreshMountedHostNameFeedback() {
        guard let projection = hostNameSettings, !projection.env_override,
              let field = settingsFieldControls["host_name"], let row = field.superview as? WidthRelayoutView,
              let title = row.subviews.first,
              let save: MenuControl = findView(in: row, id: "save_host_name"),
              let error = row.subviews.first(where: { $0.identifier?.rawValue == "host_name_error" }) as? NSTextField else { return }
        updateHostNameFeedback(field: field, save: save, title: title, error: error, in: row, projection: projection)
    }

    private func updateHostNameFeedback(field: NSTextField, save: MenuControl, title: NSView, error: NSTextField, in row: WidthRelayoutView,
                                        projection: HostNameSettings) {
        let help = "Leave blank to use the system name: \(projection.os_default)."
        field.toolTip = help
        field.setAccessibilityHelp(help)
        if field.currentEditor() == nil { field.stringValue = hostNameEditor.draft ?? projection.configured ?? "" }
        var message: String?
        switch hostNameEditor.settlement {
        case .pending:
            save.setPending("Saving…")
        case .saved:
            save.clearFeedback(title: "✓ Saved", accessibilityLabel: "Host name saved")
            save.toolTip = "Host name saved"
            save.isEnabled = false
        case .idle, .error:
            if case let .error(detail) = hostNameEditor.settlement { message = detail }
            save.clearFeedback(title: "Save", accessibilityLabel: "Save Host Name")
            save.toolTip = "Save Host Name"
            save.isEnabled = !draftEditFenceActive && hostNameEditor.draft.map { !$0.unicodeScalars.elementsEqual((projection.configured ?? "").unicodeScalars) } == true
        }
        error.isHidden = message == nil
        error.stringValue = message ?? ""
        error.toolTip = message
        let defaultName = projection.os_default
        row.layoutForWidth = { row in
            if !error.isHidden, let font = error.font {
                let width = min(170, measureTextWidth(error.stringValue, font: font))
                error.frame.size = NSSize(width: width, height: min(row.bounds.height, error.measuredHeight(forWidth: width)))
            }
            layoutBar(in: row, insetLeft: 0, insetRight: 0, y: 0, height: row.bounds.height,
                      leading: [title], flexible: field, trailing: [error, save])
            let placeholder = measureTextWidth(defaultName, font: .systemFont(ofSize: 12)) <= field.bounds.width - 8
                ? defaultName : "System name"
            field.setEntryPlaceholder(placeholder)
        }
    }

    func mountTrustPills(in card: NSView, id: String, title: String, x: CGFloat, y: CGFloat,
                                 allowance: CGFloat, enabled: Bool = true, selected: HubTrust,
                                 changed: @escaping (HubTrust) -> Void) {
        let label = textLabel(title, NSRect(x: 14, y: 0, width: 0, height: 0),
                              size: CitoMetrics.supportingText, weight: .semibold, color: CitoPalette.secondaryText)
        label.frame.size.width = label.requiredSingleLineWidth
        label.frame.origin.y = y + (26 - label.frame.height) / 2
        let trackX = max(x, label.frame.maxX + CitoMetrics.relatedGap)
        let help = "Fences incoming messages with a prompt-injection warning before waking coding agents"
        label.toolTip = help
        card.addSubview(label)
        let pills = HubTrust.allCases.map { trust in
            let pill = MenuControl(trust.title, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(trust.title), height: 22))
            pill.identifier = NSUserInterfaceItemIdentifier("\(id):\(trust.rawValue)")
            pill.toolTip = help
            pill.setAccessibilityHelp(help)
            pill.isEnabled = enabled
            pill.pressed = { changed(trust) }
            return pill
        }
        SegmentBar.mount(in: card, frame: NSRect(x: trackX, y: y, width: card.bounds.width - trackX - 14 - allowance, height: 26),
                           id: id + "_track", segments: pills,
                           selected: pills.first { $0.identifier?.rawValue == "\(id):\(selected.rawValue)" })
    }

    func selectMountedTrust(in root: NSView, id: String, trust: HubTrust) {
        if let track: SegmentBar = findView(in: root, id: id + "_track"),
           let pill: MenuControl = findView(in: track, id: "\(id):\(trust.rawValue)") { track.select(pill) }
    }

    var displayedFormTrust: HubTrust {
        hubForm.displayedTrust(knownHubs: settings?.hubs ?? hubs)
    }

    func refreshMountedHubTrust() {
        if let root = settingsPanel?.contentView { selectMountedTrust(in: root, id: "settings_hub_trust", trust: displayedFormTrust) }
    }
}
