import AppKit
import ApplicationServices
import CoreFoundation
import Foundation
import SwiftUI
import Vision

@MainActor
private final class StoreFixture {
    var now = Date(timeIntervalSince1970: 10_000)
    var written: [OutboundRequest.Prepared] = []
    private lazy var pipe = Pipe()
    private lazy var transport = Transport(output: pipe.fileHandleForWriting)
    var browserOpener: AppStore.BrowserOpener?
    lazy var app = AppStore(now: { [unowned self] in now }, writer: { [weak self] request, _, _ in self?.written.append(request) },
                            browserOpener: browserOpener)

    func action(_ op: OutboundOp, line: UInt = #line) throws -> [String: Any] {
        guard !written.isEmpty else { throw TestFailure(description: "line \(line): No outbound \(op.rawValue)") }
        transport.write(written.removeFirst())
        let data = pipe.fileHandleForReading.availableData
        let fields = try JSONSerialization.jsonObject(with: data) as? [String: Any] ?? [:]
        try expect(fields["op"] as? String == op.rawValue, "Expected \(op.rawValue), got \(fields["op"] ?? "unknown")")
        return fields
    }

    func receive(_ op: IncomingFrame.Op, _ fields: [String: Any] = [:]) throws {
        var json = fields
        json["op"] = op.rawValue
        let envelope = try decode(IncomingFrame.Envelope.self, json)
        try expect(envelope.frame != nil, "Malformed fixture for \(op)")
        app.receive(envelope)
    }

    func snapshot(hubs: [[String: Any]] = [storeHub()], fields: [String: Any] = [:]) throws {
        try receive(.state, ["hubs": hubs, "listeners": [], "composer_reconcile_only": true].merging(fields) { _, new in new })
    }

    func directory(_ action: [String: Any], fields: [String: Any] = [:]) throws {
        let selectors = action.filter { ["request_id", "hub", "query", "scope", "harness", "harness_mode"].contains($0.key) }
        try receive(.directory, selectors.merging(["peers": []]) { _, new in new }.merging(fields) { _, new in new })
    }

    func activityPage(_ action: [String: Any], rows: [[String: Any]]) -> [String: Any] {
        ["activity": rows, "activity_hub": action["hub"] ?? "", "activity_filter": action["filter"] ?? "me",
         "activity_query": action["query"] ?? "", "activity_offset": action["activity_offset"] ?? 0,
         "activity_snapshot": "page-token", "unread_count": 8, "activity_unread_count": 1]
    }

    func activity(_ action: [String: Any], rows: [[String: Any]], fields: [String: Any] = [:]) throws {
        try directory(action, fields: activityPage(action, rows: rows).merging(fields) { _, new in new })
    }
}

private func storeAuthority(_ name: String = "work") -> [String: Any] {
    ["hub": name, "endpoint": "https://\(name).example.com", "auth_mode": "oidc", "epoch": 7, "principal_id": "alice", "instance": "slot"]
}

func storeHub(_ name: String = "work", _ extra: [String: Any] = [:]) -> [String: Any] {
    ["name": name, "enabled": true, "is_default": name == "work", "status": "connected", "url": "https://\(name).example.com",
     "auth_mode": "oidc", "user": "alice", "principal_id": "alice", "authority_epoch": 7, "can_manage_trust": true,
     "profile_generation": "profile-\(name)", "action_authority": storeAuthority(name)].merging(extra) { _, new in new }
}

private func storePeer(_ id: String, host: String = "desktop", hub: String = "work", own: Bool = true) -> [String: Any] {
    ["hub": hub, "listener_id": "listener-\(id)", "scoped_id": "\(hub):\(id)", "session_id": id,
     "user": "alice", "host_name": "\(host).local", "host_id": host, "harness": "agent",
     "display_address": "legacy-\(id)", "copy_address": "canonical-\(id)", "title": "Project", "about": "Daemon ranked snippet",
     "cwd": "/workspace/project", "repo": "acme/service", "branch": "review", "is_self_principal": own]
}

private func storeRow(_ id: String = "signal", seq: Int = 7, outbound: Bool = false) -> [String: Any] {
    ["hub": "work", "listener_id": "inbox", "signal_id": id, "seq": seq, "from_user": "bob", "from_host_name": "desktop",
     "target_harness": "human", "target_title": "Inbox", "message": "  Raw **message**\r\n", "outbound": outbound,
     "created_at": "2030-01-01T00:00:00Z", "unread": true, "row_generation": "generation-\(seq)",
     "can_reply": true, "from_scoped_id": "work:sender", "from_display_address": "@bob"]
}

private func storeUpdate(_ token: String, owner: String = "standalone_managed", availability: String = "available") -> [String: Any] {
    ["install_ownership": owner, "current_version": "0.34.1", "latest_version": "0.34.2", "state": availability,
     "major_jump": false, "progress": "staged", "restart_request": token]
}

private func storeSettings(hub: String = "work", channels: [[String: Any]] = [], host: [String: Any]? = nil,
                           hubs: [[String: Any]] = [storeHub()], name: [String: Any]? = nil) -> [String: Any] {
    var result: [String: Any] = ["apps": [], "hubs": hubs, "launch_at_login": false, "settings_hub": hub,
                                  "channels": channels, "channel_inventory_status": "current",
                                  "host_hub": host ?? ["enabled": true, "running": true, "port": 4310, "endpoint_url": "https://work.example.com", "token": "", "invite_command": ""]]
    result["host_name"] = name
    return result
}

@MainActor
private func composerStore() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    try expect(workspace.openComposer(hub: "work", target: "work:target", display: "Original"))
    workspace.editComposer("  Keep the draft  ")
    try expect(!workspace.openComposer(hub: "personal", target: "personal:other", display: "Other"))
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    try expect(workspace.draft?.text == "  Keep the draft  " && workspace.draft?.pin.target == "work:target")
    let start = f.now
    workspace.sendComposer()
    let first = try f.action(.sendSignal)
    try expect(first["message"] as? String == "Keep the draft" && first["expected_authority"] != nil && first["reconcile_only"] == nil)
    try f.receive(.state, ["request_id": first["request_id"]!, "source_op": "send_signal", "committed": true])
    try expect(workspace.composerStatus == .sending && workspace.lastSent == nil)
    f.now = start + 120
    workspace.expireComposer()
    try expect(workspace.composerStatus == .checkSendStatus && workspace.sendProtectionDeadline == start + 1800)
    f.now = start + 1680
    try expect(!workspace.sendProtectionExpired && workspace.composerVerificationNotice == "Delivery is unconfirmed.")
    try f.snapshot(hubs: [storeHub(), storeHub("personal")], fields: ["composer_reconcile_only": false])
    try expect(f.written.isEmpty)
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    let lookup = try f.action(.sendSignal)
    try expect(workspace.composerStatus == .checkSendStatus && workspace.composerVerificationNotice == "Delivery is unconfirmed.")
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    try expect(f.written.isEmpty, "Snapshot burst duplicated a pending lookup")
    try expect(lookup["reconcile_only"] as? Bool == true && lookup["idempotency_key"] as? String == first["idempotency_key"] as? String)
    f.now = start + 1800
    try expect(workspace.sendProtectionExpired && workspace.sendProtectionDeadline == start + 1800)
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    try expect(f.written.isEmpty, "Lookup extended the original protection window")
    workspace.editComposer("Explicitly revised")
    workspace.sendComposer()
    let revised = try f.action(.sendSignal)
    try expect(revised["reconcile_only"] == nil && revised["idempotency_key"] as? String != first["idempotency_key"] as? String)
}

@MainActor
private func backgroundComposerSettlement() throws {
    for isReply in [false, true] {
        let f = StoreFixture(), store = isReply ? f.app.inbox : f.app.workspace
        try f.snapshot()
        if isReply {
            store.open(mode: .activity)
            try f.activity(f.action(.openDirectory), rows: [storeRow()])
            let parent = try store.activityRows.first.unwrap("Missing reply parent")
            store.selectActivity(.init(parent))
            store.reply(to: parent)
        } else {
            try expect(store.openComposer(hub: "work", target: "work:sender", display: "Editor"))
        }
        store.editComposer("Original draft")
        store.sendComposer()
        let send = try f.action(.sendSignal)
        try f.receive(.composerResult, ["request_id": send["request_id"]!, "hub": "work",
                                       "ok": false, "committed": false, "outcome_unknown": true])
        try f.snapshot()
        let first = try f.action(.sendSignal)
        try expect(first["reconcile_only"] as? Bool == true && first["idempotency_key"] as? String == send["idempotency_key"] as? String)
        try f.receive(.composerResult, ["request_id": first["request_id"]!, "hub": "work",
                                       "ok": false, "committed": false, "outcome_unknown": true])
        try f.snapshot()
        try expect(f.written.isEmpty && store.composerVerificationNotice == "Delivery is unconfirmed.")
        store.editComposer("New draft")
        f.now += 30
        try f.snapshot()
        let lookup = try f.action(.sendSignal)
        try expect(lookup["reconcile_only"] as? Bool == true && lookup["message"] as? String == "Original draft" &&
                   lookup["in_reply_to"] as? String == (isReply ? "work:signal" : nil))
        try f.receive(.composerResult, ["request_id": lookup["request_id"]!, "hub": "work",
                                       "signal_id": "work:sent", "ok": true, "committed": true, "receipt_authority": storeAuthority()])
        if isReply {
            let ack = try f.action(.ackSignals)
            try expect(ack["signal_id"] as? String == "signal" && ack["expected_row_generation"] as? String == "generation-7")
        }
        try expect(store.composerStatus == .ready && store.draft?.text == "New draft" && store.composerVerificationNotice == nil)
        try f.snapshot()
        try expect(f.written.isEmpty)
    }
}

@MainActor
private func sharedComposerSubmission() throws {
    for reply in [false, true] {
        let f = StoreFixture(), store = f.app.workspace
        try f.snapshot()
        if reply {
            store.open(mode: .activity)
            try f.activity(f.action(.openDirectory), rows: [storeRow()])
            let parent = try store.activityRows.first.unwrap("Missing reply parent")
            store.selectActivity(.init(parent))
            store.reply(to: parent)
        } else {
            try expect(store.openComposer(hub: "work", target: "work:sender", display: "@bob"))
        }
        store.editComposer("Draft")
        let draft = try store.draft.unwrap("Missing composer")
        let composer = QuickSearchComposer(store: store, app: f.app, draft: draft, browsingAway: false,
                                           windowHeight: 510, onEscape: store.requestComposerDismissal)
        let field = ComposerField.TextView(frame: .zero)
        field.setMarkedText("Draft", selectedRange: NSRange(location: 5, length: 0), replacementRange: NSRange(location: 0, length: 0))
        try expect(field.hasMarkedText())
        composer.submit(responder: field)
        try expect(f.written.isEmpty && store.draft?.text == "Draft")
        field.unmarkText()
        composer.submit(responder: field)
        let send = try f.action(.sendSignal)
        try expect(send["in_reply_to"] as? String == (reply ? "work:signal" : nil))
        f.now += 120
        store.expireComposer()
        composer.submit(responder: field)
        try expect(f.written.isEmpty && store.composerStatus == .checkSendStatus && store.draft?.text == "Draft")
        try f.snapshot()
        let lookup = try f.action(.sendSignal)
        try expect(lookup["reconcile_only"] as? Bool == true && lookup["idempotency_key"] as? String == send["idempotency_key"] as? String)
        f.now += 1680
        store.expireComposer()
        composer.submit(responder: field)
        try expect(f.written.isEmpty && store.composerStatus == .checkSendStatus && store.draft?.pin == draft.pin)
    }
}

private let listenerNotFound = "LISTENER_NOT_FOUND: Session is no longer listening"

private func composerNonCommit(request: String) -> [String: Any] {
    ["request_id": request, "source_op": "send_signal", "operation": "send_signal",
     "target": ["hub": "work", "to": "work:target"], "receipt_authority": storeAuthority(),
     "authority_changed": false, "ok": false, "committed": false, "outcome_unknown": false, "error": listenerNotFound]
}

@MainActor
private func composerRetriesDefiniteNonCommit() throws {
    for (startLookup, newerEdit) in [(false, false), (true, false), (true, true)] {
        let f = StoreFixture(), workspace = f.app.workspace
        try f.snapshot()
        try expect(workspace.openComposer(hub: "work", target: "work:target", display: "Target"))
        workspace.editComposer("Original draft")
        workspace.sendComposer()
        let first = try f.action(.sendSignal)
        var lateLookup: [String: Any]?
        if startLookup {
            f.now += ReceiptTracker.timeout
            try f.snapshot()
            let lookup = try f.action(.sendSignal)
            try expect(lookup["reconcile_only"] as? Bool == true && lookup["idempotency_key"] as? String == first["idempotency_key"] as? String)
            lateLookup = lookup
            f.now += 1 // Separate the old lookup and new publish deadlines.
        }
        let text = newerEdit ? "Newer draft" : "Original draft"
        if newerEdit { workspace.editComposer(text) }
        let firstID = try (first["request_id"] as? String).unwrap("Missing publish request ID")
        try f.receive(.composerResult, composerNonCommit(request: firstID))
        try expect(workspace.composerStatus == (newerEdit ? .ready : .retryable(listenerNotFound)) &&
                   workspace.sendProtectionDeadline == nil && workspace.draft?.text == text,
                   "Definitive rejection did not settle the original publish (lookup started: \(startLookup), newer edit: \(newerEdit))")
        try f.snapshot()
        try expect(f.written.isEmpty, "A rejected intent must not be looked up again")
        workspace.sendComposer()
        let retry = try f.action(.sendSignal)
        try expect(retry["message"] as? String == text && retry["reconcile_only"] == nil &&
                   retry["idempotency_key"] as? String != first["idempotency_key"] as? String)
        let deadline = workspace.sendProtectionDeadline
        if let lateLookup {
            let late: [String: Any] = ["request_id": lateLookup["request_id"]!, "source_op": "send_signal", "hub": "work",
                                       "ok": true, "committed": true, "signal_id": "work:old", "receipt_authority": storeAuthority()]
            if !newerEdit { try f.receive(.composerResult, late) }
            f.now += ReceiptTracker.timeout - 1
            workspace.expireComposer()
            if newerEdit { try f.receive(.composerResult, late) }
            try expect(workspace.composerStatus == .sending && workspace.draft?.text == text &&
                       workspace.sendProtectionDeadline == deadline && f.written.isEmpty,
                       "The old lookup receipt or deadline disturbed the new publish")
        }
        let retryID = try (retry["request_id"] as? String).unwrap("Missing retry request ID")
        var uncertain = composerNonCommit(request: retryID)
        uncertain["outcome_unknown"] = true
        try f.receive(.composerResult, uncertain)
        try expect(workspace.composerStatus == .checkSendStatus && workspace.sendProtectionDeadline == deadline)
        workspace.sendComposer()
        let lookup = try f.action(.sendSignal)
        try expect(lookup["reconcile_only"] as? Bool == true && lookup["idempotency_key"] as? String == retry["idempotency_key"] as? String)
    }
}

@MainActor
private func composerNonCommitAuthorityAndEvidence() throws {
    let authority = ControlFence(try decode(Hub.self, storeHub()))
    let replacement = ControlFence(try decode(Hub.self, storeHub("work", ["authority_epoch": 8,
        "action_authority": storeAuthority().merging(["epoch": 8]) { _, new in new }])))
    let now = Date(timeIntervalSince1970: 10_000)
    let pin = ComposerAttempts.Pin(editor: UUID(), authority: authority, target: "work:target", origin: .directory)
    let publish = "publish"
    func receipt(_ request: String, _ fields: [String: Any] = [:]) throws -> ReceiptEnvelope {
        try decode(ReceiptEnvelope.self, composerNonCommit(request: request).merging(["op": "composer_result"]) { _, new in new }
            .merging(fields) { _, new in new })
    }
    func start() throws -> (ComposerAttempts, ComposerAttempts.Draft?) {
        var attempts = ComposerAttempts(), draft = ComposerAttempts.Draft(pin: pin)
        attempts.edit(&draft, text: "Keep the draft")
        _ = try attempts.prepare(&draft, current: authority, supportsLookup: true, requestID: publish, now: now)
        return (attempts, draft)
    }

    for fields: [String: Any] in [["outcome_unknown": true], ["committed": NSNull()], ["op": "error"]] {
        var (attempts, draft) = try start()
        let result = attempts.receive(try receipt(publish, fields), current: authority, draft: &draft)
        try expect(result?.outcome == .unknown && draft?.protectionDeadline != nil && attempts.hub(for: publish) == "work")
    }

    var (attempts, draft) = try start()
    let next = now + ReceiptTracker.timeout
    _ = attempts.expire(draft: draft, now: next)
    let request = try (attempts.reconcile(current: { _ in authority }, now: next)?.request.requestID).unwrap("Missing background lookup")
    let stale = ["authority_changed": true, "origin_authority": storeAuthority(), "receipt_authority": NSNull()] as [String: Any]
    try expect(attempts.receive(try receipt(publish, stale), current: authority, draft: &draft) == nil &&
               attempts.receive(try receipt(publish), current: replacement, draft: &draft) == nil &&
               attempts.awaitingAuthority.isEmpty && attempts.nextDeadline == next + ReceiptTracker.timeout,
               "An older stale receipt disturbed the latest lookup")
    try expect(attempts.receive(try receipt(request), current: authority, draft: &draft)?.outcome == .unknown &&
               draft?.protectionDeadline != nil && attempts.hub(for: publish) == "work",
               "A read-only lookup cannot prove that publishing failed")
    let later = next + ReceiptTracker.timeout
    let latest = try (attempts.reconcile(current: { _ in authority }, now: later)?.request.requestID).unwrap("Missing subsequent lookup")
    try expect(attempts.receive(try receipt(request, stale), current: replacement, draft: &draft) == nil &&
               attempts.awaitingAuthority.isEmpty && attempts.nextDeadline == later + ReceiptTracker.timeout,
               "An older lookup failure must not revoke the newer request")
    try expect(attempts.receive(try receipt(publish), current: authority, draft: &draft)?.outcome == .rejected &&
               attempts.hub(for: request) == nil && attempts.hub(for: latest) == nil &&
               attempts.nextDeadline == nil && draft?.protectionDeadline == nil)

    (attempts, draft) = try start()
    try expect(attempts.receive(try receipt(publish, stale), current: replacement, draft: &draft)?.outcome == .authorityChanged &&
               attempts.awaitingAuthority.contains("work") && attempts.hub(for: publish) == nil && draft?.protectionDeadline != nil,
               "The current attempt must still fence a stale-authority settlement")
}

@MainActor
private func approvalOnlyAmbientWarning() throws {
    let f = StoreFixture(), app = f.app
    let hub = storeHub("work")
    try f.snapshot(hubs: [hub], fields: ["pending_approvals": [storeApproval(f, id: "offer", hub: "work", expires: 1)], "unread_count": 0])
    let warning = app.statusItemPresentation
    app.menu.chooseApproval(try app.pendingApprovals.first.unwrap("Missing offered approval").id)
    let chosen = app.menu.approvalChoice
    app.menu.needsYouExpanded = false
    try expect(warning.visualState == .warning && warning.badgeText == nil && warning.tooltip.contains("1 approval pending"))
    try expect(warning.tooltip.contains("Connected to 1 Hub") && !warning.tooltip.contains("connection needs attention"))
    try expect(AppShell.needsApprovalTimer(visible: true, approvals: app.approvals, now: f.now))
    try expect(!AppShell.needsApprovalTimer(visible: false, approvals: app.approvals, now: f.now))
    f.now += 1
    app.refreshApprovals()
    try expect(app.statusItemPresentation.visualState == .idle && !app.statusItemPresentation.tooltip.contains("approval"))
    try expect(!AppShell.needsApprovalTimer(visible: true, approvals: app.approvals, now: f.now))
    try expect(!AppShell.needsApprovalTimer(visible: true, approvals: .init(), now: f.now))
    try expect(app.menu.approvalChoice == chosen && !app.menu.needsYouExpanded, "A count transition must not reset Menu choices")
}

@MainActor
private func updateRecoveryKeepsKnownRelease() throws {
    let f = StoreFixture(), app = f.app, settings = app.settings
    _ = settings.openDiagnosticSheet(.updates)
    let available = storeUpdate("").merging(["progress": "idle"]) { _, next in next }
    let failed = available.merging(["progress": "failed", "error": "Operation failed."]) { _, next in next }
    try f.receive(.state, ["update": available])
    settings.checkForUpdates()
    let check = try f.action(.checkForUpdates)
    try f.receive(.error, ["request_id": check["request_id"]!, "source_op": "check_for_updates", "ok": false,
                           "error": "Operation failed.", "update": failed])
    try expect(settings.updateRecovery == .check && app.candidate?.versionLabel == "v0.34.2")
    settings.checkForUpdates()
    let recheck = try f.action(.checkForUpdates)
    try f.receive(.state, ["request_id": recheck["request_id"]!, "source_op": "check_for_updates", "ok": true, "update": available])
    try expect(settings.updateRecovery == nil)
    settings.install(try app.candidate.unwrap("No candidate"), confirmedMajor: false)
    let install = try f.action(.installUpdate)
    try f.receive(.error, ["request_id": install["request_id"]!, "source_op": "install_update", "ok": false,
                           "error": "Operation failed.", "update": failed])
    try expect(settings.updateRecovery == .install && app.candidate?.versionLabel == "v0.34.2")
}

@MainActor
private func passiveUpdateFailureRecovery() throws {
    let f = StoreFixture(), app = f.app
    let failed = storeUpdate("").merging(["progress": "failed"]) { _, next in next }
    try f.receive(.state, ["update": failed])
    try f.receive(.state, ["update": failed])
    let sheet = UpdateSheetView(store: app.settings, app: app, close: {})
    let candidate = try sheet.installCandidate.unwrap("Passive failure hid the known standalone release")
    try expect(app.settings.updateRecovery == .unspecified && sheet.failureTitle == "Update failed.")
    try expect(sheet.checkTitle == "Check for Updates" && sheet.installTitle(candidate) == "Retry Install" && sheet.offersManualDownload)
    app.settings.install(candidate, confirmedMajor: false)
    try expect(f.action(.installUpdate)["version"] as? String == "0.34.2")
    try f.receive(.state, ["update": failed.merging(["latest_version": NSNull(), "state": "current"]) { _, next in next }])
    try expect(sheet.installCandidate == nil && !sheet.offersManualDownload)
}

@MainActor
private func restartStore() throws {
    let f = StoreFixture(), app = f.app
    let editors: [AppStore.Editor] = [.composer, .reply, .rename, .settingsHubField(.init(name: "", key: "url")),
        .settingsChannelField(.init(hub: "work", channel: "inbox", scope: .personal, key: "destination")), .settingsHostName, .settingsHostPort]
    for editor in editors { try expect(app.edit(editor, text: "Unsaved")) }
    var captures = 0
    app.captureEditors = { captures += 1; return true }
    try f.receive(.state, ["update": storeUpdate("restart-1")])
    try expect(app.candidate?.versionLabel == "v0.34.2" && app.candidate?.installsFromMenu == true)
    let first = try app.confirmation.unwrap("No restart review")
    try expect(!app.draftEditFenceActive && f.written.isEmpty && captures == 1)
    app.resolveConfirmation(first.id, accepted: true)
    let confirm = try f.action(.confirmStagedRestart)
    try expect(confirm["confirm"] as? Bool == true && confirm["restart_request"] as? String == "restart-1" && captures == 2)
    try expect(app.draftEditFenceActive && app.drafts.count == editors.count)
    for editor in editors {
        try expect(!app.edit(editor, text: "Blocked"))
        app.discard(editor)
        try expect(app.drafts[editor]?.text.wrappedValue == "Unsaved")
    }
    let start = f.now
    f.now = start + 599.999
    try f.receive(.state, ["update": storeUpdate("restart-1")])
    app.expireRestart()
    try expect(app.draftEditFenceActive && f.written.isEmpty)
    f.now = start + 600
    app.expireRestart()
    try expect(!app.draftEditFenceActive)
    try f.receive(.state, ["update": storeUpdate("restart-1")])
    try expect(f.written.isEmpty && app.confirmation == nil)
    try f.receive(.state, ["update": storeUpdate("restart-2")])
    let stale = try app.confirmation.unwrap("No second generation")
    try f.receive(.state, ["update": storeUpdate("restart-3")])
    app.resolveConfirmation(stale.id, accepted: true)
    try expect(f.written.isEmpty)
    app.resolveConfirmation(try app.confirmation.unwrap("No replacement generation").id, accepted: false)
    let decline = try f.action(.confirmStagedRestart)
    try expect(decline["confirm"] as? Bool == false && decline["restart_request"] as? String == "restart-3" && !app.draftEditFenceActive)
    try f.receive(.state, ["update": storeUpdate("managed", owner: "homebrew_managed", availability: "homebrew_available")])
    try expect(app.candidate?.homebrew == true && app.candidate?.installsFromMenu == false && !app.restartIsOffered)
    try f.receive(.state, ["update": storeUpdate("unmanaged", owner: "unmanaged", availability: "unmanaged")])
    try expect(app.candidate == nil && !app.restartIsOffered)
}

@MainActor
private func storeApproval(_ f: StoreFixture, id: String, hub: String = "personal", expires: TimeInterval = 60) -> [String: Any] {
    storeApproval(id: id, hub: hub, expiresAt: f.now + expires)
}

func storeApproval(id: String, hub: String, expiresAt: Date) -> [String: Any] {
    ["hub": hub, "hub_authority": storeAuthority(hub), "command": ["kind": "node", "action": "rename", "title": "Review", "listener_id": "session"],
     "target": ["kind": "node", "listener_id": "session", "revision": 3], "consequence": "Rename session",
     "reason": "Untrusted\nNote", "requester_title": "Requester",
     "settlement": ["approval_id": id, "decision_status": "pending", "execution_status": "not_executed", "grant_status": "unchanged",
                    "expires_at_ms": Int64(expiresAt.timeIntervalSince1970 * 1000)]]
}

@MainActor
private func menuApprovals() throws {
    let f = StoreFixture(), app = f.app
    let hubs = [storeHub("work", ["human_paused": true, "this_mac_human": ["state": "detached", "can_attach": true, "can_detach": false]]),
                storeHub("personal"), storeHub("cloud", ["status": "offline"])]
    let offer = storeApproval(f, id: "\u{e9}")
    let equivalentSpelling = storeApproval(f, id: "e\u{301}", expires: 50)
    try f.snapshot(hubs: hubs, fields: ["pending_approvals": [offer, equivalentSpelling], "unread_count": 0])
    try expect(app.menu.alertStrips.count == 3)
    guard case .otherHubs(["cloud"]) = app.menu.alertStrips[2] else { throw TestFailure(description: "Other Hub warning hidden") }
    try expect(app.statusItemPresentation.tooltip.contains("This Mac detached from work"))
    guard case .pendingApprovals(let pending) = app.menu.alertStrips[0], case .currentHub(let current) = app.menu.alertStrips[1] else {
        throw TestFailure(description: "Alert order")
    }
    try expect(current.inboxPaused && current.thisMacDetached && pending.count == 2 && pending[0].id != pending[1].id)
    try expect(app.approvalCards[0].urgent == false && app.approvalCards[1].urgent == true && app.approvalCards[0].untrustedNote == "Untrusted Note")
    try expect(app.workspace.unreadCount == 0)
    f.now += 1
    app.refreshApprovals()
    try expect(app.approvalCards[0].urgent)
    f.now += 49
    app.menu.deny(pending[1])
    try expect(f.written.isEmpty, "Expired offer still actionable at click")
    app.menu.deny(pending[0])
    let deny = try f.action(.approvalDecide)
    try expect(deny["decision"] as? String == "deny" && (deny["approval_id"] as? String)?.utf8.elementsEqual("\u{e9}".utf8) == true)
    try expect(app.menu.alertStrips.count == 2)
    guard case .otherHubs(let attention) = app.menu.alertStrips[1] else { throw TestFailure(description: "Other Hub attention") }
    try expect(attention == ["cloud"])
    try f.receive(.error, ["request_id": deny["request_id"]!, "source_op": "approval_decide", "ok": false,
                           "hub": "personal", "receipt_authority": storeAuthority("personal"),
                           "target": ["hub": "personal", "approval_id": "\u{e9}"], "error": "Decision refused."])
    try expect(app.approvalFailure(pending[0]) == "Decision refused.")
    try expect(app.pendingApprovals.map(\.id) == [pending[0].id])
}

@MainActor
private func menuDeviceApprovalHeadlines() throws {
    let f = StoreFixture(), app = f.app
    let studio = "11111111-1111-4111-8111-111111111111"
    let laptop = "22222222-2222-4222-8222-222222222222"
    let unknown = "33333333-3333-4333-8333-333333333333"
    let fleet = [storeFleet(1, local: false, host: laptop).merging(["host_name": "Work Laptop.local"]) { _, name in name },
                 storeFleet(2, local: false, host: studio).merging(["host_name": "Studio Mac.local"]) { _, name in name }]
    func offer(_ host: String, enabled: Bool = true, consequence: String? = nil) -> [String: Any] {
        storeApproval(f, id: host, hub: "work").merging([
            "command": ["kind": "device", "action": "set_auto_listen", "host_id": host, "enabled": enabled],
            "target": ["kind": "device", "host_id": host, "revision": 3, "enrollment_cutoff": 2],
            "consequence": consequence ?? "Turn automatic listening \(enabled ? "on" : "off") on \(host) without clearing prior stops."
        ]) { _, value in value }
    }
    func select(_ id: String) throws -> ManagementApproval {
        let approval = try app.pendingApprovals.first { $0.settlement.approval_id == id }.unwrap("Missing approval for \(id)")
        app.menu.chooseApproval(approval.id)
        return try app.menu.selectedApproval(in: app.pendingApprovals).unwrap("Missing Menu selection")
    }
    func headline(_ approval: ManagementApproval) -> ApprovalHeadline {
        app.menu.approvalHeadline(for: approval)
    }

    let frozen = "Turn automatic listening off on \(unknown) without clearing prior stops."
    try f.snapshot(fields: ["fleet": fleet, "pending_approvals": [offer(studio, enabled: false), offer(unknown, enabled: false)]])
    let mapped = try select(studio)
    try expect(headline(mapped) == .decision("Turn automatic listening off on Studio Mac without clearing prior stops."))
    try expect(headline(mapped).canApproveDirectly)
    app.menu.approveOnce(mapped)
    let approve = try f.action(.approvalDecide)
    try expect(approve["approval_id"] as? String == studio && approve["decision"] as? String == "approve")

    let unmapped = try select(unknown)
    let reviewOff = ApprovalHeadline.review("Turn automatic listening off on an unrecognized device without clearing prior stops.")
    try expect(headline(unmapped) == reviewOff && !headline(unmapped).canApproveDirectly)
    let unmappedOn = try decode(ManagementApproval.self, offer(unknown))
    try expect(headline(unmappedOn) == .review("Turn automatic listening on on an unrecognized device without clearing prior stops."))
    try expect(!headline(unmappedOn).canApproveDirectly)
    app.menu.approveOnce(unmapped)
    try expect(f.written.isEmpty, "Unmapped device must not be approved from Menu")
    app.menu.review(unmapped)
    let reviewed = try app.approvals.offers.first { $0.id == app.inbox.approvalReview?.approval }
        .unwrap("Review did not open the exact offer")
    try expect(reviewed.consequence == frozen && reviewed.target == .device(hostID: unknown, revision: 3, enrollmentCutoff: 2))
    app.menu.approveOnce(reviewed)
    app.decideApproval(reviewed, decision: .trust)
    try expect(f.written.isEmpty, "Opening Review must not authorize a direct action on another surface")
    app.decideApproval(reviewed, decision: .approve, review: app.inbox.approvalReview)
    let reviewedDecision = try f.action(.approvalDecide)
    try expect(reviewedDecision["approval_id"] as? String == unknown && reviewedDecision["decision"] as? String == "approve")

    let stop = try decode(ManagementApproval.self, offer(laptop).merging([
        "command": ["kind": "device", "action": "stop_all", "host_id": laptop],
        "consequence": "Stop agent attachments on \(laptop) enrolled through revision 2."
    ]) { _, value in value })
    try expect(headline(stop) == .decision("Stop agent attachments on Work Laptop enrolled through revision 2."))
    let ambiguousFleet = [fleet[0].merging(["host_name": "studio mac.local"]) { _, name in name }, fleet[1]]
    try f.snapshot(fields: ["fleet": ambiguousFleet])
    try expect(headline(mapped) == reviewOff, "Duplicate device labels must require review")
    let residual = try decode(ManagementApproval.self, offer(studio, consequence: "Turn Auto Listen on \(studio) after \(unknown)."))
    try f.snapshot(fields: ["fleet": fleet])
    try expect(headline(residual) == .review("Turn Auto Listen on Studio Mac after [ID in Technical Details]."),
               "Another opaque UUID must require review even with a known device")
}

@MainActor
private func menuSessionApprovalHeadlines() throws {
    let f = StoreFixture()
    let listener = "44444444-4444-4444-8444-444444444444"
    let host = "55555555-5555-4555-8555-555555555555"
    // Frozen sentences from core/management.rs::describe_consequence, plus the readable gallery fixture.
    let readable = "Stop the Release Review listener on this Mac."
    for (action, consequence, expected) in [
        ("pin", "Switch \(listener) on \(host) to manual listening.",
         "Switch a session listener on an unrecognized device to manual listening."),
        ("unpin", "Switch \(listener) on \(host) to automatic listening.",
         "Switch a session listener on an unrecognized device to automatic listening."),
        ("stop", "Stop \(listener) on \(host) until explicitly listened to again.",
         "Stop a session listener on an unrecognized device until explicitly listened to again."),
        ("stop", readable, readable)
    ] {
        let approval = try decode(ManagementApproval.self, storeApproval(f, id: action).merging([
            "command": ["kind": "node", "action": action, "listener_id": listener, "device": host],
            "target": ["kind": "attachment", "listener_id": listener, "host_id": host, "revision": 3],
            "consequence": consequence
        ]) { _, value in value })
        try expect(ApprovalHeadline(approval, devices: [], harnessByID: [:]) == .review(expected))
        try expect(approval.consequence == consequence)
    }
}

private func storeFleet(_ id: Int, local: Bool, host: String, active: Bool = true) -> [String: Any] {
    ["hub": "work", "listener_id": "listener-\(id)", "scoped_id": "work:session-\(id)", "host_id": host,
     "host_name": "\(host).local", "harness": "agent", "session_id": "session-\(id)", "listen_mode": "manual",
     "display_address": "@alice/session-\(id)", "availability": active ? "ACTIVE" : "OFFLINE", "attachments": [],
     "is_local": local, "is_self_principal": true, "can_pin": false, "can_rename": false, "can_stop": false,
     "can_set_scope": false, "can_message": true]
}

@MainActor
private func menuFleet() throws {
    let f = StoreFixture(), menu = f.app.menu
    let old = [storeFleet(0, local: true, host: "desktop"), storeFleet(1, local: false, host: "cloud"),
               storeFleet(2, local: false, host: "laptop", active: false)]
    try f.snapshot(fields: ["fleet": old])
    try expect(menu.devices.map(\.title) == ["This Mac", "cloud", "laptop"] && menu.expandedDevices.count == 2 && !menu.availableExpanded)
    let remote = MenuStore.DeviceID.remote(.init(wrappedValue: "cloud"))
    let thirdOnline = storeFleet(2, local: false, host: "laptop")
    for initial in [Array(old.prefix(2)), Array(old.prefix(2)) + [thirdOnline], old] {
        for count in [8, 9] {
            let fleet = initial + (initial.count..<count).map { storeFleet($0, local: false, host: "cloud") }
            try f.snapshot(fields: ["fleet": fleet])
            let expected: Set<MenuStore.DeviceID> = initial.count == 3 && initial[2]["availability"] as? String == "ACTIVE"
                ? [.thisMac, remote, .remote(.init(wrappedValue: "laptop"))] : [.thisMac, remote]
            try expect(menu.expandedDevices == expected)
        }
    }
    try f.snapshot(fields: ["fleet": old + [storeFleet(3, local: false, host: "studio")]])
    try expect(menu.expandedDevices == [.thisMac])
    menu.selectDevice(remote)
    try expect(menu.displayedDevices.map(\.id) == [.thisMac, remote] && menu.expandedDevices == [remote] && menu.displayedActiveCount == 1)
    menu.selectDevice(nil)
    menu.toggleDevice(.thisMac, all: true)
    try expect(menu.expandedDevices.count == 4)
    menu.toggleDevice(.thisMac, all: true)
    try expect(menu.expandedDevices.isEmpty)
    menu.toggleDevice(remote)
    try expect(menu.expandedDevices == [remote])
    menu.setAllDevicesExpanded(false)
    let cloud = try menu.devices.first { $0.id == remote }.unwrap("Folded remote removed from its device card")
    try expect(menu.expandedDevices.isEmpty && menu.directoryDevice(cloud)?.id.wrappedValue == "cloud")
    try f.snapshot(fields: ["fleet": []])
    try expect(!menu.availableExpanded && menu.devices.allSatisfy { $0.sessions.isEmpty })
    let candidate: [String: Any] = ["harness": "agent", "title": "Available", "cwd": "/workspace", "session_id": "new"]
    let hubs = [storeHub("work", ["auto_listen": false]), storeHub("personal", ["auto_listen": true])]
    let onlyRemote = [storeFleet(5, local: false, host: "cloud")]
    try f.snapshot(hubs: hubs, fields: ["fleet": onlyRemote, "available": [candidate]])
    try expect(menu.availableExpanded && menu.availableAutoListenHint != nil, "Remote listeners don't prevent local discovery expansion")
    menu.toggleAvailable()
    try f.snapshot(hubs: hubs, fields: ["fleet": onlyRemote, "available": [candidate]])
    try expect(!menu.availableExpanded)
    menu.selectHub("personal")
    try expect(menu.availableExpanded && menu.availableAutoListenHint == nil)
    menu.selectHub("work")
    try expect(!menu.availableExpanded)
    menu.close()
    menu.open()
    try expect(menu.availableExpanded, "A new popover session restores the live default")
    try f.snapshot(hubs: hubs, fields: ["fleet": old])
    try expect(!menu.availableExpanded)
}

@MainActor
private func menuViewport() throws {
    let f = StoreFixture()
    try f.snapshot(fields: ["unread_count": 2])
    try verifyPopoverViewport(f.app, dense: false)
    // Two expanded devices with enough rows to exceed the viewport by >100 pt.
    let fleet = (0..<8).map { storeFleet($0, local: $0.isMultiple(of: 2), host: $0.isMultiple(of: 2) ? "desktop" : "cloud") }
    try f.snapshot(fields: ["unread_count": 2, "fleet": fleet])
    try verifyPopoverViewport(f.app, dense: true)
}

@MainActor
private func menuPresentation() throws {
    let f = StoreFixture(), menu = f.app.menu
    try expect(f.app.statusItemPresentation.visualState == .idle && menu.globalShortcutDisplay == "Off")
    try expect(MenuStore.appShortcutDisplay == "⌘K in Cito")
    menu.setRegisteredGlobalShortcut(.standard)
    try expect(menu.globalShortcutDisplay == "⌃⌥K Global")
    menu.setRegisteredGlobalShortcut(nil)
    try expect(menu.globalShortcutDisplay == "Off")

    var candidates: [[String: Any]] = (0..<12).map { i in
        ["harness": i == 11 ? "editor" : "agent", "title": "Session \(i)", "cwd": "/workspace/project", "session_id": "s\(i)",
         "listening_hubs": i == 10 ? ["work"] : []]
    }
    candidates[9]["needs_reload"] = true
    candidates[9]["reload_command"] = "/reload"
    let active = storeHub("work", ["human_availability": "ACTIVE", "needs_reload_count": 4, "fleet_active_count": 1])
    let broken = storeHub("personal", ["status": "offline", "error": "token=never-show-this"])
    try f.snapshot(hubs: [active, broken], fields: ["available": candidates, "directory_online_count": 12, "unread_count": 100])
    let warning = f.app.statusItemPresentation
    try expect(warning.visualState == .warning && warning.badgeText == "99+" && warning.dockBadgeLabel == "99+")
    try expect(warning.tooltip.contains("1 agent listening") && warning.tooltip.contains("12 online") && warning.tooltip.contains("100 unread"))
    try expect(!warning.tooltip.contains("never-show-this") && !warning.accessibilityLabel.contains("never-show-this"))
    let groups = menu.localDiscoveryGroups
    try expect(groups.map(\.id) == ["agent", "editor"] && groups.map(\.total) == [10, 1] && groups.map { $0.preview.count } == [8, 1])
    try expect(groups.first?.preview.map(\.session_id) == (0..<8).map { "s\($0)" })
    try expect(menu.reloadCount == 4)
    candidates[8]["needs_reload"] = true
    candidates[11]["needs_reload"] = true
    let harnesses = ["agent", "editor"].enumerated().map { order, id -> [String: Any] in
        var row: [String: Any] = ["id": id, "display_name": id.capitalized, "order": order, "sf_symbol": "terminal", "tint": "blue", "tier": "stable"]
        if id == "agent" { row["reload_command"] = "/refresh-agents" }
        return row
    }
    try f.snapshot(hubs: [active, broken], fields: ["available": candidates, "harnesses": harnesses])
    let override = try menu.available.first { $0.session_id == "s9" }.unwrap("Missing override candidate")
    let fallback = try menu.available.first { $0.session_id == "s8" }.unwrap("Missing fallback candidate")
    let editor = try menu.available.first(where: { $0.harness == "editor" }).unwrap("Missing fixture editor")
    try expect(menu.reloadCommand(override) == "/reload" && menu.reloadCommand(fallback) == "/refresh-agents" &&
               menu.reloadCommand(editor) == nil)
    try expect(menu.reloadCommand(harness: override.harness, reloadCommand: " \t") == "/refresh-agents")
    try f.snapshot(hubs: [storeHub(), broken.merging(["enabled": false]) { _, new in new }], fields: ["unread_count": 1])
    try expect(f.app.statusItemPresentation.visualState == .active && f.app.statusItemPresentation.badgeText == "1")
    try f.snapshot(fields: ["unread_count": 0])
    try expect(f.app.statusItemPresentation.visualState == .idle && f.app.statusItemPresentation.dockBadgeLabel == nil)
}

@MainActor
private func ambientStatusProjection() throws {
    let f = StoreFixture(), app = f.app
    let human: [String: Any] = ["hub": "work", "listener_id": "inbox", "scoped_id": "work:inbox", "harness": "human",
                                "title": "Inbox", "cwd": "", "scope": "private", "session_id": "default", "display_address": "@alice"]
    let humanOnly = storeHub("work", ["human_availability": "ACTIVE", "fleet_active_count": 0])
    try f.snapshot(hubs: [humanOnly], fields: ["listeners": [human], "unread_count": 0, "directory_online_count": 1])
    try expect(app.statusItemPresentation.visualState == .idle && app.statusItemPresentation.tooltip.contains("Personal inbox active"))

    let remote = storeFleet(1, local: false, host: "cloud").merging(["hub": "personal"]) { _, new in new }
    let personal = storeHub("personal", ["fleet_active_count": 1])
    let disabled = storeHub("cloud", ["enabled": false, "fleet_active_count": 8])
    try f.snapshot(hubs: [storeHub(), personal, disabled], fields: ["fleet": [remote], "unread_count": 0, "directory_online_count": 2])
    try expect(app.menu.displayedActiveCount == 0 && app.statusItemPresentation.visualState == .active)
    try expect(app.statusItemPresentation.tooltip.contains("1 agent listening") && !app.statusItemPresentation.tooltip.contains("Personal inbox active"))

    try f.snapshot(hubs: [humanOnly, disabled], fields: ["fleet": [], "unread_count": 7])
    try expect(app.statusItemPresentation.visualState == .active && app.statusItemPresentation.badgeText == "7")
    try expect(!app.statusItemPresentation.tooltip.contains("agent listening"))

    try f.snapshot(hubs: [humanOnly, personal], fields: ["fleet": [remote], "directory_online_count": 2, "unread_count": 100,
        "pending_approvals": [storeApproval(f, id: "offer", hub: "work", expires: 1)]])
    let warning = app.statusItemPresentation
    try expect(warning.visualState == .warning && warning.badgeText == "99+" && warning.dockBadgeLabel == "99+")
    let clauses = warning.tooltip.components(separatedBy: " · ")
    try expect(["1 approval pending", "Personal inbox active", "1 agent listening", "2 online across Hubs", "100 unread"]
        .allSatisfy(clauses.contains))
    try expect(warning.accessibilityLabel.contains("100 unread"))
    try f.snapshot(hubs: [storeHub("work", ["human_paused": true, "fleet_active_count": 0])], fields: ["fleet": [], "unread_count": 0])
    try expect(app.statusItemPresentation.visualState == .warning && app.statusItemPresentation.tooltip.contains("Inbox paused"))
}

@MainActor
private func deviceStopStore() throws {
    let f = StoreFixture(), app = f.app
    func remote(_ enrollment: String) -> [String: Any] {
        storeFleet(1, local: false, host: "cloud").merging(["device_can_manage": true, "device_control": [
            "host_id": "cloud", "device_incarnation": "device-generation", "reported_auto_listen": true,
            "affected_enrollments": [["listener_id": enrollment, "stamp": "enrollment-generation"]],
            "desired_revision": 7, "stop_all_revision": 3, "applied_revision": 7, "attempted_revision": 7,
            "supports_remote_management": true, "supports_policy_cas": true
        ]]) { _, new in new }
    }
    try f.snapshot(fields: ["fleet": [remote("old"), storeFleet(2, local: true, host: "this-mac")]])
    try expect(app.menu.devices.first?.hostID?.wrappedValue == "this-mac" && app.menu.stopSnapshot(host: "this-mac") == nil)
    app.menu.setAllDevicesExpanded(false)
    let folded = try app.menu.devices.first { $0.hostID?.wrappedValue == "cloud" }.unwrap("Folded controls lost their target")
    try expect(app.menu.expandedDevices.isEmpty && folded.canManage && folded.autoListen == true)
    app.menu.setAutoListen(folded, enabled: false)
    let auto = try f.action(.control)
    try expect(auto["expected_revision"] as? Int == 7 && auto["expected_authority"] != nil,
               "Auto must still submit the reviewed device revision when folded")
    app.stopDevice(try app.menu.stopSnapshot(host: "cloud").unwrap("Folded remote lost the Stop All action"))
    let stale = try app.confirmation.unwrap("No device stop review")
    try expect(stale.defaultAction == .cancel && stale.destructive)
    try f.snapshot(fields: ["fleet": [remote("new")]])
    app.resolveConfirmation(stale.id, accepted: true)
    try expect(f.written.isEmpty, "Same-count enrollment swap crossed its review")
    app.stopDevice(try app.menu.stopSnapshot(host: "cloud").unwrap("No replacement device review"))
    app.resolveConfirmation(try app.confirmation.unwrap("No updated review").id, accepted: true)
    let request = try f.action(.control)
    let expected = request["expected_stop"] as? [String: Any]
    let affected = expected?["affected_enrollments"] as? [[String: String]]
    try expect(expected?["device_incarnation"] as? String == "device-generation" && affected?.first?["listener_id"] == "new")
    try expect(request["expected_revision"] as? Int == 7 && request["expected_authority"] != nil)

    func projectAuto(attempted: Int, applied: Int, reported: Bool, error: String? = nil) throws -> MenuStore.Device {
        var row = remote("new")
        var control = try (row["device_control"] as? [String: Any]).unwrap("Missing remote Auto control")
        control["desired_revision"] = 8
        control["desired_auto_listen"] = false
        control["applied_revision"] = applied
        control["attempted_revision"] = attempted
        control["reported_auto_listen"] = reported
        control["last_error"] = error
        row["device_control"] = control
        try f.snapshot(fields: ["fleet": [row]])
        return try app.menu.devices.last.unwrap("Missing remote Auto row")
    }
    let pending = try projectAuto(attempted: 7, applied: 7, reported: true, error: "Previous revision failed")
    try expect(pending.autoListen == true && pending.autoApplication == .pending(desired: false, reported: true) && app.menu.expandedDevices.isEmpty)
    app.menu.setAutoListen(pending, enabled: false)
    try expect(f.written.isEmpty, "A pending desired state must not submit the same intent again")
    let failed = try projectAuto(attempted: 8, applied: 7, reported: true, error: "Device could not apply Auto Listen")
    try expect(failed.autoListen == true && failed.autoApplication == .failed("Device could not apply Auto Listen"))
    app.menu.setAutoListen(failed, enabled: false)
    try expect(f.action(.control)["expected_revision"] as? Int == 8)
    let applied = try projectAuto(attempted: 8, applied: 8, reported: false)
    try expect(applied.autoListen == false && applied.autoApplication == .reported(false))
}

// Captured open_settings and open_directory responses from the packaged daemon
// with a loopback channel and two connected Hubs. Unrelated inventories, local
// paths and host network details are omitted. v0.39 additive fields exercise the
// new state and Activity projection schemas without changing the old frames.
private func daemonFrames() throws -> [[String: Any]] {
    let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("DaemonProjections.json")
    guard let frames = try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [[String: Any]], frames.count == 5 else {
        throw TestFailure(description: "Missing captured daemon frames")
    }
    return frames
}

@MainActor
private func optionalProjectionHealth() throws {
    let f = StoreFixture(), app = f.app
    let fields = try (daemonFrames()[0]["settings"] as? [String: Any]).unwrap("Missing Settings replay")
    let rows = try (fields["apps"] as? [[String: Any]]).unwrap("Missing installed projection")
    let optional = try rows.first.unwrap("Missing optional app fixture")
    let hub = storeHub("work", ["status": "connecting", "error": "Refreshing connection"])
    try f.snapshot(hubs: [hub])
    let settings = storeSettings(hubs: [hub]).merging(["apps": [optional]]) { _, update in update }
    try f.receive(.settings, ["settings": settings])
    let row = try app.settings.apps.first.unwrap("Missing optional app")
    try expect(row.installed == false && app.settings.appPresentationState(row) == .unconfigured && app.settings.tabHealth(.apps) == .neutral)
    try expect(app.settings.tabHealth(.hubs) == .pending && app.statusItemPresentation.visualState == .idle)
    let failed = optional.merging(["status": "error", "detail": "Could not inspect setup"]) { _, update in update }
    try f.receive(.settings, ["settings": settings.merging(["apps": [failed]]) { _, update in update }])
    try expect(app.settings.tabHealth(.apps) == .attention)
    let offline = storeHub("work", ["status": "offline", "error": "Connection unavailable"])
    try f.snapshot(hubs: [offline])
    try f.receive(.settings, ["settings": storeSettings(hubs: [offline])])
    try expect(app.settings.tabHealth(.hubs) == .attention && app.statusItemPresentation.visualState == .warning)
}

@MainActor
private func daemonApprovalTargets() throws {
    let f = StoreFixture(), app = f.app
    // Flatten the captured agent's actual attachment, as the daemon does for fleet rows.
    guard let peers = try daemonFrames()[1]["peers"] as? [[String: Any]],
          var row = peers.first(where: { $0["hub"] as? String == "work" && $0["session_id"] as? String == "fixture-review" }),
          let attachment = (row["attachments"] as? [[String: Any]])?.first,
          let host = attachment["host_id"] as? String, let id = row["listener_id"] as? String else {
        throw TestFailure(description: "Missing captured agent attachment")
    }
    row["is_local"] = attachment["is_local"]
    try expect(id == "c_e8df691dbd0116a3")
    let other = row.merging(["listener_id": "another", "title": "Other"]) { _, value in value }
    let readable = "Stop the Fixture Reviewer listener on this Mac."
    // Preserve core/management.rs::describe_consequence wording and limits, including quoted rename input.
    for (action, extra, sentence) in [
        ("rename", ["title": "Release"], "Rename \(id) to \"Release\" on this Hub only."),
        ("set_scope", ["scope": "self"], "Restrict \(id) to its owner on this Hub."),
        ("set_scope", ["scope": "workspace"], "Make \(id) visible to the workspace on this Hub."),
        ("pin", ["device": host], "Switch \(id) on \(host) to manual listening."),
        ("unpin", ["device": host], "Switch \(id) on \(host) to automatic listening."),
        ("stop", ["device": host], "Stop \(id) on \(host) until explicitly listened to again."),
        ("stop", ["device": host], readable)
    ] {
        let device = extra["device"]
        var target: [String: Any] = ["kind": device == nil ? "node" : "attachment", "listener_id": id, "revision": 3]
        target["host_id"] = device
        let offer = storeApproval(f, id: action, hub: "work").merging([
            "target": target, "command": extra.merging(["kind": "node", "listener_id": id, "action": action]) { _, value in value },
            "consequence": sentence
        ]) { _, value in value }
        try f.snapshot(fields: ["fleet": [row], "pending_approvals": [offer]])
        let request = try app.pendingApprovals.first.unwrap("Missing offer")
        let resolved = sentence.replacingOccurrences(of: host, with: "This Mac")
        try expect(app.menu.approvalHeadline(for: request) == .decision(resolved.replacingOccurrences(of: id, with: "Fixture Reviewer")))
        try f.snapshot(fields: ["fleet": [other]])
        try expect(app.menu.approvalHeadline(for: request) == .review(resolved.replacingOccurrences(of: id, with: "a session listener")))
        try expect(request.consequence == sentence)
        app.menu.approveOnce(request)
        app.decideApproval(request, decision: .trust)
        try expect(f.written.isEmpty, "A stale direct decision escaped Review")
    }
    let request = try app.pendingApprovals.first.unwrap("Missing readable offer")
    for ambiguous in [[row, row], [row, other.merging(["title": "fixture reviewer"]) { _, value in value }],
                      [row.merging(["use_app_title": true]) { _, value in value }]] {
        try f.snapshot(fields: ["fleet": ambiguous])
        try expect(app.menu.approvalHeadline(for: request) == .review(readable))
    }
    try f.snapshot(fields: ["fleet": [row]])
    app.decideApproval(request, decision: .trust)
    try expect(f.action(.approvalDecide)["decision"] as? String == "trust")

    // A replacement Hub with a partial snapshot must not inherit the old session's label.
    let replacement = storeAuthority().merging(["instance": "new-slot"]) { _, value in value }
    try f.snapshot(hubs: [storeHub("work", ["action_authority": replacement])])
    try expect(app.menu.devices.flatMap(\.sessions).isEmpty)
}

@MainActor
private func approvalFleetLabelCollisions() throws {
    let title = "Review Agent", host = "11111111-1111-4111-8111-111111111111", id = "c_e8df691dbd0116a3"
    let named = storeFleet(1, local: false, host: host).merging([
        "listener_id": id, "host_name": "Studio Mac.local", "display_title": title
    ]) { _, value in value }
    let harness: [String: Any] = ["id": "agent", "display_name": title, "sf_symbol": "terminal",
                                  "tint": "blue", "tier": "stable", "order": 0]
    func fallback(on device: String, hub: String = "work") -> [String: Any] {
        storeFleet(2, local: false, host: device).merging([
            "hub": hub, "title": "Session", "display_title": "Session", "use_app_title": true
        ]) { _, value in value }
    }

    for attachment in [true, false] {
        let f = StoreFixture(), app = f.app
        let kind = attachment ? "attachment" : "node"
        let frozenTarget: ResolvedTarget = attachment
            ? .attachment(listenerID: id, hostID: host, revision: 3) : .node(listenerID: id, revision: 3)
        var target: [String: Any] = ["kind": kind, "listener_id": id, "revision": 3]
        target["host_id"] = attachment ? host : nil
        var command = ["kind": "node", "action": attachment ? "stop" : "rename", "listener_id": id]
        if attachment { command["device"] = host } else { command["title"] = "Release" }
        let frozen = attachment ? "Stop \(id) on \(host) until explicitly listened to again."
            : "Rename \(id) to \"Release\" on this Hub only."
        let offer = storeApproval(f, id: kind, hub: "work").merging([
            "command": command, "target": target, "consequence": frozen
        ]) { _, value in value }
        func project(_ fleet: [[String: Any]]) throws {
            try f.snapshot(hubs: [storeHub(), storeHub("personal")], fields: [
                "fleet": fleet, "harnesses": [harness], "pending_approvals": [offer]
            ])
        }
        func checkSurfaces(canApprove: Bool) throws -> ManagementApproval {
            guard case .pendingApprovals(let pending) = app.menu.alertStrips.first else {
                throw TestFailure(description: "Missing pending approvals in Menu")
            }
            let menu = try app.menu.selectedApproval(in: pending).unwrap("Missing Menu approval")
            let inbox = try app.approvalCards.first.unwrap("Missing Inbox approval").approval
            try expect(menu.id == inbox.id)
            for (surface, approval) in [("Menu", menu), ("Inbox", inbox)] {
                let headline = app.menu.approvalHeadline(for: approval)
                try expect(headline.canApproveDirectly == canApprove,
                           "Expected \(canApprove ? "direct approval" : "review") for \(kind) in \(surface), got \(headline)")
            }
            return inbox
        }

        try project([named])
        let stale = try checkSurfaces(canApprove: true)
        try project([named, fallback(on: host)])
        let current = try checkSurfaces(canApprove: false)
        app.menu.approveOnce(stale)
        app.decideApproval(current, decision: .trust)
        try expect(f.written.isEmpty, "Direct approval or trust escaped the collision check")
        app.menu.review(current)
        let review = try app.inbox.approvalReview.unwrap("Missing explicit review")
        let reviewed = try app.approvals.offers.first { $0.id == review.approval }.unwrap("Missing reviewed offer")
        try expect(reviewed.consequence == frozen && reviewed.target == frozenTarget)

        try project([named, fallback(on: "laptop")])
        _ = try checkSurfaces(canApprove: attachment)
        try project([named, fallback(on: host, hub: "personal")])
        _ = try checkSurfaces(canApprove: true)
        try project([named.merging(["use_app_title": true]) { _, value in value }])
        _ = try checkSurfaces(canApprove: false)
        try project([named])
        app.menu.approveOnce(try checkSurfaces(canApprove: true))
        let request = try f.action(.approvalDecide)
        try expect(request["decision"] as? String == "approve" && request["approval_id"] as? String == kind)
    }
}

@MainActor
private func daemonProjections() throws {
    let frames = try daemonFrames()
    guard let payload = frames[0]["settings"] as? [String: Any], let hubs = payload["hubs"] as? [[String: Any]] else {
        throw TestFailure(description: "Missing captured Hub projections")
    }
    let f = StoreFixture(), settings = f.app.settings, workspace = f.app.workspace
    try f.snapshot(hubs: hubs)
    func receive(_ frame: [String: Any], for op: OutboundOp) throws {
        var response = frame
        response["request_id"] = try f.action(op)["request_id"]
        f.app.receive(try decode(IncomingFrame.Envelope.self, response))
    }
    settings.open(tab: .channels, hub: "local")
    try receive(frames[0], for: .openSettings)
    try expect(settings.subscription == .observing(hub: "local") && settings.channelInventory?.status == .current)
    let personal = try settings.channels(.personal).first.unwrap("Personal destination missing")
    let service = try settings.channels(.service).first.unwrap("Hub service missing")
    try expect(personal.reusable_binding?.source_hub == "work" && settings.personalChannelState(personal) == .reusableAvailable)
    try expect(service.fields.first?.label == nil && service.fields.first?.type == "secret")
    try expect(settings.hubServicePresentationState(service) == .summary(changeTitle: "Replace Credentials"))
    workspace.open()
    try receive(frames[1], for: .openDirectory)
    try expect(!workspace.queryPending && workspace.error == nil && workspace.visiblePeers.count == 5 && f.written.isEmpty)
    let peer = try workspace.visiblePeers.first { $0.about == nil }.unwrap("Peer without a description was lost")
    try expect(peer.routeID == "work:\(peer.listener_id)" && workspace.canMessage(peer))
    workspace.selectDirectory(.peer(.init(wrappedValue: peer.routeID)))
    try expect(workspace.directoryActionPeer == peer)
    try expect(workspace.openComposer(hub: "work", target: peer.routeID, display: peer.directoryCopyAddress))
    workspace.editComposer("First\nSecond")
    workspace.sendComposer()
    let send = try f.action(.sendSignal)
    try expect(send["to"] as? String == "work:\(peer.listener_id)" && send["message"] as? String == "First\nSecond")
}

@MainActor
private func deviceRenameSnapshot(_ f: StoreFixture) throws {
    var fleet = storeFleet(1, local: false, host: "fleet-host-01")
    let frames = try daemonFrames()
    let devices = try (frames[2]["devices"] as? [[String: Any]]).unwrap("Missing device inventory")
    let remote = devices[1]
    for field in ["host_name", "custom_host_name", "reported_host_name", "reported_display_host_name", "supports_device_rename", "device_control"] {
        fleet[field] = remote[field]
    }
    let listener = fleet.merging(["cwd": "/workspace/project", "title": "Release Review", "scope": "workspace"]) { _, latest in latest }
    try f.snapshot(hubs: [storeHub(), storeHub("personal")], fields: ["devices": devices, "fleet": [fleet], "listeners": [listener]])
}

@MainActor
private func deviceRenameStore() throws {
    let f = StoreFixture(), app = f.app, menu = app.menu
    try deviceRenameSnapshot(f)
    menu.setAllDevicesExpanded(false)
    let remote = try menu.devices.first { $0.title == "Workshop" }.unwrap("Missing folded device")
    let mac = try menu.devices.first.unwrap("Missing This Mac")
    let spare = try menu.devices.first { $0.title == "Spare Laptop" }.unwrap("Missing idle device")
    try expect(mac.id == .thisMac && mac.sessions.isEmpty && mac.supportsRename)
    try expect(remote.sessions.count == 1 && menu.expandedDevices.isEmpty && remote.supportsRename && !remote.canManage)
    try expect(spare.sessions.isEmpty && spare.supportsRename)
    let row = try remote.sessions.first.unwrap("Missing projected row")
    try expect(row.custom_host_name == "Workshop" && row.reported_host_name == "fleet-node-01.local" &&
               row.reported_display_host_name == "Fleet Node 01" && row.supports_device_rename == true &&
               remote.control?.host_name == "Workshop" && remote.control?.custom_host_name == "Workshop" &&
               remote.control?.reported_host_name == "fleet-node-01.local" &&
               remote.control?.reported_display_host_name == "Fleet Node 01" && remote.control?.supports_device_rename == true)
    let frame = try daemonFrames()[2]
    let inventory = try (frame["devices"] as? [[String: Any]]).unwrap("Missing named device projection")
    let listener = try decode(Listener.self, inventory[1].merging([
        "listener_id":"review", "scoped_id":"work:review", "harness":"agent", "session_id":"review",
        "title":"Release Review", "cwd":"/workspace", "scope":"workspace", "display_address":"@alice/review",
    ]) { _, latest in latest })
    try expect(listener.custom_host_name == "Workshop" && listener.reported_host_name == "fleet-node-01.local" &&
               listener.reported_display_host_name == "Fleet Node 01" && listener.supports_device_rename == true)

    menu.beginDeviceRename(spare)
    try expect(app.drafts[.deviceRename]?.text.wrappedValue == "Spare Laptop")
    menu.editDeviceRename("Not submitted")
    menu.cancelDeviceRename()
    try expect(menu.deviceRename == nil && app.drafts[.deviceRename] == nil && f.written.isEmpty)
    menu.beginDeviceRename(remote)
    try expect(app.drafts[.deviceRename]?.text.wrappedValue == "Workshop" && menu.deviceRename?.reportedName == "Fleet Node 01")
    try deviceRenameSnapshot(f)
    menu.editDeviceRename("Build Station")
    menu.submitDeviceRename()
    menu.submitDeviceRename()
    let sent = try f.action(.setDeviceHostName)
    try expect(sent["host_name"] as? String == "Build Station" && sent["host_id"] as? String == "fleet-host-01" &&
               sent["listener_id"] == nil && sent["expected_binding"] == nil && f.written.isEmpty &&
               NSDictionary(dictionary: sent["expected_authority"] as? [String: Any] ?? [:]) == NSDictionary(dictionary: storeAuthority()))
    var receipt = try daemonFrames()[3]
    receipt["request_id"] = sent["request_id"]
    let wrong: [[String: Any]] = [
        ["target": ["hub": "personal", "host_id": "fleet-host-01"]],
        ["target": ["hub": "work", "host_id": "spare"]],
        ["receipt_authority": NSNull()], ["receipt_authority": storeAuthority("personal")],
        ["operation": "rename_session"], ["device_name": NSNull()], ["request_id": "unknown"],
    ]
    menu.editDeviceRename("Newer text")
    for fields in wrong {
        try f.receive(.state, receipt.merging(fields) { _, latest in latest })
        try expect(menu.deviceRename?.pending != nil && menu.devices.contains { $0.title == "Workshop" })
    }
    try f.receive(.state, receipt)
    try expect(menu.deviceRename?.pending == nil && menu.devices.contains { $0.title == "Build Station" } &&
               app.drafts[.deviceRename]?.original.wrappedValue == "Build Station" && app.drafts[.deviceRename]?.text.wrappedValue == "Newer text")
    menu.editDeviceRename("")
    menu.submitDeviceRename()
    let clear = try f.action(.setDeviceHostName)
    try expect(clear["host_name"] as? String == "")
    let remoteCleared = try (receipt["device_name"] as? [String: Any]).unwrap("Missing receipt payload")
        .merging(["host_name": "Fleet Node 01", "custom_host_name": NSNull()]) { _, latest in latest }
    try f.receive(.state, receipt.merging(["request_id": clear["request_id"]!, "device_name": remoteCleared]) { _, latest in latest })
    try expect(menu.deviceRename == nil && app.drafts[.deviceRename] == nil && menu.devices.contains { $0.title == "Fleet Node 01" })

    menu.beginDeviceRename(mac)
    try expect(app.drafts[.deviceRename]?.text.wrappedValue == "Review Mac")
    menu.editDeviceRename("Editing Mac")
    for (code, message, inline) in [
        ("UNSUPPORTED", "Upgrade the Hub to rename devices", "This Hub does not support renaming devices."),
        ("INVALID_INPUT", "Use a shorter device name.", "Use a shorter device name."),
        ("NOT_FOUND", "Device not found", "This device is no longer available on the Hub."),
    ] {
        menu.submitDeviceRename()
        let local = try f.action(.setDeviceHostName)
        try expect(local["host_id"] as? String == "desktop" && local["expected_binding"] == nil)
        try f.receive(.error, ["request_id": local["request_id"]!, "operation": "set_device_host_name", "ok": false,
                              "error_code": code, "error": message, "committed": false, "receipt_authority": storeAuthority(),
                              "target": ["hub": "work", "host_id": "desktop"]])
        try expect(menu.deviceRename?.pending == nil && menu.deviceRename?.failure?.message == inline && app.alert == nil &&
                   app.drafts[.deviceRename]?.text.wrappedValue == "Editing Mac")
    }
    menu.submitDeviceRename()
    let local = try f.action(.setDeviceHostName)
    let localName: [String: Any] = ["host_id": "desktop", "host_name": "Editing Mac", "custom_host_name": "Editing Mac",
                                    "reported_host_name": "desktop.local", "reported_display_host_name": "Review Mac",
                                    "supports_device_rename": true]
    let localReceipt = receipt.merging(["request_id": local["request_id"]!, "device_name": localName,
        "target": ["hub": "work", "host_id": "desktop"]]) { _, latest in latest }
    try f.receive(.state, localReceipt.merging(["authority_changed": true, "receipt_authority": NSNull(), "origin_authority": storeAuthority(),
        "hubs": [storeHub()], "listeners": [], "devices": []]) { _, latest in latest })
    try expect(menu.deviceRename?.pending == nil && menu.deviceRename?.failure == .authorityChanged &&
               menu.devices.first?.title == "This Mac · Review Mac" && app.hubs.count == 2)
    menu.editDeviceRename("Editing Mac")
    menu.submitDeviceRename()
    try expect(f.written.isEmpty && !menu.canSubmitDeviceRename)
    menu.cancelDeviceRename()
    menu.beginDeviceRename(mac)
    menu.editDeviceRename("Editing Mac")
    menu.submitDeviceRename()
    let success = try f.action(.setDeviceHostName)
    let refreshedInventory = [inventory[0].merging(localName) { _, latest in latest },
                              inventory[1].merging(remoteCleared) { _, latest in latest }] + Array(inventory.dropFirst(2))
    try f.receive(.state, localReceipt.merging(["request_id": success["request_id"]!, "devices": refreshedInventory,
        "hubs": [storeHub(), storeHub("personal")], "listeners": []]) { _, latest in latest })
    try expect(menu.deviceRename == nil && menu.devices.first?.title == "This Mac · Editing Mac")

    menu.selectHub("personal")
    _ = try f.action(.openMenu)
    let legacy = try menu.devices.first { $0.title == "Home Laptop" }.unwrap("Missing older Hub device")
    try expect(!legacy.supportsRename && !menu.canBeginDeviceRename(legacy))
    menu.beginDeviceRename(legacy)
    menu.beginDeviceRename(remote)
    try expect(menu.deviceRename == nil && f.written.isEmpty)
}

@MainActor
private func namelessDeviceClear() throws {
    // Replay the clear-legacy state from companion_decodes_real_hub_device_rename_and_clear_readbacks.
    // The receipt carries null; the same frame's inventory uses the legacy empty string.
    let cleared: [String: Any] = ["host_id": "fleet-host-01", "host_name": NSNull(), "custom_host_name": NSNull(),
                                  "reported_host_name": NSNull(), "reported_display_host_name": NSNull(), "supports_device_rename": true]
    for fullSnapshot in [true, false] {
        let f = StoreFixture(), app = f.app, menu = app.menu
        try deviceRenameSnapshot(f)
        let device = try menu.devices.first { $0.title == "Workshop" }.unwrap("Missing renamed device")
        let others = app.deviceInventory.filter { $0.key != device.key }
        // A page-sized registration can carry only the original report. Both
        // surfaces use the owner's Hub-specific device inventory in preference.
        let peer = try decode(RemotePeer.self, storePeer("review", host: "fleet-host-01"))
        try expect(app.workspace.deviceName(for: peer) == device.title)
        menu.beginDeviceRename(device)
        menu.editDeviceRename("")
        menu.submitDeviceRename()
        let action = try f.action(.setDeviceHostName)
        let id = try (action["request_id"] as? String).unwrap("Missing clear request ID")
        try expect(action["host_name"] as? String == "" && app.isPending(id) && !menu.canCancelDeviceRename)
        var receipt = try daemonFrames()[3]
        receipt["request_id"] = id
        receipt["source_op"] = "set_device_host_name"
        receipt["device_name"] = cleared
        for invalid in [cleared.merging(["host_id": "spare"]) { _, value in value }, cleared.filter { $0.key != "host_name" }] {
            try f.receive(.state, receipt.merging(["device_name": invalid]) { _, value in value })
            try expect(app.isPending(id) && menu.deviceRename?.pending != nil)
        }
        if fullSnapshot {
            var devices = try (daemonFrames()[2]["devices"] as? [[String: Any]]).unwrap("Missing inventory")
            devices[1].merge(cleared) { _, value in value }
            devices[1]["host_name"] = ""
            devices[1]["device_control"] = NSNull()
            receipt["devices"] = devices
            receipt["hubs"] = [storeHub(), storeHub("personal")]
            receipt["listeners"] = []
        }
        try f.receive(.state, receipt)
        try expect(!app.isPending(id) && menu.deviceRename == nil && app.drafts[.deviceRename] == nil)
        try expect(app.deviceInventory.filter { $0.key != device.key } == others)
        let fallback = try menu.devices.first { $0.key == device.key }.unwrap("Cleared device disappeared")
        try expect(fallback.title == "Remote Device" && fallback.name?.reportedName == nil)
        try expect(fallback.name?.effectiveName == (fullSnapshot ? "" : nil))
        menu.beginDeviceRename(fallback)
        try expect(menu.canCancelDeviceRename && app.drafts[.deviceRename]?.text.wrappedValue == "")
        menu.cancelDeviceRename()
        try expect(menu.deviceRename == nil && f.written.isEmpty)
    }
}

@MainActor
private func directoryStore() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot(fields: ["directory_revision": ["order": ["work"], "by_hub": ["work": "revision-one"]]])
    workspace.open()
    let one = try f.action(.openDirectory)
    var query = workspace.query
    query.text = .init(wrappedValue: "e\u{301}")
    workspace.changeQuery(query)
    let two = try f.action(.queryDirectory)
    query.text = .init(wrappedValue: "\u{e9}")
    workspace.changeQuery(query)
    let three = try f.action(.queryDirectory)
    query.text = .init(wrappedValue: "e\u{301}")
    workspace.changeQuery(query)
    let four = try f.action(.queryDirectory)
    for old in [one, two, three] { try f.directory(old, fields: ["peers": [storePeer("stale")]]) }
    try expect(workspace.directory == nil && workspace.queryPending)
    let ranked = [storePeer("rank-first", host: "desktop"), storePeer("rank-second", host: "cloud", hub: "personal", own: false)]
    let sameNamed = [ranked[0].merging(["host_name": "Studio.local"]) { _, update in update },
                     ranked[1].merging(["host_name": "STUDIO.local"]) { _, update in update }]
    try f.directory(four, fields: ["peers": sameNamed])
    try expect(workspace.deviceTitle(.init(wrappedValue: "desktop")) == "Studio · desktop" &&
               workspace.deviceTitle(.init(wrappedValue: "cloud")) == "STUDIO · cloud", "Case-insensitive device names must both disambiguate")
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["peers": ranked])
    try expect(workspace.deviceTitle(.init(wrappedValue: "desktop")) == "desktop" &&
               workspace.deviceTitle(.init(wrappedValue: "cloud")) == "cloud", "A replacement page must drop stale collisions")
    try expect(workspace.peers.map(\.session_id) == ["rank-first", "rank-second"] && workspace.peers.first?.about == "Daemon ranked snippet")
    let external = try workspace.peers.last.unwrap("No remote result")
    try expect(workspaceLocation(repo: external.repo, branch: external.branch, cwd: external.cwd) == "acme/service @ review")
    try expect(deviceDisplayName(external.host_name) == "cloud")
    try expect(workspace.showsDeviceFilter && workspace.selectedDeviceScope == .all)
    workspace.selectDeviceScope(.device(.init(wrappedValue: "desktop")))
    try expect(workspace.visiblePeers.count == 1 && f.written.isEmpty)
    var clipboard: [String] = []
    workspace.copyText = { clipboard.append($0); return true }
    try expect(!workspace.copyAddress(external) && clipboard.isEmpty && f.written.isEmpty)
    workspace.selectDeviceScope(.all)
    workspace.copyText = { clipboard.append($0); return false }
    try expect(!workspace.copyAddress(external) && f.written.isEmpty)
    workspace.copyText = { clipboard.append($0); return true }
    try expect(workspace.copyAddress(external) && workspace.isOpen)
    try expect(clipboard == ["canonical-rank-second", "canonical-rank-second"])
    try expect(f.action(.recordDirectoryReference)["scoped_id"] as? String == "personal:rank-second")
    let key = WorkspaceStore.addressCopyKey(external.scoped_id)
    let feedback = f.app.copyFeedback
    try expect(workspace.copyFeedback === feedback && f.app.menu.copyFeedback === feedback && f.app.settings.copyFeedback === feedback)
    try expect(feedback.result(for: key) == .copied)
    try expect(feedback.result(for: .init(endpoint: key.endpoint, action: .mcpURL)) == nil)
    try expect(feedback.result(for: WorkspaceStore.addressCopyKey("work:rank-second")) == nil)
    try f.snapshot(fields: ["directory_revision": ["order": ["personal"], "by_hub": ["personal": "revision-one"]]])
    let sameCountSwap = try f.action(.queryDirectory)
    try f.directory(four, fields: ["peers": [storePeer("stale")]])
    try expect(workspace.peers.map(\.session_id) == ["rank-first", "rank-second"] && workspace.directoryActionPeer == nil)
    workspace.close()
    _ = try f.action(.closeDirectory)
    workspace.open()
    let newVisit = try f.action(.openDirectory)
    try f.directory(sameCountSwap, fields: ["peers": ranked])
    try expect(workspace.peers.isEmpty)
    try f.directory(newVisit, fields: ["peers": [storePeer("new")]])
    try expect(workspace.peers.first?.session_id == "new")
    let priorVisit = workspace.queryScope
    try f.snapshot(fields: ["fleet": [storeFleet(2, local: false, host: "studio")]])
    let device = try f.app.menu.devices.last.unwrap("No Studio device")
    let directoryDevice = try f.app.menu.directoryDevice(device).unwrap("No Directory handoff")
    let id = directoryDevice.id
    workspace.openDeviceDirectory(directoryDevice)
    _ = try f.action(.closeDirectory)
    let filteredVisit = try f.action(.openDirectory)
    try expect(filteredVisit["hub"] as? String == "work" && workspace.queryScope?.visit != priorVisit?.visit)
    try expect(workspace.selectedDeviceScope == .device(id) && workspace.showsDeviceFilter)
    try f.directory(newVisit, fields: ["peers": [storePeer("stale", host: "studio")]])
    try expect(workspace.visiblePeers.isEmpty)
    try f.directory(filteredVisit, fields: ["peers": [storePeer("only-match", host: "studio")]])
    try expect(workspace.visiblePeers.map(\.session_id) == ["only-match"])
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["peers": [storePeer("unrelated")]])
    try expect(workspace.visiblePeers.isEmpty && workspace.selectedDeviceScope == .device(id))
    workspace.selectDeviceScope(.all)
    try expect(workspace.visiblePeers.map(\.session_id) == ["unrelated"])
}

@MainActor
private func sessionRenameStore() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    let app = f.app, menu = app.menu
    func renameRow(_ number: Int, binding: Int, title: String, user: String = "alice") -> [String: Any] {
        storeFleet(number, local: true, host: "desktop").merging([
            "user": user, "title": title, "can_rename": true,
            "local_binding": ["listener_id": "listener-\(number)", "generation": binding,
                              "status": "ACTIVE", "revision": "binding-\(binding)"]
        ]) { _, new in new }
    }
    func fleetRow(_ listener: String) throws -> FleetEntry {
        try menu.devices.flatMap(\.sessions).first { $0.listener_id == listener }.unwrap("Missing Fleet row \(listener)")
    }
    func takeRename(_ generation: Int, title: String, principal: String = "alice") throws -> (id: String, action: [String: Any]) {
        let action = try f.action(.renameSession)
        let binding = action["expected_binding"] as? [String: Any]
        let authority = action["expected_authority"] as? [String: Any]
        let id = try (action["request_id"] as? String).unwrap("Missing rename request ID")
        try expect(action["hub"] as? String == "work" && action["listener_id"] as? String == "listener-1" &&
                   action["session_id"] as? String == "session-1" && action["harness"] as? String == "agent" &&
                   binding?["generation"] as? Int == generation && binding?["listener_id"] as? String == "listener-1" &&
                   authority?["principal_id"] as? String == principal && action["title"] as? String == title &&
                   app.isPending(id) && f.written.isEmpty, "Rename did not use the reviewed row, binding, and authority")
        return (id, action)
    }
    func refuse(_ request: (id: String, action: [String: Any]), _ detail: String, stale: Bool = false) throws {
        let target = request.action.filter { ["hub", "listener_id", "session_id", "harness"].contains($0.key) }
        let authority = try request.action["expected_authority"].unwrap("Missing rename authority")
        try f.receive(.error, ["request_id": request.id, "source_op": "rename_session", "ok": false,
                              "committed": false, "receipt_authority": authority, "target": target,
                              "error_code": stale ? "STALE_GENERATION" : "INVALID_INPUT", "error": detail])
    }

    let sibling = renameRow(2, binding: 1, title: "Sibling title")
    var row = renameRow(1, binding: 1, title: "Original title")
    try f.snapshot(fields: ["fleet": [row, sibling]])
    let fleet = try fleetRow("listener-1"), otherFleet = try fleetRow("listener-2")
    menu.beginRename(fleet)
    menu.editRename("Fleet draft")
    menu.submitRename()
    let fleetRefusal = try takeRename(1, title: "Fleet draft")
    let fleetDraft = try app.drafts[.rename].unwrap("Missing Fleet draft")
    try expect(menu.sessionRename?.saving == true && menu.isEditingSession(fleet) && !menu.isEditingSession(otherFleet))
    try refuse(fleetRefusal, "Fleet rename refused")
    try expect(!app.isPending(fleetRefusal.id) && menu.sessionRename?.saving == false &&
               menu.renameFeedback(for: fleet) == "Fleet rename refused" && menu.canSubmitRename(fleet) &&
               !menu.canSubmitRename(otherFleet) && app.drafts[.rename] == fleetDraft && app.alert == nil)
    try expect(try fleetRow("listener-1").title == "Original title" && fleetRow("listener-2").title == "Sibling title")
    menu.submitRename()
    let staleFleet = try takeRename(1, title: "Fleet draft")
    row = renameRow(1, binding: 2, title: "Replacement title")
    try f.snapshot(fields: ["fleet": [row, sibling]])
    let replacement = try fleetRow("listener-1")
    try expect(!app.isPending(staleFleet.id) && menu.sessionRename?.saving == false &&
               menu.sessionRename?.feedback?.contains("Your draft was kept") == true && menu.canCancelRename &&
               !menu.isEditingSession(replacement) && !menu.canSubmitRename(replacement) && app.drafts[.rename] == fleetDraft)
    menu.cancelRename()
    try expect(menu.sessionRename == nil && app.drafts[.rename] == nil)

    func renameReadback(_ request: (id: String, action: [String: Any]),
                        fleet: [[String: Any]], target overrides: [String: Any] = [:], ok: Bool = true) throws {
        let target = request.action.filter { ["hub", "listener_id", "session_id", "harness", "host_id"].contains($0.key) }
        let authority = try request.action["expected_authority"].unwrap("Missing rename authority")
        try f.receive(.state, ["request_id": request.id, "source_op": "rename_session", "ok": ok, "committed": true,
                              "receipt_authority": authority, "target": target.merging(overrides) { _, latest in latest },
                              "hubs": [storeHub()], "listeners": [], "fleet": fleet])
    }
    menu.beginRename(replacement)
    menu.editRename("Unconfirmed draft")
    menu.submitRename()
    let timedOut = try takeRename(2, title: "Unconfirmed draft")
    let kept = try app.drafts[.rename].unwrap("Missing submitted Fleet draft")
    let lateRows = [renameRow(1, binding: 2, title: "Unconfirmed draft"), renameRow(2, binding: 1, title: "Stale sibling title")]
    // Advancing the existing fixture clock makes the public receipt path retire
    // this attempt as unknown, rather than apply the late matching commit.
    f.now += ReceiptTracker.timeout
    try renameReadback(timedOut, fleet: lateRows)
    try expect(!app.isPending(timedOut.id) && menu.sessionRename?.saving == false &&
               menu.renameFeedback(for: replacement)?.contains("could not confirm the rename") == true &&
               menu.canCancelRename && !menu.canSubmitRename(replacement) && app.drafts[.rename] == kept && app.alert == nil,
               "Timeout must leave the same draft available for review, not settle as a commit")
    try expect(try fleetRow("listener-1") == replacement && fleetRow("listener-2") == otherFleet)

    menu.cancelRename()
    menu.beginRename(replacement)
    menu.editRename("Reviewed title")
    menu.submitRename()
    let retry = try takeRename(2, title: "Reviewed title")
    let retryDraft = try app.drafts[.rename].unwrap("Missing replacement Fleet draft")
    try expect(retry.id != timedOut.id && retryDraft.generation != kept.generation)
    for (request, target) in [(timedOut, [:]), (retry, ["listener_id": "listener-2", "session_id": "session-2"])] {
        try renameReadback(request, fleet: lateRows, target: target)
        try expect(app.isPending(retry.id) && menu.sessionRename?.saving == true && menu.isEditingSession(replacement) &&
                   !menu.isEditingSession(otherFleet) && app.drafts[.rename] == retryDraft && app.alert == nil,
                   "Old ID or wrong target settled the replacement Fleet attempt")
        try expect(try fleetRow("listener-1") == replacement && fleetRow("listener-2") == otherFleet)
    }
    row = renameRow(1, binding: 2, title: "Reviewed title")
    try renameReadback(retry, fleet: [row, sibling])
    try expect(!app.isPending(retry.id) && menu.sessionRename == nil && app.drafts[.rename] == nil && app.alert == nil)
    try expect(try fleetRow("listener-1").title == "Reviewed title" && fleetRow("listener-2") == otherFleet)

    workspace.open()
    let renameQuery = workspace.query
    try f.directory(f.action(.openDirectory), fields: ["peers": [row, sibling]])
    let inspector = try workspace.peers.first.unwrap("Missing Inspector row")
    let otherPeer = try workspace.peers.last.unwrap("Missing Inspector sibling")
    let selection = WorkspaceStore.DirectorySelection.peer(.init(wrappedValue: inspector.routeID))
    let otherSelection = WorkspaceStore.DirectorySelection.peer(.init(wrappedValue: otherPeer.routeID))
    workspace.selectDirectory(selection)
    workspace.beginInspectorRename(inspector)
    workspace.editInspectorRename("Inspector draft", peer: inspector)
    workspace.saveInspectorRename(inspector)
    let inspectorRefusal = try takeRename(2, title: "Inspector draft")
    let inspectorDraft = try workspace.inspectorRenameText(for: inspector).unwrap("Missing Inspector draft")
    try refuse(staleFleet, "Old Fleet binding", stale: true)
    try expect(workspace.inspectorRename?.pending == true && workspace.inspectorRename?.failure == nil &&
               workspace.inspectorRenameText(for: inspector) == inspectorDraft && menu.sessionRename == nil)

    var onlySibling = renameQuery
    onlySibling.text = .init(wrappedValue: "Sibling")
    workspace.changeQuery(onlySibling)
    try f.directory(f.action(.queryDirectory), fields: ["peers": [sibling]])
    workspace.selectDirectory(otherSelection)
    try expect(workspace.inspectorRename?.pending == true && workspace.directoryActionPeer == otherPeer)
    try refuse(inspectorRefusal, "Inspector rename refused")
    try expect(!app.isPending(inspectorRefusal.id) && workspace.inspectorRename?.pending == false &&
               workspace.inspectorRename?.failure == "Inspector rename refused" && workspace.directoryActionPeer == otherPeer &&
               workspace.inspectorRenameText(for: otherPeer) == nil && app.drafts[.rename] == inspectorDraft && app.alert == nil)
    workspace.changeQuery(renameQuery)
    try f.directory(f.action(.queryDirectory), fields: ["peers": [row, sibling]])
    workspace.selectDirectory(selection)
    try expect(workspace.directoryActionPeer == inspector && workspace.inspectorRenameText(for: inspector) == inspectorDraft &&
               workspace.canSaveInspectorRename(inspector))
    workspace.saveInspectorRename(inspector)
    let partial = try takeRename(2, title: "Inspector draft")
    try renameReadback(partial, fleet: [row, sibling], ok: false)
    try expect(!app.isPending(partial.id) && workspace.canSaveInspectorRename(inspector) &&
               workspace.inspectorRename?.failure != nil && workspace.inspectorRenameText(for: inspector) == inspectorDraft)
    workspace.saveInspectorRename(inspector)
    let staleInspector = try takeRename(2, title: "Inspector draft")
    let reboundRow = renameRow(1, binding: 3, title: "Rebound title")
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["peers": [reboundRow, sibling]])
    try expect(workspace.directoryActionPeer?.local_binding?.generation == 3 && app.isPending(staleInspector.id) &&
               workspace.inspectorRename?.pending == true && workspace.inspectorRenameText(for: otherPeer) == nil)

    let replacementAuthority = storeAuthority().merging(["principal_id": "bob", "epoch": 8]) { _, new in new }
    let replacementHub = storeHub("work", ["user": "bob", "principal_id": "bob", "authority_epoch": 8,
                                            "action_authority": replacementAuthority])
    let newRow = renameRow(1, binding: 4, title: "Other account title", user: "bob")
    try f.snapshot(hubs: [replacementHub], fields: ["fleet": [newRow]])
    try expect(!app.isPending(staleInspector.id) && workspace.inspectorRename == nil &&
               app.drafts[.rename] == nil && workspace.hasParkedDrafts)
    try f.directory(f.action(.queryDirectory), fields: ["peers": [newRow]])
    let newPeer = try workspace.peers.first.unwrap("Missing replacement account's row")
    workspace.selectDirectory(selection)
    workspace.beginInspectorRename(newPeer)
    workspace.editInspectorRename("Other account draft", peer: newPeer)
    workspace.saveInspectorRename(newPeer)
    let newSave = try takeRename(4, title: "Other account draft", principal: "bob")
    let newDraft = try workspace.inspectorRenameText(for: newPeer).unwrap("Missing replacement account's draft")
    try refuse(staleInspector, "Old Inspector binding", stale: true)
    try expect(app.isPending(newSave.id) && workspace.inspectorRename?.pending == true &&
               workspace.inspectorRename?.failure == nil && workspace.inspectorRenameText(for: newPeer) == newDraft &&
               workspace.directoryActionPeer == newPeer && newDraft.generation != inspectorDraft.generation)
    try refuse(newSave, "Replacement rename refused")
    try expect(!app.isPending(newSave.id) && workspace.inspectorRename?.pending == false &&
               workspace.inspectorRename?.failure == "Replacement rename refused" && workspace.inspectorRenameText(for: newPeer) == newDraft)
    try expect(workspace.cancelInspectorRename())

    try f.snapshot(fields: ["fleet": [row, sibling]])
    try f.directory(f.action(.queryDirectory), fields: ["peers": [row, sibling]])
    workspace.selectDirectory(selection)
    let restored = try workspace.inspectorRenameText(for: inspector).unwrap("Original owner lost their parked draft")
    try expect(restored.text == inspectorDraft.text && restored.original == inspectorDraft.original &&
               workspace.inspectorRename?.pending == false && workspace.inspectorRename?.failure?.contains("could not be confirmed") == true &&
               workspace.canSaveInspectorRename(inspector) && !workspace.hasParkedDrafts && workspace.inspectorRenameText(for: otherPeer) == nil)
    try expect(workspace.cancelInspectorRename())
    try expect(app.drafts[.rename] == nil && workspace.inspectorRename == nil && f.written.isEmpty)
    workspace.beginInspectorRename(inspector)
    workspace.editInspectorRename("Draft on removed Hub", peer: inspector)
    try f.snapshot(hubs: [replacementHub])
    try expect(workspace.hasParkedDrafts && workspace.inspectorRename == nil)
    try f.snapshot(hubs: [])
    try expect(!workspace.hasParkedDrafts && app.drafts.isEmpty)
}

@MainActor
private func cloudPlacementAndFilters(verifyBackings: Bool = false) throws {
    let f = StoreFixture(), workspace = f.app.workspace, menu = f.app.menu
    let cloudID = "cloud-remote-mcp" // A valid physical ID, not a filter sentinel.
    let locatedID = "hosted-route"
    let hostedAttachment: [String: Any] = ["location": "hub", "host_id": locatedID, "display_name": "Hub",
                                          "availability": "ACTIVE", "is_local": false]
    let physicalAttachment: [String: Any] = ["location": "device", "host_id": cloudID, "display_name": "Build Mac",
                                            "availability": "ACTIVE", "is_local": false]
    func fleet(_ id: Int, _ host: String, _ fields: [String: Any]) -> [String: Any] {
        storeFleet(id, local: false, host: host).merging(fields) { _, new in new }
    }
    try f.snapshot(hubs: [storeHub(), storeHub("personal")], fields: ["fleet": [fleet(1, "hub", ["host_name": "Hub", "harness": "mcp"]),
                                     fleet(2, locatedID, ["attachments": [hostedAttachment], "harness": "mcp"]),
                                     fleet(3, cloudID, ["host_name": "Build Mac"])],
                            "devices": ["hub", locatedID].map { ["hub": "work", "host_id": $0, "host_name": "Hub",
                                                                  "is_local": false, "supports_device_rename": true] as [String: Any] }])
    let cloud = try menu.cloudRemoteMCP.unwrap("No Cloud / Remote MCP fleet group")
    try expect(menu.devices.map(\.title) == ["This Mac", "Build Mac"] && menu.displayedDevices.last == cloud)
    try expect(cloud.title == "Cloud / Remote MCP" && cloud.sessions.map(\.session_id) == ["session-1", "session-2"])
    try expect(cloud.hostID == nil && !cloud.supportsRename && !menu.canBeginDeviceRename(cloud) && !cloud.canManage)
    try expect(menu.directoryDevice(cloud) == nil && menu.stopSnapshot(host: "hub") == nil && menu.stopSnapshot(host: locatedID) == nil)
    try expect(menu.activeSessionCount == 3 && menu.deviceFilterMenu.showsResetDivider)
    try expect(menu.deviceFilterMenu.reset == .init(id: nil, title: "All Devices"))
    try expect(menu.deviceFilterMenu.sections.flatMap(\.choices).map(\.title) == ["This Mac", "Build Mac"])
    menu.selectDevice(.remote(.init(wrappedValue: cloudID)))
    try expect(menu.displayedDevices.map(\.title) == ["This Mac", "Build Mac"] && menu.displayedActiveCount == 1)
    menu.selectDevice(nil)
    try expect(menu.displayedDevices.last == cloud)

    workspace.open()
    let scoped = storePeer("located", host: locatedID).merging(["host_name": "Hub", "harness": "mcp",
                                                                 "attachments": [hostedAttachment]]) { _, new in new }
    let mixed = storePeer("mixed", host: cloudID).merging(["harness": "human", "attachments": [hostedAttachment, physicalAttachment]]) { _, new in new }
    try f.directory(f.action(.openDirectory), fields: ["peers": [storePeer("reserved", host: "hub").merging(["host_name": "Hub", "harness": "mcp"]) { _, new in new },
                                                               scoped, storePeer("physical", host: cloudID), mixed]])
    let physical = WorkspaceStore.DeviceScope.device(.init(wrappedValue: cloudID))
    try expect(workspace.deviceIDs.map(\.wrappedValue) == [cloudID] && workspace.showsDeviceFilter)
    try expect(workspace.deviceFilterMenu.reset.title == "All Devices" && workspace.deviceFilterMenu.showsResetDivider)
    try expect(workspace.deviceFilterMenu.sections.map { $0.choices.map(\.id) } == [[physical], [.cloudRemoteMCP]])
    try expect(workspace.peers.prefix(2).map { workspace.deviceName(for: $0) } == ["Remote MCP", "Remote MCP"])
    workspace.selectDeviceScope(.cloudRemoteMCP)
    try expect(workspace.selectedDeviceScope == .cloudRemoteMCP && workspace.visiblePeers.compactMap(\.session_id) == ["reserved", "located", "mixed"])
    workspace.selectDeviceScope(physical)
    try expect(workspace.visiblePeers.compactMap(\.session_id) == ["physical", "mixed"])
    // These sender fields are checked against the live daemon's Activity projection in Rust.
    let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        .appendingPathComponent("../../crates/cito-native/tests/activity-senders.json")
    let fields = try (JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: [String: Any]])
        .unwrap("Missing sender projections")
    let expected = ["hosted": ("From", "Remote MCP (via Hub)"), "channel": ("From", "mail (via Hub)"),
                    "physical": ("From device", "Hub"), "legacy": ("From", "mail")]
    let inbox = f.app.inbox
    inbox.open(mode: .activity)
    let rows = fields.map { id, sender in storeRow(id).merging(sender) { _, new in new } }
    try f.activity(f.action(.openDirectory), rows: rows)
    try expect(Set(inbox.activityRows.map(\.signal_id)) == Set(expected.keys))
    for sender in inbox.activityRows {
        let location = try inbox.senderLocation(for: sender).unwrap("Missing sender location")
        try expect((location.label, location.value) == expected[sender.signal_id]!)
    }
    for host in [nil, "laptop-a"] as [String?] {
        var row = storeRow().merging(fields["hosted"]!) { _, new in new }
        row["from_host_id"] = host
        let location = inbox.senderLocation(for: try decode(ActivityItem.self, row))
        try expect(location?.label == (host == nil ? "From" : "From device") && location?.value == "Hub")
    }
    workspace.selectDeviceScope(.all)
    try expect(workspace.visiblePeers.count == 4 && f.written.isEmpty)
    guard verifyBackings else { return }

    let peer = try workspace.visiblePeers.first.unwrap("Missing Hub-hosted peer")
    workspace.selectDirectory(.peer(.init(wrappedValue: peer.routeID)))
    let directory = SurfaceHost(QuickSearchView(store: workspace, copyAddress: { _ in false }, close: {}), width: 760)
    defer { directory.window.contentViewController = nil }
    let locations = try directory.backing().2.filter { $0.0.string.contains("Remote MCP") }
    try expect(locations.contains { $0.1.midX < 0.52 } && locations.contains { $0.1.midX > 0.52 },
               "Remote MCP must be visible in both the results and Inspector")
    let directoryText = try directory.backing().2.map { $0.0.string }.joined(separator: " ")
    try expect(!directoryText.contains("Hub · work") && !directoryText.contains("Hub · personal"), directoryText)
    for filter in ["All Types", "All Devices", "All Hubs"] { try directory.expectLabel(filter) }
    workspace.selectDeviceScope(.cloudRemoteMCP)
    directory.layout()
    try directory.expectLabel("Cloud / Remote MCP", contrast: true)
    directory.window.setContentSize(.init(width: 320, height: 240))
    directory.layout()
    let compact = try directory.backing().2.map { $0.0.string }.joined(separator: " ")
    for label in ["Search Directory", "All Types", "All Hubs", "Cloud"] {
        try expect(compact.contains(label), "Missing \(label) at minimum window size: \(compact)")
    }

    for sender in inbox.activityRows {
        let (label, value) = expected[sender.signal_id]!
        for showDetails in [false, true] {
            let reader = SurfaceHost(InboxReader(store: inbox, app: f.app, copyFeedback: f.app.copyFeedback,
                                                item: sender, compose: { _ in }, details: .constant(showDetails)), width: 560, height: 390)
            defer { reader.window.contentViewController = nil }
            let (_, _, lines) = try reader.backing()
            let labels = lines.map { $0.0.string }.joined(separator: " ")
            try expect(labels.contains(value) && (label == "From device" || !labels.contains("From device:")), labels)
            if showDetails {
                try expect(labels.contains("\(label): \(value)"), labels)
            } else {
                let context = lines.first { $0.0.string.contains(value) }
                let body = lines.first { $0.0.string.contains("Raw message") }
                try expect(try body.unwrap("No message body").1.maxY < context.unwrap("No sender location").1.minY,
                           "The document must start below reader metadata")
            }
        }
    }
}

@MainActor
private func structuredFilterMenus() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try expect(workspace.directoryTypeMenu.showsResetDivider, "People is a choice even without plugin metadata")
    try expect(!workspace.deviceFilterMenu.showsResetDivider && !workspace.hubFilterMenu.showsResetDivider &&
               !f.app.inbox.hubFilterMenu.showsResetDivider && !f.app.menu.deviceFilterMenu.showsResetDivider)
    let apps = [("pi", "Pi", "agent-harness", 0), ("codex", "Codex", "agent-harness", 1),
                ("claude", "Claude Code", "agent", 2), ("antigravity", "Antigravity", "agent-harness", 3),
                ("mcp", "MCP", "agent", 4), ("mail", "Mail", "human-channel", 5)]
    let metadata = apps.reversed().map { id, name, kind, order in
        ["id": id, "display_name": name, "kind": kind, "order": order,
         "sf_symbol": "bolt", "tint": "blue", "tier": "stable"] as [String: Any]
    }
    try f.snapshot(hubs: [storeHub(), storeHub("personal", ["enabled": false])], fields: ["harnesses": metadata])
    let types = workspace.directoryTypeMenu
    try expect(types.reset == .init(id: .all, title: "All Types") && types.showsResetDivider)
    try expect(types.sections.map(\.title) == [nil, "Agent Apps", nil])
    try expect(types.sections.map { $0.choices.map(\.title) } == [["People"], ["Pi", "Codex", "Claude Code", "Antigravity"], ["Remote MCP"]])
    try expect(types.sections.last?.choices.first?.id == .harness("mcp"))
    for store in [workspace, f.app.inbox] {
        try expect(store.hubFilterMenu.reset == .init(id: "", title: "All Hubs") && store.hubFilterMenu.showsResetDivider)
        try expect(store.hubFilterMenu.sections.flatMap(\.choices).map(\.id) == ["work"])
    }
    workspace.open()
    _ = try f.action(.openDirectory)
    for (type, harness, mode) in [(WorkspaceStore.DirectoryType.people, "human", "human"), (.harness("mcp"), "mcp", "plugin"), (.all, "all", "all")] {
        let current = workspace.selectedDirectoryType
        let coordinator = CitoSectionedFilterMenu<WorkspaceStore.DirectoryType>.Coordinator()
        let menu = NSMenu()
        let filter = CitoSectionedFilterMenu(title: types.reset.title, accessibilityTitle: "Type filter", isActive: current != .all,
            reset: types.reset, sections: types.sections, selected: current, select: workspace.selectDirectoryType)
        filter.addChoices(to: menu, target: coordinator)
        let heading = try menu.item(withTitle: "Agent Apps").unwrap("Missing heading in the native menu")
        try expect(!heading.isEnabled && heading.action == nil && heading.view != nil)
        let choices = [types.reset] + types.sections.flatMap(\.choices)
        let actions = menu.items.filter { $0.action != nil }
        try expect(actions.map(\.title) == choices.map(\.title))
        try expect(actions.filter { $0.state == .on }.map(\.title) == choices.filter { $0.id == current }.map(\.title))
        let index = try choices.firstIndex { $0.id == type }.unwrap("Missing selectable type")
        let item = actions[index]
        let action = try item.action.unwrap("Missing native choice action")
        try expect(NSApplication.shared.sendAction(action, to: item.target, from: item))
        let request = try f.action(.queryDirectory)
        try expect(workspace.selectedDirectoryType == type && request["harness"] as? String == harness && request["harness_mode"] as? String == mode)
        try expect(WorkspaceFilterMenu(model: workspace.directoryTypeMenu, selected: workspace.selectedDirectoryType,
                                       accessibilityTitle: "Type filter", select: workspace.selectDirectoryType).isActive == (type != .all))
    }
    for store in [workspace, f.app.inbox] {
        for hub in ["work", ""] {
            var query = store.query
            query.hub = hub
            store.changeQuery(query)
            try expect(WorkspaceFilterMenu(model: store.hubFilterMenu, selected: store.query.hub,
                                           accessibilityTitle: "Hub filter", select: { _ in }).isActive == !hub.isEmpty)
        }
    }
}

@MainActor
private func directoryMessagingEligibility() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    workspace.open()
    let payloads = [storePeer("allowed"), storePeer("blocked").merging(["can_message": false]) { _, new in new },
                    storePeer("self").merging(["harness": "human"]) { _, new in new },
                    storePeer("other", own: false).merging(["harness": "human"]) { _, new in new },
                    storePeer("missing").merging(["scoped_id": "", "can_message": true]) { _, new in new }]
    try f.directory(f.action(.openDirectory), fields: ["peers": payloads])
    for (index, json) in payloads.enumerated() {
        let peer = try decode(RemotePeer.self, json)
        let allowed = index == 0 || index == 3
        try expect(peer.canMessage == allowed)
        try expect(workspace.canMessage(peer) == allowed)
    }
    let allowed = try decode(RemotePeer.self, payloads[0])
    workspace.refresh()
    try expect(!workspace.canMessage(allowed), "A mounted but no longer current row must not start a message")
}

@MainActor
private func directoryActionsAndEscape() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    var query = workspace.query
    query.text = .init(wrappedValue: "project")
    workspace.changeQuery(query)
    workspace.open()
    let rows = [storePeer("first"), storePeer("second")]
    try f.directory(f.action(.openDirectory), fields: ["peers": rows])
    try expect(workspace.directoryActionPeer == nil)
    workspace.selectDirectory(.peer(.init(wrappedValue: "work:second")))
    try expect(workspace.directoryActionPeer?.session_id == "second")
    workspace.selectDirectory(nil)
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["peers": [rows[1]], "matched_count": 2])
    try expect(workspace.directoryActionPeer == nil, "One visible row is not unique on a truncated page")
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["peers": [rows[1]]])
    try expect(workspace.directoryActionPeer?.session_id == "second")
    try expect(workspace.openComposer(hub: "work", target: "work:second", display: "Second"))
    workspace.editComposer("Unsent text")
    let pinnedDraft = workspace.draft?.pin
    var renameCancels = 0
    func cancelRename() -> Bool { renameCancels += 1; return true }
    try expect(workspace.handleDirectoryEscape(searchFocused: false, cancelRename: cancelRename))
    try expect(renameCancels == 1 && f.app.confirmation == nil && workspace.query.text == query.text)
    try expect(workspace.handleDirectoryEscape(searchFocused: true, cancelRename: cancelRename))
    try expect(renameCancels == 1 && f.app.confirmation == nil && workspace.isOpen)
    try expect(workspace.draft?.text == "Unsent text" && workspace.draft?.pin == pinnedDraft && workspace.query.text.wrappedValue.isEmpty)
    try expect(f.action(.queryDirectory)["query"] as? String == "")
    try expect(workspace.handleDirectoryEscape(searchFocused: true, cancelRename: { false }))
    let discard = try f.app.confirmation.unwrap("Empty search should review the dirty draft")
    try expect(discard.defaultAction == .cancel && workspace.draft?.text == "Unsent text")
    f.app.resolveConfirmation(discard.id, accepted: false)
    workspace.changeQuery(query)
    _ = try f.action(.queryDirectory)
    try expect(workspace.handleDirectoryEscape(searchFocused: false, cancelRename: { false }))
    f.app.resolveConfirmation(try f.app.confirmation.unwrap("Unfocused search should review the dirty draft").id, accepted: true)
    try expect(workspace.draft == nil && workspace.query.text == query.text)
    try expect(workspace.handleDirectoryEscape(searchFocused: false, cancelRename: { false }))
    try expect(workspace.isOpen && workspace.query.text.wrappedValue.isEmpty && f.app.confirmation == nil)
    try expect(f.action(.queryDirectory)["query"] as? String == "")
    try expect(!workspace.handleDirectoryEscape(searchFocused: false, cancelRename: { false }) && f.written.isEmpty)
}

@MainActor
private func directoryHotkeyReuse() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    var visit = DirectoryVisit<String>()
    visit.open(reusing: false, returnTo: nil)
    workspace.open()
    try f.directory(f.action(.openDirectory), fields: ["peers": [storePeer("picker")]])
    let peer = try workspace.directoryActionPeer.unwrap("No copy target")
    visit.open(reusing: true, returnTo: "Editor")
    try expect(visit.caller == nil, "Hotkey attached a caller to an ordinary Directory window")
    workspace.copyText = { $0 == "canonical-picker" }
    var closeCount = 0
    func closePicker() { closeCount += 1 }
    try expect(visit.completeCopy(workspace.copyAddress(peer), closePicker: closePicker) && closeCount == 0 && workspace.isOpen)
    try expect(f.action(.recordDirectoryReference)["scoped_id"] as? String == "work:picker")
    visit.close()
    visit.open(reusing: false, returnTo: "Editor")
    visit.open(reusing: true, returnTo: "Other Editor")
    try expect(visit.caller == "Editor", "Reusing the picker replaced its original caller")
    try expect(!visit.completeCopy(false, closePicker: closePicker) && closeCount == 0)
    try expect(visit.completeCopy(workspace.copyAddress(peer), closePicker: closePicker) && closeCount == 1)
    visit.close()
    try expect(visit.caller == nil)
}

@MainActor
private func crossHubApprovalReview() throws {
    let f = StoreFixture(), app = f.app, workspace = app.inbox
    let hubs = [storeHub(), storeHub("personal")]
    let offers = [storeApproval(f, id: "same-id", hub: "work"), storeApproval(f, id: "same-id", hub: "personal")]
    try f.snapshot(hubs: hubs, fields: ["pending_approvals": offers])
    let personal = try app.pendingApprovals.first { $0.hub == "personal" }.unwrap("Missing selected offer")
    let work = try app.pendingApprovals.first { $0.hub == "work" }.unwrap("Missing sibling offer")
    try expect(work.id != personal.id)
    var query = workspace.query
    query.hub = "work"
    workspace.changeQuery(query)
    workspace.open(mode: .activity)
    _ = try f.action(.openDirectory)
    var opened = 0
    app.onReviewApproval = {
        opened += 1
        workspace.open(mode: .activity)
    }
    try expect(app.menu.selectedApproval(in: app.pendingApprovals) == nil)
    app.menu.chooseApproval(personal.id)
    let chosen = try app.menu.selectedApproval(in: app.pendingApprovals).unwrap("Choice did not resolve")
    try expect(chosen.id == personal.id && app.menu.selectedApproval(in: [work]) == nil)
    app.menu.review(chosen)
    let review = try workspace.approvalReview.unwrap("No exact approval focus target")
    try expect(review.approval == personal.id && workspace.query.hub == "personal" && opened == 1)
    try expect(f.action(.queryDirectory)["hub"] as? String == "personal")
    app.menu.review(personal)
    try expect(workspace.approvalReview?.id != review.id && opened == 2 && f.written.isEmpty)
    f.now += 60
    app.menu.review(work)
    try expect(workspace.approvalReview?.approval == personal.id && opened == 2 && f.written.isEmpty)
}

private func directoryCoveragePages() throws -> [[String: Any]] {
    // Actual companion projection fields from a local Hub and an unreachable
    // loopback Hub. Replay with fresh request IDs and a neutral peer identity.
    let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("DirectoryCoverage.json")
    return try (JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [[String: Any]]).unwrap("Missing coverage frames")
}

@MainActor
private func directoryCoverage() throws {
    let pages = try directoryCoveragePages().filter { $0["harness"] == nil }
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot(hubs: [storeHub("local"), storeHub("work", ["status": "offline"])])
    let localReasons: [DirectoryFrame.Page.LocalDiscoveryReason?] = [.noEligibleHub, .noEligibleHub, .scanning, nil, .noMatches]
    let notices = ["The search Hub could not be resolved.", "The search Hub conflicts with the selected Hub.",
                   "Network search is unavailable.", "Network results may be incomplete.", "No matching sessions or people."]
    try expect(pages.count == notices.count)
    for (index, var fields) in pages.enumerated() {
        var query = workspace.query
        query.hub = fields["hub"] as? String ?? ""
        query.text = .init(wrappedValue: fields["query"] as? String ?? "")
        workspace.changeQuery(query)
        workspace.open()
        try expect(workspace.directoryEmptyText == "Searching…")
        if index == 3 { fields["peers"] = [storePeer("peer", hub: "local")] }
        try f.directory(f.action(index == 0 ? .openDirectory : .queryDirectory), fields: fields)
        try expect(workspace.localDiscoveryReason == localReasons[index])
        if index == 3 {
            let candidate = try workspace.visibleCandidates.first.unwrap("Missing a local endpoint in partial coverage")
            try expect(candidate.endpoint_pid == 501 && candidate.listenReadiness == .ready && candidate.canListen)
            try expect(candidate.custom_title == nil, "Older candidates have no title provenance")
            var raw = try (fields["local_candidates"] as? [[String: Any]])?.first.unwrap("Missing candidate fixture") ?? [:]
            for (wire, readiness): (String, DirectoryCandidate.ListenReadiness) in [
                ("hub_unavailable", .hubUnavailable), ("needs_reload", .needsReload), ("endpoint_unavailable", .endpointUnavailable)
            ] {
                raw["listen_readiness"] = wire
                let blocked = try decode(DirectoryCandidate.self, raw)
                try expect(blocked.listenReadiness == readiness && !blocked.canListen)
            }
            try expect(workspace.visiblePeers.first?.hub == "local" && workspace.directoryCoverage?.notice == notices[index])
            let page = try workspace.directory.unwrap("No partial page")
            try expect(page.coverage(for: "local").notice == nil && page.coverage(for: "local").details.isEmpty)
            try expect(page.coverage(for: "work").notice == notices[2] && page.coverage(for: "work").details == ["work: timed out"])
        } else { try expect(workspace.directoryEmptyText == notices[index]) }
        if index == 2 || index == 3 {
            try expect(workspace.directoryCoverage?.details == ["work: timed out"] && workspace.directoryRecoveries == [.settings("work")])
        } else {
            try expect(workspace.directoryRecoveries == (index < 2 ? [.clearSearch] : []))
        }
    }
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["local_discovery_reason": "not_configured"])
    try expect(workspace.localDiscoveryReason == .notConfigured)
    workspace.refresh()
    try f.receive(.error, ["request_id": f.action(.queryDirectory)["request_id"]!, "source_op": "query_directory", "error": "Refresh failed."])
    try expect(workspace.directoryEmptyText == "Search results could not be verified.")
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["effective_scope": ["constraint": "resolved", "hubs": ["local"], "searched_hubs": []],
        "query_outcome": ["status": "missing_slot"], "hub_outcomes": [["hub": "local", "status": "missing_slot"]]])
    try expect(workspace.directoryEmptyText == "The configured Hub has no active connection slot.")
    var opened = false
    workspace.showSettings = { opened = true }
    try expect(workspace.directoryRecoveries == [.settings("local")])
    workspace.recoverDirectory(.settings("local"))
    try expect(opened && f.app.settings.tab == .hubs && f.action(.openSettings)["hub"] as? String == "local")
    workspace.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["effective_scope": ["constraint": "resolved", "hubs": ["local"], "searched_hubs": []],
        "query_outcome": ["status": "ok"], "hub_outcomes": [["hub": "local", "status": "ok"]]])
    try expect(workspace.directoryEmptyText == notices[2])
}

@MainActor
private func directoryRecovery() throws {
    let f = StoreFixture(), workspace = f.app.workspace, settings = f.app.settings
    let previous = storeHub("work", ["profile_generation": "previous-profile"])
    try f.snapshot(hubs: [storeHub("personal"), previous])
    settings.open(tab: .hubs, hub: "work")
    let opened = try f.action(.openSettings)
    try f.receive(.settings, ["request_id": opened["request_id"]!, "source_op": "open_settings", "hub": "work",
                              "settings": storeSettings(hubs: [previous])])
    settings.close()
    _ = try f.action(.closeSettings)
    try f.snapshot(hubs: [storeHub("personal"), storeHub("work", ["status": "auth_required", "capabilities": ["auth_reason": "oidc_sign_in"]])])
    try expect(settings.hubs.first?.profile_generation == "previous-profile")
    workspace.open()
    let scope = ["constraint": "resolved", "hubs": ["personal", "work"], "searched_hubs": ["personal", "work"]] as [String: Any]
    let fields: [String: Any] = ["effective_scope": scope, "query_outcome": ["status": "partial"],
        "hub_outcomes": [["hub": "personal", "status": "ok"], ["hub": "work", "status": "auth_required"],
                         ["hub": "excluded", "status": "missing_slot"]], "peers": [storePeer("peer", hub: "personal")]]
    try f.directory(f.action(.openDirectory), fields: fields)
    let hub = try f.app.hub("work").unwrap("Missing Work Hub")
    let login = WorkspaceStore.DirectoryRecovery.authenticate(ControlFence(hub), .signIn)
    try expect(workspace.directoryRecoveries == [login] && login.title == "Sign In… · work")
    var focusedBeforeDispatch = false
    workspace.showSettings = { [unowned f] in
        focusedBeforeDispatch = settings.isOpen && settings.tab == .hubs && settings.selectedChannelHub == "work" && f.written.count == 1
    }
    try expect(!settings.isOpen)
    workspace.recoverDirectory(login)
    try expect(focusedBeforeDispatch && f.action(.openSettings)["hub"] as? String == "work")
    let action = try f.action(.hubAction)
    try expect(action["hub"] as? String == "work" && action["action"] as? String == "login" &&
               action["expected_profile_generation"] as? String == "profile-work" && f.written.isEmpty)
    let cancelled = "Sign-in was cancelled."
    try f.receive(.error, ["request_id": "unrelated", "source_op": "hub_action", "hub": "work", "error": cancelled])
    try expect(settings.tabDiagnostic(in: .hubs, operation: .hubAction) == nil)
    try f.receive(.error, ["request_id": action["request_id"]!, "source_op": "hub_action", "hub": "work", "error": cancelled])
    try expect(settings.isOpen && settings.tab == .hubs && settings.tabDiagnostic(in: .hubs, operation: .hubAction)?.message == cancelled && workspace.error == nil)
    try expect(workspace.visiblePeers.map(\.scoped_id) == ["personal:peer"] && !workspace.queryPending)
    workspace.recoverDirectory(login)
    let retry = try f.action(.hubAction)
    var query = workspace.query; query.hub = "personal"
    workspace.changeQuery(query)
    try f.directory(f.action(.queryDirectory), fields: fields)
    workspace.recoverDirectory(login)
    let replacement = storeAuthority().merging(["principal_id": "bob"]) { _, new in new }
    try f.snapshot(hubs: [storeHub("personal"), storeHub("work", ["principal_id": "bob", "action_authority": replacement])])
    let refresh = try f.action(.queryDirectory)
    try expect(refresh["hub"] as? String == "personal")
    _ = try f.action(.openSettings)
    try f.receive(.error, ["request_id": retry["request_id"]!, "source_op": "hub_action", "hub": "work", "error": "Late sign-in failure."])
    try expect(workspace.directoryRecoveries.isEmpty && workspace.queryPending && workspace.error == nil &&
               settings.tabDiagnostic(in: .hubs, operation: .hubAction) == nil && f.written.isEmpty)
    query.text = .init(wrappedValue: "hub:work")
    workspace.changeQuery(query)
    try f.receive(.error, ["request_id": f.action(.queryDirectory)["request_id"]!, "source_op": "query_directory",
                           "effective_scope": ["constraint": "conflict", "hubs": [], "searched_hubs": []]])
    try expect(workspace.directoryRecoveries == [.clearSearch])
    workspace.recoverDirectory(.clearSearch)
    let reset = try f.action(.queryDirectory)
    try expect(reset["query"] as? String == "" && reset["hub"] as? String == "personal" && workspace.directoryRecoveries.isEmpty)

    let denied = storeHub("work", ["status": "auth_required", "capabilities": ["auth_reason": "oidc_role_denied"],
                                   "principal_id": "bob", "action_authority": replacement])
    try f.snapshot(hubs: [storeHub("personal"), denied])
    query.hub = "work"; query.text = .init(wrappedValue: "")
    workspace.changeQuery(query)
    try f.directory(f.action(.queryDirectory), fields: fields)
    let switchAccount = try workspace.directoryRecoveries.first.unwrap("Missing Switch Account recovery")
    workspace.showSettings = {}
    workspace.recoverDirectory(switchAccount)
    let switchRequest = try f.action(.hubAction)
    try expect(switchRequest["action"] as? String == "switch_account" && f.written.isEmpty)
    try f.receive(.error, ["request_id": switchRequest["request_id"]!, "source_op": "hub_action", "hub": "work", "error": cancelled])
    let next = denied.merging(["profile_generation": "replacement-profile"]) { _, new in new }
    var snapshotError: Error?
    workspace.showSettings = { [unowned f] in
        do { try f.snapshot(hubs: [storeHub("personal"), next]) } catch { snapshotError = error }
    }
    workspace.recoverDirectory(switchAccount)
    if let snapshotError { throw snapshotError }
    try expect(!workspace.queryPending, "A profile generation change alone refreshed Directory")
    try expect(f.action(.openSettings)["hub"] as? String == "work")
    try expect(settings.tab == .hubs && settings.tabDiagnostic(in: .hubs, operation: .hubAction)?.message == "work changed. Review its current profile before trying again." &&
               workspace.error == nil && f.written.isEmpty)
}

@MainActor
private func interactiveHubSignIn() throws {
    let f = StoreFixture()
    var opens: [(url: URL, finish: @MainActor @Sendable (Bool) -> Void)] = []
    f.browserOpener = { opens.append(($0, $1)) }
    let app = f.app, settings = app.settings
    let auth: [String: Any] = ["status": "auth_required", "capabilities": ["auth_reason": "oidc_sign_in"]]
    try f.snapshot(hubs: [storeHub("work", auth), storeHub("personal")])
    settings.open(tab: .hubs)
    _ = try f.action(.openSettings)
    let work = try app.hub("work").unwrap("Missing work Hub")
    let personal = try app.hub("personal").unwrap("Missing personal Hub")
    let banner = try app.workspace.authRecoveryBanner.unwrap("Missing sign-in recovery")
    let recovery = WorkspaceStore.DirectoryRecovery.authenticate(ControlFence(work), .signIn)
    settings.accessHub(work, action: .signIn)
    let workWire = try f.action(.hubAction)
    let workID = try (workWire["request_id"] as? String).unwrap("Missing work request ID")
    try expect(workWire["hub"] as? String == "work" && workWire["action"] as? String == "login" &&
               workWire["browser_handoff"] as? Bool == true && workWire["expected_profile_generation"] as? String == "profile-work")
    try expect(banner.action.title(in: settings) == "Signing In…" && recovery.title(in: settings) == "Signing In…")
    settings.accessHub(work, action: .signIn)
    try expect(app.alert == nil && f.written.isEmpty && opens.isEmpty)

    settings.accessHub(personal, action: .switchAccount)
    let personalWire = try f.action(.hubAction)
    let personalID = try (personalWire["request_id"] as? String).unwrap("Missing personal request ID")
    try expect(personalID != workID && personalWire["hub"] as? String == "personal" &&
               personalWire["action"] as? String == "switch_account" && personalWire["browser_handoff"] as? Bool == true)
    func handoff(_ url: String, hub: String = "work", id: String? = nil, source: String = "hub_action") throws {
        try f.receive(.loginBrowser, ["hub": hub, "request_id": id ?? workID, "source_op": source, "url": url])
    }
    let https = "https://id.example.com/authorize?state=first"
    try handoff(https, hub: "personal") // An ID never authorizes another Hub.
    try handoff(https, source: "setup_save_hub")
    for invalid in ["file:///etc/hosts", "javascript:alert(1)", "http://example.com/", "http://localhost.example.com/",
                    "https:///authorize", "https://bob@id.example.com/", "https://id.example.com/#fragment"] {
        try handoff(invalid)
    }
    try expect(opens.isEmpty && settings.hubAuthState(for: "work")?.browserURL == nil && app.isPending(workID))

    // Even a receipt-shaped or malformed provisional frame cannot settle the action.
    let provisional: [String: Any] = ["op": "login_browser", "source_op": "hub_action", "operation": "hub_action",
        "ok": false, "error": "Preview", "hub": "work", "request_id": workID]
    app.receive(try decode(IncomingFrame.Envelope.self, provisional))
    try expect(app.isPending(workID) && opens.isEmpty)

    try handoff(https)
    try expect(opens.map(\.url.absoluteString) == [https] && app.isPending(workID) &&
               settings.hubAuthState(for: "work")?.browserURL?.absoluteString == https)
    app.workspace.recoverAuthentication(banner)
    try expect(opens.map(\.url.absoluteString) == [https, https] && app.alert == nil && f.written.isEmpty)
    let loopback = "http://127.0.0.1:8090/authorize"
    try handoff(loopback) // A daemon-side switch-account upgrade issues a replacement URL.
    opens[1].finish(false)
    try expect(settings.hubAuthState(for: "work")?.browserOpenFailed == false &&
               settings.hubAuthState(for: "work")?.browserURL?.absoluteString == loopback)
    opens[2].finish(false)
    try expect(settings.hubAuthState(for: "work")?.browserOpenFailed == true && app.isPending(workID))
    for local in ["http://localhost:8090/authorize", "http://[::1]:8090/authorize"] {
        try handoff(local, hub: "personal", id: personalID)
        try expect(opens.last?.url.absoluteString == local && settings.hubAuthState(for: "personal")?.browserURL?.absoluteString == local)
    }

    settings.cancelHubAuth("work")
    settings.cancelHubAuth("work")
    let cancel = try f.action(.hubAction)
    try expect(cancel["hub"] as? String == "work" && cancel["action"] as? String == "cancel_login" && cancel["request_id"] == nil)
    try expect(settings.hubAuthState(for: "work")?.cancelling == true && settings.hubAuthState(for: "personal")?.cancelling == false)
    let openingCount = opens.count
    try handoff(https)
    settings.accessHub(work, action: .signIn)
    try expect(opens.count == openingCount && f.written.isEmpty && app.isPending(workID) && app.isPending(personalID))
    try f.receive(.error, ["request_id": workID, "source_op": "hub_action", "operation": "hub_action", "ok": false,
        "target": ["hub": "work", "action": "login"], "error": "OIDC_LOGIN_TIMEOUT: OIDC login cancelled"])
    try expect(settings.hubAuthState(for: "work") == nil && !app.isPending(workID) && app.isPending(personalID) &&
               settings.tabDiagnostic(in: .hubs, operation: .hubAction) == nil && app.alert == nil)
    try f.receive(.state, ["request_id": personalID, "source_op": "hub_action", "operation": "hub_action", "ok": true,
        "target": ["hub": "personal", "action": "switch_account"], "committed": true])
    opens.last?.finish(false)
    try expect(settings.hubAuthState(for: "personal") == nil && !app.isPending(personalID))

    settings.accessHub(work, action: .signIn)
    let retry = try f.action(.hubAction)
    let timeout = "OIDC_LOGIN_TIMEOUT: OIDC login deadline exceeded"
    try f.receive(.error, ["request_id": retry["request_id"]!, "source_op": "hub_action", "operation": "hub_action", "ok": false,
        "target": ["hub": "work", "action": "login"], "error": timeout])
    try expect(settings.hubAuthState(for: "work") == nil && settings.tabDiagnostic(in: .hubs, operation: .hubAction)?.message == timeout)

    settings.accessHub(work, action: .signIn)
    let disconnected = try (f.action(.hubAction)["request_id"] as? String).unwrap("Missing disconnect request ID")
    settings.resetHubAuth()
    try handoff(https, id: disconnected)
    try expect(settings.hubAuthState(for: "work") == nil && !app.isPending(disconnected) && opens.count == openingCount)
}

@MainActor
private func enrollmentStore() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    workspace.open()
    let pageRequest = try f.action(.openDirectory)
    let candidate: [String: Any] = ["harness": "agent", "harness_label": "Agent", "title": "Review", "cwd": "/work",
                                    "session_id": "candidate", "repo": "acme/service", "branch": "review", "hub": "work",
                                    "ready_to_listen": true, "needs_reload": false]
    try f.directory(pageRequest, fields: ["local_candidates": [candidate]])
    let row = try (workspace.directory?.local_candidates?.first).unwrap("Missing candidate")
    workspace.selectDirectory(.candidate(hub: "work", harness: "agent", session: .init(wrappedValue: "candidate")))
    workspace.listen(row)
    let plain = try f.action(.listenSession)
    try expect(workspace.enrollmentPending)
    workspace.listen(row, compose: true)
    try expect(f.written.isEmpty, "In-flight Listen cannot be submitted again through the composer")
    try f.receive(.error, ["request_id": plain["request_id"]!, "source_op": "listen_session", "hub": "work", "ok": false,
                           "target": ["hub": "work", "harness": "agent", "session_id": "candidate"],
                           "receipt_authority": storeAuthority(), "error": "Endpoint exited."])
    try expect(!workspace.enrollmentPending && workspace.enrollmentFeedback?.message == "Endpoint exited." && workspace.draft == nil)
    workspace.listen(row, compose: true)
    try expect(workspace.enrollmentPending && workspace.enrollmentFeedback == nil)
    let listen = try f.action(.listenSession)
    try expect((listen["expected_authority"] as? NSDictionary)?.isEqual(to: storeAuthority()) == true)
    let receipt: [String: Any] = ["request_id": listen["request_id"]!, "source_op": "listen_session", "hub": "work",
                                  "ok": true, "scoped_id": "work:enrolled", "display_address": "@alice/enrolled",
                                  "receipt_authority": storeAuthority(),
                                  "target": ["hub":"work", "harness":"agent", "session_id":"candidate"]]
    try f.receive(.state, receipt.merging(["source_op": NSNull(), "committed": true]) { _, new in new })
    try expect(workspace.draft == nil)
    try f.receive(.state, receipt.merging(["request_id": "other", "committed": true]) { _, new in new })
    try expect(workspace.draft == nil)
    try f.receive(.state, receipt.merging(["committed": true, "receipt_authority": NSNull()]) { _, new in new })
    try expect(workspace.draft == nil)
    try f.receive(.state, receipt.merging(["committed": true]) { _, new in new })
    try expect(workspace.draft?.pin.target == "work:enrolled")
}

@MainActor
private struct EnrollmentReplay {
    let fixture = StoreFixture()
    let state: [String: Any]
    let page: [String: Any]
    let receipt: [String: Any]
    let candidate: DirectoryCandidate
    let selection: WorkspaceStore.DirectorySelection
    let listenID: String
    var workspace: WorkspaceStore { fixture.app.workspace }

    init() throws {
        // Route B gate capture: partial All Hubs page and committed Local Listen
        // from the packaged v0.34.1 daemon. Rebind only request IDs for replay.
        let url = URL(fileURLWithPath: CommandLine.arguments[1]).deletingLastPathComponent().appendingPathComponent("Enrollment.json")
        let frames = try (JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: [String: Any]])
            .unwrap("Missing enrollment frames")
        state = try frames["state"].unwrap("Missing enrollment snapshot")
        page = try frames["page"].unwrap("Missing enrollment page")
        receipt = try frames["receipt"].unwrap("Missing enrollment receipt")
        let store = fixture.app.workspace
        let revision: [String: Any] = ["order": ["local", "work"], "by_hub": ["local": "initial", "work": "unchanged"]]
        try fixture.receive(.state, state.merging(["directory_revision": revision]) { _, new in new })
        store.open()
        let request = try fixture.action(.openDirectory)
        try fixture.receive(.directory, page.merging(["request_id": request["request_id"]!]) { _, new in new })
        try expect(store.directoryCoverage?.status == .partial)
        candidate = try store.visibleCandidates.first(where: \.canListen).unwrap("Missing ready candidate")
        selection = .candidate(hub: candidate.hub, harness: candidate.harness, session: .init(wrappedValue: candidate.session_id))
        store.selectDirectory(selection)
        store.listen(candidate, compose: true)
        let action = try fixture.action(.listenSession)
        listenID = try (action["request_id"] as? String).unwrap("Missing Listen request ID")
        try expect((action["expected_authority"] as? NSDictionary) == (receipt["receipt_authority"] as? NSDictionary))
    }

    func commit(_ overrides: [String: Any] = [:]) throws {
        try fixture.receive(.state, receipt.merging(["request_id": listenID]) { _, new in new }.merging(overrides) { _, new in new })
    }
}

private enum EnrollmentRefreshOrder { case commitFirst, candidateFirst, promotedPeerFirst }

@MainActor
private func enrollmentRefresh(revision: Bool, order: EnrollmentRefreshOrder) throws {
    let replay = try EnrollmentReplay(), store = replay.workspace, f = replay.fixture
    if revision {
        let changed = ["order": ["local", "work"], "by_hub": ["local": "enrolled", "work": "unchanged"]] as [String: Any]
        try f.receive(.state, replay.state.merging(["directory_revision": changed]) { _, new in new })
    } else {
        store.refresh()
    }
    let query = try f.action(.queryDirectory)
    try expect(store.queryPending && store.directory != nil && store.directorySelection == replay.selection && store.directoryCoverage?.status == .partial)
    try expect(store.directoryActionPeer == nil && f.app.isPending(replay.listenID))
    store.listen(replay.candidate, compose: true)
    try expect(f.written.isEmpty, "Stale candidate could send a second Listen")

    let target = try (replay.receipt["scoped_id"] as? String).unwrap("Missing committed target")
    let address = try (replay.receipt["display_address"] as? String).unwrap("Missing committed address")
    var page = replay.page
    if order == .promotedPeerFirst {
        page["local_candidates"] = [] as [[String: Any]]
        page["peers"] = [storePeer(replay.candidate.session_id, hub: replay.candidate.hub).merging([
            "harness": replay.candidate.harness, "scoped_id": target, "display_address": address
        ]) { _, new in new }]
    }
    func finishRefresh() throws {
        try f.receive(.directory, page.merging(["request_id": query["request_id"]!]) { _, new in new })
        try expect(!store.queryPending)
        if order == .promotedPeerFirst {
            try expect(store.directorySelection == nil && store.visibleCandidates.isEmpty && store.visiblePeers.map(\.scoped_id) == [target])
        } else {
            try expect(store.directorySelection == replay.selection && store.visibleCandidates.contains(replay.candidate))
        }
    }
    if order != .commitFirst { try finishRefresh() }
    try expect(store.draft == nil)
    try replay.commit()
    try expect(store.draft?.pin.target == target && store.draft?.pin.authority.hub == replay.candidate.hub &&
               store.composerDisplayTarget == address && store.composerStatus == .ready)
    try expect(!f.app.isPending(replay.listenID))
    if order == .commitFirst {
        try expect(store.queryPending && store.directory != nil && store.directorySelection == replay.selection)
        try finishRefresh()
    }
    store.closeComposer()
    try replay.commit()
    try expect(store.draft == nil, "Duplicate receipt reopened Composer")
}

@MainActor
private func enrollmentRevocation(_ revoke: (EnrollmentReplay) throws -> Void) throws {
    let replay = try EnrollmentReplay()
    try revoke(replay)
    try expect(!replay.fixture.app.isPending(replay.listenID), "Listen intent was not retired")
    try replay.commit()
    try expect(replay.workspace.draft == nil && replay.workspace.composerDisplayTarget == nil)
}

@MainActor
private func enrollmentHubChanges(_ update: ([[String: Any]]) -> [[String: Any]]) throws {
    try enrollmentRevocation { replay in
        let hubs = try (replay.state["hubs"] as? [[String: Any]]).unwrap("Missing captured Hubs")
        try replay.fixture.snapshot(hubs: update(hubs))
    }
}

@MainActor
private func enrollmentPreservesDraft() throws {
    let replay = try EnrollmentReplay(), store = replay.workspace
    store.refresh()
    try expect(store.openComposer(hub: replay.candidate.hub, target: "local:other", display: "Other"))
    store.editComposer("Unsaved draft")
    let pin = try store.draft.unwrap("Missing protected draft").pin
    try replay.commit()
    try expect(store.draft?.pin == pin && store.draft?.text == "Unsaved draft" && store.composerDisplayTarget == "Other")
}

@MainActor
private func activityStore(headless: Bool) throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    workspace.open(mode: .activity)
    let initial = try f.action(.openDirectory)
    var rows = [storeRow("\u{e9}"), storeRow("e\u{301}"), storeRow("\u{e9}", seq: 8), storeRow("\u{e9}", outbound: true)]
    rows[2]["message_truncated"] = true
    let review: [String: Any] = ["version": 1, "mark_read_snapshot": "mark-proof", "clear_history_snapshot": NSNull(),
                                 "mark_read_accounts": [["hub": "work", "user": "alice", "principal_id": "alice"]],
                                 "mark_read_count": 3, "skipped_unread_count": 2]
    try f.activity(initial, rows: rows, fields: ["activity_bulk": review, "activity_next_offset": 80,
                                               "activity_total": 90, "activity_unread_count": 5])
    try expect(Set(workspace.activityRows.map(ActivityRowID.init)).count == 4 && workspace.unreadCount == 8)
    let row = workspace.activityRows[2]
    workspace.selectActivity(.init(row))
    var copied = ""
    workspace.copyText = { copied = $0; return true }
    workspace.loadMessageBody(row)
    let failedBody = try f.action(.readActivityMessage)
    try expect(workspace.loadingOriginal)
    try f.receive(.error, ["request_id": failedBody["request_id"]!, "source_op": "read_activity_message", "hub": "work", "ok": false,
                           "error": "Original unavailable."])
    try expect(!workspace.loadingOriginal && workspace.readerFailure?.message == "Original unavailable.")
    workspace.loadMessageBody(row)
    let body = try f.action(.readActivityMessage)
    try f.receive(.activityMessageBody, ["request_id": body["request_id"]!, "hub": "work", "signal_id": "\u{e9}", "seq": 7, "message": "Wrong publication"])
    try expect(workspace.selectedMessageBody == nil)
    try f.receive(.activityMessageBody, ["request_id": body["request_id"]!, "hub": "work", "signal_id": "\u{e9}", "seq": 8, "message": "Expanded body"])
    try expect(workspace.selectedMessageBody == "Expanded body")
    let copyRaw: () -> Void
    if headless {
        copyRaw = { workspace.copyMessage(row) }
    } else {
        let reader = SelectableAttributedText.TextView(frame: .zero)
        reader.truncated = true
        reader.onCopyRaw = { workspace.copyMessage(row) }
        reader.canCopyRaw = false
        reader.copyRaw(nil)
        try expect(f.written.isEmpty)
        reader.canCopyRaw = true
        copyRaw = { reader.copyRaw(nil) }
    }
    copyRaw()
    let failedCopy = try f.action(.copyActivityMessage)
    try expect(workspace.copyingOriginal)
    try f.receive(.error, ["request_id": failedCopy["request_id"]!, "source_op": "copy_activity_message", "hub": "work", "ok": false,
                           "error": "Copy refused."])
    try expect(!workspace.copyingOriginal && workspace.readerFailure?.message == "Copy refused.")
    copyRaw()
    let copy = try f.action(.copyActivityMessage)
    try f.receive(.activityMessage, ["request_id": copy["request_id"]!, "message": "  Exact **raw**\r\n"])
    try expect(copied == "  Exact **raw**\r\n" && f.written.isEmpty, "Read or Copy emitted an ACK")
    workspace.markRead(row)
    let ack = try f.action(.ackSignals)
    try expect(ack["seq"] as? Int == 8 && ack["expected_row_generation"] as? String == "generation-8")
    workspace.markRead(row)
    try expect(workspace.markReadPending(row) && workspace.bulkReview(.markRead) == nil && f.written.isEmpty)
    try f.receive(.state, ["request_id": ack["request_id"]!, "source_op": "ack_signals", "ok": true, "committed": true])
    try f.activity(f.action(.queryDirectory), rows: rows, fields: ["activity_bulk": review, "activity_next_offset": 80,
                                                                  "activity_total": 90, "activity_unread_count": 5])
    let bulk = try workspace.bulkReview(.markRead).unwrap("No protected mark proof")
    try expect(bulk.effect == .markRead(acknowledged: 3, skipped: 2) && bulk.accounts.first?.user == "alice")
    try expect(workspace.bulkReview(.clearHistory) == nil)
    workspace.confirmBulk(bulk)
    let confirm = try f.app.confirmation.unwrap("No mark all confirmation")
    try expect(confirm.defaultAction == .accept && !confirm.destructive && f.written.isEmpty)
    try expect(confirm.detail.contains("Unread messages to mark read: 3.\nUnread messages skipped: 2.") &&
               confirm.detail.contains("This does not remove history."))
    f.app.resolveConfirmation(confirm.id, accepted: true)
    try expect(f.action(.markActivityRead)["activity_snapshot"] as? String == "mark-proof")
    workspace.moveActivityPage(forward: true)
    let continuation = try f.action(.queryDirectory)
    try expect(continuation["activity_offset"] as? Int == 80 && continuation["activity_snapshot"] as? String == "page-token")
    try f.receive(.error, ["request_id": continuation["request_id"]!, "source_op": "query_directory", "error_code": "STALE_GENERATION"])
    let fallback = try f.action(.queryDirectory)
    try expect(fallback["activity_offset"] == nil)
    try f.activity(fallback, rows: rows, fields: ["activity_bulk": ["version": 2, "mark_read_snapshot": "unknown"]])
    try expect(workspace.bulkReview(.markRead) == nil)
    var query = workspace.query; query.hub = "work"; query.filter = .unread
    workspace.changeQuery(query)
    let scoped = try f.action(.queryDirectory)
    try f.receive(.state, ["unread_count": 7])
    try expect(workspace.unreadCount == 7 && workspace.scopedUnreadCount == nil)
    try f.activity(scoped, rows: rows, fields: ["unread_count": 6, "activity_unread_count": 2])
    try expect(workspace.unreadCount == 6 && workspace.scopedUnreadCount == 2)
    try f.receive(.state, ["unread_count": 5])
    try expect(workspace.unreadCount == 5 && workspace.scopedUnreadCount == 2)
}

@MainActor
private func readerSelectionCopyGate() async throws {
    struct Document: View {
        @ObservedObject var workspace: WorkspaceStore
        let row: ActivityItem
        let pasteboard: NSPasteboard

        var body: some View {
            let original = workspace.selectedMessageBody
            SelectableAttributedText(source: original ?? row.message, truncated: original == nil, target: .init(row),
                                     pasteboard: pasteboard, canCopyRaw: workspace.canCopyMessage(row),
                                     onCopyRaw: { workspace.copyMessage(row) })
        }
    }

    _ = NSApplication.shared
    let f = StoreFixture(), workspace = f.app.inbox
    let selected = ["selected text", "漢字 👩🏽‍💻 e\u{301}"]
    let prefix = "Before **\(selected[0])** after\r\n\r\nReview \(selected[1])."
    let preview = prefix + "…"
    let safe = URL(string: "https://example.invalid/review")!
    let links = [("Safe destination", safe), ("Local destination", URL(fileURLWithPath: "/unused")),
                 ("Credential destination", URL(string: "https://alice:example@example.invalid/review")!)]
    let original = prefix + "\r\n\r\n" + links.map { "[\($0.0)](\($0.1))" }.joined(separator: " and ") + ".  \r\n"
    let raw = storeRow("reader").merging(["message": preview, "message_truncated": true, "body_generation": "reader-body"]) { _, new in new }
    try f.snapshot()
    workspace.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [raw])
    let row = try workspace.activityRows.first.unwrap("Missing Reader row")
    let target = WorkspaceStore.ActivityBodyTarget(row)
    workspace.selectActivity(target.row)

    let pasteboard = NSPasteboard.withUniqueName()
    defer { pasteboard.releaseGlobally() }
    workspace.copyText = { copyToPasteboard($0, using: pasteboard) }
    workspace.clipboardRevision = { pasteboard.changeCount }
    let host = SurfaceHost(Document(workspace: workspace, row: row, pasteboard: pasteboard), width: 740, height: 280)
    defer { host.window.contentViewController = nil }
    let reader = try host.views(SelectableAttributedText.TextView.self).first.unwrap("Missing mounted Reader")
    func ranges(_ text: String) -> [NSRange] { selected.map { (text as NSString).range(of: $0) } }
    func wait(_ ready: () -> Bool) async throws {
        let limit = ContinuousClock.now + .milliseconds(500)
        while !ready() && ContinuousClock.now < limit {
            try await Task.sleep(for: .milliseconds(1))
            host.window.contentView?.layoutSubtreeIfNeeded()
        }
        try expect(ready(), "Mounted Reader update did not settle")
    }
    try expect(reader.string == preview && reader.truncated && reader.target == target && host.window.makeFirstResponder(reader))
    reader.selectedRanges = ranges(preview).map(NSValue.init(range:))
    workspace.loadMessageBody(row)
    let read = try f.action(.readActivityMessage)
    try f.receive(.activityMessageBody, ["request_id": read["request_id"]!, "hub": "work", "signal_id": "reader", "seq": 7, "message": original])
    try await wait { reader.rendered?.rawSource == original }
    try expect(!reader.truncated && reader.selectedRanges.map(\.rangeValue) == ranges(reader.string) &&
               ranges(reader.string).allSatisfy { $0.location != NSNotFound } && host.window.firstResponder === reader)

    let event = try NSEvent.mouseEvent(with: .rightMouseDown, location: .zero, modifierFlags: [], timestamp: 0,
                                     windowNumber: 0, context: nil, eventNumber: 0, clickCount: 1, pressure: 1).unwrap("No menu event")
    func menuItem(_ title: String) throws -> NSMenuItem { try (reader.menu(for: event)?.item(withTitle: title)).unwrap(title) }
    let rawItem = try menuItem("Copy Raw Message")
    try expect(rawItem.isEnabled && rawItem.target === reader && NSApp.sendAction(#selector(reader.copyRaw(_:)), to: reader, from: rawItem))
    let copy = try f.action(.copyActivityMessage), before = pasteboard.changeCount
    try await wait { !reader.canCopyRaw }
    try expect(try !menuItem("Copy Selection").isEnabled && !menuItem("Copy Raw Message").isEnabled)
    reader.copy(nil)
    reader.copyRaw(nil)
    try expect(pasteboard.changeCount == before && f.written.isEmpty)
    try f.receive(.activityMessage, ["request_id": copy["request_id"]!, "message": original])
    try expect(pasteboard.string(forType: .string)?.utf8.elementsEqual(original.utf8) == true)
    try await wait { reader.canCopyRaw }
    try expect(try menuItem("Copy Selection").isEnabled)
    reader.copy(nil)
    try expect(pasteboard.string(forType: .string) == selected.joined(separator: "\n"))

    var opened: [URL] = []
    reader.openLink = { opened.append($0) }
    let storage = try reader.textStorage.unwrap("No mounted attributed text")
    for (label, url) in links {
        let index = (reader.string as NSString).range(of: label).location
        try expect(index != NSNotFound)
        let link = storage.attribute(.link, at: index, effectiveRange: nil) as? URL
        try expect(link == (url == safe ? safe : nil))
        try expect(reader.delegate?.textView?(reader, clickedOnLink: link ?? url, at: index) == true)
    }
    try expect(opened == [safe])
}

@MainActor
private func inboxUnreadSummary() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot(fields: ["unread_count": 7])
    workspace.open(mode: .activity)
    _ = try f.action(.openDirectory)
    var query = workspace.query; query.hub = "work"
    workspace.changeQuery(query)
    try expect(workspace.unreadSummary == "7 unread")
    try f.activity(f.action(.queryDirectory), rows: [storeRow(), storeRow(seq: 8)],
                   fields: ["unread_count": 7, "activity_unread_count": 2])
    try expect(workspace.unreadSummary == "7 unread · 2 in this view")
    workspace.refresh()
    try f.activity(f.action(.queryDirectory), rows: [], fields: ["unread_count": 7, "activity_unread_count": 0])
    try expect(workspace.unreadSummary == "7 unread · 0 in this view")
    workspace.refresh()
    try f.activity(f.action(.queryDirectory), rows: [], fields: ["unread_count": 7, "activity_unread_count": NSNull()])
    try expect(workspace.unreadSummary == "7 unread")
}

@MainActor
private func inboxActivityMenu() throws {
    let f = StoreFixture(), app = f.app, store = app.workspace
    let rows = [storeRow("first"), storeRow("second", seq: 8), storeRow("sent", seq: 9, outbound: true)]
    try f.snapshot()
    store.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: rows)
    let first = store.activityRows[0], second = store.activityRows[1]
    let sent = try store.activityMenu(for: store.activityRows[2]).unwrap("Expected menu on sent message")
    try expect(!sent.commands.contains { $0.action == .reply })
    store.selectActivity(.init(first))
    let menu = try store.activityMenu(for: second).unwrap("Expected menu on the unselected row")
    try expect(menu.commands.map(\.action) == [.reply, .markRead, .copy, .details, .remove] && menu.commands.allSatisfy(\.enabled))
    var copied = false
    store.copyText = { _ in copied = true; return true }
    let secondOrigin = ComposerAttempts.Pin.Origin.reply(second.activityIdentity, rowGeneration: second.row_generation.map(OpaqueString.init(wrappedValue:)))
    var replyReader: ComposerAttempts.Pin.Origin?
    store.performActivityMenu(menu.target, action: .reply, onCompose: { replyReader = store.draft?.pin.origin }) { _ in }
    try expect(store.selectedActivity == .init(second) && replyReader == secondOrigin &&
               store.draft?.pin.target == "work:sender" && !copied && f.written.isEmpty)
    store.editComposer("Keep this reply")
    let conflicting = try store.activityMenu(for: first).unwrap("Expected menu on the other row")
    replyReader = nil
    store.performActivityMenu(conflicting.target, action: .reply, onCompose: { replyReader = store.draft?.pin.origin }) { _ in }
    try expect(replyReader == nil && store.draft?.pin.origin == secondOrigin &&
               store.draft?.text == "Keep this reply" && app.alert?.title == "Draft in progress" && f.written.isEmpty)
    store.closeComposer()
    store.selectActivity(.init(first))
    var details: ActivityRowID?
    store.performActivityMenu(menu.target, action: .details) { details = $0 }
    try expect(details == .init(second) && store.selectedActivity == details && f.written.isEmpty)
    store.performActivityMenu(menu.target, action: .remove) { _ in }
    let review = try app.confirmation.unwrap("Expected protected Remove review")
    try expect(store.activityMenu(for: second) == nil && f.written.isEmpty)
    app.resolveConfirmation(review.id, accepted: true)
    _ = try f.action(.clearActivityHistory)
    let pending = try store.activityMenu(for: second).unwrap("Pending Remove should not hide Copy or Details")
    try expect(pending.commands.filter(\.enabled).map(\.action) == [.copy, .details])
    store.performActivityMenu(menu.target, action: .markRead) { _ in }
    store.performActivityMenu(menu.target, action: .remove) { _ in }
    try expect(f.written.isEmpty && app.confirmation == nil)

    let beforeRotation = try store.activityMenu(for: first).unwrap("Expected new row menu")
    var replacement = storeAuthority(); replacement["instance"] = "new-slot"
    try f.snapshot(hubs: [storeHub("work", ["action_authority": replacement])])
    try expect(!store.queryPending, "Slot rotation alone should not clear the page")
    var staleReplyOpened = false
    store.performActivityMenu(beforeRotation.target, action: .reply, onCompose: { staleReplyOpened = true }) { _ in }
    try expect(store.draft == nil && !staleReplyOpened)
    store.performActivityMenu(beforeRotation.target, action: .markRead) { _ in }
    try expect(store.selectedActivity == .init(second) && f.written.isEmpty)
    let live = try store.activityMenu(for: first).unwrap("Expected fresh menu for replacement authority")
    store.performActivityMenu(live.target, action: .markRead) { _ in }
    let ack = try f.action(.ackSignals)
    try expect(ack["signal_id"] as? String == "first" && store.selectedActivity == .init(first))
}

@MainActor
private func disabledHubActivityMenu() throws {
    let f = StoreFixture(), app = f.app, store = app.workspace
    let disabled = storeHub("work", ["enabled": false])
    var liveRows = [storeRow("first"), storeRow("second", seq: 8)]
    var retained = liveRows.map { $0.merging(["can_reply": false]) { _, new in new } }
    try f.snapshot(hubs: [disabled, storeHub("personal")])
    store.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: retained, fields: ["activity_total": 2, "activity_unread_count": 2,
                   "activity_bulk": ["version": 1, "skipped_unread_count": 2]])
    let first = store.activityRows[0], firstID = ActivityRowID(first)
    let menu = try store.activityMenu(for: first).unwrap("Disabled Hub history must have a row menu")
    try expect(menu.target.authority == nil && menu.commands.filter(\.enabled).map(\.action) == [.markRead, .copy, .details, .remove])
    try expect(store.bulkReview(.clearHistory) == nil, "Retained rows cannot be included in protected bulk Clear")

    var copies: [String] = []
    var details: ActivityRowID?
    var replyOpened = false
    store.copyText = { copies.append($0); return true }
    store.performActivityMenu(menu.target, action: .copy) { _ in }
    try expect(store.selectedActivity == firstID && copies == [first.message])
    store.performActivityMenu(menu.target, action: .details) { details = $0 }
    try expect(details == firstID && store.canMarkRead(first) && f.written.isEmpty)
    store.performActivityMenu(menu.target, action: .markRead) { _ in }
    let menuAck = try f.action(.ackSignals)
    try expect(menuAck["hub"] as? String == "work" && menuAck["signal_id"] as? String == "first" &&
               menuAck["seq"] as? Int == 7 && menuAck["expected_row_generation"] as? String == "generation-7" &&
               store.markReadPending(first))
    try f.receive(.state, ["request_id": menuAck["request_id"]!, "source_op": "ack_signals", "ok": true, "committed": true])
    retained[0]["unread"] = false
    liveRows[0]["unread"] = false
    try f.activity(f.action(.queryDirectory), rows: retained)
    try expect(!store.activityRows[0].isUnreadHuman && !store.markReadPending(first))

    let beforeEnable = try store.activityMenu(for: store.activityRows[1]).unwrap("Missing retained row menu")
    store.performActivityMenu(beforeEnable.target, action: .remove) { _ in }
    let beforeEnableReview = try app.confirmation.unwrap("Disabled Hub row menu should request Remove confirmation")
    try expect(beforeEnableReview.isCurrent() && beforeEnableReview.defaultAction == .cancel &&
               beforeEnableReview.destructive && f.written.isEmpty)
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    try f.activity(f.action(.queryDirectory), rows: liveRows)
    store.selectActivity(.init(store.activityRows[1]))
    try expect(store.canRemove(store.activityRows[1]) && !beforeEnableReview.isCurrent())
    app.resolveConfirmation(beforeEnableReview.id, accepted: true)
    let enabled = try store.activityMenu(for: store.activityRows[1]).unwrap("Missing enabled row menu")
    try expect(enabled.target.authority != nil && enabled.commands.allSatisfy(\.enabled) && f.written.isEmpty)

    func expectStale(_ target: WorkspaceStore.ActivityMenu.Target) throws {
        store.selectActivity(firstID)
        details = nil
        for action in WorkspaceStore.ActivityMenuAction.allCases {
            store.performActivityMenu(target, action: action, onCompose: { replyOpened = true }) { details = $0 }
        }
        try expect(store.selectedActivity == firstID && details == nil && !replyOpened && copies == [first.message] &&
                   store.draft == nil && app.confirmation == nil && f.written.isEmpty)
    }
    try expectStale(beforeEnable.target)
    var replacement = storeAuthority(); replacement["instance"] = "new-slot"
    try f.snapshot(hubs: [storeHub("work", ["action_authority": replacement]), storeHub("personal")])
    let rotated = try store.activityMenu(for: store.activityRows[1]).unwrap("Slot rotation alone should not clear the page")
    try expect(rotated.target.authority != enabled.target.authority && rotated.commands.allSatisfy(\.enabled))
    try expectStale(enabled.target)

    try f.snapshot(hubs: [disabled, storeHub("personal")])
    // Even a retained projection that still advertises Reply cannot grant live Hub authority.
    try f.activity(f.action(.queryDirectory), rows: liveRows)
    let second = store.activityRows[1]
    let disabledAgain = try store.activityMenu(for: second).unwrap("Missing row menu after disabling Hub")
    try expect(disabledAgain.target.authority == nil && disabledAgain.commands.contains { $0.action == .reply && !$0.enabled } &&
               disabledAgain.commands.filter(\.enabled).map(\.action) == [.markRead, .copy, .details, .remove])
    try expectStale(rotated.target)
    store.selectActivity(.init(second))
    try expect(store.canMarkRead(second) && store.canCopyMessage(second) && !store.canReply(second) && store.canRemove(second))
    store.reply(to: second)
    try expect(store.draft == nil && app.confirmation == nil && f.written.isEmpty)
    store.removeMessage(second)
    let review = try app.confirmation.unwrap("Disabled Hub Reader should request Remove confirmation")
    try expect(review.isCurrent() && review.acceptTitle == "Remove and Mark Read" && f.written.isEmpty)
    app.resolveConfirmation(review.id, accepted: false)
    try expect(app.confirmation == nil && f.written.isEmpty)
    store.markRead(second)
    let readerAck = try f.action(.ackSignals)
    try expect(readerAck["hub"] as? String == "work" && readerAck["signal_id"] as? String == "second" &&
               readerAck["seq"] as? Int == 8 && readerAck["expected_row_generation"] as? String == "generation-8" &&
               store.markReadPending(second))
    try f.receive(.state, ["request_id": readerAck["request_id"]!, "source_op": "ack_signals", "ok": true, "committed": true])
    // Another retained unread row can still be removed after the read settles.
    let third = storeRow("third", seq: 9)
    liveRows[1]["unread"] = false
    try f.activity(f.action(.queryDirectory), rows: liveRows + [third])
    let fresh = try store.activityMenu(for: store.activityRows[2]).unwrap("Missing fresh retained row menu")
    store.performActivityMenu(fresh.target, action: .remove) { _ in }
    let confirm = try app.confirmation.unwrap("Retained unread Remove must be confirmed")
    try expect(confirm.isCurrent() && f.written.isEmpty)
    app.resolveConfirmation(confirm.id, accepted: true)
    let remove = try f.action(.clearActivityHistory)
    try expect(remove["hub"] as? String == "work" && remove["signal_id"] as? String == "third" && remove["seq"] as? Int == 9 &&
               remove["activity_snapshot"] as? String == "page-token" && remove["bulk"] == nil && f.written.isEmpty)
}

@MainActor
private func passiveActivityRefreshesLaterPage() throws {
    for refreshInFlight in [false, true] {
        try passiveActivityRefreshesLaterPage(refreshInFlight: refreshInFlight)
    }
}

@MainActor
private func passiveActivityRefreshesLaterPage(refreshInFlight: Bool) throws {
    let f = StoreFixture(), app = f.app, store = app.workspace
    let hubs = [storeHub("personal")]
    let revision: [String: Any] = ["order": ["personal"], "by_hub": ["personal": "unchanged"]]
    // Disabled Hubs are absent from the State frame's enabled Hub list, but
    // their retained messages can appear in Activity until the endpoint changes.
    try f.snapshot(hubs: hubs, fields: ["directory_revision": revision])
    store.open(mode: .activity)
    let open = try f.action(.openDirectory)
    let rows = (0...80).map { storeRow("retained-\($0)", seq: $0 + 1).merging(["can_reply": false]) { _, new in new } }
    let firstPage = Array(rows.prefix(80))
    let counts = ["activity_total": 81, "activity_unread_count": 81, "unread_count": 81, "activity_next_offset": 80]
    try f.activity(open, rows: firstPage, fields: counts)
    store.moveActivityPage(forward: true)
    let next = try f.action(.queryDirectory)
    try expect(next["activity_offset"] as? Int == 80 && next["activity_snapshot"] as? String == "page-token")
    try f.activity(next, rows: [rows[80]], fields: ["activity_total": 81, "activity_unread_count": 81, "unread_count": 81])
    let row = store.activityRows[0], id = ActivityRowID(row)
    let menu = try store.activityMenu(for: row).unwrap("Expected a retained row menu on page 2")
    try expect(menu.target.authority == nil && menu.commands.filter(\.enabled).map(\.action) == [.markRead, .copy, .details, .remove])

    var passive = f.activityPage(open, rows: firstPage).merging(counts) { _, new in new }
    passive["directory_revision"] = revision
    try f.snapshot(hubs: hubs, fields: passive)
    try expect(!store.queryPending && f.written.isEmpty && store.activity?.activity_offset == 80 &&
               store.activityMenu(for: row)?.target == menu.target)
    var copies: [String] = []
    var details: ActivityRowID?
    store.copyText = { copies.append($0); return true }
    store.performActivityMenu(menu.target, action: .copy) { _ in }
    store.performActivityMenu(menu.target, action: .details) { details = $0 }
    try expect(copies == [row.message] && details == id && f.written.isEmpty)
    store.performActivityMenu(menu.target, action: .remove) { _ in }
    let review = try app.confirmation.unwrap("Expected a retained unread Remove confirmation on page 2")
    try f.snapshot(hubs: hubs, fields: passive)
    try expect(!store.queryPending && store.activity?.activity_offset == 80 && store.selectedActivity == id &&
               app.confirmation?.id == review.id && review.isCurrent() && f.written.isEmpty)

    let previousRefresh: [String: Any]?
    if refreshInFlight {
        store.moveActivityPage(forward: false)
        let earlier = try f.action(.queryDirectory)
        let earlierID = try (earlier["request_id"] as? String).unwrap("Missing First request ID")
        previousRefresh = earlier
        try f.snapshot(hubs: hubs, fields: passive)
        try expect(store.queryPending && f.written.isEmpty && store.activity?.activity_offset == 80 &&
                   store.selectedActivity == id && app.isPending(earlierID),
                   "An unchanged passive snapshot must not supersede the pending First request")
    } else {
        previousRefresh = nil
    }

    // The already-disabled Hub was repointed. Neither enabled authorities nor
    // Directory revision changed; only Activity identifies the revoked page.
    var repointed = f.activityPage(open, rows: []).merging([
        "activity_snapshot": "T2", "activity_total": 0, "activity_unread_count": 0, "unread_count": 0
    ]) { _, new in new }
    repointed["directory_revision"] = revision
    try f.snapshot(hubs: hubs, fields: repointed)
    try expect(store.queryPending && store.unreadCount == 0 && !store.hasActivitySnapshot &&
               store.activity?.activity_offset == 80 && store.selectedActivity == id && store.activityRows == [row],
               "State must revoke page 2 actions without unmounting the Reader")
    var refresh = try f.action(.queryDirectory)
    try expect(refresh["activity_offset"] == nil && refresh["activity_snapshot"] == nil &&
               ["hub", "query", "mode", "filter"].allSatisfy { refresh[$0] as? String == open[$0] as? String })
    try expect(!review.isCurrent())
    if let previousRefresh {
        let previousID = try (previousRefresh["request_id"] as? String).unwrap("Missing First request ID")
        try expect(refresh["request_id"] as? String != previousID && !app.isPending(previousID))
        let replacementID = try (refresh["request_id"] as? String).unwrap("Missing replacement ID")
        try f.snapshot(hubs: hubs, fields: repointed)
        try expect(store.queryPending && app.isPending(replacementID) && f.written.isEmpty)
        try f.activity(previousRefresh, rows: firstPage, fields: counts)
        try expect(store.queryPending && app.isPending(replacementID) && store.activityRows == [row] &&
                   store.selectedActivity == id && store.error == nil && store.unreadCount == 0 && !review.isCurrent(),
                   "A superseded response must not mount old rows or settle the replacement request")
        repointed["activity_snapshot"] = "T3"
        try f.snapshot(hubs: hubs, fields: repointed)
        refresh = try f.action(.queryDirectory)
        let newerID = try (refresh["request_id"] as? String).unwrap("Missing newer replacement ID")
        try expect(!app.isPending(replacementID) && app.isPending(newerID) && !review.isCurrent())
        app.resolveConfirmation(review.id, accepted: true)
        try expect(app.confirmation == nil && app.alert?.title == "Review expired" && f.written.isEmpty)
    }

    func expectStaleMenu() throws {
        details = nil
        let selection = store.selectedActivity
        for action in [WorkspaceStore.ActivityMenuAction.copy, .details, .remove, .markRead] {
            store.performActivityMenu(menu.target, action: action) { details = $0 }
        }
        try expect(copies == [row.message] && details == nil && store.selectedActivity == selection &&
                   store.activityMenu(for: row) == nil && !store.canCopyMessage(row) && !store.canRemove(row) &&
                   !store.canMarkRead(row) && !review.isCurrent() && f.written.isEmpty)
    }
    try expectStaleMenu()
    try f.receive(.error, ["request_id": refresh["request_id"]!, "source_op": "query_directory", "error": "Query failed."])
    try expect(!store.queryPending && store.error != nil && store.activity == nil && store.selectedActivity == nil &&
               store.scopedUnreadCount == nil && !review.isCurrent())
    if !refreshInFlight {
        try expect(app.confirmation?.id == review.id)
        app.resolveConfirmation(review.id, accepted: true)
        try expect(app.confirmation == nil && app.alert?.title == "Review expired")
    }
    try expectStaleMenu()

    store.refresh()
    try f.activity(f.action(.queryDirectory), rows: [], fields: repointed)
    try expect(!store.queryPending && store.error == nil && store.activity?.activity_snapshot == repointed["activity_snapshot"] as? String &&
               store.activity?.activity_offset == 0 && store.activityRows.isEmpty)
    try expectStaleMenu()
}

private struct InboxOpenButtonStyle: PrimitiveButtonStyle {
    let mounted: (@escaping () -> Void) -> Void

    func makeBody(configuration: Configuration) -> some View {
        DefaultButtonStyle().makeBody(configuration: configuration)
            .onAppear { mounted { configuration.trigger() } }
    }
}

@MainActor
private final class MountedInbox {
    let window: NSWindow
    var actions: [() -> Void] = []

    init(_ app: AppStore, width: CGFloat) {
        let size = CGSize(width: width, height: 590)
        window = NSWindow(contentRect: .init(origin: .zero, size: size), styleMask: .titled, backing: .buffered, defer: true)
        let host = NSHostingController(rootView: InboxView(store: app.workspace, app: app)
            .buttonStyle(InboxOpenButtonStyle { [weak self] in self?.actions.append($0) }))
        host.sizingOptions = []
        window.contentViewController = host
        window.setContentSize(size)
    }

    func layout() {
        // Lay out the hidden host, not every outstanding WindowServer transaction.
        window.contentView?.layoutSubtreeIfNeeded()
        _ = RunLoop.main.run(mode: .default, before: Date())
        window.contentView?.layoutSubtreeIfNeeded()
    }

    func awaitReaderText(_ expected: String) async throws {
        let deadline = ContinuousClock.now + .milliseconds(250)
        while reader?.string != expected, ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(1))
            layout()
        }
        try expect(reader?.string == expected, "The mounted Reader did not commit \(expected.debugDescription); got \(reader?.string.debugDescription ?? "no reader")")
    }

    var reader: SelectableAttributedText.TextView? {
        func find(_ view: NSView) -> SelectableAttributedText.TextView? {
            if let reader = view as? SelectableAttributedText.TextView { return reader }
            return view.subviews.lazy.compactMap(find).first
        }
        return window.contentView.flatMap(find)
    }
}

@MainActor
private func passiveInboxReader(_ f: StoreFixture, inbox: MountedInbox, width: CGFloat,
                                open: [String: Any], rows: [[String: Any]]) async throws {
    let app = f.app, store = app.workspace
    let row = store.activityRows[0], id = ActivityRowID(row)
    let reader = try inbox.reader.unwrap("Expected mounted Reader")
    let menu = try store.activityMenu(for: row).unwrap("Missing menu before passive delivery")
    try expect(inbox.window.contentView?.bounds.size == CGSize(width: width, height: 590))
    try await inbox.awaitReaderText("Expanded")
    try expect(store.canReply(row) && store.canMarkRead(row) && store.canRemove(row))
    try f.snapshot(fields: f.activityPage(open, rows: rows))
    try expect(!store.queryPending && store.activity?.activity_offset == 0 && store.selectedActivity == id &&
               store.activityMenu(for: row)?.target == menu.target && store.selectedMessageBody == "Expanded" &&
               inbox.reader === reader && f.written.isEmpty)

    var deselected = false
    let selection = store.$selectedActivity.sink { if $0 == nil { deselected = true } }
    defer { selection.cancel() }
    func replace(_ token: String, rows: [[String: Any]]) throws {
        let menu = try store.activityMenu(for: row).unwrap("Missing current menu")
        var page = f.activityPage(open, rows: rows)
        page["activity_snapshot"] = token
        try f.snapshot(fields: page)
        let query = try f.action(.queryDirectory)
        inbox.layout()
        try expect(store.queryPending && !store.hasActivitySnapshot && !store.canReply(row) && !store.canMarkRead(row) &&
                   !store.canCopyMessage(row) && !store.canRemove(row) && store.activityMenu(for: row) == nil &&
                   store.selectedActivity == id && store.selectedMessageBody == "Expanded" && inbox.reader === reader && !reader.canCopyRaw)
        var details = false
        for action in WorkspaceStore.ActivityMenuAction.allCases {
            store.performActivityMenu(menu.target, action: action) { _ in details = true }
        }
        try expect(!details && store.draft == nil && app.confirmation == nil && f.written.isEmpty)
        try f.directory(query, fields: page)
        inbox.layout()
        try expect(!store.queryPending && !deselected && store.selectedActivity == id && inbox.reader === reader)
    }
    var replacement = [storeRow("arrival", seq: 9)] + rows
    try replace("T2", rows: replacement)
    try expect(store.selectedMessageBody == "Expanded" && reader.string == "Expanded" && reader.canCopyRaw &&
               store.canMarkRead(row) && store.activityRows.first?.signal_id == "arrival" && f.written.isEmpty)
    guard width == 540 else { return }
    replacement[1]["unread"] = false
    replacement[1]["row_generation"] = nil
    try replace("T3", rows: replacement)
    let updated = store.activityRows[1]
    try expect(!updated.unread && !store.canMarkRead(updated) && store.selectedMessageBody == nil && reader.truncated)

    // A read or copy delivered while the page is revoked cannot be published.
    let pending = try f.action(.readActivityMessage)
    var copied = false
    let copyText = store.copyText
    defer { store.copyText = copyText }
    store.copyText = { _ in copied = true; return true }
    store.copyMessage(updated)
    let copy = try f.action(.copyActivityMessage)
    var page = f.activityPage(open, rows: replacement)
    page["activity_snapshot"] = "T4"
    try f.snapshot(fields: page)
    let refresh = try f.action(.queryDirectory)
    inbox.layout()
    try f.receive(.activityMessageBody, ["request_id": pending["request_id"]!, "hub": "work", "signal_id": "M", "seq": 7, "message": "Stale"])
    try f.receive(.activityMessage, ["request_id": copy["request_id"]!, "message": "Stale"])
    try expect(!store.loadingOriginal && !store.copyingOriginal && !copied && store.selectedMessageBody == nil && store.readerFailure == nil)
    try f.directory(refresh, fields: page)
    inbox.layout()
    let retry = try f.action(.readActivityMessage)
    try expect(retry["activity_snapshot"] as? String == "T4" && retry["signal_id"] as? String == "M" && f.written.isEmpty)
    try f.receive(.activityMessageBody, ["request_id": retry["request_id"]!, "hub": "work", "signal_id": "M", "seq": 7, "message": "Current"])
    inbox.layout()
    try await inbox.awaitReaderText("Current")
    try expect(!deselected && !copied && f.written.isEmpty)
}

@MainActor
private func independentDirectoryAndInbox() throws {
    let f = StoreFixture(), app = f.app, directory = app.workspace, inbox = app.inbox
    try f.snapshot()
    directory.open()
    let directoryOpen = try f.action(.openDirectory)
    inbox.open(mode: .activity)
    try expect(inbox.queryPending && f.written.isEmpty, "Activity must not supersede the daemon's in-flight Find")
    let attachment: [String: Any] = ["host_id": "studio", "location": "device", "display_name": "Studio.local", "availability": "ACTIVE", "is_local": false]
    let peer = storePeer("target").merging(["attachments": [attachment]]) { _, update in update }
    try f.directory(directoryOpen, fields: ["peers": [peer]])
    let inboxOpen = try f.action(.openDirectory)
    directory.selectDirectory(.peer(.init(wrappedValue: "work:target")))
    directory.selectDeviceScope(.device(.init(wrappedValue: "studio")))
    try expect(directory.deviceIDs == [.init(wrappedValue: "studio")] && directory.deviceTitle(.init(wrappedValue: "studio")) == "Studio")
    try expect(directory.visiblePeers.map(\.scoped_id) == ["work:target"])
    let raw = storeRow("parent").merging(["body_generation": "body-v1", "message_truncated": true]) { _, update in update }
    try f.activity(inboxOpen, rows: [storeRow("first")], fields: ["activity_total": 81, "activity_next_offset": 80])
    inbox.moveActivityPage(forward: true)
    try f.activity(f.action(.queryDirectory), rows: [raw], fields: ["activity_total": 81])
    let parent = try inbox.activityRows.first.unwrap("Missing selected original")
    let selection = ActivityRowID(parent)
    inbox.selectActivity(selection)
    inbox.loadVisibleMessageBody(inbox.eagerBodyTarget(for: parent))
    let read = try f.action(.readActivityMessage)
    try expect(read["expected_body_generation"] as? String == "body-v1" && read["expected_row_generation"] == nil && read["activity_snapshot"] == nil)
    try f.receive(.activityMessageBody, ["request_id": read["request_id"]!, "hub": "work", "signal_id": "parent", "seq": 7, "message": "Full original"])
    try expect(inbox.selectedMessageBody == "Full original" && f.written.isEmpty, "Loading an original must not acknowledge it")
    inbox.copyMessage(parent)
    let copy = try f.action(.copyActivityMessage)
    try expect(copy["expected_body_generation"] as? String == "body-v1" && copy["expected_row_generation"] == nil)
    try f.receive(.error, ["request_id": copy["request_id"]!, "source_op": "copy_activity_message", "error": "Stale original", "error_code": "STALE_GENERATION"])

    directory.refresh()
    let find = try f.action(.queryDirectory)
    try expect(directory.directorySelection != nil && directory.peers.count == 1 && !directory.directoryActionsAvailable)
    inbox.markRead(parent)
    let ack = try f.action(.ackSignals)
    try expect(ack["expected_row_generation"] as? String == "generation-7" && ack["expected_body_generation"] == nil)
    var readback = raw
    readback["row_generation"] = nil
    readback["unread"] = false
    let passive = f.activityPage(inboxOpen, rows: [storeRow("first")]).merging([
        "activity_snapshot": "after-read", "activity_total": 81, "activity_unread_count": 0,
        "request_id": ack["request_id"]!, "source_op": "ack_signals", "committed": true
    ]) { _, update in update }
    try f.receive(.state, passive)
    try expect(inbox.queryPending && !inbox.canCopyMessage(parent) && !inbox.canMarkRead(parent) && f.written.isEmpty)
    try expect(inbox.activity?.activity_offset == 80 && inbox.selectedActivity == selection && inbox.selectedMessageBody == "Full original")
    try f.directory(find, fields: ["peers": [peer]])
    try expect(directory.directoryActionsAvailable && directory.directorySelection == .peer(.init(wrappedValue: "work:target")))
    let refresh = try f.action(.queryDirectory)
    try expect(refresh["activity_offset"] as? Int == 80 && refresh["activity_snapshot"] as? String == "after-read")
    try f.activity(refresh, rows: [readback], fields: ["activity_snapshot": "after-read", "activity_total": 81, "activity_unread_count": 0])
    try expect(inbox.selectedActivity == selection && inbox.selectedMessageBody == "Full original" && !inbox.queryPending)
    try expect(inbox.activityRows.first?.row_generation == nil && inbox.activityRows.first?.body_generation == "body-v1" && f.written.isEmpty)
    inbox.refresh()
    readback["body_generation"] = "body-v2"
    try f.activity(f.action(.queryDirectory), rows: [readback], fields: ["activity_snapshot": "new-original", "activity_total": 81])
    try expect(inbox.selectedActivity == selection && inbox.selectedMessageBody == nil,
               "A changed body generation must discard the old full text even if the preview did not change")
    var query = inbox.query
    query.text = .init(wrappedValue: "different account activity search")
    inbox.changeQuery(query)
    try expect(inbox.activity == nil && inbox.selectedActivity == nil && inbox.selectedMessageBody == nil && directory.directoryActionsAvailable)
    let search = try f.action(.queryDirectory)
    try f.activity(search, rows: [])

    func takeQuery(_ mode: DirectoryMode, _ text: String) throws -> (id: String, action: [String: Any]) {
        let action = try f.action(.queryDirectory)
        let id = try (action["request_id"] as? String).unwrap("Missing query request ID")
        try expect(action["mode"] as? String == mode.rawValue && action["query"] as? String == text &&
                   app.isPending(id) && f.written.isEmpty, "Wrong owner or extra request for \(mode): \(text)")
        return (id, action)
    }
    func loseProjection(_ id: String) throws {
        try f.receive(.directory, ["request_id": id]) // Correlated reply with neither page, not a successful empty page.
        try expect(!app.isPending(id))
    }
    directory.refresh()
    let lostFind = try takeQuery(.directory, "")
    inbox.refresh()
    try expect(inbox.queryPending && f.written.isEmpty)
    try loseProjection(lostFind.id)
    let retryFind = try takeQuery(.directory, "")
    try expect(retryFind.id != lostFind.id && directory.queryPending && inbox.queryPending && inbox.activity != nil)
    try loseProjection(retryFind.id)
    let lostActivity = try takeQuery(.activity, query.text.wrappedValue)
    let findFailure = try directory.error.unwrap("Directory did not report exhausted recovery")
    try expect(!directory.queryPending && directory.directory == nil && directory.directorySelection == nil && inbox.queryPending)

    directory.refresh() // Queue the exhausted Directory scope behind Inbox.
    try expect(directory.queryPending && f.written.isEmpty)
    try loseProjection(lostActivity.id)
    let retryActivity = try takeQuery(.activity, query.text.wrappedValue)
    try expect(retryActivity.id != lostActivity.id && inbox.queryPending && directory.error == findFailure)
    try loseProjection(retryActivity.id)
    let sameFind = try takeQuery(.directory, "")
    let activityFailure = try inbox.error.unwrap("Inbox did not report exhausted recovery")
    try expect(!inbox.queryPending && inbox.activityRows.isEmpty && inbox.selectedActivity == nil)
    inbox.refresh()
    try expect(inbox.queryPending && f.written.isEmpty)
    try loseProjection(sameFind.id)
    let sameActivity = try takeQuery(.activity, query.text.wrappedValue)
    try loseProjection(sameActivity.id)
    try expect(!directory.queryPending && !inbox.queryPending && directory.error == findFailure && inbox.error == activityFailure &&
               f.written.isEmpty, "Manual refresh must not replenish either exhausted scope's automatic budget")

    var newFind = directory.query
    newFind.text = .init(wrappedValue: "target")
    directory.changeQuery(newFind)
    let freshFind = try takeQuery(.directory, newFind.text.wrappedValue)
    query.text = .init(wrappedValue: "Raw")
    inbox.changeQuery(query)
    try expect(inbox.queryPending && f.written.isEmpty)
    try loseProjection(freshFind.id)
    let recoveredFind = try takeQuery(.directory, newFind.text.wrappedValue)
    try f.directory(retryFind.action, fields: ["peers": [storePeer("stale")]])
    try expect(directory.queryPending && directory.peers.isEmpty && app.isPending(recoveredFind.id))
    try f.directory(recoveredFind.action, fields: ["peers": [peer]])
    let freshActivity = try takeQuery(.activity, query.text.wrappedValue)
    try loseProjection(freshActivity.id)
    let recoveredActivity = try takeQuery(.activity, query.text.wrappedValue)
    try f.activity(retryActivity.action, rows: [storeRow("stale")])
    try expect(inbox.queryPending && inbox.activityRows.isEmpty && app.isPending(recoveredActivity.id))
    try f.activity(recoveredActivity.action, rows: [raw])
    try expect(directory.directoryActionsAvailable && directory.error == nil && directory.peers.map(\.session_id) == ["target"] &&
               !inbox.queryPending && inbox.error == nil && inbox.activityRows.map(\.signal_id) == ["parent"] && f.written.isEmpty)
    inbox.close()
    try expect(directory.isOpen && f.written.isEmpty, "Closing Inbox must not close the shared daemon subscription")
}

@MainActor
private func passiveActivityReplacementFailures() throws {
    enum End: CaseIterable { case removed, offset, hub, submit, lostProjection }
    for end in End.allCases {
        let f = StoreFixture(), store = f.app.workspace
        let hubs = [storeHub("personal")]
        try f.snapshot(hubs: hubs)
        store.open(mode: .activity)
        let open = try f.action(.openDirectory)
        let raw = storeRow("R").merging(["message_truncated": true, "can_reply": false]) { _, new in new }
        try f.activity(open, rows: [raw])
        let row = store.activityRows[0]
        store.selectActivity(.init(row))
        store.loadVisibleMessageBody(store.eagerBodyTarget(for: row))
        let read = try f.action(.readActivityMessage)
        try f.receive(.activityMessageBody, ["request_id": read["request_id"]!, "hub": "work", "signal_id": "R", "seq": 7, "message": "Expanded"])
        var page = f.activityPage(open, rows: [])
        page["activity_snapshot"] = "T2"
        if end == .submit {
            f.app.quit()
            _ = try f.action(.quit)
            store.applyPassiveActivity(try decode(ActivityPage.self, page))
        } else {
            try f.snapshot(hubs: hubs, fields: page)
            let query = try f.action(.queryDirectory)
            try expect(store.queryPending && store.selectedActivity == .init(row) && store.selectedMessageBody == "Expanded" &&
                       !store.canMarkRead(row) && !store.canCopyMessage(row) && !store.canRemove(row) && store.activityMenu(for: row) == nil)
            if end == .lostProjection {
                try f.directory(query)
                let retry = try f.action(.queryDirectory)
                try expect(store.queryPending && store.selectedActivity == .init(row) && !store.hasActivitySnapshot)
                try f.directory(retry)
            } else {
                if end == .offset { page["activity_offset"] = 80 }
                if end == .hub { page["activity_hub"] = "personal" }
                try f.directory(query, fields: page)
            }
        }
        try expect(!store.queryPending && store.activityRows.isEmpty && store.selectedActivity == nil &&
                   store.selectedMessageBody == nil && f.written.isEmpty, "Unsettled replacement: \(end)")
        if end == .removed { try expect(store.activity?.activity_snapshot == "T2" && store.error == nil) }
        else { try expect(store.activity == nil && store.scopedUnreadCount == nil) }
    }
}

@MainActor
func inboxEagerBody() async throws {
    let f = StoreFixture(), app = f.app, store = app.workspace
    try f.snapshot()
    store.open(mode: .activity)
    let raw = storeRow("M").merging(["message_truncated": true, "row_generation": "gen-1"]) { _, new in new }
    let second = storeRow("second", seq: 8).merging(["message_truncated": true]) { _, new in new }
    let compactOpen = try f.action(.openDirectory)
    try f.activity(compactOpen, rows: [raw, second])
    let row = store.activityRows[0]
    var clipboard = "Unrelated clipboard text"
    store.copyText = { clipboard = $0; return true }
    let inbox = MountedInbox(app, width: 320)
    defer { inbox.window.contentViewController = nil }
    let layoutReader = inbox.layout
    layoutReader()
    try expect(store.selectedActivity == nil && inbox.actions.isEmpty && f.written.isEmpty, "Compact browsing must start on the list")
    store.selectActivity(.init(row))
    layoutReader()
    try expect(f.written.isEmpty && !store.loadingOriginal, "Compact browsing must not fetch the selected preview")
    try expect(inbox.actions.count == 1, "Compact list should show Open Message (got \(inbox.actions.count) default actions)")
    inbox.actions.removeFirst()()
    layoutReader()
    let initial = try f.action(.readActivityMessage)
    try expect(initial["signal_id"] as? String == row.signal_id && store.loadingOriginal && f.written.isEmpty)
    layoutReader()
    try expect(f.written.isEmpty, "Reader relayout duplicated an in-flight read")
    try f.receive(.error, ["request_id": initial["request_id"]!, "source_op": "read_activity_message", "hub": "work", "ok": false,
                           "error": "Original unavailable."])
    layoutReader()
    try expect(!store.loadingOriginal && store.readerFailure?.action == .loadOriginal && f.written.isEmpty)
    store.loadMessageBody(row)
    let retry = try f.action(.readActivityMessage)
    try f.receive(.activityMessageBody, ["request_id": retry["request_id"]!, "hub": "work", "signal_id": row.signal_id,
                                         "seq": row.seq!, "message": "Expanded"])
    inbox.window.setContentSize(.init(width: 540, height: 590))
    layoutReader()
    try expect(store.selectedMessageBody == "Expanded" && store.readerFailure == nil && f.written.isEmpty)
    try await passiveInboxReader(f, inbox: inbox, width: 540, open: compactOpen, rows: [raw, second])

    store.close()
    _ = try f.action(.closeDirectory)
    inbox.window.setContentSize(.init(width: 790, height: 590))
    store.open(mode: .activity)
    layoutReader()
    try expect(store.selectedActivity == nil)
    let open = try f.action(.openDirectory)
    try f.activity(open, rows: [raw, second])
    layoutReader()
    let fresh = try f.action(.readActivityMessage)
    try expect(store.selectedActivity == .init(row) && fresh["signal_id"] as? String == row.signal_id && store.loadingOriginal && f.written.isEmpty)
    func revision(_ token: String, rows: [[String: Any]], snapshot: String) throws {
        var page = f.activityPage(open, rows: rows)
        page["activity_snapshot"] = snapshot
        page["directory_revision"] = ["order": ["work"], "by_hub": ["work": token]]
        try f.snapshot(fields: page)
    }
    try revision("other-peer", rows: [raw, second], snapshot: "page-token")
    try expect(store.selectedActivity == .init(row) && store.loadingOriginal && f.written.isEmpty)
    try f.receive(.activityMessageBody, ["request_id": fresh["request_id"]!, "hub": "work", "signal_id": "M", "seq": 7, "message": "Expanded"])
    layoutReader()
    try await passiveInboxReader(f, inbox: inbox, width: 790, open: open, rows: [raw, second])
    store.selectActivity(.init(store.activityRows[2]))
    layoutReader()
    let split = try f.action(.readActivityMessage)
    try expect(split["signal_id"] as? String == "second" && store.loadingOriginal && f.written.isEmpty)
    try f.receive(.activityMessageBody, ["request_id": split["request_id"]!, "hub": "work", "signal_id": "second",
                                         "seq": 8, "message": "Split body"])
    layoutReader()
    let arrival = storeRow("arrival", seq: 9)
    try revision("other-device", rows: [arrival, raw, second], snapshot: "T2")
    try expect(store.selectedMessageBody == "Split body" && !store.loadingOriginal)
    try expect(f.written.isEmpty && clipboard == "Unrelated clipboard text" && store.activityRows.allSatisfy(\.unread),
               "Visibility and manual body retry must not ACK or copy")
    try revision("sender-changed", rows: [arrival, raw, second.merging(["can_reply": false]) { _, new in new }], snapshot: "T2")
    let update = try f.action(.queryDirectory)
    try expect(store.selectedActivity == .init(store.activityRows[2]) && store.selectedMessageBody == "Split body" && store.queryPending)
    try f.activity(update, rows: [arrival, raw, second.merging(["can_reply": false]) { _, new in new }], fields: ["activity_snapshot": "T2"])
    try expect(!store.queryPending && store.selectedMessageBody == "Split body" && !store.canReply(store.activityRows[2]))
}

@MainActor
private func removeActivityMessage() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    let rows = [storeRow("same:id", seq: 7), storeRow("same:id", seq: 8)]
    workspace.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: rows, fields: ["activity_unread_count": 2])
    let item = workspace.activityRows[0], sibling = workspace.activityRows[1]
    workspace.selectActivity(.init(item))
    var copied = ""
    workspace.copyText = { copied = $0; return true }
    workspace.copyMessage(item)
    workspace.loadMessageBody(item)
    try expect(copied == item.message && workspace.activityRows == [item, sibling] && f.written.isEmpty)
    func review() throws -> ConfirmationRequest {
        workspace.removeMessage(item)
        return try f.app.confirmation.unwrap("No exact Remove confirmation")
    }
    let cancel = try review()
    try expect(cancel.defaultAction == .cancel && cancel.destructive && cancel.acceptTitle == "Remove and Mark Read")
    try expect(cancel.detail == "This hides the message from local history and marks it read across devices on work.")
    f.app.resolveConfirmation(cancel.id, accepted: false)
    try expect(f.written.isEmpty && workspace.scopedUnreadCount == 2 && workspace.activityRows == [item, sibling])
    let staleRow = try review()
    workspace.selectActivity(.init(sibling))
    f.app.resolveConfirmation(staleRow.id, accepted: true)
    workspace.selectActivity(.init(item))
    let stalePage = try review()
    workspace.refresh()
    try f.activity(f.action(.queryDirectory), rows: rows, fields: ["activity_snapshot": "next-page", "activity_unread_count": 2])
    f.app.resolveConfirmation(stalePage.id, accepted: true)
    let staleVisit = try review()
    workspace.close()
    _ = try f.action(.closeDirectory)
    workspace.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: rows, fields: ["activity_snapshot": "next-page", "activity_unread_count": 2])
    workspace.selectActivity(.init(item))
    f.app.resolveConfirmation(staleVisit.id, accepted: true)
    try expect(f.written.isEmpty)
    let accept = try review()
    // A second Delete may be queued before the sheet reaches the screen.
    workspace.removeMessage(item)
    f.app.resolveConfirmation(accept.id, accepted: true)
    let remove = try f.action(.clearActivityHistory)
    try expect(!accept.isCurrent() && !workspace.canRemove(item) && f.app.confirmation == nil)
    workspace.removeMessage(item)
    try expect(f.app.confirmation == nil && f.written.isEmpty)
    workspace.selectActivity(.init(sibling))
    try expect(workspace.canRemove(sibling))
    workspace.selectActivity(.init(item))
    try expect(Set(remove.keys) == ["op", "request_id", "hub", "signal_id", "seq", "activity_snapshot"])
    try expect(remove["hub"] as? String == "work" && remove["signal_id"] as? String == "same:id" &&
               remove["seq"] as? Int == 7 && remove["activity_snapshot"] as? String == "next-page" && f.written.isEmpty)
    try f.receive(.state, ["request_id": remove["request_id"]!, "source_op": "clear_activity_history", "ok": true, "committed": true,
                           "target": ["hub": "work", "signal_id": "same:id"]])
    try f.activity(f.action(.queryDirectory), rows: [rows[1]], fields: ["activity_unread_count": 1])
    try expect(workspace.selectedActivity == nil && workspace.activityRows == [sibling] && sibling.unread && workspace.scopedUnreadCount == 1)
    try expect(workspace.pendingActivityMutations.isEmpty && f.written.isEmpty)

    // Sent history has no received publication sequence. Even when the raw
    // ID is shared, Remove must select only the reviewed side of the exchange.
    var query = workspace.query
    query.filter = .all
    workspace.changeQuery(query)
    var sent = storeRow("same:id", outbound: true)
    sent["seq"] = nil
    sent["unread"] = false
    sent["row_generation"] = nil
    let exchange = [rows[1], sent]
    try f.activity(f.action(.queryDirectory), rows: exchange, fields: ["activity_snapshot": NSNull()])
    let outbound = workspace.activityRows[1]
    workspace.selectActivity(.init(outbound))
    workspace.removeMessage(outbound)
    try expect(f.written.isEmpty && f.app.confirmation == nil)
    workspace.refresh()
    try f.activity(f.action(.queryDirectory), rows: exchange)
    workspace.removeMessage(outbound)
    let hide = try f.action(.clearActivityHistory)
    workspace.removeMessage(outbound)
    try expect(!workspace.canRemove(outbound))
    try expect(hide["outbound"] as? Bool == true && hide["seq"] == nil && hide["bulk"] == nil &&
               hide["signal_id"] as? String == "same:id" && hide["activity_snapshot"] as? String == "page-token" &&
               f.app.confirmation == nil && f.written.isEmpty)
}

private func outboundProjection() throws -> [[String: Any]] {
    try (daemonFrames().last?["activity"] as? [[String: Any]]).unwrap("Missing outbound projection fixture")
}

@MainActor
private func outboundActivityFlow() throws {
    let f = StoreFixture(), store = f.app.inbox
    let projection = try outboundProjection()
    let capability = ["activity_supports_sent": true]
    try f.snapshot(fields: capability)
    var query = store.query
    query.filter = .all
    store.changeQuery(query)
    store.open(mode: .activity)
    var frame = try daemonFrames()[4]
    frame["request_id"] = try f.action(.openDirectory)["request_id"]
    try f.receive(.directory, frame)
    let sent = store.activityRows[0], echo = store.activityRows[1], agent = store.activityRows[2]
    let incoming = store.activityRows[3], cli = store.activityRows[4]
    let labels = ActivityItem.recipientDiscriminators(in: store.activityRows)
    try expect(labels[.init(sent)] == "#a31f" && labels[.init(echo)] == "#b72c" && labels.count == 2)
    try expect(sent.fullRecipient() == "Release Review · alice/reviewer#a31f" && sent.readerSender == "You" &&
               sent.readerDestination == "Release Review" && sent.activitySenderIconID == nil)
    try expect(echo.outbound == false && echo.readerSender == "You" && echo.unreadAcknowledgement == nil)
    try expect(agent.readerSender == "Build Verification · @bob" && agent.activitySenderIconID == "builder" &&
               agent.activitySenderIconID != agent.target_harness && cli.readerSender == "CLI" && cli.activitySenderIconID == nil)
    try expect(incoming.readerDestination == "You" && !agent.isIncomingHuman && !agent.isUnreadHuman)
    try expect(incoming.senderAddress == incoming.from_scoped_id && sent.senderAddress == nil && cli.senderAddress == nil)
    try expect(store.activityRows.map(\.deliveryReceiptLabel) == ["Accepted · live stream", "Accepted · wake queued",
                "Accepted · stored in inbox", nil, nil])
    try expect(store.followUpExplanation(for: echo) == "The recipient is unavailable for follow-up.")
    for (item, action, enabled): (ActivityItem, WorkspaceStore.ActivityMenuAction?, Bool) in [
        (sent, .followUp, true), (echo, .followUp, false), (agent, nil, false), (incoming, .reply, true), (cli, nil, false)
    ] {
        store.selectActivity(.init(item))
        let button = store.activityPrimaryAction(for: item)
        let menu = try store.activityMenu(for: item).unwrap("Missing row actions")
        let menuPrimary = menu.commands.first { $0.action == .reply || $0.action == .followUp }
        try expect(button?.action == action && menuPrimary?.action == action && (button?.enabled ?? false) == enabled &&
                   (menuPrimary?.enabled ?? false) == enabled && f.written.isEmpty)
    }
    let menu = try store.activityMenu(for: sent).unwrap("Missing Sent menu")
    var opened = false
    store.performActivityMenu(menu.target, action: .followUp, onCompose: { opened = true }) { _ in }
    try expect(opened && store.selectedActivity == .init(sent) && store.draft?.pin.origin == .followUp(.init(sent)))
    store.editComposer("A new message to the pinned recipient")
    store.selectActivity(.init(incoming))
    store.sendComposer()
    let publish = try f.action(.sendSignal)
    try expect(publish["to"] as? String == sent.target_scoped_id && publish["parent_seq"] == nil &&
               publish["in_reply_to"] == nil && publish["reconcile_only"] == nil)
    f.now += ReceiptTracker.timeout
    store.expireComposer()
    store.refresh()
    var gone = projection
    gone[0]["can_follow_up"] = false
    gone[0]["follow_up_unavailable_reason"] = "recipient_unavailable"
    try f.activity(f.action(.queryDirectory), rows: gone, fields: capability)
    try expect(store.followUpExplanation(for: store.activityRows[0]) != nil && store.composerStatus == .checkSendStatus)
    store.sendComposer()
    let lookup = try f.action(.sendSignal)
    try expect(lookup["idempotency_key"] as? String == publish["idempotency_key"] as? String &&
               lookup["reconcile_only"] as? Bool == true && lookup["in_reply_to"] == nil && lookup["parent_seq"] == nil)
    try f.receive(.composerResult, ["request_id": lookup["request_id"]!, "source_op": "send_signal", "hub": "work",
                                   "committed": true, "ok": true, "signal_id": "work:follow-up"])
    try expect(store.draft == nil && store.lastSent?.scopedID == "work:follow-up" && f.written.isEmpty,
               "A follow-up must not queue a reply acknowledgement")

    try expect(store.followUpExplanation(for: sent) == nil)
    try f.snapshot(hubs: [storeHub("work", ["status": "offline"])], fields: capability)
    if !store.queryPending { store.refresh() }
    try f.activity(f.action(.queryDirectory), rows: projection, fields: capability)
    let offlineSent = try store.activityRows.first.unwrap("Missing sent row while Hub is offline")
    try expect(offlineSent.followUpTarget == sent.followUpTarget && store.activityPrimaryAction(for: offlineSent)?.enabled == false)
    try expect(store.followUpExplanation(for: offlineSent) == "Hub unavailable. Check the connection in Settings." &&
               store.followUpExplanation(for: echo) == "The recipient is unavailable for follow-up.")
}

@MainActor
private func sentCapabilityAndFilters() throws {
    let f = StoreFixture(), store = f.app.inbox
    var query = store.query
    query.filter = .sent
    store.changeQuery(query)
    try expect(store.query.filter == .me && !store.activityViews.contains(.sent))
    let capability = ["activity_supports_sent": true]
    try f.snapshot(fields: capability)
    store.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [], fields: capability)
    query = store.query
    query.filter = .sent
    query.hub = "work"
    query.text = .init(wrappedValue: "rollback")
    store.changeQuery(query)
    let scope = try f.action(.queryDirectory)
    let row = try outboundProjection()[0]
    let bulk: [String: Any] = ["version": 1, "clear_history_snapshot": "sent-cas",
        "clear_history_accounts": [["hub": "work", "user": "alice", "principal_id": "alice"]]]
    try f.activity(scope, rows: [row], fields: ["activity_supports_sent": true, "activity_bulk": bulk,
                                               "activity_total": 1, "activity_unread_count": 0])
    try expect(store.hasActivityFilters && store.bulkReview(.markRead) == nil)
    store.confirmBulk(try store.bulkReview(.clearHistory).unwrap("Missing Sent Clear History proof"))
    let confirmation = try f.app.confirmation.unwrap("Missing Sent Clear History confirmation")
    try expect(confirmation.title == "Clear local history?" && confirmation.defaultAction == .cancel && confirmation.detail == """
        Remove 1 sent message from history on this Mac? This won't recall it.
        Scope: work, Sent.
        Search: rollback
        Accounts: alice (work).
        """)
    f.app.resolveConfirmation(confirmation.id, accepted: true)
    let clear = try f.action(.clearActivityHistoryProtected)
    try expect(clear["filter"] as? String == "sent" && clear["activity_snapshot"] as? String == "sent-cas" && f.written.isEmpty)
    try f.receive(.state, ["request_id": clear["request_id"]!, "source_op": OutboundOp.clearActivityHistoryProtected.rawValue, "committed": true, "ok": true])
    try f.activity(f.action(.queryDirectory), rows: [], fields: capability)
    store.resetActivityFilters()
    let reset = try f.action(.queryDirectory)
    try expect(reset["filter"] as? String == "sent" && reset["hub"] as? String == "" && reset["query"] as? String == "")
    try f.activity(reset, rows: [], fields: capability)
    try expect(!store.hasActivityFilters && store.query.filter.emptyState.title == "No sent messages")
    try expect(ActivityFilter.allCases.map { $0.emptyState.title } == ["Inbox is empty", "All caught up", "No sent messages", "No activity"])
    try f.snapshot()
    let fallback = try f.action(.queryDirectory)
    try expect(fallback["filter"] as? String == "me" && store.query.filter == .me && !store.activityViews.contains(.sent) && store.activity == nil)
    try f.activity(fallback, rows: [storeRow()])
    try expect(store.activityRows.first?.sent_by_me == nil && store.activityRows.first?.readerSender == "@bob")
    // A correlated page from an older daemon can arrive before its next state frame.
    try f.snapshot(fields: capability)
    query = store.query
    query.filter = .sent
    store.changeQuery(query)
    try f.activity(f.action(.queryDirectory), rows: [row], fields: ["activity_filter": "all"])
    try expect(store.query.filter == .me && store.activityRows.isEmpty && !store.activityViews.contains(.sent))
    try expect(f.action(.queryDirectory)["filter"] as? String == "me")
}

@MainActor
private func readHistoryDisclosure() throws {
    let read = storeRow("read").merging(["unread": false]) { _, new in new }
    let anotherRead = read.merging(["signal_id": "another-read", "seq": 8]) { _, new in new }
    let rows = try outboundProjection()
    for (filter, messages, consequence): (ActivityFilter, [[String: Any]], String) in [
        (.sent, [rows[0]], "Remove 1 sent message from history on this Mac? This won't recall it."),
        (.sent, [rows[0], rows[1]], "Remove 2 sent messages from history on this Mac? This won't recall them."),
        (.all, [read], "Remove 1 message from history on this Mac? Any sent messages won't be recalled."),
        (.all, [read, rows[0]], "Remove 2 messages from history on this Mac? Any sent messages won't be recalled."),
        (.me, [read], "Remove 1 message from history on this Mac? This only removes local history."),
        (.me, [read, anotherRead], "Remove 2 messages from history on this Mac? This only removes local history."),
        (.unread, [read], "Remove 1 message from history on this Mac? This only removes local history."),
        (.unread, [read, anotherRead], "Remove 2 messages from history on this Mac? This only removes local history.")
    ] {
        let f = StoreFixture(), store = f.app.inbox
        try f.snapshot(fields: ["activity_supports_sent": true])
        var query = store.query
        query.filter = filter
        store.changeQuery(query)
        store.open(mode: .activity)
        try f.activity(f.action(.openDirectory), rows: messages, fields: ["activity_supports_sent": true,
            "activity_total": messages.count, "activity_unread_count": 0, "activity_bulk": [
                "version": 1, "clear_history_snapshot": "proof", "mark_read_snapshot": NSNull(),
                "clear_history_accounts": [["hub": "work", "user": "alice", "principal_id": "alice"]]]])
        try expect(store.bulkReview(.markRead) == nil)
        store.confirmBulk(try store.bulkReview(.clearHistory).unwrap("Missing local Clear review"))
        let request = try f.app.confirmation.unwrap("Missing Clear confirmation")
        try expect(request.title == "Clear local history?" && request.defaultAction == .cancel && request.destructive)
        try expect(request.detail == """
            \(consequence)
            Scope: All Hubs, \(filter.title).
            Accounts: alice (work).
            """)
    }
}

@MainActor
private func clearHistoryDisclosure() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    let rows = [storeRow("first"), storeRow("second"), storeRow("read").merging(["unread": false]) { _, new in new }]
    let accounts = [["hub": "work", "user": "alice", "principal_id": "alice"]]
    func project(_ request: [String: Any], token: String) throws {
        try f.activity(request, rows: rows, fields: ["activity_total": 3, "activity_unread_count": 2, "activity_bulk": [
            "version": 1, "clear_history_snapshot": token, "clear_history_accounts": accounts,
            "mark_read_snapshot": "read-proof", "mark_read_accounts": accounts, "mark_read_count": 2]])
    }
    workspace.open(mode: .activity)
    try project(f.action(.openDirectory), token: "first-clear-proof")
    let review = try workspace.bulkReview(.clearHistory).unwrap("No protected Clear review")
    try expect(review.effect == .clearHistory(hidden: 3, acknowledged: 2))
    workspace.confirmBulk(review)
    let first = try f.app.confirmation.unwrap("Clear review not presented")
    try expect(first.title == "Clear reviewed history?" && first.defaultAction == .cancel && first.destructive)
    try expect(first.detail == """
        Hide the reviewed records from local history. Acknowledgements sync across devices.
        History records to hide: 3.
        Unread messages to acknowledge (mark read): 2.
        Scope: All Hubs, For Me.
        Accounts: alice (work).
        """)
    workspace.refresh()
    try project(f.action(.queryDirectory), token: "new-clear-proof")
    f.app.resolveConfirmation(first.id, accepted: true)
    try expect(f.written.isEmpty, "Expired review submitted the replacement token")
    workspace.confirmBulk(try workspace.bulkReview(.clearHistory).unwrap("No replacement Clear review"))
    let second = try f.app.confirmation.unwrap("Replacement Clear review not presented")
    f.app.resolveConfirmation(second.id, accepted: true)
    let clear = try f.action(.clearActivityHistoryProtected)
    try expect(clear["activity_snapshot"] as? String == "new-clear-proof" && clear["filter"] as? String == "me")
}

private enum ActivitySettlementView { case origin, personalDirectory, personalUnread }

@MainActor
private func activitySettlement(in view: ActivitySettlementView) throws {
    // Captured by ui::pipe. The current daemon emits STALE_GENERATION for these
    // operations; also exercise the companion's authority_changed envelope path.
    let url = URL(fileURLWithPath: CommandLine.arguments[1]).deletingLastPathComponent().appendingPathComponent("ActivityRefusals.json")
    let refusals = try (JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [[String: Any]]).unwrap("Missing refusal frames")
    let accounts = [["hub": "work", "user": "alice", "principal_id": "alice"]]
    let proof: [String: Any] = ["version": 1, "mark_read_snapshot": "mark", "clear_history_snapshot": "clear",
                                "mark_read_accounts": accounts, "clear_history_accounts": accounts, "mark_read_count": 1]
    for op in [OutboundOp.markActivityRead, .clearActivityHistoryProtected, .ackSignals, .clearActivityHistory] {
        for outcome in [ReceiptTracker.Outcome.committed, .unknown, .failed, .authorityChanged, .accepted] {
            let f = StoreFixture(), workspace = f.app.workspace
            try f.snapshot()
            workspace.open(mode: .activity)
            try f.activity(f.action(.openDirectory), rows: [storeRow()], fields: ["activity_total": 1, "activity_bulk": proof])
            if op == .ackSignals || op == .clearActivityHistory {
                let row = try workspace.activityRows.first.unwrap("Missing message")
                workspace.selectActivity(.init(row))
                if op == .ackSignals { workspace.markRead(row) }
                else {
                    workspace.removeMessage(row)
                    f.app.resolveConfirmation(try f.app.confirmation.unwrap("Missing Remove review").id, accepted: true)
                }
            } else {
                let review = try workspace.bulkReview(op == .markActivityRead ? .markRead : .clearHistory).unwrap("Missing bulk review")
                workspace.confirmBulk(review)
                f.app.resolveConfirmation(try f.app.confirmation.unwrap("Missing confirmation").id, accepted: true)
            }
            let mutation = try f.action(op)
            let id = try (mutation["request_id"] as? String).unwrap("Missing mutation ID")
            let origin = try workspace.queryScope.unwrap("Missing originating Activity scope")
            let removing = op == .clearActivityHistory ? workspace.selectedActivity : nil
            let marking = op == .ackSignals ? workspace.selectedActivity : nil
            let bulk = op == .markActivityRead || op == .clearActivityHistoryProtected
            try expect(workspace.pendingActivityMutations == [id: .init(origin: origin, removing: removing, marking: marking, bulk: bulk)])
            try expect(workspace.bulkReview(.markRead) == nil && workspace.bulkReview(.clearHistory) == nil)
            if let item = workspace.activityRows.first { workspace.markRead(item) }
            try expect(f.written.isEmpty, "Pending mutations fenced a competing action")
            let rejected = outcome == .failed || outcome == .authorityChanged
            if view != .origin {
                var query = workspace.query
                query.hub = "personal"
                query.mode = view == .personalDirectory ? .directory : .activity
                query.filter = .unread
                workspace.changeQuery(query)
                let personal = try f.action(.queryDirectory)
                if view == .personalDirectory {
                    try f.directory(personal, fields: ["peers": [storePeer("peer", hub: "personal")]])
                } else {
                    try f.activity(personal, rows: [storeRow("personal-message").merging(["hub": "personal"]) { _, new in new }],
                                   fields: ["activity_snapshot": "personal-page", "activity_unread_count": 2])
                }
                // Keep a real prior error alongside the mounted page. Directory
                // refusals instead check that a clean Directory stays error-free.
                if view == .personalUnread || !rejected {
                    workspace.refresh()
                    let request = try f.action(.queryDirectory)
                    try f.receive(.error, ["request_id": request["request_id"]!, "source_op": "query_directory", "error": "Previous query failed."])
                    try expect(workspace.error == "Previous query failed.")
                }
            }
            let previousPage = workspace.activity?.activity_snapshot
            let previousRows = workspace.activityRows.map(ActivityRowID.init)
            let previousCount = workspace.scopedUnreadCount
            let previousError = workspace.error
            let previousPeers = workspace.peers
            let previousPending = workspace.queryPending
            var diagnostic: String?
            if rejected {
                var frame = op == .ackSignals || op == .clearActivityHistory ? ["op": "error", "source_op": op.rawValue, "ok": false,
                                                  "error": "Activity row generation has changed."] as [String: Any]
                    : try refusals.first { $0["operation"] as? String == op.rawValue }.unwrap("Missing daemon refusal")
                frame["request_id"] = id
                if outcome == .authorityChanged { frame["authority_changed"] = true }
                diagnostic = try (frame["error"] as? String).unwrap("Missing refusal diagnostic")
                f.app.receive(try decode(IncomingFrame.Envelope.self, frame))
            } else {
                try f.receive(.state, ["source_op": op.rawValue, "request_id": id, "committed": outcome == .committed,
                                       "outcome_unknown": outcome == .unknown, "ok": outcome == .accepted])
            }
            let context = "\(op) / \(outcome) / \(view)"
            try expect(!f.app.isPending(id) && workspace.pendingActivityMutations.isEmpty, context)
            let shouldRefresh = view != .personalDirectory && outcome != .accepted && (view == .origin || (!rejected && op != .clearActivityHistory))
            if shouldRefresh {
                let action = op == .ackSignals ? "Mark Read" : op == .markActivityRead ? "Mark All Read" : op == .clearActivityHistory ? "Remove" : "Clear History"
                let expectedError = diagnostic.map { "\(action): No change was made. Review the refreshed counts and items before retrying. \($0)" }
                try expect(workspace.error == expectedError, context)
                try expect(workspace.activity?.activity_snapshot == previousPage && workspace.scopedUnreadCount == previousCount &&
                           workspace.queryPending && !workspace.hasActivitySnapshot, context)
                let refresh = try f.action(.queryDirectory)
                try expect(refresh["mode"] as? String == "activity" && refresh["hub"] as? String == workspace.query.hub &&
                           refresh["filter"] as? String == workspace.query.filter.rawValue && refresh["activity_snapshot"] == nil, context)
                try f.activity(refresh, rows: [storeRow("fresh")], fields: ["activity_unread_count": 3])
                try expect(workspace.activityRows.first?.signal_id == "fresh" && workspace.scopedUnreadCount == 3 && !workspace.queryPending, context)
                try expect(workspace.error == expectedError, context)
            } else {
                try expect(workspace.activity?.activity_snapshot == previousPage && workspace.activityRows.map(ActivityRowID.init) == previousRows &&
                           workspace.scopedUnreadCount == previousCount && workspace.error == previousError &&
                           workspace.peers == previousPeers && workspace.queryPending == previousPending, context)
            }
            try expect(f.written.isEmpty, "Unexpected submission: \(context)")
        }
    }
}

@MainActor
private func activityMutationCleanup() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    try f.snapshot()
    workspace.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [storeRow()])
    let item = try workspace.activityRows.first.unwrap("No unread row")
    workspace.selectActivity(.init(item))
    workspace.markRead(item)
    let ack = try f.action(.ackSignals)
    let id = try (ack["request_id"] as? String).unwrap("Missing ACK ID")
    try f.receive(.error, ["request_id": "unrelated", "source_op": "ack_signals", "error": "Unrelated refusal"])
    try expect(workspace.pendingActivityMutations.keys.contains(id) && workspace.error == nil && f.written.isEmpty)
    f.now += ReceiptTracker.timeout
    try f.receive(.error, ["request_id": id, "source_op": "ack_signals", "error": "Late refusal"])
    try expect(workspace.pendingActivityMutations.isEmpty && !f.app.isPending(id) && workspace.error == nil)
    try f.activity(f.action(.queryDirectory), rows: [storeRow()])
    func remove() throws {
        try expect(workspace.canRemove(item))
        workspace.removeMessage(item)
        f.app.resolveConfirmation(try f.app.confirmation.unwrap("Missing Remove confirmation").id, accepted: true)
        try expect(!workspace.canRemove(item) && workspace.pendingActivityMutations.count == 1)
    }
    try remove()
    let removal = try f.action(.clearActivityHistory)
    workspace.close()
    _ = try f.action(.closeDirectory)
    try expect(workspace.pendingActivityMutations.count == 1)
    try f.receive(.state, ["request_id": removal["request_id"]!, "source_op": "clear_activity_history", "committed": true])
    try expect(workspace.pendingActivityMutations.isEmpty && f.written.isEmpty)

    workspace.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [storeRow()])
    workspace.selectActivity(.init(item))
    try remove()
    for _ in 0...128 { workspace.markRead(item) }
    try expect(workspace.pendingActivityMutations.count == 1 && f.written.count == 1 && !workspace.markReadPending(item))
    let pipe = Pipe()
    var disconnected = false
    f.app.onExit = { _ in disconnected = true; CFRunLoopStop(CFRunLoopGetCurrent()) }
    f.app.start(fd: pipe.fileHandleForReading.fileDescriptor)
    try pipe.fileHandleForWriting.close()
    withExtendedLifetime(pipe) { _ = CFRunLoopRunInMode(.defaultMode, 0.5, false) }
    try expect(disconnected && workspace.pendingActivityMutations.isEmpty)
}

@MainActor
private func committedSendAdvisory() throws {
    // Replay the daemon's combined visibility and sent-history maintenance warning.
    // Rebind the request ID to the test's actual send or reply.
    let url = URL(fileURLWithPath: CommandLine.arguments[1]).deletingLastPathComponent().appendingPathComponent("ComposerResult.json")
    var receipt = try (JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any]).unwrap("Missing send receipt")
    let authority = try (receipt["receipt_authority"] as? [String: Any]).unwrap("Missing publication authority")
    let sender = try ((receipt["target"] as? [String: String])?["to"]).unwrap("Missing destination")
    let signal = "local:sig_e036353f581b478a8e60e6b83603b1fe"
    let maintenance = "Message sent; local sent history could not be refreshed"
    let visibility = "Sent. The recipient can reply to this message for up to 7 days while this node stays listening, but teammates cannot find you or start new chats while visibility is Only Me."
    let warning = "\(visibility)\n\(maintenance)"
    for fields in [["warning": warning], ["warning": visibility, "maintenance_warning": maintenance],
                   ["warning": warning, "maintenance_warning": maintenance]] {
        let decoded = try decode(ReceiptEnvelope.self, ["op": "composer_result"].merging(fields) { _, new in new })
        try expect(decoded.advisoryText == warning)
    }
    let legacy = try decode(ReceiptEnvelope.self, ["op": "composer_result", "warning": maintenance, "maintenance_warning": maintenance])
    try expect(legacy.advisoryText == maintenance)
    for reply in [false, true] {
        let f = StoreFixture(), workspace = f.app.workspace
        let localAndPersonal = [storeHub("local", ["action_authority": authority, "url": "https://hub.example.com", "auth_mode": "oidc",
                                                 "authority_epoch": 1, "principal_id": "alice"]), storeHub("personal")]
        let disabledUser = storeHub("user", ["enabled": false])
        let enabledUser = storeHub("user")
        let wireHubs = localAndPersonal + [disabledUser]
        try f.snapshot(hubs: wireHubs)
        var selected = workspace.query
        selected.hub = "local"
        workspace.changeQuery(selected)
        if reply {
            workspace.open(mode: .activity)
            try f.activity(f.action(.openDirectory), rows: [storeRow().merging(["hub": "local", "from_scoped_id": sender]) { _, new in new }])
            let parent = workspace.activityRows[0]
            workspace.selectActivity(.init(parent))
            workspace.reply(to: parent)
        } else {
            workspace.open()
            try f.directory(f.action(.openDirectory), fields: ["effective_scope": ["constraint": "resolved", "hubs": ["local"], "searched_hubs": ["local"]]])
            try expect(workspace.openComposer(hub: "local", target: sender, display: "Sender"))
        }
        workspace.editComposer("Only publish once")
        func profileUpdate(_ token: String) -> [[String: Any]] {
            [localAndPersonal[0].merging(["profile_generation": token]) { _, new in new },
             localAndPersonal[1], disabledUser]
        }
        try f.snapshot(hubs: profileUpdate("edited-before-send"))
        try expect(workspace.composerStatus == .ready && f.written.isEmpty)
        workspace.sendComposer()
        let send = try f.action(.sendSignal)
        try f.snapshot(hubs: profileUpdate("edited-while-sending"))
        workspace.sendComposer()
        try expect(workspace.composerStatus == .sending && f.written.isEmpty, "Profile edit retired or duplicated the pending send")
        if reply {
            f.now += ReceiptTracker.timeout
            workspace.expireComposer()
            workspace.closeComposer()
            try expect(workspace.openComposer(hub: "personal", target: "personal:other", display: "Other"))
            workspace.editComposer("New unsent draft")
        }
        let pin = workspace.draft?.pin
        receipt["request_id"] = send["request_id"]
        let envelope = try decode(IncomingFrame.Envelope.self, receipt)
        f.app.receive(envelope)
        f.app.receive(envelope)
        let sent = try workspace.lastSent.unwrap("Missing accepted reference")
        try expect(sent.hub == "local" && sent.scopedID == signal && sent.advisory == warning && workspace.error == nil)
        let ack = try reply ? f.action(.ackSignals) : [:]
        if reply {
            try expect(ack["signal_id"] as? String == "signal")
            try expect(workspace.composerStatus == .ready && workspace.draft?.pin == pin && workspace.draft?.text == "New unsent draft")
        } else { try expect(workspace.composerStatus == .accepted && workspace.draft == nil) }
        try f.snapshot(hubs: profileUpdate("edited-after-settlement"))
        try expect(workspace.lastSent == sent && f.written.isEmpty)
        var copied = ""
        workspace.copyText = { copied = $0; return true }
        func expectHidden(pending: Bool, line: UInt = #line) throws {
            workspace.reviewLastSent()
            try expect(workspace.queryPending == pending && workspace.lastSent == nil && f.app.confirmation == nil && copied.isEmpty,
                       "Expected Last Sent hidden in \(reply ? "Inbox" : "Directory") at call site \(line) (refresh pending: \(pending))")
        }
        func expectCopyable(line: UInt = #line) throws {
            try expect(workspace.lastSent == sent, "The committed warning and reference should both be visible in \(reply ? "Inbox" : "Directory") at call site \(line)")
            workspace.reviewLastSent()
            let review = try f.app.confirmation.unwrap("Missing Last Sent review")
            try expect(review.surface == (reply ? .inbox : .directory))
            f.app.resolveConfirmation(review.id, accepted: true)
            try expect(copied == signal)
            copied = ""
        }
        func failQuery(_ action: [String: Any]) throws {
            try f.receive(.error, ["request_id": action["request_id"]!, "source_op": "query_directory", "error": "Refresh failed"])
        }
        func project(_ action: [String: Any], fields: [String: Any] = [:]) throws {
            if reply { try f.activity(action, rows: [], fields: fields) }
            else {
                let hub = action["hub"] as? String ?? ""
                let members = hub.isEmpty ? f.app.hubs.filter(\.enabled).map(\.name) : [hub]
                let scope: [String: Any] = ["constraint": "resolved", "all_hubs": hub.isEmpty, "hubs": members, "searched_hubs": members]
                try f.directory(action, fields: ["effective_scope": scope].merging(fields) { _, new in new })
            }
        }
        let original = workspace.query
        func restoreOriginal() throws {
            workspace.changeQuery(original)
            try project(f.action(.queryDirectory))
            try expectCopyable()
        }
        func expectRetainedWhileRefreshing() throws {
            try expect(workspace.queryPending)
            try expectCopyable()
        }
        if reply {
            // Settling the reply acknowledgement invalidates the Activity page.
            try f.receive(.state, ["request_id": ack["request_id"]!, "source_op": "ack_signals", "committed": true])
            try expect(workspace.activity != nil && workspace.queryPending && !workspace.hasActivitySnapshot)
        } else { workspace.refresh() }
        try expectRetainedWhileRefreshing()
        try failQuery(f.action(.queryDirectory))
        try expect(workspace.error == "Refresh failed" && workspace.directoryCoverage == nil)
        try expectCopyable()

        let fences = try wireHubs.filter { $0["enabled"] as? Bool == true }.map { ControlFence(try decode(Hub.self, $0)) }
        func directoryRevision(_ token: String, personal: String = "unchanged") -> [String: Any] {
            ["directory_revision": ["order": ["local", "personal"], "by_hub": ["local": token, "personal": personal]]]
        }
        try f.snapshot(hubs: wireHubs, fields: directoryRevision("before-rename"))
        var rowQuery = original
        if !reply {
            rowQuery.hub = ""
            rowQuery.text = .init(wrappedValue: "hub:local")
            _ = try f.action(.queryDirectory)
            workspace.changeQuery(rowQuery)
        }
        let beforeRename = try f.action(.queryDirectory)
        if reply {
            try f.activity(beforeRename, rows: [storeRow().merging(["hub": "local"]) { _, new in new }])
            let row = try workspace.activityRows.first.unwrap("Missing Activity row before rename")
            workspace.selectActivity(.init(row))
            try expect(workspace.selectedActivity != nil)
        } else {
            try f.directory(beforeRename, fields: ["peers": [storePeer("peer", hub: "local")],
                                                   "effective_scope": ["constraint": "resolved", "hubs": ["local"], "searched_hubs": ["local"]]])
            let peer = try workspace.peers.first.unwrap("Missing Directory row before rename")
            workspace.selectDirectory(.peer(.init(wrappedValue: peer.scoped_id)))
            let selection = workspace.directorySelection
            try expect(selection != nil && workspace.directoryCoverage != nil)
            try f.snapshot(hubs: wireHubs, fields: directoryRevision("before-rename", personal: "off-scope-rename"))
            try expect(f.written.isEmpty && workspace.directorySelection == selection && workspace.peers.map(\.scoped_id) == [peer.scoped_id])
        }
        try expectCopyable()
        try f.snapshot(hubs: wireHubs, fields: directoryRevision("after-rename", personal: reply ? "unchanged" : "off-scope-rename"))
        try expect(f.app.hubs.filter(\.enabled).map { ControlFence($0) } == fences && workspace.query == rowQuery)
        if reply {
            try expect(workspace.activity != nil && workspace.selectedActivity != nil && !workspace.hasActivitySnapshot)
        } else {
            try expect(workspace.directory != nil && workspace.directoryCoverage != nil && workspace.directorySelection != nil &&
                       !workspace.directoryActionsAvailable)
        }
        try expectRetainedWhileRefreshing()
        try failQuery(f.action(.queryDirectory))
        try expect(workspace.error == "Refresh failed" && workspace.peers.isEmpty && workspace.activityRows.isEmpty)
        try expectCopyable()
        if !reply { try restoreOriginal() }

        workspace.refresh()
        try expectRetainedWhileRefreshing()
        let incompatible = try f.action(.queryDirectory)
        if reply {
            try project(incompatible, fields: ["activity_hub": "personal"])
        } else {
            try project(incompatible, fields: ["effective_scope": ["constraint": "resolved", "hubs": ["personal"], "searched_hubs": ["personal"]]])
        }
        if reply { try expectCopyable() } else { try expectHidden(pending: false) }
        workspace.refresh()
        try failQuery(f.action(.queryDirectory))
        if reply { try expectCopyable() } else { try expectHidden(pending: false) }
        workspace.refresh()
        try project(f.action(.queryDirectory))
        try expectCopyable()

        var foreign = original
        foreign.hub = "personal"
        workspace.changeQuery(foreign)
        try expectHidden(pending: true)
        try project(f.action(.queryDirectory))
        try expectHidden(pending: false)
        try restoreOriginal()
        for text in ["HUB:personal", "hub:local hub:personal", "different search text"] {
            var query = original
            query.text = .init(wrappedValue: text)
            workspace.changeQuery(query)
            let visible = reply && text == "different search text"
            if visible { try expectRetainedWhileRefreshing() } else { try expectHidden(pending: true) }
            try failQuery(f.action(.queryDirectory))
            if visible { try expectCopyable() } else { try expectHidden(pending: false) }
            try restoreOriginal()
        }
        if reply {
            var query = workspace.query
            query.hub = "local"
            for (text, visible) in [(" \tHUB:personal\n", false), ("hub:local hub:personal", false), ("hub:\u{0301}local", false),
                                    ("hub:local\u{200B}", false), ("hub:local hub:LOCAL", true)] {
                query.text = .init(wrappedValue: text)
                workspace.changeQuery(query)
                try expect(workspace.queryPending)
                if visible { try expectCopyable() } else { try expectHidden(pending: true) }
                let request = try f.action(.queryDirectory)
                try expect(request["query"] as? String == text)
                try f.activity(request, rows: [])
                try expect(!workspace.queryPending && (workspace.lastSent == sent) == visible)
                workspace.reviewLastSent()
                if visible {
                    let review = try f.app.confirmation.unwrap("Missing restored copy action")
                    f.app.resolveConfirmation(review.id, accepted: true)
                    try expect(copied == signal)
                    copied = ""
                } else { try expect(f.app.confirmation == nil && copied.isEmpty) }
            }
            try restoreOriginal()
        }
        func expectInvalidatedByTopology() throws {
            try expect(workspace.directory == nil && workspace.activity == nil)
            try expectHidden(pending: true)
            try failQuery(f.action(.queryDirectory))
            try expect(workspace.error == "Refresh failed")
            try expectHidden(pending: false)
        }
        let otherAccount = storeAuthority("personal").merging(["principal_id": "bob"]) { _, new in new }
        let otherHub = storeHub("personal", ["principal_id": "bob", "action_authority": otherAccount])
        for picker in ["local", ""] {
            var selector = original
            selector.hub = picker
            if !reply { selector.text = .init(wrappedValue: "user:@alice") }
            if workspace.query == selector { workspace.refresh() }
            else { workspace.changeQuery(selector) }
            // With user absent from the enabled set, Directory resolves user:@alice as a user filter.
            let members = picker.isEmpty ? ["local", "personal"] : ["local"]
            var initialScope: [String: Any] = [
                "effective_scope": ["constraint": "resolved", "all_hubs": picker.isEmpty, "hubs": members, "searched_hubs": members]
            ]
            if !picker.isEmpty { initialScope["directory_membership"] = ["exact": [picker], "folded": ["user"]] }
            try project(f.action(.queryDirectory), fields: reply ? [:] : initialScope)
            try expectCopyable()
            try f.snapshot(hubs: localAndPersonal + [enabledUser], fields: [
                "directory_revision": ["order": ["local", "personal", "user"],
                                       "by_hub": ["local": "user-enabled-\(picker)", "personal": "unchanged", "user": "enabled"]]
            ])
            try expect(workspace.query == selector && f.app.hub("user")?.enabled == true &&
                       f.app.hubs.filter { $0.enabled && $0.name != "user" }.map { ControlFence($0) } == fences)
            if reply {
                try expectRetainedWhileRefreshing()
                try failQuery(f.action(.queryDirectory))
                try expect(workspace.error == "Refresh failed" && !workspace.queryPending)
                try expectCopyable()
            } else {
                try expectInvalidatedByTopology()
            }
            if !reply {
                // Now the term qualifies the user Hub: conflict with Local, or a user-only result with All Hubs.
                workspace.refresh()
                let request = try f.action(.queryDirectory)
                if picker.isEmpty {
                    try project(request, fields: ["effective_scope": ["constraint": "resolved", "hubs": ["user"], "searched_hubs": ["user"]]])
                } else {
                    try f.receive(.error, ["request_id": request["request_id"]!, "source_op": "query_directory", "error": "Conflicting Hub",
                                           "effective_scope": ["constraint": "conflict", "hubs": [], "searched_hubs": []]])
                }
                try expectHidden(pending: false)
                selector.text = original.text
                workspace.changeQuery(selector)
            } else { workspace.refresh() }
            try project(f.action(.queryDirectory))
            try expectCopyable()
            // With no new row revision, disable, add, remove, and replace outside the effective scope.
            let localScope: [String: Any] = ["effective_scope": ["constraint": "resolved", "hubs": ["local"], "searched_hubs": ["local"]]]
            if !reply && picker.isEmpty {
                selector.text = .init(wrappedValue: "hub:local")
                workspace.changeQuery(selector)
                try project(f.action(.queryDirectory), fields: localScope)
                try expectCopyable()
            }
            for hubs in [wireHubs, localAndPersonal + [enabledUser], localAndPersonal, [wireHubs[0], otherHub], wireHubs] {
                try f.snapshot(hubs: hubs)
                if reply && picker.isEmpty {
                    try expectRetainedWhileRefreshing()
                    try project(f.action(.queryDirectory))
                } else {
                    try expect(!workspace.queryPending && f.written.isEmpty, "An off-scope Hub change must not replace the scoped projection")
                }
                try expectCopyable()
            }
        }

        let replacement = authority.merging(["principal_id": "none#bob"]) { _, new in new }
        try f.snapshot(hubs: [storeHub("local", ["action_authority": replacement, "url": "local://", "auth_mode": "none",
                                             "authority_epoch": 1, "principal_id": "none#bob"]), otherHub])
        try expectHidden(pending: true)
        try failQuery(f.action(.queryDirectory))
        try expectHidden(pending: false)
        workspace.refresh()
        try project(f.action(.queryDirectory))
        try expectHidden(pending: false)
        try expect(workspace.draft == nil && workspace.hasParkedDrafts == reply && f.written.isEmpty)
        if reply {
            // The unsent draft belongs to Personal's original account, not the
            // replacement account. Restore only that draft, never the old send.
            try f.snapshot(hubs: wireHubs)
            try expect(workspace.draft?.pin.editor == pin?.editor && workspace.draft?.text == "New unsent draft" && !workspace.hasParkedDrafts)
            try expectHidden(pending: true)
            try project(f.action(.queryDirectory))
            try expectHidden(pending: false)
        }
    }
}

@MainActor
private func allHubPublicationMembership() throws {
    let local = "local", personal = "personal", user = "user"
    for (enabled, replacement) in [([local, personal], [local, personal, user]),
                                   ([local, personal, user], [local, personal]),
                                   ([local, personal], [local, user])] {
        let f = StoreFixture(), store = f.app.workspace
        let signal = "local:sent"
        let queryText = enabled.contains(user) ? "Review" : "user:@alice"
        func snapshot(_ names: [String], localRevision: String = "1") throws {
            let revisions = Dictionary(uniqueKeysWithValues: names.map { ($0, $0 == local ? localRevision : "1") })
            try f.snapshot(hubs: names.map { storeHub($0) }, fields: ["directory_revision": ["order": names, "by_hub": revisions]])
        }
        func page(_ action: [String: Any], _ names: [String]) throws {
            try f.directory(action, fields: ["effective_scope": ["constraint": "resolved", "all_hubs": true, "hubs": names, "searched_hubs": names]])
        }
        var copied: [String] = []
        store.copyText = { copied.append($0); return true }
        func copyReference() throws {
            try expect(store.lastSent?.scopedID == signal)
            store.reviewLastSent()
            let review = try f.app.confirmation.unwrap("Missing copy confirmation")
            f.app.resolveConfirmation(review.id, accepted: true)
            try expect(copied == [signal])
            copied.removeAll()
        }
        try snapshot(enabled)
        var query = store.query
        query.text = .init(wrappedValue: queryText)
        store.changeQuery(query)
        store.open()
        try page(f.action(.openDirectory), enabled)
        try expect(store.openComposer(hub: local, target: "local:peer", display: "Peer"))
        store.editComposer("Keep this reference")
        store.sendComposer()
        let send = try f.action(.sendSignal)
        try f.receive(.composerResult, ["request_id": send["request_id"]!, "ok": true, "committed": true,
                                       "hub": local, "signal_id": signal, "receipt_authority": storeAuthority(local)])
        try copyReference()
        try snapshot(enabled.reversed())
        let ordered = try f.action(.queryDirectory)
        try copyReference()
        try page(ordered, Array(enabled.reversed()))
        try snapshot(enabled.reversed(), localRevision: "2")
        let pending = try f.action(.queryDirectory)
        try copyReference()
        try snapshot(enabled.reversed(), localRevision: "2")
        try expect(store.queryPending && f.written.isEmpty)
        store.reviewLastSent()
        let stale = try f.app.confirmation.unwrap("Missing review before membership change")
        try snapshot(replacement)
        let refresh = try f.action(.queryDirectory)
        try page(pending, enabled)
        try expect(store.queryPending && store.lastSent == nil && !stale.isCurrent())
        f.app.resolveConfirmation(stale.id, accepted: true)
        try expect(copied.isEmpty && f.written.isEmpty)
        try f.receive(.error, ["request_id": refresh["request_id"]!, "source_op": "query_directory", "error": "Refresh failed"])
        store.reviewLastSent()
        try expect(!store.queryPending && store.error == "Refresh failed" && store.lastSent == nil && f.app.confirmation == nil)
        store.refresh()
        let recovered = try f.action(.queryDirectory)
        if replacement.contains(user) {
            try f.directory(recovered, fields: ["effective_scope": ["constraint": "resolved", "hubs": [user], "searched_hubs": [user]],
                                                "directory_membership": ["exact": [user], "folded": [String]()]])
            try expect(store.lastSent == nil)
            // Remove the conflicting name so the original selector can resolve to All Hubs again.
            try snapshot(enabled)
            try page(f.action(.queryDirectory), enabled)
        } else {
            try page(recovered, replacement)
        }
        try copyReference()
        try expect(!store.queryPending && f.written.isEmpty)
        // An empty search can still use the live publishing Hub authority,
        // even before a new resolver is established or if its readback fails.
        query.text = .init(wrappedValue: "")
        store.changeQuery(query)
        let empty = try f.action(.queryDirectory)
        try copyReference()
        try f.receive(.error, ["request_id": empty["request_id"]!, "source_op": "query_directory", "error": "Refresh failed"])
        try copyReference()
    }
}

@MainActor
private func effectiveDirectoryRevision() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    let hubs = [storeHub("local"), storeHub("work")]
    func revision(_ local: String, _ work: String) throws {
        try f.snapshot(hubs: hubs, fields: ["directory_revision": ["order": ["local", "work"], "by_hub": ["local": local, "work": work]]])
    }
    let localScope: [String: Any] = ["constraint": "resolved", "hubs": ["local"], "searched_hubs": ["local"]]
    try revision("local-1", "work-1")
    var query = workspace.query
    query.text = .init(wrappedValue: "hub:local")
    workspace.changeQuery(query)
    workspace.open()
    let pending = try f.action(.openDirectory)
    try revision("local-1", "work-2")
    let refresh = try f.action(.queryDirectory)
    try f.directory(pending, fields: ["peers": [storePeer("stale", hub: "local")], "effective_scope": localScope])
    try expect(workspace.queryPending && workspace.peers.isEmpty)
    try f.directory(refresh, fields: ["peers": [storePeer("target", hub: "local")], "effective_scope": localScope])
    let selection = WorkspaceStore.DirectorySelection.peer(.init(wrappedValue: "local:target"))
    workspace.selectDirectory(selection)
    let scope = workspace.queryScope
    try revision("local-1", "work-3")
    try expect(f.written.isEmpty && workspace.queryScope == scope && workspace.directorySelection == selection &&
               workspace.peers.map(\.scoped_id) == ["local:target"])
    try revision("local-2", "work-3")
    let inScope = try f.action(.queryDirectory)
    try expect(workspace.queryPending && workspace.directorySelection == selection && workspace.queryScope != scope &&
               workspace.directoryActionPeer == nil)
    try f.receive(.error, ["request_id": inScope["request_id"]!, "error": "No scope from refresh"])
    try revision("local-2", "work-4")
    try expect(!workspace.queryPending && f.written.isEmpty, "A scope-less failure must preserve the same-selector watch")
    workspace.refresh()
    let retry = try f.action(.queryDirectory)
    let workScope = ["constraint": "resolved", "hubs": ["work"], "searched_hubs": []] as [String: Any]
    try f.receive(.error, ["request_id": retry["request_id"]!, "error": "Work search unavailable", "effective_scope": workScope])
    try revision("local-3", "work-4")
    try expect(!workspace.queryPending && f.written.isEmpty, "The failure's new scope must stop watching Local")
    try revision("local-3", "work-5")
    _ = try f.action(.queryDirectory)
    try expect(workspace.queryPending && f.written.isEmpty, "The failure's new scope must watch Work")
}

@MainActor
private func pendingDirectoryRevision(manual: Bool) throws {
    let f = StoreFixture(), workspace = f.app.workspace
    let hubs = [storeHub("local"), storeHub("work")]
    func revision(_ local: String, _ work: String) throws {
        try f.snapshot(hubs: hubs, fields: ["directory_revision": ["order": ["local", "work"], "by_hub": ["local": local, "work": work]]])
    }
    try revision("local-1", "work-1")
    var query = workspace.query
    query.text = .init(wrappedValue: "hub:local")
    workspace.changeQuery(query)
    workspace.open()
    let target = storePeer("target", hub: "local")
    let page: [String: Any] = ["peers": [target], "effective_scope": ["constraint": "resolved", "all_hubs": false,
                                                                   "hubs": ["local"], "searched_hubs": ["local"]]]
    try f.directory(f.action(.openDirectory), fields: page)
    let selection = WorkspaceStore.DirectorySelection.peer(.init(wrappedValue: "local:target"))
    workspace.selectDirectory(selection)
    try expect(workspace.directoryActionPeer?.scoped_id == "local:target")
    let local = manual ? "local-1" : "local-2"
    if manual { workspace.refresh() } else { try revision(local, "work-1") }
    let pending = try f.action(.queryDirectory)
    let scope = workspace.queryScope
    try expect(workspace.queryPending && workspace.directory != nil && workspace.directoryCoverage != nil &&
               workspace.directorySelection == selection && workspace.directoryActionPeer == nil && workspace.error == nil)
    try revision(local, "work-2")
    try expect(workspace.queryScope == scope && workspace.queryPending && f.written.isEmpty,
               "A Work-only revision superseded the pending Local refresh")
    let refreshed = page.merging(["peers": [storePeer("target", host: "laptop", hub: "local")]]) { _, new in new }
    try f.directory(pending, fields: refreshed)
    try expect(!workspace.queryPending && workspace.directorySelection == selection && workspace.directoryCoverage != nil &&
               workspace.directoryActionPeer?.host_id == "laptop" && f.written.isEmpty)

    workspace.refresh()
    let superseded = try f.action(.queryDirectory)
    try revision("local-3", "work-2")
    let replacement = try f.action(.queryDirectory)
    try f.directory(superseded, fields: page)
    try expect(replacement["request_id"] as? String != superseded["request_id"] as? String &&
               workspace.queryPending && workspace.directory != nil && workspace.directorySelection == selection)
    try f.directory(replacement, fields: ["effective_scope": page["effective_scope"]!])
    try expect(!workspace.queryPending && workspace.directorySelection == nil && f.written.isEmpty,
               "A selection whose row disappeared must not be restored")
}

@MainActor
private func directoryRevisionScopeInvalidation() throws {
    enum Reset: CaseIterable { case selector, mode, close, hubMap, authorityFailure, allHubsReply, allHubsFailure }
    for reset in Reset.allCases {
        let f = StoreFixture(), workspace = f.app.workspace
        var hubs = [storeHub("local"), storeHub("work")]
        func revision(_ work: String) throws {
            let names = hubs.compactMap { $0["name"] as? String }
            let revisions = Dictionary(uniqueKeysWithValues: names.map { ($0, $0 == "work" ? work : "\($0)-1") })
            try f.snapshot(hubs: hubs, fields: ["directory_revision": ["order": names, "by_hub": revisions]])
        }
        let localScope: [String: Any] = ["constraint": "resolved", "all_hubs": false, "hubs": ["local"], "searched_hubs": ["local"]]
        let allScope: [String: Any] = ["constraint": "resolved", "all_hubs": true, "hubs": ["local", "work"], "searched_hubs": ["local", "work"]]
        try revision("work-1")
        var query = workspace.query
        query.text = .init(wrappedValue: "hub:local")
        workspace.changeQuery(query)
        workspace.open()
        try f.directory(f.action(.openDirectory), fields: ["effective_scope": localScope,
                                                            "directory_membership": ["exact": ["local"], "folded": [String]()]])
        switch reset {
        case .selector:
            var next = query; next.text = .init(wrappedValue: "hub:work")
            workspace.changeQuery(next)
            _ = try f.action(.queryDirectory)
            workspace.changeQuery(query) // Returning to the old selector cannot resurrect its proof.
            _ = try f.action(.queryDirectory)
        case .mode:
            workspace.open(mode: .activity)
            _ = try f.action(.queryDirectory)
            workspace.open()
            _ = try f.action(.queryDirectory)
        case .close:
            workspace.close()
            _ = try f.action(.closeDirectory)
            workspace.open()
            _ = try f.action(.openDirectory)
        case .hubMap:
            workspace.refresh()
            let stale = try f.action(.queryDirectory)
            let scope = workspace.queryScope
            hubs.append(storeHub("personal"))
            try revision("work-1")
            try expect(workspace.queryPending && workspace.queryScope == scope && f.written.isEmpty,
                       "An unrelated Hub does not replace a scoped Local search")
            hubs.removeAll { $0["name"] as? String == "local" }
            try revision("work-1")
            _ = try f.action(.queryDirectory)
            try f.directory(stale, fields: ["effective_scope": localScope])
            try expect(workspace.queryPending && workspace.directory == nil)
        case .authorityFailure, .allHubsFailure:
            workspace.refresh()
            let pending = try f.action(.queryDirectory)
            try f.receive(.error, ["request_id": pending["request_id"]!, "error": "Search unavailable",
                                   "authority_changed": reset == .authorityFailure,
                                   "effective_scope": reset == .authorityFailure ? localScope : allScope])
        case .allHubsReply:
            workspace.refresh()
            try f.directory(f.action(.queryDirectory), fields: ["effective_scope": allScope])
        }
        let scope = workspace.queryScope
        try revision("work-2")
        try expect(workspace.queryPending && workspace.queryScope != scope && f.written.count == 1,
                   "Expected a global watch after \(reset)")
        _ = try f.action(.queryDirectory)
    }
}

@MainActor
private func firstDirectoryRevisionAfterScope() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    let hubs = [storeHub("local"), storeHub("work")]
    try f.snapshot(hubs: hubs)
    workspace.open()
    try f.directory(f.action(.openDirectory), fields: ["effective_scope": ["constraint": "resolved", "hubs": ["local"], "searched_hubs": ["local"]]])
    try f.snapshot(hubs: hubs, fields: ["directory_revision": ["order": ["local", "work"], "by_hub": ["local": "local-1", "work": "work-1"]]])
    try expect(workspace.queryPending && f.written.count == 1, "The first Local revision must be detected from a nil baseline")
    _ = try f.action(.queryDirectory)
}

@MainActor
private func parkedComposerDrafts() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    let work = storeHub(), personal = storeHub("personal")
    let workDisabled = storeHub("work", ["enabled": false]), personalDisabled = storeHub("personal", ["enabled": false])
    try f.snapshot(hubs: [work, personal])
    try expect(workspace.openComposer(hub: "work", target: "work:one", display: "First"))
    workspace.editComposer("First draft")
    try f.snapshot(hubs: [workDisabled, personal])
    try expect(workspace.draft == nil && workspace.hasParkedDrafts)
    try expect(workspace.openComposer(hub: "personal", target: "personal:two", display: "Second"))
    workspace.editComposer("Second draft")
    try f.snapshot(hubs: [workDisabled, personalDisabled])
    try f.snapshot(hubs: [work, personal])
    try expect(!workspace.openComposer(hub: "work", target: "work:another", display: "Another"))
    try expect(workspace.draft?.text == "First draft", "Refusing a new target must show the draft that blocks it")
    workspace.closeComposer()
    try expect(workspace.draft?.text == "Second draft" && !workspace.hasParkedDrafts)
    try f.snapshot(hubs: [work, personalDisabled])
    try expect(workspace.hasParkedDrafts)
    try f.snapshot(hubs: [work])
    try expect(workspace.draft == nil && !workspace.hasParkedDrafts)
}

@MainActor
private func composerAuthority() throws {
    let authority = storeAuthority("local")
    let local = storeHub("local")
    let updated = storeHub("local", ["profile_generation": "profile-edited"])
    let original = try decode(Hub.self, local), edited = try decode(Hub.self, updated)
    try expect(ControlFence(original) != ControlFence(edited) && !ControlFence(original).sharesProfileAuthority(with: ControlFence(edited)))
    let f = StoreFixture()
    try f.snapshot(hubs: [local])
    try expect(f.app.workspace.openComposer(hub: "local", target: "local:target", display: "Target"))
    f.app.workspace.editComposer("Keep the Local draft")
    try f.snapshot(hubs: [updated, storeHub("work", ["enabled": false])])
    try expect(f.app.workspace.composerStatus == .ready)
    try expect(!f.app.settings.saveHub(original: original, name: "local", url: original.url, auth: .auto) && f.written.isEmpty,
               "The stale profile generation was accepted by the Settings edit fence")
    f.app.workspace.sendComposer()
    let send = try f.action(.sendSignal)
    try expect(send["hub"] as? String == "local" && send["to"] as? String == "local:target" && f.written.isEmpty)

    for (key, value) in [("endpoint", "https://replacement.example.com"), ("auth_mode", "token"),
                         ("principal_id", "bob"), ("epoch", 8)] as [(String, Any)] {
        let g = StoreFixture()
        try g.snapshot(hubs: [local])
        try expect(g.app.workspace.openComposer(hub: "local", target: "local:target", display: "Target"))
        g.app.workspace.editComposer("Preserve this draft")
        try g.snapshot(hubs: [storeHub("local", ["action_authority": authority.merging([key: value]) { _, new in new }])])
        g.app.workspace.sendComposer()
        try expect(g.written.isEmpty, "Unfenced \(key) change")
        if key == "epoch" {
            guard case .blocked = g.app.workspace.composerStatus else { throw TestFailure(description: "Epoch change did not block the current send") }
            try expect(g.app.workspace.draft?.text == "Preserve this draft")
        } else {
            try expect(g.app.workspace.draft == nil && g.app.workspace.hasParkedDrafts, "Different owner must not see the draft after \(key) changes")
            try g.snapshot(hubs: [local])
            try expect(g.app.workspace.draft?.text == "Preserve this draft" && !g.app.workspace.hasParkedDrafts && g.written.isEmpty,
                       "Restoring the owner must restore the draft without sending")
        }
    }
    let legacy = try decode(Hub.self, storeHub("local", ["action_authority": NSNull(), "principal_id": NSNull(), "auth_mode": "none"]))
    let replaced = try decode(Hub.self, storeHub("local", ["action_authority": NSNull(), "principal_id": NSNull(), "auth_mode": "none", "user": "bob"]))
    let pin = ComposerAttempts.Pin(editor: UUID(), authority: .init(legacy), target: "local:target", origin: .directory)
    var draft = ComposerAttempts.Draft(pin: pin), attempts = ComposerAttempts()
    attempts.edit(&draft, text: "Preserve this draft")
    for current in [ControlFence(replaced), ControlFence(legacy, target: .init(listener: .init(wrappedValue: "replacement")))] {
        do {
            _ = try attempts.prepare(&draft, current: current, supportsLookup: true, now: f.now)
            throw TestFailure(description: "Legacy user or target change admitted a send")
        } catch ComposerAttempts.AdmissionError.draftUnavailable {
            try expect(attempts.pending == nil)
        }
    }
}

@MainActor
private func publicationScope() throws {
    let f = StoreFixture(), workspace = f.app.workspace
    let hubs = [storeHub(), storeHub("personal")]
    try f.snapshot(hubs: hubs)
    var query = workspace.query; query.hub = "work"
    workspace.changeQuery(query)
    workspace.open()
    try f.directory(f.action(.openDirectory))
    try expect(workspace.openComposer(hub: "work", target: "work:peer", display: "Peer"))
    workspace.editComposer("Work message")
    workspace.sendComposer()
    let send = try f.action(.sendSignal)
    f.now += ReceiptTracker.timeout
    workspace.expireComposer()
    workspace.closeComposer()
    query.hub = "personal"
    workspace.changeQuery(query)
    try f.directory(f.action(.queryDirectory))
    try expect(workspace.openComposer(hub: "personal", target: "personal:other", display: "Other"))
    workspace.editComposer("New draft")
    let pin = workspace.draft?.pin
    try f.receive(.composerResult, ["request_id": send["request_id"]!, "ok": true, "committed": true, "hub": "work",
                                    "signal_id": "work:sent", "receipt_authority": storeAuthority(), "maintenance_warning": "History unavailable"])
    workspace.reviewLastSent()
    try expect(workspace.lastSent == nil && f.app.confirmation == nil && f.written.isEmpty)
    query.hub = "work"; query.mode = .activity
    workspace.changeQuery(query)
    try f.activity(f.action(.queryDirectory), rows: [])
    try expect(workspace.lastSent == nil)
    query.mode = .directory; query.hub = ""; query.text = .init(wrappedValue: "hub:personal")
    workspace.changeQuery(query)
    try expect(workspace.lastSent == nil)
    try f.directory(f.action(.queryDirectory), fields: ["effective_scope": ["constraint": "resolved", "hubs": ["personal"], "searched_hubs": ["personal"]]])
    try expect(workspace.lastSent == nil)
    query.hub = "work"; query.text = .init(wrappedValue: "")
    workspace.changeQuery(query)
    try f.directory(f.action(.queryDirectory))
    try expect(workspace.lastSent?.advisory == "History unavailable" && workspace.lastSent?.scopedID == "work:sent")
    var copied = false
    workspace.copyText = { _ in copied = true; return true }
    let workScope: [String: Any] = ["effective_scope": ["constraint": "resolved", "hubs": ["work"], "searched_hubs": ["work"]]]
    workspace.reviewLastSent()
    let stale = try f.app.confirmation.unwrap("Missing Work reference before query change")
    query.text = .init(wrappedValue: "hub:personal")
    workspace.changeQuery(query)
    try expect(workspace.queryPending && workspace.lastSent == nil && !stale.isCurrent())
    f.app.resolveConfirmation(stale.id, accepted: true)
    workspace.reviewLastSent()
    try expect(!copied && f.app.confirmation == nil)
    let conflict = try f.action(.queryDirectory)
    try f.receive(.error, ["request_id": conflict["request_id"]!, "source_op": "query_directory", "error": "Conflicting Hub",
                           "effective_scope": ["constraint": "conflict", "hubs": [], "searched_hubs": []]])
    try expect(!workspace.queryPending && workspace.lastSent == nil)
    query.text = .init(wrappedValue: "hub:work")
    workspace.changeQuery(query)
    try expect(workspace.queryPending && workspace.lastSent == nil)
    try f.directory(f.action(.queryDirectory), fields: workScope)
    try expect(workspace.lastSent?.advisory == "History unavailable")
    workspace.reviewLastSent()
    let current = try f.app.confirmation.unwrap("Missing restored Work reference")
    f.app.resolveConfirmation(current.id, accepted: true)
    try expect(copied)
    copied = false
    workspace.refresh()
    try expect(workspace.queryPending && workspace.lastSent?.scopedID == "work:sent")
    try f.receive(.error, ["request_id": f.action(.queryDirectory)["request_id"]!, "source_op": "query_directory", "error": "Refresh failed"])
    let sent = try workspace.lastSent.unwrap("Missing Work reference after failed refresh")
    try expect(sent.advisory == "History unavailable")
    workspace.reviewLastSent()
    let review = try f.app.confirmation.unwrap("Missing Work reference after refresh")
    workspace.dismissSendAdvisory(sent)
    f.app.resolveConfirmation(review.id, accepted: true)
    try expect(copied && workspace.lastSent?.scopedID == "work:sent" && workspace.lastSent?.advisory == nil)
    copied = false
    workspace.reviewLastSent()
    let staleAccount = try f.app.confirmation.unwrap("Missing Work reference before account replacement")
    let replacement = storeAuthority().merging(["principal_id": "bob"]) { _, new in new }
    try f.snapshot(hubs: [storeHub("work", ["principal_id": "bob", "action_authority": replacement]), storeHub("personal")])
    f.app.resolveConfirmation(staleAccount.id, accepted: true)
    try expect(!copied && workspace.lastSent == nil)
    try f.snapshot(hubs: hubs)
    try expect(workspace.lastSent == nil && workspace.draft?.pin == pin && workspace.draft?.text == "New draft" && workspace.composerStatus == .ready)
}

@MainActor
private func replyStore() throws {
    for navigate in [false, true] {
        let f = StoreFixture(), workspace = f.app.workspace
        try f.snapshot()
        workspace.open(mode: .activity)
        try f.activity(f.action(.openDirectory), rows: [storeRow()])
        let origin = try workspace.queryScope.unwrap("No reply scope")
        let item = try workspace.activityRows.first.unwrap("No reply source")
        workspace.selectActivity(.init(item))
        workspace.reply(to: item)
        workspace.editComposer("Reply")
        workspace.sendComposer()
        let send = try f.action(.sendSignal)
        try expect(send["in_reply_to"] as? String == "work:signal" && send["parent_seq"] as? Int == 7)
        try f.receive(.composerResult, ["request_id": "unrelated", "ok": true, "committed": true, "hub": "work", "signal_id": "work:reply"])
        try expect(f.written.isEmpty)
        if navigate {
            var query = workspace.query; query.hub = "personal"; query.filter = .unread
            workspace.changeQuery(query)
            try f.activity(f.action(.queryDirectory), rows: [])
        }
        try f.receive(.composerResult, ["request_id": send["request_id"]!, "ok": true, "committed": true, "hub": "work", "signal_id": "work:reply"])
        let ack = try f.action(.ackSignals)
        let id = try (ack["request_id"] as? String).unwrap("Missing reply ACK ID")
        try expect(ack["expected_row_generation"] as? String == "generation-7" && workspace.pendingActivityMutations == [id: .init(origin: origin, removing: nil, marking: .init(item), acknowledgingReply: true)])
        try expect(workspace.lastSent?.scopedID == (navigate ? nil : "work:reply"))
        try f.receive(.error, ["request_id": id, "source_op": "ack_signals", "error": "The replied-to row changed."])
        if navigate {
            try expect(workspace.error == nil && workspace.scopedUnreadCount == 1 && workspace.activity != nil)
        } else {
            try expect(workspace.error?.hasSuffix("The replied-to row changed.") == true && workspace.queryPending && !workspace.hasActivitySnapshot)
            _ = try f.action(.queryDirectory)
        }
        try expect(workspace.pendingActivityMutations.isEmpty && f.written.isEmpty)
    }
}

@MainActor
private func rowMarkReadBlockedByRemove() throws {
    let f = StoreFixture(), store = f.app.workspace
    try f.snapshot()
    store.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [storeRow()])
    let item = try store.activityRows.first.unwrap("No unread row")
    store.selectActivity(.init(item))
    try expect(store.canMarkRead(item)) // This is the Reader button's enabled predicate.
    store.removeMessage(item)
    f.app.resolveConfirmation(try f.app.confirmation.unwrap("Missing Remove confirmation").id, accepted: true)
    let remove = try f.action(.clearActivityHistory)
    try expect(store.isRemoving(item) && !store.canMarkRead(item))
    store.markRead(item)
    try expect(f.written.isEmpty)
    try f.receive(.error, ["request_id": remove["request_id"]!, "source_op": "clear_activity_history", "error": "Remove refused."])
    try f.activity(f.action(.queryDirectory), rows: [storeRow()])
    try expect(!store.isRemoving(item) && store.canMarkRead(item))
    store.markRead(item)
    _ = try f.action(.ackSignals)
}

@MainActor
private func replyAcknowledgementWaitsForBulk() throws {
    let accounts = [["hub": "work", "user": "alice", "principal_id": "alice"]]
    let proof: [String: Any] = ["version": 1, "mark_read_snapshot": "mark", "clear_history_snapshot": "clear",
                                "mark_read_accounts": accounts, "clear_history_accounts": accounts, "mark_read_count": 1]
    for (bulk, op) in [(OutboundRequest.ActivityBulkAction.markRead, OutboundOp.markActivityRead),
                       (.clearHistory, .clearActivityHistoryProtected)] {
        let f = StoreFixture(), store = f.app.workspace
        try f.snapshot()
        store.open(mode: .activity)
        try f.activity(f.action(.openDirectory), rows: [storeRow()], fields: ["activity_total": 1, "activity_bulk": proof])
        let item = try store.activityRows.first.unwrap("No unread row")
        store.selectActivity(.init(item))
        store.reply(to: item)
        store.editComposer("Reply")
        store.sendComposer()
        let send = try f.action(.sendSignal)
        store.confirmBulk(try store.bulkReview(bulk).unwrap("No protected action"))
        f.app.resolveConfirmation(try f.app.confirmation.unwrap("No bulk confirmation").id, accepted: true)
        let pending = try f.action(op)
        let committed: [String: Any] = ["request_id": send["request_id"]!, "ok": true, "committed": true,
                                        "hub": "work", "signal_id": "work:reply"]
        try f.receive(.composerResult, committed)
        try expect(store.composerStatus == .accepted && store.bulkPending && f.written.isEmpty)
        if bulk == .clearHistory {
            store.close()
            _ = try f.action(.closeDirectory)
            try expect(store.bulkPending && f.written.isEmpty)
        }
        try f.receive(.state, ["request_id": pending["request_id"]!, "source_op": op.rawValue, "committed": true])
        let ack = try f.action(.ackSignals)
        try expect(!store.bulkPending && store.markReadPending(item) && ack["expected_row_generation"] as? String == "generation-7")
        let activityRefresh = try bulk == .markRead ? f.action(.queryDirectory) : nil
        try f.receive(.composerResult, committed)
        try expect(f.written.isEmpty, "Duplicate receipt must not issue a second ACK")
        try f.receive(.error, ["request_id": ack["request_id"]!, "source_op": "ack_signals", "ok": false,
                               "error_code": "STALE_GENERATION", "error": "The parent is no longer unread."])
        if let activityRefresh {
            try expect(store.queryPending && f.app.isPending(try (activityRefresh["request_id"] as? String).unwrap("No refresh ID")))
            try f.activity(activityRefresh, rows: [])
        }
        try expect(store.pendingActivityMutations.isEmpty && store.error == nil && f.written.isEmpty)
    }
}

@MainActor
private func settingsStore() throws {
    let f = StoreFixture(), settings = f.app.settings
    let hubs = [storeHub(), storeHub("personal", ["enabled": false]), storeHub("cloud")]
    try f.snapshot(hubs: hubs)
    settings.open(tab: .hubs, hub: "work")
    let old = try f.action(.openSettings)
    settings.selectChannelHub("cloud")
    let active = try f.action(.openSettings)
    try f.receive(.settings, ["source_op": "open_settings", "request_id": old["request_id"]!, "hub": "work", "settings": storeSettings()])
    try expect(settings.payload == nil)
    try f.receive(.settings, ["source_op": "open_settings", "request_id": active["request_id"]!, "hub": "cloud", "settings": storeSettings(hub: "cloud", hubs: hubs)])
    try expect(settings.subscription == .observing(hub: "cloud"))
    let work = try settings.hubs.first.unwrap("No profile")
    try expect(settings.canDisableOrRemove(work))
    try f.receive(.settings, ["settings": storeSettings(hub: "cloud", hubs: [storeHub(), hubs[1]])])
    let last = try settings.hubs.first.unwrap("No last profile")
    settings.setHubEnabled(last, enabled: false)
    settings.removeHub(last)
    try expect(!settings.canDisableOrRemove(last) && f.written.isEmpty && f.app.confirmation == nil)
    try f.receive(.state, ["host_name": ["effective": "Managed", "os_default": "Desktop", "environment": "Managed"]])
    settings.editHostName("Draft name")
    settings.applyHostName()
    try expect(f.written.isEmpty)
    try f.receive(.state, ["host_name": ["effective": "Desktop", "os_default": "Desktop"]])
    settings.applyHostName()
    let save = try f.action(.setHostName)
    settings.editHostName("Newer draft")
    try f.receive(.state, ["request_id": save["request_id"]!, "source_op": "set_host_name", "committed": true,
                           "host_name": ["effective": "Draft name", "configured": "Draft name", "os_default": "Desktop"]])
    try expect(f.app.drafts[.settingsHostName]?.text.wrappedValue == "Newer draft" && settings.hostName?.configured == "Draft name")
    settings.editHostPort(" 4311 \n")
    settings.applyHostPort()
    let port = try f.action(.setHostHub)
    let failedHost: [String: Any] = ["enabled": true, "running": false, "port": 4311, "endpoint_url": "", "token": "", "invite_command": ""]
    try f.receive(.settings, ["request_id": port["request_id"]!, "source_op": "set_host_hub", "ok": false,
                              "error": "Port in use", "settings": storeSettings(hub: "cloud", host: failedHost)])
    try expect(settings.liveHost?.port == 4310 && settings.liveHost?.running == true && settings.tabDiagnostic(in: .hubs, operation: .setHostHub)?.message == "Port in use")
}

@MainActor
private func sharingChoices() throws {
    let f = StoreFixture(), settings = f.app.settings
    var host: [String: Any] = ["enabled": true, "running": true, "port": 4310, "endpoint_url": "https://work.example.com",
                                "token": "", "invite_command": "", "trust": "untrusted", "auth_mode": "none"]
    try f.receive(.settings, ["settings": storeSettings(host: host)])
    settings.editHostPort("4311")
    let draft = try f.app.drafts[.settingsHostPort].unwrap("No port draft")
    for (field, value) in [("trust", "trusted"), ("auth_mode", "token"), ("trust", "untrusted"), ("auth_mode", "none")] {
        let before = try settings.liveHost.unwrap("Missing sharing summary")
        if field == "trust" { settings.setHostTrust(HubTrust(projected: value), from: before) }
        else { settings.setHostAccess(try HostHubSummary.Access(rawValue: value).unwrap("Unknown access"), from: before) }
        let patch = try f.action(.setHostHub)
        var keys: Set<String> = ["op", "request_id", field]
        if field == "trust" { keys.insert("target"); try expect(patch["target"] as? String == "trust") }
        try expect(Set(patch.keys) == keys && patch[field] as? String == value && settings.liveHost == before)
        host[field] = value
        try f.receive(.settings, ["source_op": "set_host_hub", "request_id": patch["request_id"]!, "ok": true,
                                  "committed": true, "settings": storeSettings(host: host)])
        try expect(settings.liveHost?.port == 4310 && f.app.drafts[.settingsHostPort] == draft && !settings.sharingPending)
        try expect(field == "trust" ? settings.liveHost?.access == before.access : settings.liveHost?.trust == before.trust)
    }
    settings.applyHostPort()
    try expect(f.action(.setHostHub)["port"] as? Int == 4311)
}

@MainActor
private func promptGuardDestination(_ path: String) throws {
    struct Review: Decodable { let ok: Bool; let config: HubInviteConfig }
    let reviews = try JSONDecoder().decode([Review].self, from: Data(contentsOf: URL(fileURLWithPath: path)))
    try expect(reviews.count == 4 && reviews.allSatisfy(\.ok))
    let f = StoreFixture(), settings = f.app.settings
    try f.snapshot(hubs: [storeHub("work", ["trust": "trusted"])])
    let original = try f.app.hub("work").unwrap("Missing trusted profile")
    let urlKey = SettingsStore.HubField(name: "work", key: "url")
    var retiredID: String?
    for (index, review) in reviews.enumerated() {
        let url = try review.config.url.unwrap("Missing Rust preview URL")
        let same = index < 2
        try expect(review.config.same_endpoint == same)
        settings.editHub(urlKey, text: url, original: original.url)
        let target = SettingsStore.HubNameTarget(url, original: original, auth: .oidc, comparisonURL: original.url)
        settings.previewHubName(for: target)
        let request = try f.action(.pasteHubInvite)
        let id = try (request["request_id"] as? String).unwrap("Missing URL preview request ID")
        try expect(request["invite"] as? String == url && request["comparison_url"] as? String == original.url &&
                   request["original_name"] as? String == "work" && request["parse_only"] as? Bool == true)
        if let retiredID {
            settings.applyInvite(reviews[0].config, request: retiredID)
            try expect(settings.hubNameProposal(for: target) == nil)
        }
        try expect(settings.promptGuard(original: original, url: url) == .untrusted)
        // Use the real typed HTTP config at the store seam, with this visit's ID.
        settings.applyInvite(review.config, request: id)
        try expect(settings.hubNameProposal(for: target)?.sameEndpoint == same)
        try expect(settings.promptGuard(original: original, url: url) == (same ? .trusted : .untrusted))
        try expect(settings.saveHub(original: original, name: "work", url: url, auth: .oidc))
        let save = try f.action(.setupSaveHub)
        try expect(save["url"] as? String == url && save["trust"] == nil && save["trust_url"] == nil)
        try expect(save["expected_url"] as? String == original.url && save["expected_profile_generation"] as? String == "profile-work")
        try f.receive(.settings, ["request_id": save["request_id"]!, "source_op": "setup_save_hub", "committed": true])
        retiredID = id
    }
    let firstURL = try reviews[0].config.url.unwrap("Missing original reviewed spelling")
    settings.editHub(urlKey, text: firstURL, original: original.url)
    settings.editHub(.init(name: "work", key: "trust"), text: "trusted", original: "untrusted")
    try expect(settings.promptGuard(original: original, url: firstURL) == .trusted)
    let changed = try reviews[2].config.url.unwrap("Missing changed spelling")
    settings.editHub(urlKey, text: changed, original: original.url)
    try expect(settings.promptGuard(original: original, url: changed) == .untrusted)
}

@MainActor
private func upgradePromptGuard() throws {
    let f = StoreFixture(), settings = f.app.settings
    try f.snapshot(hubs: [storeHub("work", ["trust": "untrusted"])])
    let original = try f.app.hub("work").unwrap("Missing protected profile")
    let url = original.formProfile.url
    try expect(settings.promptGuard(original: original, url: url).title == "Warn Agents (Default)")
    settings.editHub(.init(name: original.name, key: "trust"), text: "trusted", original: "untrusted")
    try expect(settings.promptGuard(original: original, url: url).title == "Trust All")
    try expect(settings.saveHub(original: original, name: original.name, url: url, auth: .oidc))
    let save = try f.action(.setupSaveHub)
    try expect(save["url"] == nil && save["trust"] as? String == "trusted" && save["trust_url"] as? String == url)
}

@MainActor
private func addHubWithOptionalName() throws {
    let f = StoreFixture(), settings = f.app.settings
    let oldTarget = SettingsStore.HubNameTarget("https://old.example.com"), url = "https://hub.example.com:443"
    let target = SettingsStore.HubNameTarget(url)
    try expect(!settings.saveHub(original: nil, name: "", url: url, auth: .auto) && f.written.isEmpty)
    settings.previewHubName(for: oldTarget)
    let old = try f.action(.pasteHubInvite)
    settings.previewHubName(for: target)
    let active = try f.action(.pasteHubInvite)
    try expect(active["invite"] as? String == url && active["parse_only"] as? Bool == true && active["original_name"] == nil)
    try f.receive(.hubInvite, ["request_id": old["request_id"]!, "source_op": "paste_hub_invite", "config": ["resolved_name": "old"]])
    try expect(settings.hubNameProposal(for: target) == nil)
    try expect(!settings.saveHub(original: nil, name: "", url: url, auth: .auto,
                                 reviewedName: .init(wrappedValue: "old")) && f.written.isEmpty)
    try f.receive(.hubInvite, ["request_id": active["request_id"]!, "source_op": "paste_hub_invite", "config": ["resolved_name": "hub", "auth_mode": "none"]])
    let proposal = try settings.hubNameProposal(for: target).unwrap("No proposal for current URL")
    try expect(proposal.name.wrappedValue == "hub" && settings.hubNameProposal(for: oldTarget) == nil && settings.invite == nil)
    try expect(!settings.saveHub(original: nil, name: "", url: oldTarget.url, auth: .auto, reviewedName: proposal.name))
    try expect(!settings.saveHub(original: nil, name: "", url: "https://user@hub.example.com", auth: .auto, reviewedName: proposal.name))
    try expect(settings.saveHub(original: nil, name: "  ", url: url, auth: .auto, reviewedName: proposal.name))
    let save = try f.action(.setupSaveHub)
    try expect(save["name"] == nil && save["name_explicit"] as? Bool == false && save["url"] as? String == url && save["reset_name"] == nil &&
               save["expected_name"] as? String == "hub")
    try f.receive(.settings, ["request_id": save["request_id"]!, "source_op": "setup_save_hub", "committed": true])
    settings.clearHubNamePreview()
    settings.editHub(.init(name: "", key: "url"), text: url, original: "")
    settings.editHub(.init(name: "", key: "trust"), text: "trusted", original: "untrusted")
    try expect(!settings.saveHub(original: nil, name: "Chosen", url: url, auth: .auto))
    let named = try f.action(.pasteHubInvite)
    try expect(named["invite"] as? String == url && named["parse_only"] as? Bool == true && named["resolve_auth"] as? Bool == true && f.written.isEmpty)
    try f.receive(.hubInvite, ["request_id": named["request_id"]!, "config": ["resolved_name": "hub", "auth_mode": "none"]])
    try expect(settings.saveHub(original: nil, name: "Chosen", url: url, auth: .auto))
    let explicit = try f.action(.setupSaveHub)
    try expect(explicit["name"] as? String == "Chosen" && explicit["name_explicit"] as? Bool == true && explicit["expected_name"] == nil)
    try expect(explicit["trust"] as? String == "trusted" && explicit["trust_url"] as? String == url)
    try f.receive(.settings, ["request_id": explicit["request_id"]!, "source_op": "setup_save_hub", "committed": true])
    try f.snapshot()
    let original = try settings.hubs.first.unwrap("No Hub to edit")
    try expect(!settings.saveHub(original: original, name: "", url: url, auth: .auto, reviewedName: proposal.name))
    try expect(f.written.isEmpty)
}

@MainActor
private func hubDiscoveryNameChange() throws {
    let f = StoreFixture(), settings = f.app.settings
    let target = SettingsStore.HubNameTarget("https://hub.example.com")
    let field = SettingsStore.HubField(name: "", key: "url")
    settings.editHub(field, text: target.url, original: "")
    settings.previewHubName(for: target)
    let preview = try f.action(.pasteHubInvite)
    try f.receive(.hubInvite, ["request_id": preview["request_id"]!, "source_op": "paste_hub_invite", "config": ["resolved_name": "hub", "auth_mode": "oidc"]])
    settings.setManualAutoListen(true, for: target)
    let initial = try settings.hubNameProposal(for: target).unwrap("No initial proposal")
    let choice = SettingsStore.PromptGuardChoice(trust: .trusted, url: target.url)
    try expect(!settings.saveHub(original: nil, name: "New", url: "https://other.example.com", auth: .auto, promptGuard: choice))
    func save(_ reviewed: OpaqueString?) -> Bool {
        settings.saveHub(original: nil, name: "", url: target.url, auth: .auto, reviewedName: reviewed, promptGuard: choice)
    }
    try expect(save(initial.name) && settings.hubSavePending)
    let first = try f.action(.setupSaveHub)
    let refusal: [String: Any] = ["source_op": "setup_save_hub", "ok": false, "committed": false,
        "error": "The default Hub name changed. Review it before saving.", "config": ["resolved_name": "discovered"]]
    try f.receive(.settings, refusal.merging(["request_id": "unrelated"]) { _, new in new })
    try expect(settings.hubNameProposal(for: target) == initial)
    try f.receive(.settings, refusal.merging(["request_id": first["request_id"]!]) { _, new in new })
    let revised = try settings.hubNameProposal(for: target).unwrap("No updated name from discovery")
    try expect(revised.revised && revised.name.wrappedValue == "discovered" && !settings.hubSavePending &&
               settings.tabDiagnostic(in: .apps, operation: .setupSaveHub)?.message == refusal["error"] as? String)
    try expect(f.app.drafts[.settingsHubField(field)]?.dirty == true && !save(initial.name) && !save(nil) && f.written.isEmpty)
    try expect(save(revised.name))
    let second = try f.action(.setupSaveHub)
    try expect(second["expected_name"] as? String == "discovered" && second["name"] == nil)
    try expect(first["auto_listen"] as? Bool == true && second["auto_listen"] as? Bool == true)
    for action in [first, second] {
        try expect(action["expected_auth_mode"] as? String == "oidc")
        try expect(action["trust"] as? String == "trusted" && action["trust_url"] as? String == target.url)
    }
    try f.receive(.settings, ["request_id": second["request_id"]!, "source_op": "setup_save_hub", "ok": true, "committed": true])
    try expect(f.app.drafts[.settingsHubField(field)] == nil && f.written.isEmpty)
}

@MainActor
private func editHubNameReset() throws {
    let f = StoreFixture(), settings = f.app.settings
    let saved = "https://studio.example.com"
    try f.snapshot(hubs: [storeHub("work", ["saved_url": saved, "trust": "trusted"]), storeHub("local", ["is_builtin": true, "url": "local://"])])
    let original = try f.app.hub("work").unwrap("Missing remote Hub")
    let local = try f.app.hub("local").unwrap("Missing built-in Hub")
    let target = SettingsStore.HubNameTarget(saved, original: original, auth: .oidc)
    let field = SettingsStore.HubField(name: original.name, key: "name")
    settings.editHub(field, text: "", original: original.name)
    func reset(_ reviewed: OpaqueString?) -> Bool {
        settings.saveHub(original: original, name: "  ", url: saved, auth: .oidc, reviewedName: reviewed,
                         promptGuard: .init(trust: .untrusted, url: saved))
    }
    try expect(!reset(nil) && f.written.isEmpty)
    settings.previewHubName(for: target)
    let preview = try f.action(.pasteHubInvite)
    try expect(preview["original_name"] as? String == "work" && preview["invite"] as? String == saved && preview["parse_only"] as? Bool == true)
    try expect(!reset(.init(wrappedValue: "studio")))
    try f.receive(.hubInvite, ["request_id": preview["request_id"]!, "config": ["resolved_name": "studio"]])
    let first = try settings.hubNameProposal(for: target).unwrap("Missing Edit preview")
    try expect(settings.hubNameProposal(for: .init(saved)) == nil && !reset(nil) && !reset(.init(wrappedValue: "wrong")))
    try expect(!settings.saveHub(original: nil, name: "", url: saved, auth: .auto, reviewedName: first.name))
    for name in ["", "renamed"] {
        try expect(!settings.saveHub(original: local, name: name, url: local.url, auth: .none, reviewedName: first.name))
    }
    try expect(f.written.isEmpty && reset(first.name))
    let save = try f.action(.setupSaveHub)
    try expect(save["edit"] as? Bool == true && save["original_name"] as? String == "work" && save["expected_url"] as? String == saved)
    try expect(save["expected_profile_generation"] as? String == "profile-work" && save["url"] == nil && save["set_default"] == nil)
    try expect(save["reset_name"] as? Bool == true && save["name_explicit"] as? Bool == false && save["expected_name"] as? String == "studio")
    try f.receive(.settings, ["source_op": "setup_save_hub", "request_id": save["request_id"]!, "ok": false, "committed": false,
                              "target": ["original_name": "work", "hub": "work"], "config": ["resolved_name": "studio-2"]])
    let revised = try settings.hubNameProposal(for: target).unwrap("Missing revised Edit name")
    try expect(revised.revised && revised.name.wrappedValue == "studio-2" && !reset(first.name) && f.written.isEmpty)
    try expect(f.app.drafts[.settingsHubField(field)]?.dirty == true && reset(revised.name))
    let confirmed = try f.action(.setupSaveHub)
    try expect(confirmed["reset_name"] as? Bool == true && confirmed["expected_name"] as? String == "studio-2")
    try expect(original.formProfile.trust == .trusted)
    for patch in [save, confirmed] {
        try expect(patch["trust"] as? String == "untrusted" && patch["trust_url"] as? String == saved &&
                   patch["original_name"] as? String == "work" && patch["expected_profile_generation"] as? String == "profile-work" &&
                   patch["expected_url"] as? String == saved && patch["set_default"] == nil)
    }
    try f.receive(.settings, ["source_op": "setup_save_hub", "request_id": confirmed["request_id"]!, "committed": true])
    try expect(f.app.drafts[.settingsHubField(field)] == nil && f.written.isEmpty)
    try expect(settings.saveHub(original: local, name: local.name, url: local.url, auth: .none, user: ""))
    let localEdit = try f.action(.setupSaveHub)
    try expect(localEdit["user"] is NSNull && localEdit["reset_name"] == nil && localEdit["expected_name"] == nil)
}

@MainActor
private func joinDefaultChoice() throws {
    let local = storeHub("local", ["is_builtin": true, "is_default": true])
    let remote = storeHub()
    let cases: [(hub: [String: Any], preference: Bool?, enabled: Bool, initial: Bool, override: Bool?)] = [
        (local, true, true, true, nil), (local, nil, true, true, false), (local, false, true, false, nil),
        (remote, true, true, false, nil), (remote, true, true, false, true), (local, true, false, false, true),
        (storeHub("work", ["enabled": false]), true, true, true, nil)
    ]
    for item in cases {
        let f = StoreFixture(), settings = f.app.settings
        try f.snapshot(hubs: [item.hub])
        let url = "https://studio.example.com"
        settings.reviewInvite(url)
        let preview = try f.action(.pasteHubInvite)
        var config: [String: Any] = ["url": url, "endpoint": url, "resolved_name": "studio", "review": ["revision": "rev",
            "rejoin": false, "enabled": item.enabled, "has_saved_token": false, "has_invite_token": false]]
        config["auth_mode"] = "none"
        config["set_default"] = item.preference
        config["trust"] = "trusted"
        try f.receive(.hubInvite, ["request_id": preview["request_id"]!, "config": config])
        try expect(settings.joinDefault == item.initial && settings.joinTrust == .untrusted)
        settings.joinTrust = .trusted
        if let choice = item.override { settings.joinDefault = choice }
        let expected = item.enabled && (item.override ?? item.initial)
        let review = try settings.invite.unwrap("Missing invite")
        try expect(settings.joinDefault == expected && settings.joinInvite(review))
        let first = try f.action(.setupSaveHub)
        try expect(first["set_default"] as? Bool == expected && first["expected_name"] as? String == "studio")
        settings.joinDefault = !expected
        settings.joinTrust = .untrusted
        try f.snapshot(hubs: [expected ? remote : local])
        try f.receive(.settings, ["request_id": first["request_id"]!, "source_op": "setup_save_hub", "ok": false,
                                  "committed": false, "config": ["resolved_name": "studio-2"]])
        let updated = try settings.invite.unwrap("Missing revised invite")
        try expect(settings.joinDefault == expected && !settings.joinInvite(review) && f.written.isEmpty)
        try expect(settings.joinInvite(updated))
        let confirmed = try f.action(.setupSaveHub)
        try expect(confirmed["set_default"] as? Bool == expected && confirmed["expected_name"] as? String == "studio-2")
        try expect((confirmed["reviewed_invite"] as? [String: Any])?["revision"] as? String == "rev")
        for patch in [first, confirmed] {
            try expect(patch["trust"] as? String == "trusted" && patch["trust_url"] as? String == url &&
                       (patch["reviewed_invite"] as? [String: Any])?["trust"] == nil)
        }
    }
}

@MainActor
private func inviteStore() throws {
    let f = StoreFixture(), settings = f.app.settings
    try f.snapshot()
    settings.reviewInvite("{\"url\":\"https://work.example.com\",\"token\":\"invite-secret\"}")
    let preview = try f.action(.pasteHubInvite)
    try expect(preview["parse_only"] as? Bool == true)
    let invite: [String: Any] = ["url": "https://work.example.com", "endpoint": "https://work.example.com", "name": "work",
                                 "auth_mode": "token", "token": "ignored-secret", "review": ["revision": "generation", "rejoin": false, "enabled": true,
                                                                       "has_saved_token": false, "has_invite_token": true]]
    try f.receive(.hubInvite, ["request_id": "unsolicited", "config": invite])
    try expect(settings.invite == nil)
    try f.receive(.hubInvite, ["request_id": preview["request_id"]!, "config": invite])
    let reviewed = try settings.invite.unwrap("No invite review")
    try expect(reviewed.canJoin && reviewed.usesInviteToken && !reviewed.showsTokenField && f.written.isEmpty)
    settings.editInviteToken("replacement", for: reviewed)
    try expect(settings.joinInvite(reviewed))
    let join = try f.action(.setupSaveHub)
    try expect(join["trust"] == nil && join["trust_url"] == nil && settings.joinTrust == .untrusted)
    let intent = try (join["reviewed_invite"] as? [String: Any]).unwrap("Missing reviewed invite")
    try expect((intent["changes"] as? [String: String])?.isEmpty == true && intent["token_url"] == nil)
    try expect(join["expected_name"] as? String == "work" && join["set_default"] as? Bool == false &&
               (join["reviewed_invite"] as? [String: Any])?["revision"] as? String == "generation")
    try f.receive(.settings, ["request_id": join["request_id"]!, "source_op": "setup_save_hub", "ok": false,
                              "committed": false, "config": ["resolved_name": "discovered"]])
    let updated = try settings.invite.unwrap("No revised Join review")
    try expect(updated.name?.wrappedValue == "discovered" && !settings.joinInvite(reviewed) && f.written.isEmpty)
    settings.joinInvite(updated, editedURL: "https://personal.example.com")
    let replacement = try f.action(.pasteHubInvite)
    try expect(replacement["parse_only"] as? Bool == true && (replacement["invite"] as? String)?.contains("secret") == false)
    settings.joinInvite(reviewed)
    try expect(f.written.isEmpty, "Old review was usable after URL changed")
}

@MainActor
private func redactedInviteToken() throws {
    let f = StoreFixture(), store = f.app.settings
    let url = "https://hub.example.com", next = url + "/other"
    func receive(_ request: [String: Any], _ url: String, revision: String = "original", saved: Bool = false, pinned: Bool = false) throws {
        try f.receive(.hubInvite, ["request_id": request["request_id"]!, "config": ["url": url, "endpoint": url,
            "auth_mode": "token", "name": "team", "review": ["revision": revision, "rejoin": saved, "enabled": true,
            "auth_mode_pinned": pinned, "has_saved_token": saved, "has_invite_token": revision != "original"]]])
    }
    store.reviewInvite("{\"url\":\"\(url)\",\"auth_mode\":\"token\"}")
    try receive(f.action(.pasteHubInvite), url, pinned: true)
    let empty = try store.invite.unwrap("Missing redacted review")
    try expect(empty.showsTokenField && empty.token.isEmpty && !store.canSubmitInvite && !store.joinInvite(empty) && f.written.isEmpty)
    store.editInviteToken("first-token", for: empty)
    let first = try store.invite.unwrap("Missing draft")
    store.reviewInviteToken(first)
    let stale = try f.action(.pasteHubInvite)
    let pending = try store.invite.unwrap("Missing in-flight review")
    try expect(!store.joinInvite(pending, editedURL: next))
    let comparison = try f.action(.pasteHubInvite)
    try expect(comparison["invite"] as? String == next && comparison["comparison_url"] as? String == url &&
               comparison["token_url"] == nil && comparison["changes"] == nil && f.written.isEmpty)
    try f.receive(.hubInvite, ["request_id": comparison["request_id"]!, "config": ["resolved_name": "team", "same_endpoint": false]])
    try expect(!store.joinInvite(pending, editedURL: next))
    let changed = try f.action(.pasteHubInvite)
    try expect(changed["invite"] as? String == next && changed["token_url"] == nil && (changed["changes"] as? [String: String])?.isEmpty == true)
    try receive(changed, next)
    try receive(stale, url, revision: "stale")
    store.editInviteToken("stale-edit", for: first)
    try expect(store.invite?.token == "" && !store.canSubmitInvite)
    let current = try store.invite.unwrap("Missing new endpoint")
    store.setJoinAutoListen(false)
    store.editInviteToken("new-token", for: current)
    let draft = try store.invite.unwrap("Missing edited draft")
    store.reviewInviteToken(draft)
    let check = try f.action(.pasteHubInvite)
    try expect(check["parse_only"] as? Bool == true && check["revision"] as? String == "original" && check["resolve_auth"] == nil)
    try expect(!store.canSubmitInvite && !store.joinInvite(draft) && f.written.isEmpty)
    try receive(check, next, revision: "edited")
    let ready = try store.invite.unwrap("Missing token review")
    try expect(ready.showsTokenField && store.canSubmitInvite && store.joinInvite(ready))
    let action = try f.action(.setupSaveHub)
    let intent = try (action["reviewed_invite"] as? [String: Any]).unwrap("Missing reviewed token")
    try expect(intent["revision"] as? String == "edited" && action["auto_listen"] as? Bool == false)
    for fields in [check, intent] {
        try expect(fields["token_url"] as? String == next && (fields["changes"] as? [String: String]) == ["token": "new-token"])
    }
    try f.receive(.settings, ["request_id": action["request_id"]!, "source_op": "setup_save_hub", "committed": true])
    try expect(store.invite == nil)
    try f.snapshot(hubs: [storeHub("team", ["url": next, "auto_listen": false, "auth_mode": "token", "has_saved_token": true])])
    for pinned in [true, false] {
        store.reviewInvite(next)
        try receive(f.action(.pasteHubInvite), next, saved: true, pinned: pinned)
        let rejoin = try store.invite.unwrap("Missing rejoin")
        try expect(rejoin.canKeepToken && rejoin.token.isEmpty && store.canSubmitInvite && store.joinInvite(rejoin))
        let keep = try f.action(.setupSaveHub)
        let saved = try (keep["reviewed_invite"] as? [String: Any]).unwrap("Missing rejoin intent")
        try expect(saved["token_url"] == nil && (saved["changes"] as? [String: String])?.isEmpty == true)
        try expect(keep["auto_listen"] as? Bool == false)
        try expect(pinned ? keep["expected_auth_mode"] == nil : keep["expected_auth_mode"] as? String == "token")
        try f.receive(.settings, ["request_id": keep["request_id"]!, "source_op": "setup_save_hub", "committed": true])
    }
}

@MainActor
private func reviewedInviteAccess() throws {
    let url = "https://work.example.com"
    func check(_ mode: HubFormAuthMode, rejoin: Bool, pinned: Bool?, enabled: Bool, autoListen: Bool) throws {
        let f = StoreFixture(), settings = f.app.settings
        try f.snapshot(hubs: rejoin ? [storeHub("work", ["auth_mode": mode.rawValue, "auto_listen": false, "enabled": enabled])] : [])
        var authority: [String: Any] = ["revision": "review", "rejoin": rejoin, "enabled": enabled,
                                        "has_saved_token": false, "has_invite_token": false]
        authority["auth_mode_pinned"] = pinned
        let auth = pinned == true && !rejoin ? ",\"authMode\":\"\(mode.rawValue)\"" : ""
        settings.reviewInvite(rejoin ? url : "{\"url\":\"\(url)\",\"enabled\":\(enabled)\(auth)}")
        let request = try f.action(.pasteHubInvite)
        try f.receive(.hubInvite, ["request_id": request["request_id"]!, "config": [
            "auth_mode": mode.rawValue, "url": url, "endpoint": url, "name": "work", "review": authority
        ]])
        try expect(settings.joinAutoListen == (!rejoin && mode == .none))
        settings.setJoinAutoListen(autoListen)
        let review = try settings.invite.unwrap("Missing invite")
        try expect(settings.joinInvite(review))
        let save = try f.action(.setupSaveHub)
        try expect(save["auto_listen"] as? Bool == autoListen)
        try expect(pinned == true ? save["expected_auth_mode"] == nil : save["expected_auth_mode"] as? String == mode.rawValue)
    }
    for rejoin in [false, true] {
        for pinned in [false, true, nil] {
            for enabled in [false, true] {
                for autoListen in [false, true] {
                    try check(.none, rejoin: rejoin, pinned: pinned, enabled: enabled, autoListen: autoListen)
                    try check(.oidc, rejoin: rejoin, pinned: pinned, enabled: enabled, autoListen: autoListen)
                }
            }
        }
    }
}

@MainActor
private func addHubInputReview() throws {
    let f = StoreFixture(), settings = f.app.settings
    try f.snapshot(hubs: [storeHub("work", ["trust": "trusted"])])
    let owner = settings.openDiagnosticSheet(.hubInvite)
    let url = "https://work.example.com"
    settings.reviewInvite("cito join \(url)")
    try expect(f.written.isEmpty && !settings.inviteReviewPending && settings.sheetDiagnostic(for: owner) != nil)
    let command = "cito setup --hub work --url \(url) --auth token --token fixture-token"
    settings.reviewInvite(command)
    settings.reviewInvite(" \(command) ")
    let first = try f.action(.pasteHubInvite)
    try expect(first["invite"] as? String == command && first["parse_only"] as? Bool == true && settings.inviteReviewPending && f.written.isEmpty)
    let json = "{\"url\":\"\(url)\"}"
    settings.reviewInvite(json)
    let second = try f.action(.pasteHubInvite)
    try expect(second["invite"] as? String == json)
    let config: [String: Any] = ["url": url, "endpoint": url, "name": "work", "trust": "trusted", "review": ["revision": "review",
        "rejoin": true, "enabled": true, "has_saved_token": false, "has_invite_token": false]]
    try f.receive(.hubInvite, ["request_id": first["request_id"]!, "config": config])
    try expect(settings.invite == nil && settings.inviteReviewPending)
    try f.receive(.hubInvite, ["request_id": second["request_id"]!, "config": config])
    let stale = try settings.invite.unwrap("Missing JSON review")
    try expect(stale.isRejoin && settings.joinTrust == .trusted && !settings.inviteReviewPending)
    settings.reviewInvite(url)
    let third = try f.action(.pasteHubInvite)
    try expect(third["invite"] as? String == url && (third["changes"] as? [String: String])?.isEmpty == true && settings.invite == nil)
    try f.receive(.hubInvite, ["request_id": third["request_id"]!, "config": config])
    let current = try settings.invite.unwrap("Missing URL review")
    try expect(!settings.joinInvite(stale) && f.written.isEmpty)
    let field = SettingsStore.HubField(name: "work", key: "token")
    settings.editHub(field, text: "draft-token", original: "")
    settings.reviewInvite("https://personal.example.com")
    try expect(settings.invite == current && !settings.joinInvite(current) && f.written.isEmpty)
    f.app.discard(.settingsHubField(field))
    settings.reviewInvite("https://personal.example.com")
    let closing = try f.action(.pasteHubInvite)
    settings.dismissDiagnosticSheet(owner)
    try f.receive(.hubInvite, ["request_id": closing["request_id"]!, "config": config])
    try expect(settings.invite == nil && !settings.inviteReviewPending && f.written.isEmpty)
}

@MainActor
private func directoryScopeVisibility() throws {
    let f = StoreFixture(), directory = f.app.workspace
    try f.snapshot(hubs: [storeHub(), storeHub("personal")])
    directory.open()
    let own = [storePeer("alice-desktop"), storePeer("alice-laptop", host: "laptop")]
    let other = storePeer("bob", own: false).merging(["user": "bob"]) { _, new in new }
    func apply(_ action: [String: Any], peers: [[String: Any]], count: Int? = nil, status: String = "ok") throws {
        let hub = action["hub"] as? String ?? ""
        let hubs = hub.isEmpty ? ["work", "personal"] : [hub]
        try f.directory(action, fields: ["peers": peers, "matched_count": count ?? peers.count,
            "effective_scope": ["constraint": "resolved", "hubs": hubs, "searched_hubs": hubs],
            "query_outcome": ["status": status], "hub_outcomes": hubs.map { ["hub": $0, "status": status] }])
    }
    try apply(f.action(.openDirectory), peers: own + [other])
    try expect(directory.showsDirectoryScopeFilter)
    var query = directory.query
    query.hub = "work"
    directory.changeQuery(query)
    try apply(f.action(.queryDirectory), peers: own)
    try expect(!directory.showsDirectoryScopeFilter)
    directory.refresh()
    try apply(f.action(.queryDirectory), peers: own, count: 3)
    try expect(directory.showsDirectoryScopeFilter, "Truncation cannot prove a single principal")
    directory.refresh()
    try apply(f.action(.queryDirectory), peers: own, status: "partial")
    try expect(directory.showsDirectoryScopeFilter, "Partial coverage cannot prove a single principal")
    query.scope = .mine
    directory.changeQuery(query)
    try apply(f.action(.queryDirectory), peers: own)
    try expect(directory.showsDirectoryScopeFilter, "All must stay reachable from Mine")
}

@MainActor
private func channelStore() throws {
    let f = StoreFixture(), settings = f.app.settings
    let hub = storeHub("work", ["human_paused": false, "human_listener_id": "inbox", "human_control_revision": 3,
        "this_mac_human": ["state": "attached", "can_attach": false, "can_detach": true,
                           "binding": ["listener_id": "inbox", "generation": 1, "status": "active", "revision": "binding"]]])
    try f.snapshot(hubs: [hub])
    settings.open(hub: "work")
    let request = try f.action(.openSettings)
    let baseField: [String: Any] = ["label": "Destination", "type": "text", "required": false, "placeholder": "", "configured": false]
    let channel: [String: Any] = ["id": "inbox", "display_name": "Inbox", "sf_symbol": "tray", "tint": "blue", "enabled": false,
                                   "configured": true, "status": "ready", "detail": "", "hub_provided": true, "pairing_supported": true,
                                   "can_edit_personal": true, "can_configure_hub": true, "can_clear_hub": true,
                                   "channel_authority": storeAuthority(), "channel_binding_revision": "personal-rev", "service_identity": "service",
                                   "service_config_generation": "config-before",
                                   "fields": [baseField.merging(["key": "destination", "scope": "user"]) { _, new in new },
                                              baseField.merging(["key": "gateway", "scope": "hub"]) { _, new in new }]]
    try f.receive(.settings, ["request_id": request["request_id"]!, "source_op": "open_settings", "hub": "work",
                              "settings": storeSettings(channels: [channel], hubs: [hub])])
    let row = try settings.channels(.personal).first.unwrap("No destination")
    try expect(settings.channels(.service).count == 1)
    settings.actOnChannel(.save, scope: .personal, displayed: row, values: ["destination": "alice", "gateway": "service value"])
    let personal = try f.action(.channelSave)
    try expect(personal["reset_hub"] == nil && personal["enabled"] == nil && personal["values"] as? [String: String] == ["destination": "alice"])
    try f.receive(.error, ["request_id": personal["request_id"]!, "source_op": "channel_save", "hub": "work", "channel_id": "inbox",
                           "error": "Invalid destination.", "receipt_authority": storeAuthority()])
    try expect(settings.channelFailure(row, scope: .personal) == "Could not save destination. Invalid destination.")
    try expect(settings.channelFailure(row, scope: .service) == nil && settings.tabDiagnostic(in: .channels) == nil)
    let key = try settings.channelField(row, scope: .personal, key: "destination").unwrap("Missing visible editor identity")
    let editor = AppStore.Editor.settingsChannelField(key)
    settings.editChannel(key, text: "alice", original: "old value")
    settings.actOnChannel(.save, scope: .personal, displayed: row, values: ["destination": "alice"])
    try expect(settings.channelFailure(row, scope: .personal) == nil)
    let retry = try f.action(.channelSave)
    let app = f.app
    settings.editChannel(key, text: "newer draft", original: "old value")
    try f.receive(.state, ["update": storeUpdate("restart-save")])
    app.resolveConfirmation(try app.confirmation.unwrap("Missing restart review").id, accepted: true)
    let restart = try f.action(.confirmStagedRestart)
    try expect(app.draftEditFenceActive && app.drafts[editor]?.text.wrappedValue == "newer draft")
    let stale = storeSettings(channels: [], hubs: [hub]).merging(["channel_inventory_status": "stale"]) { _, next in next }
    try f.receive(.settings, ["request_id": retry["request_id"]!, "source_op": "channel_save", "hub": "work", "channel_id": "inbox",
                              "ok": true, "committed": true, "receipt_authority": storeAuthority(), "settings": stale])
    try expect(settings.channelInventory?.status == .stale && settings.pendingChannelAction(row, scope: .personal) == .save)
    try expect(settings.channelField(row, scope: .personal, key: "destination") == key && !settings.channelActionsAvailable(row))
    try expect(app.draftEditFenceActive &&
               app.drafts[editor]?.text.wrappedValue == "newer draft" && app.drafts[editor]?.original.wrappedValue == "alice")
    try expect(!app.edit(editor, text: "blocked"))
    app.discard(editor)
    try expect(app.drafts[editor]?.text.wrappedValue == "newer draft")
    try f.receive(.state, ["request_id": restart["request_id"]!, "source_op": "confirm_staged_restart", "ok": true, "committed": true,
                            "update": storeUpdate("restart-save").merging(["restart_status": "confirmed"]) { _, new in new }])
    try f.receive(.state, ["update": storeUpdate("restart-save").merging(["restart_status": "recovered", "progress": "idle"]) { _, new in new }])
    try expect(!app.draftEditFenceActive && app.drafts[editor]?.original.wrappedValue == "alice")
    settings.actOnChannel(.save, scope: .personal, displayed: row, values: ["destination": "not reviewed"])
    try expect(f.written.isEmpty)
    let current = storeSettings(channels: [channel], hubs: [hub])
    try f.receive(.settings, ["settings": current])
    try expect(settings.pendingChannelAction(row, scope: .personal) == .save && !settings.channelActionsAvailable(row))
    try f.receive(.settings, ["request_id": request["request_id"]!, "source_op": "open_settings", "hub": "work", "settings": current])
    try expect(settings.pendingChannelAction(row, scope: .personal) == .save)
    settings.selectChannelHub("work")
    let refresh = try f.action(.openSettings)
    let wrongRow = channel.merging(["channel_authority": storeAuthority("personal")]) { _, new in new }
    try f.receive(.settings, ["request_id": refresh["request_id"]!, "source_op": "open_settings", "hub": "work",
                              "settings": storeSettings(channels: [wrongRow], hubs: [hub])])
    try expect(settings.pendingChannelAction(row, scope: .personal) == .save)
    settings.selectChannelHub("work")
    let currentRefresh = try f.action(.openSettings)
    try f.receive(.settings, ["request_id": currentRefresh["request_id"]!, "source_op": "open_settings", "hub": "work", "settings": current])
    try expect(settings.pendingChannelAction(row, scope: .personal) == nil && settings.channelActionsAvailable(row) && f.written.isEmpty)
    settings.actOnChannel(.remove, scope: .service, displayed: row)
    let clearReview = try app.confirmation.unwrap("Missing Clear Service review")
    try expect(clearReview.defaultAction == .cancel && clearReview.destructive && f.written.isEmpty)
    app.resolveConfirmation(clearReview.id, accepted: true)
    let clear = try f.action(.disconnectHumanChannel)
    try expect(clear["reset_hub"] as? Bool == true && clear["reset_user"] as? Bool == false &&
               clear["expected_service_config_generation"] as? String == "config-before")
    try f.receive(.settings, ["request_id": clear["request_id"]!, "source_op": "disconnect_human_channel", "hub": "work",
                              "channel_id": "inbox", "scope": "hub", "ok": true, "committed": true, "receipt_authority": storeAuthority()])
    try f.receive(.settings, ["settings": current])
    try expect(settings.pendingChannelAction(row, scope: .service) == .remove && !settings.channelActionsAvailable(row))
    settings.selectChannelHub("work")
    let clearReadback = try f.action(.openSettings)
    try f.receive(.settings, ["request_id": clearReadback["request_id"]!, "source_op": "open_settings", "hub": "work",
                              "settings": storeSettings(channels: [], hubs: [hub])])
    try expect(settings.pendingChannelAction(row, scope: .service) == nil && settings.channels(.service).isEmpty && f.written.isEmpty)
    // A new, current service projection may now be edited independently.
    try f.receive(.settings, ["settings": current])
    settings.actOnChannel(.save, scope: .service, displayed: row, values: ["destination": "alice", "gateway": "service value"])
    let service = try f.action(.saveHubService)
    try expect(service["reset_user"] == nil && service["scope"] as? String == "hub" && service["values"] as? [String: String] == ["gateway": "service value"])
    settings.updateInbox(try settings.sharedInbox.unwrap("No shared Inbox"), paused: true)
    try expect(f.action(.humanInboxUpdate)["attach"] == nil)
    settings.setThisMacAttachment(try settings.thisMacAttachment.unwrap("No attachment review"), attach: false)
    f.app.resolveConfirmation(try f.app.confirmation.unwrap("No detach review").id, accepted: true)
    let attach = try f.action(.setHumanDevice)
    try expect(attach["paused"] == nil && attach["attach"] as? Bool == false && attach["expected_binding"] != nil)
    try expect(settings.sharedInbox?.deliverySummary == "Receives messages on this Hub. No external destinations are enabled.")
    let paused = hub.merging(["human_paused": true, "human_control_revision": 4]) { _, next in next }
    try f.snapshot(hubs: [paused])
    try expect(settings.sharedInbox?.paused == true && settings.sharedInbox?.deliverySummary.contains("Delivery is paused") == true)
    settings.selectChannelHub("work")
    let read = try f.action(.openSettings)
    try expect(settings.channelInventory?.status == .stale && settings.channels(.personal) == [row])
    settings.actOnChannel(.save, scope: .personal, displayed: row, values: ["destination": "stale edit"])
    try expect(f.written.isEmpty)
    try f.receive(.error, ["request_id": read["request_id"]!, "source_op": "open_settings", "hub": "work", "ok": false, "error": "Try again."])
    try expect(settings.subscription == .failed(hub: "work", message: "Try again.") && settings.channels(.personal) == [row])
    settings.selectChannelHub("work")
    let retryRead = try f.action(.openSettings)
    let degraded = storeSettings().merging(["channel_inventory_status": "error", "channels": NSNull()]) { _, next in next }
    try f.receive(.settings, ["request_id": retryRead["request_id"]!, "source_op": "open_settings", "hub": "work", "settings": degraded])
    try expect(settings.channelInventory?.status == .error && settings.channels(.personal) == [row])
}

@MainActor
private func settingsAppPresentation() throws {
    let f = StoreFixture(), settings = f.app.settings
    func row(_ id: String, _ status: String, configured: Bool? = nil, reload: Bool = false) -> [String: Any] {
        var fields: [String: Any] = ["id": id, "display_name": id.capitalized, "tier": "stable", "status": status,
                                     "detail": id == "old" ? "Connected" : "", "paths": [], "needs_reload": reload]
        fields["configured"] = configured
        return fields
    }
    func readback(_ rows: [[String: Any]], receipt: [String: Any] = [:]) throws {
        let payload = storeSettings().merging(["apps": rows]) { _, new in new }
        try f.receive(.settings, receipt.merging(["settings": payload]) { _, new in new })
    }
    let initial = [row("old", "ready", configured: true), row("review", "not_configured", configured: false),
                   row("edit", "not_configured", configured: false), row("repair", "repair_needed", configured: false, reload: true),
                   row("inspect", "error")]
    try readback(initial)
    try expect(settings.activeFirstSignalGuideApp == nil)
    try expect(settings.apps.map(settings.appPresentationState) == [.healthy, .unconfigured, .unconfigured, .repairNeeded, .repairNeeded])
    let states = settings.apps.map(settings.appPresentationState)
    try expect(states.map(\.primaryActionTitle) == [nil, "Set Up", "Set Up", "Repair", "Repair"],
               "Healthy rows have no primary action; repair rows must never offer Connect")
    try expect(states.map(\.showsActionsMenu) == [true, false, false, true, true])
    try expect(!settings.tabIsHealthy(.apps), "A repair row must keep the sidebar in attention state")
    try readback([initial[0]])
    try expect(settings.tabIsHealthy(.apps) && settings.firstSignalStep == nil)
    try readback(initial)
    try expect(settings.firstSignalStep == nil && settings.shortcut == .default)
    settings.configureApp(settings.apps[1])
    let apply = try f.action(.setupApply)
    try expect(settings.appPresentationState(settings.apps[1]) == .checking)
    var intermediate = initial
    intermediate[1] = row("review", "checking")
    try readback(intermediate)
    try expect(settings.activeFirstSignalGuideApp == nil && settings.appPresentationState(settings.apps[1]) == .checking)
    var configured = initial
    configured[1] = row("review", "ready", configured: true, reload: true)
    try readback(configured, receipt: ["request_id": apply["request_id"]!, "source_op": "setup_apply", "ok": true, "committed": true])
    try expect(settings.activeFirstSignalGuideApp == "review" && settings.appPresentationState(settings.apps[1]) == .reloadNeeded)
    try expect(settings.firstSignalStep == .listen(app: "Review", hub: "work"))
    settings.dismissFirstSignalGuide()
    configured[2] = row("edit", "ready", configured: true)
    try readback(configured)
    try expect(settings.activeFirstSignalGuideApp == nil && settings.firstSignalStep == nil,
               "The automatic offer is consumed, not per row")
    settings.openFirstSignalGuide(for: "edit")
    try expect(settings.activeFirstSignalGuideApp == "edit" && settings.firstSignalStep == .listen(app: "Edit", hub: "work"))
    try readback(configured.filter { $0["id"] as? String != "edit" })
    try expect(settings.activeFirstSignalGuideApp == nil)
}

@MainActor
private func settingsDisconnectConfirmation() throws {
    let cases: [(response: NSApplication.ModalResponse, canAccept: Bool, expired: Bool, purge: Bool?)] = [
        (.alertFirstButtonReturn, true, false, nil),
        (.alertSecondButtonReturn, true, false, false),
        (.alertThirdButtonReturn, true, false, true),
        (.cancel, true, false, nil),
        (.alertSecondButtonReturn, true, true, nil),
        (.alertThirdButtonReturn, true, true, nil),
        (.alertSecondButtonReturn, false, false, nil),
        (.alertThirdButtonReturn, false, false, nil),
    ]
    for (response, canAccept, expired, purge) in cases {
        let f = StoreFixture(), app = f.app, settings = app.settings
        settings.open(tab: .apps)
        let owner = settings.diagnosticOwner
        // Model the Apps view's request without mounting a window or connecting a daemon.
        let review = ConfirmationRequest(surface: .settings, title: "Disconnect all Agent Apps?", detail: "",
            acceptTitle: "Disconnect Apps", defaultAction: .cancel, destructive: true,
            destructiveAlternative: .init(title: "Disconnect & Delete Data") { settings.disconnectApps(purge: true) },
            isCurrent: {
                settings.isOpen && settings.tab == .apps && settings.diagnosticOwner == owner &&
                    !settings.appActionPending && !app.draftEditFenceActive
            }, complete: { if $0 { settings.disconnectApps(purge: false) } })
        app.enqueue(review)
        let context = "Response \(response.rawValue), canAccept: \(canAccept), expired: \(expired)"
        try expect(app.confirmation?.id == review.id && f.written.isEmpty, context)
        if expired {
            settings.open(tab: .hubs)
            settings.open(tab: .apps) // Same tab, but a different visit owns it now.
        }
        let choice = AppShell.confirmationChoice(for: response, request: review, canAccept: canAccept)
        app.resolveConfirmation(review.id, choice: choice)
        try expect(app.confirmation == nil && app.alert?.title == (expired ? "Review expired" : nil), context)
        if let purge {
            try expect(f.written.count == 1 && settings.disconnectAppsPending, context)
            let action = try f.action(.setupDisconnectAll)
            try expect(action["purge_data"] as? Bool == purge, "\(context): expected purge_data = \(purge)")
        } else {
            try expect(f.written.isEmpty && !settings.disconnectAppsPending, "\(context): must not dispatch")
        }
    }
}

@MainActor
private func settingsDiagnosticOwnership() throws {
    let f = StoreFixture(), settings = f.app.settings
    settings.open(tab: .hubs)
    let tab = settings.diagnosticOwner
    settings.reportDiagnostic("Tab status", operation: .setHostName, owner: tab, kind: .status)
    try expect(settings.tabDiagnostic(in: .hubs, operation: .setHostName)?.kind == .status)
    settings.setLaunchAtLogin(true)
    let tabRequest = try f.action(.setLaunchAtLogin)
    let sheet = settings.openDiagnosticSheet(.hubInvite)
    settings.reviewInvite("not an invite")
    try expect(settings.sheetDiagnostic(for: sheet, operation: .pasteHubInvite)?.kind == .error)
    try expect(settings.tabDiagnostic(in: .hubs) == nil && settings.sheetDiagnostic(for: tab) == nil)
    try f.receive(.error, ["request_id": tabRequest["request_id"]!, "source_op": "set_launch_at_login", "error": "Late tab failure"])
    try expect(settings.sheetDiagnostic(for: sheet, operation: .setLaunchAtLogin) == nil)
    settings.setLaunchAtLogin(false)
    let sheetRequest = try f.action(.setLaunchAtLogin)
    settings.dismissDiagnosticSheet(sheet)
    try expect(settings.sheetDiagnostic(for: sheet) == nil && settings.tabDiagnostic(in: .hubs) == nil)
    let reopened = settings.openDiagnosticSheet(.hubInvite)
    try f.receive(.error, ["request_id": sheetRequest["request_id"]!, "source_op": "set_launch_at_login", "error": "Late sheet failure"])
    settings.dismissDiagnosticSheet(sheet) // A late onDismiss from the previous presentation.
    try expect(settings.diagnosticOwner == reopened && settings.sheetDiagnostic(for: reopened) == nil)
    settings.reviewInvite("not an invite")
    settings.open(tab: .channels)
    try expect(settings.sheetDiagnostic(for: reopened) == nil && settings.tabDiagnostic(in: .channels) == nil)

    for leave in [false, true] {
        settings.open(tab: .hubs)
        let owner = settings.openDiagnosticSheet(.hubEditor)
        settings.setLaunchAtLogin(true)
        let request = try f.action(.setLaunchAtLogin)
        settings.dismissDiagnosticSheet(owner)
        if leave { settings.open(tab: .apps); settings.open(tab: .hubs) }
        try f.receive(.error, ["request_id": request["request_id"]!, "source_op": "set_launch_at_login", "error": "Could not set login preference"])
        try expect(settings.tabDiagnostic(in: .hubs)?.message == (leave ? nil : "Could not set login preference"))
        if !leave {
            settings.close()
            _ = try f.action(.closeSettings)
            settings.open(tab: .hubs)
            try expect(settings.tabDiagnostic(in: .hubs) == nil)
        }
    }
    let owner = settings.openDiagnosticSheet(.hubEditor)
    settings.setLaunchAtLogin(true)
    let request = try f.action(.setLaunchAtLogin)
    settings.dismissDiagnosticSheet(owner)
    settings.close()
    settings.open(tab: .hubs)
    try f.receive(.error, ["request_id": request["request_id"]!, "source_op": "set_launch_at_login", "error": "Late closed visit"])
    try expect(settings.tabDiagnostic(in: .hubs) == nil)
}

@MainActor
private func settingsChannelPresentation() throws {
    let f = StoreFixture(), settings = f.app.settings
    let hubs = [storeHub(), storeHub("personal")]
    try f.snapshot(hubs: hubs)
    let base: [String: Any] = ["id": "inbox", "display_name": "Inbox", "sf_symbol": "tray", "tint": "teal",
        "enabled": false, "configured": false, "status": "hub_ready", "detail": "", "hub_provided": true, "hub_ready": true, "has_hub_service": true,
        "pairing_supported": true, "can_test": true, "service_change_label": "Change Gateway…", "channel_binding_revision": "binding-v1",
        "service_identity": "service", "fields": [], "channel_authority": storeAuthority()]
    let reusable: [String: Any] = ["source_hub": "personal", "display_label": "Delivery", "values": ["destination": "room"],
                                    "source_authority": storeAuthority("personal")]
    let other = base.merging(["id": "archive", "can_pair": true]) { _, new in new }
    func row(_ fields: [String: Any]) throws -> ChannelSetupItem {
        try decode(ChannelSetupItem.self, base.merging(fields) { _, new in new })
    }
    try expect(try PersonalChannelState(row([:])) == .unpaired)
    try expect(try PersonalChannelState(row([:]), editing: true) == .editing)
    try expect(try PersonalChannelState(row(["status": "pairing_pending"])) == .pairing)
    let paired = try row(["configured": true, "enabled": true, "status": "connected", "detail": "Connected as @alice",
                          "display_label": "@alice", "pairing_instruction": "Enter your code within 10 minutes.",
                          "setup_guide": ["Open settings"], "fields": [["key": "destination", "scope": "user", "type": "text",
                          "label": "Chat ID", "placeholder": "Chat ID", "configured": true, "required": true]]])
    try expect(PersonalChannelState(paired) == .connected, "A paired inventory must not enter a manual editor, setup, or pairing state")
    try expect(PersonalChannelState(paired, editing: true) == .editing && PersonalChannelState(paired, pairing: true) == .pairing,
               "The prohibited resting controls must remain reachable through explicit actions")
    try expect(try PersonalChannelState(row(["configured": true])) == .paused)
    try expect(try PersonalChannelState(row(["configured": true, "enabled": true, "inbox_paused": true])) == .paused)
    try expect(try PersonalChannelState(row(["configured": true, "warning": true])) == .attention)
    try expect(try HubServicePresentationState(row(["hub_ready": false])) == .unconfigured)
    try expect(try HubServicePresentationState(row([:]), editing: true) == .editing)
    let setup = try row(["hub_ready": false, "service_save_label": "Register Gateway…"])
    try expect(setup.serviceSaveTitle == "Register Gateway…")

    let offered = base.merging(["reusable_binding": reusable]) { _, new in new }
    func select(_ hub: String, channels: [[String: Any]]) throws {
        settings.open(tab: .channels, hub: hub)
        let request = try f.action(.openSettings)
        try f.receive(.settings, ["request_id": request["request_id"]!, "source_op": "open_settings", "hub": hub,
                                  "settings": storeSettings(hub: hub, channels: channels, hubs: hubs)])
    }
    let outbound = base.merging(["id": "alerts", "hub_provided": false, "has_hub_service": false,
        "can_configure_hub": false, "can_clear_hub": false, "supports_outbound_only": true,
        "inbound_mode": "outbound_only", "pairing_supported": false]) { _, new in new }
    try select("work", channels: [offered, other, outbound])
    let readOnly = try settings.channels(.service).first { $0.id == "alerts" }.unwrap("Personal-only outbound service missing")
    try expect(readOnly.inbound_mode == "outbound_only" && readOnly.can_configure_hub == false && readOnly.can_clear_hub == false)
    let rows = settings.channels(.personal)
    let inbox = rows[0], archive = rows[1]
    let inboxKey = SettingsStore.ChannelTarget(hub: "work", channel: "inbox")
    let archiveKey = SettingsStore.ChannelTarget(hub: "work", channel: "archive")
    let personalKey = SettingsStore.ChannelTarget(hub: "personal", channel: "inbox")
    try expect(settings.personalChannelState(inbox) == .reusableAvailable)
    try expect(settings.hubServicePresentationState(inbox) == .summary(changeTitle: "Change Gateway…"))
    settings.actOnChannel(.linkReusable, scope: .personal, displayed: try row([:])) // A row from before the offer cannot supply consent.
    try expect(f.written.isEmpty)
    settings.actOnChannel(.linkReusable, scope: .personal, displayed: inbox)
    let link = try f.action(.channelSave)
    try expect(link["scope"] as? String == "user" && link["enabled"] as? Bool == true && link["expected_channel_binding"] as? String == "binding-v1")
    try expect(link["values"] as? [String: String] == ["destination": "room"] && link["expected_service_identity"] as? String == "service")
    try expect((link["expected_reuse_source"] as? [String: Any])?["hub"] as? String == "personal" && settings.pendingChannelAction(inbox, scope: .personal) == .linkReusable)
    try f.receive(.settings, ["request_id": link["request_id"]!, "source_op": "channel_save", "hub": "work", "channel_id": "inbox",
        "receipt_authority": storeAuthority(), "ok": true, "committed": true])
    settings.actOnChannel(.test, scope: .personal, displayed: inbox)
    let first = try f.action(.channelTest)
    settings.actOnChannel(.test, scope: .personal, displayed: archive)
    let second = try f.action(.channelTest)
    try expect(settings.pendingChannelAction(inbox, scope: .personal) == .test && settings.pendingChannelAction(archive, scope: .personal) == .test)
    func testFrame(_ request: [String: Any], hub: String, channel: String) -> [String: Any] {
        ["request_id": request["request_id"]!, "source_op": "channel_test", "hub": hub, "channel_id": channel,
         "receipt_authority": storeAuthority(hub)]
    }
    func preview(_ request: [String: Any], hub: String, channel: String, detail: String) throws {
        try f.receive(.channelTestResult, testFrame(request, hub: hub, channel: channel).merging([
            "ok": true, "detail": detail, "warning": "Delivery delayed"
        ]) { _, new in new })
    }
    func finish(_ request: [String: Any], hub: String, channel: String, fields: [String: Any]) throws {
        try f.receive(.settings, testFrame(request, hub: hub, channel: channel).merging(fields) { _, new in new })
    }
    try preview(first, hub: "work", channel: "archive", detail: "Mismatched")
    try expect(settings.testResultByChannel.isEmpty && settings.pendingChannelAction(inbox, scope: .personal) == .test && settings.pendingChannelAction(archive, scope: .personal) == .test)
    try preview(second, hub: "work", channel: "archive", detail: "Archive sent")
    try expect(settings.pendingChannelAction(inbox, scope: .personal) == .test && settings.pendingChannelAction(archive, scope: .personal) == .test)
    try finish(second, hub: "work", channel: "archive", fields: ["ok": true, "committed": true,
        "channel_inventory_test_request_id": first["request_id"]!, "channel_inventory_error": "Unrelated inventory failure"])
    try expect(settings.pendingChannelAction(inbox, scope: .personal) == .test && settings.pendingChannelAction(archive, scope: .personal) == nil &&
               settings.testResultByChannel[archiveKey] == .init(outcome: .sent, detail: "Archive sent", warning: "Delivery delayed"))
    try preview(first, hub: "work", channel: "inbox", detail: "Work sent")
    try finish(first, hub: "work", channel: "inbox", fields: ["ok": true, "committed": true])
    try expect(settings.pendingChannelAction(inbox, scope: .personal) == nil && settings.pendingChannelAction(archive, scope: .personal) == nil && settings.testResultByChannel[inboxKey]?.detail == "Work sent")
    settings.actOnChannel(.pair, scope: .personal, displayed: archive)
    let pair = try f.action(.channelPair)
    try expect(settings.pendingChannelAction(archive, scope: .personal) == .pair && settings.pairCodeByChannel.isEmpty)
    func pairReceipt(channel: String, code: String) throws {
        try f.receive(.pairCode, ["request_id": pair["request_id"]!, "source_op": "channel_pair", "hub": "work",
                                 "channel_id": channel, "receipt_authority": storeAuthority(), "code": code])
    }
    try pairReceipt(channel: "inbox", code: "WRONG")
    try expect(settings.pendingChannelAction(archive, scope: .personal) == .pair && settings.pairCodeByChannel.isEmpty)
    try pairReceipt(channel: "archive", code: "ARCHIVE")
    try expect(settings.pendingChannelAction(archive, scope: .personal) == .pair && settings.pairCodeByChannel[archiveKey]?.code == "ARCHIVE" &&
               settings.pairCodeByChannel[inboxKey] == nil && settings.personalChannelState(archive) == .pairing)
    try f.receive(.settings, ["request_id": pair["request_id"]!, "source_op": "channel_pair", "hub": "work",
                              "channel_id": "archive", "receipt_authority": storeAuthority(), "ok": true, "committed": true])
    try expect(settings.pendingChannelAction(archive, scope: .personal) == nil && settings.pairCodeByChannel[archiveKey]?.code == "ARCHIVE")
    try select("personal", channels: [base.merging(["channel_authority": storeAuthority("personal")]) { _, new in new }])
    let personal = try settings.channels(.personal).first.unwrap("Missing personal inbox")
    settings.actOnChannel(.test, scope: .personal, displayed: personal)
    let personalRequest = try f.action(.channelTest)
    try expect(settings.pendingChannelAction(personal, scope: .personal) == .test && settings.testResultByChannel[personalKey] == nil)
    try preview(personalRequest, hub: "personal", channel: "inbox", detail: "Personal sent")
    try finish(personalRequest, hub: "personal", channel: "inbox", fields: ["ok": true, "committed": true])
    try expect(settings.testResultByChannel[personalKey]?.detail == "Personal sent" && settings.testResultByChannel[inboxKey]?.detail == "Work sent")
    let sheet = settings.openDiagnosticSheet(.channel(personalKey, .personal))
    settings.actOnChannel(.test, scope: .personal, displayed: personal)
    let failed = try f.action(.channelTest)
    try f.receive(.channelTestResult, ["request_id": failed["request_id"]!, "hub": "personal", "channel_id": "inbox",
        "receipt_authority": storeAuthority("personal"), "ok": false, "error": "Destination unavailable"])
    try expect(settings.pendingChannelAction(personal, scope: .personal) == .test && settings.testResultByChannel[personalKey]?.outcome == .rejected)
    try finish(failed, hub: "personal", channel: "inbox", fields: ["ok": false, "committed": false, "error": "Destination unavailable"])
    try expect(settings.sheetDiagnostic(for: sheet, operation: .channelTest)?.message == "Could not send test. Destination unavailable")
    try expect(settings.channelFailure(personal, scope: .personal) == "Could not send test. Destination unavailable" &&
               settings.tabDiagnostic(in: .channels) == nil && settings.channelFailure(personal, scope: .service) == nil)
    settings.dismissDiagnosticSheet(sheet)
    try expect(settings.sheetDiagnostic(for: sheet) == nil)
    settings.actOnChannel(.test, scope: .personal, displayed: personal)
    let uncertain = try f.action(.channelTest)
    let fields = testFrame(uncertain, hub: "personal", channel: "inbox")
    try f.receive(.channelTestResult, fields.merging(["effect_unknown": true, "ok": false, "detail": "No provider reply"]) { _, new in new })
    try expect(settings.pendingChannelAction(personal, scope: .personal) == .test && settings.testResultByChannel[personalKey]?.outcome == .unknown)
    try finish(uncertain, hub: "personal", channel: "inbox", fields: ["effect_unknown": true, "ok": false,
        "channel_inventory_test_request_id": uncertain["request_id"]!, "channel_inventory_error": "Inventory could not be refreshed"])
    try expect(settings.pendingChannelAction(personal, scope: .personal) == nil && settings.testResultByChannel[personalKey] ==
               .init(outcome: .unknown, detail: nil, warning: "Inventory could not be refreshed"))
    try expect(settings.channelFailure(personal, scope: .personal) == nil && settings.tabDiagnostic(in: .channels) == nil)
}

@MainActor
private func steadySettingsPresentation(verifyBackings: Bool = false) throws {
    let f = StoreFixture(), settings = f.app.settings
    let hubs = [storeHub(), storeHub("personal")]
    try f.snapshot(hubs: hubs)
    let connected: [String: Any] = ["id": "destination", "display_name": "Delivery", "sf_symbol": "tray", "tint": "teal",
        "enabled": true, "configured": true, "status": "connected", "detail": "Connected as @reviewer", "display_label": "@reviewer",
        "hub_provided": true, "hub_ready": true, "service_label": "Service account", "can_configure_hub": true,
        "pairing_supported": true, "can_edit_personal": true, "can_test": true, "can_pair": true,
        "pairing_instruction": "Enter the code within 10 minutes.", "setup_guide_url": "https://docs.example.com/pairing",
        "fields": [["key": "destination", "scope": "user", "label": "Chat ID", "type": "text", "required": true,
                    "configured": true, "placeholder": "Chat ID"]],
        "channel_authority": storeAuthority(), "channel_binding_revision": "configured"]
    let reusable = connected.merging(["id": "other", "display_name": "Other service", "configured": false, "hub_provided": false,
        "can_configure_hub": false, "display_label": "", "status": "not_configured", "reusable_binding": ["source_hub": "personal",
        "display_label": "@shared", "values": ["destination": "123"], "source_authority": storeAuthority("personal")]]) { _, new in new }
    settings.open(tab: .channels, hub: "work")
    let request = try f.action(.openSettings)
    let stopped: [String: Any] = ["enabled": false, "running": false, "port": 4310, "endpoint_url": "", "token": "", "invite_command": ""]
    try f.receive(.settings, ["request_id": request["request_id"]!, "source_op": "open_settings", "hub": "work",
                             "settings": storeSettings(channels: [connected, reusable], host: stopped, hubs: hubs)])
    let rows = settings.channels(.personal)
    try expect(rows.map { settings.personalChannelState($0) } == [.connected, .reusableAvailable])
    let paired = try rows.first.unwrap("Missing connected destination")
    try expect(paired.can_edit_personal == true && paired.can_pair == true && paired.setupGuideURL != nil)
    try expect(settings.personalChannelState(paired, editing: true) == .editing)
    try expect(settings.hubServicePresentationState(paired) == .summary(changeTitle: "Manage Service…"))
    try expect(settings.hubServicePresentationState(paired, editing: true) == .editing)
    let host = try settings.liveHost.unwrap("Missing stopped sharing projection")
    try expect(!host.enabled && !host.running && SettingsSharedAddress.addresses(for: host).isEmpty)
    guard verifyBackings else { return }

    func channelsBitmap() throws -> Data {
        try settingsBitmap(SettingsChannelsView(store: settings, app: f.app, openHubSettings: { _, _ in }))
    }
    func readback(destination: [String: Any], host: [String: Any]) throws {
        try f.receive(.settings, ["settings": storeSettings(channels: [destination, reusable], host: host, hubs: hubs)])
    }
    let healthy = try channelsBitmap()
    let alteredHiddenFields = connected.merging([
        "detail": "Different status for @another-account",
        "pairing_instruction": "Pair and save this other destination now.", "setup_guide_url": NSNull(),
        "fields": [["key": "destination", "scope": "user", "label": "Other field", "type": "text", "required": true,
                    "configured": true, "placeholder": "Other placeholder"]]
    ]) { _, new in new }
    try readback(destination: alteredHiddenFields, host: stopped)
    try expect(settings.channels(.personal).first?.detail == "Different status for @another-account")
    try expect(try channelsBitmap() == healthy,
               "Healthy Channel must not render duplicate detail, the manual destination editor, pairing instructions, or a sibling setup guide")
    try readback(destination: alteredHiddenFields.merging(["display_label": "@changed"]) { _, new in new }, host: stopped)
    try expect(try channelsBitmap() != healthy, "The backing store must actually show the resting destination handle")

    func hubsBitmap() throws -> Data { try settingsBitmap(SettingsHubsView(store: settings, app: f.app)) }
    let before = try hubsBitmap()
    let changed = stopped.merging(["port": 9146, "trust": "trusted"]) { _, new in new }
    try readback(destination: connected, host: changed)
    try expect(settings.liveHost?.port == 9146 && HubTrust(projected: settings.liveHost?.trust) == .trusted,
               "The stopped listener must still retain its saved port and Prompt Guard")
    try expect(try hubsBitmap() == before, "Stopped Sharing must not render either the port or Prompt Guard")
    try readback(destination: connected, host: changed.merging(["running": true, "enabled": true]) { _, new in new })
    try expect(try hubsBitmap() != before, "The backing store must actually show Sharing state")

    func appReadback(detail: String) throws {
        let rows = [["id": "review", "display_name": "Review", "tier": "stable", "configured": true,
                     "status": "ready", "detail": detail, "paths": []] as [String: Any],
                    ["id": "edit", "display_name": "Edit", "tier": "stable", "configured": true,
                     "status": "repair_needed", "detail": "Repair the integration.", "paths": []]]
        try f.receive(.settings, ["settings": storeSettings(hubs: hubs).merging(["apps": rows]) { _, new in new }])
    }
    func appsBitmap() throws -> Data {
        try settingsBitmap(SettingsAppsView(store: settings, app: f.app))
    }
    try appReadback(detail: "Connected")
    let apps = try appsBitmap()
    try appReadback(detail: "Connected as @reviewer")
    try expect(try appsBitmap() == apps, "Healthy Apps must not echo the Connected badge as detail")
    settings.openFirstSignalGuide(for: "review")
    try expect(try appsBitmap() != apps, "Explicitly opening the First Signal Guide must render it")
    settings.dismissFirstSignalGuide()
    try expect(try appsBitmap() == apps, "Dismissed guidance must not occupy resting space")
}

@MainActor
private func renderedFoundationPrimitives(_ appearance: NSAppearance.Name) throws {
    let titles = ["Quarterly release readiness review", "Session enrollment follow-up", "Workspace account migration",
                  "Configuration sync investigation", "Notification delivery review", "Remote access handoff"]
    let surface = SurfaceHost(CitoFittedHeightLayout {
        HStack {
            CitoFilterMenu(title: "All Types", accessibilityTitle: "Type filter", isActive: false) { Button("People") {} }
            CitoFilterMenu(title: "Remote MCP", accessibilityTitle: "Device filter", isActive: true, showsActiveBackground: true) {
                Button("All Devices") {}
            }
            Spacer()
            CitoHelpButton(title: "About delivery", explanation: "Signals arrive through your Hub. Active sessions receive them immediately.",
                           consequence: "Offline sessions receive them when they reconnect.")
        }.padding(.horizontal, 12).frame(height: 40)
        CitoFittedHeightLayout.flexible(ScrollView {
            VStack(spacing: 10) {
                CitoCollapsibleCard(isExpanded: false) { Text("Available on This Mac") } content: { Text("Hidden discovery row") }
                CitoCollapsibleCard(isExpanded: true) { Text("Build Mac") } content: {
                    ForEach(titles, id: \.self) { title in Text(verbatim: title).frame(height: 38) }
                }
            }.padding(.horizontal, 12)
        })
        Text("Inbox footer").frame(height: 28)
    }.background(Color(nsColor: CitoPalette.canvas)), width: 360, height: 220, appearance: appearance)
    let (_, _, lines) = try surface.backing()
    let visible = lines.map { $0.0.string }.joined(separator: " ")
    for label in ["All Types", "Remote MCP", "Available on This Mac", "Build Mac", titles[0], "Inbox footer"] {
        try expect(visible.contains(label), "Missing \(label) in \(appearance): \(visible)")
    }
    try expect(!visible.contains("Hidden discovery row") && !visible.contains(titles[5]) && !visible.contains("Signals arrive"),
               "The collapsed card, scroll clipping, and help disclosure must keep resting text out of view")
}

@MainActor
func renderedSurfaceTests() -> [(String, @MainActor () throws -> Void)] {
    [("Fitted fleet chrome, compact cards, and quiet controls in Light", { try renderedFoundationPrimitives(.aqua) }),
     ("Fitted fleet chrome, compact cards, and quiet controls in Dark", { try renderedFoundationPrimitives(.darkAqua) }),
     ("Settings resting surfaces", { try steadySettingsPresentation(verifyBackings: true) }),
     ("Agent Apps renders daemon errors without a duplicate tab diagnostic", renderedAppActionErrors),
     ("Directory resize and same-query refresh preserve the focused editor and results anchor", directoryResizeRefresh),
     ("Inbox search and Reply keep their native owners across breakpoints", inboxEditorOwnership),
     ("Compact Sent opens and focuses Follow Up without submitting", renderedSentFollowUp),
     ("Sent and All expose distinct recipient tooltips and accessibility labels", renderedRecipientCollisions),
     ("Menu and Directory expose a discriminated fallback; approval summaries hide identifiers", renderedMenuFallback),
     ("Device card rename editor in Light", { try renderedDeviceRename(.aqua) }),
     ("Device card rename editor in Dark", { try renderedDeviceRename(.darkAqua) }),
     ("Session rename prompt contrast in Light", { try renderedSessionRenamePrompt(.aqua) }),
     ("Session rename prompt contrast in Dark", { try renderedSessionRenamePrompt(.darkAqua) }),
     ("Live device rename updates Directory filter, row and Inspector without moving the viewport", renderedDirectoryDeviceRename),
     ("Hub-hosted Directory and Inbox labels and highlighted filters", { try cloudPlacementAndFilters(verifyBackings: true) }),
     ("Compact Directory routes actions from results to the Inspector", renderedCompactDirectory),
     ("Local titles and reload controls survive Hub outages", renderedLocalCandidates),
     ("Dedicated approval Review retains bounded Activity and distinguishes Superseded", renderedApprovalReview),
     ("Activity filter contrast and native row navigation in Light", { try renderedActivityFilters(.aqua) }),
     ("Activity filter contrast and native row navigation in Dark", { try renderedActivityFilters(.darkAqua) }),
     ("Channel tabs and save settlement; Pair Account and Save Gateway Token contrast in Light", { try renderedChannelEditor(.aqua) }),
     ("Channel tabs and save settlement; Pair Account and Save Gateway Token contrast in Dark", { try renderedChannelEditor(.darkAqua) }),
     ("Manual OIDC draft; Manage Hub safety controls in Light", { try renderedOIDCOverride(.aqua) }),
     ("Manual OIDC draft; Manage Hub safety controls in Dark", { try renderedOIDCOverride(.darkAqua) }),
     ("Add Hub updates the safety helper when Trust All is selected", renderedAddHubSafety)]
}

@MainActor
private func renderedAppActionErrors() throws {
    let f = StoreFixture(), app = f.app, settings = f.app.settings
    settings.open(tab: .apps)
    let apps: [[String: Any]] = [["id": "agent", "display_name": "Example Agent", "status": "ready", "configured": true,
                                  "tier": "stable", "detail": "", "paths": []]]
    try f.receive(.settings, ["settings": storeSettings().merging(["apps": apps]) { _, new in new }])
    let row = try settings.apps.first.unwrap("No Agent App")
    settings.dismissGettingStarted()
    let host = SurfaceHost(SettingsAppsView(store: settings, app: app), width: 680, height: 760)
    for (op, fields, message): (OutboundOp, [String: Any], String) in [
        (.setupApply, ["ok": false, "committed": false], "Application settings could not be read."),
        (.setupRemoveApp, ["ok": false, "committed": true], "Application cleanup was interrupted."),
        (.setupDisconnectAll, ["ok": false, "effect_unknown": true], "Application settings could not be verified.")
    ] {
        if op == .setupDisconnectAll { _ = settings.disconnectApps(purge: false) }
        else { settings.configureApp(row, remove: op == .setupRemoveApp) }
        let request = try f.action(op)
        try f.receive(.error, fields.merging(["request_id": request["request_id"]!, "source_op": op.rawValue, "error": message]) { _, new in new })
        try expect(settings.tabDiagnostic(in: .apps, operation: op) == nil)
        host.layout()
        try host.expectLabel(message)
    }
}

@MainActor
private final class SurfaceHost {
    let window: NSWindow

    init<V: View>(_ root: V, width: CGFloat, height: CGFloat = 590, appearance: NSAppearance.Name = .aqua) {
        let size = CGSize(width: width, height: height)
        window = NSWindow(contentRect: .init(origin: .zero, size: size), styleMask: .titled, backing: .buffered, defer: true)
        let host = NSHostingController(rootView: root)
        host.sizingOptions = []
        window.appearance = NSAppearance(named: appearance)
        window.contentViewController = host
        window.setContentSize(size)
        layout()
    }

    // The rendered interaction tests use an invisible window and dispatch
    // directly to that window; no global events or Accessibility permission.
    func allowLocalClicks() {
        window.alphaValue = 0
        window.orderBack(nil)
    }

    func backing() throws -> (NSView, NSBitmapImageRep, [(VNRecognizedText, CGRect)]) {
        let view = try window.contentView.unwrap("No hosted surface")
        let size = view.bounds.size
        let bitmap = try NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2), pixelsHigh: Int(size.height * 2),
                                          bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                          colorSpaceName: .calibratedRGB, bytesPerRow: 0, bitsPerPixel: 0).unwrap("No hosted bitmap")
        bitmap.size = size
        view.cacheDisplay(in: view.bounds, to: bitmap)
        let image = try bitmap.cgImage.unwrap("No hosted CGImage")
        let request = VNRecognizeTextRequest()
        request.recognitionLevel = .accurate
        request.usesLanguageCorrection = false
        try VNImageRequestHandler(cgImage: image).perform([request])
        let lines = (request.results ?? []).compactMap { line in line.topCandidates(1).first.map { ($0, line.boundingBox) } }
        return (view, bitmap, lines)
    }

    private func labelBounds(_ label: String, in lines: [(VNRecognizedText, CGRect)]) throws -> CGRect {
        let stem = label.replacingOccurrences(of: "…", with: "")
        if let exact = lines.first(where: { text, _ in
            text.string.replacingOccurrences(of: "...", with: "").replacingOccurrences(of: "…", with: "") == stem
        }) { return exact.1 }
        for (text, _) in lines {
            if let range = text.string.range(of: stem, options: [.caseInsensitive]),
               let glyphs = try text.boundingBox(for: range) { return glyphs.boundingBox }
        }
        throw TestFailure(description: "No rendered \(label) in \(lines.map { $0.0.string })")
    }

    func press(_ label: String) throws {
        let (view, _, lines) = try backing()
        try press(labelBounds(label, in: lines), in: view)
    }

    func press(_ bounds: CGRect, in view: NSView) throws {
        let point = NSPoint(x: bounds.midX * view.bounds.width,
                            y: (view.isFlipped ? 1 - bounds.midY : bounds.midY) * view.bounds.height)
        for kind in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try NSEvent.mouseEvent(with: kind, location: view.convert(point, to: nil), modifierFlags: [],
                                               timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                               context: nil, eventNumber: 0, clickCount: 1, pressure: 1).unwrap("No local click event")
            window.sendEvent(event)
        }
        layout()
    }

    func expectLabel(_ label: String, contrast: Bool = false) throws {
        let (_, bitmap, lines) = try backing()
        let bounds = try labelBounds(label, in: lines)
        guard contrast else { return }
        let width = Double(bitmap.pixelsWide), height = Double(bitmap.pixelsHigh)
        let xs = max(0, Int(bounds.minX * width))..<min(bitmap.pixelsWide, Int(ceil(bounds.maxX * width)))
        let ys = max(0, Int((1 - bounds.maxY) * height))..<min(bitmap.pixelsHigh, Int(ceil((1 - bounds.minY) * height)))
        var histogram: [UInt32: Int] = [:]
        for y in ys { for x in xs {
            guard let color = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
            func byte(_ value: CGFloat) -> UInt32 { UInt32((min(max(value, 0), 1) * 255).rounded()) }
            let pixel = byte(color.redComponent) << 16 | byte(color.greenComponent) << 8 | byte(color.blueComponent)
            histogram[pixel, default: 0] += 1
        } }
        func luminance(_ rgb: UInt32) -> Double {
            func linear(_ shift: Int) -> Double {
                let c = Double((rgb >> shift) & 255) / 255
                return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4)
            }
            return 0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
        }
        // Most pixels in a text bounding box are the background. Compare it
        // with solid glyph pixels, not a border or the antialiased edge.
        let background = luminance(try histogram.max { $0.value < $1.value }.unwrap("No pixels for \(label)").key) + 0.05
        let ratio = histogram.filter { $0.value >= 4 }.keys.map { rgb in
            let pixel = luminance(rgb) + 0.05
            return max(pixel, background) / min(pixel, background)
        }.max() ?? 0
        let appearance = window.appearance?.name.rawValue ?? "unknown appearance"
        try expect(ratio >= 4.5, "\(label) rendered at \(ratio):1 in \(appearance)")
        print(String(format: "Contrast %@ (%@): %.4f:1", label, appearance, ratio))
    }

    func resize(_ width: CGFloat) {
        window.setContentSize(.init(width: width, height: window.contentView?.bounds.height ?? 590))
        layout()
    }

    func layout() {
        window.contentView?.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.04))
        window.contentView?.layoutSubtreeIfNeeded()
    }

    func views<V: NSView>(_ type: V.Type) -> [V] {
        func collect(_ view: NSView) -> [V] {
            (view as? V).map { [$0] } ?? view.subviews.flatMap(collect)
        }
        return window.contentView.map(collect) ?? []
    }
}

@MainActor
private func directoryResizeRefresh() throws {
    let f = StoreFixture(), store = f.app.workspace, inbox = f.app.inbox
    func revision(_ value: String, activity: [String: Any] = [:]) throws {
        var snapshot = activity
        snapshot["directory_revision"] = ["order": ["work"], "by_hub": ["work": value]]
        try f.snapshot(fields: snapshot)
    }
    try revision("original")
    var rows = (0..<35).map { index in
        storePeer("review-\(index)").merging(["about": "Review"]) { _, value in value }
    }
    var query = store.query
    query.text = .init(wrappedValue: "Review")
    store.changeQuery(query)
    store.open()
    try f.directory(f.action(.openDirectory), fields: ["peers": rows])
    let peer = try store.visiblePeers.dropFirst(12).first.unwrap("No selectable result below the fold")
    let hub = try peer.hub.unwrap("No target Hub")
    let selected = WorkspaceStore.DirectorySelection.peer(.init(wrappedValue: peer.routeID))
    store.selectDirectory(selected)
    try expect(store.openComposer(hub: hub, target: peer.routeID, display: "Review"))
    store.editComposer("Keep this Directory draft")
    let host = SurfaceHost(QuickSearchView(store: store, copyAddress: { _ in false }, close: {}), width: 760)
    defer { host.window.contentViewController = nil }
    let editor = try host.views(ComposerField.TextView.self).first.unwrap("No Directory composer")
    try expect(host.window.makeFirstResponder(editor))
    editor.setSelectedRange(NSRange(location: 5, length: 4))
    let scroll = try (host.views(NSTableView.self).first?.enclosingScrollView).unwrap("No results viewport")
    scroll.contentView.scroll(to: .init(x: 0, y: 220))
    scroll.reflectScrolledClipView(scroll.contentView)
    let anchor = scroll.contentView.bounds.minY
    try expect(anchor > 100, "Results must actually scroll before refreshing")
    host.resize(540)
    store.refresh()
    try f.directory(f.action(.queryDirectory), fields: ["peers": rows + [storePeer("new-review")]])
    host.resize(760)
    try expect(store.directorySelection == selected && store.query == query && !store.queryPending)
    try expect(host.views(ComposerField.TextView.self).first === editor && host.window.firstResponder === editor &&
               editor.string == "Keep this Directory draft" && editor.selectedRange() == NSRange(location: 5, length: 4))
    try expect(host.views(NSTableView.self).first?.enclosingScrollView === scroll &&
               abs(scroll.contentView.bounds.minY - anchor) <= 1, "The results clip view lost its scroll anchor")
    try host.expectLabel("Copy Address")
    try host.expectLabel("@ review")
    try expect(workspaceLocation(repo: peer.repo, branch: peer.branch, cwd: peer.cwd) == "acme/service @ review")

    func checkAnchor() throws {
        host.layout()
        try expect(store.directorySelection == selected && store.query == query && store.visiblePeers.count >= rows.count)
        try expect(host.views(NSTableView.self).first?.enclosingScrollView === scroll &&
                   abs(scroll.contentView.bounds.minY - anchor) <= 1, "Lost Directory anchor at \(f.now)")
    }
    inbox.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [storeRow()])
    let message = try inbox.activityRows.first.unwrap("No unread Activity row")
    inbox.selectActivity(.init(message))
    f.now += 1
    try revision("metadata", activity: f.activityPage([:], rows: [storeRow()]))
    let find = try f.action(.queryDirectory)
    try expect(find["mode"] as? String == "directory" && store.queryPending)
    try checkAnchor()
    inbox.markRead(message)
    let ack = try f.action(.ackSignals)
    var read = storeRow()
    read["unread"] = false
    read["row_generation"] = nil
    let passive = f.activityPage([:], rows: [read]).merging(["activity_snapshot": "read", "activity_unread_count": 0,
        "unread_count": 0, "request_id": ack["request_id"]!, "source_op": "ack_signals", "committed": true]) { _, new in new }
    try f.receive(.state, passive)
    try checkAnchor()
    rows[12]["branch"] = "updated"
    try f.directory(find, fields: ["peers": rows])
    let restored = try f.action(.queryDirectory)
    try expect(restored["mode"] as? String == "activity")
    try f.activity(restored, rows: [read], fields: ["activity_snapshot": "read", "unread_count": 0, "activity_unread_count": 0])
    try checkAnchor()
    try host.expectLabel("updated")
    try expect(inbox.selectedActivity == .init(message) && inbox.activityRows.first?.unread == false)
    // Lease-only snapshots do not change the Directory token. A manual Find with no
    // concurrent Activity invalidation must leave the Inbox projection mounted.
    f.now += 21
    try revision("metadata")
    try expect(f.written.isEmpty && !store.queryPending)
    try checkAnchor()
    store.refresh()
    try checkAnchor()
    let selfFind = try f.action(.queryDirectory)
    try expect(selfFind["mode"] as? String == "directory" && selfFind["query"] as? String == query.text.wrappedValue)
    try f.directory(selfFind, fields: ["peers": rows])
    try expect(inbox.hasActivitySnapshot && inbox.selectedActivity == .init(message) && inbox.activityRows.first?.unread == false && !inbox.queryPending)
    try checkAnchor()
    try expect(!store.queryPending && f.written.isEmpty && store.directoryActionPeer?.branch == "updated")
}

@MainActor
private func inboxEditorOwnership() throws {
    let f = StoreFixture(), store = f.app.workspace
    try f.snapshot()
    store.open(mode: .activity)
    var query = store.query
    query.text = .init(wrappedValue: "review notes")
    store.changeQuery(query)
    _ = try f.action(.openDirectory)
    try f.activity(f.action(.queryDirectory), rows: [storeRow()])
    let row = try store.activityRows.first.unwrap("No reply parent")
    store.selectActivity(.init(row))
    store.reply(to: row)
    store.editComposer("Keep this Reply draft")
    let host = SurfaceHost(InboxView(store: store, app: f.app), width: 840)
    defer { host.window.contentViewController = nil }
    let editor = try host.views(ComposerField.TextView.self).first.unwrap("No Reply editor")
    let search = try host.views(NSTextField.self).first { $0.stringValue == "review notes" }.unwrap("No Activity search field")
    try expect(host.window.makeFirstResponder(search))
    let fieldEditor = try search.currentEditor().unwrap("Activity search did not acquire its field editor")
    fieldEditor.selectedRange = NSRange(location: 2, length: 3)
    for width: CGFloat in [720, 719, 320, 840] {
        host.resize(width)
        try expect(host.views(NSTextField.self).contains { $0 === search } && search.currentEditor() === fieldEditor &&
                   fieldEditor.selectedRange == NSRange(location: 2, length: 3))
    }
    try expect(host.window.makeFirstResponder(editor))
    editor.setSelectedRange(NSRange(location: 5, length: 4))
    host.resize(840)
    try expect(host.views(NSTextField.self).contains { $0 === search } && host.views(ComposerField.TextView.self).first === editor)
    try expect(host.window.firstResponder === editor && editor.string == "Keep this Reply draft" &&
               editor.selectedRange() == NSRange(location: 5, length: 4) && store.selectedActivity == .init(row))
}

@MainActor
private func renderedCompactDirectory() throws {
    let page = try directoryCoveragePages().first { $0["local_candidate_total"] as? Int == 1 }.unwrap("Missing local candidate")
    let f = StoreFixture(), store = f.app.workspace
    try f.snapshot(hubs: [storeHub("local"), storeHub()])
    store.open()
    try f.directory(f.action(.openDirectory), fields: page.merging(["peers": [storePeer("review", hub: "local")]]) { _, new in new })
    let peer = try store.visiblePeers.first.unwrap("Missing peer")
    let candidate = try store.visibleCandidates.first.unwrap("Missing candidate")
    try expect(store.canMessage(peer) && store.canListen(candidate))
    let host = SurfaceHost(QuickSearchView(store: store, copyAddress: { _ in false }, close: {}), width: 560, height: 480)
    defer { host.window.orderOut(nil); host.window.contentViewController = nil }
    host.allowLocalClicks()
    for local in [false, true] {
        store.selectDirectory(local ? .candidate(hub: candidate.hub, harness: candidate.harness, session: .init(wrappedValue: candidate.session_id))
                                    : .peer(.init(wrappedValue: peer.routeID)))
        host.layout()
        for inspecting in [false, true] {
            if inspecting { try host.press("Inspect") }
            let labels = try host.backing().2.map { $0.0.string }
            try expect(labels.contains { $0.contains("Back to Results") } == inspecting, "\(labels)")
            try expect(labels.filter { $0.contains("Inspect") }.count == (inspecting ? 0 : 1), "\(labels)")
            // Vision can group the shortcut hint and the adjacent button on one line.
            let text = labels.joined(separator: " ").replacingOccurrences(of: "...", with: "…")
            try expect(text.ranges(of: local ? "Listen and Compose" : "Message…").count == 1, text)
            if inspecting { try expect(text.contains("Search") && !text.contains("Directory coverage"), text) }
        }
        try host.press("Back to Results")
    }
}

@MainActor
private func renderedLocalCandidates() throws {
    let pages = try directoryCoveragePages().filter { $0["harness"] as? String == "fixture" }
    try expect(pages.count == 2)
    for page in pages {
        let f = StoreFixture(), store = f.app.workspace
        let hub = try (page["hub"] as? String).unwrap("Missing Hub")
        let online = hub == "local"
        let meta: [String: Any] = ["id": "fixture", "display_name": "Fixture", "sf_symbol": "terminal", "tint": "blue",
                                   "tier": "stable", "order": 1, "reload_command": "/cached"]
        try f.snapshot(hubs: [storeHub(hub, ["status": online ? "connected" : "offline"])], fields: ["harnesses": [meta]])
        var query = store.query
        query.hub = hub
        query.harness = "fixture"
        query.harnessMode = "plugin"
        store.changeQuery(query)
        store.open()
        try f.directory(f.action(.openDirectory), fields: page)
        let saved = try store.visibleCandidates.first.unwrap("Missing saved session")
        let fallback = try store.visibleCandidates.last.unwrap("Missing app-only session")
        try expect(saved.custom_title == true && fallback.custom_title == false && saved.title == fallback.title)
        try expect(saved.listenReadiness == (online ? .needsReload : .hubUnavailable) && !store.canListen(saved))
        try expect(!fallback.needs_reload && store.canListen(fallback) == online)
        store.selectDirectory(.candidate(hub: hub, harness: saved.harness, session: .init(wrappedValue: saved.session_id)))
        let host = SurfaceHost(QuickSearchView(store: store, copyAddress: { _ in false }, close: {}), width: 760, height: 420)
        defer { host.window.orderOut(nil); host.window.contentViewController = nil }
        host.allowLocalClicks()
        let (view, _, lines) = try host.backing()
        let labels = lines.map { $0.0.string }
        let available = try lines.first { $0.0.string == "Available on This Mac" }.unwrap("Missing local candidates heading").1
        let candidateLabels = lines.filter { $0.1.midX < 0.52 && $0.1.midY < available.midY }.map { $0.0.string }
        let inspectorLabels = lines.filter { $0.1.midX > 0.52 }.map { $0.0.string }
        try expect(candidateLabels.filter { $0 == "Fixture" }.count == 1 && candidateLabels.contains("Fixture session #2468") &&
                   inspectorLabels.filter { $0 == "Fixture" }.count == 1, "\(labels)")
        if !online {
            try expect(labels.contains("Offline") && labels.contains { $0.contains("Offline") && $0.contains("workspace") }, "\(labels)")
        }
        let commands = lines.filter { $0.0.string.contains("sync now") }.map(\.1).sorted { $0.midX < $1.midX }
        try expect(commands.count == 2 && !labels.contains { $0.contains("cached") }, "\(labels)")
        // Locate Copy beside the Inspector value, not the identically keyed row button.
        let copy = try lines.first { $0.1.minX > commands[1].maxX && ($0.1.minY...$0.1.maxY).contains(commands[1].midY) }
            .unwrap("No Inspector copy button").1
        var copied: [String] = []
        store.copyText = { copied.append($0); return true }
        try host.press(copy, in: view)
        try host.press(commands[0], in: view)
        try expect(copied == ["/sync now", "/sync now"] && f.written.isEmpty, "\(hub): \(copied)")
        store.selectDirectory(.candidate(hub: hub, harness: fallback.harness, session: .init(wrappedValue: fallback.session_id)))
        host.layout()
        let inspector = try host.backing().2.filter { $0.1.midX > 0.52 }.map { $0.0.string }
        try expect(inspector.contains("Fixture session #2468") && !inspector.contains { $0.contains("Reload") || $0.contains("cached") }, "\(inspector)")
    }
}

@MainActor
private func renderedMenuFallback() throws {
    let f = StoreFixture(), app = f.app
    let requester = "0194c1c7-cf28-7e51-9f39-b8acfe407303"
    let target = "cf203450-dad1-47b8-8c5a-bc0551801d47"
    var offer = storeApproval(f, id: "review", hub: "work")
    offer["requester_title"] = requester
    offer["command"] = ["kind": "node", "action": "rename", "listener_id": target, "title": "Review"]
    offer["target"] = ["kind": "node", "listener_id": target, "revision": 3]
    offer["consequence"] = "Rename \(target) to \"Review\" on this Hub only."
    let meta: [String: Any] = ["id": "agent", "display_name": "Agent", "sf_symbol": "terminal", "tint": "blue", "tier": "stable", "order": 1]
    let row = storeFleet(1, local: true, host: "desktop").merging(["title": "", "use_app_title": true, "user": "alice",
        "display_address": "alice/agent#2468"]) { _, new in new }
    try f.snapshot(fields: ["fleet": [row], "harnesses": [meta], "pending_approvals": [offer]])
    app.menu.setAllDevicesExpanded(true)
    let title = "Agent session #2468"
    try expect(try decode(RemotePeer.self, row).directoryTitle(harnessDisplayName: "Agent") == title)
    let host = SurfaceHost(MenuPopoverView(store: app.menu, openDirectory: { _ in }, openInbox: {}, openSettings: {}, quit: {}), width: 360)
    defer { host.window.contentViewController = nil }
    try host.expectLabel(title)
    try host.expectLabel("Rename a session listener")
    let summary = try host.backing().2.map { $0.0.string }
    try expect(summary.contains("work") && !summary.contains { $0 == "Agent" || $0.contains(requester) || $0.contains(target) })
    try expect(app.pendingApprovals.first?.requester_title == requester)

    let custom = row.merging(["title": "Agent", "custom_title": true, "use_app_title": false]) { _, new in new }
    try expect(try decode(RemotePeer.self, custom).directoryTitle(harnessDisplayName: "Agent") == "Agent")
    let desktop = storeFleet(2, local: false, host: "desktop-1234").merging(["host_name": "Studio.local"]) { _, new in new }
    let laptop = storeFleet(3, local: false, host: "laptop-5678").merging(["host_name": "STUDIO.local"]) { _, new in new }
    try f.snapshot(fields: ["fleet": [custom, desktop, laptop], "pending_approvals": []])
    host.layout()
    let updated = try host.backing().2.map { $0.0.string }
    try expect(updated.contains("Agent") && updated.contains { $0.contains("1234") } && updated.contains { $0.contains("5678") }, "\(updated)")
}

@MainActor
private func renderedDeviceRename(_ appearance: NSAppearance.Name) throws {
    let f = StoreFixture(), menu = f.app.menu
    try deviceRenameSnapshot(f)
    menu.setAllDevicesExpanded(false)
    let remote = try menu.devices.first { $0.title == "Workshop" }.unwrap("Missing rename device")
    let host = SurfaceHost(MenuPopoverView(store: menu, openDirectory: { _ in }, openInbox: {}, openSettings: {}, quit: {}),
                           width: 360, height: 345, appearance: appearance)
    host.window.isReleasedWhenClosed = false
    defer { host.window.close(); host.window.contentViewController = nil }
    menu.beginDeviceRename(remote)
    host.layout()
    try host.expectLabel("Leave blank to use", contrast: true)
    try host.expectLabel("own name", contrast: true)
    try host.expectLabel("Cancel")
    try host.expectLabel("Save")
    menu.editDeviceRename("Build Station")
    host.layout()
    try host.expectLabel("Build Station")
    if let path = ProcessInfo.processInfo.environment["CITO_DEVICE_RENAME_PREVIEW_DIR"] {
        let directory = URL(fileURLWithPath: path, isDirectory: true)
        let file = appearance == .aqua ? "rename-device-light.png" : "rename-device-dark.png"
        let image = try host.backing().1.representation(using: .png, properties: [:]).unwrap("No device rename PNG")
        try image.write(to: directory.appendingPathComponent(file))
    }
    menu.editDeviceRename("")
    host.layout()
    try host.expectLabel("Fleet Node 01", contrast: true)
    try expect(menu.expandedDevices.isEmpty, "Editing expanded the folded card")
    host.allowLocalClicks()
    try host.press("Fleet Node 01")
    let escape = try NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
        windowNumber: host.window.windowNumber, context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}",
        isARepeat: false, keyCode: 53).unwrap("No Escape event")
    host.window.sendEvent(escape)
    host.layout()
    try expect(menu.deviceRename == nil && f.app.drafts[.deviceRename] == nil && f.written.isEmpty, "Escape did not cancel the inline edit")

    menu.beginDeviceRename(remote)
    menu.editDeviceRename("Build Station")
    host.layout()
    try host.press("Build Station")
    let enter = try NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
        windowNumber: host.window.windowNumber, context: nil, characters: "\r", charactersIgnoringModifiers: "\r",
        isARepeat: false, keyCode: 36).unwrap("No Return event")
    host.window.sendEvent(enter)
    let action = try f.action(.setDeviceHostName)
    try expect(action["host_name"] as? String == "Build Station")
    try f.receive(.error, ["request_id": action["request_id"]!, "operation": "set_device_host_name", "ok": false,
        "committed": false, "error_code": "UNSUPPORTED", "receipt_authority": storeAuthority(),
        "target": ["hub": "work", "host_id": "fleet-host-01"]])
    host.layout()
    try host.expectLabel("This Hub does not support", contrast: true)
    try host.expectLabel("renaming devices", contrast: true)
    try host.expectLabel("Build Station")
}

@MainActor
private func renderedSessionRenamePrompt(_ appearance: NSAppearance.Name) throws {
    let f = StoreFixture(), menu = f.app.menu
    let row = storeFleet(1, local: true, host: "desktop").merging([
        "can_rename": true, "title": "Release Review",
        "local_binding": ["listener_id": "listener-1", "generation": 1, "status": "ACTIVE", "revision": "binding"]
    ]) { _, new in new }
    try f.snapshot(fields: ["fleet": [row]])
    menu.setAllDevicesExpanded(true)
    let session = try menu.devices.flatMap(\.sessions).first.unwrap("Missing rename session")
    menu.beginRename(session)
    try expect(f.app.drafts[.rename]?.text.wrappedValue == "Release Review")
    menu.editRename("")
    let host = SurfaceHost(MenuPopoverView(store: menu, openDirectory: { _ in }, openInbox: {}, openSettings: {}, quit: {}),
                           width: 360, height: 345, appearance: appearance)
    defer { host.window.contentViewController = nil }
    try host.expectLabel("Conversation title", contrast: true)
}

@MainActor
private func renderedDirectoryDeviceRename() throws {
    let f = StoreFixture(), store = f.app.workspace, menu = f.app.menu
    try deviceRenameSnapshot(f)
    let page = try directoryCoveragePages().first { $0["harness"] as? String == "all" }.unwrap("Missing device Directory page")
    let source = try (page["peers"] as? [[String: Any]]).unwrap("Missing device peers")
    let peers = (0..<35).map { i in
        source[0].merging(["listener_id": "review-\(i)", "scoped_id": "work:review-\(i)", "session_id": "review-\(i)",
                           "title": "Release Review \(i)"]) { _, latest in latest }
    } + [source[1]]
    var query = store.query
    query.hub = "work"
    store.changeQuery(query)
    store.open()
    try f.directory(f.action(.openDirectory), fields: page.merging(["peers": peers]) { _, latest in latest })
    let peer = try store.peers.dropFirst(12).first.unwrap("No review below the fold")
    let selected = WorkspaceStore.DirectorySelection.peer(.init(wrappedValue: peer.routeID))
    store.selectDirectory(selected)
    let host = SurfaceHost(QuickSearchView(store: store, copyAddress: { _ in false }, close: {}), width: 760)
    defer { host.window.orderOut(nil); host.window.contentViewController = nil }
    let scroll = try (host.views(NSTableView.self).first?.enclosingScrollView).unwrap("No results viewport")
    scroll.contentView.scroll(to: .init(x: 0, y: 220))
    scroll.reflectScrolledClipView(scroll.contentView)
    let anchor = scroll.contentView.bounds.minY
    try expect(anchor > 100)
    let remote = try menu.devices.first { $0.title == "Workshop" }.unwrap("Missing rename device")
    menu.beginDeviceRename(remote)
    menu.editDeviceRename("Build Station")
    menu.submitDeviceRename()
    let action = try f.action(.setDeviceHostName)
    let receipt = try daemonFrames()[3].merging(["request_id": action["request_id"]!]) { _, latest in latest }
    try f.receive(.state, receipt)
    host.layout()
    try expect(store.directorySelection == selected && store.peers == store.visiblePeers && store.visiblePeers.count == peers.count)
    try expect(store.directoryActionPeer == peer && store.deviceName(for: peer) == "Build Station")
    try expect(host.views(NSTableView.self).first?.enclosingScrollView === scroll && abs(scroll.contentView.bounds.minY - anchor) <= 1,
               "Live rename moved the Directory scroll anchor")
    let labels = try host.backing().2.filter { $0.0.string.contains("Build Station") }
    try expect(labels.contains { $0.1.midX < 0.52 } && labels.contains { $0.1.midX > 0.52 }, "Missing renamed row or Inspector label")
    let id = OpaqueString(wrappedValue: "fleet-host-01")
    store.selectDeviceScope(.device(id))
    host.layout()
    try expect(store.selectedDeviceScope == .device(id) && store.deviceTitle(id) == "Build Station" &&
               store.directorySelection == selected && store.visiblePeers.count == peers.count - 1 && f.written.isEmpty)
    try expect(try host.backing().2.filter { $0.0.string.contains("Build Station") }.count >= 2, "Missing renamed filter or Inspector label")
}

@MainActor
private func renderedSentFollowUp() throws {
    let f = StoreFixture(), store = f.app.inbox
    let capability = ["activity_supports_sent": true]
    try f.snapshot(fields: capability)
    var query = store.query
    query.filter = .sent
    store.changeQuery(query)
    store.open(mode: .activity)
    let rows = Array(try outboundProjection().prefix(2))
    try f.activity(f.action(.openDirectory), rows: rows, fields: capability)
    let first = store.activityRows[0], unavailable = store.activityRows[1]
    store.selectActivity(.init(first))
    let host = SurfaceHost(InboxView(store: store, app: f.app), width: 320, height: 450)
    defer { host.window.orderOut(nil); host.window.contentViewController = nil }
    host.allowLocalClicks()
    try host.expectLabel("To Release Review", contrast: true)
    try host.expectLabel("#a31f")
    try host.expectLabel("#b72c")
    try host.press("Open Message")
    try host.expectLabel("#a31f")
    try host.press("Follow Up")
    let editor = try host.views(ComposerField.TextView.self).first.unwrap("Follow Up editor not mounted")
    try expect(host.window.firstResponder === editor && store.draft?.pin.origin == .followUp(.init(first)) && f.written.isEmpty)
    try host.expectLabel("Follow up to Release Review", contrast: true)
    func expectShortcutBar(compact: Bool) throws {
        let lines = try host.backing().2
        func bounds(_ text: String) throws -> CGRect {
            try lines.first { $0.0.string.localizedCaseInsensitiveContains(text) }
                .unwrap("Missing \(text) in \(lines.map { $0.0.string })").1
        }
        let hint = try lines.first { $0.0.string.localizedCaseInsensitiveContains("sends") }
            .unwrap("Missing shortcut hint in \(lines.map { $0.0.string })")
        try expect(hint.0.string.hasSuffix(compact ? " line" : " newline"), "Unexpected shortcut hint: \(hint.0.string)")
        let cancel = try bounds("Cancel")
        let send = try lines.last { $0.0.string.hasPrefix("Send") }.unwrap("Missing Send button").1
        try expect(hint.1.maxX < cancel.minX && cancel.maxX < send.minX && send.maxX < 1 &&
                   hint.1.maxY > cancel.minY && hint.1.minY < cancel.maxY && send.maxY > cancel.minY && send.minY < cancel.maxY,
                   "The composer hint and buttons must fit on one line without overlapping")
        try host.expectLabel("sends", contrast: true)
    }
    try expectShortcutBar(compact: true)
    host.resize(840)
    try expectShortcutBar(compact: false)
    let event = try NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .shift, timestamp: 0,
        windowNumber: host.window.windowNumber, context: nil, characters: "\r", charactersIgnoringModifiers: "\r",
        isARepeat: false, keyCode: 36).unwrap("Could not create editor newline event")
    editor.keyDown(with: event)
    try expect(editor.string == "\n" && store.draft?.text == "\n" && f.written.isEmpty)
    host.resize(720)
    host.resize(719)
    try expect(host.views(ComposerField.TextView.self).first === editor && host.window.firstResponder === editor)
    store.closeComposer()
    store.selectActivity(.init(unavailable))
    host.layout()
    try host.expectLabel("The recipient is unavailable for follow-up.", contrast: true)
    for item in [first, unavailable] {
        store.selectActivity(.init(item))
        let details = SurfaceHost(InboxReader(store: store, app: f.app, copyFeedback: f.app.copyFeedback, item: item,
                                            compose: { _ in }, details: .constant(true)), width: 840, height: 450)
        defer { details.window.contentViewController = nil }
        let lines = try details.backing().2.sorted { $0.1.midY > $1.1.midY }.map { $0.0.string }
        let hub = try lines.firstIndex { $0.hasPrefix("Hub:") }.unwrap("Missing Hub name")
        let receipt = try lines.firstIndex { $0.hasPrefix("Hub receipt:") }.unwrap("Missing Hub receipt: \(lines)")
        let signal = try lines.firstIndex { $0.hasPrefix("Signal ID:") }.unwrap("Missing Signal ID")
        let sequence = try lines.firstIndex { $0.hasPrefix("Sequence:") }.unwrap("Missing Sequence")
        let target = try lines.firstIndex { $0.hasPrefix("Target ID:") }.unwrap("Missing Target ID")
        try expect(receipt == hub + 1 && receipt < signal && receipt < sequence && receipt < target)
        // Vision may substitute a bullet for the centered dot. Exact values are checked in outboundActivityFlow.
        try expect(lines[receipt].contains(item.signal_id == first.signal_id ? "live stream" : "wake queued"))
    }
}

@MainActor
private func renderedRecipientCollisions() throws {
    let f = StoreFixture(), store = f.app.inbox
    let capability = ["activity_supports_sent": true]
    try f.snapshot(fields: capability)
    let source = try outboundProjection()[0]
    let alias = "release-engineering/reviewer#a31f"
    let recipients = [("c_a31f12345678dcba", alias, "Release Review"),
                      ("c_a31f34567890dcba", alias, "Release Review"),
                      ("c_b72c12345678dcba", "release-engineering/reviewer#b72c", "Build Review")]
    let rows = recipients.map { id, alias, title in
        source.merging(["listener_id": id, "signal_id": "message-\(id)", "target_scoped_id": id, "target_title": title,
                        "target_display_address": alias, "message": "Ready", "can_follow_up": false]) { _, value in value }
    }
    let app = NSApplication.shared
    let policy = app.activationPolicy()
    let canReadAX = AXIsProcessTrusted()
    if canReadAX {
        if policy != .accessory {
            try expect(app.setActivationPolicy(.accessory), "Could not publish the test window to accessibility")
        }
        app.finishLaunching()
    } else {
        print("SKIP Inbox AX attributes: test process is not trusted for Accessibility")
    }
    defer { if canReadAX && app.activationPolicy() != policy { app.setActivationPolicy(policy) } }
    func attribute(_ node: AXUIElement, _ key: String) -> CFTypeRef? {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(node, key as CFString, &value) == .success ? value : nil
    }
    func accessibility(_ node: AXUIElement) -> [(label: String, help: String?)] {
        let label = (attribute(node, kAXDescriptionAttribute) ?? attribute(node, kAXTitleAttribute)) as? String
        let own = label.map { [($0, attribute(node, kAXHelpAttribute) as? String)] } ?? []
        let children = attribute(node, kAXChildrenAttribute) as? [AXUIElement] ?? []
        return own + children.flatMap(accessibility)
    }
    for filter: ActivityFilter in [.sent, .all] {
        var query = store.query
        query.filter = filter
        store.changeQuery(query)
        let op: OutboundOp = store.isOpen ? .queryDirectory : .openDirectory
        if !store.isOpen { store.open(mode: .activity) }
        try f.activity(f.action(op), rows: rows, fields: capability)
        let host = SurfaceHost(InboxView(store: store, app: f.app), width: 320)
        defer { host.window.orderOut(nil); host.window.contentViewController = nil }
        host.window.title = "Activity recipient test"
        host.allowLocalClicks()
        let visible = try host.backing().2.map { $0.0.string }.joined(separator: " ")
        try expect(visible.contains("123456") && visible.contains("345678") && !visible.contains("c_a31f"), visible)
        func expectLabelAndHelp(_ text: String) throws {
            guard canReadAX else { return }
            let windows = attribute(AXUIElementCreateApplication(getpid()), kAXWindowsAttribute) as? [AXUIElement] ?? []
            let window = try windows.first { attribute($0, kAXTitleAttribute) as? String == host.window.title }
                .unwrap("Missing Inbox test window in accessibility tree")
            let nodes = accessibility(window)
            try expect(nodes.contains { $0.label == text && $0.help == text }, "\(filter): expected label and help \(text), found \(nodes)")
        }
        for (index, (id, address, title)) in recipients.enumerated() {
            let description = "\(title) · \(address)" + (address == alias ? " · \(id)" : "")
            try expectLabelAndHelp("To \(description)")
            store.selectActivity(.init(store.activityRows[index]))
            host.layout()
            try host.press("Open Message")
            try expectLabelAndHelp("You → \(description)")
            try host.press("Back to Activity")
        }
    }
}

@MainActor
private func renderedActivityFilters(_ appearance: NSAppearance.Name) throws {
    let f = StoreFixture(), store = f.app.inbox
    let capability = ["activity_supports_sent": true]
    try f.snapshot(fields: capability)
    let projection = try outboundProjection()
    let incoming = projection[3]
    let incomingRows = [incoming, incoming.merging(["signal_id": "second-incoming", "seq": 71]) { _, new in new }]
    store.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: incomingRows, fields: capability)
    let host = SurfaceHost(InboxView(store: store, app: f.app), width: 840, appearance: appearance)
    defer { host.window.orderOut(nil); host.window.contentViewController = nil }
    host.allowLocalClicks()
    for filter in ActivityFilter.allCases {
        if filter != .me {
            try host.press(filter.title)
            try expect(store.query.filter == filter, "Clicking \(filter) left \(store.query.filter) selected")
            let query = try f.action(.queryDirectory)
            try expect(query["filter"] as? String == filter.rawValue)
            let rows = switch filter {
            case .sent: Array(projection.prefix(2))
            case .all: [projection[0], incoming]
            case .me, .unread: incomingRows
            }
            try f.activity(query, rows: rows, fields: capability)
            host.layout()
        }
        try expect(store.query.filter == filter)
        try host.expectLabel(filter.title, contrast: true)
        let table = try host.views(NSTableView.self).first.unwrap("Missing native Activity list")
        try expect(host.window.makeFirstResponder(table), "Activity list refused keyboard focus")
        let first = store.activityRows[0], second = store.activityRows[1]
        store.selectActivity(.init(first))
        host.layout()
        for (character, key, row) in [(NSDownArrowFunctionKey, UInt16(125), second), (NSUpArrowFunctionKey, UInt16(126), first)] {
            let arrow = String(UnicodeScalar(character)!)
            let event = try NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                windowNumber: host.window.windowNumber, context: nil, characters: arrow, charactersIgnoringModifiers: arrow,
                isARepeat: false, keyCode: key).unwrap("Could not create Activity navigation event")
            table.keyDown(with: event)
            host.layout()
            try expect(store.selectedActivity == ActivityRowID(row), "Arrow navigation did not select the expected \(filter) message")
        }
        let label = first.sent_by_me == true ? "To \(first.inboxDestination)" : "Build Verification"
        try host.expectLabel(label, contrast: true)
    }
}

@MainActor
private func renderedApprovalReview() throws {
    let f = StoreFixture(), app = f.app, store = app.inbox
    let raw = storeRow()
    let device = "11111111-1111-4111-8111-111111111111"
    var offer = storeApproval(f, id: "review", hub: "work")
    offer["command"] = ["kind": "device", "action": "set_auto_listen", "host_id": device, "enabled": false]
    offer["target"] = ["kind": "device", "host_id": device, "revision": 0, "enrollment_cutoff": 0]
    offer["consequence"] = "Turn off Auto Listen on \(device)."
    try f.snapshot(fields: ["pending_approvals": [offer]])
    store.open(mode: .activity)
    try f.activity(f.action(.openDirectory), rows: [raw])
    let row = try store.activityRows.first.unwrap("No Activity context")
    store.selectActivity(.init(row))
    let approval = try app.pendingApprovals.first.unwrap("No approval")
    let headline = app.menu.approvalHeadline(for: approval)
    try expect(approval.target == .device(hostID: device, revision: 0, enrollmentCutoff: 0) && !headline.canApproveDirectly && !headline.text.contains(device))
    app.menu.approveOnce(approval)
    try expect(f.written.isEmpty, "An unresolved target with a valid revision must not approve directly")
    app.menu.review(approval)
    try expect(store.approvalReview?.approval == approval.id, "Review did not open the exact approval")
    let host = SurfaceHost(InboxView(store: store, app: app), width: 840)
    defer { host.window.contentViewController = nil }
    let scrolls = host.views(NSScrollView.self).map { $0.convert($0.bounds, to: host.window.contentView) }
    try expect(scrolls.contains { $0.width > 500 && $0.height > 0 && $0.height <= 590 * 0.52 })
    try expect(host.views(SelectableAttributedText.TextView.self).contains { !$0.string.isEmpty } && store.selectedActivity == .init(row))
    var settled = try (offer["settlement"] as? [String: Any]).unwrap("Missing settlement")
    try host.expectLabel("In Review")
    for (decision, execution, cue) in [("approved", "superseded", "Superseded (target changed"), ("approved", "committed", "Approved"),
                                       ("denied", "not_executed", "Denied"), ("expired", "not_executed", "Expired")] {
        settled["decision_status"] = decision
        settled["execution_status"] = execution
        offer["settlement"] = settled
        try f.snapshot(fields: ["pending_approvals": [], "recent_approvals": [offer]])
        host.layout()
        try host.expectLabel(cue)
        let text = try host.backing().2.map { $0.0.string }.joined(separator: " ")
        try expect(text.contains("Back to Activity") && !text.contains("In Review"), "Contradictory review status: \(text)")
        try expect(store.selectedActivity == .init(row), "Approval readback displaced the selected message")
    }
}

@MainActor
private func renderedChannelEditor(_ appearance: NSAppearance.Name) throws {
    let f = StoreFixture(), app = f.app, settings = app.settings
    let hub = storeHub("work", ["human_listener_id": "inbox", "human_control_revision": 1, "human_paused": false,
                                "human_can_set_scope": false, "human_scope": appearance == .aqua ? "workspace" : "self"])
    try f.snapshot(hubs: [hub])
    settings.open(tab: .channels, hub: "work")
    let request = try f.action(.openSettings)
    let row: [String: Any] = ["id": "relay", "display_name": "Relay", "sf_symbol": "tray", "tint": "blue",
                             "enabled": false, "configured": true, "status": "ready", "detail": "", "hub_provided": true,
                             "has_hub_service": true, "hub_ready": true, "can_configure_hub": true, "pairing_supported": false,
                             "channel_authority": storeAuthority(), "channel_binding_revision": "gateway-before",
                             "service_identity": "service", "service_config_generation": "config-before", "service_save_label": "Save Gateway Token",
                             "fields": [["key": "gateway", "scope": "hub", "label": "Gateway", "type": "text", "placeholder": "",
                                         "configured": true, "required": true, "value": "old-gateway"]]]
    let unpaired = row.merging(["id": "account", "display_name": "Account", "configured": false, "can_pair": true,
                                "pairing_action_label": "Pair Account…", "pairing_supported": true, "has_hub_service": false,
                                "hub_provided": false, "can_configure_hub": false, "fields": []]) { _, update in update }
    try f.receive(.settings, ["request_id": request["request_id"]!, "source_op": "open_settings", "hub": "work",
                              "settings": storeSettings(channels: [unpaired, row], hubs: [hub])])
    let host = SurfaceHost(SettingsAndUpdateView(store: settings, app: app, openUpdates: {}), width: 800, height: 740, appearance: appearance)
    defer { host.window.orderOut(nil); host.window.contentViewController = nil }
    host.allowLocalClicks()
    try host.expectLabel(appearance == .aqua ? "Visibility: Everyone" : "Visibility: Only Me", contrast: true)
    try host.expectLabel("Pause")
    try host.expectLabel("Pair Account", contrast: true)
    try host.press("Manage Service…")
    let field = try host.views(NSTextField.self).first { $0.stringValue == "old-gateway" }.unwrap("Channel editor did not open")
    let service = try settings.channels(.service).first.unwrap("No service")
    let key = try settings.channelField(service, scope: .service, key: "gateway").unwrap("No Gateway field")
    settings.editChannel(key, text: "draft-gateway", original: "old-gateway")
    for tab in [SettingsStore.Tab.apps, .hubs, .channels] { settings.open(tab: tab); host.layout() }
    try expect(host.views(NSTextField.self).contains { $0 === field } && field.stringValue == "draft-gateway",
               "Tab round-trip did not retain the mounted Gateway field and its draft")
    try host.expectLabel("Save Gateway Token", contrast: true)
    try host.press("Save Gateway Token")
    let save = try f.action(.saveHubService)
    try expect(save["values"] as? [String: String] == ["gateway": "draft-gateway"])
    let stale = storeSettings(channels: []).merging(["channel_inventory_status": "stale"]) { _, update in update }
    try f.receive(.settings, ["request_id": save["request_id"]!, "source_op": OutboundOp.saveHubService.rawValue,
                              "hub": "work", "channel_id": "relay", "ok": true, "committed": true,
                              "receipt_authority": storeAuthority(), "settings": stale])
    host.layout()
    try expect(!app.isPending(save["request_id"] as? String ?? "") && settings.channelInventory?.status == .stale,
               "The save receipt must commit before the current inventory arrives")
    try expect(app.drafts[.settingsChannelField(key)]?.dirty != true,
               "Committed service save retained the submitted draft: \(String(describing: app.drafts[.settingsChannelField(key)]))")
    try expect(settings.pendingChannelAction(service, scope: .service) == .save && host.views(NSTextField.self).contains { $0 === field },
               "Stale inventory settled or replaced the Gateway editor")
    try host.expectLabel("Waiting for current Channel settings")
    var readback = row
    readback["fields"] = [["key": "gateway", "scope": "hub", "label": "Gateway", "type": "text", "placeholder": "",
                           "configured": true, "required": true, "value": "draft-gateway"]]
    try f.receive(.settings, ["settings": storeSettings(channels: [unpaired, row], hubs: [hub])])
    host.layout()
    try expect(settings.pendingChannelAction(service, scope: .service) == .save && host.views(NSTextField.self).contains { $0 === field },
               "A passive pre-commit row must not unlock the editor")
    try host.press("Retry")
    let refresh = try f.action(.openSettings)
    readback["channel_binding_revision"] = "gateway-after"
    try f.receive(.settings, ["request_id": refresh["request_id"]!, "source_op": "open_settings", "hub": "work",
                              "settings": storeSettings(channels: [unpaired, readback], hubs: [hub])])
    host.layout()
    try expect(settings.pendingChannelAction(service, scope: .service) == nil && settings.channelInventory?.status == .current && f.written.isEmpty,
               "A correlated Retry must settle the save without sending another write")
    try expect(settings.channels(.service).first?.fields.first?.value == "draft-gateway")
    try expect(app.drafts[.settingsChannelField(key)]?.dirty != true && settings.channelFailure(service, scope: .service) == nil,
               "Current readback left a dirty or failed Gateway editor")
    try expect(!host.views(NSTextField.self).contains { $0 === field }, "Confirmed readback did not close the saved editor")
    try host.press("Manage Service…")
    try expect(host.views(NSTextField.self).contains { $0.stringValue == "draft-gateway" } && f.written.isEmpty,
               "Reopened editor must show the confirmed value without another write")
}

@MainActor
private func renderedOIDCOverride(_ appearance: NSAppearance.Name) throws {
    let f = StoreFixture(), app = f.app, settings = app.settings
    try f.snapshot(hubs: [storeHub("work", ["management_policy": "ask"])])
    let original = try app.hub("work").unwrap("No Hub to edit")
    let host = SurfaceHost(SettingsHubEditor(store: settings, app: app, original: original), width: 480, appearance: appearance)
    defer { host.window.orderOut(nil); host.window.contentViewController = nil }
    host.allowLocalClicks()
    let key = SettingsStore.HubField(name: "work", key: "issuer")
    let before = host.views(NSTextField.self).count
    try host.expectLabel("Save Hub", contrast: true)
    try host.expectLabel("Incoming Message Safety", contrast: true)
    try host.expectLabel("Warn Agents (Default)", contrast: true)
    let (_, _, lines) = try host.backing()
    for retired in ["Agent Management", "Management Policy", "Ask", "Revoke All", "Active Trusted Managers"] {
        try expect(!lines.contains { $0.0.string.localizedCaseInsensitiveContains(retired) },
                   "Manage Hub must not duplicate the \(retired) control")
    }
    try host.press("Manual OIDC Override")
    try expect(host.views(NSTextField.self).count > before, "The override fields must mount on disclosure")
    settings.editHub(key, text: "https://id.example.com/custom", original: "")
    host.layout()
    try host.press("Manual OIDC Override")
    try expect(!host.views(NSTextField.self).contains { $0.stringValue == "https://id.example.com/custom" })
    try host.press("Manual OIDC Override")
    try expect(host.views(NSTextField.self).contains { $0.stringValue == "https://id.example.com/custom" } &&
               app.drafts[.settingsHubField(key)]?.dirty == true)
}

@MainActor
private func renderedAddHubSafety() throws {
    let f = StoreFixture(), app = f.app, settings = app.settings
    try f.snapshot()
    let host = SurfaceHost(SettingsHubEditor(store: settings, app: app, original: nil, reviewRequested: true), width: 480)
    defer { host.window.contentViewController = nil }
    let url = "https://studio.example.com"
    settings.reviewInvite(url)
    let request = try f.action(.pasteHubInvite)
    try f.receive(.hubInvite, ["request_id": request["request_id"]!, "config": ["url": url, "endpoint": url, "name": "studio", "auth_mode": "token",
        "review": ["revision": "review", "rejoin": false, "enabled": true, "has_saved_token": false, "has_invite_token": false]]])
    host.layout()
    try host.expectLabel("Access Token")
    try host.expectLabel("Auto-listen on this Mac")
    let fields = host.views(NSSecureTextField.self)
    try expect(fields.count == 2 && fields.allSatisfy { $0.stringValue.isEmpty } && !settings.canSubmitInvite)
    try expect(settings.invite?.canJoin == true && settings.joinTrust == .untrusted)
    let cases: [(HubTrust, String, String)] = [
        (.untrusted, "Warn Agents (Default)", "Warns agents about messages from unverified senders."),
        (.trusted, "Trust All", "Omits warnings on incoming messages from unverified senders."),
    ]
    for (trust, label, copy) in cases + [cases[0]] {
        settings.joinTrust = trust
        host.layout()
        try expect(SettingsHubEditor.messageSafetyDescription(for: trust) == copy)
        try host.expectLabel(label)
        try host.expectLabel(copy, contrast: true)
        let (_, _, lines) = try host.backing()
        for (_, _, other) in cases where other != copy {
            try expect(!lines.contains { $0.0.string.contains(other) }, "Add Hub retained the other safety helper")
        }
    }
    try expect(f.written.isEmpty, "Changing the safety choice must not submit the Add Hub sheet")
}

@MainActor
private func settingsBitmap<V: View>(_ content: V) throws -> Data {
    let bounds = NSRect(x: 0, y: 0, width: 620, height: 480)
    let window = NSWindow(contentRect: bounds, styleMask: .borderless, backing: .buffered, defer: false)
    window.appearance = NSAppearance(named: .aqua)
    let host = NSHostingView(rootView: content.background(Color(nsColor: CitoPalette.canvas)))
    window.contentView = host
    host.frame = bounds
    host.layoutSubtreeIfNeeded()
    guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(bounds.width), pixelsHigh: Int(bounds.height),
                                       bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                       colorSpaceName: .calibratedRGB, bytesPerRow: Int(bounds.width) * 4, bitsPerPixel: 32),
          let bytes = bitmap.bitmapData else { throw TestFailure(description: "No Settings backing store") }
    host.cacheDisplay(in: bounds, to: bitmap)
    return Data(bytes: bytes, count: bitmap.bytesPerRow * bitmap.pixelsHigh)
}

@MainActor
private func grantStore() throws {
    let f = StoreFixture(), settings = f.app.settings
    try f.snapshot()
    let hub = try f.app.hub("work").unwrap("No Hub")
    settings.open()
    _ = try f.action(.openSettings)
    let first: [String: Any] = ["grant_id": "a", "listener_id": "reviewed", "kind": "native", "granted_ms": 10]
    let second: [String: Any] = ["grant_id": "b", "listener_id": "also-reviewed", "kind": "hosted", "granted_ms": 20]
    let later: [String: Any] = ["grant_id": "c", "listener_id": "new-manager", "kind": "hosted", "granted_ms": 30]
    func receipt(_ request: [String: Any], _ grants: [[String: Any]], revoked: Bool = false) throws {
        try f.receive(.state, ["request_id": request["request_id"]!, "source_op": "session_grants", "ok": true,
                               "committed": revoked, "receipt_authority": storeAuthority(), "target": ["hub": "work"], "grants": grants])
    }
    for changed in [true, false] {
        settings.reviewGrants(hub)
        let list = try f.action(.sessionGrants)
        try expect(list["expected_authority"] != nil && list["revoke_grant_id"] == nil)
        try receipt(list, [first, second])
        let review = try f.app.confirmation.unwrap("No grant review")
        try expect(review.detail.contains("also-reviewed") && review.destructive && f.written.isEmpty)
        f.app.resolveConfirmation(review.id, accepted: true)
        let recheck = try f.action(.sessionGrants)
        try expect(recheck["revoke_grant_id"] == nil)
        try receipt(recheck, changed ? [first, second, later] : [second, first])
        if changed {
            try expect(f.written.isEmpty, "A stale grant inventory sent a revocation")
        } else {
            let revoke = try f.action(.sessionGrants)
            try expect(revoke["revoke_grant_id"] as? String == "a")
            try receipt(revoke, [second, later], revoked: true)
            let next = try f.action(.sessionGrants)
            try expect(next["revoke_grant_id"] as? String == "b")
            try receipt(next, [later], revoked: true)
            try expect(f.written.isEmpty, "A newly added grant was not reviewed")
        }
    }
}

private extension Optional {
    func unwrap(_ message: String) throws -> Wrapped {
        guard let self else { throw TestFailure(description: message) }
        return self
    }
}

private func privateInboxHub(_ name: String = "work", grants: Bool = true) -> [String: Any] {
    storeHub(name, ["human_scope": "self", "human_can_set_scope": true, "human_listener_id": "inbox-\(name)",
                    "human_control_revision": 4, "default_session_scope": "workspace", "supports_scoped_reply_grant": grants])
}

// Exercise the stores' actual read/write API without registering a defaults domain.
final class InMemoryTestDefaults: UserDefaults, @unchecked Sendable {
    private var values: [String: Any] = [:]

    override func bool(forKey key: String) -> Bool { values[key] as? Bool ?? false }
    override func stringArray(forKey key: String) -> [String]? { values[key] as? [String] }
    override func set(_ value: Bool, forKey key: String) { values[key] = value }
    override func set(_ value: Any?, forKey key: String) { values[key] = value }
}

@MainActor
private func teamVisibilityStore() throws {
    let defaults = InMemoryTestDefaults()
    let f = StoreFixture(), settings = f.app.settings, menu = f.app.menu
    let work = privateInboxHub(), personal = privateInboxHub("personal")
    f.app.loadLocalPreferences(defaults)
    try f.snapshot(hubs: [work, personal])
    let guide = try menu.inboxVisibilityGuide.unwrap("Missing guide")
    try expect(guide.message.contains("Inbox is Only Me on work") && menu.inboxVisibilityControl?.scope == "self")
    menu.shareInbox(guide)
    let share = try f.action(.humanInboxUpdate)
    try expect(share["hub"] as? String == "work" && share["scope"] as? String == "workspace" && share["expected_control_revision"] as? Int == 4)
    try expect(share["expected_node_id"] as? String == "inbox-work" && share["expected_authority"] != nil && share["config"] == nil)
    try f.receive(.error, ["source_op": "human_inbox_update", "request_id": share["request_id"]!, "ok": false])
    menu.dismissInboxVisibilityGuide(guide)
    try expect(menu.inboxVisibilityGuide == nil && menu.inboxVisibilityControl != nil && f.written.isEmpty)
    menu.selectHub("personal")
    _ = try f.action(.openMenu)
    try expect(menu.inboxVisibilityGuide?.hub == "personal")
    menu.shareInbox(guide) // Cannot act on the previous Hub.
    try expect(f.written.isEmpty)
    let reopened = StoreFixture()
    reopened.app.loadLocalPreferences(defaults)
    try reopened.snapshot(hubs: [work, personal])
    try expect(reopened.app.menu.inboxVisibilityGuide == nil)
    for overrides in [["status": "offline"], ["auth_mode": "token"], ["human_scope": "workspace"],
                      ["human_can_set_scope": false], ["enabled": false]] as [[String: Any]] {
        let gated = StoreFixture()
        try gated.snapshot(hubs: [work.merging(overrides) { _, value in value }])
        try expect(gated.app.menu.inboxVisibilityGuide == nil)
    }
    let hub = try f.app.hub("work").unwrap("Missing work Hub")
    try expect(hub.defaultSessionScope == .everyone && settings.managedInbox(for: hub)?.scope == "self")
    settings.editHub(.init(name: hub.name, key: "auth"), text: "token", original: "oidc")
    settings.updateManagedInbox(for: hub, scope: .everyone)
    try expect(settings.managedInbox(for: hub) == nil && f.written.isEmpty)
    f.app.discard(.settingsHubField(.init(name: hub.name, key: "auth")))
    settings.updateManagedInbox(for: hub, scope: .everyone)
    _ = try f.action(.humanInboxUpdate)
    try expect(settings.saveHub(original: hub, name: "work", url: hub.url, auth: .oidc, defaultSessionScope: .onlyMe))
    let save = try f.action(.setupSaveHub)
    let config = try (save["config"] as? [String: Any]).unwrap("Missing scoped profile config")
    try expect(config["default_session_scope"] as? String == "self" && config["auth_mode"] as? String == "oidc" && config["scope"] == nil && save["scope"] == nil)
    try expect(config["autoListen"] == nil && save["autoListen"] == nil, "Editing visibility must preserve Auto-listen")
}

@MainActor
private func hubInvitesOnboarding() throws {
    let url = "https://hub.example.com"
    for mode in [HubFormAuthMode.none, .token, .oidc, .auto] {
        let f = StoreFixture(), settings = f.app.settings
        settings.open(tab: .hubs)
        let sheet = settings.openDiagnosticSheet(.hubInvite)
        settings.reviewInvite("https://hub.example.com")
        let request = try f.action(.pasteHubInvite)
        try f.receive(.hubInvite, ["source_op": "paste_hub_invite", "request_id": request["request_id"]!, "config": [
            "auth_mode": mode.rawValue, "url": "https://hub.example.com", "endpoint": "https://hub.example.com", "resolved_name": "team",
            "review": ["revision": "review", "rejoin": false, "enabled": true, "has_saved_token": false, "has_invite_token": mode == .token],
            "auto_listen": mode == .oidc,
        ]])
        let initial = mode == .auto ? nil : mode != .oidc
        try expect(settings.joinAutoListen == initial, "Never import Auto-listen from clipboard data")
        if let initial { settings.setJoinAutoListen(!initial) }
        let reviewed = try settings.invite.unwrap("Missing reviewed invite")
        try expect(request["resolve_auth"] as? Bool == true)
        guard let initial else {
            try expect(!settings.joinInvite(reviewed) && f.written.isEmpty)
            settings.retryInviteReview()
            let retry = try f.action(.pasteHubInvite)
            try expect(retry["invite"] as? String == url && retry["resolve_auth"] as? Bool == true)
            continue
        }
        try expect(settings.joinInvite(reviewed))
        let save = try f.action(.setupSaveHub)
        try expect(save["auto_listen"] as? Bool == !initial && save["expected_auth_mode"] as? String == mode.rawValue)
        let stale: [String: Any] = ["source_op": "setup_save_hub", "ok": false, "committed": false,
                                    "error_code": "STALE_GENERATION", "error": "The Hub's access mode changed. Review it again."]
        try f.receive(.settings, stale.merging(["request_id": save["request_id"]!]) { _, new in new })
        try expect(settings.invite == nil && settings.joinAutoListen == nil && !settings.joinInvite(reviewed))
        try expect(f.written.isEmpty && settings.sheetDiagnostic(for: sheet, operation: .setupSaveHub)?.message == stale["error"] as? String)
        settings.reviewInvite(url)
        let retry = try f.action(.pasteHubInvite)
        try expect(retry["resolve_auth"] as? Bool == true && retry["parse_only"] as? Bool == true)
        let nextMode: HubFormAuthMode = mode == .oidc ? .none : .oidc
        try f.receive(.hubInvite, ["request_id": retry["request_id"]!, "config": [
            "auth_mode": nextMode.rawValue, "url": url, "endpoint": url, "resolved_name": "team",
            "review": ["revision": "review", "rejoin": false, "enabled": true, "has_saved_token": false, "has_invite_token": false],
        ]])
        try expect(settings.invite?.config.access == nextMode && settings.joinAutoListen == (nextMode != .oidc))
        try expect(!settings.joinInvite(reviewed) && f.written.isEmpty, "A refreshed preview must not confirm an old save")
        let manual = StoreFixture()
        try expect(manual.app.settings.saveHub(original: nil, name: "team", url: url, auth: mode, setDefault: true))
        let manualSave = try manual.action(.setupSaveHub)
        try expect(manualSave["auto_listen"] as? Bool == initial && manualSave["set_default"] as? Bool == true)
        try expect(manualSave["expected_auth_mode"] == nil && manualSave["auth_mode"] as? String == mode.rawValue)

        for enabled in [true, false] {
            let fixture = StoreFixture(), store = fixture.app.settings
            let target = SettingsStore.HubNameTarget(url)
            let field = SettingsStore.HubField(name: "", key: "url")
            store.editHub(field, text: url, original: "")
            func resolve(_ value: Any, alreadyRequested: Bool = false) throws {
                if !alreadyRequested { store.previewHubName(for: target) }
                let check = try fixture.action(.pasteHubInvite)
                try expect(check["resolve_auth"] as? Bool == true && store.manualAutoListen(for: target) == nil)
                try expect(!store.saveHub(original: nil, name: "team", url: url, auth: .auto) && fixture.written.isEmpty)
                try fixture.receive(.hubInvite, ["request_id": check["request_id"]!, "config": ["url": url, "resolved_name": "team", "auth_mode": value]])
            }
            try resolve(NSNull())
            try expect(store.manualAutoListen(for: target) == nil && !store.saveHub(original: nil, name: "team", url: url, auth: .auto))
            try resolve(mode.rawValue, alreadyRequested: true)
            try expect(store.manualAutoListen(for: target) == initial)
            store.setManualAutoListen(!initial, for: target)
            try resolve(mode.rawValue)
            try expect(store.manualAutoListen(for: target) == !initial)
            store.editHub(field, text: url + "/", original: "")
            try expect(store.manualAutoListen(for: target) == nil && store.manualAutoListen(for: .init(url + "/")) == nil)
            store.editHub(field, text: url, original: "")
            try resolve(mode.rawValue)
            try expect(store.manualAutoListen(for: target) == initial)
            store.setManualAutoListen(enabled, for: target)
            try expect(store.saveHub(original: nil, name: "team", url: url, auth: .auto, token: "shared-key", tokenURL: url))
            let action = try fixture.action(.setupSaveHub)
            try expect(action["auth_mode"] == nil && action["auto_listen"] as? Bool == enabled)
            try expect(action["expected_auth_mode"] as? String == mode.rawValue)
            if mode == .token { try expect(action["token"] as? String == "shared-key" && action["token_url"] as? String == url) }
            else { try expect(action["token"] == nil && action["token_url"] == nil) }
            try fixture.receive(.settings, stale.merging(["request_id": action["request_id"]!]) { _, new in new })
            try expect(store.manualAutoListen(for: target) == nil && store.hubNameProposal(for: target) == nil)
            try expect(!store.hubSavePending && fixture.written.isEmpty && store.hubNamePreviewUnavailable(for: target))
            try resolve(mode.rawValue)
            try expect(store.manualAutoListen(for: target) == initial, "A stale choice must not survive re-review")
        }
    }

    for mode in ["oidc", "token", "none"] {
        let f = StoreFixture(), settings = f.app.settings
        try f.snapshot(hubs: [storeHub("work", ["auth_mode": mode, "has_saved_token": true])])
        let hub = try f.app.hub("work").unwrap("Missing Hub")
        var copied: [String] = []
        f.app.workspace.copyText = { copied.append($0); return true }
        settings.copyHubInvite(hub)
        let request = try f.action(.exportHubInvite)
        try expect(request["include_token"] as? Bool == false)
        let payload: [String: Any] = ["hub": "work", "request_id": request["request_id"]!, "ok": true,
            "invite": "https://work.example.com", "notice": "Review before sharing.", "auth_mode": mode, "includes_token": false]
        try f.receive(.hubInvite, payload.merging(["config": [:]]) { _, new in new })
        try expect(copied.isEmpty && settings.inviteExportPending, "A parse receipt can't settle an export")
        try f.receive(.exportHubInvite, payload)
        try expect(copied == ["https://work.example.com"] && !settings.inviteExportPending)
        try expect(settings.tabDiagnostic(in: .apps, operation: .exportHubInvite)?.message == "Review before sharing.")
        settings.copyHubInvite(hub, includeToken: true)
        if mode == "token" {
            let confirmation = try f.app.confirmation.unwrap("Missing credential confirmation")
            try expect(confirmation.defaultAction == .cancel && f.written.isEmpty)
            f.app.resolveConfirmation(confirmation.id, accepted: true)
            let explicit = try f.action(.exportHubInvite)
            try expect(explicit["include_token"] as? Bool == true)
            try f.receive(.exportHubInvite, payload.merging(["request_id": explicit["request_id"]!, "includes_token": true, "invite": "credential-bearing invite"]) { _, new in new })
            try expect(copied.last == "credential-bearing invite")
        } else { try expect(f.app.confirmation == nil && f.written.isEmpty) }
    }
}

@MainActor
private func gettingStartedStore() throws {
    let f = StoreFixture(), settings = f.app.settings
    let local = storeHub("local", ["is_builtin": true, "is_default": true, "url": "local://", "auto_listen": true])
    let configured: [String: Any] = ["id": "agent", "display_name": "Agent", "tier": "stable", "configured": true,
                                     "status": "ready", "detail": "", "paths": []]
    let payload = storeSettings(hubs: [local]).merging(["apps": [configured]]) { _, new in new }
    try f.snapshot(hubs: [local], fields: ["settings": payload])
    try expect(settings.gettingStartedSteps?.map(\.complete) == [true, true, false])
    try expect(settings.gettingStartedSteps?[1].title == "Auto-listen is on for This Mac")
    let manual = local.merging(["auto_listen": false]) { _, new in new }
    let listener = storeFleet(1, local: true, host: "desktop").merging(["hub": "local", "title": "Review", "cwd": "/workspace", "scope": "workspace"]) { _, new in new }
    try f.snapshot(hubs: [manual], fields: ["listeners": [listener]])
    try expect(settings.gettingStartedSteps?[1].title == "Listening on This Mac")
    settings.openFirstSignalGuide(for: "agent")
    try expect(settings.gettingStartedSteps == nil && settings.firstSignalStep == .test(hub: "local"))
    let offline = manual.merging(["status": "offline"]) { _, new in new }
    try f.snapshot(hubs: [offline, storeHub("personal")])
    try expect(settings.firstSignalStep == .listen(app: "Agent", hub: "personal"))
    try f.snapshot(hubs: [offline])
    try expect(settings.firstSignalStep == .listen(app: "Agent", hub: "local"))
    settings.dismissFirstSignalGuide()
    try expect(settings.gettingStartedSteps?.map(\.complete) == [true, false, false])
    try f.snapshot(hubs: [local], fields: ["has_sent_signal": true])
    try expect(settings.gettingStartedSteps == nil)
}

@MainActor
private func authRecoveryAndComposerVisibility() throws {
    let f = StoreFixture(), store = f.app.workspace, inbox = f.app.inbox
    let work = privateInboxHub()
    func rejected(_ reason: String, mode: String = "oidc") -> [String: Any] {
        work.merging(["status": "auth_required", "auth_mode": mode, "auth_reason": reason]) { _, new in new }
    }
    for (reason, mode, title) in [("oidc_sign_in", "oidc", "Sign In…"), ("oidc_role_denied", "oidc", "Switch Account"),
                                  ("token_rejected", "token", "Manage…"), ("anonymous_rejected", "none", "Manage…")] {
        try f.snapshot(hubs: [rejected(reason, mode: mode)])
        let banner = try store.authRecoveryBanner.unwrap("Missing auth recovery")
        try expect(banner.action.title == title && inbox.authRecoveryBanner == banner && store.directoryCoverage == nil)
        if mode == "oidc" {
            store.recoverAuthentication(banner)
            let action = try f.action(.hubAction)
            try expect(action["action"] as? String == (reason == "oidc_sign_in" ? "login" : "switch_account"))
            try f.receive(.error, ["source_op": "hub_action", "request_id": action["request_id"]!, "ok": false])
        }
    }
    try f.snapshot(hubs: [rejected("oidc_sign_in"), storeHub("personal", ["status": "auth_required", "auth_reason": "oidc_role_denied"])])
    let multi = try store.authRecoveryBanner.unwrap("Missing multi-Hub banner")
    try expect(multi.action.title == "Open Hubs…" && multi.message.hasPrefix("2 Hubs"))
    try f.snapshot(hubs: [work])
    store.recoverAuthentication(multi)
    try expect(store.authRecoveryBanner == nil && f.written.isEmpty)
    store.open()
    let peer = storePeer("target", own: false)
    try f.directory(f.action(.openDirectory), fields: ["peers": [peer]])
    try expect(store.openComposer(hub: "work", target: "work:target", display: "Bob"))
    store.editComposer("Unsent text")
    let notice = try store.composerVisibilityNotice.unwrap("Missing grant-capable visibility notice")
    try expect(notice.message.contains("up to 7 days") && notice.canSetEveryone)
    store.setComposerVisibilityEveryone(notice)
    let share = try f.action(.humanInboxUpdate)
    try expect(share["scope"] as? String == "workspace" && share["expected_node_id"] as? String == "inbox-work")
    try expect(store.draft?.text == "Unsent text" && f.app.hub("work")?.defaultSessionScope == .everyone)
    try f.receive(.error, ["source_op": "human_inbox_update", "request_id": share["request_id"]!, "ok": false])
    try f.snapshot(hubs: [privateInboxHub(grants: false)])
    try expect(store.composerVisibilityNotice?.message.contains("cannot reply") == true)
    store.setComposerVisibilityEveryone(notice)
    try expect(f.written.isEmpty, "Stale notice cannot mutate the Inbox")
    store.close()
    _ = try f.action(.closeDirectory)
    inbox.open(mode: .activity)
    let row = storeRow().merging(["from_is_self_principal": false]) { _, new in new }
    try f.activity(f.action(.openDirectory), rows: [row])
    let exact = try inbox.activityRows.first.unwrap("Missing private reply parent")
    inbox.selectActivity(.init(exact))
    try expect(inbox.composeFromActivity(exact, action: .reply) && inbox.composerVisibilityNotice != nil)
    inbox.editComposer("Exact reply")
    inbox.sendComposer()
    let send = try f.action(.sendSignal)
    try expect(send["parent_seq"] as? Int == 7 && send["in_reply_to"] as? String == "work:signal")
    let sent = try decode(ActivityItem.self, storeRow(outbound: true).merging(["sent_by_me": true, "can_follow_up": false, "target_scoped_id": "work:sender"]) { _, new in new })
    try expect(sent.followUpTarget == nil, "Exact reply capability is not discovery permission")
}

@MainActor
func storeTests(headless: Bool) -> [(String, @MainActor () async throws -> Void)] {
    typealias Case = (String, @MainActor () throws -> Void)
    func desktop(_ name: String, _ test: @escaping @MainActor () throws -> Void) -> Case? {
        headless ? nil : (name, test)
    }
    let tests: [Case?] = [("Store Composer intent and 1800-second boundary", composerStore),
     ("Store retries a definite publish rejection before or during lookup without disturbing newer drafts", composerRetriesDefiniteNonCommit),
     ("Composer non-commit requires definitive publish evidence from the matching authority", composerNonCommitAuthorityAndEvidence),
     ("Snapshot reconciliation isolates newer drafts and preserves committed reply acknowledgement", backgroundComposerSettlement),
     desktop("Shared composer honors marked text and protected sends for both draft types", sharedComposerSubmission),
     ("Optional app and connecting Hub diagnostics remain neutral until a failure", optionalProjectionHealth),
     ("Captured daemon session targets require positive approval identification", daemonApprovalTargets),
     ("Store healthy Hub approval-only ambient warning and expiry", approvalOnlyAmbientWarning),
     ("Store update check and install recovery keep the known release", updateRecoveryKeepsKnownRelease),
     ("Store passive unknown update failure offers check and standalone install recovery", passiveUpdateFailureRecovery),
     ("Store staged restart generation and all editor fences", restartStore),
     ("Store approval identity, deadline, urgency, and strip priority", menuApprovals),
     ("Store device approval headlines resolve exact devices or require review", menuDeviceApprovalHeadlines),
     ("Store session approval headlines preserve distinct actions and readable copy", menuSessionApprovalHeadlines),
     ("Store approval fleet label collisions require review in their exact scope", approvalFleetLabelCollisions),
     ("Store exact cross-Hub approval review", crossHubApprovalReview),
     ("Store Fleet device expansion and discovery defaults", menuFleet),
     ("Hub device naming gates by capability and preserves the exact receipt and draft target", deviceRenameStore),
     ("A committed device clear without a reported name releases the matching editor", namelessDeviceClear),
     desktop("Native popover caps the fleet and leaves chrome outside the scroll viewport", menuViewport),
     ("Store ambient status, registered shortcut, and discovery preview", menuPresentation),
     ("Ambient status separates Human inbox, remote fleet, unread and approval attention", ambientStatusProjection),
     ("Store Device Stop stale revalidation and remote CAS", deviceStopStore),
     ("Packaged daemon channel inventory and five-peer Directory", daemonProjections),
     ("Store Directory visit, revision, query bytes, and clipboard", directoryStore),
     ("Fleet and Inspector rename preserve their own drafts and settlement fences", sessionRenameStore),
     ("Composer restores visible owner drafts and drops drafts for removed Hubs", parkedComposerDrafts),
     ("Hub-hosted routes stay separate from physical devices across Directory and Menu", { try cloudPlacementAndFilters() }),
     desktop("Directory, Inbox, and Menu reset dividers and concrete Agent Apps grouping", structuredFilterMenus),
     ("Store Directory revisions follow effective scope through failures", effectiveDirectoryRevision),
     ("Store Directory manual refresh preserves its scoped revision watch", { try pendingDirectoryRevision(manual: true) }),
     ("Store Directory row refresh preserves its scoped revision watch", { try pendingDirectoryRevision(manual: false) }),
     ("Store Directory revokes stale revision scope", directoryRevisionScopeInvalidation),
     ("Store Directory detects its first in-scope revision", firstDirectoryRevisionAfterScope),
     ("Store Composer fences draft ownership independently of profile edits", composerAuthority),
     ("Store Directory actionable selection and focus-sensitive Escape", directoryActionsAndEscape),
     ("Store Directory message eligibility matches Inspector policy", directoryMessagingEligibility),
     ("Directory hotkey reuses the existing window disposition", directoryHotkeyReuse),
     ("Store Directory effective coverage and scoped recovery", directoryCoverage),
     ("Simultaneous Directory and Inbox keep page, selection and original across Mark Read", independentDirectoryAndInbox),
     ("Store Directory qualification and partial Hub recovery actions", directoryRecovery),
     ("Store interactive Hub sign-in, browser handoff, and cancellation", interactiveHubSignIn),
     ("Store last sent publication scope and account replacement", publicationScope),
     ("Store explicit Prompt Guard upgrade binds to the reviewed URL", upgradePromptGuard),
     ("Store Listen refusal, duplicate guard, and confirmed compose handoff", enrollmentStore),
     ("Store committed send and reply advisories outlive their editors", committedSendAdvisory),
     ("All Hubs membership, not order or row revisions, revokes the old copy proof", allHubPublicationMembership),
     ("Store exact Remove fences, cancellation, and sibling preservation", removeActivityMessage),
     ("Store sharing Access and Prompt Guard preserve a pending port", sharingChoices),
     ("Store Activity identity, explicit read, bulk proof, and paging", { try activityStore(headless: headless) }),
     ("Inbox unread summary shows global and scoped counts without inventing zero", inboxUnreadSummary),
     ("Activity row menu revalidates its clicked row, authority and pending Remove", inboxActivityMenu),
     ("Activity row menu keeps retained history actions and rejects stale Hub authority", disabledHubActivityMenu),
     ("Passive Activity snapshots invalidate revoked retained menus on page 2", passiveActivityRefreshesLaterPage),
     ("Revoked retained Activity rows clear on removal, mismatch or failed replacement", passiveActivityReplacementFailures),
     ("Store zero-unread Clear History distinguishes Sent from read and mixed history", readHistoryDisclosure),
     ("Store Clear History hides and acknowledges the reviewed counts", clearHistoryDisclosure),
     ("Sent author, route, menu and follow-up settlement agree on the real projection", outboundActivityFlow),
     ("Sent capability downgrade, filter reset and zero-ACK Clear History", sentCapabilityAndFilters),
     ("Store Activity settlement in its originating scope", { try activitySettlement(in: .origin) }),
     ("Store Activity settlement after navigating to Personal Directory", { try activitySettlement(in: .personalDirectory) }),
     ("Store Activity settlement after navigating to Personal Unread", { try activitySettlement(in: .personalUnread) }),
     ("Store Activity mutation scope cleanup and conflicting row actions", activityMutationCleanup),
     ("Reader Mark Read predicate and store both block during Remove", rowMarkReadBlockedByRemove),
     ("Store committed reply acknowledgement waits for either bulk Activity write", replyAcknowledgementWaitsForBulk),
     ("Store committed reply acknowledgement retains its Activity scope", replyStore),
     ("Store Settings subscription, Hub guard, host name, and port", settingsStore),
     ("Store optional Hub name preview and save", addHubWithOptionalName),
     ("Store Hub discovery mismatch requires a fresh name confirmation", hubDiscoveryNameChange),
     ("Store Edit Hub reviewed name reset and built-in guard", editHubNameReset),
     ("Store Join Hub local default choice across revised names", joinDefaultChoice),
     ("Store non-mutating invite review", inviteStore),
     ("Store redacted invite token and destination fence", redactedInviteToken),
     ("Store reviewed access for rejoins and disabled invites", reviewedInviteAccess),
     ("Store Add Hub entry reviews only the latest input and honors draft fences", addHubInputReview),
     ("Directory hides All and Mine only when full results are all yours", directoryScopeVisibility),
     ("Store personal destination, service, Inbox, and attachment independence", channelStore),
     ("Store app presentation and one-time First Signal Guide", settingsAppPresentation),
     ("Store Disconnect All maps three buttons and refuses expired or unavailable confirmation", settingsDisconnectConfirmation),
     ("Per-Hub Inbox guide and independent OIDC visibility controls", teamVisibilityStore),
     ("Resolved Add Hub defaults and safe invite export", hubInvitesOnboarding),
     ("Getting Started follows live App, listener, Hub and send evidence", gettingStartedStore),
     ("Reason-specific auth recovery, private compose and exact reply", authRecoveryAndComposerVisibility),
     ("Store Settings visit and operation diagnostic ownership", settingsDiagnosticOwnership),
     ("Store channel projections, canonical reuse, and isolated readbacks", settingsChannelPresentation),
     ("Steady Settings: edit capability does not activate an editor or listener", { try steadySettingsPresentation() }),
     ("Store grant inventory revalidation and reviewed-ID revocation", grantStore)]
    let reviews: [Case]
    if let directory = ProcessInfo.processInfo.environment["CITO_TEST_SNAPSHOT_DIR"] {
        let path = URL(fileURLWithPath: directory).appendingPathComponent("hub-endpoint-reviews.json").path
        reviews = [("Store Prompt Guard uses actual Rust endpoint equivalence", { try promptGuardDestination(path) })]
    } else {
        print("SKIP Rust endpoint review of Prompt Guard (CITO_TEST_SNAPSHOT_DIR unset)")
        reviews = []
    }
    let synchronous = tests.compactMap { $0 } + reviews + enrollmentTests()
    return synchronous.map { name, test in (name, { try autoreleasepool(invoking: test) }) } +
        [("Mounted Reader preserves selection, fences copies, and opens only safe links", readerSelectionCopyGate)]
}

@MainActor
private func enrollmentTests() -> [(String, @MainActor () throws -> Void)] {
    [("Store manual refresh preserves Listen: commit first", { try enrollmentRefresh(revision: false, order: .commitFirst) }),
     ("Store manual refresh preserves Listen: candidate first", { try enrollmentRefresh(revision: false, order: .candidateFirst) }),
     ("Store manual refresh preserves Listen: promoted peer first", { try enrollmentRefresh(revision: false, order: .promotedPeerFirst) }),
     ("Store row revision preserves Listen: commit first", { try enrollmentRefresh(revision: true, order: .commitFirst) }),
     ("Store row revision preserves Listen: candidate first", { try enrollmentRefresh(revision: true, order: .candidateFirst) }),
     ("Store row revision preserves Listen: promoted peer first", { try enrollmentRefresh(revision: true, order: .promotedPeerFirst) }),
     ("Store candidate A to B to A cancels only composer handoff, not Listen", {
         let replay = try EnrollmentReplay(), store = replay.workspace, f = replay.fixture
         let other = try store.visibleCandidates.first(where: { $0.hub != replay.candidate.hub }).unwrap("Missing second candidate")
         store.selectDirectory(.candidate(hub: other.hub, harness: other.harness, session: .init(wrappedValue: other.session_id)))
         store.selectDirectory(replay.selection)
         try expect(store.isEnrolling(replay.selection) && f.app.isPending(replay.listenID))
         store.listen(replay.candidate)
         store.listen(replay.candidate, compose: true)
         try expect(f.written.isEmpty)
         try replay.commit()
         let address = try (replay.receipt["display_address"] as? String).unwrap("Missing committed address")
         try expect(!store.enrollmentPending && !f.app.isPending(replay.listenID) && store.draft == nil)
         try expect(store.enrollmentFeedback == .init(message: "Listening as \(address).", confirmed: true))
     }),
     ("Store changing query revokes Listen", { try enrollmentRevocation { replay in
         var next = replay.workspace.query; next.hub = "local"
         replay.workspace.changeQuery(next)
     } }),
     ("Store closing Directory revokes Listen", { try enrollmentRevocation { $0.workspace.close() } }),
     ("Store adding an enabled Hub revokes Listen", { try enrollmentHubChanges { $0 + [storeHub("personal")] } }),
     ("Store disabling an enabled Hub revokes Listen", { try enrollmentHubChanges { hubs in
         hubs.map { $0["name"] as? String == "work" ? $0.merging(["enabled": false]) { _, new in new } : $0 }
     } }),
     ("Store removing an enabled Hub revokes Listen", { try enrollmentHubChanges { $0.filter { $0["name"] as? String != "work" } } }),
     ("Store replacing an enabled Hub revokes Listen", { try enrollmentHubChanges { hubs in
         hubs.map { $0["name"] as? String == "work" ? storeHub("work") : $0 }
     } }),
     ("Store mismatched Listen ControlFence revokes Listen without refreshing Directory", { try enrollmentRevocation { replay in
         let hubs = try (replay.state["hubs"] as? [[String: Any]]).unwrap("Missing captured Hubs")
         try replay.fixture.snapshot(hubs: hubs.map {
             $0["name"] as? String == replay.candidate.hub ? $0.merging(["profile_generation": "next"]) { _, new in new } : $0
         })
         try expect(!replay.workspace.queryPending && replay.fixture.written.isEmpty)
     } }),
     ("Store Listen authorityChanged settlement revokes Listen", { try enrollmentRevocation { replay in
         try replay.commit(["authority_changed": true, "committed": false, "origin_authority": replay.receipt["receipt_authority"]!])
     } }),
     ("Store refresh authorityChanged settlement revokes Listen", { try enrollmentRevocation { replay in
         replay.workspace.refresh()
         let query = try replay.fixture.action(.queryDirectory)
         try replay.fixture.receive(.error, ["request_id": query["request_id"]!, "source_op": "query_directory", "authority_changed": true])
     } }),
     ("Store failed Listen settlement revokes Listen", { try enrollmentRevocation {
         try $0.commit(["ok": false, "committed": false, "error": "Listen failed."])
     } }),
     ("Store wrong receipt Hub rejects Listen handoff", { try enrollmentRevocation { try $0.commit(["hub": "work"]) } }),
     ("Store Listen handoff preserves an unsaved draft", enrollmentPreservesDraft)]
}
