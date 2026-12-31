import AppKit
import Carbon
import Darwin
import SwiftUI

struct TestFailure: Error, CustomStringConvertible { let description: String }

func expect(_ condition: @autoclosure () throws -> Bool, _ message: String = "", line: UInt = #line) throws {
    if try !condition() { throw TestFailure(description: "line \(line): \(message)") }
}

func decode<T: Decodable>(_ type: T.Type, _ object: [String: Any]) throws -> T {
    try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: object))
}

private func frame(_ op: String, _ fields: [String: Any] = [:]) throws -> IncomingFrame.Envelope {
    var object = fields
    object["op"] = op
    return try decode(IncomingFrame.Envelope.self, object)
}

private let authorityFields: [String: Any] = ["hub": "work", "endpoint": "https://id.example.com", "auth_mode": "oidc",
                                             "principal_id": "alice", "epoch": 3, "instance": "slot-one"]

private func hub(_ overrides: [String: Any] = [:], wire: [String: Any] = authorityFields) throws -> Hub {
    let base: [String: Any] = ["name": "work", "status": "connected", "auth_mode": "oidc", "url": "https://example.com",
                               "endpoint": "https://id.example.com", "profile_generation": "profile-one", "action_authority": wire]
    return try decode(Hub.self, base.merging(overrides) { _, new in new })
}

private let receiptSettings: [String: Any] = [
    "apps": [], "hubs": [], "launch_at_login": false,
    "host_hub": ["enabled": false, "running": false, "port": 1234, "endpoint_url": "", "token": "", "invite_command": ""]
]

private func recipientDisambiguation() throws {
    func row(_ signal: String, _ app: String, _ node: String, title: String = "Release Review", alias: String? = nil) throws -> ActivityItem {
        try decode(ActivityItem.self, ["hub": "personal", "listener_id": "c_\(node)", "signal_id": signal,
            "from_user": "alice", "from_host_name": "desktop", "target_harness": app, "target_title": title,
            "target_display_address": alias ?? "release-engineering/\(app)#a31f", "target_scoped_id": "c_\(node)",
            "message": "Ready", "sent_by_me": true, "created_at": "2030-01-01T00:00:00Z", "unread": false])
    }
    let review = try row("one", "reviewer", "a31f12345678dcba")
    let repeatReview = try row("two", "reviewer", "a31f12345678dcba")
    let build = try row("three", "builder", "a31f34567890dcba")
    try expect(ActivityItem.recipientDiscriminators(in: [review, repeatReview]).isEmpty)
    let labels = ActivityItem.recipientDiscriminators(in: [review, repeatReview, build])
    try expect(labels[.init(review)] == "reviewer" && labels[.init(build)] == "builder" &&
               labels[.init(repeatReview)] == labels[.init(review)])
    let other = try row("four", "reviewer", "a31f34567890dcba")
    let fragments = ActivityItem.recipientDiscriminators(in: [review, other])
    try expect(fragments[.init(review)] == "…123456" && fragments[.init(other)] == "…345678")
    let third = try row("five", "reviewer", "a31f12345678dcbb")
    let cluster = ActivityItem.recipientDiscriminators(in: [review, other, third])
    try expect(Set(cluster.values).count == 3 && cluster == ActivityItem.recipientDiscriminators(in: [third, other, review]))
    for cue in Array(labels.values) + fragments.values + cluster.values {
        try expect(("· " + cue as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 12)]).width <= 96)
    }
    let alias = "release-engineering/reviewer#a31f"
    let description = "Release Review · \(alias)"
    let collisions = ActivityItem.recipientAliasCollisions(in: [review, other, repeatReview, build])
    try expect(review.senderAddress == nil && collisions == [alias])
    try expect(review.fullRecipient(disambiguating: collisions) == description + " · c_a31f12345678dcba")
    try expect(other.fullRecipient(disambiguating: collisions) == description + " · c_a31f34567890dcba")
    try expect(repeatReview.fullRecipient(disambiguating: collisions) == review.fullRecipient(disambiguating: collisions))
    try expect(build.fullRecipient(disambiguating: collisions) == "Release Review · release-engineering/builder#a31f")
    let distinct = ActivityItem.recipientAliasCollisions(in: [review, repeatReview, build])
    try expect(distinct.isEmpty && review.fullRecipient(disambiguating: distinct) == description)
    let renamed = try row("six", "reviewer", "a31f34567890dcba", title: "Build Review")
    try expect(ActivityItem.recipientAliasCollisions(in: [review, renamed]) == [alias])
    let exact = try row("seven", "reviewer", "a31f34567890dcba", alias: "c_a31f34567890dcba")
    let legacy = try row("eight", "reviewer", "a31f34567890dcba", alias: "")
    try expect(exact.fullRecipient() == "Release Review · c_a31f34567890dcba" && legacy.fullRecipient() == exact.fullRecipient())
}

private func inboundFrames() throws {
    let state = try frame("state", ["hubs": [], "listeners": [], "settings": receiptSettings, "composer_reconcile_only": true])
    guard case .state(let value) = state.frame else { throw TestFailure(description: "state variant") }
    try expect(value.snapshot?.hubs == [] && value.snapshot?.listeners == [] && value.snapshot?.composer_reconcile_only == true)
    try expect(value.settings?.host_hub.port == 1234)
    let receiptOnly = try frame("state", ["ok": true, "committed": true, "source_op": "set_host_name"])
    guard case .state(let receiptState) = receiptOnly.frame else { throw TestFailure(description: "receipt-only state") }
    try expect(receiptState.snapshot == nil && receiptOnly.receipt.committed == true)
    guard case .settings(let settings) = try frame("settings", ["settings": receiptSettings]).frame,
          case .settings(let receipt) = try frame("settings", ["committed": false, "coalesced": true]).frame else {
        throw TestFailure(description: "settings variants")
    }
    try expect(settings.settings?.launch_at_login == false && receipt.settings == nil && receipt.coalesced == true)
    let item: [String: Any] = ["hub": "work", "listener_id": "inbox", "signal_id": "note", "from_user": "alice",
                               "from_host_name": "desktop", "target_harness": "human", "target_title": "Inbox",
                               "message": "**Review**", "created_at": "2030-01-01T00:00:00Z", "unread": true]
    let directory = try frame("directory", ["peers": [], "activity": [item], "unread_count": 9,
                                            "activity_unread_count": 1, "activity_offset": 1, "activity_next_offset": 2,
                                            "activity_bulk": ["version": 1, "mark_read_snapshot": "opaque-mark"]])
    guard case .directory(let page) = directory.frame, let activity = page.activity.activity?.first else {
        throw TestFailure(description: "Activity page through directory")
    }
    try expect(page.directory?.peers == [] && page.activity.activity_bulk?.markReadToken == "opaque-mark")
    try expect(page.activity.activity_offset == 1 && page.activity.activity_next_offset == 2)
    try expect(page.activity.unread_count == 9 && page.activity.activity_unread_count == 1)
    try expect(MarkdownCore.render(activity.message).text.string == "Review")
    let aliases: [[String: Any]] = [
        ["auth_mode": "oidc", "issuer": "https://id.example.com", "client_id": "desktop", "redirect_port": 4100],
        ["authMode": "oidc", "oidcIssuer": "https://id.example.com", "oidcClientId": "desktop", "oidcRedirectPort": "4100"],
        ["authMode": "oidc", "auth_mode": "token", "issuer": "https://id.example.com", "oidcIssuer": "https://example.com",
         "clientId": "desktop", "client_id": "other", "redirect_port": 4100, "redirectPort": 4101]
    ]
    for alias in aliases {
        guard case .hubInvite(let invite) = try frame("hub_invite", ["config": alias]).frame else {
            throw TestFailure(description: "hub_invite variant")
        }
        try expect(invite.authenticationMode == "oidc" && invite.oidcIssuerURL == "https://id.example.com" &&
                   invite.oidcClientID == "desktop" && invite.oidcPort?.text == "4100")
    }
    let pair = try frame("pair_code", ["channel": "inbox", "action": "channel_pair", "pairing_command": "pair", "expires_at_ms": 42])
    guard case .pairCode(let code) = pair.frame else { throw TestFailure(description: "pair_code variant") }
    try expect(code.pairing_command == "pair" && code.expires_at_ms == 42)
    try expect(pair.receipt.operation == "channel_pair" && pair.receipt.channelID == "inbox")
    let test = try frame("channel_test_result", ["channel_id": "inbox", "operation": "channel_test", "source_op": "legacy",
                                                 "action": "older", "detail": "Test sent", "warning": "advisory"])
    guard case .channelTestResult(let channel) = test.frame else { throw TestFailure(description: "channel_test_result variant") }
    try expect(channel.detail == "Test sent" && test.receipt.operation == "channel_test" && test.receipt.channelID == "inbox")
    try expect(test.receipt.channelTestWarning == "advisory")
    let composer = try frame("composer_result", ["source_op": "send_signal", "action": "legacy", "ok": true, "hub": "work",
                                                  "request_id": "send", "signal_id": "work:note", "warning": "same",
                                                  "maintenance_warning": "same"])
    guard case .composerResult = composer.frame else { throw TestFailure(description: "composer_result variant") }
    try expect(composer.receipt.operation == "send_signal" && composer.receipt.composerReference?.scopedID == "work:note")
    try expect(composer.receipt.advisoryText == "same")
    guard case .activityMessage(let copy) = try frame("activity_message", ["message": "  Raw\r\n"]).frame,
          case .activityMessageBody(let body) = try frame("activity_message_body", ["message": "Long", "seq": 3]).frame,
          case .reopenUI(let reopen) = try frame("reopen_ui", ["reopen_id": "request"]).frame else {
        throw TestFailure(description: "copy, reader, or reopen variant")
    }
    try expect(copy == "  Raw\r\n" && body.message == "Long" && body.seq == 3 && reopen == "request")
    let error = try frame("error", ["error_code": "NEW_CODE", "ok": false, "committed": true,
                                    "outcome_unknown": true, "authority_changed": false, "warning": "a", "maintenance_warning": "b"])
    guard case .error = error.frame else { throw TestFailure(description: "error variant") }
    try expect(error.receipt.failed && error.receipt.ok == false && error.receipt.committed == true &&
               error.receipt.outcome_unknown == true && error.receipt.authority_changed == false)
    try expect(error.receipt.error_code?.rawValue == "NEW_CODE" && error.receipt.advisoryText == "a\nb")
    try expect(Set(IncomingFrame.Op.allCases.map(\.rawValue)) == Set("state directory settings hub_invite pair_code channel_test_result composer_result export_hub_invite activity_message activity_message_body reopen_ui error".split(separator: " ").map(String.init)))
    for json in ["{", "{\"op\":\"state\"", "{\"op\":7}", "{\"op\":\"unknown\"}", "{\"op\":\"activity_message\"}"] {
        try expect((try? JSONDecoder().decode(IncomingFrame.self, from: Data(json.utf8))) == nil, json)
    }
    let broken = try frame("state", ["hubs": [0], "listeners": [], "request_id": "save", "committed": true])
    try expect(broken.frame == nil && broken.receipt.committed == true && broken.receipt.request_id == "save")
    let large = String(repeating: "x", count: OutboundRequest.requestLimit + 1)
    guard case .activityMessage(let message) = try frame("activity_message", ["message": large]).frame else {
        throw TestFailure(description: "large inbound frame")
    }
    try expect(message == large)
}

private func realChannelTestCorrelation(_ path: String) throws {
    let lines = try Data(contentsOf: URL(fileURLWithPath: path)).split(separator: 10)
    try expect(lines.count == 4, "Expected two original mailbox frames per typed ID")
    let frames = try lines.map { try JSONDecoder().decode(IncomingFrame.Envelope.self, from: Data($0)) }
    let previewIDs = [frames[0].receipt.requestIdentity, frames[2].receipt.requestIdentity]
    let finalIDs = [frames[1].receipt.requestIdentity, frames[3].receipt.requestIdentity]
    let numeric = try JSONDecoder().decode(RequestIdentity.self, from: Data("9".utf8))
    try expect(previewIDs == [numeric, RequestIdentity("9")] && finalIDs == previewIDs)
    var previews: [ChannelTestCorrelation] = []
    var finals: [(ReceiptEnvelope, SettingsPayload)] = []
    for index in [0, 2] {
        let preview = frames[index], final = frames[index + 1]
        guard case .channelTestResult = preview.frame, case .settings(let readback) = final.frame,
              let settings = readback.settings, let correlation = ChannelTestCorrelation(preview: preview.receipt) else {
            throw TestFailure(description: "Expected a real Test receipt followed by its Settings inventory diagnostic")
        }
        try expect(preview.receipt.ok == true && preview.receipt.committed == true && final.receipt.committed == true)
        try expect(settings.channel_inventory_status == .error && settings.channels?.first?.can_test == false)
        previews.append(correlation)
        finals.append((final.receipt, settings))
    }
    for (i, preview) in previews.enumerated() {
        for (j, final) in finals.enumerated() {
            let failure = preview.inventoryFailure(final: final.0, settings: final.1)
            let expected = ChannelInventoryFailure(message: "Hub internal error", testRequestID: preview.request)
            try expect(failure == (i == j ? expected : nil), "Test inventory diagnostic crossed typed IDs: \(i) → \(j)")
        }
    }
}

@MainActor
private func roundTrip(_ request: OutboundRequest) throws -> [String: Any] {
    let pipe = Pipe()
    let transport = Transport(output: pipe.fileHandleForWriting)
    transport.write(try request.prepare())
    guard let line = pipe.fileHandleForReading.availableData.split(separator: 10).first,
          let json = try JSONSerialization.jsonObject(with: line) as? [String: Any] else {
        throw TestFailure(description: "outbound encoding")
    }
    return json
}

@MainActor
private func outboundFrames() throws {
    let expected = """
    ack_signals approval_decide channel_cancel_pair channel_pair channel_save channel_test channel_toggle channel_unpair
    check_for_updates clear_activity_history clear_activity_history_protected close_directory close_menu close_settings
    confirm_staged_restart control copy_activity_message disconnect_human_channel export_hub_invite hub_action human_inbox_update
    install_update listen_session management_policy mark_activity_read open_directory open_menu open_settings paste_hub_invite
    query_directory quit read_activity_message record_directory_reference refresh_available rename_session reopen_ack
    save_hub_service send_signal session_grants set_auto_listen set_global_shortcut set_host_hub set_device_host_name set_host_name set_human_device
    set_launch_at_login set_listen_mode set_scope setup_apply setup_disconnect_all setup_remove_app setup_remove_hub
    setup_reorder_hub setup_save_hub setup_set_default_hub setup_toggle_hub unlisten_all unlisten_session
    """.split(whereSeparator: \.isWhitespace).map(String.init)
    try expect(expected.count == 58 && OutboundOp.allCases.map(\.rawValue) == expected)
    for op in OutboundOp.allCases {
        let fields: [String: Any] = switch op {
        case .sendSignal: ["message": "Hello\nWorld"]
        case .markActivityRead, .clearActivityHistoryProtected: [:]
        case .setHumanDevice: ["attach": true, "expected_authority": authorityFields, "expected_binding": NSNull()]
        case .setDeviceHostName: ["hub": "work", "host_id": "desktop", "host_name": "Studio", "expected_authority": authorityFields]
        default: ["hub": "work"]
        }
        let request: OutboundRequest
        if op == .markActivityRead || op == .clearActivityHistoryProtected {
            let proof = try decode(ProtectedActivityBulk.self, ["version": 1, "mark_read_snapshot": "mark", "clear_history_snapshot": "clear"])
            guard let protected = OutboundRequest.activityBulk(op == .markActivityRead ? .markRead : .clearHistory,
                                                               proof: proof, fields: [:]) else {
                throw TestFailure(description: "Missing bulk request")
            }
            request = protected
        } else { request = .init(op, fields: fields) }
        let decoded = try roundTrip(request)
        try expect(decoded["op"] as? String == op.rawValue, op.rawValue)
        for (key, value) in fields {
            try expect((decoded[key] as? NSObject) == (value as? NSObject), "\(op.rawValue).\(key)")
        }
    }

    let prefix = "{\"blob\":\"\",\"op\":\"open_menu\"}".utf8.count
    let limit = OutboundRequest.requestLimit
    let exact = OutboundRequest(.openMenu, fields: ["blob": String(repeating: "x", count: limit - prefix)])
    _ = try exact.prepare()
    var oversized = exact
    oversized.fields["blob"] = String(repeating: "x", count: limit - prefix + 1)
    do { _ = try oversized.prepare(); throw TestFailure(description: "oversized request admitted") }
    catch OutboundRequest.EncodingError.requestTooLarge {}

    var text = String(repeating: "a\u{301}", count: 32_768)
    try expect(text.count == 32_768 && text.unicodeScalars.count == 65_536)
    _ = try OutboundRequest(.sendSignal, fields: ["message": text]).prepare()
    text += "é"
    do { _ = try OutboundRequest(.sendSignal, fields: ["message": text]).prepare(); throw TestFailure(description: "oversized input admitted") }
    catch OutboundRequest.EncodingError.messageTooLong {}

    let authority = try decode(ChannelAuthority.self, authorityFields)
    let attach = try roundTrip(.setHumanDevice(hub: "work", attach: true, authority: authority, binding: .absent))
    try expect(attach["expected_binding"] is NSNull)
    do {
        _ = try OutboundRequest(.setHumanDevice, fields: ["attach": true, "expected_authority": authorityFields]).prepare()
        throw TestFailure(description: "missing binding substituted a default")
    } catch OutboundRequest.EncodingError.missingBindingReview {}
    let binding = LocalBinding(listener_id: "inbox", generation: 9, status: "active", revision: "r1")
    let detach = try roundTrip(.setHumanDevice(hub: "work", attach: false, authority: authority, binding: .binding(binding)))
    try expect((detach["expected_binding"] as? [String: Any])?["revision"] as? String == "r1")

    for version in [0, 1, 2] {
        let proof = try decode(ProtectedActivityBulk.self, ["version": version, "mark_read_snapshot": "mark", "clear_history_snapshot": ""])
        let mark = OutboundRequest.activityBulk(.markRead, proof: proof, fields: ["activity_snapshot": "old"])
        let wire = try mark.map(roundTrip)
        try expect(wire?["activity_snapshot"] as? String == (version == 1 ? "mark" : nil))
        try expect(OutboundRequest.activityBulk(.clearHistory, proof: proof, fields: [:]) == nil)
    }
    let clear = try decode(ProtectedActivityBulk.self, ["version": 1, "clear_history_snapshot": "clear"])
    try expect(OutboundRequest.activityBulk(.clearHistory, proof: clear, fields: [:])?.op == .clearActivityHistoryProtected)
    try expect(OutboundRequest.activityBulk(.markRead, proof: clear, fields: [:]) == nil)
    do {
        _ = try OutboundRequest(.clearActivityHistoryProtected, fields: ["activity_snapshot": "legacy"]).prepare()
        throw TestFailure(description: "legacy bulk token admitted")
    } catch OutboundRequest.EncodingError.missingBulkToken {}
}

@MainActor
private func transportStream() throws {
    let input = Pipe()
    let output = Pipe()
    let transport = Transport(output: output.fileHandleForWriting)
    var seen: [String] = []
    var eof = false
    let text = String(repeating: "😀", count: 270_000)
    let burst = (0..<20).map { "{\"op\":\"state\",\"request_id\":\"\($0)\"}\n" }.joined()
    let batch = Data(("{broken}\n" + burst + "{\"op\":\"activity_message\",\"message\":\"" + text + "\"}\n" +
                      "{\"op\":\"settings\",\"request_id\":\"projection-loss\",\"settings\":[] }\n" +
                      "{\"op\":\"state\",\"request_id\":\"trailing\"}").utf8)
    transport.start(fd: input.fileHandleForReading.fileDescriptor) { envelope, _ in
        if case .activityMessage(let delivered) = envelope.frame, delivered == text { seen.append("large") }
        else if let id = envelope.receipt.request_id { seen.append(id) }
    } onEOF: {
        eof = true
        CFRunLoopStop(CFRunLoopGetMain())
    }
    DispatchQueue.global().async {
        let handle = input.fileHandleForWriting
        try? handle.write(contentsOf: batch)
        try? handle.close()
    }
    let deadline = Date().addingTimeInterval(1)
    while !eof && Date() < deadline {
        _ = RunLoop.main.run(mode: .default, before: deadline)
    }
    try expect(eof && seen == (0..<20).map(String.init) + ["large", "projection-loss"], "stream order and clean EOF")
    try output.fileHandleForWriting.close()
    try expect(output.fileHandleForReading.readDataToEndOfFile().isEmpty, "EOF wrote a response")
}

@MainActor
private func transportReopenBackpressure() throws {
    let input = Pipe(), output = Pipe()
    let inputWriter = input.fileHandleForWriting, inputReader = input.fileHandleForReading
    let outputReader = output.fileHandleForReading, outputWriter = output.fileHandleForWriting
    defer {
        for handle in [inputWriter, inputReader, outputReader, outputWriter] { try? handle.close() }
    }
    // Only the test's endpoints are nonblocking. The production writer must
    // remain blocked on the real pipe until the test releases it.
    let inFD = inputWriter.fileDescriptor, outFD = outputReader.fileDescriptor
    for fd in [inFD, outFD] {
        try expect(fcntl(fd, F_SETFL, O_NONBLOCK) == 0, "Could not make test endpoint nonblocking")
    }

    func runUntil(_ stage: String, _ ready: () throws -> Bool) throws {
        let limit = DispatchTime.now() + .milliseconds(900)
        while DispatchTime.now() < limit {
            if try ready() { return }
            _ = RunLoop.main.run(mode: .default, before: Date() + 0.005)
        }
        throw TestFailure(description: "Timed out: \(stage)")
    }
    func line(_ fields: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: fields, options: [.sortedKeys]) + Data([10])
    }
    func queuedBytes() throws -> Int {
        // Darwin reports the pipe's buffered byte count as its stat size.
        var status = stat()
        try expect(fstat(outFD, &status) == 0, "Could not inspect output pipe")
        return Int(status.st_size)
    }

    let marker = "blocked-eof-ack-"
    let id = marker + String(repeating: "x", count: OutboundRequest.requestLimit / 2)
    let generation: UInt64 = 7
    let ack = try line(["op": "reopen_ack", "reopen_id": id, "ui_generation": generation])
    let prefix = Data("{\"op\":\"reopen_ack\",\"reopen_id\":\"\(marker)".utf8)
    let barrierID = "after-reopen-write"
    let barrier = try OutboundRequest(.openMenu, fields: ["request_id": barrierID]).prepare()
    let expected = try ack + line(["op": "open_menu", "request_id": barrierID])
    let transport = Transport(output: outputWriter)
    let app = AppStore(transport: transport)
    var reopenDeadlines: [DispatchTime] = [], exits: [Bool] = []
    app.onReopen = { reopenDeadlines.append($0) }
    app.onExit = { exits.append($0) }
    app.start(fd: inputReader.fileDescriptor)

    func sendReopen(_ id: String, generation: UInt64, before deadline: DispatchTime) throws {
        let frame = try line(["op": "reopen_ui", "reopen_id": id, "ui_generation": generation,
                              "deadline_uptime_ns": deadline.uptimeNanoseconds])
        var sent = 0
        try runUntil("write reopen frame to stdin") {
            let n = frame.withUnsafeBytes { Darwin.write(inFD, $0.baseAddress! + sent, $0.count - sent) }
            if n > 0 { sent += n }
            else { try expect(n < 0 && (errno == EAGAIN || errno == EINTR), "Reopen input write failed") }
            return sent == frame.count
        }
    }
    func partialACK(_ prefix: Data, ackSize: Int) throws -> (Data, Int) {
        try runUntil("partial reopen ACK") { try queuedBytes() > prefix.count }
        // Read only enough to identify the ACK. POLLOUT must still be absent:
        // Darwin cannot accept a PIPE_BUF write, let alone this ACK's remainder.
        var observed = Data(count: prefix.count)
        let n = observed.withUnsafeMutableBytes { Darwin.read(outFD, $0.baseAddress, $0.count) }
        try expect(n == prefix.count && observed == prefix, "Queued output was not the distinguished reopen ACK")
        let queued = try queuedBytes()
        var writer = pollfd(fd: outputWriter.fileDescriptor, events: Int16(POLLOUT), revents: 0)
        try expect(poll(&writer, 1, 0) == 0 && queued > 0 && prefix.count + queued + Int(PIPE_BUF) < ackSize,
                   "The ACK must be incomplete and unable to fit")
        return (observed, queued)
    }
    var chunk = [UInt8](repeating: 0, count: 8192)
    func drain(_ observed: inout Data, expected: Data, stage: String, settled: () -> Bool) throws {
        try runUntil(stage) {
            while observed.count <= expected.count {
                let length = min(chunk.count, expected.count + 1 - observed.count)
                let n = Darwin.read(outFD, &chunk, length)
                if n > 0 { observed.append(contentsOf: chunk.prefix(n)) }
                else if n < 0 && errno == EINTR { continue }
                else {
                    try expect(n < 0 && errno == EAGAIN, "Output closed or failed before writer teardown")
                    break
                }
            }
            try expect(observed.count <= expected.count, "Unexpected extra output after ACK")
            return observed.count == expected.count && settled()
        }
    }

    do {
        let expiryMarker = "blocked-expiry-ack-"
        let expiryID = expiryMarker + String(repeating: "x", count: OutboundRequest.requestLimit / 2)
        let expiryAck = try line(["op": "reopen_ack", "reopen_id": expiryID, "ui_generation": generation])
        let expiryPrefix = Data("{\"op\":\"reopen_ack\",\"reopen_id\":\"\(expiryMarker)".utf8)
        let barrierBytes = try line(["op": "open_menu", "request_id": barrierID])
        let expires = DispatchTime.now() + .milliseconds(500)
        try sendReopen(expiryID, generation: generation, before: expires)
        var expiredOutput = try partialACK(expiryPrefix, ackSize: expiryAck.count).0
        try expect(DispatchTime.now() < expires && exits.isEmpty && reopenDeadlines.isEmpty,
                   "The ACK must start while eligible without reopening before the write completes")
        try runUntil("reopen expiry with the input pipe still open") { DispatchTime.now() >= expires }
        let bufferedAtExpiry = try queuedBytes()
        try expect(exits.isEmpty && reopenDeadlines.isEmpty && bufferedAtExpiry > 0 &&
                   expiredOutput.count + bufferedAtExpiry < expiryAck.count, "The ACK must still be blocked at expiry, without EOF")

        var expiryBarrierWritten = false
        transport.write(barrier, onWritten: { expiryBarrierWritten = true })
        let expiredExpected = expiryAck + barrierBytes
        try drain(&expiredOutput, expected: expiredExpected, stage: "drain expired ACK and writer barrier") { expiryBarrierWritten }
        try expect(expiredOutput == expiredExpected && exits.isEmpty && reopenDeadlines.isEmpty,
                   "Completing the ACK after expiry must not reopen or close the connection")

        let freshID = "fresh-after-expiry"
        let freshGeneration = generation + 1
        let freshAck = try line(["op": "reopen_ack", "reopen_id": freshID, "ui_generation": freshGeneration])
        let freshUntil = DispatchTime.now() + .milliseconds(900)
        try sendReopen(freshID, generation: freshGeneration, before: freshUntil)
        var freshOutput = Data()
        try drain(&freshOutput, expected: freshAck, stage: "fresh reopen on the same connection") { !reopenDeadlines.isEmpty }
        try expect(freshOutput == freshAck && exits.isEmpty && reopenDeadlines == [freshUntil],
                   "Only the fresh request may reopen on this connection")
        print("ACK partial at expiry: \(expiryPrefix.count + bufferedAtExpiry)/\(expiryAck.count) bytes; full ACK drained without reopening; fresh ACK and reopen verified on the same connection")

        let liveUntil = DispatchTime.now() + .seconds(15)
        try sendReopen(id, generation: generation, before: liveUntil)
        let (initialOutput, queued) = try partialACK(prefix, ackSize: ack.count)
        var observed = initialOutput
        try expect(exits.isEmpty && reopenDeadlines == [freshUntil] && DispatchTime.now() < liveUntil)
        try inputWriter.close()
        try runUntil("EOF with ACK still blocked") { !exits.isEmpty }
        let atEOF = try queuedBytes()
        try expect(exits == [false] && reopenDeadlines == [freshUntil] && atEOF >= queued && prefix.count + atEOF < ack.count,
                   "EOF must exit once without reopening or draining the ACK")

        // A later real write on the serial writer queue posts its main-loop
        // callback after the ACK's callback. Wait for it before the ACK expires.
        var barrierWritten = false
        transport.write(barrier, onWritten: { barrierWritten = true })
        try drain(&observed, expected: expected, stage: "drain ACK and settle writer on the main run loop") { barrierWritten }
        try expect(DispatchTime.now() < liveUntil, "Writer barrier must give the reopen callback a chance before expiry")
        try expect(exits == [false] && reopenDeadlines == [freshUntil], "Late writer completion reopened or exited again")
        try expect(observed == expected, "Wrong ACK bytes, ID, generation, or writer barrier")
        try outputWriter.close()
        try expect(Darwin.read(outFD, &chunk, 1) == 0, "Expected clean output EOF")
        print("ACK partial at EOF: \(prefix.count + atEOF)/\(ack.count) bytes (\(prefix.count) read); full ACK verified, generation \(generation), exits \(exits.count), no additional reopen, writer barrier before expiry")
    } catch {
        // Release a stuck read/write without leaving an in-process worker behind.
        try? inputWriter.close()
        try? outputReader.close()
        let original = error
        let inputCleanup = Result { try runUntil("cleanup input EOF") { !exits.isEmpty } }
        var settled = false
        transport.write(barrier, onWritten: { settled = true }, onFailure: { _ in settled = true })
        let outputCleanup = Result { try runUntil("cleanup writer queue") { settled } }
        let cleanupErrors = [inputCleanup, outputCleanup].compactMap { result -> String? in
            if case .failure(let error) = result { return String(describing: error) }
            return nil
        }
        if !cleanupErrors.isEmpty {
            throw TestFailure(description: "\(original); \(cleanupErrors.joined(separator: "; "))")
        }
        throw original
    }
}

@MainActor
private func receiptSettlement() throws {
    var now = Date(timeIntervalSince1970: 1_000)
    let tracker = ReceiptTracker { now }
    func register(_ id: String) throws {
        _ = try tracker.prepare(.init(.setHostName, fields: ["request_id": id, "host_name": "desktop"]))
    }
    for (op, fields, outcome): (String, [String: Any], ReceiptTracker.Outcome) in [
        ("state", ["ok": true, "committed": true], .committed),
        ("error", ["ok": false, "committed": false, "error_code": "INVALID_INPUT"], .failed),
        ("state", ["ok": false, "committed": false, "outcome_unknown": true], .unknown),
        ("state", ["ok": true, "committed": true, "authority_changed": true], .authorityChanged)
    ] {
        try register("one")
        try expect(tracker.receive(try frame("state", ["request_id": "one", "ok": true, "hubs": [], "listeners": []])) == nil)
        try expect(tracker.isPending("one"))
        var values = fields
        values["request_id"] = "one"
        values["source_op"] = "set_host_name"
        values["warning"] = "refresh"
        let settlement = try tracker.receive(frame(op, values))
        try expect(settlement?.outcome == outcome && settlement?.followUp == ReceiptTracker.FollowUp.none)
        try expect(settlement?.receipt?.advisoryText == "refresh" && !tracker.isPending("one"))
        if outcome == .failed { try expect(settlement?.receipt?.error_code == .invalidInput) }
    }
    try register("timeout")
    now += 119.999
    try expect(tracker.expire().isEmpty && tracker.isPending("timeout"))
    now = Date(timeIntervalSince1970: 1_120)
    let expired = tracker.expire()
    try expect(expired.map(\.requestID) == ["timeout"] && expired.first?.outcome == .unknown &&
               expired.first?.followUp == ReceiptTracker.FollowUp.none)
    try expect(tracker.expire().isEmpty && tracker.nextDeadline == nil)
    let tooLarge = OutboundRequest(.openMenu, fields: ["request_id": "oversize", "message": String(repeating: "x", count: 1_048_576)])
    do { _ = try tracker.prepare(tooLarge); throw TestFailure(description: "oversized control registered") }
    catch OutboundRequest.EncodingError.requestTooLarge {}
    try expect(!tracker.isPending("oversize"))
}

@MainActor
private func authorityFences() throws {
    let tracker = ReceiptTracker()
    let local = LocalBinding(listener_id: "inbox", generation: 1, status: "active", revision: "b1")
    let target = ControlFence.Target(binding: .present(local), node: .init(wrappedValue: "node"), listener: .init(wrappedValue: "inbox"),
                                     device: .init(wrappedValue: "host"), deviceIncarnation: .init(wrappedValue: "incarnation"),
                                     channel: .init(wrappedValue: "inbox"), service: .init(wrappedValue: "service"),
                                     serviceGeneration: .init(wrappedValue: "sg1"), bindingRevision: .init(wrappedValue: "br1"),
                                     controlRevision: 7, enrollmentRevision: 4)
    let owner = try hub()
    let fence = ControlFence(owner, target: target)
    let request = OutboundRequest(.channelSave, fields: ["hub": "work", "request_id": "save", "channel_id": "inbox",
                                                         "expected_authority": authorityFields])
    _ = try tracker.prepare(request, fence: fence)
    let base: [String: Any] = ["request_id": "save", "source_op": "channel_save", "ok": true, "committed": true,
                               "target": ["hub": "work", "channel_id": "inbox"], "receipt_authority": authorityFields]
    let settled = try frame("settings", base)
    for (key, changed): (String, Any) in [("hub", "cloud"), ("endpoint", "https://example.com"), ("auth_mode", "token"),
                                         ("principal_id", "bob"), ("epoch", 4), ("instance", "slot-two")] {
        var receipt = base
        receipt["receipt_authority"] = authorityFields.merging([key: changed]) { _, replacement in replacement }
        try expect(tracker.receive(try frame("settings", receipt), currentFence: fence) == nil, key)
    }
    for changed: ControlFence.Target in [
        changedTarget(target, \.binding, .absent), changedTarget(target, \.node, nil), changedTarget(target, \.listener, nil),
        changedTarget(target, \.device, nil), changedTarget(target, \.deviceIncarnation, nil), changedTarget(target, \.channel, nil),
        changedTarget(target, \.service, nil), changedTarget(target, \.serviceGeneration, nil), changedTarget(target, \.bindingRevision, nil),
        changedTarget(target, \.controlRevision, 8), changedTarget(target, \.enrollmentRevision, 5)
    ] {
        try expect(tracker.receive(settled, currentFence: .init(owner, target: changed)) == nil)
    }
    try expect(tracker.receive(settled, currentFence: .init(try hub(["profile_generation": "other"]), target: target)) == nil)
    try expect(tracker.receive(try frame("settings", base.merging(["channel": "wrong"]) { _, new in new }), currentFence: fence) == nil)
    try expect(tracker.receive(try frame("settings", base.merging(["receipt_authority": NSNull()]) { _, new in new }), currentFence: fence) == nil)
    try expect(tracker.receive(settled, currentFence: fence)?.outcome == .committed)

    _ = try tracker.prepare(request, fence: fence)
    var change = base
    change["authority_changed"] = true
    change["receipt_authority"] = NSNull()
    try expect(tracker.receive(try frame("settings", change)) == nil)
    change["origin_authority"] = authorityFields
    try expect(tracker.receive(try frame("settings", change))?.outcome == .authorityChanged)

    _ = try tracker.prepare(.init(.channelPair, fields: request.fields), fence: fence)
    let provisional = ["request_id": "save", "channel_id": "inbox", "code": "123456", "receipt_authority": authorityFields] as [String: Any]
    try expect(tracker.receive(try frame("pair_code", provisional), currentFence: fence) == nil && tracker.isPending("save"))
    let final = base.merging(["source_op": "channel_pair"]) { _, new in new }
    try expect(tracker.receive(try frame("settings", final), currentFence: fence)?.outcome == .committed)
}

private func changedTarget<T>(_ base: ControlFence.Target, _ field: WritableKeyPath<ControlFence.Target, T>, _ value: T) -> ControlFence.Target {
    var changed = base
    changed[keyPath: field] = value
    return changed
}

@MainActor
private func directoryRecovery() throws {
    let tracker = ReceiptTracker()
    let scope = DirectoryQueryAttempt.Scope(visit: 1, revision: 3)
    func register(_ id: String, scope: DirectoryQueryAttempt.Scope = .init(visit: 1, revision: 3)) throws {
        _ = try tracker.prepare(.init(.queryDirectory, fields: ["request_id": id]), directory: scope)
    }
    try register("old")
    try register("one")
    try expect(!tracker.isPending("old") && tracker.directoryAttempt.querySeq == 2)
    let broken = try frame("directory", ["request_id": "one", "peers": [0]])
    try expect(tracker.receive(broken, currentDirectory: .init(visit: 2, revision: 3)) == nil)
    try expect(tracker.receive(broken, currentDirectory: scope)?.followUp == .retryDirectory(scope))
    try register("two")
    try expect(tracker.receive(try frame("directory", ["request_id": "two"]), currentDirectory: scope)?.followUp == ReceiptTracker.FollowUp.none)
    let next = DirectoryQueryAttempt.Scope(visit: 2, revision: 3)
    try register("three", scope: next)
    try expect(tracker.receive(try frame("directory", ["request_id": "three"]), currentDirectory: next)?.followUp == .retryDirectory(next))
    try register("four", scope: next)
    try expect(tracker.receive(try frame("directory", ["request_id": "four", "peers": []]), currentDirectory: next)?.outcome == .accepted)
    try expect(tracker.directoryAttempt.canProject("four"))
}

@MainActor
private func composerProtection() throws {
    let fence = ControlFence(try hub())
    let pin = ComposerAttempts.Pin(editor: UUID(), authority: fence, target: "work:bob", origin: .directory)
    var draft: ComposerAttempts.Draft? = .init(pin: pin)
    var attempts = ComposerAttempts()
    let start = Date(timeIntervalSince1970: 1_000)
    attempts.edit(&draft!, text: "  Review\n")
    let first = try attempts.prepare(&draft!, current: fence, supportsLookup: true, requestID: "first", now: start)
    let publish = try writeAndRead(first)
    try expect(publish["message"] as? String == "Review" && publish["reconcile_only"] == nil)
    try expect(attempts.expire(draft: draft, now: start + 119) == nil)
    let timeout = attempts.expire(draft: draft, now: start + 120)
    try expect(timeout?.outcome == .unknown && timeout?.ownsDraft == true && attempts.pending == nil)
    attempts.edit(&draft!, text: "Another message")
    attempts.edit(&draft!, text: "Review")
    let lookup = try writeAndRead(attempts.prepare(&draft!, current: fence, supportsLookup: true, requestID: "lookup", now: start + 1_799))
    try expect(lookup["reconcile_only"] as? Bool == true && lookup["idempotency_key"] as? String == publish["idempotency_key"] as? String)
    try expect(attempts.loseTransport(for: "lookup", draft: draft)?.outcome == .unknown)
    attempts.edit(&draft!, text: "Different")
    attempts.edit(&draft!, text: "Review")
    do {
        _ = try attempts.prepare(&draft!, current: fence, supportsLookup: true, now: start + 1_800)
        throw TestFailure(description: "lookup extended publication window")
    } catch ComposerAttempts.AdmissionError.protectionExpired {}
    let olderReply = try frame("composer_result", ["request_id": "first", "ok": true, "committed": true,
                                                    "hub": "work", "signal_id": "work:accepted", "receipt_authority": authorityFields]).receipt
    // A prior publication can resolve a newer lookup, but cannot modify another draft.
    attempts.edit(&draft!, text: "A different draft")
    let accepted = attempts.receive(olderReply, current: fence, draft: &draft)
    try expect(accepted?.outcome == .accepted && accepted?.ownsDraft == false && accepted?.publication?.reference.scopedID == "work:accepted")
    try expect(draft?.text == "A different draft")
    let next = try writeAndRead(attempts.prepare(&draft!, current: fence, supportsLookup: true, requestID: "new", now: start + 1_921))
    try expect(next["reconcile_only"] == nil && next["idempotency_key"] as? String != publish["idempotency_key"] as? String)
    let passive = try frame("state", ["request_id": "new", "ok": true, "committed": true]).receipt
    try expect(attempts.receive(passive, current: fence, draft: &draft) == nil && attempts.pending == "new")

    let row = try decode(ActivityItem.self, ["hub": "work", "listener_id": "recipient", "signal_id": "original", "seq": 17,
        "from_user": "alice", "from_host_name": "desktop", "target_harness": "agent", "target_title": "Review",
        "message": "Original", "created_at": "2030-01-01T00:00:00Z", "unread": false, "outbound": true])
    let origins: [ComposerAttempts.Pin.Origin] = [.directory, .reply(row.activityIdentity, rowGeneration: nil), .followUp(.init(row))]
    for origin in origins {
        var machine = ComposerAttempts()
        var intent = ComposerAttempts.Draft(pin: .init(editor: UUID(), authority: fence, target: "work:bob", origin: origin))
        machine.edit(&intent, text: "New message")
        let wire = try writeAndRead(machine.prepare(&intent, current: fence, supportsLookup: true, now: start))
        switch origin {
        case .reply:
            try expect(wire["in_reply_to"] as? String == "work:original" && wire["parent_seq"] as? Int == 17)
        case .directory, .followUp:
            try expect(wire["in_reply_to"] == nil && wire["parent_seq"] == nil)
        }
        try expect(origin.belongs(to: .init(row)) == (origin == .followUp(.init(row))))
    }
}

@MainActor
private func writeAndRead(_ request: OutboundRequest.Prepared) throws -> [String: Any] {
    let pipe = Pipe()
    Transport(output: pipe.fileHandleForWriting).write(request)
    return try JSONSerialization.jsonObject(with: pipe.fileHandleForReading.availableData) as? [String: Any] ?? [:]
}

@MainActor
private func managementModels() throws {
    let hub = try hub()
    let authority = try decode(ChannelAuthority.self, authorityFields)
    let status = try decode(DeviceControlStatus.self, ["host_id": "desktop", "device_incarnation": "generation-2",
        "affected_enrollments": [["listener_id": "b", "stamp": "first"], ["listener_id": "a", "stamp": "second"]],
        "desired_auto_listen": true, "desired_revision": 4, "stop_all_revision": 7, "applied_revision": 3, "attempted_revision": 3,
        "supports_remote_management": true, "supports_policy_cas": true])
    guard let action = DeviceStopSnapshot.remote(authority: authority, status: status)?.remoteAction else {
        throw TestFailure(description: "stop pre-image")
    }
    let encoded = try roundTrip(action)
    let expected = encoded["expected_stop"] as? [String: Any]
    try expect(encoded["expected_revision"] as? Int == 7 && expected?["stop_all_revision"] as? Int == 7)
    try expect(expected?["device_incarnation"] as? String == "generation-2" && expected?["auto_listen"] as? Bool == true)
    try expect((expected?["affected_enrollments"] as? [[String: String]])?.map { $0["listener_id"] } == ["a", "b"])

    func offer(_ id: String) throws -> ManagementApproval {
        try decode(ManagementApproval.self, ["hub": "work", "hub_authority": authorityFields,
            "command": ["kind": "node", "action": "rename", "listener_id": "listener", "title": "Review"],
            "target": ["kind": "node", "listener_id": "listener", "revision": 1], "consequence": "Rename on this Hub only.",
            "settlement": ["approval_id": id, "decision_status": "pending", "execution_status": "not_executed",
                           "grant_status": "unchanged", "expires_at_ms": 70_000]])
    }
    let first = try offer("id-\u{e9}")
    let second = try offer("id-e\u{301}")
    var approvals = ApprovalProjection()
    let now = Date(timeIntervalSince1970: 20)
    approvals.apply(pending: [first, second], recent: nil, observedAuthorities: [authority], hubs: [hub], now: now)
    try expect(first.id != second.id && approvals.pending(at: now).count == 2)
    try expect(approvals.beginSubmit(first, now: now) && approvals.pending(at: now).map(\.id) == [second.id])
    try expect(!approvals.beginSubmit(second, now: now + 50))
    let statusApproved = try decode(SettlementStatus.self, ["approval_id": first.settlement.approval_id,
        "decision_status": "approved", "execution_status": "superseded", "grant_status": "unchanged", "expires_at_ms": 70_000])
    var staleAuthority = authority
    staleAuthority.instance = "other"
    approvals.settle(statusApproved, authority: staleAuthority)
    try expect(approvals.recent.isEmpty)
    approvals.settle(statusApproved, authority: authority)
    try expect(approvals.recent.first?.settlement.execution_status == .superseded && approvals.pending(at: now).map(\.id) == [second.id])
}

@MainActor
private func nativeHelpers() throws {
    try expect(GlobalHotKey.Binding.standard.title == "⌃⌥K")
    try expect(try GlobalHotKey.Binding(keyCode: 0, modifiers: UInt32(cmdKey | shiftKey)).title == "⇧⌘A")
    for (key, flags, logical, reason): (UInt32, UInt32, String?, GlobalHotKey.Binding.Rejection) in [
        (40, UInt32(cmdKey), nil, .reservedDirectoryShortcut), (0, UInt32(cmdKey), "k", .reservedDirectoryShortcut),
        (0, UInt32(shiftKey), nil, .invalidKey), (0, UInt32(cmdKey) | 1, nil, .invalidKey), (65_536, UInt32(cmdKey), nil, .invalidKey)
    ] {
        do { _ = try GlobalHotKey.Binding(keyCode: key, modifiers: flags, charactersIgnoringModifiers: logical) }
        catch { try expect(error == reason); continue }
        throw TestFailure(description: "invalid shortcut accepted")
    }
    try expect(shortcutKeyLabel(keyCode: 40, layoutCharacters: "中") == "K")
    let external = CGRect(x: -1_500, y: -200, width: 1_400, height: 1_000)
    try expect(upperThirdWindowFrame(size: CGSize(width: 400, height: 200), visibleFrame: external) == CGRect(x: -1_000, y: 320, width: 400, height: 200))
    try expect(upperThirdWindowFrame(size: CGSize(width: 2_000, height: 2_000), visibleFrame: external) == external)
    try expect(upperThirdWindowFrame(size: CGSize(width: 600, height: 900), visibleFrame: external).maxY == external.maxY)
    for url in ["http://id.example.com", "file:///tmp/file", "https:///", "https://bob@id.example.com/", "https://bob:pass@id.example.com/"] {
        try expect(safeHTTPSURL(url) == nil, url)
    }
    try expect(safeHTTPSURL("https://id.example.com/path")?.path == "/path")
    let releases = URL(string: "https://id.example.com/acme/service/releases")!
    let release = releases.appendingPathComponent("tag/v1.2.3")
    try expect(validatedReleaseURL(release.absoluteString, releases: releases) == release)
    for raw in ["https://example.com/acme/service/releases/tag/v1.2.3", "https://id.example.com/acme/service/releases/../other",
                "https://id.example.com/acme/service/releases/%2e%2e/other", "https://id.example.com:9010/acme/service/releases/latest",
                "https://id.example.com/acme/service/releases-lookalike/x"] {
        try expect(validatedReleaseURL(raw, releases: releases) == releases, raw)
    }
    try expect(compactHomePath("/home/alice/work", home: "/home/alice") == "~/work")
    try expect(compactHomePath("/home/alice-other/work", home: "/home/alice") == "/home/alice-other/work")
    try expect(workspaceLocation(repo: "acme/service", branch: "feature/intent", cwd: "/unused") == "acme/service @ feature/intent")
    try expect(workspaceLocation(repo: nil, branch: "feature/intent", cwd: NSHomeDirectory() + "/project") == "~/project · feature/intent")
    try expect(deviceDisplayName("Studio.LOCAL") == "Studio" && deviceDisplayName("Studio.local.example") == "Studio.local.example")
    try expect(deviceTitleWithSuffix("Studio", id: .init(wrappedValue: "00000000-1111-1111-1111-abcde07fb123"), collides: true) == "Studio · e07fb123")
    try expect(preferredCopyAddress(copy: "work:canonical", display: "@alice") == "work:canonical")
    try expect(preferredCopyAddress(copy: nil, display: "@alice") == "@alice")
    try expect(SessionPresentation.title(projected: " ", raw: "", useAppTitle: false, appName: "Agent") == "Agent")
    for title in [nil, "", "Agent", "agent-cli"] {
        let label = SessionPresentation.sessionTitle(raw: title, appName: "Agent", harness: "agent-cli",
                                                     id: "c_abcd000000000000", address: "alice/agent#3456")
        try expect(label == "Agent session #3456")
    }
    try expect(SessionPresentation.sessionTitle(raw: "Agent", appName: "Agent", harness: "agent-cli",
                                                id: "untitled-1234", custom: true) == "Agent")
    try expect(SessionPresentation.sessionTitle(raw: "", appName: nil, harness: "agent", id: "untitled-1234") == "Session #1234")
    try expect(ApprovalHeadline.requester("Review\nagent") == "Review agent")
    for id in ["cf203450-dad1-47b8-8c5a-bc0551801d47", "0194C1C7-CF28-7E51-9F39-B8ACFE407303", "c_e8df691dbd0116a3"] {
        try expect(ApprovalHeadline.requester(" \(id) ") == nil && ApprovalHeadline.requester("Agent \(id)") == nil)
    }
    let labels: [SessionPresentation.Label] = [
        .init(title: "Agent", about: "Current review", branch: nil, address: "alice/agent#1a2b", listenerID: "c_1a2b000000000000"),
        .init(title: "agent", about: nil, branch: "release", address: "work:alice/agent#2c3d", listenerID: "c_2c3d000000000000"),
        .init(title: "Agent", about: "Shared", branch: nil, address: "work:alice/agent#34561234", listenerID: "c_3456123400000000"),
        .init(title: "Agent", about: "Shared", branch: nil, address: "alice/agent#4e5f", listenerID: "c_4e5f000000000000"),
        .init(title: "One other", about: nil, branch: nil, address: "alice/agent#5a6b", listenerID: "c_5a6b000000000000")
    ]
    try expect(SessionPresentation.disambiguations(labels) == ["Current review", "release", "#34561234", "#4e5f", nil])
    let now = Date(timeIntervalSince1970: 10)
    try expect(!CitoTokens.isUrgent(expiresAt: now, now: now))
    try expect(CitoTokens.isUrgent(expiresAt: now + 59.999, now: now))
    try expect(!CitoTokens.isUrgent(expiresAt: now + 60, now: now))
    try expect(HubTrust.untrusted.rawValue == "untrusted" && HubTrust.untrusted.title == "Warn Agents (Default)")
    try expect(HubTrust.trusted.rawValue == "trusted" && HubTrust.trusted.title == "Trust All")
}

private func contrast(_ a: NSColor, _ b: NSColor) throws -> Double {
    func luminance(_ color: NSColor) throws -> Double {
        guard let srgb = color.usingColorSpace(.sRGB) else { throw TestFailure(description: "Non-RGB token") }
        return zip([srgb.redComponent, srgb.greenComponent, srgb.blueComponent], [0.2126, 0.7152, 0.0722])
            .reduce(0) { sum, pair in
                let (component, weight) = pair
                return sum + weight * (component <= 0.04045 ? component / 12.92 : pow((component + 0.055) / 1.055, 2.4))
            }
    }
    let (x, y) = try (luminance(a), luminance(b))
    return (max(x, y) + 0.05) / (min(x, y) + 0.05)
}

@MainActor
private func designTokens() throws {
    for name: NSAppearance.Name in [.aqua, .darkAqua, .accessibilityHighContrastAqua, .accessibilityHighContrastDarkAqua] {
        guard let appearance = NSAppearance(named: name) else { throw TestFailure(description: "Unavailable appearance \(name)") }
        var result: Result<Void, Error> = .success(())
        appearance.performAsCurrentDrawingAppearance {
            result = Result {
                let dark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
                let surfaces = [CitoPalette.canvas, CitoPalette.card, CitoPalette.inset]
                let expected: [UInt32] = dark ? [0x171615, 0x201F1D, 0x292724] : [0xFAF9F6, 0xFFFFFF, 0xF2EFEA]
                for (surface, hex) in zip(surfaces, expected) {
                    guard let rgb = surface.usingColorSpace(.sRGB) else { throw TestFailure(description: "Missing sRGB canvas color") }
                    let channels = [rgb.redComponent, rgb.greenComponent, rgb.blueComponent].map { UInt32(($0 * 255).rounded()) }
                    try expect(channels == [hex >> 16, (hex >> 8) & 255, hex & 255] && rgb.alphaComponent == 1)
                }
                let hairline = CitoTokens.hairlineInk.usingColorSpace(.sRGB)
                try expect(hairline?.redComponent == (dark ? 1 : 0) && abs((hairline?.alphaComponent ?? 0) - 0.08) < 0.001)
                try expect(try contrast(CitoPalette.primaryInk, CitoPalette.primaryFill) >= 4.5, "Primary action in \(name)")
                try expect(try contrast(CitoTokens.selectedSegment.ink, CitoTokens.selectedSegment.surface) >= 4.5, "Selected segment in \(name)")
                for tone in CitoTone.allCases {
                    let colors = CitoTokens.palette(tone)
                    for surface in surfaces + [colors.surface] {
                        try expect(try contrast(colors.ink, surface) >= 4.5, "\(tone) text in \(name)")
                    }
                    try expect(try contrast(colors.outline, colors.surface) >= 3, "\(tone) outline in \(name)")
                }
                let urgent = CitoTokens.urgentApprovalBadge
                let amberCard = NSColor(srgbRed: dark ? 66.0 / 255 : 1, green: dark ? 48.0 / 255 : 240.0 / 255,
                                        blue: (dark ? 26.0 : 218.0) / 255, alpha: 1)
                try expect(try contrast(urgent.ink, urgent.surface) >= 4.5 && contrast(urgent.ink, amberCard) >= 4.5,
                           "Urgent badge text in \(name)")
                try expect(try contrast(urgent.outline, amberCard) >= 3 && contrast(urgent.outline, urgent.surface) >= 3,
                           "Urgent badge outline in \(name)")
                try expect(try contrast(CitoTokens.fieldOutline, CitoPalette.card) >= 3 &&
                           contrast(CitoTokens.checkboxFill, CitoPalette.card) >= 3 &&
                           contrast(CitoTokens.checkboxCheckmark, CitoTokens.checkboxFill) >= 4.5, "Checkbox in \(name)")
                for tint in [nil, "blue", "teal", "red", "pink", "purple", "amber", "success", "unknown"] {
                    try expect(try contrast(.white, NSColor(CitoTokens.badgeFill(tint: tint))) >= 4.5, "Badge \(tint ?? "neutral") in \(name)")
                }
            }
        }
        try result.get()
    }
    try expect(displayInitials("  Review  Queue") == "RQ" && displayInitials("") == "")
}

private func unmanagedUpdateReason() throws {
    let base: [String: Any] = ["install_ownership": "unmanaged", "current_version": "0.34.1",
                               "state": "unmanaged", "major_jump": false, "progress": "idle"]
    for reason in [nil, "unsigned_or_dev_build", "outside_applications", "future_reason"] as [String?] {
        var fields = base
        fields["unmanaged_reason"] = reason
        let state = try decode(UpdateState.self, fields)
        try expect(state.unmanagedReason == reason && state.install_ownership == .unmanaged && state.state == .unmanaged)
    }
    for missing in [NSNull(), 7] as [Any] {
        let state = try decode(UpdateState.self, base.merging(["unmanaged_reason": missing]) { _, new in new })
        try expect(state.unmanagedReason == nil && state.progress == .idle)
    }
}

@MainActor
private func editorialPrimitives() throws {
    _ = NSApplication.shared
    try expect(CitoTokens.sidebarWidth == 184 && CitoTokens.readingLineHeight == 1.55)
    let zero = ("0" as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: CitoTokens.readerSize)]).width
    try expect(CitoTokens.readingMeasure == 64 * zero && ComposerField.font.pointSize == 13)

    let row = CitoInlineRow(title: "Quarterly review and escalation", subtitle: "alice · work", showsSeparator: true) {
        CitoEntityIcon(iconPath: nil, title: "Quarterly review and escalation", tint: "blue")
    } trailing: {
        Button("Copy") {}.buttonStyle(CitoGhostActionStyle())
        CitoOverflowMenu { Button("Message…") {} }
    }
    let basic = NSHostingController(rootView: CitoCard { row })
    let editorial = NSHostingController(rootView: CitoCard(tone: .warning) {
        CitoStatusPill(tone: .warning, text: "Needs You")
    } content: {
        row
        CitoDisclosureRow(isExpanded: .constant(true)) {
            Text("This decision applies to the selected session.")
        } label: { Text("Technical Details") }
        Button("Approve Once") {}.buttonStyle(CitoPrimaryActionStyle())
    })
    let proposal = NSSize(width: 320, height: 600)
    let compact = basic.sizeThatFits(in: proposal), expanded = editorial.sizeThatFits(in: proposal)
    try expect(compact.height > 0 && expanded.height > compact.height && expanded.height < proposal.height)
    try expect(expanded.width <= proposal.width, "Editorial card fits the compact content width")

    func fleet(rows: Int, expanded: Bool, limit: CGFloat) -> NSSize {
        let host = NSHostingController(rootView: CitoFittedHeightLayout {
            Text("Fleet header").frame(height: 40)
            CitoFittedHeightLayout.flexible(ScrollView {
                CitoCollapsibleCard(isExpanded: expanded) {
                    Text("Available on This Mac")
                } content: {
                    VStack(spacing: 0) { ForEach(0..<rows, id: \.self) { _ in row.frame(height: 38) } }
                }
            })
            Text("Inbox footer").frame(height: 28)
        })
        return CitoContentSizing.fittedSize(of: host, width: 360, maxHeight: limit)
    }
    try expect(fleet(rows: 9, expanded: false, limit: 300) == .init(width: 360, height: 100))
    try expect(fleet(rows: 1, expanded: true, limit: 300) == .init(width: 360, height: 146))
    try expect(fleet(rows: 9, expanded: true, limit: 300) == .init(width: 360, height: 300))
}

@MainActor
private func entityIconCache() async throws {
    let fm = FileManager.default
    let root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
    try fm.createDirectory(at: root, withIntermediateDirectories: false)
    defer { try? fm.removeItem(at: root) }
    let image = NSImage(size: .init(width: 12, height: 12), flipped: false) { rect in
        NSColor.systemBlue.setFill()
        rect.fill()
        return true
    }
    guard let data = image.tiffRepresentation else { throw TestFailure(description: "Could not create icon fixture") }
    let firstURL = root.appendingPathComponent("first.tiff"), secondURL = root.appendingPathComponent("second.tiff")
    try data.write(to: firstURL)
    try data.write(to: secondURL)
    let cache = CitoEntityIconCache(capacity: 1)
    let first = await cache.image(at: firstURL.path)
    try expect(first?.size == .init(width: 12, height: 12))
    try fm.removeItem(at: firstURL)
    let aliasHit = await cache.image(at: root.path + "/./first.tiff")
    try expect(aliasHit === first, "Canonical URL must use the same cached image after the file disappears")
    let second = await cache.image(at: secondURL.path)
    try expect(second != nil && second !== first)
    let evicted = await cache.image(at: firstURL.path)
    try expect(evicted == nil, "An evicted image must not survive the one-entry cache")
}

@MainActor
private func statusIconCutoutPixels() throws {
    let size = CGFloat(20)
    for scale in [1, 2] {
        let side = Int(size) * scale
        func alpha(_ state: StatusItemPresentation.VisualState) throws -> [UInt8] {
            guard let bitmap = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side * 4,
                                         space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
                  let data = bitmap.data else { throw TestFailure(description: "Could not create status-icon bitmap") }
            bitmap.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
            NSGraphicsContext.saveGraphicsState()
            defer { NSGraphicsContext.restoreGraphicsState() }
            NSGraphicsContext.current = NSGraphicsContext(cgContext: bitmap, flipped: false)
            CitoStatusIcon.image(state).draw(in: NSRect(x: 0, y: 0, width: size, height: size),
                                             from: .zero, operation: .sourceOver, fraction: 1)
            let pixels = data.assumingMemoryBound(to: UInt8.self)
            return (0..<side * side).map { pixels[$0 * 4 + 3] }
        }
        let idle = try alpha(.idle), active = try alpha(.active), warning = try alpha(.warning)
        try expect(active != idle && warning != active && warning != idle, "Distinct status marks at \(scale)×")
        func pixel(_ ink: [UInt8], x: CGFloat, y: CGFloat) -> UInt8 {
            ink[(side - 1 - Int(y * CGFloat(scale))) * side + Int(x * CGFloat(scale))]
        }
        for index in active.indices {
            let x = (index % side) / scale
            let y = (side - 1 - index / side) / scale
            try expect(Int(active[index]) + 1 >= Int(idle[index]), "Active never erases ink at \(scale)×")
            if x < 15 && !(7..<10 ~= x && 8..<12 ~= y) {
                try expect(active[index] == idle[index], "The entire C is unchanged at \(scale)×")
            }
            if x < 13 || y >= 7 {
                try expect(warning[index] == active[index], "Warning changes only the bottom-right corner at \(scale)×")
            }
        }
        for x: CGFloat in [8.5, 18.5] {
            try expect(pixel(active, x: x, y: 10) >= 250 && (90...110).contains(pixel(idle, x: x, y: 10)),
                       "Centered dot and wave use full and 40% ink at \(scale)×")
        }
        for y in 0..<side {
            for x in (15 * scale)..<(16 * scale) {
                try expect(active[y * side + x] == 0, "C tips and wave remain separated at \(scale)×")
            }
        }
        for x: CGFloat in [4.5, 12.5] {
            try expect(pixel(active, x: x, y: 10) == 0, "Centered dot is separate at \(scale)×")
        }
        try expect(pixel(active, x: 17.5, y: 5.25) > 200 && pixel(warning, x: 17.5, y: 5.25) < 40,
                   "Badge clearance removes the nearby wave ink at \(scale)×")
        try expect(pixel(active, x: 16.5, y: 3.5) == 0 && pixel(warning, x: 16.5, y: 3.5) >= 250,
                   "The warning attention dot adds full ink inside the clearance at \(scale)×")
    }
}

@main
struct CoreFoundationTests {
    @MainActor
    private static func run(_ tests: [(String, @MainActor () throws -> Void)]) -> Int {
        var failed = 0
        for (name, test) in tests {
            do {
                try autoreleasepool(invoking: test)
                print("PASS \(name)")
            } catch {
                fputs("FAIL \(name): \(error)\n", stderr)
                failed += 1
            }
        }
        return failed
    }

    @MainActor
    static func main() async throws {
        let start = DispatchTime.now().uptimeNanoseconds
        if CommandLine.arguments.dropFirst().first == "--window-server" {
            do {
                try appShellWindowServerActivation()
                let seconds = Double(DispatchTime.now().uptimeNanoseconds - start) / 1e9
                print(String(format: "PASS 1 WindowServer case (popover dismissal, sheet stacking, and guarded key focus); execution %.3f s", seconds))
            } catch {
                fputs("FAIL \(error)\n", stderr)
                exit(EXIT_FAILURE)
            }
            return
        }
        if CommandLine.arguments.dropFirst().first == "--rendered-settings" {
            do {
                _ = NSApplication.shared
                let tests = renderedSurfaceTests()
                let failed = run(tests)
                try expect(failed == 0, "\(failed) of \(tests.count) rendered surface cases failed")
                let seconds = Double(DispatchTime.now().uptimeNanoseconds - start) / 1e9
                print(String(format: "PASS %d rendered surface cases; execution %.3f s", tests.count, seconds))
            } catch {
                fputs("FAIL \(error)\n", stderr)
                exit(EXIT_FAILURE)
            }
            return
        }
        let headless = CommandLine.arguments.dropFirst(2).first == "--headless"
        var tests: [(String, @MainActor () throws -> Void)] = [
            ("Inbound wire variants and aliases", inboundFrames), ("Unmanaged update reason decodes across daemon versions", unmanagedUpdateReason),
            ("Outbound operations and preflight", outboundFrames),
            ("Repeated recipient cues stay distinct in the compact row", recipientDisambiguation),
            ("Real pipe framing and EOF", transportStream),
            ("Reopen ACK backpressure does not block input EOF", transportReopenBackpressure),
            ("Receipt settlement and expiry", receiptSettlement),
            ("Receipt authority and object fences", authorityFences), ("Bounded Directory projection-loss retry", directoryRecovery),
            ("Composer draft pin and protection", composerProtection), ("Device CAS and approval identities", managementModels),
            ("Native geometry, URLs and shortcuts", nativeHelpers), ("Markdown previews and raw copy", markdownPreviews),
            ("Activity held reasons remain distinct and readable", activityHeldReasons),
            ("Design-system token contrast in light, dark, and high contrast", designTokens)
        ]
        if let directory = ProcessInfo.processInfo.environment["CITO_TEST_SNAPSHOT_DIR"] {
            let path = URL(fileURLWithPath: directory).appendingPathComponent("channel-test.ndjson").path
            tests.append(("Original Rust Channel Test frames match both exact ID types and reject both cross-type pairs", { try realChannelTestCorrelation(path) }))
        } else {
            print("SKIP Original Rust Channel Test frames (CITO_TEST_SNAPSHOT_DIR unset)")
        }
        if !headless {
            tests += [
                ("Editorial primitives fit compact content with header, disclosure, and actions", editorialPrimitives),
                ("Status icon preserves the three-part AppIcon mark and isolates warning clearance at 1× and 2×", statusIconCutoutPixels)
            ] + appShellWindowTests()
        }
        let stores = storeTests(headless: headless)
        do {
            // The scaling fixtures use only worker-local documents and system fonts.
            async let scalingCount = markdownScaling()
            if !headless {
                // Exercise asynchronous icon loading before mounting the hidden windows.
                try await entityIconCache()
                print("PASS Entity icon canonical URL, cache hit, and eviction")
            }
            let failed = run(tests + stores)
            let count = try markdownCorpus(path: CommandLine.arguments[1])
            let scaling = try await scalingCount
            try await markdownOffMain()
            print("PASS Off-main Markdown document and main-actor attributes")
            var coreCount = tests.count + 1
            var storeCount = stores.count
            if !headless {
                try await settingsScrollRestoration()
                print("PASS Settings tabs restore independent native scroll positions")
                try await inboxEagerBody()
                print("PASS Inbox compact and split Readers load once, survive passive delivery, and retry dropped bodies")
                coreCount += 2
                storeCount += 1
            }
            try expect(failed == 0, "\(failed) of \(tests.count + stores.count) core and store cases failed")
            let seconds = Double(DispatchTime.now().uptimeNanoseconds - start) / 1e9
            print(String(format: "PASS %d cases (%d core, %d Markdown corpus, %d scaling families, %d stores); execution %.3f s",
                         coreCount + count + scaling + storeCount, coreCount, count, scaling, storeCount, seconds))
            // Includes cold AppKit startup and host scheduling; Markdown's CPU scaling is gated separately.
            try expect(seconds < 4, "Layer 1 execution exceeded 4 seconds")
        } catch {
            fputs("FAIL \(error)\n", stderr)
            exit(EXIT_FAILURE)
        }
    }
}
