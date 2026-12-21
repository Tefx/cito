import AppKit

extension Companion {
    var selectedDirectoryTableRow: Int? {
        if activeDirectoryMode == .activity {
            return activityFilteredItems.indices.contains(directorySelectedIndex) ? directorySelectedIndex : nil
        }
        return directoryRow(at: directorySelectedIndex)?.isSection == false ? directorySelectedIndex : nil
    }

    var selectedDirectoryResult: DirectoryRow? {
        guard activeDirectoryMode == .directory, let row = selectedDirectoryTableRow else { return nil }
        return directoryRow(at: row)
    }

    func endDirectoryVisit() {
        directoryProjectionRevision = nil
        directoryVisitGeneration += 1
        resetDirectoryActionContext()
    }

    func dismissDirectorySheet() {
        directoryRenameSheet = nil
        dismissActivityBulkConfirmation()
        if let panel = directoryPanel, let sheet = panel.attachedSheet { panel.endSheet(sheet, returnCode: .abort) }
        #if CITO_HEADLESS_ORACLE
        testWorkspaceSheet = nil
        #endif
    }

    func resetDirectoryActionContext() {
        exitActivityReader()
        listenAndCompose = nil
        removeAddressFallback()
        resetActivitySelection()
        directoryActionOwner = nil
        directoryQueryState.owner = nil
        workspaceView?.activityContinuationRequest = nil
        directoryQueryState.synchronized = false
        directoryQueryState.notice = nil
        clearDirectoryActionError()
    }

    func setDirectoryHub(_ hub: String) {
        guard hub != directoryHub, hub.isEmpty || enabledDirectoryHubs.contains(hub) else { return }
        directoryHub = hub
        refreshDirectoryViews()
        if directoryVisible { queryDirectory() }
    }

    func clearDirectoryActionError() {
        guard directoryActionOwner?.op != "read_activity_message", directoryActionOwner?.op != "copy_activity_message" else { return }
        directoryActionNotice = nil
        updateDirectoryWarnings()
    }

    func showDirectoryActionError(_ message: String) {
        directoryActionNotice = .init(message)
        updateDirectoryWarnings()
    }

    enum DirectoryActionOutcome { case committed, rejected, timedOut }

    func settleDirectoryAction(request: String, operation: String?, outcome: DirectoryActionOutcome, message: String?) -> Bool {
        // A later copy or read may own the banner without settling an earlier delete.
        let owner = request == latestDirectoryActionRequestId ? directoryActionOwner : nil
        let bulk = request == pendingBulkActivityRequest
        let deletion = pendingActivityDeletions[request]
        guard let expected = owner?.op ?? deletion?.target.operation ?? (bulk ? ActivityBulkIntent.markRead.operation : nil),
              operation == nil || operation == expected else { return false }
        if deletion != nil {
            switch outcome {
            case .timedOut:
                pendingActivityDeletions[request]?.phase = .awaitingRefresh(minQuerySeq: directoryQueryState.attempt.nextQuerySeq)
            case .committed, .rejected:
                // Retire the pre-commit snapshot before any repaint can fetch a removed row.
                if outcome == .committed {
                    let projectedOffset = activityProjection.activityOffset
                    activitySnapshot = nil
                    // Losing the snapshot must not downgrade modern row ACKs.
                    activityProjection.activityOffset = projectedOffset
                }
                pendingActivityDeletions.removeValue(forKey: request)
            }
        }
        if bulk, outcome != .timedOut {
            if outcome == .committed, deletion == nil, activityProjection.activityOffset != nil {
                // Retire the consumed Mark All Read token. Clear History owns
                // a distinct confirmation; the daemon revalidates its fence.
                activityProjection.protectedBulk?.mark_read_snapshot = nil
            }
            pendingBulkActivityRequest = nil
        }
        if let owner {
            if outcome != .timedOut { directoryActionOwner = nil }
            if owner.op == "read_activity_message" || owner.op == "copy_activity_message" {
                if let item = selectedActivity { workspaceView?.reader.setTransferNotice(message, for: item.activityIdentity) }
                refreshMessageReader()
            } else {
                directoryActionNotice = message.map { .init($0, owner: owner, advisory: outcome == .committed) }
                updateDirectoryWarnings()
            }
        }
        if deletion != nil { refreshMessageReader() }
        if deletion != nil, outcome == .rejected { loadVisibleActivityBody() }
        if bulk || (deletion != nil && outcome != .rejected) {
            if directoryVisible, activeDirectoryMode == .activity { queryDirectory() }
            else { directoryDirty = true }
        }
        return true
    }

    var currentDirectoryQueryNotice: Diagnostic? {
        guard let notice = directoryQueryState.notice, let owner = directoryQueryState.owner,
              notice.owner?.scope == owner.scope else { return nil }
        return notice
    }

    func settleDirectoryQueryFailure(_ message: String?, request: String?) -> Bool {
        guard let owner = directoryQueryState.owner, owner.scope == .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration),
              request == owner.requestID || (request == nil && activeDirectoryMode == .directory),
              let message, !message.isEmpty else { return false }
        if let request, workspaceView?.activityContinuationRequest == request {
            guard !directoryQueryState.attempt.canProject(request) else { return false }
            // A continuation depends on the old page token. Reopen at the
            // first page, once, whether the token or the reply became unusable.
            activitySnapshot = nil
            serverActivityFilter = nil
            queryDirectory(activityOffset: 0)
            updateDirectoryFacetStyles()
            return true
        }
        directoryQueryState.synchronized = false
        updateActionBanner(message, owner: owner)
        if activeDirectoryMode == .activity {
            if let bulk = directoryFacetControls["activity_list_actions"] { updateActivityBulkMenu(bulk) }
            refreshMessageReader()
        }
        return true
    }

    func invalidateDirectoryAuthority(_ hub: String) {
        let watched = directoryWatch.includes(hub)
        // Fence the open draft even if live Hub metadata has not caught up to Settings.
        if composerState.draft?.hub == hub {
            composerState.draft?.authority = nil
            layoutComposer()
        }
        func belongs(_ peer: RemotePeer) -> Bool { peer.hub == hub || (peer.hub == nil && peer.scoped_id.hasPrefix(hub + ":")) }
        for peer in directoryAllPeers where belongs(peer) { feedback.expire(peer.copyFeedbackKey) }
        for item in activityAllItems where item.hub == hub { feedback.expire(item.copyFeedbackKey) }
        directoryAllPeers.removeAll(where: belongs)
        directoryFilteredPeers.removeAll(where: belongs)
        refreshDirectoryRenameSheet()
        activityAllItems.removeAll { $0.hub == hub }
        // The mounted array is also the pre-image for table selection and
        // scroll anchors. Let the normal render retire its removed rows.
        if watched && (serverDirectoryHub == hub || serverDirectoryHub.isEmpty) {
            // Do not recapture the revoked Directory viewport on the next render.
            // Inbox has its own selection and scroll anchor across Hub changes.
            directoryViewports[.directory] = nil
            if mountedDirectoryMode == .directory { mountedDirectoryMode = nil }
            directoryProjectionRevision = nil
            directoryMatchedCount = directoryAllPeers.count
            scopedDirectoryOnlineCount = directoryAllPeers.count
            directoryWarnings = []
            directoryWarningKinds = [:]
        }
        if serverActivityHub.isEmpty || serverActivityHub == hub {
            serverActivityFilter = nil
            activitySnapshot = nil
            activityTotal = nil
            activityUnreadCount = activityAllItems.count(where: \.unread)
        }
        guard watched else { return }
        // Unscoped sheets and bulk Activity context still expire across All Hubs.
        // Rename only owns its sheet and the authority of its destination Hub.
        // Bound sheets revalidate after the entire projection and visit reset,
        // so cleanup cannot erase the stale-target notice.
        if directoryRenameSheet == nil && confirmationSheet?.binding == nil { dismissDirectorySheet() }
        directoryDirty = true
        let activityInOtherScope = activeDirectoryMode == .activity && directoryHub != hub
        if !activityInOtherScope {
            endDirectoryVisit() // Also retires the visit's local candidates and count.
        } else {
            // Retire old requests/controls but retain the mounted pre-image so
            // surviving Activity rows keep their selected identity and anchor.
            directoryProjectionRevision = nil
            directoryVisitGeneration += 1
            workspaceView?.activityContinuationRequest = nil
            directoryQueryState.owner = nil
            directoryQueryState.synchronized = false
            directoryQueryState.notice = nil
            if selectedActivity?.hub == hub { resetActivitySelection(); exitActivityReader() }
        }
    }

    var directoryResultsUsable: Bool { directoryActionsAvailable && currentDirectoryQueryNotice == nil }
    var activityResultsUsable: Bool { matchesActivityProjection && currentDirectoryQueryNotice == nil }

    struct NetworkCoverage {
        var status: DirectoryCoverage.Status
        var failedHubs: [String] = []
        var statuses: Set<DirectoryCoverage.Status> = []
        var detail: String?
    }

    var networkCoverage: NetworkCoverage? {
        guard activeDirectoryMode == .directory, matchesDirectoryProjection, currentDirectoryQueryNotice == nil else { return nil }
        guard let coverage = directoryQueryState.coverage else {
            // Older daemons provide opaque warnings and, optionally, typed kinds keyed by Hub.
            let blocked = hubs.filter { $0.enabled && (directoryHub.isEmpty || $0.name == directoryHub) && $0.readiness.recovery != nil }
            let kinds = Set(directoryWarningKinds.values.compactMap(DirectoryCoverage.Status.init(rawValue:)))
            let statuses = kinds.isEmpty ? Set(blocked.map { $0.readiness.requiresAuthentication ? .auth_required : .unavailable }) : kinds
            return .init(status: directoryWarnings.isEmpty && blocked.isEmpty ? .ok : .partial,
                         failedHubs: blocked.map(\.name), statuses: statuses,
                         detail: directoryWarnings.isEmpty ? nil : directoryWarnings.joined(separator: "\n"))
        }
        switch coverage.scope.constraint {
        case .unknown: return .init(status: .unknown, detail: coverage.outcome.detail)
        case .conflict: return .init(status: .conflict, detail: coverage.outcome.detail)
        case .resolved: break
        }
        let searched = Set(coverage.scope.searched_hubs)
        let byHub = Dictionary(coverage.hubs.map { ($0.hub, $0) }, uniquingKeysWith: { _, last in last })
        let failures = coverage.scope.hubs.compactMap { hub -> DirectoryCoverage.HubOutcome? in
            if let outcome = byHub[hub], outcome.status != .ok { return outcome }
            return searched.contains(hub) ? nil : .init(hub: hub, status: .unknown, detail: nil)
        }
        let details = failures.map { "\($0.hub): \($0.detail ?? "Search coverage could not be verified.")" }
        let status: DirectoryCoverage.Status = failures.isEmpty ? coverage.outcome.status :
            coverage.outcome.status == .ok ? .partial : coverage.outcome.status
        let detail = ([coverage.outcome.detail].compactMap { $0 } + details).joined(separator: "\n")
        return .init(status: status, failedHubs: failures.map(\.hub), statuses: Set(failures.map(\.status)),
                     detail: detail.isEmpty ? nil : detail)
    }

    func networkTitle(_ coverage: NetworkCoverage) -> String? {
        switch coverage.status {
        case .ok: return nil
        case .unknown: return "The search Hub could not be resolved."
        case .conflict: return "The search Hub conflicts with the selected Hub."
        case .missing_slot: return "The configured Hub has no active connection slot."
        case .auth_required: return "Some Hubs require authentication. Results may be incomplete."
        case .unavailable, .partial:
            if coverage.statuses == [.auth_required] { return "Some Hubs require authentication. Results may be incomplete." }
            if coverage.statuses == [.unavailable] { return "Some Hubs are unavailable. Results may be incomplete." }
            if coverage.statuses.contains(.auth_required) {
                return "Some Hubs are unavailable or require authentication. Results may be incomplete."
            }
            return "Some Hubs could not be searched. Results may be incomplete."
        }
    }

    func queryDirectory(op: String = "query_directory", activityOffset: UInt64? = nil) {
        revalidateConfirmationSheet(for: directoryPanel)
        let directoryRequestId = UUID().uuidString
        directoryQueryState.owner = bannerOwner(surface: .directory, op: op, hub: directoryHub,
                                          requestID: directoryRequestId, inlineTarget: .directoryQuery)
        directoryQueryState.synchronized = false
        var fields: [String: Any] = ["op":op,"request_id":directoryRequestId,"hub":directoryHub,"query":directoryQuery,
            "scope":activeDirectoryScope.rawValue,"harness":directoryHarnessFilter.wireHarness,
            "harness_mode":directoryHarnessFilter.wireMode,"mode":activeDirectoryMode.rawValue,"filter":activeActivityFilter.rawValue]
        workspaceView?.activityContinuationRequest = nil
        if activeDirectoryMode == .activity, matchesActivityProjection,
           let offset = activityOffset ?? activityProjection.activityOffset, offset > 0, let snapshot = activitySnapshot {
            fields["activity_offset"] = offset
            fields["activity_snapshot"] = snapshot
            workspaceView?.activityContinuationRequest = directoryRequestId
        }
        layoutComposer()
        updateDirectoryActionAvailability()
        emit(fields)
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
    }

    func updateDirectoryQuery(_ query: String) {
        if !query.utf8.elementsEqual(directoryQuery.utf8) {
            directoryQuery = query
            // Keep the last daemon rows mounted; a draft query cannot change the result set.
            updateDirectoryEmptyState()
            updateDirectoryFacetStyles()
        }
        // A same-query refresh still needs a new receipt, not a new scope.
        queryDirectory()
    }
}
