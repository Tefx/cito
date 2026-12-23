import AppKit

let copyMCPTitle = "Copy MCP URL"
let copiedMCPTitle = "✓ MCP URL Copied"

func makeMCPCopyControl(id: String, height: CGFloat = 24) -> MenuControl {
    let control = MenuControl(copyMCPTitle, frame: NSRect(x: 0, y: 0, width: 0, height: height), radius: 6)
    control.identifier = NSUserInterfaceItemIdentifier(id)
    control.reservedTitles = [(copyMCPTitle, nil), (copiedMCPTitle, nil)]
    return control
}

final class SettingsHubsView: NSView, NSTextFieldDelegate {
    static let minimumHeight: CGFloat = 368
    weak var companion: Companion?
    // Nil when the Hub form occupies the rows' space.
    var renderedRows: [Hub]?
    var renderedManagement: Companion.HubManagementPresentation?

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

extension Companion {
    func buildHubsTab(in scroll: NSScrollView) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = scroll.contentSize.width - 2 * inset
        let fieldWidth = cardWidth - 28
        let allowance = settingsScrollerAllowance(scroll)
        let hubsView = SettingsHubsView(frame: NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: SettingsHubsView.minimumHeight))
        hubsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.hubs.scrollId)
        hubsView.isHidden = activeSettingsTab != .hubs
        hubsView.companion = self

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
            self.hubForm = HubFormState(adding: open)
            self.settingsRoot?.joinReview = nil
            self.rebuildSettingsPanel(revealAddHub: open, syncFields: false, tabs: [.hubs])
            if let field = self.hubFormFocusTarget() { self.settingsPanel?.makeFirstResponder(field) }
        }
        addBtn.isEnabled = !draftEditFenceActive && hubForm.draft.pendingSave == nil
        hubsView.addSubview(addBtn)
        layoutBar(in: hubsView, insetLeft: inset, insetRight: inset, y: headingY, height: CitoMetrics.majorSectionGap,
                  spacing: CitoMetrics.relatedGap, flexible: connectedTitle, trailing: [pasteBtn, addBtn])

        if hubForm.isOpen {
            let parsingClipboard = hubForm.clipboardSource != nil
            let error = hubForm.error
            let isOIDC = !editingBuiltinHub && hubForm.draft.authMode == .oidc
            let oidcExpanded = isOIDC && hubForm.oidcExpanded
            let caption: NSTextField?
            if editingBuiltinHub {
                caption = nil
            } else {
                var text = "Personal Hubs connect your Macs automatically; Team Sign-In (OIDC) Hubs start private to your account (@user) until shared with Everyone."
                if let review = hubForm.join?.config.review {
                    var details = [review.rejoin ? "Saved Hub" : "New Hub", review.enabled ? "Enabled" : "Disabled"]
                    if review.has_invite_token { details.append("Includes a shared token") }
                    if isOIDC && !hubForm.draft.user.isEmpty { details.append("Handle: @\(hubForm.draft.user)") }
                    if !isOIDC && hubForm.hasOIDCDraft {
                        details += [hubForm.draft.issuer, hubForm.draft.clientId, hubForm.draft.redirectPort].filter { !$0.isEmpty }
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
                add(makeEditableField("settings_hub_user",frame:NSRect(x:14,y:44,width:fieldWidth,height:24),placeholder:"Defaults to your Mac username",value:hubForm.draft.user,accessibilityLabel:"Hub username"))
            } else {
                let nameX = cardWidth - 160
                let overrideURL = hubForm.overriddenURL
                fieldLabel(overrideURL == nil ? "Hub URL" : "Saved Hub URL",NSRect(x:14,y:211,width:nameX-22,height:13))
                let nameLabel = fieldLabel("Hub Name (Optional)", NSRect(x: nameX, y: 211, width: 146, height: 0), sizing: [.minXMargin])
                let nameNotice = NSTextField(wrappingLabelWithString: "")
                nameNotice.font = .systemFont(ofSize: CitoMetrics.supportingBodyText)
                nameNotice.textColor = CitoPalette.secondaryText
                nameNotice.identifier = NSUserInterfaceItemIdentifier("hub_default_name")
                nameNotice.frame = NSRect(x: 14, y: nameLabel.frame.maxY + CitoMetrics.inlineGap, width: fieldWidth, height: 0)
                add(nameNotice)
                form.nameNotice = nameNotice
                let urlField = makeEditableField("settings_hub_url",frame:NSRect(x:14,y:185,width:nameX-22,height:24),placeholder:"http://192.168.1.10:4291",value:hubForm.url,accessibilityLabel:overrideURL == nil ? "Hub URL" : "Saved Hub URL")
                if let overrideURL {
                    urlField.toolTip = "CITO_HUB_URL overrides the saved URL. Current URL: \(overrideURL)"
                    urlField.setAccessibilityHelp(urlField.toolTip)
                }
                add(urlField)
                let nameField = makeEditableField("settings_hub_name",frame:NSRect(x:nameX,y:185,width:146,height:24),placeholder:hubNamePlaceholder,value:hubForm.draft.name,accessibilityLabel:"Hub name")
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
                        if self.hubForm.draft.authMode != mode { self.hubForm.draft.generation += 1 }
                        if self.hubForm.isInviteDraft || self.hubForm.join != nil { self.hubForm.parseRequest = "" }
                        self.hubForm.draft.authMode = mode
                        self.rebuildSettingsPanel(revealAddHub: true, tabs: [.hubs])
                    }
                    return pill
                }
                SegmentBar.mount(in: form, frame: NSRect(x: 68, y: 150, width: cardWidth - 82 - allowance, height: 26),
                    id: "settings_hub_auth_track", segments: authPills,
                    selected: authPills.first { $0.identifier?.rawValue == "settings_hub_auth:\(hubForm.draft.authMode.rawValue)" })
                mountTrustPills(in: form, id: "settings_hub_trust", title: "Prompt Guard", x: 96, y: 118,
                                allowance: allowance, enabled: !draftEditFenceActive, selected: displayedFormTrust) { [weak self] trust in
                    guard let self else { return }
                    self.syncAddHubFieldsFromControls()
                    let url = self.hubForm.effectiveURL
                    guard !url.isEmpty else { self.refreshMountedHubTrust(); return }
                    let endpoint = self.hubForm.knownEndpoint(knownHubs: self.settings?.hubs ?? self.hubs)
                    let choice = HubFormState.TrustSelection.explicit(trust, boundURL: url, boundEndpoint: endpoint)
                    if self.hubForm.draft.trustSelection != choice { self.hubForm.draft.generation += 1 }
                    self.hubForm.draft.trustSelection = choice
                }
                if hubForm.draft.authMode == .none || hubForm.draft.authMode == .auto {
                    fieldLabel("Username (Optional)",NSRect(x:14,y:97,width:fieldWidth,height:14))
                    add(makeEditableField("settings_hub_user",frame:NSRect(x:14,y:71,width:fieldWidth,height:24),placeholder:"Defaults to your Mac username",value:hubForm.draft.user,accessibilityLabel:"Hub username"))
                } else if hubForm.draft.authMode == .token {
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
                                          placeholder: "e.g. alice", value: hubForm.draft.user, accessibilityLabel: "Hub username"), sizing: [.minXMargin])
                } else if isOIDC {
                    if oidcExpanded {
                        for control in form.subviews { control.frame.origin.y += manualFieldSpace }
                        fieldLabel("OIDC Issuer URL",NSRect(x:14,y:118,width:fieldWidth,height:14))
                        add(makeEditableField("settings_hub_issuer",frame:NSRect(x:14,y:92,width:fieldWidth,height:24),placeholder:"Auto-discovered",value:hubForm.draft.issuer,accessibilityLabel:"OIDC issuer URL"))
                        let labelFrame = NSRect(x:14,y:70,width:0,height:14)
                        let fieldFrame = NSRect(x:14,y:44,width:0,height:24)
                        let clientLabel = fieldLabel("OIDC Client ID",labelFrame,sizing:[],id:"settings_hub_client_id_label")
                        let portLabel = fieldLabel("Redirect Port",labelFrame,sizing:[],id:"settings_hub_redirect_port_label")
                        let client = makeEditableField("settings_hub_client_id",frame:fieldFrame,placeholder:"Auto-discovered",value:hubForm.draft.clientId,accessibilityLabel:"OIDC client ID")
                        let port = makeEditableField("settings_hub_redirect_port",frame:fieldFrame,placeholder:"Auto-discovered",value:hubForm.draft.redirectPort,accessibilityLabel:"OIDC redirect port")
                        add(client, sizing: []); add(port, sizing: [])
                        form.equalColumns = (left: [clientLabel, client], right: [portLabel, port])
                    } else {
                        let hasIssuer = hubForm.isEditing && !hubForm.draft.issuer.trimmedWhitespace.isEmpty
                        let issuer = hubForm.draft.issuer.replacingOccurrences(of: "^https?://", with: "", options: .regularExpression)
                        let title = hasIssuer ? "OIDC: \(issuer) · Auto-discovered" : "Sign-in settings (issuer, client ID, port) are auto-discovered from the Hub URL."
                        let summary = textLabel(title, NSRect(x: 14, y: 92, width: fieldWidth, height: 0),
                                                size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
                        summary.identifier = NSUserInterfaceItemIdentifier("hub_oidc_discovery_summary")
                        summary.maximumNumberOfLines = 1
                        summary.lineBreakMode = .byTruncatingMiddle
                        summary.toolTip = hasIssuer ? "Issuer: \(hubForm.draft.issuer)\nClient ID: \(hubForm.draft.clientId)\nRedirect port: \(hubForm.draft.redirectPort)" : title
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
                        self.hubForm.draft.oidcManualExpanded.toggle()
                        self.rebuildSettingsPanel(revealAddHub: true, tabs: [.hubs])
                    }
                    form.addSubview(manual)
                }
            }

            if hubForm.isEditing, !parsingClipboard {
                let guardTrack: SegmentBar? = findView(in: form, id: "settings_hub_trust_track")
                // Insert a separate policy section below Prompt Guard (below the
                // username on the built-in Hub, which has no route trust field).
                let y = guardTrack?.frame.minY ?? 44
                for control in form.subviews where control.frame.minY >= y { control.frame.origin.y += SettingsHubForm.managementSpace }
                // The Prompt Guard label is centered in its track and moves with it.
                form.frame.origin.y -= SettingsHubForm.managementSpace
                form.frame.size.height += SettingsHubForm.managementSpace
                mountHubManagement(in: form, y: y, allowance: allowance)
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
            else if hubForm.draft.pendingSave != nil { submitBtn.setPending(hubForm.isEditing ? "Saving…" : "Adding…") }
            submitBtn.pressed = { [weak self] in
                guard let self, !draftEditFenceActive, hubForm.draft.pendingSave == nil, !hubForm.reviewingInvite,
                      hubForm.clipboardSource == nil, !hubForm.isInviteDraft else { return }
                self.syncAddHubFieldsFromControls()
                let url = self.hubForm.effectiveURL
                let knownHubs = self.settings?.hubs ?? self.hubs
                let endpoint = self.hubForm.knownEndpoint(knownHubs: knownHubs)
                self.hubForm.resolveToken(endpoint: endpoint, commit: true)
                self.hubForm.resolveTrust(endpoint: endpoint, commit: true)
                self.refreshMountedHubTrust()
                let nameExplicit = !self.hubForm.draft.name.trimmedWhitespace.isEmpty
                let resetName = !nameExplicit && self.hubForm.isEditing && !self.editingBuiltinHub
                let name = nameExplicit
                    ? (self.hubForm.draft.name == self.hubForm.originalName ? self.hubForm.originalName : self.normalizeHubName(self.hubForm.draft.name))
                    : (self.hubForm.draft.proposedName ?? "")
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
                    if self.hubForm.draft.authMode == .token, let boundEndpoint, let endpoint, boundEndpoint != endpoint {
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
                if !self.editingBuiltinHub, case let .explicit(trust, boundURL, boundEndpoint) = self.hubForm.draft.trustSelection {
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
                    let initial = self.hubForm.initialHub
                    if let initial {
                        action["expected_profile_generation"] = initial.profileGeneration
                        if !self.editingBuiltinHub { action["expected_url"] = initial.url }
                    }
                    // Let the daemon retain or rediscover unchanged access settings by destination.
                    if self.hubForm.draft.authMode != .auto, self.hubForm.draft.authMode != self.hubForm.initialHub?.auth {
                        action["auth_mode"] = self.hubForm.draft.authMode.rawValue
                    }
                    if nameExplicit { action["name_explicit"] = true }
                    if resetName { action["reset_name"] = true }
                    if self.hubForm.isEditing { action["edit"]=true; action["original_name"]=self.hubForm.originalName; action.removeValue(forKey:"set_default") }
                    let tok = self.hubForm.token.trimmedWhitespace
                    let usr = self.hubForm.draft.user.trimmedWhitespace
                    let iss = self.hubForm.draft.issuer.trimmedWhitespace
                    let cid = self.hubForm.draft.clientId.trimmedWhitespace
                    if self.hubForm.draft.authMode == .token, !tok.isEmpty {
                        action["token"] = tok
                        action["token_url"] = tokenURL
                    }
                    func patch(_ key: String, _ value: String, previous: String?, wire: Any? = nil) {
                        guard !value.utf8.elementsEqual((previous?.trimmedWhitespace ?? "").utf8) else { return }
                        action[key] = value.isEmpty ? NSNull() : wire ?? value
                    }
                    if [.auto, .none, .token].contains(self.hubForm.draft.authMode) {
                        patch("user", usr, previous: initial?.user)
                    } else if self.hubForm.draft.authMode == .oidc {
                        patch("issuer", iss, previous: initial?.issuer)
                        patch("client_id", cid, previous: initial?.clientId)
                        let port = self.hubForm.draft.redirectPort.trimmedWhitespace
                        patch("redirect_port", port, previous: initial?.redirectPort, wire: Int(port))
                    }
                }
                if !nameExplicit { action["expected_name"] = name }
                let profile = HubFormProfile(name: name, url: url, endpoint: endpoint, auth: self.hubForm.draft.authMode,
                    user: self.hubForm.draft.user, issuer: self.hubForm.draft.issuer, clientId: self.hubForm.draft.clientId,
                    redirectPort: self.hubForm.draft.redirectPort, trust: submittedTrust)
                let pending = PendingHubSave(profile: profile, requestId: UUID().uuidString, generation: self.hubForm.draft.generation, nameExplicit: nameExplicit)
                self.hubForm.draft.pendingSave=pending; self.hubForm.error=nil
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
        let hostCard = makeSharingCard(inset: inset, cardWidth: cardWidth, allowance: allowance)
        // Keep the host identity and sharing controls after the connected inventory.
        if let projection = hostNameSettings {
            hubsView.addSubview(makeHostNameRow(frame: NSRect(x: inset, y: 0, width: cardWidth, height: 28),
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
}
