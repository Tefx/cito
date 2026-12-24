import SwiftUI

@MainActor
struct QuickSearchInspector: View {
    struct Rename {
        let peer: RemotePeer
        let fence: ControlFence
        let generation: UUID
        var request: String?
        var submitted: AppStore.Draft?

        func owns(_ row: RemotePeer) -> Bool {
            peer.hub == row.hub && peer.scoped_id.utf8.elementsEqual(row.scoped_id.utf8) &&
                peer.listener_id.utf8.elementsEqual(row.listener_id.utf8) &&
                peer.local_binding == row.local_binding &&
                peer.session_id.map(OpaqueString.init(wrappedValue:)) == row.session_id.map(OpaqueString.init(wrappedValue:))
        }
    }

    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    let peer: RemotePeer
    let title: String
    @Binding var rename: Rename?
    let message: () -> Void
    let copy: (RemotePeer) -> Bool
    @State private var copyNote: String?
    @State private var managementExpanded = false
    @FocusState private var titleFocused: Bool

    private var hub: Hub? { peer.hub.flatMap(app.hub) }
    private var live: Bool { store.isOpen && store.query.mode == .directory && !store.queryPending }
    private var manage: Bool { live && peer.is_self_principal == true && hub?.readiness == .connected && !app.draftEditFenceActive }
    private var pinned: Bool { peer.listen_mode == "manual" }
    private var editing: Bool { rename?.owns(peer) == true && app.drafts[.rename]?.generation == rename?.generation }
    private var renamePending: Bool { rename?.request.map(app.isPending) == true }
    private var canRename: Bool { manage && rename == nil && app.drafts[.rename] == nil }
    private var canSetVisibility: Bool { peer.can_set_scope == true && hub?.supportsSessionVisibility == true }
    private var canCompose: Bool { live && !app.draftEditFenceActive && hub?.readiness == .connected && Self.canMessage(peer) }
    private var ownsPeer: Bool { peer.is_self_principal == true }

    static func canMessage(_ peer: RemotePeer) -> Bool {
        !peer.scoped_id.isEmpty && (peer.can_message ?? (peer.harness != "human" || peer.is_self_principal != true))
    }

    var body: some View {
        VStack(spacing: 0) {
            properties
            Divider()
            HStack {
                Button(action: message) { Label("Message… ⇧↵", systemImage: "envelope") }
                    .keyboardShortcut(.return, modifiers: .shift)
                    .disabled(!canCompose)
                Spacer(minLength: 4)
                if peer.can_stop == true && peer.is_self_principal == true {
                    Button("Stop", role: .destructive) { submit(.attachment(.stop)) }.disabled(!manage)
                }
            }.padding(6)
        }
        .onChange(of: OpaqueString(wrappedValue: peer.scoped_id)) { _ in copyNote = nil; managementExpanded = false }
    }

    @ViewBuilder
    func rowActions(activate: @escaping () -> Bool, inspect: @escaping () -> Void) -> some View {
        Button("Copy Address") { if activate(), !copy(peer) { inspect() } }
            .disabled(!live || peer.directoryCopyAddress.isEmpty)
        if Self.canMessage(peer) {
            Button("Message…") { if activate() { message() } }.disabled(!canCompose)
        }
        Button("Inspect") { if activate() { inspect() } }.disabled(!live)
        if ownsPeer {
            if peer.can_rename == true {
                Button("Rename…") { if activate() { beginRename(); inspect() } }.disabled(!canRename)
            }
            if peer.can_pin == true {
                Button(pinned ? "Unpin" : "Pin") {
                    if activate() { submit(.attachment(pinned ? .unpin : .pin)) }
                }.disabled(!manage)
            }
            if canSetVisibility {
                Menu("Visibility") {
                    ForEach(SessionVisibility.allCases, id: \.self) { choice in
                        Button { if activate() { submit(.visibility(choice)) } } label: {
                            if peer.scope == choice.rawValue { Label(choice.title, systemImage: "checkmark") }
                            else { Text(choice.title) }
                        }.disabled(peer.scope == choice.rawValue)
                    }
                }.disabled(!manage)
            }
            if peer.can_stop == true {
                Button("Stop", role: .destructive) { if activate() { submit(.attachment(.stop)) } }.disabled(!manage)
            }
        }
    }

    private var properties: some View {
        Form {
            fields
        }.formStyle(.grouped).scrollIndicators(.visible).controlSize(.small)
    }

    private var fields: some View {
        Section {
            Group {
                HStack(alignment: .firstTextBaseline) {
                    Text(verbatim: title).font(.headline).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 4)
                    if peer.can_rename == true && peer.is_self_principal == true && !editing {
                        Button(action: beginRename) { Image(systemName: "pencil") }
                            .accessibilityLabel("Rename").help("Rename")
                            .disabled(!canRename)
                    }
                }
                if editing {
                    TextField("Session title", text: Binding(get: { app.drafts[.rename]?.text.wrappedValue ?? "" }, set: { value in
                        guard editing else { return }
                        app.edit(.rename, text: value, original: peer.title)
                    })).focused($titleFocused).onAppear { titleFocused = true }.onSubmit(saveRename)
                        .disabled(!manage || renamePending)
                    HStack {
                        Button("Cancel", action: cancelRename).disabled(app.draftEditFenceActive || renamePending)
                        Button("Save", action: saveRename).disabled(!canSave)
                    }
                }
            }
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("Address").font(.caption.weight(.semibold)).accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 4)
                    Button("Copy Address") {
                        copyNote = copy(peer) ? "Copied" : "Could not copy automatically. Select and copy the address below."
                    }.disabled(!live || peer.directoryCopyAddress.isEmpty)
                }
                Text(verbatim: peer.directoryCopyAddress).font(.system(.body, design: .monospaced))
                    .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if let copyNote { Text(verbatim: copyNote).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary) }
            }
            if let scope = peer.scope.flatMap(SessionVisibility.init(rawValue:)) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(SessionVisibility.label).font(.caption.weight(.semibold)).accessibilityAddTraits(.isHeader)
                    Picker("Visibility", selection: Binding(get: { scope }, set: { visibility in
                        guard visibility != scope else { return }
                        submit(.visibility(visibility))
                    })) {
                        ForEach(SessionVisibility.allCases, id: \.self) { choice in Text(choice.title).tag(choice) }
                    }.pickerStyle(.segmented).labelsHidden()
                        .disabled(!manage || !canSetVisibility)
                }
            }
            VStack(alignment: .leading, spacing: 5) {
                LabeledContent("Listen Mode", value: pinned ? "Pinned" : (peer.listen_mode == "auto" ? "Automatic" : "Unknown"))
                if peer.can_pin == true && peer.is_self_principal == true {
                    Button(pinned ? "Unpin" : "Pin") { submit(.attachment(pinned ? .unpin : .pin)) }.disabled(!manage)
                }
                HStack {
                    Text("Management")
                    Spacer(minLength: 4)
                    Text(managementStatus).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1)
                    Button { managementExpanded.toggle() } label: { Image(systemName: "info.circle") }
                        .buttonStyle(.borderless).accessibilityLabel("Management details").help("Management details")
                }
                if managementExpanded {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(grantDescription)
                        Text(policyDescription)
                        if let count = hub?.active_grant_count { Text("Active grants on this Hub: \(count)") }
                    }.foregroundStyle(NativeSurfaceTokens.secondary).textSelection(.enabled)
                }
            }
        }
    }

    private var managementStatus: String {
        if peer.supports_remote_management == false { return "Unavailable" }
        switch hub?.management_policy {
        case .off: return "Off"
        case .allow: return "Allowed"
        case .ask: return peer.trusted_manager == true ? "Granted" : (peer.trusted_manager == false ? "Approval required" : "Ask")
        case nil: return "Unknown"
        }
    }

    private var grantDescription: String {
        "Explicit grant: " + (peer.trusted_manager.map { $0 ? "Granted" : "Not granted" } ?? "Unknown")
    }

    private var policyDescription: String {
        switch hub?.management_policy {
        case .off: "Hub policy: management is blocked."
        case .allow: "Hub policy: approval is not required."
        case .ask: "Hub policy: approval is required unless an explicit grant applies."
        case nil: "Hub policy is unknown."
        }
    }

    private func beginRename() {
        guard canRename, peer.can_rename == true, let hub,
              app.edit(.rename, text: peer.title, original: peer.title), let draft = app.drafts[.rename] else { return }
        rename = .init(peer: peer, fence: ControlFence(hub), generation: draft.generation)
    }

    private var canSave: Bool {
        guard manage, editing, !renamePending, let rename, let hub, rename.fence == ControlFence(hub),
              let draft = app.drafts[.rename], draft.dirty, peer.can_rename == true else { return false }
        let text = draft.text.wrappedValue
        return !text.trimmedWhitespace.isEmpty && text.unicodeScalars.count <= 128
    }

    private func saveRename() {
        guard canSave, (NSApp.keyWindow?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true,
              let draft = app.drafts[.rename], let id = submit(.rename(draft.text.wrappedValue)) else { return }
        rename?.request = id
        rename?.submitted = draft
    }

    private func cancelRename() {
        guard editing, !app.draftEditFenceActive, !renamePending else { return }
        app.discard(.rename)
        rename = nil
    }

    private enum Action {
        case visibility(SessionVisibility), rename(String), attachment(ControlCommand.AttachmentAction)
    }

    /// Port the Directory action's wire pre-image, rather than changing the Menu's selected Hub.
    @discardableResult
    private func submit(_ action: Action) -> String? {
        guard manage, let hub, let scope = store.queryScope,
              store.directorySelection == .peer(.init(wrappedValue: peer.scoped_id)),
              store.visiblePeers.contains(peer) else { return nil }
        var fields: [String: Any] = ["hub": hub.name, "listener_id": peer.listener_id,
                                    "expected_binding": peer.local_binding?.wireValue as Any? ?? NSNull()]
        fields["expected_authority"] = hub.action_authority?.wireValue
        let op: OutboundOp
        var command: ControlCommand?
        switch action {
        case .visibility(let visibility):
            guard peer.can_set_scope == true, hub.supportsSessionVisibility else { return nil }
            fields["scope"] = visibility.rawValue
            fields["expected_scope_generation"] = peer.scope_generation
            op = .setScope
        case .rename(let text):
            guard canSave else { return nil }
            if hub.supports_remote_management == true, hub.action_authority != nil {
                command = .node(listenerID: peer.listener_id, action: .rename(title: text))
                op = .control
            } else {
                guard let id = peer.session_id, hub.action_authority == nil || peer.local_binding != nil else { return nil }
                fields["harness"] = peer.harness; fields["session_id"] = id; fields["title"] = text
                op = .renameSession
            }
        case .attachment(let verb):
            guard verb == .stop ? peer.can_stop == true : peer.can_pin == true else { return nil }
            if hub.supports_remote_management == true, hub.action_authority != nil {
                guard let host = peer.host_id, !host.isEmpty else { return nil }
                command = .attachment(listenerID: peer.listener_id, hostID: host, action: verb)
                op = .control
            } else if verb == .stop {
                guard let id = peer.session_id else { return nil }
                fields["harness"] = peer.harness; fields["session_id"] = id
                op = .unlistenSession
            } else {
                fields["listen_mode"] = verb == .pin ? "manual" : "auto"
                op = .setListenMode
            }
        }
        if let command {
            guard let data = try? JSONEncoder().encode(command), let wire = try? JSONSerialization.jsonObject(with: data) else { return nil }
            fields["command"] = wire
        }
        let key = OpaqueString(wrappedValue: peer.scoped_id)
        let listener = OpaqueString(wrappedValue: peer.listener_id)
        let binding = peer.local_binding
        let session = peer.session_id.map(OpaqueString.init(wrappedValue:))
        let host = peer.host_id.map(OpaqueString.init(wrappedValue:))
        return app.submit(.init(op, fields: fields), fence: { [weak app, weak store] in
            guard store?.queryScope == scope, let liveHub = app?.hub(hub.name), let current = store?.peers.first(where: {
                $0.hub == hub.name && $0.scoped_id.utf8.elementsEqual(key.wrappedValue.utf8) &&
                    $0.listener_id.utf8.elementsEqual(listener.wrappedValue.utf8) &&
                    $0.host_id.map(OpaqueString.init(wrappedValue:)) == host &&
                    $0.session_id.map(OpaqueString.init(wrappedValue:)) == session && $0.local_binding == binding
            }) else { return nil }
            var target = ControlFence.Target()
            target.listener = listener
            target.binding = current.local_binding.map(ControlFence.Target.Binding.present) ?? .notApplicable
            return ControlFence(liveHub, target: target)
        })
    }
}
