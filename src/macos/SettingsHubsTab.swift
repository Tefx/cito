import AppKit

let copyMCPTitle = "Copy MCP URL"
let copiedMCPTitle = "✓ MCP URL Copied"

func makeMCPCopyControl(id: String, height: CGFloat = 24) -> MenuControl {
    let control = MenuControl(copyMCPTitle, frame: NSRect(x: 0, y: 0, width: 0, height: height), radius: 6)
    control.identifier = NSUserInterfaceItemIdentifier(id)
    control.reservedTitles = [(copyMCPTitle, nil), (copiedMCPTitle, nil)]
    return control
}

private final class SettingsHubForm: SurfaceView, NSTextFieldDelegate {
    weak var companion: Companion?
    var settlementFocus: [String]?
    var equalColumns: (left: [NSView], right: [NSView])? { didSet { layoutEqualColumns() } }
    var measurementWidth: CGFloat = 0
    var nameNotice: NSTextField?
    private var nameSpace: CGFloat = 0
    private var errorLabel: NSTextField?
    private var mcpRow: (view: NSView, url: String)?
    private static let footerY = 40.0
    private static let mcpSpace = CitoMetrics.majorSectionGap + CitoMetrics.relatedGap

    func control(_ control: NSControl, textShouldBeginEditing fieldEditor: NSText) -> Bool {
        companion?.control(control, textShouldBeginEditing: fieldEditor) ?? false
    }

    func controlTextDidChange(_ notification: Notification) {
        companion?.clearLocalHubValidationError()
        companion?.controlTextDidChange(notification)
        companion?.refreshMountedHubFormNotices(self)
    }

    func controlTextDidEndEditing(_ notification: Notification) {
        companion?.controlTextDidEndEditing(notification)
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        companion?.control(control, textView: textView, doCommandBy: selector) ?? false
    }

    // Grow below the fields without replacing or moving a live editor in window coordinates.
    private func resizeFooter(by delta: CGFloat) {
        guard delta != 0 else { return }
        frame = NSRect(x: frame.minX, y: frame.minY - delta, width: frame.width, height: frame.height + delta)
        for child in subviews where child !== mcpRow?.view && child.frame.minY >= Self.footerY {
            child.frame.origin.y += delta
        }
    }

    func setDefaultName(_ text: String?) {
        guard let nameNotice, nameNotice.stringValue != (text ?? "") || nameNotice.isHidden != (text == nil) else { return }
        nameNotice.stringValue = text ?? ""
        nameNotice.isHidden = text == nil
        let height = text == nil ? 0 : nameNotice.measuredHeight(forWidth: measurementWidth)
        nameNotice.frame.size.height = height
        let needed = text == nil ? 0 : max(0, nameNotice.frame.maxY + CitoMetrics.relatedGap - bounds.height + nameSpace)
        let delta = needed - nameSpace
        // This notice sits above the name field. Keep the form top fixed.
        if delta != 0 {
            frame = NSRect(x: frame.minX, y: frame.minY - delta, width: frame.width, height: frame.height + delta)
        }
        nameSpace = needed
    }

    @discardableResult
    func setMCPURL(_ url: String?, copy: @escaping (String, MenuControl) -> Void) -> Bool {
        guard mcpRow?.url != url else { return false }
        let oldHeight = mcpRow == nil ? 0 : Self.mcpSpace
        mcpRow?.view.removeFromSuperview()
        mcpRow = nil
        if let url {
            let row = NSView(frame: NSRect(x: 0, y: Self.footerY, width: bounds.width, height: CitoMetrics.majorSectionGap))
            row.identifier = NSUserInterfaceItemIdentifier("hub_mcp_row")
            row.autoresizingMask = [.width]
            let title = textLabel("MCP URL", .zero, size: CitoMetrics.supportingText, weight: .semibold,
                                  color: CitoPalette.secondaryText)
            title.frame.size.width = title.requiredSingleLineWidth
            let label = textLabel(url, .zero, size: CitoMetrics.supportingBodyText, weight: .medium)
            label.identifier = NSUserInterfaceItemIdentifier("hub_mcp_url")
            label.lineBreakMode = .byTruncatingMiddle; label.toolTip = url
            let control = makeMCPCopyControl(id: "copy_remote_hub_mcp_url")
            control.pressed = { [weak control] in if let control { copy(url, control) } }
            for view in [title, label, control] as [NSView] { row.addSubview(view) }
            layoutBar(in: row, insetLeft: 14, insetRight: 14, y: 0, height: 24, leading: [title], flexible: label, trailing: [control])
            mcpRow = (row, url)
        }
        let delta = (mcpRow == nil ? 0 : Self.mcpSpace) - oldHeight
        resizeFooter(by: delta)
        if let mcpRow { addSubview(mcpRow.view) }
        return delta != 0
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        guard bounds.width != oldSize.width else { return }
        layoutEqualColumns()
    }

    func setError(_ error: Companion.HubInlineError?) {
        let oldSpace = errorLabel.map { $0.frame.height + CitoMetrics.relatedGap } ?? 0
        guard let error else {
            errorLabel?.removeFromSuperview()
            errorLabel = nil
            resizeFooter(by: -oldSpace)
            return
        }
        let label = errorLabel ?? NSTextField(wrappingLabelWithString: error.message)
        label.stringValue = error.message
        label.toolTip = error.message
        label.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
        label.textColor = error.advisory ? CitoPalette.warningText : CitoPalette.dangerText
        let height = label.measuredHeight(forWidth: measurementWidth)
        resizeFooter(by: height + CitoMetrics.relatedGap - oldSpace)
        label.frame = NSRect(x: 14, y: Self.footerY + (mcpRow == nil ? 0 : Self.mcpSpace), width: bounds.width - 28, height: height)
        if errorLabel == nil {
            label.identifier = NSUserInterfaceItemIdentifier("add_hub_error")
            label.autoresizingMask = [.width]
            addSubview(label)
            errorLabel = label
        }
    }

    func revealError() {
        guard let errorLabel else { return }
        // Keep both the diagnostic and the submit row in reach without taking focus.
        let height = min(errorLabel.frame.maxY + CitoMetrics.inlineGap, enclosingScrollView?.contentSize.height ?? bounds.height)
        scrollToVisible(NSRect(x: 0, y: errorLabel.frame.maxY + CitoMetrics.inlineGap - height, width: bounds.width, height: height))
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

    override func accessibilityChildren() -> [Any]? {
        NSAccessibility.unignoredChildren(from: subviews)
    }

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

    var settingsRowSubtitle: String {
        let local = is_builtin == true
        let auth = ["none":"No Auth", "token":"Shared Token", "oidc":"Team Sign-In"][auth_mode] ?? "Network"
        let endpoint = url.replacingOccurrences(of: "^https?://", with: "", options: .regularExpression)
        let identity = local ? "Built-in on this Mac" : "\(endpoint) · \(auth)"
        let guardMode = HubTrust(projected: trust) == .trusted ? HubTrust.trusted.title : nil
        let account = enabled ? user.flatMap { handle in
            if auth_mode == "oidc" { return readiness == .connected && authenticatedPrincipal != nil ? "Signed in as @\(handle)" : nil }
            return "Handle: @\(handle)"
        } : nil
        return [identity, account, guardMode, settingsRowDetail].compactMap { $0 }.joined(separator: " · ")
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
                var row = Hub(name: hub.name, url: hub.url, auth_mode: hub.auth_mode, enabled: hub.enabled,
                    is_default: hub.is_default, status: readiness.status, user: hub.user, error: readiness.error, issuer: hub.issuer,
                    client_id: hub.client_id, is_builtin: hub.is_builtin, can_login: readiness.can_login, redirect_port: hub.redirect_port,
                    principal_id: hub.principal_id, sub: hub.sub, can_configure_hub: hub.can_configure_hub,
                    authority_epoch: hub.authority_epoch, trust: hub.trust, endpoint: hub.endpoint, capabilities: readiness.capabilities,
                    mcp_enabled: hub.mcp_enabled, mcp_url: hub.mcp_url)
                row.has_saved_token = hub.has_saved_token
                row.auto_listen = hub.auto_listen
                row.action_authority = hub.action_authority
                return row
            }
        }
        return hubs.map { hub in
            var row = Hub(name: hub.name, url: "", auth_mode: hub.auth_mode, enabled: hub.enabled,
                is_default: hub.is_default, status: hub.status, user: hub.user, error: hub.error,
                issuer: nil, client_id: nil, is_builtin: hub.is_builtin, can_login: hub.can_login,
                principal_id: hub.principal_id, sub: hub.sub, can_configure_hub: hub.can_configure_hub,
                authority_epoch: hub.authority_epoch, trust: hub.trust, endpoint: hub.endpoint, capabilities: hub.capabilities)
            row.has_saved_token = hub.has_saved_token
            row.auto_listen = hub.auto_listen
            row.action_authority = hub.action_authority
            return row
        }
    }

    func reconcileHubSettings(_ value: SettingsPayload, savedRequest: String?, confirmHubSave: Bool, savedHub: String?, receiptFailed: Bool) {
        // A failed projection can update committed settings, but settleReceipt
        // still owns its submission and inline diagnostic.
        if !receiptFailed, let submission = hostPort.submission, savedRequest == submission.requestId {
            hostPort.submission = nil
            let draftPort = hostPort.draft.flatMap { Int($0.trimmedWhitespace) }
            let saved = value.host_hub.port == submission.port && value.host_hub.action_error == nil &&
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
        if hubForm.authMode == previous.auth { hubForm.authMode = saved.auth }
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
                form.settlementFocus = ["hub_options:\(savedName ?? pending.profile.name)", "open_add_hub"]
            }
            hubForm = HubFormState()
            settingsRoot?.joinReview = nil
        } else if hubForm.join != nil {
            // A newer draft still owns its join choices, not an Edit of the completed save.
            hubForm.invalidateJoinReview()
        } else {
            var profile = saved?.formProfile ?? pending.profile
            if let savedName { profile.name = savedName }
            let automaticDraft = hubForm.name.trimmedWhitespace.isEmpty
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
                if hubForm.authMode == .auto { hubForm.authMode = saved.flatMap { HubFormAuthMode(rawValue: $0.auth_mode) } ?? .none }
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
        if hubForm.reviewingInvite {
            submit.setPending("Reviewing…")
        } else if hubForm.pendingSave != nil {
            submit.setPending(hubForm.isEditing ? "Saving…" : "Adding…")
        } else {
            let title = hubForm.isEditing ? (editingBuiltinHub ? "Save" : "Save Hub") : "Join Hub"
            submit.clearFeedback(title: title, accessibilityLabel: title)
            submit.isEnabled = !draftEditFenceActive && hubForm.clipboardSource == nil
            submit.toolTip = title
        }
        if let add: MenuControl = findView(in: root, id: "open_add_hub") { add.isEnabled = !draftEditFenceActive && hubForm.pendingSave == nil }
        refreshMountedOIDCDisclosure()
        if settingsFieldControls["settings_hub_url"]?.currentEditor() == nil { refreshMountedHubTrust() }
        settingsFieldControls["settings_hub_name"]?.setEntryPlaceholder(hubNamePlaceholder)
        if let form = submit.superview as? SettingsHubForm { refreshMountedHubFormNotices(form) }
    }

    fileprivate func refreshMountedHubFormNotices(_ form: SettingsHubForm) {
        let oldHeight = form.frame.height
        updateHubFormMCPRow(form)
        form.setDefaultName(hubForm.proposedName.map { "Default: \($0)" })
        if let help: NSTextField = findView(in: form, id: "hub_token_instructions") {
            let source = hubForm.tokenSource(knownHubs: settings?.hubs ?? hubs)
            help.stringValue = source.instructions
            settingsFieldControls["settings_hub_token"]?.setEntryPlaceholder(source == .replacement ? "Paste token from host Mac" : "Optional replacement")
        }
        form.setError(preflightHubError ?? hubForm.error)
        if oldHeight != form.frame.height, let scroll = form.enclosingScrollView, let document = scroll.documentView {
            positionSharingCard(in: document)
            preserveHubViewport(in: scroll, fitting: document)
        }
    }

    private var preflightHubError: HubInlineError? {
        guard hubForm.isOpen, hubForm.clipboardSource == nil, !hubForm.isInviteDraft,
              hubForm.pendingSave == nil else { return nil }
        let knownHubs = settings?.hubs ?? hubs
        let endpoint = hubForm.knownEndpoint(knownHubs: knownHubs)
        return hubValidationError(knownHubs: knownHubs, endpoint: endpoint, submitting: false).map { .init($0) }
    }

    fileprivate func clearLocalHubValidationError() {
        guard !draftEditFenceActive, let error = hubForm.error, error.owner == nil else { return }
        let knownHubs = settings?.hubs ?? hubs
        let endpoint = hubForm.knownEndpoint(knownHubs: knownHubs)
        if error.message == hubValidationError(knownHubs: knownHubs, endpoint: endpoint, submitting: true) {
            hubForm.error = nil
        }
    }

    private func hubValidationError(knownHubs: [Hub], endpoint: String?, submitting: Bool) -> String? {
        let url = hubForm.effectiveURL
        let validationURL = url.trimmedWhitespace
        if !hubForm.name.trimmedWhitespace.isEmpty {
            let name = hubForm.name == hubForm.originalName ? hubForm.originalName : normalizeHubName(hubForm.name)
            if name.isEmpty { return "Hub name must contain a letter or number." }
            if !hubForm.isEditing && hubForm.join == nil && knownHubs.contains(where: { hub in
                guard hub.name.lowercased() == name.lowercased() else { return false }
                if hub.is_builtin == true { return true }
                if let endpoint, let saved = hub.endpoint { return endpoint != saved }
                // Exact spelling needs no preview. Otherwise defer same-name rejoin to the daemon.
                return hub.name != name && !hub.url.utf8.elementsEqual(url.utf8)
            }) { return "Hub name already exists. Choose a different name." }
        }
        if (submitting || hubForm.urlEdited || !validationURL.isEmpty), validationURL != "local", validationURL != "local://" {
            guard let prefix = ["http://", "https://"].first(where: { validationURL.lowercased().hasPrefix($0) }) else {
                return "Hub URL must start with http:// or https://."
            }
            // The daemon can accept IDNA spellings that Foundation cannot parse.
            let rejected = hubForm.resolvedDraft.map { $0.url.utf8.elementsEqual(url.utf8) && $0.endpoint == nil } ?? false
            if rejected || (hubForm.urlChanged && validationURL.dropFirst(prefix.count).first == "/") ||
                (endpoint == nil && !HubFormState.hasRemoteHost(validationURL)) {
                return "Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment."
            }
        }
        if hubForm.authMode == .token {
            if hubForm.tokenBinding == .unbound && (submitting || validationURL.isEmpty) {
                return "Enter the Hub URL for this token."
            }
            if (submitting || !validationURL.isEmpty), !hubForm.isEditing, hubForm.token.trimmedWhitespace.isEmpty,
               hubForm.join?.config.review?.has_saved_token != true, hubForm.join?.config.review?.has_invite_token != true {
                return "Shared access token is required."
            }
            if hubForm.join == nil, case let .bound(_, boundEndpoint?) = hubForm.tokenBinding,
               let endpoint, boundEndpoint != endpoint {
                return "Hub URL changed. Enter a token for this Hub."
            }
        }
        if hubForm.authMode == .oidc {
            let port = hubForm.redirectPort.trimmedWhitespace
            if !port.isEmpty && !(Int(port).map { (0...65535).contains($0) } ?? false) {
                return "Redirect port must be an integer from 0 to 65535."
            }
        }
        return nil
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

    var hostError: HubInlineError? {
        hostPort.error ?? (hostDiagnosticOwnedByBanner ? nil : liveSharingError)
    }

    private var liveSharingError: HubInlineError? {
        settings?.host_hub.error.flatMap { error in
            let message = error.trimmedWhitespace
            return message.isEmpty ? nil : .init(message)
        }
    }
    var hostExpanded: Bool {
        settings?.host_hub.enabled == true || settings?.host_hub.running == true || hostOptionsVisible || hostError != nil
    }

    var hostOptionsVisible: Bool {
        settingsRoot?.sharingOptionsExpanded == true || hostPort.pending || settingsFieldControls["host_hub_port"]?.currentEditor() != nil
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
    private func updateSharingNotice(in card: NSView, allowance: CGFloat) -> Bool {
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

    private func layoutSharingHeader(_ header: NSView, title: NSTextField, status: NSTextField, toggle: MenuControl, host: HostHubSummary) {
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

    private func updateHostAddressActions(_ host: HostHubSummary, endpoint: NSTextField?, mcp: MenuControl?, invite: MenuControl?) {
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

    private func layoutHostCopyActions(in pane: NSView, host: HostHubSummary, token: MenuControl, mcp: MenuControl) {
        token.isHidden = host.token.isEmpty || (host.auth_mode != nil && host.auth_mode != "token")
        layoutBar(in: pane, insetRight: 14, y: 8, height: 24, trailing: [token, mcp])
    }

    private func updateHostPortApply(_ apply: MenuControl, committedPort: Int) {
        if hostPort.pending { apply.setPending("Applying…"); return }
        apply.clearFeedback(title: "Apply Port", accessibilityLabel: "Apply Port")
        apply.toolTip = "Apply Port"
        apply.isEnabled = !draftEditFenceActive && Int((hostPort.draft ?? "\(committedPort)").trimmedWhitespace) != committedPort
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
        guard let port = Int(raw.trimmedWhitespace), (1...65535).contains(port) else {
            let owner = bannerOwner(surface: .settings, op: "set_host_hub", target: "port", inlineTarget: .hostPort)
            updateActionBanner("Port must be an integer from 1 to 65535.", owner: owner)
            feedback.expire(.init(.hostPort))
            rebuildSettingsPanel(preservingEditor: true, tabs: [.hubs])
            return nil
        }
        return port
    }

    func handlePasteHubInvite() {
        guard !draftEditFenceActive, !hubForm.reviewingInvite else { return }
        let owner = bannerOwner(surface: .settings, op: "paste_hub_invite")
        if (settingsPanel?.firstResponder as? NSTextView)?.hasMarkedText() != true { syncAddHubFieldsFromControls() }
        guard (settingsPanel?.firstResponder as? NSTextView)?.hasMarkedText() != true, !hubForm.hasUnsavedDraft else {
            updateActionBanner("Save or cancel the current Hub draft before reviewing a clipboard invite.", owner: owner)
            rebuildSettingsPanel(tabs: []); return
        }
        let raw = readPasteboardString().trimmedWhitespace
        let payload: String
        if HubFormState.hasRemoteHost(raw), let data = try? JSONEncoder().encode(["url": raw]) {
            payload = String(decoding: data, as: UTF8.self)
        } else if raw.hasPrefix("cito setup ") || raw.hasPrefix("{") {
            payload = raw
        } else {
            updateActionBanner("Clipboard does not contain a valid Hub invite or http(s):// URL.", owner: owner)
            rebuildSettingsPanel(tabs: []); return
        }
        guard settingsPanel?.makeFirstResponder(nil) == true else { return }
        updateActionBanner(nil, owner: owner)
        settingsRoot?.joinReview = nil
        hubForm = HubFormState(mode: .clipboard(source: payload))
        hubForm.parseRequest = UUID().uuidString
        emit(["op":"paste_hub_invite", "invite":payload, "parse_only":true, "request_id":hubForm.parseRequest])
        rebuildSettingsPanel(revealAddHub: true, syncFields: false, tabs: [.hubs])
    }

    func refreshMountedHubInviteFeedback() {
        guard let root = settingsPanel?.contentView,
              let button: MenuControl = findView(in: root, id: "paste_hub_invite") else { return }
        updateHubInviteButton(button)
    }

    private func updateHubInviteButton(_ button: MenuControl) {
        if hubForm.reviewingInvite {
            button.setPending("Reviewing…"); return
        }
        let title = "Join from Clipboard"
        button.clearFeedback(title: title, accessibilityLabel: title)
        button.setLeadingSymbol("doc.on.clipboard")
        button.toolTip = title
        button.isEnabled = !draftEditFenceActive
    }

    private func makeHostNameRow(frame: NSRect, projection: HostNameSettings, delegate: SettingsHubsView) -> NSView {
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

    private func mountTrustPills(in card: NSView, id: String, title: String, x: CGFloat, y: CGFloat,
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

    private func selectMountedTrust(in root: NSView, id: String, trust: HubTrust) {
        if let track: SegmentBar = findView(in: root, id: id + "_track"),
           let pill: MenuControl = findView(in: track, id: "\(id):\(trust.rawValue)") { track.select(pill) }
    }

    private var displayedFormTrust: HubTrust {
        hubForm.displayedTrust(knownHubs: settings?.hubs ?? hubs)
    }

    func refreshMountedHubTrust() {
        if let root = settingsPanel?.contentView { selectMountedTrust(in: root, id: "settings_hub_trust", trust: displayedFormTrust) }
    }

    func buildHubsTab(in scroll: NSScrollView) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = scroll.contentSize.width - 2 * inset
        let fieldWidth = cardWidth - 28
        let allowance = settingsScrollerAllowance(scroll)
        let hubsView = SettingsHubsView(frame: NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: SettingsHubsView.minimumHeight))
        hubsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.hubs.scrollId)
        hubsView.isHidden = activeSettingsTab != .hubs
        hubsView.companion = self

        let hostHub = settings?.host_hub ?? HostHubSummary(
            enabled: false, running: false, port: 4291,
            endpoint_url: "http://127.0.0.1:4291", token: "",
            invite_command: "cito setup --hub lan --url http://127.0.0.1:4291 --default", auth_mode: nil, error: nil
        )
        let hasAddressChoice = hostHub.tailscale_url != nil && hostHub.lan_url != nil && hostHub.tailscale_url != hostHub.lan_url
        let nameHeight: CGFloat = 28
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
            let field = settingsFieldControls["host_hub_port"]
            let raw = field?.currentEditor()?.string ?? field?.stringValue ?? hostPort.draft ?? "\(committedPort)"
            guard let port = self.validHostPort(raw), port != committedPort else { return }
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
        let headingY = SettingsHubsView.minimumHeight - CitoMetrics.relatedGap - CitoMetrics.majorSectionGap
        let connectedTitle = textLabel("Connected Hubs", .zero, size: CitoMetrics.sectionFont.pointSize,
                                       weight: .semibold, color: CitoPalette.secondaryText)
        connectedTitle.identifier = NSUserInterfaceItemIdentifier("connected_hubs_heading")
        hubsView.addSubview(connectedTitle)

        let pasteBtn = MenuControl("Join from Clipboard", frame: NSRect(x: 0, y: 0, width: 0, height: CitoMetrics.majorSectionGap), leadingSymbol: "doc.on.clipboard", radius: 6)
        pasteBtn.identifier = NSUserInterfaceItemIdentifier("paste_hub_invite")
        pasteBtn.reservedTitles = [("Join from Clipboard", "doc.on.clipboard"), ("Reviewing…", nil)]
        updateHubInviteButton(pasteBtn)
        pasteBtn.pressed = { [weak self] in self?.handlePasteHubInvite() }
        hubsView.addSubview(pasteBtn)

        let addBtn = MenuControl("Add Hub…", frame: NSRect(x: 0, y: 0, width: 0, height: CitoMetrics.majorSectionGap), leadingSymbol: "plus", radius: 6)
        addBtn.identifier = NSUserInterfaceItemIdentifier("open_add_hub")
        addBtn.pressed = { [weak self] in
            guard let self, !draftEditFenceActive else { return }
            guard allowReplacingHubDraft("adding another Hub"), settingsPanel?.makeFirstResponder(nil) == true else { return }
            let open = self.hubForm.isEditing || !self.hubForm.isOpen
            self.hubForm = HubFormState(mode: open ? .add : .closed)
            self.settingsRoot?.joinReview = nil
            self.rebuildSettingsPanel(revealAddHub: open, syncFields: false, tabs: [.hubs])
            if let field = self.hubFormFocusTarget() { self.settingsPanel?.makeFirstResponder(field) }
        }
        addBtn.isEnabled = !draftEditFenceActive && hubForm.pendingSave == nil
        hubsView.addSubview(addBtn)
        layoutBar(in: hubsView, insetLeft: inset, insetRight: inset, y: headingY, height: CitoMetrics.majorSectionGap,
                  spacing: CitoMetrics.relatedGap, flexible: connectedTitle, trailing: [pasteBtn, addBtn])

        if hubForm.isOpen {
            let parsingClipboard = hubForm.clipboardSource != nil
            let error = hubForm.error
            let isOIDC = !editingBuiltinHub && hubForm.authMode == .oidc
            let oidcExpanded = isOIDC && hubForm.oidcExpanded
            let caption: NSTextField?
            if editingBuiltinHub {
                caption = nil
            } else {
                var text = "Personal Hubs connect your Macs automatically; Team Sign-In (OIDC) Hubs start private to your account (@user) until shared with Everyone."
                if let review = hubForm.join?.config.review {
                    var details = [review.rejoin ? "Saved Hub" : "New Hub", review.enabled ? "Enabled" : "Disabled"]
                    if review.has_invite_token { details.append("Includes a shared token") }
                    if isOIDC && !hubForm.user.isEmpty { details.append("Handle: @\(hubForm.user)") }
                    if !isOIDC && hubForm.hasOIDCDraft {
                        details += [hubForm.issuer, hubForm.clientId, hubForm.redirectPort].filter { !$0.isEmpty }
                    }
                    text = details.joined(separator: " · ") + ". " + text
                }
                let label = textLabel(text, NSRect(x: 14, y: oidcExpanded ? 40 : 60, width: fieldWidth, height: 0),
                                      size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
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
            let joinDefault = reviewedJoinDefault
            let handleWarning = hubForm.isEditing && !isOIDC
            let extraSpace: CGFloat = handleWarning ? 22 : joinDefault != nil ? 24 : 0
            let formHeight = (editingBuiltinHub ? 124 : max(minimumFormHeight, 236 + manualFieldSpace + captionHeight)) + extraSpace
            let form = SettingsHubForm(frame: NSRect(x: inset, y: headingY - CitoMetrics.relatedGap - formHeight, width: cardWidth, height: formHeight), radius: 10,
                color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
            form.autoresizingMask = [.width]
            form.identifier = NSUserInterfaceItemIdentifier("add_hub_form")
            form.companion = self
            form.measurementWidth = fieldWidth - allowance

            func add(_ view: NSView, sizing: NSView.AutoresizingMask = [.width]) {
                if let field = view as? NSTextField, field.isEditable { field.delegate = form }
                view.autoresizingMask = sizing
                form.addSubview(view)
            }
            @discardableResult
            func fieldLabel(_ title: String, _ frame: NSRect, sizing: NSView.AutoresizingMask = [.width], id: String? = nil) -> NSTextField {
                let label = textLabel(title, frame, size: CitoMetrics.supportingText, weight: .semibold, color: CitoPalette.secondaryText)
                label.frame.size.height = label.measuredIntrinsicHeight
                if let id { label.identifier = NSUserInterfaceItemIdentifier(id) }
                add(label, sizing: sizing)
                return label
            }
            if parsingClipboard {
                add(textLabel(error == nil ? "Reviewing Hub invite…" : "The Hub invite could not be read.",
                              NSRect(x: 14, y: 140, width: fieldWidth, height: 18), size: 12, weight: .semibold))
            } else if editingBuiltinHub {
                add(textLabel("This Mac (Local Hub)",NSRect(x:14,y:94,width:fieldWidth,height:18),size:12.5,weight:.semibold))
                fieldLabel("Username (Optional)",NSRect(x:14,y:72,width:fieldWidth,height:14))
                add(makeEditableField("settings_hub_user",frame:NSRect(x:14,y:44,width:fieldWidth,height:24),placeholder:"Defaults to your Mac username",value:hubForm.user,accessibilityLabel:"Hub username"))
            } else {
                let nameX = cardWidth - 160
                fieldLabel("Hub URL",NSRect(x:14,y:211,width:nameX-22,height:13))
                let nameLabel = fieldLabel("Hub Name (Optional)", NSRect(x: nameX, y: 211, width: 146, height: 0), sizing: [.minXMargin])
                let nameNotice = NSTextField(wrappingLabelWithString: "")
                nameNotice.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
                nameNotice.textColor = CitoPalette.secondaryText
                nameNotice.identifier = NSUserInterfaceItemIdentifier("hub_default_name")
                nameNotice.frame = NSRect(x: 14, y: nameLabel.frame.maxY + CitoMetrics.inlineGap, width: fieldWidth, height: 0)
                add(nameNotice)
                form.nameNotice = nameNotice
                add(makeEditableField("settings_hub_url",frame:NSRect(x:14,y:185,width:nameX-22,height:24),placeholder:"http://192.168.1.10:4291",value:hubForm.url,accessibilityLabel:"Hub URL"))
                let nameField = makeEditableField("settings_hub_name",frame:NSRect(x:nameX,y:185,width:146,height:24),placeholder:hubNamePlaceholder,value:hubForm.name,accessibilityLabel:"Hub name")
                if hubForm.isEditing { nameField.toolTip = hubForm.originalName }
                add(nameField, sizing: [.minXMargin])
                fieldLabel("Access",NSRect(x:14,y:157,width:48,height:14),sizing:[])
                let authOptions: [(HubFormAuthMode, String)] = (hubForm.isEditing ? [] : [(.auto, "Auto")]) +
                    [(.none, "No Auth"), (.token, "Token"), (.oidc, "Team Sign-In")]
                let authPills = authOptions.map { mode, label in
                    let pill=MenuControl(label,frame:NSRect(x:0,y:3,width:MenuControl.intrinsicWidth(label),height:22),radius:11)
                    pill.isEnabled = !draftEditFenceActive
                    pill.identifier=NSUserInterfaceItemIdentifier("settings_hub_auth:\(mode.rawValue)")
                    pill.pressed={ [weak self] in
                        guard let self=self else{return}
                        if self.hubForm.authMode != mode { self.hubForm.generation += 1 }
                        if self.hubForm.isInviteDraft || self.hubForm.join != nil { self.hubForm.parseRequest = "" }
                        self.hubForm.authMode = mode
                        self.rebuildSettingsPanel(revealAddHub: true, tabs: [.hubs])
                    }
                    return pill
                }
                SegmentBar.mount(in: form, frame: NSRect(x: 68, y: 150, width: cardWidth - 82 - allowance, height: 26),
                    id: "settings_hub_auth_track", segments: authPills,
                    selected: authPills.first { $0.identifier?.rawValue == "settings_hub_auth:\(hubForm.authMode.rawValue)" })
                mountTrustPills(in: form, id: "settings_hub_trust", title: "Prompt Guard", x: 96, y: 118,
                                allowance: allowance, enabled: !draftEditFenceActive, selected: displayedFormTrust) { [weak self] trust in
                    guard let self else { return }
                    self.syncAddHubFieldsFromControls()
                    let url = self.hubForm.effectiveURL
                    guard !url.isEmpty else { self.refreshMountedHubTrust(); return }
                    let endpoint = self.hubForm.knownEndpoint(knownHubs: self.settings?.hubs ?? self.hubs)
                    let choice = HubFormState.TrustSelection.explicit(trust, boundURL: url, boundEndpoint: endpoint)
                    if self.hubForm.trustSelection != choice { self.hubForm.generation += 1 }
                    self.hubForm.trustSelection = choice
                }
                if hubForm.authMode == .none || hubForm.authMode == .auto {
                    fieldLabel("Username (Optional)",NSRect(x:14,y:97,width:fieldWidth,height:14))
                    add(makeEditableField("settings_hub_user",frame:NSRect(x:14,y:71,width:fieldWidth,height:24),placeholder:"Defaults to your Mac username",value:hubForm.user,accessibilityLabel:"Hub username"))
                } else if hubForm.authMode == .token {
                    let userX = cardWidth - 184
                    fieldLabel("Shared Access Token",NSRect(x:14,y:97,width:userX-22,height:14))
                    fieldLabel("Username (Optional)",NSRect(x:userX,y:97,width:170,height:14),sizing:[.minXMargin])
                    var tokenY: CGFloat = 71
                    if hubForm.isEditing || hubForm.join != nil {
                        let help = NSTextField(wrappingLabelWithString: HubFormState.TokenSource.replacement.instructions)
                        help.identifier = NSUserInterfaceItemIdentifier("hub_token_instructions")
                        help.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
                        help.textColor = CitoPalette.secondaryText
                        let height = help.measuredHeight(forWidth: form.measurementWidth)
                        // Insert the hint immediately below the paired token and username fields.
                        let space = height + CitoMetrics.relatedGap
                        for child in form.subviews { child.frame.origin.y += space }
                        help.frame = NSRect(x: 14, y: 71, width: fieldWidth, height: height)
                        add(help)
                        form.frame = form.frame.offsetBy(dx: 0, dy: -space)
                        form.frame.size.height += space
                        tokenY += space
                    }
                    add(makeEditableField("settings_hub_token", frame: NSRect(x: 14, y: tokenY, width: userX - 22, height: 24),
                                          placeholder: "Paste token from host Mac", value: hubForm.token, secret: true, accessibilityLabel: "Hub token"))
                    add(makeEditableField("settings_hub_user", frame: NSRect(x: userX, y: tokenY, width: 170, height: 24),
                                          placeholder: "e.g. alice", value: hubForm.user, accessibilityLabel: "Hub username"), sizing: [.minXMargin])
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
                        let hasIssuer = hubForm.isEditing && !hubForm.issuer.trimmedWhitespace.isEmpty
                        let issuer = hubForm.issuer.replacingOccurrences(of: "^https?://", with: "", options: .regularExpression)
                        let title = hasIssuer ? "OIDC: \(issuer) · Auto-discovered" : "Sign-in settings (issuer, client ID, port) are auto-discovered from the Hub URL."
                        let summary = textLabel(title, NSRect(x: 14, y: 92, width: fieldWidth, height: 0),
                                                size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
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
                        self.rebuildSettingsPanel(revealAddHub: true, tabs: [.hubs])
                    }
                    form.addSubview(manual)
                }
            }

            if let caption {
                for control in form.subviews { control.frame.origin.y += captionHeight }
                add(caption)
            }
            for control in form.subviews { control.frame.origin.y += extraSpace }
            if handleWarning {
                let warning = fieldLabel("Changing the username switches your inbox and listeners on this Hub.",
                                         NSRect(x: 14, y: 40, width: fieldWidth, height: 0), id: "hub_handle_warning")
                warning.toolTip = warning.stringValue
            } else if let joinDefault, !parsingClipboard {
                let checkbox = SettingsCheckbox(title: "Set as default Hub", target: self, action: #selector(toggleJoinDefault(_:)))
                checkbox.identifier = NSUserInterfaceItemIdentifier("join_hub_set_default")
                checkbox.state = joinDefault ? .on : .off
                checkbox.frame.origin = NSPoint(x: 14, y: 40)
                checkbox.isEnabled = !draftEditFenceActive && hubForm.join?.config.review?.enabled != false
                form.addSubview(checkbox)
            }
            let cancelBtn = MenuControl("Cancel", frame: NSRect(x: 306, y: 12, width: 72, height: 24), radius: 6)
            cancelBtn.identifier = NSUserInterfaceItemIdentifier("cancel_add_hub")
            cancelBtn.isEnabled = !draftEditFenceActive
            cancelBtn.pressed = { [weak self] in
                guard let self = self else { return }
                self.hubForm = HubFormState()
                self.settingsRoot?.joinReview = nil
                self.rebuildSettingsPanel(tabs: [.hubs])
            }
            form.addSubview(cancelBtn)

            let submitBtn = MenuControl(hubForm.isEditing ? (editingBuiltinHub ? "Save" : "Save Hub") : "Join Hub", frame: NSRect(x: 386, y: 12, width: 0, height: 24), radius: 6)
            submitBtn.identifier = NSUserInterfaceItemIdentifier("submit_add_hub")
            submitBtn.style = .prominent
            submitBtn.isEnabled = !draftEditFenceActive && !parsingClipboard
            submitBtn.reservedTitles = ["Save", "Save Hub", "Join Hub", "Saving…", "Adding…", "Reviewing…"].map { ($0, nil) }
            if hubForm.reviewingInvite { submitBtn.setPending("Reviewing…") }
            else if hubForm.pendingSave != nil { submitBtn.setPending(hubForm.isEditing ? "Saving…" : "Adding…") }
            submitBtn.pressed = { [weak self] in
                guard let self, !draftEditFenceActive, hubForm.pendingSave == nil, !hubForm.reviewingInvite,
                      hubForm.clipboardSource == nil, !hubForm.isInviteDraft else { return }
                self.syncAddHubFieldsFromControls()
                let url = self.hubForm.effectiveURL
                let knownHubs = self.settings?.hubs ?? self.hubs
                let endpoint = self.hubForm.knownEndpoint(knownHubs: knownHubs)
                self.hubForm.resolveToken(endpoint: endpoint, commit: true)
                self.hubForm.resolveTrust(endpoint: endpoint, commit: true)
                self.refreshMountedHubTrust()
                let nameExplicit = !self.hubForm.name.trimmedWhitespace.isEmpty
                let resetName = !nameExplicit && self.hubForm.isEditing && !self.editingBuiltinHub
                let name = nameExplicit
                    ? (self.hubForm.name == self.hubForm.originalName ? self.hubForm.originalName : self.normalizeHubName(self.hubForm.name))
                    : (self.hubForm.proposedName ?? "")
                if let error = self.hubValidationError(knownHubs: knownHubs, endpoint: endpoint, submitting: true) {
                    // A typed invalid draft already has a live diagnostic; retain a
                    // submission-only error (for example an empty URL) as well.
                    if self.preflightHubError?.message != error { self.hubForm.error = .init(error) }
                    self.refreshMountedHubFormFeedback()
                    let form: SettingsHubForm? = self.settingsRoot.flatMap { self.findView(in: $0, id: "add_hub_form") }
                    form?.revealError()
                    return
                }
                // Only compare canonical endpoints. Rust checks the original URL
                // before discovery even if one or both hints have not arrived.
                let tokenURL: String
                if case let .bound(source, boundEndpoint) = self.hubForm.tokenBinding {
                    tokenURL = source
                    if self.hubForm.authMode == .token, let boundEndpoint, let endpoint, boundEndpoint != endpoint {
                        // A non-join mismatch failed validation above. Re-admit the new destination without the stale replacement.
                        self.hubForm.token = ""
                        self.hubForm.invalidateJoinReview()
                        if let field = self.settingsFieldControls["settings_hub_token"] {
                            field.currentEditor()?.string = ""
                            field.stringValue = ""
                        }
                    }
                } else { tokenURL = "" }
                var action: [String: Any] = [
                    "op": "setup_save_hub",
                    "set_default": self.reviewedJoinDefault ?? !self.hasEnabledRemoteDefault
                ]
                var submittedTrust = self.hubForm.inheritedTrust(endpoint: endpoint)
                if !self.editingBuiltinHub, case let .explicit(trust, boundURL, boundEndpoint) = self.hubForm.trustSelection {
                    action["trust"] = trust.rawValue
                    action["trust_url"] = boundURL
                    if endpoint != nil && boundEndpoint != nil { submittedTrust = trust }
                }
                if let join = self.hubForm.join {
                    guard let review = join.config.review else {
                        self.hubForm.error = .init("This daemon cannot confirm the invite. Update it and review again.")
                        self.rebuildSettingsPanel(revealAddHub: true, tabs: [.hubs])
                        return
                    }
                    let edits = join.edits(in: self.hubForm)
                    var intent = join.intent(edits, tokenURL: tokenURL)
                    if !join.reviewed(edits) || (!nameExplicit && name.isEmpty) {
                        // A different selector may resolve to another account or a fresh profile.
                        // Display a new admission; never submit it on the user's behalf.
                        self.hubForm.parseRequest = UUID().uuidString
                        intent["op"] = "paste_hub_invite"
                        intent["parse_only"] = true
                        intent["request_id"] = self.hubForm.parseRequest
                        self.emit(intent)
                        self.refreshMountedHubFormFeedback()
                        self.refreshMountedHubInviteFeedback()
                        return
                    }
                    intent["revision"] = review.revision
                    action["reviewed_invite"] = intent
                } else {
                    if !nameExplicit && (name.isEmpty || !self.hubForm.parseRequest.isEmpty) {
                        self.requestHubPreview()
                        self.refreshMountedHubFormFeedback()
                        return
                    }
                    action["name"] = name
                    if self.hubForm.urlChanged { action["url"] = url }
                    if let initial = self.hubForm.initialHub, !self.editingBuiltinHub { action["expected_url"] = initial.url }
                    // Let the daemon retain or rediscover unchanged access settings by destination.
                    if self.hubForm.authMode != .auto, self.hubForm.authMode != self.hubForm.initialHub?.auth {
                        action["auth_mode"] = self.hubForm.authMode.rawValue
                    }
                    if nameExplicit { action["name_explicit"] = true }
                    if resetName { action["reset_name"] = true }
                    if self.hubForm.isEditing { action["edit"]=true; action["original_name"]=self.hubForm.originalName; action.removeValue(forKey:"set_default") }
                    let tok = self.hubForm.token.trimmedWhitespace
                    let usr = self.hubForm.user.trimmedWhitespace
                    let iss = self.hubForm.issuer.trimmedWhitespace
                    let cid = self.hubForm.clientId.trimmedWhitespace
                    if self.hubForm.authMode == .token, !tok.isEmpty {
                        action["token"] = tok
                        action["token_url"] = tokenURL
                    }
                    if [.auto, .none, .token].contains(self.hubForm.authMode) { if !usr.isEmpty { action["user"]=usr } else if self.hubForm.isEditing { action["user"]=NSNull() } }
                    if self.hubForm.authMode == .oidc {
                        if !iss.isEmpty { action["issuer"] = iss } else if self.hubForm.isEditing { action["issuer"] = NSNull() }
                        if !cid.isEmpty { action["client_id"] = cid } else if self.hubForm.isEditing { action["client_id"] = NSNull() }
                        if let port = Int(self.hubForm.redirectPort.trimmedWhitespace) { action["redirect_port"] = port }
                        else if self.hubForm.isEditing { action["redirect_port"] = NSNull() }
                        // A URL-only edit must discover the destination's metadata,
                        // while deliberate overrides and explicit clears retain priority.
                        if let initial = self.hubForm.initialHub, !initial.matches(url: url, endpoint: endpoint) || !knownHubs.contains(where: { $0.formProfile == initial }) {
                            if iss == initial.issuer.trimmedWhitespace { action.removeValue(forKey:"issuer") }
                            if cid == initial.clientId.trimmedWhitespace { action.removeValue(forKey:"client_id") }
                            if self.hubForm.redirectPort.trimmedWhitespace == initial.redirectPort.trimmedWhitespace { action.removeValue(forKey:"redirect_port") }
                        }
                    }
                }
                if !nameExplicit { action["expected_name"] = name }
                let profile = HubFormProfile(name: name, url: url, endpoint: endpoint, auth: self.hubForm.authMode,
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
            refreshMountedHubFormNotices(form)
            hubsView.addSubview(form)
        } else {
            mountHubRows(resolvedSettingsHubs, in: hubsView, below: pasteBtn, allowance: allowance)
        }
        updateSharingNotice(in: hostCard, allowance: allowance)
        // Keep the host identity and sharing controls after the connected inventory.
        if let projection = hostNameSettings {
            hubsView.addSubview(makeHostNameRow(frame: NSRect(x: inset, y: 0, width: cardWidth, height: nameHeight),
                                               projection: projection, delegate: hubsView))
        }
        hubsView.addSubview(hostCard)
        positionSharingCard(in: hubsView)
        mountSettingsCards(hubsView, on: scroll)
    }

    private var hasEnabledRemoteDefault: Bool {
        resolvedSettingsHubs.contains { $0.enabled && $0.is_default && $0.is_builtin != true }
    }

    private var reviewedJoinDefault: Bool? {
        guard !hubForm.isEditing, let review = settingsRoot?.joinReview else { return nil }
        if hubForm.join?.config.review?.enabled == false { return false }
        switch review {
        case .implicit: return (hubForm.join?.config.set_default ?? true) && !hasEnabledRemoteDefault
        case .explicit(let selected): return selected
        }
    }

    @objc private func toggleJoinDefault(_ sender: NSButton) {
        hubForm.generation += 1
        settingsRoot?.joinReview = .explicit(sender.state == .on)
    }

    func refreshMountedHubRows() -> Bool {
        guard let root = settingsPanel?.contentView,
              let scroll: NSScrollView = findView(in: root, id: SettingsTab.hubs.scrollId),
              let document = scroll.documentView as? SettingsHubsView,
              let rendered = document.renderedRows,
              let headerAction = document.subviews.first(where: { $0.identifier?.rawValue == "paste_hub_invite" }) else { return false }
        let hubs = resolvedSettingsHubs
        // Sign-in receipts change the mounted control even when the Hub DTO is unchanged.
        guard hubs != rendered || hubs.contains(where: { hub in
            guard let control: MenuControl = findView(in: document, id: "login_hub:\(hub.name)") else { return false }
            return control.isEnabled == hubSignInPending(hub.name)
        }) else { return false }
        for row in document.subviews where row.identifier?.rawValue.hasPrefix("settings_hub:") == true {
            MenuControl.clearHoverWhere { $0.isDescendant(of: row) }
            row.removeFromSuperview()
        }
        mountHubRows(hubs, in: document, below: headerAction, allowance: settingsScrollerAllowance(scroll),
                     before: document.subviews.first { ["host_name_row", "host_hub_card"].contains($0.identifier?.rawValue ?? "") })
        positionSharingCard(in: document)
        preserveHubViewport(in: scroll, fitting: document)
        return true
    }

    private func positionSharingCard(in document: NSView) {
        guard let card: NSView = findView(in: document, id: "host_hub_card") else { return }
        let inventoryBottom = document.subviews.filter { view in
            let id = view.identifier?.rawValue ?? ""
            return id == "paste_hub_invite" || id == "add_hub_form" || id.hasPrefix("settings_hub:")
        }.map { $0.frame.minY }.min() ?? document.bounds.height
        var top = inventoryBottom - CitoMetrics.sectionGap
        if let name: NSView = findView(in: document, id: "host_name_row") {
            name.frame.origin.y = top - name.frame.height
            top = name.frame.minY - CitoMetrics.relatedGap
        }
        card.frame.origin.y = top - card.frame.height
    }

    private func preserveHubViewport(in scroll: NSScrollView, fitting document: NSView) {
        // Preserve the top-relative viewport when the document grows.
        let origin = scroll.contentView.bounds.origin
        let delta = fitSettingsCards(document, minimumHeight: SettingsHubsView.minimumHeight)
        if delta != 0 {
            let maxY = max(0, document.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: origin.x, y: min(maxY, max(0, origin.y + delta))))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
    }

    private func mountHubRows(_ hubs: [Hub], in document: SettingsHubsView, below headerAction: NSView, allowance: CGFloat,
                              before sharingCard: NSView? = nil) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = document.bounds.width - 2 * inset
        let enabledCount = hubs.filter(\.enabled).count
        var rowTop = headerAction.frame.minY - CitoMetrics.relatedGap
        for (index, hub) in hubs.enumerated() {
            let name = hub.name
            let readiness = hub.readiness
            let canDisable = !hub.enabled || enabledCount > 1
            let menuOpen = settingsRoot?.hubMenu == name
            let row = roundedView(NSRect(x: inset, y: 0, width: cardWidth, height: 0), radius: 9,
                color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
            row.identifier = NSUserInterfaceItemIdentifier("settings_hub:\(name)")
            row.autoresizingMask = [.width]
            let actionFrame = NSRect(x: 0, y: 0, width: 0, height: 22)
            func action(_ title: String, _ id: String, run: @escaping () -> Void) -> MenuControl {
                let button = MenuControl(title, frame: actionFrame, paddingX: 7)
                button.identifier = NSUserInterfaceItemIdentifier("\(id):\(name)")
                button.pressed = run
                row.addSubview(button)
                return button
            }
            func mutation(_ title: String, _ id: String, _ op: String, fields: [String: Any] = [:]) -> MenuControl {
                let button = action(title, id) { [weak self] in
                    guard let self, !isPending(op, hub: name), let live = resolvedSettingsHubs.first(where: { $0.name == name }),
                          live.formProfile == hub.formProfile else { return }
                    if op == "setup_toggle_hub" {
                        guard !live.enabled || resolvedSettingsHubs.filter(\.enabled).count > 1 else { return }
                    }
                    var action = fields.merging(["op":op, "hub":name]) { _, value in value }
                    if op == "set_auto_listen" { action["expected_authority"] = hub.action_authority?.wireValue }
                    emit(action, from: .settings)
                    if op == "set_auto_listen" { rebuildSettingsPanel(tabs: [.hubs]) }
                }
                if op == "setup_set_default_hub" || op == "setup_toggle_hub" {
                    button.reservedTitles = [(title, nil), ("Applying…", nil)]
                    if isPending(op, hub: name) { button.setPending("Applying…") }
                } else if isPending(op, hub: name) { button.isEnabled = false }
                return button
            }
            let overflow = action(menuOpen ? "Close Options" : "⋯", "hub_options") { [weak self] in
                guard let self, settingsPanel?.makeFirstResponder(nil) == true else { return }
                settingsRoot?.hubMenu = menuOpen ? nil : name
                repaintHubOptions(focus: "hub_options:\(name)")
            }
            overflow.setAccessibilityLabel(menuOpen ? "Close options for \(name)" : "More options for \(name)")
            overflow.toolTip = overflow.accessibilityLabel()
            var primary: [NSView] = []
            let recovery = hub.authenticationAction ?? readiness.recovery
            if let recovery, recovery != .hubSettings, !(menuOpen && recovery == .editHub) {
                let id = recovery.hubAction == nil ? "recover_hub" : "login_hub"
                let button = makeHubRecoveryControl(hub: name, recovery: recovery, id: "\(id):\(name)", frame: actionFrame,
                    paddingX: 7, from: .settings) { [weak self] in
                    self?.resolvedSettingsHubs.first(where: { $0.name == name }).map { ($0.authenticationAction ?? $0.readiness.recovery) == recovery } == true
                }
                if recovery == .editHub && draftEditFenceActive { button.isEnabled = false }
                primary.append(button); row.addSubview(button)
            }
            primary.append(overflow)
            var lower: [NSView] = []
            if hub.enabled, let url = hub.advertisedMCPURL {
                let copy = makeMCPCopyControl(id: "copy_hub_mcp_url:\(name)", height: 22)
                copy.pressed = { [weak self, weak copy] in
                    guard let self, resolvedSettingsHubs.contains(where: { $0.name == name && $0.enabled && $0.advertisedMCPURL == url }) else { return }
                    copyText(url, control: copy, feedback: copiedMCPTitle)
                }
                row.addSubview(copy); lower.append(copy)
            }
            if hub.enabled {
                let auto = mutation(hub.auto_listen == true ? "Auto-Listen: On" : "Auto-Listen: Off", "auto_listen_hub", "set_auto_listen",
                    fields: ["enabled": hub.auto_listen != true])
                auto.setAccessibilityValue(hub.auto_listen == true ? "On" : "Off")
                lower.insert(auto, at: 0)
            }
            let subtitle = hub.settingsRowSubtitle
            layoutBar(in: row, insetLeft: 28, y: 7, height: 22, trailing: lower)
            let subtitleWidth = (lower.first.map { $0.frame.minX - CitoMetrics.gap } ?? cardWidth - 14) - 28
            let subtitleHeight = measureWrappedHeight(subtitle, width: subtitleWidth - allowance,
                                                       font: .systemFont(ofSize: CitoMetrics.supportingText))
            let lowerHeight = max(subtitleHeight, 22)
            var detailHeight: CGFloat = 0
            if menuOpen {
                var maintenance: [MenuControl] = []
                let edit = makeHubRecoveryControl(hub: name, recovery: .editHub, id: "edit_hub:\(name)",
                    frame: actionFrame, paddingX: 7, from: .settings)
                edit.clearFeedback(title: "Edit…", accessibilityLabel: "Edit \(name)")
                edit.isEnabled = !draftEditFenceActive
                row.addSubview(edit)
                maintenance.append(edit)
                if hub.enabled && !hub.is_default { maintenance.append(mutation("Set Default", "set_default_hub", "setup_set_default_hub")) }
                if hubs.count > 1 {
                    for (direction, title, available) in [("up", "Move Up", index > 0), ("down", "Move Down", index < hubs.count - 1)] {
                        let move = mutation(title, "move_hub_\(direction)", "setup_reorder_hub", fields: ["direction": direction])
                        move.isEnabled = move.isEnabled && available
                        maintenance.append(move)
                    }
                }
                if canDisable {
                    maintenance.append(mutation(hub.enabled ? "Disable" : "Enable", "toggle_hub", "setup_toggle_hub", fields: ["enabled": !hub.enabled]))
                    if hub.is_builtin != true {
                        let remove = action("Remove…", "remove_hub") { [weak self] in
                            guard let self, let window = settingsPanel, settingsVisible, activeSettingsTab == .hubs else { return }
                            let alert = makeConfirmationAlert(title: "Remove \(name)?",
                                detail: "Local history, listeners, and credentials for this Hub on this Mac will be removed. Remote Hub data is untouched.",
                                confirm: "Remove Hub", destructive: true)
                            let invoker: MenuControl? = window.contentView.flatMap { self.findView(in: $0, id: "remove_hub:\(name)") }
                            let isCurrent = { [weak self] in
                                guard let self, settingsVisible, activeSettingsTab == .hubs,
                                      !isPending("setup_remove_hub", hub: name) else { return false }
                                let rows = resolvedSettingsHubs
                                guard let current = rows.first(where: { $0.name == name }), current.is_builtin != true,
                                      current.formProfile == hub.formProfile, current.sharesChannelAuthority(with: hub) else { return false }
                                if let captured = hub.action_authority,
                                   let live = self.hubs.first(where: { $0.name == name })?.action_authority, live != captured { return false }
                                return !current.enabled || rows.filter(\.enabled).count > 1
                            }
                            let stale = { [weak self] in
                                guard let self else { return }
                                updateActionBanner("This Hub changed. Review the current Hub before removing it.",
                                                   owner: bannerOwner(surface: .settings, op: "setup_remove_hub", hub: name))
                                rebuildSettingsPanel(tabs: [.hubs])
                            }
                            presentConfirmationSheet(alert, over: window, from: invoker,
                                binding: .init(isCurrent: isCurrent, showStaleNotice: stale)) { [weak self] confirmed in
                                guard let self else { return }
                                if confirmed {
                                    var action: [String: Any] = ["op": "setup_remove_hub", "hub": name]
                                    action["expected_authority"] = hub.action_authority?.wireValue
                                    emit(action, from: .settings)
                                }
                            }
                        }
                        remove.style = .destructiveHover
                        remove.isEnabled = !isPending("setup_remove_hub", hub: name)
                        maintenance.append(remove)
                    }
                }
                // Keep the keyboard order and label widths stable in the legacy scroller viewport.
                let groups = [Array(maintenance.prefix(3)), Array(maintenance.dropFirst(3))]
                for group in groups.reversed() where !group.isEmpty {
                    layoutBar(in: row, y: detailHeight + 7, height: 22, leading: group)
                    detailHeight += 30
                }
                if let admin = hub.can_configure_hub {
                    let text = admin ? "Hub access: Administrator" : "Hub access: Member (not an administrator)"
                    let label = textLabel(text, NSRect(x: 14, y: detailHeight + 6, width: cardWidth - 28, height: 0),
                                          size: CitoMetrics.supportingText)
                    label.identifier = NSUserInterfaceItemIdentifier("hub_admin_status:\(name)")
                    label.autoresizingMask = [.width]
                    row.addSubview(label); detailHeight += 22
                }
                for (key, title, value) in [("principal", "Principal ID", hub.authenticatedPrincipal), ("subject", "OIDC subject", hub.sub)] {
                    guard let value, !value.isEmpty else { continue }
                    let label = textLabel("\(title): \(value)", .zero, size: CitoMetrics.supportingText)
                    label.identifier = NSUserInterfaceItemIdentifier("hub_\(key):\(name)")
                    label.lineBreakMode = .byTruncatingMiddle; label.toolTip = label.stringValue; label.isSelectable = true
                    row.addSubview(label)
                    let copy = action("Copy \(title)", "copy_hub_\(key)") { [weak self] in self?.copyText(value) }
                    layoutBar(in: row, y: detailHeight + 5, height: 22, flexible: label, trailing: [copy])
                    detailHeight += 24
                }
            }
            let rowHeight = lowerHeight + 42 + detailHeight
            rowTop -= rowHeight
            row.frame = NSRect(x: inset, y: rowTop, width: cardWidth, height: rowHeight)
            rowTop -= CitoMetrics.relatedGap
            let subtitleLabel = textLabel(subtitle, NSRect(x: 28, y: 7 + detailHeight, width: subtitleWidth, height: subtitleHeight), size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
            subtitleLabel.identifier = NSUserInterfaceItemIdentifier("settings_hub_status:\(name)")
            subtitleLabel.maximumNumberOfLines = 0; subtitleLabel.lineBreakMode = .byWordWrapping
            subtitleLabel.toolTip = hub.is_builtin == true ? subtitle : hub.url + "\n" + subtitle
            subtitleLabel.autoresizingMask = [.width]
            row.addSubview(subtitleLabel)
            for button in lower { button.frame.origin.y = detailHeight + 7 + (lowerHeight - button.frame.height) / 2 }
            let dot = roundedView(NSRect(x: 12, y: rowHeight - 24, width: 8, height: 8), radius: 4, color: readiness.color)
            dot.identifier = NSUserInterfaceItemIdentifier("settings_hub_status_dot:\(name)")
            row.addSubview(dot)
            let label = textLabel(name, .zero, size: CitoMetrics.rowText, weight: .semibold)
            label.identifier = NSUserInterfaceItemIdentifier("settings_hub_name:\(name)")
            label.lineBreakMode = .byTruncatingMiddle; label.toolTip = name
            row.addSubview(label)
            if hub.is_default {
                let badge = makePillBadge("Default", id: "default_hub:\(name)", height: 18, textColor: CitoPalette.infoText,
                                          fill: .labelColor.withAppearanceAlpha(0.06), paddingX: 6, minWidth: 0)
                row.addSubview(badge)
                primary.insert(badge, at: 0)
            }
            layoutBar(in: row, insetLeft: 28, y: rowHeight - 31, height: 22, flexible: label, trailing: primary)
            if let sharingCard { document.addSubview(row, positioned: .below, relativeTo: sharingCard) }
            else { document.addSubview(row) }
        }
        document.renderedRows = hubs
    }

    func repaintHubOptions(focus id: String) {
        rebuildSettingsPanel(tabs: [.hubs])
        if let root = settingsRoot, let control: MenuControl = findView(in: root, id: id), control.isEnabled {
            control.scrollToVisible(control.bounds)
            settingsPanel?.makeFirstResponder(control)
        }
    }

    func hubFormFocusTarget() -> NSTextField? {
        guard activeSettingsTab == .hubs, hubForm.isOpen else { return nil }
        return settingsFieldControls[editingBuiltinHub ? "settings_hub_user" : "settings_hub_url"]
    }

    var hubNamePlaceholder: String {
        if !hubForm.isEditing && hubForm.url.trimmedWhitespace.isEmpty { return "e.g. studio or work" }
        if let name = hubForm.proposedName {
            let text = "Default: \(name)"
            return measureTextWidth(text, font: .systemFont(ofSize: CitoMetrics.supportingBodyText)) <= 138 ? text : "See default above"
        }
        return HubFormState.hasRemoteHost(hubForm.effectiveURL) ? "From Hub URL" : "Automatic name"
    }
}
