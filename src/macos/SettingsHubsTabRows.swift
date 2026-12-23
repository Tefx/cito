import AppKit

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
                    mcp_enabled: hub.mcp_enabled, mcp_url: hub.mcp_url,
                    saved_url: hub.saved_url, profile_generation: hub.profile_generation)
                row.has_saved_token = hub.has_saved_token
                row.auto_listen = hub.auto_listen
                row.action_authority = hub.action_authority
                row.can_manage_trust = readiness.can_manage_trust
                row.supports_remote_management = readiness.supports_remote_management
                row.management_policy = readiness.management_policy
                row.trusted_manager = readiness.trusted_manager
                row.active_grant_count = readiness.active_grant_count
                return row
            }
        }
        return hubs.map { hub in
            var row = Hub(name: hub.name, url: "", auth_mode: hub.auth_mode, enabled: hub.enabled,
                is_default: hub.is_default, status: hub.status, user: hub.user, error: hub.error,
                issuer: nil, client_id: nil, is_builtin: hub.is_builtin, can_login: hub.can_login,
                principal_id: hub.principal_id, sub: hub.sub, can_configure_hub: hub.can_configure_hub,
                authority_epoch: hub.authority_epoch, trust: hub.trust, endpoint: hub.endpoint, capabilities: hub.capabilities,
                saved_url: hub.saved_url, profile_generation: hub.profile_generation)
            row.has_saved_token = hub.has_saved_token
            row.auto_listen = hub.auto_listen
            row.action_authority = hub.action_authority
            row.can_manage_trust = hub.can_manage_trust
            row.supports_remote_management = hub.supports_remote_management
            row.management_policy = hub.management_policy
            row.trusted_manager = hub.trusted_manager
            row.active_grant_count = hub.active_grant_count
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
        if confirmHubSave, let pending = hubForm.draft.pendingSave, savedRequest == pending.requestId {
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
        if hubForm.draft.pendingSave == nil, let initial = hubForm.initialHub,
           let saved = value.hubs.first(where: { $0.name == initial.name })?.formProfile,
           initial.matches(url: saved.url, endpoint: saved.endpoint),
           (initial.profileGeneration == nil || initial.profileGeneration == saved.profileGeneration),
           saved != initial || !saved.url.utf8.elementsEqual(initial.url.utf8) {
            // A passive refresh also completes a payload-free receipt.
            updateHubFormProfile(saved, replacing: initial)
        }
    }

    private func updateHubFormProfile(_ saved: HubFormProfile, replacing previous: HubFormProfile) {
        // Update untouched fields without overwriting draft edits made during the save.
        if !hubForm.draft.urlEdited, hubForm.url.utf8.elementsEqual(previous.url.utf8), !previous.url.utf8.elementsEqual(saved.url.utf8) {
            hubForm.url = saved.url
            if let field = settingsFieldControls["settings_hub_url"] {
                if let editor = field.currentEditor() as? NSTextView {
                    if !editor.hasMarkedText(), editor.string.utf8.elementsEqual(previous.url.utf8) {
                        editor.string = saved.url
                        field.stringValue = saved.url
                    }
                } else { field.stringValue = saved.url }
            }
        }
        if hubForm.draft.authMode == previous.auth { hubForm.draft.authMode = saved.auth }
        if hubForm.draft.user == previous.user, previous.user != saved.user {
            hubForm.draft.user = saved.user
            updateHubField("settings_hub_user", from: previous.user, to: saved.user)
        }
        if hubForm.draft.issuer == previous.issuer, previous.issuer != saved.issuer {
            hubForm.draft.issuer = saved.issuer
            updateHubField("settings_hub_issuer", from: previous.issuer, to: saved.issuer)
        }
        if hubForm.draft.clientId == previous.clientId, previous.clientId != saved.clientId {
            hubForm.draft.clientId = saved.clientId
            updateHubField("settings_hub_client_id", from: previous.clientId, to: saved.clientId)
        }
        if hubForm.draft.redirectPort == previous.redirectPort, previous.redirectPort != saved.redirectPort {
            hubForm.draft.redirectPort = saved.redirectPort
            updateHubField("settings_hub_redirect_port", from: previous.redirectPort, to: saved.redirectPort)
        }
        hubForm.setEditProfile(saved)
    }

    func finishHubSave(_ pending: PendingHubSave, savedName: String?, saved: Hub? = nil) {
        hubForm.draft.pendingSave = nil
        if hubForm.draft.generation == pending.generation {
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
            let automaticDraft = hubForm.draft.name.trimmedWhitespace.isEmpty
            let name = automaticDraft ? (hubForm.draft.proposedName ?? "") : normalizeHubName(hubForm.draft.name)
            let endpoint = hubForm.knownEndpoint(knownHubs: settings?.hubs ?? hubs)
            let draft = hubForm.effectiveURL
            let sameEndpoint = profile.matches(url: draft, endpoint: endpoint) || pending.profile.url.utf8.elementsEqual(draft.utf8)
            let identityKnown = savedName != nil || pending.nameExplicit || hubForm.isEditing
            let sameAutomaticHub = automaticDraft && !pending.nameExplicit && sameEndpoint
            if identityKnown && (hubForm.isEditing || sameAutomaticHub || (name == profile.name && (!automaticDraft || sameEndpoint))) {
                if sameAutomaticHub {
                    // The daemon has consumed the blank-name request; retain its chosen identity.
                    hubForm.draft.name = profile.name
                    updateHubField("settings_hub_name", from: "", to: profile.name)
                }
                updateHubFormProfile(profile, replacing: pending.profile)
                if hubForm.draft.authMode == .auto { hubForm.draft.authMode = saved.flatMap { HubFormAuthMode(rawValue: $0.auth_mode) } ?? .none }
            }
        }
    }

    private func updateHubField(_ id: String, from previous: String, to value: String) {
        guard let field = settingsFieldControls[id] else { return }
        if let editor = field.currentEditor() as? NSTextView {
            guard !editor.hasMarkedText(), editor.string.utf8.elementsEqual(previous.utf8) else { return }
            editor.string = value
        }
        field.stringValue = value
    }

    func refreshMountedHubRows() -> Bool {
        guard let root = settingsPanel?.contentView,
              let scroll: NSScrollView = findView(in: root, id: SettingsTab.hubs.scrollId),
              let document = scroll.documentView as? SettingsHubsView,
              let rendered = document.renderedRows,
              let headerAction = document.subviews.first(where: { $0.identifier?.rawValue == "paste_hub_invite" }) else { return false }
        let hubs = resolvedSettingsHubs
        // Sign-in receipts change the mounted control even when the Hub DTO is unchanged.
        let management = hubs.first { $0.name == settingsRoot?.hubMenu }.map(hubManagementPresentation)
        guard hubs != rendered || management != document.renderedManagement || hubs.contains(where: { hub in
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

    func positionSharingCard(in document: NSView) {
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

    func preserveHubViewport(in scroll: NSScrollView, fitting document: NSView) {
        // Preserve the top-relative viewport when the document grows.
        let origin = scroll.contentView.bounds.origin
        let delta = fitSettingsCards(document, minimumHeight: SettingsHubsView.minimumHeight)
        if delta != 0 {
            let maxY = max(0, document.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: origin.x, y: min(maxY, max(0, origin.y + delta))))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
    }

    private func mountHubManagementDrawer(in row: NSView, hub: Hub, management: HubManagementPresentation, allowance: CGFloat) -> CGFloat {
        let name = hub.name
        let section = NSView(frame: NSRect(x: 0, y: CitoMetrics.relatedGap, width: row.bounds.width, height: 58))
        section.identifier = NSUserInterfaceItemIdentifier("hub_management:\(name)")
        section.autoresizingMask = [.width]
        row.addSubview(section)
        let edit = MenuControl("Edit Policy…", frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 7)
        edit.identifier = NSUserInterfaceItemIdentifier("edit_hub_policy:\(name)")
        edit.isEnabled = management.authority != nil && !draftEditFenceActive
        edit.pressed = { [weak self] in
            guard let self, let authority = management.authority, currentSettingsManagement(authority) != nil else { return }
            openHubSettings(hub: name, edit: true)
            guard hubForm.managementAuthority == authority, let root = settingsRoot else { return }
            let track: SegmentBar? = findView(in: root, id: "settings_hub_management_track")
            if let track {
                track.scrollToVisible(track.bounds)
                if let selected = track.selected, selected.isEnabled { settingsPanel?.makeFirstResponder(selected) }
            }
        }
        let revoke = MenuControl("Revoke All…", frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 7)
        revoke.identifier = NSUserInterfaceItemIdentifier("revoke_hub_grants:\(name)")
        revoke.style = .destructiveHover
        revoke.isEnabled = management.authority != nil && !management.grantsPending && !management.policyPending && management.grants?.isEmpty == false
        revoke.pressed = { [weak self, weak revoke] in
            guard let self, let revoke, let authority = management.authority, let grants = management.grants else { return }
            confirmHubGrantRevocation(authority, grants: grants, from: revoke)
        }
        let policyText = management.policy?.settingsTitle ?? (management.policyPending || management.grantsPending ? "Loading…" : "Unavailable")
        let grantCount = hub.activeManagers ?? management.grants.map { String($0.count) } ?? (management.grantsPending ? "Loading…" : "Unavailable")
        let policy = textLabel("Agent Management: \(policyText)", .zero, size: CitoMetrics.supportingText, weight: .semibold)
        let grants = textLabel("Active Trusted Managers: \(grantCount)", .zero, size: CitoMetrics.supportingText)
        policy.identifier = NSUserInterfaceItemIdentifier("hub_management_policy:\(name)")
        grants.identifier = NSUserInterfaceItemIdentifier("hub_grant_count:\(name)")
        for view in [policy, grants, edit, revoke] as [NSView] { section.addSubview(view) }
        // The labels flex with the drawer. Reserve the narrowest width only for measuring wrapped text.
        layoutBar(in: section, insetRight: 14, y: 31, height: 22, flexible: policy, trailing: [edit])
        layoutBar(in: section, insetRight: 14, y: 5, height: 22, flexible: grants, trailing: [revoke])
        if let reason = management.unavailable {
            let help = textLabel(reason, NSRect(x: 14, y: 0, width: row.bounds.width - 28, height: 0),
                                 size: CitoMetrics.supportingText, color: CitoPalette.secondaryText)
            help.identifier = NSUserInterfaceItemIdentifier("hub_management_unavailable:\(name)")
            help.maximumNumberOfLines = 0
            help.lineBreakMode = .byWordWrapping
            help.autoresizingMask = [.width]
            help.frame.size.height = help.measuredHeight(forWidth: help.bounds.width - allowance)
            let space = help.frame.height + CitoMetrics.inlineGap
            for view in section.subviews { view.frame.origin.y += space }
            section.frame.size.height += space
            section.addSubview(help)
            for control in [edit, revoke] { control.toolTip = reason; control.setAccessibilityHelp(reason) }
        }
        return section.frame.maxY
    }

    func mountHubRows(_ hubs: [Hub], in document: SettingsHubsView, below headerAction: NSView, allowance: CGFloat,
                              before sharingCard: NSView? = nil) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = document.bounds.width - 2 * inset
        document.renderedManagement = nil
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
                    else { action["expected_profile_generation"] = hub.profile_generation }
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
                if !menuOpen, let authority = hubManagementPresentation(hub).authority,
                   let current = currentSettingsManagement(authority), !current.policyPending, !current.grantsPending {
                    requestSessionGrants(authority: authority)
                }
                repaintHubOptions(focus: "hub_options:\(name)")
            }
            overflow.setAccessibilityLabel(menuOpen ? "Close options for \(name)" : "More options for \(name)")
            overflow.toolTip = overflow.accessibilityLabel()
            var primary: [NSView] = []
            let recovery = hub.authenticationAction ?? readiness.recovery
            if let recovery, recovery != .hubSettings, !(menuOpen && recovery == .editHub) {
                let id = recovery.hubAction == nil ? "recover_hub" : "login_hub"
                let button = makeHubRecoveryControl(hub: name, recovery: recovery, id: "\(id):\(name)", frame: actionFrame,
                    paddingX: 7, from: .settings, displayedHub: hub) { [weak self] in
                    self?.resolvedSettingsHubs.contains { $0.name == name && $0.profile_generation == hub.profile_generation &&
                        ($0.authenticationAction ?? $0.readiness.recovery) == recovery } == true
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
                var management = hubManagementPresentation(hub)
                if settingsVisible, activeSettingsTab == .hubs, let authority = management.authority,
                   management.grants == nil, !management.grantsPending, !management.policyPending,
                   hubManagement[name]?.latestReceipt?.operation != .sessionGrants {
                    requestSessionGrants(authority: authority)
                    management = hubManagementPresentation(hub)
                }
                document.renderedManagement = management
                detailHeight = mountHubManagementDrawer(in: row, hub: hub, management: management, allowance: allowance)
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
                                    action["expected_profile_generation"] = hub.profile_generation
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
}
