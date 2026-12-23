import AppKit

extension Companion {
    func settingsFrameHub(_ frame: Frame, pending: PendingControl?) -> String? {
        frame.hub ?? pending.map(\.hub) ?? (frame.op == "state" ? frame.settings?.hubs.first(where: { $0.is_default })?.name ?? frame.hubs?.first(where: { $0.is_default == true })?.name ?? frame.hubs?.first?.name : nil)
    }

    func channelSaveProjection(_ frame: Frame, for pending: PendingControl) -> PendingControl? {
        guard frame.op == "settings" || (frame.op == "state" && frame.hubs != nil && frame.listeners != nil),
              frame.ok != false, let value = frame.settings, value.channel_inventory_status == .current,
              settingsHub(value, hub: settingsFrameHub(frame, pending: pending)) == pending.hub,
              channelEditorKey(hub: pending.hub, principal: channelPrincipal(for: pending.hub, in: value), channel: pending.target) == pending.channelEditor,
              value.channels?.contains(where: { $0.id == pending.target }) == true else { return nil }
        return pending
    }

    func channelInventoryChanged(_ value: SettingsPayload, hub: String?) -> Bool {
        let target = settingsHub(value, hub: hub)
        guard let status = value.channel_inventory_status else { return false }
        if status == .current, let root = settingsRoot, !root.committedChannelSaves.isEmpty,
           value.channels?.contains(where: { root.committedChannelSaves[channelEditorKey(hub: target, channel: $0.id)] != nil }) == true {
            return true
        }
        return settingsChannels.inventoryStatus[target] != status ||
            settingsChannels.errors[target] != value.inventoryFailure ||
            (value.channels.map { settingsChannels.inventory[target] != $0 } ?? false)
    }

    func takeControlReceipt(_ frame: ReceiptEnvelope, projection: Frame?) -> PendingControl? {
        // A usable pair code supplies instructions; settings carries the final receipt.
        guard frame.op != "pair_code" || frame.authority_changed == true || projection == nil,
              let request = frame.request_id, let pending = pendingControls[request] else { return nil }
        let operation = frame.operation ?? ""
        // Local profile removal cannot return a live receipt authority. Only a
        // committed state for the exact target that proves its absence settles it.
        let removedProfile = pending.op == "setup_remove_hub" && operation == pending.op &&
            frame.op == "state" && frame.ok == true && frame.committed == true &&
            frame.authority_changed != true && frame.receipt_authority == nil && frame.target?.hub == pending.hub &&
            projection?.settings.map { !$0.hubs.contains { $0.name == pending.hub } } == true
        guard removedProfile || controlReceiptMatches(frame, pending) else { return nil }
        let isChannel = Self.channelControlOps.contains(pending.op)
        if pending.op == "hub_action" {
            // A full state receipt's Hub is the default, not the action target.
            // Only the correlated terminal receipt (or its timeout) retires the action.
            guard frame.failed || frame.ok == true || frame.committed == true else { return nil }
        }
        if isChannel {
            let impliedOp = frame.op == "pair_code" ? "channel_pair" : frame.op == "channel_test_result" ? "channel_test" : ""
            let observedOp = operation.isEmpty ? impliedOp : operation
            guard frame.target?.hub != nil || frame.hub == nil || frame.hub == pending.hub,
                  frame.channel_id == nil || frame.channel_id == pending.target,
                  frame.channel == nil || frame.channel == pending.target,
                  observedOp == pending.op || (observedOp.isEmpty && (frame.op == "settings" || frame.failed)) else { return nil }
        } else {
            guard frame.op != "channel_test_result", frame.op != "pair_code",
                  operation == pending.op || (operation.isEmpty && frame.failed) ||
                  (frame.op == "settings" && operation.isEmpty && request == hostPort.submission?.requestId) else { return nil }
        }
        return pendingControls.removeValue(forKey: request)
    }

    func controlReceiptMatches(_ frame: ReceiptEnvelope, _ pending: PendingControl) -> Bool {
        if let operation = frame.operation, operation != pending.op { return false }
        var submitted = pending.submitted
        // Hub saves can resolve a new canonical profile name at commit.
        if pending.op == "setup_save_hub" { submitted.hub = nil }
        if frame.target?.agrees(with: submitted) == false { return false }
        if ManagementOperation(rawValue: pending.op) != nil, !frame.failed {
            guard let target = frame.target, target.hub == pending.hub,
                  target.managementSubject == submitted.managementSubject, target.action == submitted.action else { return false }
        }
        guard let target = pending.bannerOwner.control else { return true }
        let authority = frame.authority_changed == true ? frame.origin_authority : frame.receipt_authority
        if pending.op == "set_human_device", !frame.failed, frame.target?.attach != submitted.attach { return false }
        if let expected = pending.expectedAuthority, let authority {
            return authority.hub == (expected.hub ?? target.hub) && authority.endpoint == expected.endpoint &&
                authority.epoch == expected.epoch && authority.auth_mode == expected.auth_mode &&
                authority.principal_id == expected.principal_id && (expected.instance == nil || authority.instance == expected.instance)
        }
        guard let authority else {
            return pending.expectedAuthority?.instance == nil || (frame.failed && frame.authority_changed != true)
        }
        guard authority.hub == nil || target.hub.isEmpty || authority.hub == target.hub else { return false }
        guard let captured = target.authority else { return true }
        if let endpoint = authority.endpoint, !captured.endpoint.isEmpty, endpoint != captured.endpoint,
           captured.endpointIsResolved { return false }
        let signInCommit = target.object == .signIn && frame.committed == true && !frame.failed
        if signInCommit { return true }
        return authority.principal_id == captured.principal &&
            (authority.epoch == nil || captured.epoch == nil || authority.epoch == captured.epoch) &&
            (authority.instance == nil || captured.wire?.instance == nil || authority.instance == captured.wire?.instance)
    }

    func applyControlReceipt(_ frame: ReceiptEnvelope, pending: PendingControl, hasSaveProjection: Bool) {
        guard let request = frame.request_id else { return }
        guard let key = pending.channelEditor else { return }
        let hub = pending.hub
        if pending.op == "channel_pair", var pairing = settingsChannels.editors[key]?.pairing,
           pairing.origin == .requested(request) {
            pairing.origin = .inventory
            settingsChannels.editors[key]?.pairing = pairing.instruction.isEmpty ? nil : pairing
        }
        if (frame.ok == false || frame.op == "error"), let save = pending.channelSave,
           let mounted = mountedChannelsSettings, mounted.hub == hub {
            mounted.refreshSaveControl(channel: pending.target, scope: save.scope)
        }
        guard frame.authority_changed != true, !frame.failed, frame.ok == true || frame.committed == true else { return }
        let fields = settingsChannels.inventory[hub]?.first { $0.id == pending.target }?.fields ?? []
        func matchesDraft(_ current: String?, _ submitted: String?) -> Bool {
            current.map { Data($0.utf8) } == submitted.map { Data($0.utf8) }
        }
        if let reset = pending.channelReset, var ui = settingsChannels.editors[key] {
            if reset.hub { settingsRoot?.committedChannelSaves[key]?["hub"] = nil }
            if reset.user { settingsRoot?.committedChannelSaves[key]?["user"] = nil }
            let sent = reset.submitted
            let samePair = sent.pairing?.origin.id.map { ui.pairing?.origin.id == $0 } ?? (ui.pairing == sent.pairing)
            let unchanged = ui.drafts.allSatisfy { matchesDraft($0.value, sent.drafts[$0.key]) } && ui == sent
            if samePair {
                if let id = ui.pairing?.origin.id { pendingControls.removeValue(forKey: id) }
                ui.pairing = nil
                feedback.expire(.init(.channelPair, key))
            }
            for field in fields where (reset.hub && field.scope == "hub") || (reset.user && field.scope == "user") {
                let draftKey = channelDraftKey(scope: field.scope, key: field.key)
                if matchesDraft(ui.drafts[draftKey], sent.drafts[draftKey]) { ui.drafts.removeValue(forKey: draftKey) }
            }
            if reset.hub, ui.deliveryModeDraft == sent.deliveryModeDraft { ui.deliveryModeDraft = nil }
            if unchanged {
                if reset.hub { ui.editingGateway = false }
                if reset.user {
                    ui.resetPersonal()
                    feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
                }
            }
            settingsChannels.editors[key] = ui
        }
        guard let save = pending.channelSave else { return }
        settingsRoot?.committedChannelSaves[key]?[save.scope] = nil
        guard !hasSaveProjection else { return }
        // Never retain secret submissions past settlement. Only the correlated
        // commit can authorize a later inventory to retire non-secret drafts.
        var values: [String: String] = [:]
        for field in fields where field.scope == save.scope {
            guard let sent = save.values[field.key] else { continue }
            let draftKey = channelDraftKey(scope: field.scope, key: field.key)
            if field.type != "secret" { values[field.key] = sent }
            else if matchesDraft(settingsChannels.editors[key]?.drafts[draftKey], sent) {
                settingsChannels.editors[key]?.drafts.removeValue(forKey: draftKey)
            }
        }
        if !values.isEmpty || save.deliveryMode != nil {
            settingsRoot?.committedChannelSaves[key, default: [:]][save.scope] = .init(
                scope: save.scope, values: values, deliveryMode: save.deliveryMode)
        }
    }

    private func settleManagementReceipt(_ frame: ReceiptEnvelope, pending: PendingControl,
                                         operation: ManagementOperation) {
        guard let request = frame.request_id, let authority = pending.expectedAuthority,
              frame.authority_changed != true, managementHub(pending.hub)?.action_authority == authority else { return }
        var state = hubManagement[pending.hub].flatMap { $0.authority == authority ? $0 : nil }
            ?? HubManagementState(authority: authority)
        var validPayload = false
        var settlement: SettlementStatus?
        if !frame.failed && frame.ok == true {
            switch operation {
            case .control, .approvalDecide:
                if let status = frame.settlement,
                   operation == .control || pending.submitted.approval_id?.utf8.elementsEqual(status.approval_id.utf8) == true {
                    approvalProjection.settle(status, authority: authority)
                    settlement = status
                    validPayload = true
                }
            case .managementPolicy:
                if let policy = frame.policy, let domain = frame.trust_domain {
                    state.policy = policy
                    state.trustDomain = domain
                    validPayload = true
                }
            case .sessionGrants:
                if let policy = frame.policy, let grants = frame.grants {
                    state.policy = policy
                    state.grants = grants
                    validPayload = true
                }
            }
        }
        if operation == .approvalDecide, frame.outcome_unknown != true,
           settlement?.isTerminalDecision != true, let id = pending.submitted.approval_id {
            approvalProjection.clearSubmit(id: .init(authority: authority, approvalID: id))
        }
        let message = validPayload ? nil : frame.error ?? "No usable confirmation was received. Refresh before retrying."
        // An accepted decision can still be denied or superseded. Only the
        // settlement's execution status describes whether it executed.
        state.latestReceipt = .init(requestID: request, operation: operation, ok: frame.ok == true,
            committed: frame.committed, outcomeUnknown: frame.outcome_unknown == true || (!validPayload && frame.committed != false),
            settlement: settlement, error: message, advisory: frame.advisoryText)
        hubManagement[pending.hub] = state
        updateActionBanner(message ?? frame.advisoryText, owner: pending.bannerOwner, advisory: message == nil)
    }

    // A projection may be missing, stale, or malformed. Only the correlated
    // receipt owns settlement; projected settings still reconcile saved fields.
    @discardableResult
    func settleReceipt(_ receipt: ReceiptEnvelope, pending: PendingControl?, frame: Frame? = nil,
                               projectionUnavailable: Bool = false) -> Bool {
        let operation = receipt.operation ?? pending?.op ?? receipt.op
        if let pending, let management = ManagementOperation(rawValue: pending.op) {
            settleManagementReceipt(receipt, pending: pending, operation: management)
            return true
        }
        let failed = receipt.failed
        let succeeded = !failed && (receipt.ok == true || receipt.committed == true)
        let warning = receipt.advisoryText
        let hostActionError = operation == "set_host_hub" && failed ? frame?.settings?.host_hub.action_error : nil
        let message = (receipt.error ?? hostActionError ?? warning ?? (projectionUnavailable ? "The reply could not be displayed. Refresh before retrying." : nil))
            .flatMap { $0.isEmpty ? nil : $0 }
        let request = receipt.request_id
        if settleHostName(receipt) { return true }
        if let request {
            if failed, ["query_directory", "open_directory", "directory", "error"].contains(operation),
               settleDirectoryQueryFailure(message, request: request) { return true }
            if let copy = pendingMessageCopy, copy.requestId == request,
               receipt.operation == nil || operation == "copy_activity_message",
               failed || receipt.op == "activity_message" || projectionUnavailable {
                guard directoryVisible, matchesActivityProjection, !activityClearConfirm,
                      appPasteboard.changeCount == copy.changeCount, let item = selectedActivity,
                      item.activityIdentity == copy.identity else {
                    pendingMessageCopy = nil
                    if request == latestDirectoryActionRequestId { directoryActionOwner = nil }
                    refreshMessageReader()
                    return true
                }
                guard let text = frame?.message, receipt.op == "activity_message", !failed, receipt.error == nil else {
                    showMessageCopyError(message ?? "Message retrieval failed.")
                    return true
                }
                pendingMessageCopy = nil
                if request == latestDirectoryActionRequestId { directoryActionOwner = nil }
                copyReaderText(text, for: item)
                return true
            }
            if case let .pending(identity, bodyRequest) = activityBody, request == bodyRequest,
               receipt.operation == nil || operation == "read_activity_message",
               failed || receipt.op == "activity_message_body" || projectionUnavailable {
                guard directoryVisible, matchesActivityProjection, selectedActivity?.activityIdentity == identity else {
                    activityBody = nil
                    return true
                }
                if !failed, receipt.error == nil, let frame, frame.op == "activity_message_body",
                   let hub = frame.hub, let signal = frame.signal_id,
                   identity == ActivityIdentity(hub: hub, signalID: signal, seq: frame.seq), let text = frame.message {
                    activityBody = .expanded(identity: identity, fullBody: text)
                } else {
                    activityBody = nil
                    workspaceView?.reader.setTransferNotice(message ?? "Message retrieval failed.", for: identity)
                    refreshMessageReader()
                }
                return true
            }
            // A receipt can carry an authority change before either live or Settings
            // presentation has reconciled it. Never power side effects with that old authority.
            if receipt.op == "composer_result" || operation == "send_signal" || (failed && receipt.operation == nil) {
                let composerAuthorities = [(frame?.hubs, true), (frame?.settings?.hubs, false)].reduce(hubs) { current, source in
                    guard let projection = source.0 else { return current }
                    let changed = changedHubAuthorities(from: current, to: projection, live: source.1)
                    return current.filter { !changed.contains($0.name) }
                }
                let activeRequest = pendingComposer?.requestId
                if advanceComposer(.receipt(receipt, hubs: composerAuthorities)) {
                    // A verified older receipt can settle the currently pending lookup.
                    if let activeRequest, activeRequest != request, pendingComposer?.requestId != activeRequest {
                        receiptTimers.removeValue(forKey: activeRequest)?.invalidate()
                    }
                    return true
                }
            }
            if failed || succeeded || ["state", "directory"].contains(receipt.op),
               settleDirectoryAction(request: request, operation: receipt.operation, outcome: failed ? .rejected : .committed, message: message) { return true }
            if request == hubForm.parseRequest, operation == "paste_hub_invite" || receipt.operation == nil,
               failed || frame == nil {
                hubForm.parseRequest = ""
                if hubForm.isInviteDraft || hubForm.clipboardSource != nil || hubForm.join != nil {
                    clearRejectedHubInviteFromURL()
                    hubForm.error = .init(message ?? "Hub invite could not be parsed.")
                }
                return true
            }
            if let save = hubForm.draft.pendingSave, request == save.requestId,
               operation == "setup_save_hub" || receipt.operation == nil {
                if failed {
                    let name = hubForm.draft.name.trimmedWhitespace
                    let sameTarget = hubForm.effectiveURL.utf8.elementsEqual(save.profile.url.utf8) &&
                        (name.isEmpty ? !save.nameExplicit : normalizeHubName(name) == save.profile.name)
                    if !save.nameExplicit, let proposed = frame?.config?.resolved_name, receipt.committed == false {
                        hubForm.draft.pendingSave = nil
                        if sameTarget && hubForm.draft.generation == save.generation {
                            hubForm.draft.proposedName = proposed
                            hubForm.error = .init(message ?? "Review the updated Hub name.", owner: pending?.bannerOwner, advisory: true)
                        }
                    } else if sameTarget {
                        let conflict = receipt.error_code == .staleGeneration ? hubForm.initialHub.flatMap {
                            hubEditConflict($0, replacement: controlHub($0.name))
                        } : nil
                        hubForm.failSave(conflict ?? message ?? "Hub save failed.", owner: pending?.bannerOwner)
                    } else {
                        hubForm.draft.pendingSave = nil
                        if let owner = pending?.bannerOwner { recordControlDiagnostic(message ?? "Hub save failed.", owner: owner) }
                    }
                    return true
                }
                if frame == nil || frame?.settings == nil {
                    if succeeded, receipt.authority_changed != true { finishHubSave(save, savedName: receipt.target?.hub ?? receipt.hub) }
                    else { hubForm.draft.pendingSave = nil }
                }
            } else if let pending, pending.op == "setup_save_hub", failed {
                recordControlDiagnostic(message ?? "Hub save failed.", owner: pending.bannerOwner)
                return true
            }
            if request == hostPort.submission?.requestId, operation == "set_host_hub" || receipt.operation == nil,
               failed || frame?.settings == nil {
                hostPort.submission = nil
                hostPort.error = (message ?? (failed ? "Port update failed." : nil)).map {
                    .init($0, owner: pending?.bannerOwner, advisory: !failed)
                }
                return true
            }
        }
        if let pending {
            if pending.bannerOwner.control?.object == .signIn, succeeded, receipt.authority_changed != true {
                // The committed sign-in advisory belongs to the resulting account.
                // Present it after the accompanying authority projection is applied.
                return true
            }
            if Self.updateOps.contains(pending.op), failed || succeeded || projectionUnavailable {
                banners.updateFailure = (failed ? message : nil).map { .init($0, owner: pending.bannerOwner) }
                if !failed, let warning { updateActionBanner(warning, owner: pending.bannerOwner, advisory: true) }
            } else if pending.bannerOwner.inlineTarget != .hostPort,
                      pending.op != "channel_test" || projectionUnavailable || (!failed && frame?.settings == nil && receipt.op != "channel_test_result") {
                if let message, failed || succeeded || projectionUnavailable {
                    updateActionBanner(message, owner: pending.bannerOwner, advisory: !failed)
                } else if succeeded { updateActionBanner(nil, owner: pending.bannerOwner) }
            }
            return true
        }
        if failed {
            // Only the still-expanded row can own a body retrieval failure.
            if operation == "read_activity_message" { return false }
            if request == nil {
                if operation == "setup_save_hub", hubForm.isOpen, hubForm.draft.pendingSave == nil {
                    hubForm.failSave(message ?? "Hub save failed.")
                    return true
                }
                if ["query_directory", "open_directory", "directory"].contains(operation) {
                    return settleDirectoryQueryFailure(message, request: nil)
                }
                if directoryActionOps.contains(operation), activeDirectoryMode == .activity, let message {
                    directoryActionNotice = .init(message)
                    updateDirectoryWarnings()
                    return true
                }
            }
            let correlated = Self.trackedOps.contains(operation) || directoryActionOps.contains(operation) ||
                ["open_settings", "query_directory", "open_directory", "directory", "send_signal", "set_host_name", "record_directory_reference"].contains(operation)
            if let message, (request == nil || !correlated && receipt.operation != nil),
               !["channel_test", "set_host_name", "record_directory_reference"].contains(operation) {
                let surface: ActionSurface = operation == "paste_hub_invite" ? .settings : activeBannerSurface
                showStandaloneBanner(message, surface: surface, op: receipt.operation ?? "", hub: receipt.hub)
                return true
            }
        }
        return false
    }
}
