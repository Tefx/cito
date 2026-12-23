import AppKit

extension Companion {
    // Refresh both attention counts at the next deadline, even without a new Hub frame.
    @objc private func refreshApprovalAttention() {
        let refresh = #selector(refreshApprovalAttention)
        NSObject.cancelPreviousPerformRequests(withTarget: self, selector: refresh, object: nil)
        let now = Date()
        if let next = approvalProjection.offers.lazy.map(\.settlement.expiresAt).filter({ $0 > now }).min() {
            perform(refresh, with: nil, afterDelay: next.timeIntervalSince(now), inModes: [.common, .eventTracking])
        }
        NotificationCenter.default.post(name: Self.managementDidChange, object: self)
    }

    func receive(_ data: Data, receivedAt: DispatchTime = .now()) {
        #if CITO_HEADLESS_ORACLE
        if handleHeadlessTestCommand(data) { return }
        #endif
        do { try Frame.read(data) { self.receive($0, receivedAt: receivedAt, decodeProjection: $1) } }
        catch { diagnostic("invalid frame envelope") }
    }

    func receive(_ envelope: ReceiptEnvelope, receivedAt: DispatchTime = .now(), decodeProjection: () -> Frame?) {
        guard quitState == .running else { return }
        if envelope.op == "reopen_ui" {
            // The daemon owns the actual end-to-end 5-second wait (including
            // attachment); also bound any local main-loop or output-queue delay.
            let deadline = receivedAt + .seconds(5)
            guard DispatchTime.now() < deadline, let id = decodeProjection()?.reopen_id, !id.isEmpty else { return }
            _ = applicationShouldHandleReopen(NSApp, hasVisibleWindows: false)
            sendReopenAcknowledgement(id, before: deadline)
            return
        }
        func retireAuthority(_ hub: String, replacement: Hub?) {
            invalidateHubAuthority(hub, replacement: replacement)
            if let root = settingsRoot {
                root.committedChannelSaves = root.committedChannelSaves.filter { settingsChannels.editors[$0.key] != nil }
            }
        }
        let previousSettings = settingsPanel == nil ? nil : settingsPresentation()
        let previousApprovals = approvalProjection
        let previousManagement = hubManagement
        let previousMenuBanner = visibleMenuBanner
        let previousStandaloneMenu = envelope.op == "settings" ? menuInputs : nil
        let expectedProjection = nextControlProjection
        nextControlProjection = nil
        let pendingReceipt = envelope.request_id.flatMap { pendingControls[$0] }
        let projection = decodeProjection()
        var failedSubscription = false
        if envelope.operation == "open_settings", let request = envelope.request_id {
            guard let subscription = settingsChannels.subscription, subscription.request == request,
                  envelope.hub == subscription.hub, (projection?.settings?.settings_hub ?? subscription.hub) == subscription.hub else { return }
            failedSubscription = envelope.failed || projection?.settings == nil
            let error = projection?.settings?.inventoryFailure == nil
                ? envelope.error ?? "Could not load Settings. Reopen Settings to retry." : nil
            settingsChannels.subscription?.phase = failedSubscription ? .failed(error) : .observing
            if failedSubscription, settingsVisible, activeSettingsTab != .channels {
                let owner = bannerOwner(surface: .settings, op: "open_settings", hub: subscription.hub, requestID: request)
                updateActionBanner(envelope.error ?? projection?.settings?.inventoryFailure?.message ??
                    "Could not load Settings. Reopen Settings to retry.", owner: owner)
            }
            receiptTimers.removeValue(forKey: request)?.invalidate()
        }
        let matched = takeControlReceipt(envelope, projection: projection)
        let managementReceipt = matched.flatMap { ManagementOperation(rawValue: $0.op) } != nil
        if let request = envelope.request_id {
            if let pendingReceipt, matched == nil,
               envelope.op != "pair_code" || !controlReceiptMatches(envelope, pendingReceipt) { return }
            if pendingReceipt == nil, let operation = envelope.operation, Self.trackedOps.contains(operation),
               !(operation == "paste_hub_invite" && request == hubForm.parseRequest) {
                guard let expectedProjection, request == expectedProjection.bannerOwner.requestID,
                      envelope.op == "state", envelope.committed == true, !envelope.failed,
                      envelope.authority_changed != true, controlReceiptMatches(envelope, expectedProjection),
                      !pendingControls.values.contains(where: { $0.bannerOwner.control == expectedProjection.bannerOwner.control }) else { return }
            }
            if request == directoryQueryState.owner?.requestID, directoryQueryState.attempt.isPending(request),
               envelope.op == "directory" || Self.directoryQueryOps.contains(envelope.operation ?? "") ||
                   (envelope.operation == nil && envelope.failed) {
                let incomplete = !envelope.failed && (projection?.peers == nil || projection?.op != "directory")
                if incomplete || envelope.failed {
                    let retry = directoryQueryState.attempt.fail(request, retryable: incomplete || projection == nil)
                    receiptTimers.removeValue(forKey: request)?.invalidate()
                    _ = settleDirectoryQueryFailure(envelope.error ?? "The reply could not be displayed. Retry to refresh the results.", request: request)
                    if retry {
                        DispatchQueue.main.async { [weak self] in
                            guard let self, directoryVisible, directoryQueryState.owner?.requestID == request else { return }
                            queryDirectory()
                        }
                    }
                    return
                }
            }
        }
        if let matched, matched.appCheck, matched.op == "setup_apply", envelope.ok == true,
           envelope.authority_changed != true, envelope.warning == nil,
           projection?.settings?.apps.contains(where: { $0.id == matched.target && $0.hasCleanInspection }) == true {
            feedback.set(.init(.appCheck, matched.target), until: Date().addingTimeInterval(1.5))
        }
        let projectedSave = matched.flatMap { pending in
            projection.flatMap { pending.channelSave == nil ? nil : channelSaveProjection($0, for: pending) }
        }
        let committed = envelope.committed == true && envelope.authority_changed != true
        if envelope.op == "settings", committed, !envelope.failed, let matched,
           ["set_host_hub", "setup_save_hub"].contains(matched.op) {
            nextControlProjection = matched
        }
        let purged = matched?.purgesData == true && committed
        if let matched {
            if envelope.authority_changed == true, envelope.target?.hub == matched.hub, !matched.hub.isEmpty {
                retireAuthority(matched.hub, replacement: nil)
            } else {
                applyControlReceipt(envelope, pending: matched, hasSaveProjection: projectedSave != nil)
            }
        }
        let updateReceipt = matched.map { Self.updateOps.contains($0.op) } ?? false
        let nextUpdate = projection?.update ?? projection?.settings?.update
        let previousUpdate = updateState
        if let nextUpdate {
            if nextUpdate.progress == .failed, previousUpdate?.progress != .failed {
                failedUpdateStage = previousUpdate?.progress
            } else if nextUpdate.progress != .failed, nextUpdate != previousUpdate {
                failedUpdateStage = nil
                if nextUpdate.error == nil && nextUpdate.progress == .idle { banners.updateFailure = nil }
            }
            updateState = nextUpdate
        }
        if purged || nextUpdate?.progress == .failed || nextUpdate?.progress == .idle ||
            (approvedRestart != nil && (matched?.op == "confirm_staged_restart" || envelope.operation == "confirm_staged_restart") &&
             envelope.request_id == approvedRestart && envelope.failed) {
            approvedRestart = nil
            draftRestartRequest = nil
            if case .restart = deferredUpdatePresentation { deferredUpdatePresentation = nil }
            if envelope.operation == "confirm_staged_restart", envelope.failed {
                failedUpdateStage = .staged
                let owner = bannerOwner(surface: .settings, op: "confirm_staged_restart", requestID: envelope.request_id)
                banners.updateFailure = .init(envelope.error ?? "Cito could not restart to finish the update.", owner: owner)
            }
        } else if let nextUpdate, nextUpdate.restart_request != previousUpdate?.restart_request {
            if let request = nextUpdate.restart_request, request != approvedRestart { approvedRestart = nil }
            draftRestartRequest = nil
            if let request = nextUpdate.restart_request {
                if hasUnsavedDrafts { draftRestartRequest = request; showUpdates(openSettings: true) }
                else { decideRestart(request, confirm: true) }
            }
        }
        let updateChanged = updateState != previousUpdate
        reconcileGlobalShortcut(envelope, projection: projection, matched: matched, committed: committed, purged: purged)
        var revealHubError = false
        var revealPairingChannel: String?
        let portAdvisory = matched.flatMap { pending -> Diagnostic? in
            guard pending.bannerOwner.inlineTarget == .hostPort,
                  !envelope.failed, envelope.committed == true || envelope.ok == true,
                  let warning = envelope.advisoryText else { return nil }
            return .init(warning, owner: pending.bannerOwner, advisory: true)
        }
        defer {
            // Reconcile authority projections before an asynchronous Listen can open an editor.
            if matched?.op == "listen_session", let attempt = listenAndCompose, envelope.request_id == attempt.request {
                listenAndCompose = nil
                if committed, !envelope.failed, directoryVisible, activeDirectoryMode == .directory,
                   attempt.scopeRevision == workspaceNavigation.scopeRevision, attempt.visit == directoryVisitGeneration,
                   selectedDirectoryResult?.id == attempt.target,
                   attempt.authority.sharesChannelAuthority(with: hubs.first { $0.name == attempt.authority.name && $0.enabled }),
                   envelope.hub == attempt.authority.name,
                   let target = envelope.scoped_id, !target.isEmpty,
                   let address = envelope.display_address, !address.isEmpty {
                    openComposer(target: target, hub: attempt.authority.name, displayTarget: address)
                }
            }
            if matched?.op == "listen_session" { updateDirectoryActionAvailability() }
            if let portAdvisory, let owner = portAdvisory.owner {
                updateActionBanner(portAdvisory.message, owner: owner, advisory: true)
            }
            if let matched, matched.bannerOwner.control?.object == .signIn,
               committed, !envelope.failed, let warning = envelope.advisoryText {
                var owner = matched.bannerOwner
                owner.control = controlTarget(owner.op, hub: owner.hub, target: owner.target, submitted: matched.submitted)
                updateActionBanner(warning, owner: owner, advisory: true)
                if visibleMenuBanner != previousMenuBanner { rebuild(preservingEditor: true) }
            }
            if let request = envelope.request_id, receiptTimers[request] != nil, !awaitsReceipt(request) {
                receiptTimers.removeValue(forKey: request)?.invalidate()
            }
            revalidateConfirmationSheet(for: settingsPanel)
            revalidateConfirmationSheet(for: directoryPanel)
            if let parent = confirmationSheet?.parent, parent !== settingsPanel, parent !== directoryPanel {
                revalidateConfirmationSheet(for: parent)
            }
            if !failedSubscription && envelope.authority_changed != true { refreshChannelSettingsIfNeeded() }
            if directoryVisible, directoryQueryState.owner == nil {
                refreshDirectoryViews()
                queryDirectory()
            } else if directoryVisible, activeDirectoryMode == .directory, let matched, matched.op == "hub_action",
                      Self.hubSignInActions.contains(matched.bannerOwner.target) {
                updateDirectoryEmptyState()
            }
            defer { channelsAuthorityInvalidated = false }
            if managementReceipt || previousApprovals != approvalProjection || previousManagement != hubManagement {
                refreshApprovalAttention()
            }
            if let previousSettings {
                let current = settingsPresentation()
                var tabs = current.changedTabs(from: previousSettings)
                if channelsAuthorityInvalidated { tabs.insert(.channels) }
                if previousManagement != hubManagement { tabs.insert(.hubs) }
                if !tabs.isEmpty || current.banner != previousSettings.banner || current.launchAtLogin != previousSettings.launchAtLogin ||
                    updateChanged || updateReceipt {
                    let closedForm = previousSettings.hubForm.isOpen && !current.hubForm.isOpen && activeSettingsTab == .hubs
                    // Legacy form errors without a submission still reveal the full layout.
                    let editor = settingsPanel?.firstResponder as? NSTextView
                    let field = editor?.delegate as? NSTextField
                    let revealLegacyHubError = revealHubError && previousSettings.hubForm.draft.pendingSave == nil &&
                        activeSettingsTab == .hubs && field?.identifier?.rawValue.hasPrefix("settings_hub_") == true &&
                        editor?.hasMarkedText() != true
                    if previousSettings.hostPort.pending && !current.hostPort.pending && (current.host?.error != nil || current.hostPort.error != nil) {
                        refreshMountedHostPortFeedback()
                    }
                    rebuildSettingsPanel(preservingEditor: !closedForm && !revealLegacyHubError,
                        revealAddHub: revealHubError, revealChannel: revealPairingChannel, revealPairing: revealPairingChannel != nil,
                        syncFields: false, tabs: tabs)
                    // A compact form can show the submit row while the default is above the viewport.
                    if activeSettingsTab == .hubs, hubForm.draft.name.trimmedWhitespace.isEmpty,
                       let name = hubForm.draft.proposedName, name != previousSettings.hubForm.draft.proposedName,
                       let root = settingsRoot, let notice: NSTextField = findView(in: root, id: "hub_default_name") {
                        notice.scrollToVisible(notice.bounds)
                    }
                }
            }
        }
        guard let frame = projection else {
            if !failedSubscription, settleReceipt(envelope, pending: matched, projectionUnavailable: true), !managementReceipt {
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
            }
            return
        }
        if frame.op == "hub_invite" {
            guard !hubForm.parseRequest.isEmpty, frame.request_id == hubForm.parseRequest,
                  frame.source_op == nil || frame.source_op == "paste_hub_invite" else { return }
            hubForm.parseRequest = ""
            guard let cfg = frame.config, !frame.failed else {
                clearRejectedHubInviteFromURL()
                hubForm.error = .init(frame.error ?? "Hub invite could not be parsed.")
                return
            }
            let source = hubForm.clipboardSource ?? (hubForm.isInviteDraft ? hubForm.effectiveURL : nil)
            let replacingDraft = source != nil || (cfg.review != nil && hubForm.join != nil)
            if replacingDraft {
                if let source {
                    hubForm.setJoin(.init(source: source, config: cfg))
                    hubForm.draft.trustSelection = .inheritOrDefault
                    hubForm.token = ""
                    if cfg.review != nil { settingsRoot?.joinReview = .implicit }
                    hubForm.error = nil
                } else if var join = hubForm.join {
                    join.changes = join.edits(in: hubForm)
                    join.config = cfg
                    hubForm.setJoin(join)
                    hubForm.error = .init("Review the updated Hub before joining.")
                }
                hubForm.url=cfg.url ?? ""; hubForm.draft.urlEdited = true; hubForm.draft.name=cfg.name ?? ""
                hubForm.draft.authMode = (cfg.authMode ?? cfg.auth_mode).flatMap(HubFormAuthMode.init(rawValue:)) ?? (hubForm.isEditing ? .none : .auto)
                hubForm.draft.user=cfg.user ?? ""
                hubForm.draft.issuer=cfg.issuer ?? cfg.oidcIssuer ?? ""
                hubForm.draft.clientId=cfg.clientId ?? cfg.client_id ?? cfg.oidcClientId ?? ""
                hubForm.draft.redirectPort=(cfg.redirect_port ?? cfg.redirectPort ?? cfg.oidcRedirectPort)?.text ?? ""
                if hubForm.hasOIDCDraft { hubForm.draft.oidcManualExpanded = true }
            }
            hubForm.draft.proposedName = cfg.resolved_name
            settingsFieldControls["settings_hub_name"]?.setEntryPlaceholder(hubNamePlaceholder)
            let endpoint = cfg.endpoint.flatMap { $0.isEmpty ? nil : $0 }
            hubForm.draft.resolvedDraft = cfg.endpoint.map { _ in .init(url: hubForm.effectiveURL, endpoint: endpoint) }
            let urlEditing = settingsFieldControls["settings_hub_url"]?.currentEditor() != nil
            hubForm.resolveToken(endpoint: endpoint, commit: !urlEditing && endpoint != nil)
            hubForm.resolveTrust(endpoint: endpoint, commit: !urlEditing)
            if replacingDraft { rebuildSettingsPanel(revealAddHub: true, syncFields: false) }
            else if !urlEditing { refreshMountedHubTrust() }
            return
        }
        // Receipt-only settlements never project settings or results from an
        // obsolete authority. They still own the matching request's pending UI.
        if (frame.op == "settings" && frame.settings == nil) ||
           (frame.authority_changed == true && ["settings", "pair_code", "channel_test_result"].contains(frame.op)) {
            let hubSaveRequest = hubForm.draft.pendingSave?.requestId
            let settled = !failedSubscription && settleReceipt(envelope, pending: matched)
            if settled {
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
                revealHubError = frame.ok == false && hubSaveRequest != nil && hubForm.draft.pendingSave == nil
            }
            return
        }
        if frame.op == "settings" && frame.request_id == nil {
            let unread = frame.unread_count ?? unreadCount
            let hasAny = frame.activity_has_any ?? activityHasAny
            if (unread, hasAny) != (unreadCount, activityHasAny) {
                (unreadCount, activityHasAny) = (unread, hasAny)
                refreshMenuActivity()
                refreshDirectoryViews()
            }
        }
        let receiptHub = frame.hub ?? matched?.hub
        let settledControl = matched != nil
        let receiptOwner = settledControl ? pendingReceipt?.bannerOwner : nil
        let showStateBanner = {
            if frame.request_id == nil, frame.ok != false, let message = frame.error ?? envelope.advisoryText, !message.isEmpty {
                self.updateActionBanner(message, owner: self.bannerOwner(surface: self.activeBannerSurface, op: "state"), advisory: frame.error == nil)
            }
        }
        let settingsHubHint = settingsFrameHub(frame, pending: settledControl && pendingReceipt.map({ Self.channelControlOps.contains($0.op) }) == true ? pendingReceipt : nil)
        var nextSettings = frame.settings
        if frame.op == "state", let defaultHub = frame.hub, !defaultHub.isEmpty,
           var value = nextSettings, value.hubs.contains(where: { $0.name == defaultHub }) {
            for index in value.hubs.indices {
                value.hubs[index].is_default = (value.hubs[index].name == defaultHub)
            }
            nextSettings = value
        }
        let activityPresenceChanged = frame.activity_has_any.map { $0 != activityHasAny } ?? false
        let settingsChanges = nextSettings.map {
            changedHubAuthorities(from: settings?.hubs ?? hubs, to: $0.hubs, live: settings == nil)
        } ?? []
        if frame.op == "settings" {
            for hub in settingsChanges { retireAuthority(hub, replacement: nextSettings?.hubs.first { $0.name == hub }) }
        }
        if frame.op == "settings", let value = nextSettings, frame.ok == false {
            // Only the dedicated action field can be correlated to this receipt.
            let owner = receiptOwner.flatMap { owner in
                owner.op == "set_host_hub" && value.host_hub.action_error != nil ? owner : nil
            }
            acceptSettings(value, hub: settingsHubHint, savedRequest: frame.request_id, sourceOp: frame.source_op,
                           receiptFailed: true, projectedHostAction: owner)
        }
        let hubErrorBefore = hubForm.error
        let settled = !failedSubscription && settleReceipt(envelope, pending: matched, frame: frame)
        revealHubError = hubForm.error != hubErrorBefore && hubForm.isOpen
        if envelope.failed && frame.op != "channel_test_result" ||
           ["activity_message", "activity_message_body", "composer_result"].contains(frame.op) {
            if settled || (previousStandaloneMenu.map { $0 != menuInputs } ?? false) || menuIconsChanged {
                rebuild(preservingEditor: true)
            }
            return
        }
        // A committed action can omit the state projection.
        if frame.op == "state", frame.ok == true, frame.committed == true || managementReceipt,
           frame.request_id != nil, frame.hubs == nil || frame.listeners == nil {
            if !managementReceipt {
                rebuild(preservingEditor: true)
                refreshDirectoryViews()
            }
            return
        }
        if frame.op == "settings", let value = nextSettings {
            let hubSaveSucceeded = frame.ok == true && ["setup_save_hub", "paste_hub_invite"].contains(frame.source_op ?? "")
            acceptSettings(value, hub: settingsHubHint, channelSave: settledControl ? projectedSave : nil, savedRequest: frame.request_id, sourceOp: frame.source_op, confirmHubSave: hubSaveSucceeded, savedHub: frame.hub)
            if receiptOwner == nil, let warning = frame.warning, !warning.isEmpty, frame.source_op != "channel_test",
               frame.request_id == nil || !Self.trackedOps.contains(frame.source_op ?? "") {
                showStandaloneBanner(warning, surface: .settings, op: frame.source_op ?? "settings", hub: frame.hub, advisory: true)
            }
            if !settingsChanges.isEmpty || matched?.op == "hub_action" || updateChanged || updateReceipt ||
               visibleMenuBanner != previousMenuBanner || previousStandaloneMenu != menuInputs || menuIconsChanged {
                rebuild(preservingEditor: true)
            }
            return
        }
        if frame.op == "pair_code", frame.authority_changed != true, let id = frame.channel_id {
            let hub = frame.hub ?? pendingReceipt?.hub ?? effectiveChannelHub
            let key = channelEditorKey(hub: hub, channel: id)
            guard let request = frame.request_id, let pending = pendingReceipt,
                  pending.op == "channel_pair", pending.hub == hub, pending.target == id,
                  pending.channelEditor == key, var ui = settingsChannels.editors[key], ui.pairing?.origin == .requested(request) else { return }
            ui.pairing = .init(origin: .displayed(request), instruction: frame.instruction ?? frame.code ?? "",
                               command: frame.pairing_command ?? frame.instruction, url: frame.pairing_url, expiresAtMs: frame.expires_at_ms)
            if hub == effectiveChannelHub, let command = frame.pairing_command {
                copyText(command, key: .init(.channelPair, key))
            }
            settingsChannels.editors[key] = ui
            revealPairingChannel = hub == effectiveChannelHub ? id : nil
            return
        }
        if frame.op == "channel_test_result", frame.authority_changed != true, let id = frame.channel_id {
            guard frame.request_id == nil || settledControl else { return }
            let key = channelEditorKey(hub: receiptHub ?? effectiveChannelHub, channel: id)
            guard frame.request_id == nil || pendingReceipt?.channelEditor == key else { return }
            let ok = frame.ok == true
            let warning = ok ? envelope.channelTestWarning?.trimmedWhitespace : nil
            var detail = frame.detail ?? frame.error ?? (ok ? "Test sent" : "Test failed")
            // The correlated producer's display detail already incorporates its
            // maintenance warning. Legacy replies carried only the standalone field.
            if let warning, frame.target == nil || frame.detail == nil { detail += "; \(warning)" }
            settingsChannels.editors[key, default: ChannelUiState()].testEvidence = .latest(.init(
                tone: ok ? (warning == nil ? .success : .advisory) : .failure, detail: detail, requestID: frame.request_id))
            return
        }
        if frame.op == "state", var h = frame.hubs, let l = frame.listeners {
            if let defaultHub = frame.hub, !defaultHub.isEmpty, h.contains(where: { $0.name == defaultHub }) {
                for index in h.indices {
                    h[index].is_default = (h[index].name == defaultHub)
                }
            }
            if let hasAny = frame.activity_has_any { activityHasAny = hasAny }
            let a = frame.available ?? []
            let previousMenu = menuInputs
            if let discovery = frame.discovery { self.discovery = discovery }
            // Only state carries the unfiltered network count; Directory replies are query-scoped.
            let onlineCount = frame.directory_online_count ?? networkOnlineCount
            let nextUnread = frame.unread_count ?? unreadCount
            let previouslyShowHub = showDirectoryRowHub
            let previousDirectoryHubs = enabledDirectoryHubs
            // Capture the settled scope before authority retirement can end the visit.
            let watch = directoryWatch
            let authorityChanges = changedHubAuthorities(from: hubs, to: h, live: true).union(settingsChanges)
            for hub in authorityChanges {
                let replacement = settingsChanges.contains(hub) ? nextSettings?.hubs.first { $0.name == hub } : h.first { $0.name == hub }
                retireAuthority(hub, replacement: replacement)
            }
            let directoryChange = frame.directory_revision.map { revision in
                let previous = workspaceNavigation.directoryRevision ?? DirectoryRevision(order: previousDirectoryHubs, by_hub: [:])
                workspaceNavigation.directoryRevision = revision
                return watch.change(from: previous, to: revision)
            } ?? .unchanged
            if activeDirectoryMode == .directory && directoryChange == .membership {
                // The same picker and text may now select a different route.
                directoryProjectionRevision = nil
                listenAndCompose = nil
            }
            let activityAuthoritiesChanged = !h.elementsEqual(hubs) {
                $0.name == $1.name && $0.hasEstablishedAuthority == $1.hasEstablishedAuthority
            }
            let readinessChanged = !h.elementsEqual(hubs) {
                $0.name == $1.name && $0.readiness == $1.readiness && $0.profile_generation == $1.profile_generation
            }
            if readinessChanged, localCandidates.contains(where: { candidate in
                let before = hubs.first { $0.name == candidate.hub }
                let after = h.first { $0.name == candidate.hub }
                let route = candidate.blockedRoute(after?.readiness)
                return candidate.blockedRoute(before?.readiness) != route ||
                    (route != nil && before?.profile_generation != after?.profile_generation)
            }) { directoryDirty = true }
            let nextAuthority = Dictionary(h.map { ($0.name, $0.action_authority) }, uniquingKeysWith: { _, last in last })
            for hub in hubs where !authorityChanges.contains(hub.name) && hub.action_authority != (nextAuthority[hub.name] ?? nil) {
                // A reconnect may preserve channel drafts but changes the wire
                // instance that owns management decisions and cached policy.
                invalidateManagementAuthority(hub.name)
            }
            hubs = h
            if frame.authority_changed != true {
                approvalProjection.apply(pending: frame.pending_approvals, recent: frame.recent_approvals,
                                         observedAuthorities: frame.approvals_observed_authorities, hubs: h)
            }
            let supportsReconciliation = frame.composer_reconcile_only == true
            let capabilityChanged = supportsComposerReconciliation != supportsReconciliation
            supportsComposerReconciliation = supportsReconciliation
            if frame.authority_changed != true, capabilityChanged || !composerAttempts.awaitingAuthority.isEmpty {
                composerAttempts.didReceiveLiveState()
                updateComposerPendingPresentation()
                updateDirectoryWarnings()
            }
            showStateBanner()
            let previousScopeRevision = workspaceNavigation.scopeRevision
            selectWorkspace(workspaceNavigation.scope)
            let hubFilterClamped = workspaceNavigation.scopeRevision != previousScopeRevision
            if previouslyShowHub != showDirectoryRowHub { directoryDirty = true }
            let directoryHubsChanged = previousDirectoryHubs != enabledDirectoryHubs
            if (previousDirectoryHubs.count > 1) != (enabledDirectoryHubs.count > 1) {
                lastDirectoryFacetSignature = nil
                updateComposerTargetPresentation()
            }
            // Uncorrelated state cannot authorize actions in a new A → B → A visit.
            let activityNeedsRefresh = activeDirectoryMode == .activity && directoryQueryState.synchronized &&
                activityProjection.applying(frame, in: workspaceNavigation)?.changed == true
            let activityChanged = activityPresenceChanged || nextUnread != unreadCount
            unreadCount = nextUnread
            let nextHarnesses = frame.harnesses ?? harnesses
            let harnessesChanged = nextHarnesses != harnesses
            if harnessesChanged { harnesses = nextHarnesses; directoryDirty = true }
            // An unchanged save acknowledgement still needs to refresh the settings feedback.
            let settingsChanged = nextSettings.map { $0 != settings } ?? false
            let inventoryChanged = nextSettings.map { channelInventoryChanged($0, hub: settingsHubHint) } ?? false
            let settingsReceipt = (hostPort.pending && frame.request_id == hostPort.submission?.requestId) || (settledControl && projectedSave != nil)
            listeners = l; available = a; networkOnlineCount = onlineCount
            if (settingsChanged || inventoryChanged || settingsReceipt), let value = nextSettings ?? settings {
                acceptSettings(value, hub: settingsHubHint, channelSave: settledControl ? projectedSave : nil, savedRequest: frame.request_id, sourceOp: frame.source_op)
            }
            if let entries = frame.fleet { fleet = entries }
            // Settings can pause the Inbox. If the paused rows arrived first,
            // settlement alone must release the menu's pending Resume control.
            let menuReceipt = matched.map {
                $0.bannerOwner.scope.surface == .menu || $0.op == "hub_action" ||
                    $0.op == "human_inbox_update" || Self.sessionControlOps.contains($0.op)
            } ?? false
            if !hasRenderedState || updateChanged || menuReceipt || visibleMenuBanner != previousMenuBanner || previousMenu != menuInputs || menuIconsChanged {
                hasRenderedState = true
                rebuild(preservingEditor: true)
            } else if activityChanged { refreshMenuActivity() }
            else { updateStatusItem() }
            if directoryDirty || directoryHubsChanged || activityChanged { refreshDirectoryViews() }
            else if activityAuthoritiesChanged, activeDirectoryMode == .activity,
                    let control = directoryFacetControls["activity_list_actions"] { updateActivityBulkMenu(control) }
            let directoryNeedsRefresh = activeDirectoryMode == .directory && directoryChange != .unchanged
            let scopedAuthorityChanged = authorityChanges.contains(where: watch.includes)
            if directoryVisible {
                if hubFilterClamped || scopedAuthorityChanged || activityNeedsRefresh || directoryNeedsRefresh {
                    queryDirectory()
                } else if readinessChanged {
                    // Local recovery controls and an open draft follow connectivity
                    // even when the scoped Directory result has not changed.
                    layoutComposer()
                    updateDirectoryWarnings()
                }
            }
            if headless { diagnostic("state hubs=\(h.count) listeners=\(l.count)" + (a.isEmpty ? "" : " available=\(a.count)")) }
        } else if frame.op == "directory", let peers = frame.peers {
            let hub = frame.hub ?? ""
            guard let request = frame.request_id, directoryQueryState.attempt.canProject(request),
                  request == directoryQueryState.owner?.requestID, directoryQueryState.owner?.scope == bannerScope(.directory), hub == directoryHub,
                  let query = frame.query, query.utf8.elementsEqual(directoryQuery.utf8), frame.scope == activeDirectoryScope.rawValue,
                  frame.harness == directoryHarnessFilter.wireHarness else { return }
            // Older receipts have no mode. Their reserved strings cannot identify a plugin.
            let mode = frame.harness_mode ?? (frame.harness == "all" || frame.harness == "human" ? frame.harness : "plugin")
            guard mode == directoryHarnessFilter.wireMode else { return }
            directoryQueryState.attempt.succeed(request)
            directoryQueryState.synchronized = true
            if let revision = frame.directory_revision { workspaceNavigation.directoryRevision = revision }
            let coverage = frame.effective_scope.flatMap { scope in
                frame.query_outcome.map { DirectoryCoverage(scope: scope, membership: frame.directory_membership, outcome: $0, hubs: frame.hub_outcomes ?? []) }
            }
            var warningsChanged = directoryQueryState.notice != nil || directoryQueryState.coverage != coverage
            directoryQueryState.coverage = coverage
            directoryQueryState.notice = nil
            if let hasAny = frame.activity_has_any { activityHasAny = hasAny }
            let online = frame.online_count ?? peers.count
            let menuChanged = activityPresenceChanged || (frame.unread_count ?? unreadCount) != unreadCount
            let activityProjectionChanged = frame.authority_changed != true && updateActivity(frame)
            let selectorChanged = activeDirectoryMode == .directory && !matchesDirectoryProjection
            let candidates = frame.local_candidates ?? []
            let matched = frame.matched_count ?? peers.count
            let rowsChanged = menuChanged || activityProjectionChanged || (activeDirectoryMode == .directory && (
                selectorChanged || localCandidates != candidates || localCandidateTotal != frame.local_candidate_total ||
                directoryAllPeers != peers || directoryMatchedCount != matched || scopedDirectoryOnlineCount != online))
            if activeDirectoryMode == .directory {
                let warnings = frame.warnings ?? []
                let kinds = coverage.map { coverage in
                    Dictionary(coverage.hubs.map { ($0.hub, $0.status.rawValue) }, uniquingKeysWith: { _, last in last })
                } ?? frame.warning_kinds ?? [:]
                warningsChanged = warningsChanged || warnings != directoryWarnings || kinds != directoryWarningKinds
                directoryWarnings = warnings
                directoryWarningKinds = kinds
                localCandidates = candidates
                localCandidateTotal = frame.local_candidate_total
                directoryAllPeers = peers
                directoryProjectionRevision = workspaceNavigation.scopeRevision
                serverDirectoryHub = hub
                directoryMatchedCount = matched
                scopedDirectoryOnlineCount = online
            }
            // Continuations freeze activity_unread_count, not unread_count. The
            // daemon counts the latter live across Hubs, even on a scoped page.
            if let u = frame.unread_count { unreadCount = u }
            if directoryDirty || rowsChanged || warningsChanged { refreshDirectoryViews(resetDirectoryViewport: selectorChanged) }
            else if activeDirectoryMode == .activity {
                // An unchanged page still settles the query that disabled its navigation.
                updateDirectoryShortcuts()
            }
            if hasRenderedState && settledControl { rebuild(preservingEditor: true) }
            else if menuChanged { refreshMenuActivity() }
            if headless { diagnostic("directory peers=\(peers.count) matched=\(directoryMatchedCount) online=\(scopedDirectoryOnlineCount)") }
        } else if frame.op == "state" {
            showStateBanner()
            if updateChanged || updateReceipt || visibleMenuBanner != previousMenuBanner { rebuild(preservingEditor: true) }
        }
    }

    static let directoryQueryOps = ["query_directory", "open_directory"]
}
