import AppKit

enum ManagementOperation: String, CaseIterable {
    case control, approvalDecide = "approval_decide", managementPolicy = "management_policy", sessionGrants = "session_grants"
}

enum ControlBindingExpectation {
    case absent, bound(LocalBinding)

    var wireValue: Any {
        switch self {
        case .absent: return NSNull()
        case .bound(let binding): return binding.wireValue
        }
    }
}

extension Companion {
    func managementHub(_ hub: String) -> Hub? {
        guard settings?.hubs.first(where: { $0.name == hub })?.enabled != false,
              let row = hubs.first(where: { $0.name == hub }) ?? controlHub(hub), row.enabled else { return nil }
        return row
    }

    func isManagementPending(_ operation: ManagementOperation, authority: ChannelAuthority,
                             subject: ManagementSubject? = nil) -> Bool {
        pendingControls.values.contains {
            $0.op == operation.rawValue && $0.expectedAuthority == authority && $0.submitted.managementSubject == subject
        }
    }

    /// The caller supplies the authority and binding displayed at action ingress.
    /// Only Set Auto-Listen accepts a policy CAS revision on the current wire.
    @discardableResult
    func emitControl(_ command: ControlCommand, authority: ChannelAuthority,
                     expectedBinding: ControlBindingExpectation? = nil, expectedRevision: Int64? = nil,
                     idempotencyKey: String? = nil, requestID: String = UUID().uuidString,
                     from surface: ActionSurface) -> String? {
        if case .attachment(_, let host, _) = command, host?.isEmpty != false { return nil }
        if let expectedRevision {
            guard case .device(_, .setAutoListen) = command, expectedRevision >= 0 else { return nil }
        }
        guard let data = try? JSONEncoder().encode(command),
              let wire = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return nil }
        var fields: [String: Any] = ["command": wire]
        fields["expected_binding"] = expectedBinding?.wireValue
        fields["expected_revision"] = expectedRevision
        fields["idempotency_key"] = idempotencyKey
        return emitManagement(.control, fields: fields, authority: authority, requestID: requestID, from: surface)
    }

    @discardableResult
    func decideApproval(_ approval: ManagementApproval, decision: ApprovalDecision,
                        from surface: ActionSurface) -> String? {
        guard pendingApprovals.contains(approval), approval.settlement.expiresAt > Date() else { return nil }
        guard let request = emitManagement(.approvalDecide,
            fields: ["approval_id": approval.settlement.approval_id, "decision": decision.rawValue],
            authority: approval.hub_authority, from: surface) else { return nil }
        approvalProjection.beginSubmit(approval)
        return request
    }

    @discardableResult
    func requestManagementPolicy(authority: ChannelAuthority, policy: ManagementPolicy? = nil,
                                 from surface: ActionSurface = .settings) -> String? {
        var fields: [String: Any] = [:]
        fields["policy"] = policy?.rawValue
        return emitManagement(.managementPolicy, fields: fields, authority: authority, from: surface)
    }

    @discardableResult
    func requestSessionGrants(authority: ChannelAuthority, revokeGrantID: String? = nil,
                              from surface: ActionSurface = .settings) -> String? {
        var fields: [String: Any] = [:]
        fields["revoke_grant_id"] = revokeGrantID
        return emitManagement(.sessionGrants, fields: fields, authority: authority, from: surface)
    }

    private func emitManagement(_ operation: ManagementOperation, fields: [String: Any], authority: ChannelAuthority,
                                requestID: String = UUID().uuidString, from surface: ActionSurface) -> String? {
        guard !requestID.isEmpty, !awaitsReceipt(requestID), let hub = authority.hub, authority.instance != nil,
              let row = managementHub(hub), row.action_authority == authority,
              operation == .control || row.can_manage_trust == true else { return nil }
        var action = fields
        action["op"] = operation.rawValue
        action["hub"] = hub
        action["request_id"] = requestID
        action["expected_authority"] = authority.wireValue
        emit(action, from: surface)
        return pendingControls[requestID] == nil ? nil : requestID
    }
}

extension Companion {
    func changedHubAuthorities(from old: [Hub], to new: [Hub], live: Bool = false) -> Set<String> {
        Set(old.compactMap { hub in
            guard let replacement = new.first(where: { $0.name == hub.name }) else { return hub.name }
            if hub.enabled && !replacement.enabled { return hub.name }
            if live && hub.action_authority == nil && replacement.action_authority == nil &&
               hub.authority_epoch == replacement.authority_epoch && (hub.url.isEmpty || replacement.url.isEmpty) {
                // Legacy live summaries don't identify the endpoint. Configured
                // Settings rows still fence edits; readiness alone cannot do so.
                return nil
            }
            return hub.sharesChannelAuthority(with: replacement) ? nil : hub.name
        })
    }

    func hubEditConflict(_ initial: HubFormProfile, replacement: Hub?) -> String? {
        guard let current = replacement?.formProfile else { return nil }
        if !initial.matches(url: current.url, endpoint: current.endpoint) {
            return "Hub URL changed while editing. Cancel and reopen the Hub to review its new address."
        }
        if let generation = initial.profileGeneration, generation != current.profileGeneration {
            return "Hub settings changed while editing. Cancel and reopen the Hub to review the changes."
        }
        return nil
    }

    func invalidateManagementAuthority(_ hub: String) {
        approvalProjection.invalidate(hub: hub)
        hubManagement.removeValue(forKey: hub)
        for (request, pending) in pendingControls where pending.hub == hub && ManagementOperation(rawValue: pending.op) != nil {
            pendingControls.removeValue(forKey: request)
            receiptTimers.removeValue(forKey: request)?.invalidate()
        }
    }

    func invalidateHubAuthority(_ hub: String, replacement: Hub?) {
        let obsolete = pendingControls.filter { _, pending in
            pending.hub == hub && !permitsSignInTransition(pending, to: replacement)
        }
        for (request, pending) in obsolete {
            pendingControls.removeValue(forKey: request)
            receiptTimers.removeValue(forKey: request)?.invalidate()
            if listenAndCompose?.request == request { listenAndCompose = nil }
            if hubForm.draft.pendingSave?.requestId == request { hubForm.draft.pendingSave = nil }
            if pending.op == "listen_session" { updateDirectoryActionAvailability() }
        }
        banners.removeControls { $0.owner?.control?.hub == hub }
        if let initial = hubForm.initialHub, initial.name == hub, hubForm.draft.pendingSave == nil {
            // Never let AppKit commit an old account's secure field on teardown.
            let token = settingsFieldControls["settings_hub_token"]
            if let editor = token?.currentEditor() as? NSTextView {
                editor.unmarkText()
                editor.string = ""
                editor.undoManager?.removeAllActions()
                settingsPanel?.makeFirstResponder(nil)
            }
            token?.stringValue = ""
            hubForm.token = ""
            hubForm.error = hubEditConflict(initial, replacement: replacement).map { .init($0) }
        }
        if let join = hubForm.join, join.config.review?.rejoin == true,
           join.config.name == hub {
            hubForm.invalidateJoinReview()
            if !hubForm.isInviteDraft { hubForm.parseRequest = "" }
            hubForm.error = .init("Hub account changed. Review the invite again before joining.")
        }
        if let request = composerAttempts.invalidate(hub: hub) {
            receiptTimers.removeValue(forKey: request)?.invalidate()
            updateComposerPendingPresentation()
        }
        invalidateMenuAuthority(hub)
        invalidateDirectoryAuthority(hub)
        fleet.removeAll { $0.hub == hub }
        invalidateManagementAuthority(hub)
        for target in feedback.deadlines(for: .menuCopy).keys {
            feedback.expire(.init(.menuCopy, target, authority: hub))
        }
        if banners.menuBanner?.owner?.hub == hub || banners.menuBanner?.owner?.scope.hub == hub { banners.menuBanner = nil }
        if case .settings(.channels, _) = banners.settingsBanner?.owner?.scope,
           banners.settingsBanner?.owner?.hub == hub || banners.settingsBanner?.owner?.scope.hub == hub { banners.settingsBanner = nil }
        if settingsChannels.subscribedHub == hub { endChannelSettingsSubscription() }
        for channel in settingsChannels.inventory.removeValue(forKey: hub) ?? [] {
            feedback.expire(channelSaveFeedbackKey(channelEditorKey(hub: hub, channel: channel.id), scope: "hub"))
        }
        if let mounted = mountedChannelsSettings, mounted.hub == hub, let scroll = mounted.enclosingScrollView {
            channelsAuthorityInvalidated = true
            if activeSettingsTab == .channels {
                let editor = settingsPanel?.firstResponder as? NSTextView
                if let editor, let field = editor.delegate as? NSTextField, field.isDescendant(of: mounted) {
                    editor.unmarkText()
                    editor.string = ""
                    editor.undoManager?.removeAllActions()
                }
                settingsPanel?.makeFirstResponder(nil)
            }
            let top = max(0, mounted.frame.height - scroll.contentSize.height)
            scroll.contentView.scroll(to: NSPoint(x: 0, y: top))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
        for key in settingsChannels.editors.keys.filter({ $0.hasPrefix(hub + "|") }) {
            settingsChannels.editors.removeValue(forKey: key)
            feedback.expire(.init(.channelPair, key))
            feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
        }
        settingsChannels.errors.removeValue(forKey: hub)
        settingsChannels.inventoryStatus.removeValue(forKey: hub)
        settingsScrollOffsets.removeValue(forKey: "\(SettingsTab.channels.scrollId):\(hub)")
    }

    static let channelResetOps = ["channel_cancel_pair", "channel_unpair", "disconnect_human_channel"]
    static let channelSaveOps = ["channel_save", "save_hub_service"]
    static let channelControlOps = channelResetOps + channelSaveOps + ["channel_pair", "channel_test", "channel_toggle"]
    private static let hubBoundOps: Set<String> = ["listen_session", "unlisten_session", "unlisten_all", "set_auto_listen", "set_listen_mode", "set_human_device", "human_inbox_update", "set_scope"]
    static let hubOrderOps = ["setup_reorder_hub", "setup_set_default_hub"]
    static let hubSignInActions = ["login", "sign_in", "switch_account"]
    static let sessionControlOps = ["listen_session", "unlisten_session", "rename_session", "set_scope", "set_listen_mode"]
    static let updateOps = ["check_for_updates", "install_update"]
    static let trackedOps = channelControlOps + hubOrderOps + updateOps + ManagementOperation.allCases.map(\.rawValue) + ["set_host_hub", "set_human_device", "human_inbox_update", "unlisten_all", "setup_apply", "setup_remove_app", "setup_remove_hub", "set_scope", "set_auto_listen", "unlisten_session", "set_listen_mode", "rename_session", "hub_action", "setup_toggle_hub", "set_launch_at_login", "setup_disconnect_all", "listen_session", "setup_save_hub", "paste_hub_invite", "set_global_shortcut"]

    func awaitsReceipt(_ request: String) -> Bool {
        if case .pending(let owner, _) = hostNameEditor.settlement, owner.requestID == request { return true }
        if case .pending(_, let pendingRequest) = activityBody, pendingRequest == request { return true }
        if pendingActivityMutations[request] != nil { return true }
        return directoryQueryState.attempt.isPending(request) || pendingControls[request] != nil || pendingComposer?.requestId == request ||
            latestDirectoryActionRequestId == request || pendingMessageCopy?.requestId == request ||
            hubForm.draft.pendingSave?.requestId == request || hostPort.submission?.requestId == request ||
            hubForm.parseRequest == request || settingsChannels.subscription?.request == request
    }

    func scheduleReceiptExpiry(request: String, operation: String) {
        receiptTimers.removeValue(forKey: request)?.invalidate()
        let deadline = Date().addingTimeInterval(receiptTimeout)
        let timer = Timer(fire: deadline, interval: 0, repeats: false) { [weak self] _ in
            guard let self else { return }
            self.receiptTimers.removeValue(forKey: request)
            guard self.awaitsReceipt(request) else { return }
            if operation == "send_signal", self.advanceComposer(.timeout(request: request, deadline: deadline)) { return }
            let message = "No confirmation was received. Refresh before retrying."
            if self.pendingActivityMutations[request] != nil {
                _ = self.settleDirectoryAction(request: request, operation: operation, outcome: .timedOut, message: message)
                return
            }
            var frame = ReceiptEnvelope(op: "error", request_id: request, source_op: operation, error: message)
            if operation == "open_settings" { frame.hub = self.settingsChannels.subscribedHub }
            self.receive(frame) { nil }
        }
        receiptTimers[request] = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }
    func isPending(_ op: String, hub: String = "", target: String = "") -> Bool {
        pendingControls.values.contains { $0.op == op && $0.hub == hub && $0.target.utf8.elementsEqual(target.utf8) }
    }
    func hubSignInPending(_ hub: String) -> Bool {
        pendingControls.values.contains { $0.hub == hub && $0.bannerOwner.control?.object == .signIn }
    }

    func controlHub(_ name: String) -> Hub? {
        settings?.hubs.first { $0.name == name } ?? hubs.first { $0.name == name }
    }

    private func permitsSignInTransition(_ pending: PendingControl, to replacement: Hub?) -> Bool {
        guard pending.bannerOwner.control?.object == .signIn, let replacement, replacement.enabled,
              let from = pending.bannerOwner.control?.authority else { return false }
        let to = ControlAuthority(replacement)
        guard to.endpoint == from.endpoint || to.endpoint.isEmpty || from.endpoint.isEmpty,
              to.authMode == from.authMode else { return false }
        if to.principal == nil { return from.principal == nil }
        return from.principal == nil || to.principal == from.principal || pending.submitted.action == "switch_account"
    }

    func controlTarget(_ op: String, hub: String, target: String, submitted: ReceiptTarget) -> ControlTarget {
        let object: ControlTarget.Object
        if let channel = submitted.channel_id { object = .channel(channel) }
        else if op == "hub_action", let action = submitted.action {
            object = Self.hubSignInActions.contains(action) ? .signIn : (action == "reconnect" ? .reconnect : .action(action))
        } else if let harness = submitted.harness, let session = submitted.session_id {
            object = .session(harness: harness, id: Data(session.utf8))
        } else if let listener = submitted.listener_id { object = .listener(listener) }
        else { object = target.isEmpty ? .hub : .action(target) }
        return .init(hub: hub, authority: controlHub(hub).map(ControlAuthority.init), op: op, object: object)
    }

    // Only the displayed control owns its stamps. Never rebind to a newer projection.
    private func canSubmitControl(_ action: [String: Any], operation: String, surface: ActionSurface) -> Bool {
        let channel = Self.channelControlOps.contains(operation)
        guard channel || Self.hubBoundOps.contains(operation) else { return true }
        guard let hub = action["hub"] as? String ?? (channel ? effectiveChannelHub : nil), !hub.isEmpty else { return true }
        if channel, let id = action["channel_id"] as? String,
           let row = settingsChannels.inventory[hub]?.first(where: { $0.id == id }) {
            if operation == "channel_save", action["scope"] as? String == "user",
               let label = action["display_label"] as? String, let service = action["expected_service_identity"] as? String,
               (row.channel_binding_revision != nil || action["expected_reuse_source"] != nil) {
                guard let reuse = row.reusable_binding, let source = reuse.source_authority,
                      label == reuse.display_label, service == row.service_identity,
                      action["values"] as? [String: String] == reuse.values,
                      channelHubReadiness(reuse.source_hub) == .connected,
                      hubs.first(where: { $0.name == reuse.source_hub })?.action_authority.map({ $0 == source }) != false else {
                    showStandaloneBanner("The suggested channel binding changed. Review the current channel before linking.", surface: surface, op: operation, hub: hub)
                    rebuildSettingsPanel(tabs: [.channels])
                    return false
                }
            }
        } else if operation == "set_human_device" {
            // Attach and detach require an explicit displayed binding, including
            // a JSON null when no record exists. Do not infer it from Inbox state.
            return action["expected_authority"] != nil && action["expected_binding"] != nil
        }
        return true
    }

    func emit(_ action: [String: Any], userInitiated: Bool = true, appCheck: Bool = false, from origin: ActionSurface? = nil,
              activityMutation: ActivityMutationTarget? = nil) {
        guard quitState == .running else { return }
        let operation = action["op"] as? String ?? ""
        if operation == "quit" { NSApp.terminate(nil); return }
        if operation == "hub_action", let hub = action["hub"] as? String,
           let intent = action["action"] as? String, Self.hubSignInActions.contains(intent), hubSignInPending(hub) { return }
        let surface = origin ?? actionSurface(for: operation)
        if userInitiated && surface == .menu && banners.menuBanner?.owner?.op == "" &&
            !["query_directory", "refresh_available", "close_settings", "close_directory"].contains(operation) {
            banners.menuBanner = nil; rebuild(preservingEditor: true)
        }
        var outgoing = action
        guard canSubmitControl(action, operation: operation, surface: surface) else { return }
        // Titles are display projections. Only rename_session authors a title.
        if operation == "listen_session" { outgoing.removeValue(forKey: "title") }
        let isParsePreview = operation == "paste_hub_invite" && (action["parse_only"] as? Bool == true)
        let tracked = Self.trackedOps
        if tracked.contains(operation) || directoryActionOps.contains(operation) || operation == "open_settings" {
            outgoing["request_id"] = (action["request_id"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? UUID().uuidString
        }
        let data = JSONSerialization.isValidJSONObject(outgoing)
            ? try? JSONSerialization.data(withJSONObject: outgoing, options: [.sortedKeys]) : nil
        guard let data, data.count <= 1_048_576 else {
            let message = data == nil ? "This action could not be prepared. Refresh and try again."
                : "This action is too large to send. Shorten the input and try again."
            if Self.directoryQueryOps.contains(operation), let request = outgoing["request_id"] as? String,
               request == directoryQueryState.owner?.requestID {
                directoryQueryState.attempt.start(request, in: workspaceNavigation)
                _ = directoryQueryState.attempt.fail(request, retryable: false)
                _ = settleDirectoryQueryFailure(message, request: request)
                return
            } else if activityMutation != nil {
                showDirectoryActionError(message)
                loadVisibleActivityBody()
            } else if operation == "setup_save_hub" { hubForm.failSave(message) }
            else if operation == "set_host_hub", hostPort.pending, action["request_id"] as? String == hostPort.submission?.requestId {
                hostPort.submission = nil; hostPort.error = .init(message)
            }
            else if operation == "set_host_name", let request = action["request_id"] as? String {
                settleHostName(.init(op: "error", request_id: request, source_op: operation, error: message))
            }
            else if operation == "paste_hub_invite" {
                if isParsePreview {
                    hubForm.parseRequest = ""
                    clearRejectedHubInviteFromURL()
                    hubForm.error = .init(message)
                } else {
                    let owner = bannerOwner(surface: surface, op: operation)
                    updateActionBanner(message, owner: owner)
                }
            }
            else if operation == "send_signal", let request = outgoing["request_id"] as? String {
                rejectUnsentComposer(request, message: message)
                return
            }
            else if surface == .settings { settingsBannerError = message }
            else { menuBannerError = message }
            rebuild(preservingEditor: true); if settingsPanel != nil { rebuildSettingsPanel(preservingEditor: true) }
            return
        }
        if operation == "send_signal", let submission = pendingComposer, let request = submission.requestId,
           request == outgoing["request_id"] as? String, !composerAttempts.admit(submission, now: composerNow()) {
            rejectUnsentComposer(request, message: "Too many unresolved sends. Wait for confirmations or check Activity before sending again.")
            return
        }
        if tracked.contains(operation) && !isParsePreview, let request = outgoing["request_id"] as? String {
            let channel = outgoing["channel_id"] as? String
            let formHub = operation == "setup_save_hub" ? (outgoing["original_name"] ?? outgoing["name"]) as? String : nil
            let hub = outgoing["hub"] as? String ?? formHub ?? (channel == nil ? "" : effectiveChannelHub)
            let session = (outgoing["session_id"] as? String).map { "\(outgoing["harness"] as? String ?? ""):\($0)" }
            let hostTarget = action["trust"] != nil ? "trust" : action["auth_mode"] != nil ? "access"
                : request == hostPort.submission?.requestId ? "port" : "sharing"
            let inboxTarget = action["paused"] != nil ? "paused" : (action["ack_on_delivery"] != nil ? "ack_on_delivery" : "scope")
            let localTarget = operation == "set_host_hub" ? hostTarget : (operation == "human_inbox_update" ? inboxTarget : "")
            let target = channel ?? session ?? outgoing["harness"] as? String ?? localTarget
            let bannerTarget = outgoing["listener_id"] as? String ?? outgoing["action"] as? String ?? target
            let inlineTarget: InlineTarget = operation == "set_host_hub" && hostTarget == "port" ? .hostPort
                : operation == "setup_save_hub" ? .hubForm : .banner
            var submitted = ReceiptTarget(action: outgoing)
            if !hub.isEmpty { submitted.hub = hub }
            let objectSpelling = operation == "setup_save_hub" && hub.isEmpty ? hubForm.effectiveURL : bannerTarget
            let targetIdentity = controlTarget(operation, hub: hub, target: objectSpelling, submitted: submitted)
            let management = ManagementOperation(rawValue: operation)
            guard !pendingControls.values.contains(where: { pending in
                if management != nil {
                    return pending.op == operation && pending.hub == hub &&
                        pending.submitted.managementSubject == submitted.managementSubject
                }
                return pending.bannerOwner.control == targetIdentity ||
                    (targetIdentity.object == .signIn && pending.hub == hub && pending.bannerOwner.control?.object == .signIn)
            }) else {
                if hubForm.draft.pendingSave?.requestId == request {
                    hubForm.draft.pendingSave = nil
                    hubForm.error = .init("A save for this Hub is already pending.")
                    refreshMountedHubFormFeedback()
                }
                return
            }
            var owner = bannerOwner(surface: surface, op: operation, hub: hub, target: bannerTarget,
                                    requestID: request, inlineTarget: inlineTarget)
            owner.control = targetIdentity
            if Self.updateOps.contains(operation) { banners.updateFailure = nil; failedUpdateStage = nil }
            else { clearBannerForRetry(owner) }
            let editor = channel.map { channelEditorKey(hub: hub, channel: $0) }
            var pending = PendingControl(op: operation, hub: hub, target: target, appCheck: appCheck, bannerOwner: owner,
                                         channelEditor: editor, submitted: submitted)
            if let authority = outgoing["expected_authority"],
               let data = try? JSONSerialization.data(withJSONObject: authority) {
                pending.expectedAuthority = try? JSONDecoder().decode(ChannelAuthority.self, from: data)
            }
            pending.purgesData = operation == "setup_disconnect_all" && action["purge_data"] as? Bool == true
            if let key = editor {
                if operation == "channel_pair" {
                    var pairing = settingsChannels.editors[key]?.pairing ?? .init(origin: .requested(request))
                    pairing.origin = .requested(request)
                    settingsChannels.editors[key, default: ChannelUiState()].pairing = pairing
                }
                if operation == "channel_test" { settingsChannels.editors[key, default: ChannelUiState()].beginTest() }
                if Self.channelSaveOps.contains(operation), let values = outgoing["values"] as? [String: Any] {
                    let scope = outgoing["scope"] as? String ?? (operation == "save_hub_service" ? "hub" : "user")
                    let submitted = values.compactMapValues { value in
                        (value as? String) ?? (value as? Bool).map(String.init)
                    }
                    let mode = (outgoing["inbound_mode"] as? String).flatMap(ChannelDeliveryMode.init(rawValue:))
                    pending.channelSave = .init(scope: scope, values: submitted, deliveryMode: mode)
                }
                if Self.channelResetOps.contains(operation) {
                    let resetHub = outgoing["reset_hub"] as? Bool == true
                    let resetUser = outgoing["reset_user"] as? Bool == true
                    var submitted = settingsChannels.editors[key] ?? ChannelUiState()
                    submitted.testEvidence = nil
                    pending.channelReset = (hub: resetHub, user: resetUser, submitted: submitted)
                }
            }
            pendingControls[request] = pending
            if directoryVisible, activeDirectoryMode == .directory, operation == "hub_action",
               Self.hubSignInActions.contains(bannerTarget) {
                updateDirectoryEmptyState()
            }
        }
        if directoryActionOps.contains(operation), let request = outgoing["request_id"] as? String {
            if let activityMutation { pendingActivityMutations[request] = .init(target: activityMutation) }
            directoryActionOwner = bannerOwner(surface: .directory, op: operation, hub: action["hub"] as? String ?? directoryHub,
                                               requestID: request, inlineTarget: .directoryAction)
            clearDirectoryActionError()
        }
        if Self.channelControlOps.contains(operation), let id = outgoing["channel_id"] as? String {
            let key = channelEditorKey(hub: outgoing["hub"] as? String ?? effectiveChannelHub, channel: id)
            var removedTestResult = false
            if operation != "channel_test" {
                removedTestResult = settingsChannels.editors[key]?.testEvidence != nil
                settingsChannels.editors[key, default: ChannelUiState()].testEvidence = nil
            }
            let saveControl = operation == "channel_save" ? "save_channel" : "save_hub_service"
            if !removedTestResult && Self.channelSaveOps.contains(operation),
               outgoing["inbound_mode"] == nil, outgoing["display_label"] == nil,
               let root = mountedChannelsSettings, root.hub == (outgoing["hub"] as? String ?? effectiveChannelHub),
               let save: MenuControl = findView(in:root,id:"\(saveControl):\(id)") {
                // Pending feedback changes no fields; retain the editor's undo stack.
                save.setPending("Saving…")
            } else if settingsPanel != nil, hubMatchesMountedChannels(outgoing) { rebuildSettingsPanel(tabs: [.channels]) }
        }
        if (Self.hubOrderOps + ["set_host_hub", "hub_action", "setup_toggle_hub", "setup_remove_hub", "set_human_device", "human_inbox_update", "unlisten_all", "setup_apply", "setup_remove_app", "setup_disconnect_all"] + Self.sessionControlOps).contains(operation) {
            rebuild(preservingEditor: true)
            if settingsPanel != nil, let tab = SettingsTab.affected(by: operation),
               tab != .channels || hubMatchesMountedChannels(outgoing) {
                let tabs: Set<SettingsTab> = operation == "hub_action" && activeSettingsTab == .channels ? [tab, .channels] : [tab]
                rebuildSettingsPanel(preservingEditor: true, tabs: tabs)
            }
        }
        if Self.updateOps.contains(operation) {
            rebuild(preservingEditor: true)
            mountedUpdates?.refresh()
        }
        if operation == "open_settings", let hub = outgoing["hub"] as? String, let request = outgoing["request_id"] as? String {
            let previousError = settingsChannels.subscribedHub == hub ? settingsChannels.subscription?.error : nil
            endChannelSettingsSubscription()
            if banners.settingsBanner?.owner?.op == operation { banners.settingsBanner = nil }
            settingsChannels.subscription = .init(hub: hub, phase: .waiting(request, previousError: previousError))
            scheduleReceiptExpiry(request: request, operation: operation)
        }
        if let request = outgoing["request_id"] as? String, Self.directoryQueryOps.contains(operation) {
            directoryQueryState.attempt.start(request, in: workspaceNavigation)
            scheduleReceiptExpiry(request: request, operation: operation)
        }
        if let request = outgoing["request_id"] as? String,
           (tracked.contains(operation) && !isParsePreview) || directoryActionOps.contains(operation) || ["send_signal", "set_host_name", "paste_hub_invite"].contains(operation) {
            scheduleReceiptExpiry(request: request, operation: operation)
        }
        let directoryRequest = (Self.directoryQueryOps.contains(operation) || directoryActionOps.contains(operation) ||
            ManagementOperation(rawValue: operation) != nil)
            ? outgoing["request_id"] as? String : nil
        writeFrame(data + Data([10]), directoryRequest: directoryRequest)
    }
}
