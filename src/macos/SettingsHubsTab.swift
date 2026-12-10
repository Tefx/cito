import AppKit

let copyMCPTitle = "Copy MCP URL"
let copiedMCPTitle = "✓ MCP URL Copied"

func makeMCPCopyControl(id: String, height: CGFloat = 24) -> MenuControl {
    let control = MenuControl(copyMCPTitle, frame: NSRect(x: 0, y: 0, width: 0, height: height), radius: 6)
    control.identifier = NSUserInterfaceItemIdentifier(id)
    control.reservedTitles = [(copyMCPTitle, nil), (copiedMCPTitle, nil)]
    return control
}

private final class SettingsHubForm: SurfaceView {
    var settlementFocus: [String]?
    var equalColumns: (left: [NSView], right: [NSView])? { didSet { layoutEqualColumns() } }
    private var errorSlot: (label: NSTextField, midY: CGFloat, height: CGFloat)?
    private var mcpRow: (view: NSView, url: String)?

    @discardableResult
    func setMCPURL(_ url: String?, copy: @escaping (String, MenuControl) -> Void) -> Bool {
        guard mcpRow?.url != url else { return false }
        let oldHeight: CGFloat = mcpRow == nil ? 0 : 32
        mcpRow?.view.removeFromSuperview()
        mcpRow = nil
        if let url {
            let row = NSView(frame: NSRect(x: 0, y: 40, width: bounds.width, height: 24))
            row.identifier = NSUserInterfaceItemIdentifier("hub_mcp_row")
            row.autoresizingMask = [.width]
            let title = textLabel("MCP URL", NSRect(x: 0, y: 0, width: 52, height: 14),
                                  size: 10, weight: .semibold, color: CitoPalette.secondaryText)
            let label = textLabel(url, NSRect(x: 0, y: 0, width: 0, height: 16), size: 11.5, weight: .medium)
            label.identifier = NSUserInterfaceItemIdentifier("hub_mcp_url")
            label.lineBreakMode = .byTruncatingMiddle; label.toolTip = url
            let control = makeMCPCopyControl(id: "copy_remote_hub_mcp_url")
            control.pressed = { [weak control] in if let control { copy(url, control) } }
            for view in [title, label, control] as [NSView] { row.addSubview(view) }
            layoutBar(in: row, insetLeft: 14, insetRight: 14, y: 0, height: 24, leading: [title], flexible: label, trailing: [control])
            mcpRow = (row, url)
        }
        let delta = (mcpRow == nil ? 0 : 32) - oldHeight
        if delta != 0 {
            // Grow below the existing fields so the live editor stays in place.
            frame = NSRect(x: frame.minX, y: frame.minY - delta, width: frame.width, height: frame.height + delta)
            for child in subviews where !["cancel_add_hub", "submit_add_hub"].contains(child.identifier?.rawValue ?? "") {
                child.frame.origin.y += delta
            }
            errorSlot?.midY += delta
        }
        if let mcpRow { addSubview(mcpRow.view) }
        return delta != 0
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        guard bounds.width != oldSize.width else { return }
        layoutEqualColumns()
        layoutError()
    }

    func setError(_ error: Companion.HubInlineError?, frame: NSRect, maximumLines: Int = 0) {
        guard let error else {
            errorSlot?.label.removeFromSuperview()
            errorSlot = nil
            return
        }
        let label = errorSlot?.label ?? NSTextField(labelWithString: error.message)
        label.stringValue = error.message; label.toolTip = error.message
        label.font = .systemFont(ofSize: 10)
        label.textColor = CitoPalette.dangerText
        label.maximumNumberOfLines = maximumLines
        label.lineBreakMode = .byWordWrapping
        label.cell?.truncatesLastVisibleLine = maximumLines > 0
        label.frame = frame
        if errorSlot == nil {
            label.identifier = NSUserInterfaceItemIdentifier("add_hub_error")
            label.autoresizingMask = [.width]
            addSubview(label)
        }
        errorSlot = (label, frame.midY, frame.height)
        layoutError()
    }

    private func layoutError() {
        guard let (label, midY, capacity) = errorSlot else { return }
        var frame = label.frame
        frame.size.height = min(capacity, label.measuredHeight(forWidth: frame.width))
        frame.origin.y = midY - frame.height / 2
        label.frame = frame
    }

    private func layoutEqualColumns() {
        guard let (left, right) = equalColumns else { return }
        let available = max(0, bounds.width - 28 - 8)
        let leftWidth = floor(available / 2)
        for view in left { view.frame.size.width = leftWidth }
        for view in right {
            view.frame.origin.x = 14 + leftWidth + 8
            view.frame.size.width = available - leftWidth
        }
    }
}

private final class SettingsHubsView: NSView, NSTextFieldDelegate {
    static let minimumHeight: CGFloat = 368
    weak var companion: Companion?
    // Nil when the Hub form occupies the rows' space.
    var renderedRows: [Hub]?

    func control(_ control: NSControl, textShouldBeginEditing fieldEditor: NSText) -> Bool {
        companion?.control(control, textShouldBeginEditing: fieldEditor) ?? false
    }

    // The host name has its own draft, independent of the Hub form.
    func controlTextDidChange(_ notification: Notification) {
        guard let field = notification.object as? NSTextField, let companion else { return }
        companion.editHostName(field.stringValue)
        companion.refreshMountedHostNameFeedback()
    }

    func controlTextDidEndEditing(_ notification: Notification) {
        companion?.controlTextDidEndEditing(notification)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        companion?.control(control, textView: textView, doCommandBy: selector) ?? false
    }
}

extension Hub {
    var settingsRowDetail: String? {
        switch readiness {
        case .connected: return diagnostic
        case .connecting, .offline: return diagnostic ?? readiness.detail
        default: return readiness.labelAndDetail
        }
    }

    func representsSettingsDiagnostic(_ text: String) -> Bool {
        text == settingsRowDetail || (readiness.requiresAuthentication && representsDiagnostic(text))
    }

    var settingsRowSubtitle: String {
        let local = is_builtin == true
        let auth = ["none":"No Auth", "token":"Shared Token", "oidc":"Team Sign-In"][auth_mode] ?? "Network"
        let endpoint = url.replacingOccurrences(of: "^https?://", with: "", options: .regularExpression)
        let identity = local ? "Built-in on this Mac" : "\(endpoint) · \(auth) · \(HubTrust(projected: trust).title)"
        let account = enabled ? (local ? "Signed in as @\(user ?? "local")" : user.map { "@\($0)" }) : nil
        return [identity, account, settingsRowDetail].compactMap { $0 }.joined(separator: " · ")
    }
}

extension Companion {
    var resolvedSettingsHubs: [Hub] {
        if let settings {
            return settings.hubs.map { hub in
                // Settings owns the configured rows. Live readiness can lag a
                // committed settings receipt, so only borrow from the same authority.
                let readiness = hubs.first {
                    hub.enabled && $0.enabled && $0.name == hub.name && hub.sharesChannelAuthority(with: $0)
                } ?? hub
                return Hub(name: hub.name, url: hub.url, auth_mode: hub.auth_mode, enabled: hub.enabled,
                    is_default: hub.is_default, status: readiness.status, user: hub.user, error: readiness.error, issuer: hub.issuer,
                    client_id: hub.client_id, is_builtin: hub.is_builtin, can_login: readiness.can_login, redirect_port: hub.redirect_port,
                    principal_id: hub.principal_id, authority_epoch: hub.authority_epoch, trust: hub.trust, endpoint: hub.endpoint, capabilities: readiness.capabilities,
                    mcp_enabled: hub.mcp_enabled, mcp_url: hub.mcp_url)
            }
        }
        return hubs.map { hub in
            Hub(name: hub.name, url: "", auth_mode: hub.auth_mode, enabled: hub.enabled,
                is_default: hub.is_default, status: hub.status, user: hub.user, error: hub.error,
                issuer: nil, client_id: nil, is_builtin: hub.is_builtin, can_login: hub.can_login,
                principal_id: hub.principal_id, authority_epoch: hub.authority_epoch, trust: hub.trust, endpoint: hub.endpoint, capabilities: hub.capabilities)
        }
    }

    func reconcileHubSettings(_ value: SettingsPayload, savedRequest: String?, confirmHubSave: Bool, savedHub: String?) {
        if let submission = hostPort.submission, savedRequest == submission.requestId {
            hostPort.submission = nil
            let draftPort = hostPort.draft.flatMap { Int($0.trimmingCharacters(in:.whitespacesAndNewlines)) }
            let saved = value.host_hub.port == submission.port && value.host_hub.error == nil &&
                (hostPort.draft == nil || draftPort == submission.port)
            feedback.set(.init(.hostPort), until: saved ? Date().addingTimeInterval(1.2) : nil)
            hostPort.error = nil
            if saved {
                // Applying a port while sharing is stopped must not hide the port row.
                hostPort.draft = value.host_hub.enabled ? nil : "\(submission.port)"
            }
        }
        if confirmHubSave, let pending = hubForm.pendingSave, savedRequest == pending.requestId {
            let profile = pending.profile
            let saved: Hub?
            if let savedHub {
                saved = value.hubs.first { $0.name == savedHub }
            } else {
                let candidates = value.hubs.filter { profile.matches(url: $0.url, endpoint: $0.endpoint) }
                if pending.nameExplicit || hubForm.isEditing { saved = candidates.first { $0.name == profile.name } }
                else { saved = candidates.count == 1 && candidates[0].is_builtin != true ? candidates[0] : nil }
            }
            hubForm.error = nil
            finishHubSave(pending, savedName: savedHub ?? saved?.name, saved: saved)
        }
        if hubForm.pendingSave == nil, let initial = hubForm.initialHub,
           let saved = value.hubs.first(where: { $0.name == initial.name && initial.matches(url: $0.url, endpoint: $0.endpoint) })?.formProfile,
           saved != initial || !saved.url.utf8.elementsEqual(initial.url.utf8) {
            // A passive refresh also completes a payload-free receipt.
            updateHubFormProfile(saved, replacing: initial)
        }
    }

    private func updateHubFormProfile(_ saved: HubFormProfile, replacing previous: HubFormProfile) {
        // Update untouched fields without overwriting draft edits made during the save.
        if !hubForm.urlEdited, hubForm.url.utf8.elementsEqual(previous.url.utf8), !previous.url.utf8.elementsEqual(saved.url.utf8) {
            hubForm.url = saved.url
            if let field = settingsFieldControls["settings_hub_url"] {
                if let editor = field.currentEditor() as? NSTextView {
                    if !editor.hasMarkedText(), editor.string.utf8.elementsEqual(previous.url.utf8) {
                        field.stringValue = saved.url
                    }
                } else { field.stringValue = saved.url }
            }
        }
        if hubForm.auth == previous.auth { hubForm.auth = saved.auth }
        if hubForm.user == previous.user, previous.user != saved.user {
            hubForm.user = saved.user
            updateUnfocusedHubField("settings_hub_user", saved.user)
        }
        if hubForm.issuer == previous.issuer, previous.issuer != saved.issuer {
            hubForm.issuer = saved.issuer
            updateUnfocusedHubField("settings_hub_issuer", saved.issuer)
        }
        if hubForm.clientId == previous.clientId, previous.clientId != saved.clientId {
            hubForm.clientId = saved.clientId
            updateUnfocusedHubField("settings_hub_client_id", saved.clientId)
        }
        if hubForm.redirectPort == previous.redirectPort, previous.redirectPort != saved.redirectPort {
            hubForm.redirectPort = saved.redirectPort
            updateUnfocusedHubField("settings_hub_redirect_port", saved.redirectPort)
        }
        hubForm.mode = .edit(saved)
    }

    func finishHubSave(_ pending: PendingHubSave, savedName: String?, saved: Hub? = nil) {
        hubForm.pendingSave = nil
        if hubForm.generation == pending.generation {
            if settingsVisible, let root = settingsPanel?.contentView,
               let form: SettingsHubForm = findView(in: root, id: "add_hub_form"),
               let responder = settingsPanel?.firstResponder,
               (settingsFieldControls.values.contains { $0.isDescendant(of: form) && $0.currentEditor() === responder } ||
                (responder as? NSView)?.identifier?.rawValue == "submit_add_hub") {
                form.settlementFocus = ["edit_hub:\(savedName ?? pending.profile.name)", "open_add_hub"]
            }
            hubForm = HubFormState()
        } else {
            var profile = saved?.formProfile ?? pending.profile
            if let savedName { profile.name = savedName }
            let automaticDraft = hubForm.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            let name = automaticDraft ? (hubForm.proposedName ?? "") : normalizeHubName(hubForm.name)
            let endpoint = hubForm.knownEndpoint(knownHubs: settings?.hubs ?? hubs)
            let draft = hubForm.effectiveURL
            let sameEndpoint = profile.matches(url: draft, endpoint: endpoint) || pending.profile.url.utf8.elementsEqual(draft.utf8)
            let identityKnown = savedName != nil || pending.nameExplicit || hubForm.isEditing
            let sameAutomaticHub = automaticDraft && !pending.nameExplicit && sameEndpoint
            if identityKnown && (hubForm.isEditing || sameAutomaticHub || (name == profile.name && (!automaticDraft || sameEndpoint))) {
                if sameAutomaticHub {
                    // The daemon has consumed the blank-name request; retain its chosen identity.
                    hubForm.name = profile.name
                    updateUnfocusedHubField("settings_hub_name", profile.name)
                }
                updateHubFormProfile(profile, replacing: pending.profile)
                if hubForm.auth == "auto" { hubForm.auth = saved?.auth_mode ?? "none" }
            }
        }
    }

    var hubSettlementFocus: [String]? {
        let form: SettingsHubForm? = settingsPanel?.contentView.flatMap { findView(in: $0, id: "add_hub_form") }
        return form?.settlementFocus
    }

    private func updateUnfocusedHubField(_ id: String, _ value: String) {
        if let field = settingsFieldControls[id], field.currentEditor() == nil { field.stringValue = value }
    }

    func refreshMountedHubFormFeedback() {
        guard hubForm.isOpen, let root = settingsPanel?.contentView,
              let submit: MenuControl = findView(in: root, id: "submit_add_hub") else { return }
        if hubForm.pendingSave != nil {
            submit.setPending(hubForm.isEditing ? "Saving…" : "Adding…")
        } else {
            let title = hubForm.isEditing ? (editingBuiltinHub ? "Save" : "Save Hub") : "Join Hub"
            submit.clearFeedback(title: title, accessibilityLabel: title)
            submit.isEnabled = !draftEditFenceActive
            submit.toolTip = title
        }
        if let add: MenuControl = findView(in: root, id: "open_add_hub") { add.isEnabled = !draftEditFenceActive && hubForm.pendingSave == nil }
        refreshMountedOIDCDisclosure()
        if settingsFieldControls["settings_hub_url"]?.currentEditor() == nil { refreshMountedHubTrust() }
        settingsFieldControls["settings_hub_name"]?.placeholderString = hubNamePlaceholder
        if let form = submit.superview as? SettingsHubForm,
           let cancel: MenuControl = findView(in: form, id: "cancel_add_hub") {
            if updateHubFormMCPRow(form), let scroll = form.enclosingScrollView, let document = scroll.documentView {
                preserveHubViewport(in: scroll, fitting: document)
            }
            // Use the space beside the actions until the full layout can expand
            // without moving the clip view or detaching the field editor.
            let height: CGFloat = 26
            form.setError(hubForm.error, frame: NSRect(x: 14, y: cancel.frame.midY - height / 2,
                                                     width: cancel.frame.minX - 14 - CitoMetrics.gap, height: height), maximumLines: 2)
        }
    }

    @discardableResult
    private func updateHubFormMCPRow(_ form: SettingsHubForm) -> Bool {
        let hub = hubForm.initialHub.flatMap { initial in
            settings?.hubs.first { $0.name == initial.name && initial.matches(url: $0.url, endpoint: $0.endpoint) }
        }
        return form.setMCPURL(hub?.advertisedMCPURL) { [weak self] url, control in
            self?.copyText(url, control: control, feedback: copiedMCPTitle)
        }
    }

    private var sharingError: String? {
        (settings?.host_hub.error?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 }
    }

    var hostError: HubInlineError? {
        hostPort.error ?? (hostDiagnosticOwnedByBanner ? nil : sharingError.map { .init($0) })
    }
    var hostExpanded: Bool { settings?.host_hub.enabled == true || hostPort.pending || hostPort.draft != nil || hostError != nil }
    func refreshMountedHostPortFeedback() {
        guard let root = settingsPanel?.contentView,
              let card: NSView = findView(in: root, id: "host_hub_card"),
              let toggle: MenuControl = findView(in: card, id: "toggle_host_hub") else { return }
        if let host = settings?.host_hub,
           let endpoint: NSTextField = findView(in: card, id: "host_hub_endpoint"),
           let mcp: MenuControl = findView(in: card, id: "copy_host_hub_mcp_url"),
           let invite: MenuControl = findView(in: card, id: "copy_hub_invite") {
            updateHostAddressActions(host, endpoint: endpoint, mcp: mcp, invite: invite)
        }
        selectMountedTrust(in: card, id: "host_hub_trust", trust: HubTrust(projected: settings?.host_hub.trust))
        let apply: MenuControl? = findView(in: card, id: "apply_host_hub_port")
        if let apply { updateHostPortApply(apply, committedPort: settings?.host_hub.port ?? 4291) }
        let existing: NSTextField? = findView(in: card, id: "host_hub_error")
        guard let error = hostError else { existing?.removeFromSuperview(); return }
        let notice = error.message
        let label = existing ?? NSTextField(labelWithString: notice)
        if existing == nil {
            let nameRow: NSView? = findView(in: card, id: "host_name_row")
            if apply == nil || nameRow != nil,
               let title: NSTextField = findView(in: card, id: "host_hub_title"),
               let status: NSView = findView(in: card, id: "host_hub_status") {
                title.frame.size.width = min(title.frame.width, ceil(title.requiredSingleLineWidth) + 4)
                let x = title.frame.maxX + CitoMetrics.gap
                label.frame = NSRect(x: x, y: toggle.frame.midY - 7, width: max(0, status.frame.minX - CitoMetrics.gap - x), height: 14)
            } else {
                label.frame = NSRect(x: 14, y: toggle.frame.minY - 14, width: card.bounds.width - 28, height: 14)
            }
            label.font = .systemFont(ofSize: 11)
        }
        if existing == nil || (label.stringValue != notice &&
            measureWrappedHeight(notice, width: label.bounds.width, font: .systemFont(ofSize: 11)) > label.bounds.height) {
            label.maximumNumberOfLines = 1
            label.lineBreakMode = .byTruncatingTail
        }
        label.stringValue = notice; label.toolTip = notice
        label.textColor = error.advisory ? CitoPalette.warningText : CitoPalette.dangerText
        if existing == nil {
            label.identifier = NSUserInterfaceItemIdentifier("host_hub_error")
            label.autoresizingMask = [.width]
            card.addSubview(label)
        }
    }

    private func updateHostAddressActions(_ host: HostHubSummary, endpoint: NSTextField, mcp: MenuControl, invite: MenuControl) {
        let selectedLan = hostHubAddress == "lan" || host.tailscale_url == nil
        let address = (selectedLan ? host.lan_url : host.tailscale_url) ?? host.endpoint_url
        let inviteCode = (selectedLan ? host.lan_invite_command : host.tailscale_invite_command) ?? host.invite_command
        endpoint.stringValue = address; endpoint.toolTip = address
        endpoint.textColor = host.enabled ? .labelColor : CitoPalette.secondaryText
        let running = host.enabled && host.running
        let url = running ? nonemptyMCPURL(selectedLan ? host.lan_mcp_url : host.tailscale_mcp_url)
            ?? nonemptyMCPURL(host.mcp_url) : nil
        mcp.isEnabled = url != nil
        mcp.toolTip = url != nil ? copyMCPTitle : (running ? "No MCP URL is available" : "Start sharing to copy the MCP URL")
        mcp.pressed = { [weak self, weak mcp] in
            if let url { self?.copyText(url, control: mcp, feedback: copiedMCPTitle) }
        }
        invite.isEnabled = running
        let unavailable = !running || sharingError != nil
        invite.style = unavailable ? .neutral : .prominent
        invite.toolTip = !host.enabled ? "Enable sharing and apply the port before inviting other Macs"
            : unavailable ? "Hub sharing is unavailable. This invite will work after the server recovers." : nil
        invite.pressed = { [weak self, weak invite] in self?.copyText(inviteCode, control: invite, feedback: "✓ Invite Copied") }
    }

    private func updateHostPortApply(_ apply: MenuControl, committedPort: Int) {
        if hostPort.pending { apply.setPending("Applying…"); return }
        apply.clearFeedback(title: "Apply", accessibilityLabel: "Apply")
        apply.toolTip = "Apply"
        apply.isEnabled = !draftEditFenceActive && Int((hostPort.draft ?? "\(committedPort)").trimmingCharacters(in: .whitespacesAndNewlines)) != committedPort
        if !apply.isEnabled { apply.showFeedback("✓ Saved", key: .init(.hostPort)) }
    }

    private func updateOIDCDisclosure(_ control: MenuControl) {
        var draft = hubForm
        draft.oidcManualExpanded = false
        control.isEnabled = !draftEditFenceActive && !draft.oidcExpanded
        control.toolTip = control.isEnabled ? control.label.stringValue : (draft.isEditing
            ? "Restore saved OIDC settings to collapse manual fields"
            : "Clear manual OIDC fields to return to automatic discovery")
    }

    func refreshMountedOIDCDisclosure() {
        guard let root = settingsPanel?.contentView, let control: MenuControl = findView(in: root, id: "manual_hub_oidc") else { return }
        updateOIDCDisclosure(control)
    }

    var editingBuiltinHub: Bool {
        hubForm.isEditing && (settings?.hubs.first { $0.name == hubForm.originalName }?.is_builtin ?? hubs.first { $0.name == hubForm.originalName }?.is_builtin) == true
    }
    func syncAddHubFieldsFromControls() {
        guard !draftEditFenceActive, hubForm.isOpen else { return }
        if editingBuiltinHub, let hub = settings?.hubs.first(where: { $0.name == hubForm.originalName }) { hubForm.name = hub.name; hubForm.url = hub.url }
        for (id, key) in HubFormState.fieldKeys where key != \.url || hubForm.urlChanged {
            if let field = settingsFieldControls[id] { hubForm[keyPath: key] = field.currentEditor()?.string ?? field.stringValue }
        }
        refreshMountedOIDCDisclosure()
    }

    private func validHostPort(_ raw: String) -> Int? {
        guard let port = Int(raw.trimmingCharacters(in:.whitespacesAndNewlines)), (1...65535).contains(port) else {
            let owner = bannerOwner(surface: .settings, op: "set_host_hub", target: "port", inlineTarget: .hostPort)
            updateActionBanner("Port must be an integer from 1 to 65535.", owner: owner)
            feedback.expire(.init(.hostPort))
            rebuildSettingsPanel(preservingEditor: true, tabs: [.hubs])
            return nil
        }
        return port
    }

    func handlePasteHubInvite() {
        guard hubInvite.requestId == nil else { return }
        let raw = readPasteboardString().trimmingCharacters(in:.whitespacesAndNewlines)
        let isURL = (raw.hasPrefix("http://") || raw.hasPrefix("https://")) && URL(string:raw)?.host != nil
        let isCLI = raw.hasPrefix("cito setup ") && raw.contains("--url")
        let invite = raw.data(using:.utf8).flatMap { try? JSONSerialization.jsonObject(with:$0) } as? [String:Any]
        let inviteURL = (invite?["url"] as? String).flatMap { URL(string:$0) }
        let isJSON = inviteURL?.host != nil && ["http", "https"].contains(inviteURL?.scheme ?? "")
        let owner = bannerOwner(surface: .settings, op: "paste_hub_invite")
        guard isURL || isCLI || isJSON else {
            updateActionBanner("Clipboard does not contain a valid Hub invite or http(s):// URL.", owner: owner)
            rebuildSettingsPanel(tabs: []); return
        }
        // One authoritative parser in the daemon handles every invite format.
        // Clipboard text is data, never a shell command to execute.
        updateActionBanner(nil, owner: owner)
        feedback.expire(.init(.invite))
        let requestId = UUID().uuidString
        hubInvite.requestId = requestId
        emit(["op":"paste_hub_invite","invite":raw,"request_id":requestId])
        rebuildSettingsPanel(preservingEditor: true, tabs: [.hubs])
    }

    func refreshMountedHubInviteFeedback() {
        guard let root = settingsPanel?.contentView,
              let button: MenuControl = findView(in: root, id: "paste_hub_invite") else { return }
        updateHubInviteButton(button)
    }

    private func updateHubInviteButton(_ button: MenuControl) {
        if hubInvite.requestId != nil { button.setPending("Joining…"); return }
        let title = "Join from Clipboard"
        button.clearFeedback(title: title, accessibilityLabel: title)
        button.setLeadingSymbol("doc.on.clipboard")
        button.toolTip = title
        button.isEnabled = true
        button.showFeedback("✓ Joined", key: .init(.invite))
    }

    private func makeHostNameRow(frame: NSRect, projection: HostNameSettings, delegate: SettingsHubsView) -> NSView {
        let row = WidthRelayoutView(frame: frame)
        row.autoresizingMask = [.width]
        row.identifier = NSUserInterfaceItemIdentifier("host_name_row")
        let title = textLabel("Host Name", NSRect(x: 0, y: 0, width: 66, height: 0), size: 11, weight: .semibold)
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
            if field.placeholderString != placeholder { field.placeholderString = placeholder }
        }
    }

    private func mountTrustPills(in card: NSView, id: String, title: String, x: CGFloat, y: CGFloat,
                                 allowance: CGFloat, enabled: Bool = true, selected: HubTrust, handoff: SegmentedPillStrip.Handoff?,
                                 changed: @escaping (HubTrust) -> Void) {
        let label = textLabel(title, NSRect(x: 14, y: y + 6, width: x - 20, height: 14),
                              size: 10, weight: .semibold, color: CitoPalette.secondaryText)
        card.addSubview(label)
        let pills = HubTrust.allCases.map { trust in
            let pill = MenuControl(trust.title, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(trust.title), height: 22))
            pill.identifier = NSUserInterfaceItemIdentifier("\(id):\(trust.rawValue)")
            pill.isEnabled = enabled
            pill.pressed = { changed(trust) }
            return pill
        }
        mountSettingsPills(in: card, frame: NSRect(x: x, y: y, width: card.bounds.width - x - 14 - allowance, height: 26),
                           id: id + "_track", geometry: CitoMetrics.hubSegments, pills: pills,
                           selected: pills.first { $0.identifier?.rawValue == "\(id):\(selected.rawValue)" }, handoff: handoff)
    }

    private func selectMountedTrust(in root: NSView, id: String, trust: HubTrust) {
        if let track: SegmentedPillStrip = findView(in: root, id: id + "_track"),
           let pill: MenuControl = findView(in: track, id: "\(id):\(trust.rawValue)") { track.select(pill) }
    }

    func refreshMountedHubTrust() {
        if let root = settingsPanel?.contentView {
            selectMountedTrust(in: root, id: "settings_hub_trust", trust: hubForm.displayedTrust(knownHubs: settings?.hubs ?? hubs))
        }
    }

    func buildHubsTab(in scroll: NSScrollView, handoffs: [String: SegmentedPillStrip.Handoff]) {
        let cardWidth = scroll.contentSize.width - 32
        let fieldWidth = cardWidth - 28
        let allowance = settingsScrollerAllowance(scroll)
        let hubsView = SettingsHubsView(frame: NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: SettingsHubsView.minimumHeight))
        hubsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.hubs.scrollId)
        hubsView.isHidden = settingsActiveTab != "hubs"
        hubsView.companion = self

        let hostHub = settings?.host_hub ?? HostHubSummary(
            enabled: false, running: false, port: 4291,
            endpoint_url: "http://127.0.0.1:4291", token: "",
            invite_command: "cito setup --hub lan --url http://127.0.0.1:4291 --default", auth_mode: nil, error: nil
        )
        let hubError = sharingError
        let hasAddressChoice = hostHub.tailscale_url != nil && hostHub.lan_url != nil && hostHub.tailscale_url != hostHub.lan_url
        let noticeHeight = hostError.map {
            max(18, measureWrappedHeight($0.message, width: fieldWidth - allowance, font: .systemFont(ofSize: 11)))
        } ?? 0
        let nameHeight: CGFloat = 28
        let nameSpace: CGFloat = hostNameSettings == nil ? 0 : nameHeight + 6
        let addressHeight: CGFloat = hasAddressChoice ? (nameSpace == 0 ? 160 : 146) : (nameSpace == 0 ? 120 : 112)
        let sharingHeight: CGFloat = hostExpanded ? addressHeight + 32 + (noticeHeight == 0 ? 0 : noticeHeight + 10) : 46
        let hostHeight = sharingHeight + nameSpace
        let hostCard = roundedView(NSRect(x: 16, y: 356 - hostHeight, width: cardWidth, height: hostHeight), radius: 10,
            color: .labelColor.withAppearanceAlpha(0.045), border: .labelColor.withAppearanceAlpha(0.08))
        hostCard.autoresizingMask = [.width]
        hostCard.identifier = NSUserInterfaceItemIdentifier("host_hub_card")
        let hostTitle=textLabel(hostHub.enabled && !hostHub.running && hostError == nil ? "Share This Mac as a Hub · Starting…" : "Share This Mac as a Hub", NSRect(x:14,y:0,width:280,height:17),size:13,weight:.semibold)
        hostTitle.identifier = NSUserInterfaceItemIdentifier("host_hub_title")
        hostCard.addSubview(hostTitle)
        if let error = hostError {
            let notice = error.message
            let subtitle = NSTextField(labelWithString: notice)
            subtitle.frame = NSRect(x:14,y:sharingHeight-34-noticeHeight,width:fieldWidth,height:noticeHeight)
            subtitle.font = .systemFont(ofSize: 11)
            subtitle.textColor = error.advisory ? CitoPalette.warningText : CitoPalette.dangerText
            subtitle.autoresizingMask = [.width]
            subtitle.identifier = NSUserInterfaceItemIdentifier("host_hub_error")
            subtitle.maximumNumberOfLines = 0; subtitle.lineBreakMode = .byWordWrapping; subtitle.cell?.wraps = true
            subtitle.toolTip = notice
            hostCard.addSubview(subtitle)
        }

        let startTitle = "Start Sharing", stopTitle = "Stop Sharing"
        let startingTitle = "Starting…", stoppingTitle = "Stopping…"
        let toggleTitle = hostHub.enabled ? stopTitle : startTitle
        let toggleHostBtn = MenuControl(toggleTitle, frame: NSRect(x:0,y:0,width:MenuControl.intrinsicWidth(toggleTitle),height:24),radius:6)
        toggleHostBtn.reservedTitles = [startTitle, stopTitle, startingTitle, stoppingTitle].map { ($0, nil) }
        toggleHostBtn.identifier = NSUserInterfaceItemIdentifier("toggle_host_hub")
        toggleHostBtn.style = .neutral
        let hostStatus=roundedView(NSRect(x:0,y:0,width:6,height:6),radius:3,color:hubError != nil ? CitoPalette.dangerText : hostHub.running ? CitoPalette.successText : CitoPalette.secondaryText)
        hostStatus.identifier=NSUserInterfaceItemIdentifier("host_hub_status")
        hostStatus.toolTip=hubError ?? (hostHub.running ? "Sharing is running" : hostHub.enabled ? "Sharing is starting" : "Sharing is stopped")
        hostStatus.setAccessibilityElement(true); hostStatus.setAccessibilityRole(.staticText); hostStatus.setAccessibilityLabel(hostStatus.toolTip)
        hostCard.addSubview(hostStatus)
        let nextHostEnabled = !hostHub.enabled
        toggleHostBtn.pressed = { [weak self] in
            guard let self, !self.isPending("set_host_hub", target: "sharing") else { return }
            let committedPort = self.settings?.host_hub.port ?? hostHub.port
            guard !nextHostEnabled || self.validHostPort("\(committedPort)") != nil else { return }
            self.emit(["op": "set_host_hub", "enabled": nextHostEnabled])
        }
        if isPending("set_host_hub", target: "sharing") { toggleHostBtn.setPending(hostHub.enabled ? stoppingTitle : startingTitle) }
        hostCard.addSubview(toggleHostBtn)
        layoutBar(in:hostCard,insetLeft:14,insetRight:14,y:hostExpanded ? hostHeight-34 : 11,height:24,flexible:hostTitle,trailing:[hostStatus,toggleHostBtn])

        if hostExpanded {
        let selectedLan = hostHubAddress == "lan" || hostHub.tailscale_url == nil
        mountTrustPills(in: hostCard, id: "host_hub_trust", title: "Inbound Trust", x: 96, y: 78,
                        allowance: allowance, selected: HubTrust(projected: hostHub.trust), handoff: handoffs["host_hub_trust_track"]) { [weak self, weak hostCard] trust in
            guard let self, let hostCard else { return }
            let committed = HubTrust(projected: self.settings?.host_hub.trust)
            guard trust != committed, !self.isPending("set_host_hub", target: "trust") else {
                self.selectMountedTrust(in: hostCard, id: "host_hub_trust", trust: committed)
                return
            }
            self.emit(["op": "set_host_hub", "target": "trust", "trust": trust.rawValue])
        }
        if hasAddressChoice {
            let pills = [("tailscale", "Tailscale"), ("lan", "Local IP")].map { mode, title in
                let pill = MenuControl(title, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(title), height: 22))
                pill.identifier = NSUserInterfaceItemIdentifier("host_hub_addr:\(mode)")
                pill.pressed = { [weak self] in self?.hostHubAddress = mode; self?.rebuildSettingsPanel() }
                return pill
            }
            mountSettingsPills(in: hostCard, frame: NSRect(x: 14, y: 114, width: fieldWidth - allowance, height: 26),
                id: "host_hub_addr_track", geometry: PillTrackGeometry(pillHeight: 22, pillRadius: 6), pills: pills,
                selected: pills[selectedLan ? 1 : 0], handoff: handoffs["host_hub_addr_track"])
        }
        let authMode=hostHub.auth_mode ?? (hostHub.token.isEmpty ? "none" : "token")
        let endpointLabel = textLabel("", NSRect(x: 0, y: 0, width: 0, height: 16), size: 11.5, weight: .medium)
        endpointLabel.font = .monospacedSystemFont(ofSize: 11.5, weight: .medium)
        endpointLabel.lineBreakMode = .byTruncatingMiddle
        endpointLabel.identifier = NSUserInterfaceItemIdentifier("host_hub_endpoint")
        hostCard.addSubview(endpointLabel)

        let copyMCP = makeMCPCopyControl(id: "copy_host_hub_mcp_url")
        let copyInvite = MenuControl("Copy Invite Code", frame: NSRect(x: 0, y: 48, width: MenuControl.intrinsicWidth("Copy Invite Code", leadingSymbol:"doc.on.doc"), height: 24), leadingSymbol: "doc.on.doc", radius: 6)
        copyInvite.identifier = NSUserInterfaceItemIdentifier("copy_hub_invite")
        copyInvite.reservedTitles = [("Copy Invite Code", "doc.on.doc"), ("✓ Invite Copied", nil)]
        let inviteActions = [copyMCP, copyInvite]
        for control in inviteActions { hostCard.addSubview(control) }
        updateHostAddressActions(hostHub, endpoint: endpointLabel, mcp: copyMCP, invite: copyInvite)
        let portLabel = textLabel("Port:",NSRect(x:0,y:12,width:ceil(measureTextWidth("Port:", font:.systemFont(ofSize:11))) + 4,height:15),size:11)
        let portField = makeEditableField("host_hub_port",frame:NSRect(x:0,y:12,width:58,height:24),placeholder:"Port",value:hostPort.draft ?? "\(hostHub.port)",accessibilityLabel:"Host Hub port")
        hostCard.addSubview(portLabel); hostCard.addSubview(portField)
        let noAuthTitle = "Access: No Auth", tokenTitle = "Access: Token", applyingAccessTitle = "Applying…"
        let auth=MenuControl(authMode=="none" ? noAuthTitle : tokenTitle,frame:NSRect(x:286,y:12,width:0,height:24),radius:6)
        auth.reservedTitles = [noAuthTitle, tokenTitle, applyingAccessTitle].map { ($0, nil) }
        auth.style = .neutral
        auth.identifier=NSUserInterfaceItemIdentifier("toggle_host_hub_auth")
        // Each control patches only its own field; sibling requests can settle independently.
        auth.pressed={ [weak self] in
            guard let self, !self.isPending("set_host_hub", target: "access") else { return }
            self.emit(["op":"set_host_hub","auth_mode":authMode=="none" ? "token" : "none"])
        }
        if isPending("set_host_hub", target: "access") { auth.setPending(applyingAccessTitle) }
        hostCard.addSubview(auth)
        let apply=MenuControl("Apply",frame:NSRect(x:394,y:12,width:0,height:24),radius:6)
        apply.identifier=NSUserInterfaceItemIdentifier("apply_host_hub_port")
        apply.reservedTitles = [("Apply", nil), ("Applying…", nil), ("✓ Saved", nil)]
        updateHostPortApply(apply, committedPort: hostHub.port)
        apply.pressed={ [weak self] in
            guard let self, !hostPort.pending else { return }
            let committedPort = settings?.host_hub.port ?? hostHub.port
            let raw = settingsFieldControls["host_hub_port"]?.stringValue ?? hostPort.draft ?? "\(committedPort)"
            guard let port = self.validHostPort(raw), port != committedPort else { return }
            let requestId = UUID().uuidString
            self.hostPort.error = nil
            feedback.expire(.init(.hostPort))
            self.hostPort.submission = HostHubSubmission(requestId: requestId, port: port)
            self.emit(["op":"set_host_hub","port":port,"request_id":requestId])
        }
        hostCard.addSubview(apply)
        layoutBar(in:hostCard,insetLeft:14,insetRight:14,y:48,height:24,flexible:endpointLabel,trailing:inviteActions)
        let copyToken=MenuControl("Copy Token",frame:NSRect(x:0,y:12,width:90,height:24))
        copyToken.identifier=NSUserInterfaceItemIdentifier("copy_host_hub_token"); copyToken.isHidden=authMode != "token" || hostHub.token.isEmpty
        copyToken.reservedTitles = [("Copy Token", nil), ("✓ Copied", nil)]
        copyToken.pressed={ [weak self, weak copyToken] in self?.copyText(hostHub.token,control:copyToken) }
        hostCard.addSubview(copyToken)
        layoutBar(in:hostCard,insetLeft:14,insetRight:14,y:12,height:24,leading:[portLabel,portField,apply,copyToken],trailing:[auth])
        }
        if let projection = hostNameSettings {
            let y = hostExpanded ? sharingHeight - 34 + 3 : sharingHeight
            hostCard.addSubview(makeHostNameRow(frame: NSRect(x: 14, y: y, width: fieldWidth, height: nameHeight),
                                               projection: projection, delegate: hubsView))
        }
        hubsView.addSubview(hostCard)
        let hubOffset: CGFloat = (hostExpanded ? 136 - hostHeight + (nameSpace > 0 ? 4 : 0) : 80 - nameSpace)

        let connectedTitle=textLabel("CONNECTED HUBS",NSRect(x:20,y:194+hubOffset,width:180,height:14),size:10,weight:.semibold,color:CitoPalette.secondaryText)
        hubsView.addSubview(connectedTitle)

        let pasteBtn = MenuControl("Join from Clipboard", frame: NSRect(x: 250, y: 190 + hubOffset, width: MenuControl.intrinsicWidth("Join from Clipboard", leadingSymbol:"doc.on.clipboard"), height: 22), leadingSymbol: "doc.on.clipboard", radius: 6)
        pasteBtn.identifier = NSUserInterfaceItemIdentifier("paste_hub_invite")
        pasteBtn.reservedTitles = [("Join from Clipboard", "doc.on.clipboard"), ("Joining…", nil), ("✓ Joined", nil)]
        updateHubInviteButton(pasteBtn)
        pasteBtn.pressed = { [weak self] in self?.handlePasteHubInvite() }
        hubsView.addSubview(pasteBtn)

        let addBtn = MenuControl("Add Hub…", frame: NSRect(x: 396, y: 190 + hubOffset, width: 104, height: 22), leadingSymbol: "plus", radius: 6)
        addBtn.identifier = NSUserInterfaceItemIdentifier("open_add_hub")
        addBtn.pressed = { [weak self] in
            guard let self, !draftEditFenceActive else { return }
            let open = self.hubForm.isEditing || !self.hubForm.isOpen
            self.hubForm = HubFormState(mode: open ? .add : .closed)
            self.rebuildSettingsPanel(revealAddHub: open, syncFields: false)
            if let field = self.hubFormFocusTarget() { self.settingsPanel?.makeFirstResponder(field) }
        }
        addBtn.isEnabled = !draftEditFenceActive && hubForm.pendingSave == nil
        hubsView.addSubview(addBtn)
        layoutBar(in:hubsView,insetLeft:16,insetRight:16,y:190+hubOffset,height:22,flexible:connectedTitle,trailing:[pasteBtn,addBtn])

        if hubForm.isOpen {
            let error = hubForm.error
            let errorHeight = error.map { measureWrappedHeight($0.message, width: fieldWidth - allowance, font: .systemFont(ofSize: 10)) } ?? 0
            let errorSpace: CGFloat = error == nil ? 0 : errorHeight + 6
            let isOIDC = !editingBuiltinHub && hubForm.auth == "oidc"
            let oidcExpanded = isOIDC && hubForm.oidcExpanded
            let caption: NSTextField?
            if editingBuiltinHub {
                caption = nil
            } else {
                let text = "Personal Hubs connect your Macs automatically; Team Sign-In (OIDC) Hubs start private to your account (@user) until shared with Everyone."
                let label = textLabel(text, NSRect(x: 14, y: oidcExpanded ? 40 : 60, width: fieldWidth, height: 0),
                                      size: 11, color: CitoPalette.secondaryText)
                label.identifier = NSUserInterfaceItemIdentifier("hub_visibility_caption")
                label.maximumNumberOfLines = 0
                label.lineBreakMode = .byWordWrapping
                label.frame.size.height = label.measuredHeight(forWidth: fieldWidth - allowance)
                caption = label
            }
            let captionHeight = caption?.frame.height ?? 0
            let manualFieldSpace: CGFloat = oidcExpanded ? 62 : 0
            // Preserve the minimum form footprint without giving that spare space to the caption.
            let minimumFormHeight: CGFloat = oidcExpanded ? 330 : 284
            let formHeight = (editingBuiltinHub ? 124 : max(minimumFormHeight, 236 + manualFieldSpace + captionHeight)) + errorSpace
            let form = SettingsHubForm(frame: NSRect(x: 16, y: 180 + hubOffset - formHeight, width: cardWidth, height: formHeight), radius: 10,
                color: .labelColor.withAppearanceAlpha(0.045), border: .labelColor.withAppearanceAlpha(0.08))
            form.autoresizingMask = [.width]
            form.identifier = NSUserInterfaceItemIdentifier("add_hub_form")

            func add(_ view: NSView, sizing: NSView.AutoresizingMask = [.width]) {
                view.autoresizingMask = sizing
                form.addSubview(view)
            }
            @discardableResult
            func fieldLabel(_ title: String, _ frame: NSRect, sizing: NSView.AutoresizingMask = [.width], id: String? = nil) -> NSTextField {
                let label = textLabel(title,frame,size:10,weight:.semibold,color:CitoPalette.secondaryText)
                if let id { label.identifier = NSUserInterfaceItemIdentifier(id) }
                add(label, sizing: sizing)
                return label
            }
            if editingBuiltinHub {
                add(textLabel("This Mac (Local Hub)",NSRect(x:14,y:94,width:fieldWidth,height:18),size:12.5,weight:.semibold))
                fieldLabel("Username (Optional)",NSRect(x:14,y:72,width:fieldWidth,height:14))
                add(makeEditableField("settings_hub_user",frame:NSRect(x:14,y:44,width:fieldWidth,height:24),placeholder:"Defaults to your Mac username",value:hubForm.user,accessibilityLabel:"Hub username"))
            } else {
                let nameX = cardWidth - 160
                fieldLabel("Hub URL",NSRect(x:14,y:211,width:nameX-22,height:13))
                fieldLabel("Hub Name (Optional)",NSRect(x:nameX,y:211,width:146,height:13),sizing:[.minXMargin])
                add(makeEditableField("settings_hub_url",frame:NSRect(x:14,y:185,width:nameX-22,height:24),placeholder:"http://192.168.1.10:4291",value:hubForm.url,accessibilityLabel:"Hub URL"))
                let nameField = makeEditableField("settings_hub_name",frame:NSRect(x:nameX,y:185,width:146,height:24),placeholder:hubNamePlaceholder,value:hubForm.name,accessibilityLabel:"Hub name")
                if hubForm.isEditing { nameField.toolTip = hubForm.originalName }
                add(nameField, sizing: [.minXMargin])
                fieldLabel("Access",NSRect(x:14,y:157,width:48,height:14),sizing:[])
                let authOptions = (hubForm.isEditing ? [] : [("auto", "Auto")]) +
                    [("none", "No Auth"), ("token", "Token"), ("oidc", "Team Sign-In")]
                let authPills = authOptions.map { mode, label in
                    let pill=MenuControl(label,frame:NSRect(x:0,y:3,width:MenuControl.intrinsicWidth(label),height:22),radius:11)
                    pill.isEnabled = !draftEditFenceActive
                    pill.identifier=NSUserInterfaceItemIdentifier("settings_hub_auth:\(mode)")
                    pill.pressed={ [weak self] in
                        guard let self=self else{return}
                        if self.hubForm.auth != mode { self.hubForm.generation += 1 }
                        if self.hubForm.isInviteDraft { self.hubForm.parseRequest = "" }
                        self.hubForm.auth=mode; self.rebuildSettingsPanel(revealAddHub: true)
                    }
                    return pill
                }
                mountSettingsPills(in: form, frame: NSRect(x: 68, y: 150, width: cardWidth - 82 - allowance, height: 26),
                    id: "settings_hub_auth_track", geometry: CitoMetrics.hubSegments, pills: authPills,
                    selected: authPills.first { $0.identifier?.rawValue == "settings_hub_auth:\(hubForm.auth)" },
                    handoff: handoffs["settings_hub_auth_track"])
                mountTrustPills(in: form, id: "settings_hub_trust", title: "Hub Trust", x: 78, y: 118,
                                allowance: allowance, enabled: !draftEditFenceActive, selected: hubForm.displayedTrust(knownHubs: settings?.hubs ?? hubs), handoff: handoffs["settings_hub_trust_track"]) { [weak self] trust in
                    guard let self else { return }
                    self.syncAddHubFieldsFromControls()
                    let url = self.hubForm.effectiveURL
                    guard !url.isEmpty else { self.refreshMountedHubTrust(); return }
                    let endpoint = self.hubForm.knownEndpoint(knownHubs: self.settings?.hubs ?? self.hubs)
                    let choice = HubFormState.TrustSelection.explicit(trust, boundURL: url, boundEndpoint: endpoint)
                    if self.hubForm.trustSelection != choice { self.hubForm.generation += 1 }
                    self.hubForm.trustSelection = choice
                }
                if hubForm.auth == "none" || hubForm.auth == "auto" {
                    fieldLabel("Username (Optional)",NSRect(x:14,y:97,width:fieldWidth,height:14))
                    add(makeEditableField("settings_hub_user",frame:NSRect(x:14,y:71,width:fieldWidth,height:24),placeholder:"Defaults to your Mac username",value:hubForm.user,accessibilityLabel:"Hub username"))
                } else if hubForm.auth == "token" {
                    let userX = cardWidth - 184
                    fieldLabel("Shared Access Token",NSRect(x:14,y:97,width:userX-22,height:14))
                    fieldLabel("Username (Optional)",NSRect(x:userX,y:97,width:170,height:14),sizing:[.minXMargin])
                    add(makeEditableField("settings_hub_token",frame:NSRect(x:14,y:71,width:userX-22,height:24),placeholder:hubForm.isEditing ? "•••••• (Saved — enter new token to replace)" : "Paste token from host Mac",value:hubForm.token,secret:true,accessibilityLabel:"Hub token"))
                    add(makeEditableField("settings_hub_user",frame:NSRect(x:userX,y:71,width:170,height:24),placeholder:"e.g. alice",value:hubForm.user,accessibilityLabel:"Hub username"), sizing: [.minXMargin])
                } else if isOIDC {
                    if oidcExpanded {
                        for control in form.subviews { control.frame.origin.y += manualFieldSpace }
                        fieldLabel("OIDC Issuer URL",NSRect(x:14,y:118,width:fieldWidth,height:14))
                        add(makeEditableField("settings_hub_issuer",frame:NSRect(x:14,y:92,width:fieldWidth,height:24),placeholder:"Auto-discovered",value:hubForm.issuer,accessibilityLabel:"OIDC issuer URL"))
                        let labelFrame = NSRect(x:14,y:70,width:0,height:14)
                        let fieldFrame = NSRect(x:14,y:44,width:0,height:24)
                        let clientLabel = fieldLabel("OIDC Client ID",labelFrame,sizing:[],id:"settings_hub_client_id_label")
                        let portLabel = fieldLabel("Redirect Port",labelFrame,sizing:[],id:"settings_hub_redirect_port_label")
                        let client = makeEditableField("settings_hub_client_id",frame:fieldFrame,placeholder:"Auto-discovered",value:hubForm.clientId,accessibilityLabel:"OIDC client ID")
                        let port = makeEditableField("settings_hub_redirect_port",frame:fieldFrame,placeholder:"Auto-discovered",value:hubForm.redirectPort,accessibilityLabel:"OIDC redirect port")
                        add(client, sizing: []); add(port, sizing: [])
                        form.equalColumns = (left: [clientLabel, client], right: [portLabel, port])
                    } else {
                        let hasIssuer = hubForm.isEditing && !hubForm.issuer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        let issuer = hubForm.issuer.replacingOccurrences(of: "^https?://", with: "", options: .regularExpression)
                        let title = hasIssuer ? "OIDC: \(issuer) · Auto-discovered" : "Sign-in settings (issuer, client ID, port) are auto-discovered from the Hub URL."
                        let summary = textLabel(title, NSRect(x:14,y:92,width:fieldWidth,height:15), size:10.5, color:CitoPalette.secondaryText)
                        summary.identifier = NSUserInterfaceItemIdentifier("hub_oidc_discovery_summary")
                        summary.maximumNumberOfLines = 1
                        summary.lineBreakMode = .byTruncatingMiddle
                        summary.toolTip = hasIssuer ? "Issuer: \(hubForm.issuer)\nClient ID: \(hubForm.clientId)\nRedirect port: \(hubForm.redirectPort)" : title
                        add(summary)
                    }
                    let hideTitle = "▾ Hide manual OIDC settings"
                    let editTitle = "▸ Edit OIDC settings manually…"
                    let configureTitle = "▸ Configure OIDC settings manually…"
                    let title = oidcExpanded ? hideTitle : hubForm.isEditing ? editTitle : configureTitle
                    let manual = MenuControl(title, frame: NSRect(x:14,y:oidcExpanded ? 148 : 68,width:0,height:22), paddingX:0)
                    manual.reservedTitles = [hideTitle, editTitle, configureTitle].map { ($0, nil) }
                    manual.frame.size.width = manual.reservedWidth + 8
                    manual.identifier = NSUserInterfaceItemIdentifier("manual_hub_oidc")
                    manual.style = .subtleHeader
                    updateOIDCDisclosure(manual)
                    manual.label.alignment = .left
                    manual.layoutContents()
                    manual.pressed = { [weak self] in
                        guard let self else { return }
                        self.hubForm.oidcManualExpanded.toggle()
                        self.rebuildSettingsPanel(revealAddHub: true)
                    }
                    form.addSubview(manual)
                }
            }

            if let caption {
                for control in form.subviews { control.frame.origin.y += captionHeight }
                add(caption)
            }
            // Keep the error between the fields/caption and the fixed action row.
            for control in form.subviews { control.frame.origin.y += errorSpace }
            form.setError(error, frame: NSRect(x: 14, y: 40, width: fieldWidth, height: errorHeight))
            let cancelBtn = MenuControl("Cancel", frame: NSRect(x: 306, y: 12, width: 72, height: 24), radius: 6)
            cancelBtn.identifier = NSUserInterfaceItemIdentifier("cancel_add_hub")
            cancelBtn.isEnabled = !draftEditFenceActive
            cancelBtn.pressed = { [weak self] in
                guard let self = self else { return }
                self.hubForm = HubFormState()
                self.rebuildSettingsPanel()
            }
            form.addSubview(cancelBtn)

            let submitBtn = MenuControl(hubForm.isEditing ? (editingBuiltinHub ? "Save" : "Save Hub") : "Join Hub", frame: NSRect(x: 386, y: 12, width: 0, height: 24), radius: 6)
            submitBtn.identifier = NSUserInterfaceItemIdentifier("submit_add_hub")
            submitBtn.style = .prominent
            submitBtn.isEnabled = !draftEditFenceActive
            submitBtn.reservedTitles = ["Save", "Save Hub", "Join Hub", "Saving…", "Adding…"].map { ($0, nil) }
            if hubForm.pendingSave != nil { submitBtn.setPending(hubForm.isEditing ? "Saving…" : "Adding…") }
            submitBtn.pressed = { [weak self] in
                guard let self, hubForm.pendingSave == nil else { return }
                self.syncAddHubFieldsFromControls()
                let url = self.hubForm.effectiveURL
                let validationURL = self.hubForm.urlChanged ? url : trimmedHubURL(url)
                let knownHubs = self.settings?.hubs ?? self.hubs
                let endpoint = self.hubForm.knownEndpoint(knownHubs: knownHubs)
                self.hubForm.resolveTrust(endpoint: endpoint, commit: true)
                self.refreshMountedHubTrust()
                let nameExplicit = !self.hubForm.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                let resetName = !nameExplicit && self.hubForm.isEditing && !self.editingBuiltinHub
                let name = nameExplicit
                    ? (self.hubForm.name == self.hubForm.originalName ? self.hubForm.originalName : self.normalizeHubName(self.hubForm.name))
                    : (self.hubForm.proposedName ?? "")
                let validation: String?
                if nameExplicit && name.isEmpty { validation="Hub name must contain a letter or number." }
                else if nameExplicit && !self.hubForm.isEditing && knownHubs.contains(where: { hub in
                    guard hub.name.lowercased() == name.lowercased() else { return false }
                    if hub.is_builtin == true { return true }
                    if let endpoint, let saved = hub.endpoint { return endpoint != saved }
                    // Exact spelling needs no preview. Otherwise defer same-name rejoin to the daemon.
                    return hub.name != name && !hub.url.utf8.elementsEqual(url.utf8)
                }) { validation="Hub name already exists. Choose a different name." }
                else if validationURL != "local" && validationURL != "local://" && !["http://", "https://"].contains(where: { validationURL.lowercased().hasPrefix($0) }) { validation="Hub URL must start with http:// or https://." }
                else if !self.hubForm.isEditing && self.hubForm.auth == "token" && self.hubForm.token.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty { validation="Shared access token is required." }
                else if self.hubForm.auth == "oidc" && !self.hubForm.redirectPort.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty && !(Int(self.hubForm.redirectPort.trimmingCharacters(in:.whitespacesAndNewlines)).map { (0...65535).contains($0) } ?? false) {
                    validation="Redirect port must be an integer from 0 to 65535."
                    self.hubForm.oidcManualExpanded = true
                } else { validation=nil }
                if let error = validation {
                    self.hubForm.error = .init(error)
                    self.rebuildSettingsPanel(preservingEditor: true, revealAddHub: true, tabs: [.hubs])
                    return
                }
                var action: [String: Any] = [
                    "op": "setup_save_hub",
                    "name": name,
                    "set_default": !self.hubForm.isEditing
                ]
                if self.hubForm.urlChanged { action["url"] = url }
                else if self.hubForm.isEditing && !self.editingBuiltinHub { action["expected_url"] = url }
                // Let the daemon retain or rediscover unchanged access settings by destination.
                if self.hubForm.auth != "auto", self.hubForm.auth != self.hubForm.initialHub?.auth {
                    action["auth_mode"] = self.hubForm.auth
                }
                var submittedTrust = self.hubForm.inheritedTrust(endpoint: endpoint)
                if !self.editingBuiltinHub, case let .explicit(trust, boundURL, boundEndpoint) = self.hubForm.trustSelection {
                    action["trust"] = trust.rawValue
                    action["trust_url"] = boundURL
                    if endpoint != nil && boundEndpoint != nil { submittedTrust = trust }
                }
                if nameExplicit { action["name_explicit"] = true }
                if resetName { action["reset_name"] = true }
                if self.hubForm.isEditing { action["edit"]=true; action["original_name"]=self.hubForm.originalName; action.removeValue(forKey:"set_default") }
                let tok = self.hubForm.token.trimmingCharacters(in: .whitespacesAndNewlines)
                let usr = self.hubForm.user.trimmingCharacters(in: .whitespacesAndNewlines)
                let iss = self.hubForm.issuer.trimmingCharacters(in: .whitespacesAndNewlines)
                let cid = self.hubForm.clientId.trimmingCharacters(in: .whitespacesAndNewlines)
                if self.hubForm.auth == "token", !tok.isEmpty { action["token"] = tok }
                if ["auto", "none", "token"].contains(self.hubForm.auth) { if !usr.isEmpty { action["user"]=usr } else if self.hubForm.isEditing { action["user"]=NSNull() } }
                if self.hubForm.auth == "oidc" {
                    if !iss.isEmpty { action["issuer"] = iss } else if self.hubForm.isEditing { action["issuer"] = NSNull() }
                    if !cid.isEmpty { action["client_id"] = cid } else if self.hubForm.isEditing { action["client_id"] = NSNull() }
                    if let port = Int(self.hubForm.redirectPort.trimmingCharacters(in:.whitespacesAndNewlines)) { action["redirect_port"] = port }
                    else if self.hubForm.isEditing { action["redirect_port"] = NSNull() }
                    // A URL-only edit must discover the destination's metadata,
                    // while deliberate overrides and explicit clears retain priority.
                    if let initial = self.hubForm.initialHub, !initial.matches(url: url, endpoint: endpoint) || !knownHubs.contains(where: { $0.formProfile == initial }) {
                        if iss == initial.issuer.trimmingCharacters(in: .whitespacesAndNewlines) { action.removeValue(forKey:"issuer") }
                        if cid == initial.clientId.trimmingCharacters(in: .whitespacesAndNewlines) { action.removeValue(forKey:"client_id") }
                        if self.hubForm.redirectPort.trimmingCharacters(in: .whitespacesAndNewlines) == initial.redirectPort.trimmingCharacters(in: .whitespacesAndNewlines) { action.removeValue(forKey:"redirect_port") }
                    }
                }
                let profile = HubFormProfile(name: name, url: url, endpoint: endpoint, auth: self.hubForm.auth,
                    user: self.hubForm.user, issuer: self.hubForm.issuer, clientId: self.hubForm.clientId,
                    redirectPort: self.hubForm.redirectPort, trust: submittedTrust)
                let pending = PendingHubSave(profile: profile, requestId: UUID().uuidString, generation: self.hubForm.generation, nameExplicit: nameExplicit)
                self.hubForm.pendingSave=pending; self.hubForm.error=nil
                action["request_id"]=pending.requestId
                self.emit(action)
                self.rebuildSettingsPanel(preservingEditor: true, revealAddHub: self.hubForm.error != nil, tabs: [.hubs])
            }
            form.addSubview(submitBtn)
            layoutBar(in: form, insetRight: 14, y: 10, height: 24, trailing: [cancelBtn,submitBtn])
            updateHubFormMCPRow(form)
            hubsView.addSubview(form)
        } else {
            mountHubRows(resolvedSettingsHubs, in: hubsView, below: pasteBtn, allowance: allowance)
        }
        mountSettingsCards(hubsView, on: scroll)
    }

    func refreshMountedHubRows() -> Bool {
        guard let root = settingsPanel?.contentView,
              let scroll: NSScrollView = findView(in: root, id: SettingsTab.hubs.scrollId),
              let document = scroll.documentView as? SettingsHubsView,
              let rendered = document.renderedRows,
              let headerAction = document.subviews.first(where: { $0.identifier?.rawValue == "paste_hub_invite" }) else { return false }
        let hubs = resolvedSettingsHubs
        // Refresh live readiness and its actions without remounting the host card
        // or its field editor. Pending-only repaints can wait for editing to end.
        guard hubs != rendered else { return false }
        for row in document.subviews where row.identifier?.rawValue.hasPrefix("settings_hub:") == true {
            MenuControl.clearHoverWhere { $0.isDescendant(of: row) }
            row.removeFromSuperview()
        }
        mountHubRows(hubs, in: document, below: headerAction, allowance: settingsScrollerAllowance(scroll))
        preserveHubViewport(in: scroll, fitting: document)
        return true
    }

    private func preserveHubViewport(in scroll: NSScrollView, fitting document: NSView) {
        // Restore the viewport relative to the unchanged host card and fields.
        let origin = scroll.contentView.bounds.origin
        let delta = fitSettingsCards(document, minimumHeight: SettingsHubsView.minimumHeight)
        if delta != 0 {
            let maxY = max(0, document.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: origin.x, y: min(maxY, max(0, origin.y + delta))))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
    }

    private func mountHubRows(_ hubs: [Hub], in document: SettingsHubsView, below headerAction: NSView, allowance: CGFloat) {
        let cardWidth = document.bounds.width - 32
        let enabledCount = hubs.filter(\.enabled).count
        let canReorder = hubs.count > 1
        var rowTop = headerAction.frame.minY - 10
        for (index, hub) in hubs.enumerated() {
            let local=hub.is_builtin == true
            let readiness = hub.readiness
            let subtitle = hub.settingsRowSubtitle
            let row = roundedView(NSRect(x:16,y:0,width:cardWidth,height:0),radius:9,color:.labelColor.withAppearanceAlpha(0.05),border:.labelColor.withAppearanceAlpha(0.10))
            row.autoresizingMask = [.width]
            let hubName = hub.name
            var orderActions: [NSView] = []
            for (direction, symbol, title, available) in [("up", "arrow.up", "Move Up", index > 0),
                ("down", "arrow.down", "Move Down", index < hubs.count - 1)] where canReorder {
                let button = MenuControl(title,frame:NSRect(x:0,y:0,width:22,height:22),symbol:symbol)
                button.identifier = NSUserInterfaceItemIdentifier("move_hub_\(direction):\(hubName)")
                button.isEnabled = available && !isPending("setup_reorder_hub",hub:hubName)
                button.pressed = { [weak self] in
                    guard let self, !self.isPending("setup_reorder_hub",hub:hubName) else { return }
                    self.emit(["op":"setup_reorder_hub","hub":hubName,"direction":direction])
                }
                row.addSubview(button); orderActions.append(button)
            }
            if hub.enabled && !hub.is_default {
                let button = MenuControl("Set Default",frame:NSRect(x:0,y:0,width:0,height:22),paddingX:6)
                button.identifier = NSUserInterfaceItemIdentifier("set_default_hub:\(hubName)")
                button.reservedTitles = [("Set Default", nil), ("Applying…", nil)]
                if isPending("setup_set_default_hub", hub: hubName) { button.setPending("Applying…") }
                button.pressed = { [weak self] in
                    guard let self, !self.isPending("setup_set_default_hub",hub:hubName) else { return }
                    self.emit(["op":"setup_set_default_hub","hub":hubName])
                }
                row.addSubview(button); orderActions.append(button)
            }
            if let url = hub.advertisedMCPURL {
                let copy = makeMCPCopyControl(id: "copy_hub_mcp_url:\(hubName)", height: 22)
                copy.pressed = { [weak self, weak copy] in self?.copyText(url, control: copy, feedback: copiedMCPTitle) }
                row.addSubview(copy)
                orderActions.insert(copy, at: 0)
            }
            layoutBar(in:row,y:7,height:22,trailing:orderActions)
            let subtitleWidth = (orderActions.first.map { $0.frame.minX - CitoMetrics.gap } ?? cardWidth - 14) - 28
            let subtitleHeight = max(14, measureWrappedHeight(subtitle, width: subtitleWidth - allowance, font: .systemFont(ofSize: 10.5)))
            let lowerRowHeight = max(subtitleHeight, orderActions.isEmpty ? 0 : 22)
            let rowHeight = lowerRowHeight + 42
            rowTop -= rowHeight
            row.frame = NSRect(x:16,y:rowTop,width:cardWidth,height:rowHeight)
            rowTop -= 6
            for action in orderActions { action.frame.origin.y = 7 + (lowerRowHeight - action.frame.height) / 2 }
            row.identifier = NSUserInterfaceItemIdentifier("settings_hub:\(hub.name)")
            let dot = roundedView(NSRect(x:CitoMetrics.cardInset,y:rowHeight-24,width:8,height:8),radius:4,color:readiness.color)
            dot.identifier = NSUserInterfaceItemIdentifier("settings_hub_status_dot:\(hubName)")
            row.addSubview(dot)
            let nameLabel = textLabel(hub.name,NSRect(x:28,y:rowHeight-24,width:0,height:16),size:12.5,weight:.semibold)
            nameLabel.identifier = NSUserInterfaceItemIdentifier("settings_hub_name:\(hub.name)")
            nameLabel.lineBreakMode = .byTruncatingMiddle; nameLabel.toolTip = hub.name
            row.addSubview(nameLabel)
            let subtitleLabel = textLabel(subtitle,NSRect(x:28,y:7+(lowerRowHeight-subtitleHeight)/2,width:subtitleWidth,height:subtitleHeight),size:10.5,color:CitoPalette.secondaryText)
            subtitleLabel.identifier = NSUserInterfaceItemIdentifier("settings_hub_status:\(hubName)")
            subtitleLabel.maximumNumberOfLines=0; subtitleLabel.lineBreakMode = .byWordWrapping
            subtitleLabel.toolTip = local ? subtitle : hub.url + "\n" + subtitle
            subtitleLabel.autoresizingMask = [.width]
            row.addSubview(subtitleLabel)

            let editTitle = readiness.recovery == .editHub ? HubReadiness.Recovery.editHub.title : "Edit"
            let actionPadding: CGFloat = 7
            let edit=MenuControl(editTitle,frame:NSRect(x:0,y:rowHeight-25,width:0,height:22),radius:6,paddingX:actionPadding)
            edit.identifier=NSUserInterfaceItemIdentifier("edit_hub:\(hub.name)")
            edit.style = .neutral
            edit.isEnabled = !draftEditFenceActive
            edit.pressed={ [weak self] in self?.openHubSettings(hub: hubName, edit: true) }
            row.addSubview(edit)
            let login: MenuControl?
            if let authentication = hub.authenticationAction, let action = authentication.hubAction {
                let loginBtn = MenuControl(authentication.title, frame: NSRect(x: 0, y: 0, width: 0, height: 22), radius: 6, paddingX: actionPadding)
                loginBtn.identifier = NSUserInterfaceItemIdentifier("login_hub:\(hubName)")
                loginBtn.reservedTitles = ["Sign In…", "Switch Account", "Signing In…"].map { ($0, nil) }
                if isPending("hub_action", hub: hubName) { loginBtn.setPending("Signing In…") }
                loginBtn.pressed = { [weak self] in
                    guard let self, !self.isPending("hub_action", hub: hubName) else { return }
                    self.emit(["op": "hub_action", "hub": hubName, "action": action])
                }
                row.addSubview(loginBtn)
                login = loginBtn
            } else { login = nil }

            let disableTitle = "Disable", enableTitle = "Enable", applyingHubTitle = "Applying…"
            let toggleBtn = MenuControl(hub.enabled ? disableTitle : enableTitle, frame: NSRect(x: 0, y: rowHeight-25, width: 0, height: 22), radius: 6, paddingX: actionPadding)
            toggleBtn.reservedTitles = [disableTitle, enableTitle, applyingHubTitle].map { ($0, nil) }
            toggleBtn.identifier = NSUserInterfaceItemIdentifier("toggle_hub:\(hub.name)")
            toggleBtn.style = hub.enabled ? .neutral : .prominent
            if isPending("setup_toggle_hub", hub: hub.name) { toggleBtn.setPending(applyingHubTitle) }
            let nextEnabled = !hub.enabled
            toggleBtn.pressed = { [weak self] in
                guard let self = self, !self.isPending("setup_toggle_hub", hub: hubName) else { return }
                self.emit(["op": "setup_toggle_hub", "hub": hubName, "enabled": nextEnabled])
            }
            toggleBtn.isHidden = enabledCount <= 1 && hub.enabled
            if !toggleBtn.isHidden { row.addSubview(toggleBtn) }

            if hub.is_builtin != true {
                let removeBtn = MenuControl("Remove", frame: NSRect(x: 0, y: rowHeight-25, width: 0, height: 22), radius: 6, paddingX: actionPadding)
                removeBtn.identifier = NSUserInterfaceItemIdentifier("remove_hub:\(hub.name)")
                removeBtn.style = .destructiveHover
                removeBtn.reservedTitles = [("Remove", nil), ("Removing…", nil)]
                if isPending("setup_remove_hub", hub: hub.name) { removeBtn.setPending("Removing…") }
                removeBtn.pressed = { [weak self] in
                    guard let self = self, !self.isPending("setup_remove_hub", hub: hubName) else { return }
                    self.emit(["op": "setup_remove_hub", "hub": hubName])
                }
                row.addSubview(removeBtn)
            }

            let remove = row.subviews.filter { $0.identifier?.rawValue == "remove_hub:\(hub.name)" }
            let actions: [NSView] = [login, edit, toggleBtn].compactMap { $0 } + remove
            let inset: CGFloat = 26
            let spacing = CitoMetrics.gap
            let y = rowHeight-31
            layoutBar(in:row,y:y,height:22,trailing:actions)
            let right = actions.filter { !$0.isHidden }.map { $0.frame.minX - spacing }.min() ?? row.bounds.maxX - CitoMetrics.cardInset
            let badge = hub.is_default ? makePillBadge("Default",id:"default_hub:\(hub.name)",height:18,textColor:CitoPalette.infoText,fill:.labelColor.withAppearanceAlpha(0.06),paddingX:6,minWidth:0) : nil
            let room = right - inset - allowance - (badge.map { $0.frame.width + spacing } ?? 0)
            nameLabel.frame = NSRect(x:inset,y:y+3,width:max(0,min(room,measureTextWidth(hub.name,font:.systemFont(ofSize:12.5,weight:.semibold))+4)),height:16)
            if let badge {
                badge.frame.origin = NSPoint(x:nameLabel.frame.maxX+spacing,y:y+2)
                row.addSubview(badge)
            }
            document.addSubview(row)
        }
        document.renderedRows = hubs
    }

    func hubFormFocusTarget() -> NSTextField? {
        guard settingsActiveTab == "hubs", hubForm.isOpen else { return nil }
        return settingsFieldControls[editingBuiltinHub ? "settings_hub_user" : "settings_hub_url"]
    }

    var hubNamePlaceholder: String {
        if !hubForm.isEditing && hubForm.url.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return "e.g. studio or work" }
        return hubForm.proposedName.map { "Default: \($0)" } ?? "Automatic name"
    }
}
