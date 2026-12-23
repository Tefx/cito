import AppKit

extension Companion {
    private var dockedDirectoryPeer: RemotePeer? {
        guard directoryResultsUsable, let peer = selectedDirectoryPeer, canMessageDirectoryPeer(peer),
              let hub = hubs.first(where: { $0.name == peer.hub && $0.enabled }), hub.readiness == .connected else { return nil }
        return peer
    }

    func focusDirectoryComposer() {
        guard dockedDirectoryPeer != nil, !draftEditFenceActive, !activityClearConfirm else { return }
        updateDirectoryWarnings()
        guard let field = composerInputField, field.isEditable, !field.isHiddenOrHasHiddenAncestor else { return }
        field.scrollToVisible(field.bounds)
        directoryPanel?.focusIfAvailable(field)
    }

    // Capture the dock recipient when the first edit lands. Browsing alone
    // never creates a draft or changes an existing draft's destination.
    func captureDockedComposerDraft() {
        guard composerState.draft == nil, !composerDraftText.isEmpty, let peer = dockedDirectoryPeer,
              let hub = hubs.first(where: { $0.name == peer.hub && $0.enabled }) else { return }
        composerAttempts.draftGeneration += 1
        composerState = .open(.init(target: peer.scoped_id, hub: hub.name, replyIdentity: nil,
            displayTarget: peer.display_address, acknowledgeReply: false, authority: hub))
    }

    func layoutComposerDock(x: CGFloat, y: CGFloat, width: CGFloat, cap: CGFloat) {
        guard let scroll = workspaceView?.composerScroll, let bar = directoryComposerBar else { return }
        let wasHidden = scroll.isHidden
        let wasAtTop = scroll.documentVisibleRect.maxY >= bar.bounds.maxY - 1
        let initialHeight = min(cap, bar.frame.height)
        scroll.frame = NSRect(x: x, y: y, width: width, height: initialHeight)
        scroll.tile()
        layoutComposer()
        scroll.isHidden = bar.isHidden
        guard !bar.isHidden else { return }
        scroll.frame.size.height = min(cap, bar.frame.height)
        if wasHidden || wasAtTop {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: max(0, bar.frame.height - scroll.contentSize.height)))
            scroll.reflectScrolledClipView(scroll.contentView)
        }
    }

    func layoutComposer() {
        guard let bar = directoryComposerBar, let target = composerTargetPill, let destination = target.superview,
              let input = composerInputField as? DirectoryComposerField, let send = composerSendButton,
              let cancel = workspaceView?.cancelComposer, let compose = workspaceView?.focusComposer else { return }
        let documentWidth = max(1, workspaceView?.composerScroll.viewportWidth ?? bar.frame.width)
        if bar.frame.width != documentWidth { bar.setFrameSize(NSSize(width: documentWidth, height: bar.frame.height)) }
        let draft = composerState.draft
        let idle = draft == nil ? dockedDirectoryPeer : nil
        bar.isHidden = draft == nil && idle == nil
        guard !bar.isHidden else { return }
        let canEdit = !draftEditFenceActive
        let fromDirectory = activeDirectoryMode == .directory
        cancel.isHidden = draft == nil
        cancel.isEnabled = canEdit
        compose.isHidden = idle == nil
        compose.isEnabled = canEdit
        compose.identifier = idle.map { .init("msg_dir:\($0.directoryControlID)") }
        let cancelTitle = draft?.replySignalId == nil ? "Close" : "Cancel"
        if cancel.label.stringValue != cancelTitle {
            cancel.clearFeedback(title: cancelTitle, accessibilityLabel: cancelTitle)
        }
        cancel.toolTip=composerReplySignalId == nil ? "Close draft (Esc)" : "Cancel reply (Esc)"
        let availabilityError = composerAvailabilityError(at: composerNow())
        if pendingComposer == nil {
            let checking = availabilityError == nil && checkingComposerSendStatus
            let title = checking ? "Check Send Status" : (fromDirectory ? "Send" : "Send ⏎")
            if send.label.stringValue != title { send.clearFeedback(title: title, accessibilityLabel: title) }
        }
        let authorityChanged = draft.map { draft in
            draft.authority?.sharesChannelAuthority(with: hubs.first { $0.name == draft.hub && $0.enabled }) != true
        } ?? false
        if authorityChanged, input.currentEditor() != nil { directoryPanel?.makeFirstResponder(nil) }
        if input.isHidden != authorityChanged { input.isHidden = authorityChanged }
        if input.isEditable != (!authorityChanged && canEdit) { input.isEditable = !authorityChanged && canEdit }
        let otherReply = draft?.replySignalId != nil && !composerRepliesToSelection
        let otherPeer = draft.map { draft in
            fromDirectory && hasUnsavedComposerText &&
                (selectedDirectoryPeer?.hub != draft.hub || selectedDirectoryPeer?.scoped_id.utf8.elementsEqual(draft.target.utf8) != true)
        } ?? false
        let error = availabilityError ?? draft?.error ?? ""
        let pinned = otherReply && error.isEmpty ? "This reply belongs to a different message. The destination has not changed." :
            (otherPeer ? "This draft is still addressed to the original recipient." : "")
        let message = [pinned, error].filter { !$0.isEmpty }.joined(separator: " ")
        let recipient = draft?.displayTarget ?? idle?.display_address ?? ""
        let hub = draft?.hub ?? idle?.hub ?? ""
        let shown = enabledDirectoryHubs.count > 1 && !hub.isEmpty && !recipient.hasPrefix("\(hub):") ? "\(hub): \(recipient)" : recipient
        let destinationText = (draft?.replySignalId == nil ? "To: " : "Reply to: ") + shown
        if composerTargetLabel?.stringValue != destinationText { composerTargetLabel?.stringValue = destinationText }
        composerTargetLabel?.maximumNumberOfLines = 0
        composerTargetLabel?.lineBreakMode = .byCharWrapping
        composerTargetLabel?.toolTip = shown
        target.setAccessibilityLabel(destinationText)
        target.toolTip = shown
        composerErrorLabel?.textColor = error.isEmpty ? CitoPalette.secondaryText : CitoPalette.dangerText
        let left = CitoMetrics.sectionGap, right = CitoMetrics.groupGap, gap = CitoMetrics.relatedGap
        let width = max(0, documentWidth - left - right)
        let detailHeight = message.isEmpty ? 0 : min(34, max(22, measureWrappedHeight(message, width: width,
            font: composerErrorLabel?.font ?? .systemFont(ofSize: CitoMetrics.supportingText))))
        let y = gap + (detailHeight == 0 ? 0 : detailHeight + CitoMetrics.inlineGap)
        let sendWidth = send.reservedWidth
        let inputWidth = max(0, width - sendWidth - gap)
        let inputHeight = input.isHidden ? 28 : input.draftHeight(forWidth: inputWidth)
        // Resizing the active AppKit editor is safe; bouncing it through a
        // temporary single-line frame on every projection is not necessary.
        let inputFrame = NSRect(x: left, y: y, width: inputWidth, height: inputHeight)
        if input.frame != inputFrame { input.frame = inputFrame }
        send.frame = NSRect(x: left + inputWidth + gap, y: y + (inputHeight - 24) / 2, width: sendWidth, height: 24)
        send.layoutContents()
        let destinationY = y + inputHeight + gap
        let inset = CitoMetrics.relatedGap
        let actionWidth = [compose, cancel].filter { !$0.isHidden }.reduce(CGFloat(0)) { $0 + $1.reservedWidth + gap }
        let labelWidth = max(1, width - actionWidth - 2 * inset)
        let labelHeight = composerTargetLabel?.measuredHeight(forWidth: labelWidth) ?? 0
        let destinationHeight = max(24, labelHeight + 2 * CitoMetrics.relatedGap)
        destination.frame = NSRect(x: 0, y: destinationY, width: documentWidth, height: destinationHeight)
        target.frame.size.height = destinationHeight
        layoutBar(in: destination, insetLeft: left, insetRight: right, y: 0, height: destinationHeight, spacing: gap,
                  flexible: target, trailing: [compose, cancel])
        composerTargetLabel?.frame = NSRect(x: inset, y: floor((destinationHeight - labelHeight) / 2),
                                            width: labelWidth, height: labelHeight)
        let height = destinationY + destinationHeight + gap
        if bar.frame.height != height || bar.frame.width != documentWidth {
            bar.setFrameSize(NSSize(width: documentWidth, height: height))
        }
        if let field = composerErrorLabel {
            field.stringValue = message
            field.toolTip = message
            field.isHidden = message.isEmpty
            layoutWorkspaceDiagnostic(field, text: message, in: bar, y: gap, height: detailHeight, trailing: [])
        }
        if pendingComposer == nil {
            send.isEnabled = draft != nil && canEdit && availabilityError == nil
            send.toolTip = availabilityError ?? (checkingComposerSendStatus ? "Check Send Status" : "Send message")
        }
    }
    func setComposerStatus(_ message: String) {
        composerState.draft?.error = message
        layoutComposer()
        updateDirectoryWarnings()
    }

    func showComposerDirectoryNotice(_ message: String, owner: DiagnosticOwner, advisory: Bool = false) {
        updateActionBanner(message, owner: owner, advisory: advisory)
    }

    func showComposerFailure(_ error: String?, owner: DiagnosticOwner) {
        if composerState.draft != nil {
            setComposerStatus(error ?? "Send failed. Your draft is preserved.")
        } else {
            showComposerDirectoryNotice(error ?? "Send failed.", owner: owner)
        }
    }

    @discardableResult
    func openComposer(target: String, hub: String = "", reply: ActivityIdentity? = nil, displayTarget: String? = nil, acknowledgeReply: Bool = false) -> Bool {
        guard !draftEditFenceActive, !activityClearConfirm else { return false }
        let targetHub = hub.isEmpty ? (directoryHub.isEmpty ? resolvedDefaultHub(requireEnabled: true) ?? effectiveTargetHub : directoryHub) : hub
        let sameDraft = composerState.draft.map { draft in
            guard targetHub == draft.hub && reply == draft.replyIdentity else { return false }
            return reply != nil ? Self.sameReplyTarget(target, draft.target, in: targetHub) : target == draft.target
        } == true
        if composerState.draft != nil, !sameDraft, hasUnsavedComposerText {
            setComposerStatus("Send or press Esc to discard your current draft first.")
            if composerInputField?.currentEditor() == nil { directoryPanel?.makeFirstResponder(composerInputField) }
            return false
        }
        ensureDirectoryPanel()
        let display = (displayTarget?.isEmpty == false ? displayTarget : nil) ?? target
        if sameDraft {
            composerState.draft?.displayTarget = display
            composerState.draft?.error = ""
        } else {
            composerAttempts.draftGeneration += 1
            composerState = .open(.init(target: target, hub: targetHub, replyIdentity: reply,
                                        displayTarget: display, acknowledgeReply: acknowledgeReply,
                                        authority: hubs.first { $0.name == targetHub && $0.enabled }))
        }
        updateComposerTargetPresentation()
        refreshMessageReader()
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        directoryScrollView?.layoutSubtreeIfNeeded()
        if let table = directoryTableView, let row = selectedDirectoryTableRow, row < table.numberOfRows { table.scrollRowToVisible(row) }
        if let window = directoryPanel, let field = composerInputField, !field.isHidden, field.currentEditor() == nil {
            window.makeFirstResponder(field)
        }
        updateDirectoryShortcuts()
        return true
    }

    func updateComposerTargetPresentation() { layoutComposer() }

    static let composerAuthorityRecovery = "The Hub or signed-in account changed. Check Hub access in Settings. Your draft is preserved."

    private func composerAvailabilityError(at now: Date) -> String? {
        guard let draft = composerState.draft else { return nil }
        if composerAttempts.awaitingAuthority.contains(draft.hub) { return Self.composerAuthorityRecovery }
        guard let hub = hubs.first(where: { $0.name == draft.hub && $0.enabled }) else {
            return "This draft’s Hub is no longer available. Your draft is preserved."
        }
        guard draft.authority?.sharesChannelAuthority(with: hub) == true else {
            return Self.composerAuthorityRecovery
        }
        switch draft.intent.publication {
        case .accepted: return "Message accepted. Edit the draft to send a new message."
        case .unresolved(_, let since) where pendingComposer == nil:
            guard since <= now, now < since.addingTimeInterval(ComposerDraft.Intent.protectionWindow) else {
                return "Retry protection expired. \(Self.unknownSendRisk) Edit the draft to send a new message."
            }
            guard supportsComposerReconciliation, hub.authority_epoch != nil, hub.authenticatedPrincipal != nil else {
                return "Send outcome unknown. This daemon cannot verify it. \(Self.unknownSendRisk) Edit the draft to send a new message."
            }
        default: break
        }
        if hub.readiness.requiresAuthentication { return "Restore access to this Hub to send. Your draft is preserved." }
        if hub.readiness != .connected { return "Reconnect to this Hub to send. Your draft is preserved." }
        return nil
    }

    private static let unknownSendRisk = "Sending again may duplicate the message. Check Activity, but not seeing the message there does not prove it was not sent."

    func composerDraftEdited() {
        guard let draft = composerState.draft else { return }
        let editor = composerInputField?.currentEditor() as? NSTextView
        guard editor?.hasMarkedText() != true else { return }
        let text = composerDraftText
        if activeDirectoryMode == .directory, text.isEmpty, draft.replyIdentity == nil,
           !draft.intent.isUnresolved, pendingComposer == nil, dockedDirectoryPeer != nil {
            composerState = .closed
            return
        }
        if text.trimmedWhitespace.utf8.elementsEqual(draft.intent.text.trimmedWhitespace.utf8) {
            composerState.draft?.intent.text = text
            if case .accepted = draft.intent.publication {
                let focused = directoryPanel?.firstResponder
                closeComposer(restoringFocus: focused === editor || focused === composerInputField || focused === composerSendButton)
            }
            return
        }
        composerExpiryTimer?.invalidate()
        composerState.draft?.intent = .init(text: text)
        composerState.draft?.error = ""
    }

    func closeComposer(restoringFocus: Bool = true) {
        // Keep the entire pending-send snapshot until its result, even after Cancel.
        composerExpiryTimer?.invalidate()
        composerState = .closed
        composerInputField?.stringValue = ""
        layoutComposer()
        refreshMessageReader()
        updateDirectoryShortcuts()
        updateDirectoryWarnings()
        guard restoringFocus else { return }
        if showingCompactReader { directoryPanel?.focusIfAvailable(workspaceView?.reader.back) }
        else if showingCompactInspector { directoryPanel?.focusIfAvailable(workspaceView?.inspector.back) }
        else { directoryPanel?.focusIfAvailable(directoryTableView) }
        updateDirectoryShortcuts()
    }

    var hasUnsavedComposerText: Bool {
        pendingComposer != nil || composerState.draft?.intent.isUnresolved == true || !composerDraftText.isEmpty ||
            (composerInputField?.currentEditor() as? NSTextInputClient)?.hasMarkedText() == true
    }

    func submitComposer() {
        guard !activityClearConfirm, !draftEditFenceActive, pendingComposer == nil,
              (composerInputField?.currentEditor() as? NSTextInputClient)?.hasMarkedText() != true else { return }
        composerDraftEdited()
        let now = composerNow()
        guard var submission = composerState.draft, let authority = submission.authority, composerAvailabilityError(at: now) == nil else {
            layoutComposer()
            updateDirectoryWarnings()
            return
        }
        let draft = composerDraftText
        let text = draft.trimmedWhitespace
        guard !text.isEmpty else {
            setComposerStatus("Enter a message to send.")
            return
        }
        // Match the daemon's Unicode code-point limit, including combining scalars.
        guard text.unicodeScalars.count <= 65_536 else {
            setComposerStatus("Message exceeds maximum length")
            return
        }
        let requestId = UUID().uuidString
        var action: [String: Any] = [
            "op": "send_signal",
            "to": submission.target,
            "message": text,
            "request_id": requestId,
            "idempotency_key": submission.intent.key
        ]
        if !submission.hub.isEmpty { action["hub"] = submission.hub }
        // Older daemons project Hub identity but reject both composer-only arguments.
        if supportsComposerReconciliation, let epoch = authority.authority_epoch, let principal = authority.authenticatedPrincipal {
            action["expected_authority"] = ["epoch": epoch, "endpoint": authority.resolvedEndpoint,
                                            "auth_mode": authority.auth_mode, "principal_id": principal] as [String: Any]
            if submission.intent.isUnresolved { action["reconcile_only"] = true }
        }
        var replyAck: PendingComposerSend.ReplyAck?
        if let reply = submission.replyIdentity, !reply.signalID.isEmpty {
            let current = activityAllItems.first { $0.activityIdentity == reply }
            if let current, !Self.sameReplyTarget(current.replyTarget, submission.target, in: reply.hub) {
                setComposerStatus("This message’s reply route is no longer available. Your draft is preserved.")
                return
            }
            if submission.acknowledgeReply, let current, current.isUnreadHuman {
                replyAck = .init(identity: reply, listenerID: current.listener_id, target: submission.target,
                                 rowGeneration: submission.replyRowGeneration)
            }
            action["in_reply_to"] = reply.hub.isEmpty ? reply.signalID : "\(reply.hub):\(reply.signalID)"
            action["parent_seq"] = reply.seq
        }
        guard let data = try? JSONSerialization.data(withJSONObject: action, options: [.sortedKeys]), data.count <= 1_048_576 else {
            setComposerStatus("Message is too large to send")
            return
        }
        let owner = bannerOwner(surface: .directory, op: "send_signal", hub: submission.hub,
                                requestID: requestId, inlineTarget: .directoryAction)
        switch submission.intent.publication {
        case .accepted: return
        case .unresolved(let requests, let since):
            submission.intent.publication = .unresolved(requests: requests.union([requestId]), since: since)
        case .fresh:
            submission.intent.publication = .unresolved(requests: [requestId], since: now)
            // The timer refreshes idle controls. Admission always checks the clock independently.
            let timer = Timer(timeInterval: ComposerDraft.Intent.protectionWindow, repeats: false) { [weak self] _ in
                self?.layoutComposer()
                self?.updateDirectoryWarnings()
            }
            composerExpiryTimer = timer
            RunLoop.main.add(timer, forMode: .common)
        }
        composerState.draft = submission
        pendingComposer = PendingComposerSend(intent: submission.intent, owner: owner, replyAck: replyAck,
                                             authority: authority, scopeRevision: workspaceNavigation.scopeRevision,
                                             draftGeneration: composerAttempts.draftGeneration)
        setComposerStatus("")
        emit(action)
    }
}
