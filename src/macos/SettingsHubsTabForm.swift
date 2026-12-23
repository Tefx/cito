import AppKit

final class SettingsHubForm: SurfaceView, NSTextFieldDelegate {
    weak var companion: Companion?
    var settlementFocus: [String]?
    var equalColumns: (left: [NSView], right: [NSView])? { didSet { layoutEqualColumns() } }
    var measurementWidth: CGFloat = 0
    var nameNotice: NSTextField?
    private var nameSpace: CGFloat = 0
    private var errorLabel: NSTextField?
    private var mcpRow: (view: NSView, url: String)?
    static let managementSpace: CGFloat = 66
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

extension Companion {
    func mountHubManagement(in form: SettingsHubForm, y: CGFloat, allowance: CGFloat) {
        let section = NSView(frame: NSRect(x: 0, y: y, width: form.bounds.width, height: SettingsHubForm.managementSpace))
        section.identifier = NSUserInterfaceItemIdentifier("hub_management_section")
        section.autoresizingMask = [.width]
        let title = textLabel("Agent Management", .zero, size: CitoMetrics.supportingText, weight: .semibold)
        title.frame.size.width = title.requiredSingleLineWidth
        title.frame.origin = .init(x: 14, y: 45 - title.frame.height / 2)
        section.addSubview(title)
        let help = textLabel("", NSRect(x: 14, y: 3, width: section.bounds.width - 28 - allowance, height: 29),
                             size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
        help.identifier = NSUserInterfaceItemIdentifier("hub_management_help")
        help.maximumNumberOfLines = 0
        help.lineBreakMode = .byWordWrapping
        help.autoresizingMask = [.width]
        section.addSubview(help)
        let authority = hubForm.managementAuthority
        let options = ManagementPolicy.allCases.map { policy in
            let pill = MenuControl(policy.settingsTitle, frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth(policy.settingsTitle), height: 22))
            pill.identifier = NSUserInterfaceItemIdentifier("settings_hub_management:\(policy.rawValue)")
            pill.pressed = { [weak self, weak form] in
                guard let self, let form, form.window === settingsPanel, settingsVisible, activeSettingsTab == .hubs,
                      hubForm.managementAuthority == authority else { return }
                syncAddHubFieldsFromControls()
                let (current, reason) = hubFormManagement()
                if reason == nil, let authority, policy != current {
                    requestManagementPolicy(authority: authority, policy: policy)
                }
                // The selector only reflects committed policy, even while a write is pending.
                refreshMountedHubManagement(form)
            }
            return pill
        }
        let trackX = title.frame.maxX + CitoMetrics.relatedGap
        SegmentBar.mount(in: section, frame: NSRect(x: trackX, y: 32, width: section.bounds.width - trackX - 14 - allowance, height: 26),
                         id: "settings_hub_management_track", segments: options, selected: nil)
        form.addSubview(section)
        if settingsVisible, activeSettingsTab == .hubs, let authority, let hub = authority.hub,
           let management = currentSettingsManagement(authority), management.policy == nil,
           !management.grantsPending, !management.policyPending, hubManagement[hub]?.latestReceipt?.operation != .managementPolicy {
            requestManagementPolicy(authority: authority)
        }
    }

    private func hubFormManagement() -> (ManagementPolicy?, String?) {
        guard let hub = resolvedSettingsHubs.first(where: { $0.name == hubForm.originalName }) else {
            return (nil, "Reopen the Hub to review its current connection.")
        }
        let management = hubManagementPresentation(hub)
        guard hubForm.managementAuthority == hub.action_authority else {
            return (nil, "The Hub connection changed. Reopen this form.")
        }
        let unavailable = management.unavailable ?? (hubForm.hasConnectionEdits ? "Save or discard connection changes first." : nil)
        let pending = management.policyPending || management.grantsPending
        return (management.policy, unavailable ?? (draftEditFenceActive || hubForm.draft.pendingSave != nil ? "Finish the current action first."
            : pending ? "Waiting for the Hub…" : management.policy == nil ? "Policy unavailable. Reopen Hub options to refresh." : nil))
    }

    private func refreshMountedHubManagement(_ form: SettingsHubForm) {
        guard let track: SegmentBar = findView(in: form, id: "settings_hub_management_track"),
              let help: NSTextField = findView(in: form, id: "hub_management_help") else { return }
        let (policy, reason) = hubFormManagement()
        let text = reason ?? "Controls how agents manage this Hub. Changes apply immediately."
        help.stringValue = text
        help.toolTip = text
        for case let pill as MenuControl in track.subviews {
            pill.isEnabled = reason == nil
            pill.toolTip = text
            pill.setAccessibilityHelp(text)
        }
        track.select(policy.flatMap { findView(in: track, id: "settings_hub_management:\($0.rawValue)") as MenuControl? })
    }

    var hubSettlementFocus: [String]? {
        let form: SettingsHubForm? = settingsPanel?.contentView.flatMap { findView(in: $0, id: "add_hub_form") }
        return form?.settlementFocus
    }

    func refreshMountedHubFormFeedback() {
        guard hubForm.isOpen, let root = settingsPanel?.contentView,
              let submit: MenuControl = findView(in: root, id: "submit_add_hub") else { return }
        if hubForm.reviewingInvite {
            submit.setPending("Reviewing…")
        } else if hubForm.draft.pendingSave != nil {
            submit.setPending(hubForm.isEditing ? "Saving…" : "Adding…")
        } else {
            let title = hubForm.isEditing ? (editingBuiltinHub ? "Save" : "Save Hub") : "Join Hub"
            submit.clearFeedback(title: title, accessibilityLabel: title)
            submit.isEnabled = !draftEditFenceActive && hubForm.clipboardSource == nil
            submit.toolTip = title
        }
        if let add: MenuControl = findView(in: root, id: "open_add_hub") { add.isEnabled = !draftEditFenceActive && hubForm.draft.pendingSave == nil }
        refreshMountedOIDCDisclosure()
        if settingsFieldControls["settings_hub_url"]?.currentEditor() == nil { refreshMountedHubTrust() }
        settingsFieldControls["settings_hub_name"]?.setEntryPlaceholder(hubNamePlaceholder)
        if let form = submit.superview as? SettingsHubForm { refreshMountedHubFormNotices(form) }
    }

    func refreshMountedHubFormNotices(_ form: SettingsHubForm) {
        let oldHeight = form.frame.height
        refreshMountedHubManagement(form)
        updateHubFormMCPRow(form)
        form.setDefaultName(hubForm.draft.proposedName.map { "Default: \($0)" })
        if let help: NSTextField = findView(in: form, id: "hub_token_instructions") {
            let source = hubForm.tokenSource(knownHubs: settings?.hubs ?? hubs)
            help.stringValue = source.instructions
            settingsFieldControls["settings_hub_token"]?.setEntryPlaceholder(source == .replacement ? "Paste token from host Mac" : "Optional replacement")
        }
        // Clearing a rejected invite leaves a blank URL; show the rejection rather than its empty-field preflight.
        let preflight = preflightHubError
        form.setError(hubForm.url.isEmpty ? hubForm.error ?? preflight : preflight ?? hubForm.error)
        if oldHeight != form.frame.height, let scroll = form.enclosingScrollView, let document = scroll.documentView {
            positionSharingCard(in: document)
            preserveHubViewport(in: scroll, fitting: document)
        }
    }

    var preflightHubError: HubInlineError? {
        guard hubForm.isOpen, hubForm.clipboardSource == nil, !hubForm.isInviteDraft,
              hubForm.draft.pendingSave == nil else { return nil }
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

    func hubValidationError(knownHubs: [Hub], endpoint: String?, submitting: Bool) -> String? {
        let url = hubForm.effectiveURL
        let validationURL = url.trimmedWhitespace
        if !hubForm.draft.name.trimmedWhitespace.isEmpty {
            let name = hubForm.draft.name == hubForm.originalName ? hubForm.originalName : normalizeHubName(hubForm.draft.name)
            if name.isEmpty { return "Hub name must contain a letter or number." }
            if !hubForm.isEditing && hubForm.join == nil && knownHubs.contains(where: { hub in
                guard hub.name.lowercased() == name.lowercased() else { return false }
                if hub.is_builtin == true { return true }
                if let endpoint, let saved = hub.endpoint { return endpoint != saved }
                // Exact spelling needs no preview. Otherwise defer same-name rejoin to the daemon.
                return hub.name != name && !hub.url.utf8.elementsEqual(url.utf8)
            }) { return "Hub name already exists. Choose a different name." }
        }
        if (submitting || hubForm.draft.urlEdited || !validationURL.isEmpty), validationURL != "local", validationURL != "local://" {
            guard let prefix = ["http://", "https://"].first(where: { validationURL.lowercased().hasPrefix($0) }) else {
                return "Hub URL must start with http:// or https://."
            }
            // The daemon can accept IDNA spellings that Foundation cannot parse.
            let rejected = hubForm.draft.resolvedDraft.map { $0.url.utf8.elementsEqual(url.utf8) && $0.endpoint == nil } ?? false
            if rejected || (hubForm.urlChanged && validationURL.dropFirst(prefix.count).first == "/") ||
                (endpoint == nil && !HubFormState.hasRemoteHost(validationURL)) {
                return "Enter a Hub URL using HTTP or HTTPS, without credentials, query, or fragment."
            }
        }
        if hubForm.draft.authMode == .token {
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
        if hubForm.draft.authMode == .oidc {
            let port = hubForm.draft.redirectPort.trimmedWhitespace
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
    func updateOIDCDisclosure(_ control: MenuControl) {
        var form = hubForm
        form.draft.oidcManualExpanded = false
        control.isEnabled = !draftEditFenceActive && !form.oidcExpanded
        control.toolTip = control.isEnabled ? control.label.stringValue : (form.isEditing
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
        for id in HubFormState.fieldKeys.keys {
            if let field = settingsFieldControls[id], let editor = field.currentEditor() as? NSTextView, !editor.hasMarkedText() {
                syncLiveDraftEditors(only: field)
            }
        }
        refreshMountedOIDCDisclosure()
    }

    func cancelHubFormWithEscape() {
        guard let window = settingsPanel, hubForm.draft.pendingSave == nil else { return }
        syncAddHubFieldsFromControls()
        let discard = { [weak self, weak window] in
            guard let self, let window, activeSettingsTab == .hubs, hubForm.isOpen,
                  !draftEditFenceActive, hubForm.draft.pendingSave == nil, window.makeFirstResponder(nil) else { return }
            hubForm = HubFormState()
            settingsRoot?.joinReview = nil
            rebuildSettingsPanel(syncFields: false, tabs: [.hubs])
        }
        if hubForm.hasUnsavedDraft {
            let alert = makeConfirmationAlert(title: "Discard Hub draft?", detail: "Unsaved Hub changes will be lost.",
                                              confirm: "Discard Draft", destructive: true)
            presentConfirmationSheet(alert, over: window) { if $0 { discard() } }
        } else { discard() }
    }

    func clearRejectedHubInviteFromURL() {
        guard hubForm.isInviteDraft else { return }
        // A rejected invite may contain a secret. Scrub both the draft and
        // the live field editor so a later commit or Undo cannot restore it.
        hubForm.url = ""
        if let field = settingsFieldControls["settings_hub_url"] {
            if let editor = field.currentEditor() as? NSTextView {
                editor.unmarkText()
                editor.string = ""
                editor.undoManager?.removeAllActions()
            }
            field.stringValue = ""
        }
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
        hubForm = HubFormState(clipboardSource: payload)
        hubForm.parseRequest = UUID().uuidString
        emit(["op":"paste_hub_invite", "invite":payload, "parse_only":true, "request_id":hubForm.parseRequest])
        rebuildSettingsPanel(revealAddHub: true, syncFields: false, tabs: [.hubs])
    }

    func refreshMountedHubInviteFeedback() {
        guard let root = settingsPanel?.contentView,
              let button: MenuControl = findView(in: root, id: "paste_hub_invite") else { return }
        updateHubInviteButton(button)
    }

    func updateHubInviteButton(_ button: MenuControl) {
        if hubForm.reviewingInvite {
            button.setPending("Reviewing…"); return
        }
        let title = "Join from Clipboard"
        button.clearFeedback(title: title, accessibilityLabel: title)
        button.setLeadingSymbol("doc.on.clipboard")
        button.toolTip = title
        button.isEnabled = !draftEditFenceActive
    }

    @objc func toggleJoinDefault(_ sender: NSButton) {
        hubForm.draft.generation += 1
        settingsRoot?.joinReview = .explicit(sender.state == .on)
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
        if let name = hubForm.draft.proposedName {
            let text = "Default: \(name)"
            return measureTextWidth(text, font: .systemFont(ofSize: CitoMetrics.supportingBodyText)) <= 138 ? text : "See default above"
        }
        return HubFormState.hasRemoteHost(hubForm.effectiveURL) ? "From Hub URL" : "Automatic name"
    }
}
