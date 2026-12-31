import AppKit
import Darwin

// Companion vocabulary. `get_snapshot`, `reopen_ui`, and `hub_login_session`
// originate from the HTTP control client; the companion replies with `reopen_ack`.
enum OutboundOp: String, CaseIterable, Encodable {
    case ackSignals = "ack_signals", approvalDecide = "approval_decide"
    case channelCancelPair = "channel_cancel_pair", channelPair = "channel_pair", channelSave = "channel_save"
    case channelTest = "channel_test", channelToggle = "channel_toggle", channelUnpair = "channel_unpair"
    case checkForUpdates = "check_for_updates", clearActivityHistory = "clear_activity_history"
    case clearActivityHistoryProtected = "clear_activity_history_protected"
    case closeDirectory = "close_directory", closeMenu = "close_menu", closeSettings = "close_settings"
    case confirmStagedRestart = "confirm_staged_restart", control, copyActivityMessage = "copy_activity_message"
    case disconnectHumanChannel = "disconnect_human_channel", exportHubInvite = "export_hub_invite", hubAction = "hub_action"
    case humanInboxUpdate = "human_inbox_update", installUpdate = "install_update", listenSession = "listen_session"
    case managementPolicy = "management_policy", markActivityRead = "mark_activity_read"
    case openDirectory = "open_directory", openMenu = "open_menu", openSettings = "open_settings"
    case pasteHubInvite = "paste_hub_invite", queryDirectory = "query_directory", quit
    case readActivityMessage = "read_activity_message", recordDirectoryReference = "record_directory_reference"
    case refreshAvailable = "refresh_available", renameSession = "rename_session", reopenAck = "reopen_ack"
    case saveHubService = "save_hub_service", sendSignal = "send_signal", sessionGrants = "session_grants"
    case setAutoListen = "set_auto_listen", setGlobalShortcut = "set_global_shortcut", setHostHub = "set_host_hub"
    case setDeviceHostName = "set_device_host_name"
    case setHostName = "set_host_name", setHumanDevice = "set_human_device", setLaunchAtLogin = "set_launch_at_login"
    case setListenMode = "set_listen_mode", setScope = "set_scope", setupApply = "setup_apply"
    case setupDisconnectAll = "setup_disconnect_all", setupRemoveApp = "setup_remove_app", setupRemoveHub = "setup_remove_hub"
    case setupReorderHub = "setup_reorder_hub", setupSaveHub = "setup_save_hub", setupSetDefaultHub = "setup_set_default_hub"
    case setupToggleHub = "setup_toggle_hub", unlistenAll = "unlisten_all", unlistenSession = "unlisten_session"

    var isDirectoryQuery: Bool { self == .openDirectory || self == .queryDirectory }
}

struct OutboundRequest {
    enum EncodingError: Error, Equatable {
        case invalidFields, requestTooLarge, messageTooLong, missingBindingReview, missingBulkToken
    }
    static let requestLimit = 1_048_576
    static let messageScalarLimit = 65_536

    let op: OutboundOp
    var fields: [String: Any]
    private var protectedBulkToken: String?

    init(_ op: OutboundOp, fields: [String: Any] = [:]) {
        self.op = op
        self.fields = fields
    }

    var requestID: String? { fields["request_id"] as? String }

    enum BindingReview {
        case absent, binding(LocalBinding)

        var wireValue: Any {
            switch self { case .absent: NSNull(); case .binding(let binding): binding.wireValue }
        }
    }

    static func setHumanDevice(hub: String, attach: Bool, authority: ChannelAuthority, binding: BindingReview) -> Self {
        .init(.setHumanDevice, fields: ["hub": hub, "attach": attach,
                                      "expected_authority": authority.wireValue, "expected_binding": binding.wireValue])
    }

    enum ActivityBulkAction {
        case markRead, clearHistory
    }

    static func activityBulk(_ action: ActivityBulkAction, proof: ProtectedActivityBulk,
                             fields: [String: Any]) -> Self? {
        let (op, token): (OutboundOp, String?) = switch action {
        case .markRead: (.markActivityRead, proof.markReadToken)
        case .clearHistory: (.clearActivityHistoryProtected, proof.clearHistoryToken)
        }
        guard let token else { return nil }
        var request = Self(op, fields: fields)
        request.protectedBulkToken = token
        return request
    }

    struct Prepared: Sendable {
        fileprivate let bytes: Data
        let requestID: String?
    }

    func prepare() throws -> Prepared {
        if op == .sendSignal {
            guard let message = fields["message"] as? String else { throw EncodingError.invalidFields }
            guard message.unicodeScalars.prefix(Self.messageScalarLimit + 1).count <= Self.messageScalarLimit else {
                throw EncodingError.messageTooLong
            }
        }
        if op == .setHumanDevice {
            guard fields["expected_authority"] is [String: Any], let binding = fields["expected_binding"],
                  binding is NSNull || binding is [String: Any] else { throw EncodingError.missingBindingReview }
        }
        if op == .setDeviceHostName {
            guard let hub = fields["hub"] as? String, !hub.isEmpty,
                  let host = fields["host_id"] as? String, !host.isEmpty,
                  let name = fields["host_name"], name is String || name is NSNull,
                  fields["expected_authority"] is [String: Any] else { throw EncodingError.invalidFields }
        }
        var object = fields
        if op == .markActivityRead || op == .clearActivityHistoryProtected {
            guard let protectedBulkToken else { throw EncodingError.missingBulkToken }
            object["activity_snapshot"] = protectedBulkToken
        }
        object["op"] = op.rawValue
        guard JSONSerialization.isValidJSONObject(object) else { throw EncodingError.invalidFields }
        var data = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
        guard data.count <= Self.requestLimit else { throw EncodingError.requestTooLarge }
        data.append(10)
        return Prepared(bytes: data, requestID: requestID)
    }
}

func diagnostic(_ text: String) {
    try? FileHandle.standardError.write(contentsOf: Data("cito-ui: \(text)\n".utf8))
}

/// The caller owns both descriptors for the lifetime of the transport.
final class Transport {
    private let output: FileHandle
    private let outputQueue = DispatchQueue(label: "cito-ui.stdout")

    init(output: FileHandle = .standardOutput) {
        self.output = output
        signal(SIGPIPE, SIG_IGN)
    }

    func write(_ request: OutboundRequest.Prepared, before deadline: DispatchTime? = nil,
               onWritten: (@MainActor @Sendable () -> Void)? = nil,
               onFailure: (@MainActor @Sendable (String?) -> Void)? = nil) {
        outputQueue.async { [output] in
            do {
                if let deadline, DispatchTime.now() >= deadline { throw WriteFailure.expired }
                try output.write(contentsOf: request.bytes)
                if let onWritten {
                    Self.deliverOnMain {
                        if deadline.map({ DispatchTime.now() < $0 }) ?? true { onWritten() }
                    }
                }
            } catch {
                diagnostic("Could not write UI action.")
                if let onFailure { Self.deliverOnMain { onFailure(request.requestID) } }
            }
        }
    }

    private enum WriteFailure: Error { case expired }

    // Transport-only fields travel with the decoded frame, not the application projection.
    enum LifecycleFrame: Sendable {
        case reopen(id: String, generation: UInt64, deadline: DispatchTime)
        case quitAccepted(id: String, deadline: DispatchTime)
        case quitRejected(id: String, detail: String?)
    }

    private struct Delivery: Decodable {
        let envelope: IncomingFrame.Envelope
        let control: LifecycleFrame?

        private enum Key: String, CodingKey { case ui_generation, deadline_uptime_ns, quit_status }

        init(from decoder: Decoder) throws {
            envelope = try .init(from: decoder)
            let receipt = envelope.receipt
            let fields = try decoder.container(keyedBy: Key.self)
            func deadline() -> DispatchTime? {
                guard let raw = try? fields.decode(UInt64.self, forKey: .deadline_uptime_ns), raw < UInt64(Int64.max) else { return nil }
                return DispatchTime(uptimeNanoseconds: raw)
            }
            if case .reopenUI(let id) = envelope.frame, !id.isEmpty,
               let generation = try? fields.decode(UInt64.self, forKey: .ui_generation), let deadline = deadline() {
                control = .reopen(id: id, generation: generation, deadline: deadline)
            } else if receipt.operation == OutboundOp.quit.rawValue, let id = receipt.requestIdentity?.string {
                if receipt.op == "state", receipt.ok == true,
                   (try? fields.decode(String.self, forKey: .quit_status)) == "accepted", let deadline = deadline() {
                    control = .quitAccepted(id: id, deadline: deadline)
                } else if receipt.failed { control = .quitRejected(id: id, detail: receipt.error) }
                else { control = nil }
            } else { control = nil }
        }
    }

    private static func deliverOnMain(_ action: @escaping @MainActor @Sendable () -> Void) {
        RunLoop.main.perform(inModes: [.common, .eventTracking]) { MainActor.assumeIsolated { action() } }
        CFRunLoopWakeUp(CFRunLoopGetMain())
    }

    typealias Receiver = @MainActor @Sendable (IncomingFrame.Envelope, DispatchTime) -> Void

    func start(fd: Int32 = STDIN_FILENO, receive: @escaping Receiver,
               onControl: (@MainActor @Sendable (LifecycleFrame) -> Void)? = nil,
               onEOF: @escaping @MainActor @Sendable () -> Void) {
        DispatchQueue.global().async {
            var buffer = Data()
            var bytes = [UInt8](repeating: 0, count: 8192)
            let delivered = DispatchSemaphore(value: 0)
            let decoder = JSONDecoder()
            var lines: [(Delivery, DispatchTime)] = []
            // Keep one bounded batch in flight. The pipe supplies backpressure.
            func deliver() {
                guard !lines.isEmpty else { return }
                let batch = lines
                lines.removeAll(keepingCapacity: true)
                Self.deliverOnMain {
                    defer { delivered.signal() }
                    for (frame, receivedAt) in batch {
                        if let control = frame.control, let onControl { onControl(control) }
                        else { receive(frame.envelope, receivedAt) }
                    }
                }
                delivered.wait()
            }
            while true {
                let n = Darwin.read(fd, &bytes, bytes.count)
                if n < 0 && errno == EINTR { continue }
                if n <= 0 {
                    if n < 0 { diagnostic("Could not read daemon frames.") }
                    Self.deliverOnMain(onEOF)
                    return
                }
                let receivedAt = DispatchTime.now()
                var start = 0
                for end in 0..<n where bytes[end] == 10 {
                    buffer.append(contentsOf: bytes[start..<end])
                    do {
                        let frame = try decoder.decode(Delivery.self, from: buffer)
                        if frame.envelope.frame == nil && frame.control == nil { diagnostic("Invalid daemon frame projection.") }
                        lines.append((frame, receivedAt))
                    } catch { diagnostic("Invalid daemon frame envelope.") }
                    buffer = Data()
                    start = end + 1
                    if lines.count == 16 { deliver() }
                }
                buffer.append(contentsOf: bytes[start..<n])
                deliver()
            }
        }
    }
}
