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
            peer.hub == row.hub && peer.routeID.utf8.elementsEqual(row.routeID.utf8) &&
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
    @State private var managementExpanded = false
    @FocusState private var titleFocused: Bool

    private var hub: Hub? { peer.hub.flatMap(app.hub) }
    private var live: Bool { store.directoryActionsAvailable }
    private var manage: Bool { live && peer.is_self_principal == true && hub?.readiness == .connected && !app.draftEditFenceActive }
    private var pinned: Bool { peer.listen_mode == "manual" }
    private var editing: Bool { rename?.owns(peer) == true && app.drafts[.rename]?.generation == rename?.generation }
    private var renamePending: Bool { rename?.request.map(app.isPending) == true }
    private var canRename: Bool { manage && rename == nil && app.drafts[.rename] == nil }
    private var canSetVisibility: Bool { peer.can_set_scope == true && hub?.supportsSessionVisibility == true }
    private var canCompose: Bool { peer.canMessage && hub?.readiness == .connected }
    private var ownsPeer: Bool { peer.is_self_principal == true }
    private var canStop: Bool { ownsPeer && peer.can_stop == true }

    var body: some View {
        ScrollView {
            CitoCard(header: { header }) { fields }
                .padding(CitoTokens.Spacing.medium)
        }
        .frame(maxHeight: .infinity)
        .controlSize(.small)
        .onChange(of: OpaqueString(wrappedValue: peer.routeID)) { _ in managementExpanded = false }
    }

    @ViewBuilder
    func rowActions(activate: @escaping () -> Bool, inspect: @escaping () -> Void) -> some View {
        Button("Copy Address") { if activate(), !copy(peer) { inspect() } }
            .disabled(!live || peer.directoryCopyAddress.isEmpty)
        if canCompose {
            Button("Message…") { if activate() { message() } }.disabled(!live || app.draftEditFenceActive)
        }
        Button("Inspect…") { if activate() { inspect() } }.disabled(!live)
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
            if canStop {
                Divider()
                Button("Stop Session…", role: .destructive) { if activate() { requestStop() } }.disabled(!manage)
            }
        }
    }

    private var header: some View {
        let meta = app.menu.harness(peer.harness)
        return HStack(spacing: CitoTokens.Spacing.small) {
            CitoEntityIcon(iconPath: meta?.icon_path, title: title, tint: meta?.tint,
                           systemImage: meta?.sf_symbol, size: 32)
            Text(verbatim: title).font(CitoTokens.title).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
            Spacer(minLength: 0)
            if peer.can_rename == true && ownsPeer && !editing {
                Button(action: beginRename) { Image(systemName: "pencil") }
                    .buttonStyle(CitoGhostActionStyle()).accessibilityLabel("Rename").help("Rename")
                    .disabled(!canRename)
            }
        }
    }

    @ViewBuilder private var fields: some View {
        if editing {
            TextField("Session title", text: Binding(get: { app.drafts[.rename]?.text.wrappedValue ?? "" }, set: { value in
                guard editing, let rename else { return }
                app.edit(.rename, text: value, original: rename.peer.title ?? "")
            })).focused($titleFocused).onAppear { titleFocused = true }.onSubmit(saveRename)
                .disabled(app.draftEditFenceActive || renamePending)
            HStack {
                Button("Cancel", action: cancelRename).disabled(app.draftEditFenceActive || renamePending)
                Button("Save", action: saveRename).disabled(!canSave)
            }
        }
        if !peer.directoryCopyAddress.isEmpty {
            DirectoryAddress(value: peer.directoryCopyAddress, key: WorkspaceStore.addressCopyKey(peer.routeID),
                             feedback: app.copyFeedback, canCopy: live, copy: { _ = copy(peer) })
            Divider()
        }
        DirectorySessionFacts(about: peer.about ?? peer.display_about, repository: peer.repo,
                              branch: peer.branch, directory: peer.cwd,
                              device: store.deviceName(for: peer))
        let scope = peer.scope.flatMap(SessionVisibility.init(rawValue:))
        if let scope, ownsPeer && canSetVisibility {
            CitoInlineRow(title: SessionVisibility.label, trailing: {
                CitoSegmentedPicker(label: SessionVisibility.label, options: SessionVisibility.allCases,
                                    selection: Binding(get: { scope }, set: { submit(.visibility($0)) }),
                                    title: \.title).fixedSize().disabled(!manage)
            })
        } else {
            CitoInlineRow(title: SessionVisibility.label, trailing: { fact(scope?.title ?? "Unknown") })
        }
        CitoInlineRow(title: "Listen Mode", trailing: {
            fact(pinned ? "Pinned" : (peer.listen_mode == "auto" ? "Automatic" : "Unknown"))
            if ownsPeer && peer.can_pin == true {
                Button(pinned ? "Unpin" : "Pin") { submit(.attachment(pinned ? .unpin : .pin)) }.disabled(!manage)
            }
        })
        CitoDisclosureRow(isExpanded: $managementExpanded) {
            CitoSection(title: "Management Details") {
                Text(grantDescription)
                Text(policyDescription)
                if let count = hub?.active_grant_count {
                    Text("Active grants on this Hub: \(count)").monospacedDigit()
                }
            }
            .font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
            .textSelection(.enabled).padding(.top, CitoTokens.Spacing.tiny)
        } label: {
            CitoInlineRow(title: "Management", trailing: { fact(managementStatus) })
        }
        if canCompose || canStop {
            Divider()
            CitoActionBar {
                if canCompose {
                    Button(action: message) { Label("Message…", systemImage: "envelope") }
                        .buttonStyle(CitoGhostActionStyle())
                        .keyboardShortcut(.return, modifiers: .shift).help("Message… (⇧↵)")
                        .disabled(!store.canMessage(peer))
                }
            } trailing: {
                if canStop {
                    Button("Stop Session…", role: .destructive, action: requestStop)
                        .buttonStyle(CitoGhostActionStyle(tone: .danger)).disabled(!manage)
                }
            }
        }
    }

    private func fact(_ value: String) -> some View {
        Text(verbatim: value).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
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
        switch peer.trusted_manager {
        case true?: "Trusted manager: Yes — this session has been trusted on this Hub."
        case false? where hub?.management_policy == .ask && peer.supports_remote_management != false:
            "Trusted manager: No — asks before managing other devices."
        case false?: "Trusted manager: No."
        case nil: "Trusted manager: Unknown."
        }
    }

    private var policyDescription: String {
        switch hub?.management_policy {
        case .off: "This Hub does not allow remote management."
        case .allow: "This Hub allows remote management without approval."
        case .ask: "Approval required unless this session is trusted on this Hub."
        case nil: "This Hub’s approval policy is unknown."
        }
    }

    private func beginRename() {
        guard canRename, peer.can_rename == true, let hub,
              app.edit(.rename, text: peer.title ?? "", original: peer.title ?? ""), let draft = app.drafts[.rename] else { return }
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

    private func requestStop() {
        guard manage, canStop, let hub, let scope = store.queryScope else { return }
        let fence = ControlFence(hub)
        let isCurrent = {
            manage && store.queryScope == scope && store.directorySelection == .peer(.init(wrappedValue: peer.routeID)) &&
                store.visiblePeers.contains(peer) && self.hub.map { ControlFence($0) } == fence
        }
        app.enqueue(.init(surface: .directory, title: "Stop this session?",
                          detail: "\(title) will stop listening on its device.", acceptTitle: "Stop Session",
                          defaultAction: .cancel, destructive: true, isCurrent: isCurrent,
                          complete: { if $0 && isCurrent() { submit(.attachment(.stop)) } }))
    }

    private enum Action {
        case visibility(SessionVisibility), rename(String), attachment(ControlCommand.AttachmentAction)
    }

    /// Port the Directory action's wire pre-image, rather than changing the Menu's selected Hub.
    @discardableResult
    private func submit(_ action: Action) -> String? {
        guard manage, let hub, let scope = store.queryScope,
              store.directorySelection == .peer(.init(wrappedValue: peer.routeID)),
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
        let key = OpaqueString(wrappedValue: peer.routeID)
        let listener = OpaqueString(wrappedValue: peer.listener_id)
        let binding = peer.local_binding
        let session = peer.session_id.map(OpaqueString.init(wrappedValue:))
        let host = peer.host_id.map(OpaqueString.init(wrappedValue:))
        return app.submit(.init(op, fields: fields), fence: { [weak app, weak store] in
            guard store?.queryScope == scope, let liveHub = app?.hub(hub.name), let current = store?.peers.first(where: {
                $0.hub == hub.name && $0.routeID.utf8.elementsEqual(key.wrappedValue.utf8) &&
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

struct DirectorySessionFacts: View {
    let about: String?, repository: String?, branch: String?, directory: String?, device: String?

    var body: some View {
        Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: CitoTokens.Spacing.small,
             verticalSpacing: CitoTokens.Spacing.tiny) {
            fact("About", about)
            fact("Repository", repository)
            fact("Branch", branch)
            fact("Directory", directory.map { compactHomePath(singleLineDisplayText($0)) })
            fact("Device", device)
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    @ViewBuilder private func fact(_ label: LocalizedStringKey, _ value: String?) -> some View {
        if let value, !value.trimmedWhitespace.isEmpty {
            GridRow {
                Text(label).font(CitoTokens.secondary.weight(.semibold)).fixedSize()
                Text(verbatim: value).font(CitoTokens.secondary).foregroundStyle(NativeSurfaceTokens.secondary)
                    .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

@MainActor
struct SessionAddressCopyButton: View {
    enum Style { case icon, row, inspector }
    let style: Style
    let key: CopyFeedbackKey
    @ObservedObject var feedback: CopyFeedback
    let copy: () -> Void
    @State private var hovering = false
    @FocusState private var focused: Bool

    var body: some View {
        let result = feedback.result(for: key)
        let status = result == .copied ? "Copied" : result == .failed ? "Copy failed" : "Copy Address"
        let icon = result == .copied ? "checkmark" : result == .failed ? "exclamationmark.circle" : "doc.on.doc"
        Group {
            switch style {
            case .icon:
                let shape = RoundedRectangle(cornerRadius: 5)
                Button(action: copy) {
                    Image(systemName: icon).frame(width: 30, height: 30).contentShape(Rectangle())
                }.buttonStyle(.borderless)
                    .background(hovering ? Color(nsColor: CitoPalette.inset) : .clear, in: shape)
                    .overlay { if focused { shape.strokeBorder(CitoTokens.border(.accent)).allowsHitTesting(false) } }
                    .focused($focused).onHover { hovering = $0 }
            case .row:
                Button(action: copy) {
                    if result == nil { Text("Copy").frame(minWidth: 30) }
                    else { Image(systemName: icon).frame(minWidth: 30) }
                }.buttonStyle(CitoGhostActionStyle(tone: result == .failed ? .danger : .muted))
            case .inspector:
                Button(action: copy) {
                    Label("Copy Address", systemImage: icon)
                }.buttonStyle(CitoPrimaryActionStyle())
            }
        }.accessibilityLabel("Copy Address").accessibilityValue(result == nil ? "" : status).help(status)
    }
}

@MainActor
private struct DirectoryAddress: View {
    let value: String
    let key: CopyFeedbackKey
    @ObservedObject var feedback: CopyFeedback
    let canCopy: Bool
    let copy: () -> Void

    var body: some View {
        let result = feedback.result(for: key)
        HStack(spacing: CitoTokens.Spacing.small) {
            Text(verbatim: value).font(CitoTokens.opaqueValue).textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
            SessionAddressCopyButton(style: .inspector, key: key, feedback: feedback, copy: copy)
                .disabled(!canCopy).fixedSize()
        }
        if result == .failed {
            Text("Could not copy automatically. Select and copy the address above.")
                .font(CitoTokens.meta).foregroundStyle(CitoTokens.foreground(.muted))
        }
    }
}
