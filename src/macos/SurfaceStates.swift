import AppKit

extension Companion {
    struct FleetRoute: Hashable {
        let scopedID: String, hostID: String
        init(_ entry: FleetEntry) { scopedID = entry.scoped_id; hostID = entry.host_id }
    }
    struct HostNameEditor: Equatable {
        enum Settlement: Equatable { case idle, pending(owner: DiagnosticOwner, submitted: String), saved, error(String) }
        var draft: String?
        var settlement: Settlement = .idle
    }
    struct PendingHubSave: Equatable {
        let profile: HubFormProfile
        let requestId: String
        let generation: Int
        let nameExplicit: Bool
    }
    struct HostHubSubmission: Equatable {
        let requestId: String
        let port: Int
    }
    struct HostHubPortState: Equatable {
        var submission: HostHubSubmission?
        var pending: Bool { submission != nil }
        var error: HubInlineError?
        var draft: String?
    }
    struct SettingsChannelsState {
        var selectedHub = ""
        struct Subscription {
            enum Phase { case waiting(String, previousError: String?), observing, failed(String?) }
            let hub: String
            var phase: Phase
            var request: String? { if case .waiting(let request, _) = phase { return request }; return nil }
            var error: String? {
                switch phase {
                case .waiting(_, let message), .failed(let message): return message
                case .observing: return nil
                }
            }
        }
        var subscription: Subscription?
        var subscribedHub: String { subscription?.hub ?? "" }

        func shouldSubscribe(to hub: String, explicitly: Bool) -> Bool {
            guard let subscription, subscription.hub == hub else { return true }
            if case .failed = subscription.phase { return explicitly }
            return false
        }

        var inventory: [String: [ChannelSetupItem]] = [:]
        var inventoryStatus: [String: ChannelInventoryStatus] = [:]
        var errors: [String: ChannelInventoryFailure] = [:]
        var editors: [String: ChannelUiState] = [:]
    }
    struct ControlAuthority: Hashable {
        let endpoint: String
        let endpointIsResolved: Bool
        let epoch: UInt64?
        let authMode: String
        let principal: String?
        let legacyUser: String?
        let wire: ChannelAuthority?

        init(_ hub: Hub) {
            wire = hub.action_authority
            endpoint = hub.action_authority?.endpoint ?? hub.resolvedEndpoint
            endpointIsResolved = hub.action_authority != nil || hub.endpoint != nil
            epoch = hub.authority_epoch
            authMode = hub.auth_mode
            principal = hub.authenticatedPrincipal
            legacyUser = principal == nil ? hub.user : nil
        }
    }
    struct ControlTarget: Hashable {
        enum Object: Hashable {
            case hub, signIn, reconnect, action(String), channel(String), session(harness: String, id: Data), listener(String)
        }
        let hub: String
        let authority: ControlAuthority?
        let op: String
        let object: Object
    }
    enum ActionSurface { case menu, settings, directory }
    enum InlineTarget { case banner, hostPort, hubForm, directoryQuery, directoryAction }
    enum BannerScope: Equatable {
        case menu(hub: String)
        case settings(SettingsTab, hub: String)
        case directory(DirectoryMode, hub: String, visit: Int)

        var surface: ActionSurface {
            switch self {
            case .menu: return .menu
            case .settings: return .settings
            case .directory: return .directory
            }
        }

        var hub: String {
            switch self {
            case .menu(let hub), .settings(_, let hub), .directory(_, let hub, _): return hub
            }
        }
    }
    struct DiagnosticOwner: Equatable {
        let requestID: String?
        let scope: BannerScope
        let op: String
        let hub: String
        let target: String
        let inlineTarget: InlineTarget
        var control: ControlTarget? = nil
    }
    struct Diagnostic: Equatable {
        let message: String
        let owner: DiagnosticOwner?
        let advisory: Bool

        init(_ message: String, owner: DiagnosticOwner? = nil, advisory: Bool = false) {
            self.message = message
            self.owner = owner
            self.advisory = advisory
        }

        // A visible projection claims the specific receipt, not its wording or tone.
        func isRepresented(by projectedOwner: DiagnosticOwner?) -> Bool {
            guard let owner, let request = owner.requestID, let projectedOwner else { return false }
            return request == projectedOwner.requestID && owner.control == projectedOwner.control &&
                owner.hub == projectedOwner.hub && owner.op == projectedOwner.op && owner.target == projectedOwner.target
        }
    }
    typealias HubInlineError = Diagnostic
    struct PendingControl {
        struct ChannelSave {
            let scope: String
            let values: [String: String]
            let deliveryMode: ChannelDeliveryMode?
        }

        let op: String, hub: String, target: String
        let appCheck: Bool
        var purgesData = false
        let bannerOwner: DiagnosticOwner
        let channelEditor: String?
        let submitted: ReceiptTarget
        var expectedAuthority: ChannelAuthority?
        var channelSave: ChannelSave?
        var channelReset: (hub: Bool, user: Bool, submitted: ChannelUiState)?
    }

    func thisMacHumanHub(_ name: String) -> Hub? {
        // A live row that no longer vouches for a binding must not fall back
        // to an older Settings row. A disconnected slot can still allow detach.
        let hub = hubs.first { $0.name == name } ?? (!hasRenderedState ? settings?.hubs.first { $0.name == name } : nil)
        return hub?.enabled == true ? hub : nil
    }

    func setHumanDevice(attach: Bool, on displayed: Hub, from surface: ActionSurface, confirmingIn window: NSWindow? = nil, invoker: NSView? = nil) {
        guard let authority = displayed.action_authority, let binding = displayed.this_mac_human else { return }
        let name = displayed.name
        let isCurrent = { [weak self] in
            guard let self, !draftEditFenceActive,
                  let current = thisMacHumanHub(name), current.action_authority == authority,
                  let projected = current.this_mac_human, projected.state == binding.state, projected.binding == binding.binding,
                  !isPending("set_human_device", hub: name) else { return false }
            return attach ? projected.state == .detached && projected.can_attach : projected.state == .attached && projected.can_detach
        }
        let stale = { [weak self] in
            guard let self else { return }
            updateActionBanner("This Mac’s Inbox attachment changed. Review the current attachment before trying again.",
                               owner: bannerOwner(surface: surface, op: "set_human_device", hub: name))
            if surface == .settings { rebuildSettingsPanel(tabs: []) }
            else if surface == .menu { rebuild(preservingEditor: true) }
        }
        let submit = { [weak self] in
            guard let self, isCurrent() else { stale(); return }
            emit(["op": "set_human_device", "hub": name, "attach": attach,
                  "expected_authority": authority.wireValue,
                  "expected_binding": binding.binding?.wireValue as Any? ?? NSNull()], from: surface)
        }
        if !attach, let window {
            let alert = makeConfirmationAlert(title: "Detach This Mac from \(name)?",
                detail: "This Mac stops receiving this Inbox. Other Macs, shared Inbox settings, and personal channels are unchanged.",
                confirm: "Detach This Mac", destructive: true)
            presentConfirmationSheet(alert, over: window, from: invoker,
                binding: .init(isCurrent: isCurrent, showStaleNotice: stale)) { if $0 { submit() } }
        } else { submit() }
    }

    var hostNameSettings: HostNameSettings? { settings?.host_name }
    func editHostName(_ draft: String) {
        guard !draftEditFenceActive else { return }
        hostNameEditor.draft = draft
        if case .pending = hostNameEditor.settlement {} else { hostNameEditor.settlement = .idle }
    }
    func saveHostName() {
        guard !draftEditFenceActive, let hostNameSettings, !hostNameSettings.env_override, let draft = hostNameEditor.draft else { return }
        if case .pending = hostNameEditor.settlement { return }
        let request = UUID().uuidString
        let owner = bannerOwner(surface: .settings, op: "set_host_name", requestID: request)
        clearBannerForRetry(owner)
        hostNameEditor.settlement = .pending(owner: owner, submitted: draft)
        emit(["op": "set_host_name", "host_name": draft, "request_id": request], from: .settings)
    }
    // AppKit may not send textDidChange until composition commits. Only mounted
    // draft controls participate; the directory search field is navigation.
    private var liveSettingsDrafts: [(field: NSTextField, text: String)] {
        settingsFieldControls.compactMap { id, field in
            guard let editor = field.currentEditor() else { return nil }
            let baseline: String
            switch id {
            case "host_name": baseline = hostNameEditor.draft ?? hostNameSettings?.configured ?? ""
            case "host_hub_port": baseline = hostPort.draft ?? settings?.host_hub.port.description ?? "4291"
            default:
                if let key = HubFormState.fieldKeys[id], hubForm.isOpen { baseline = hubForm[keyPath: key] }
                else if let view = field.delegate as? ChannelsSettingsView, let (channel, schema) = view.channelField(id) {
                    baseline = view.fieldText(channel: channel, schema: schema, in: self)
                } else { return nil }
            }
            let text = editor.string
            guard (editor as? NSTextInputClient)?.hasMarkedText() == true || !text.utf8.elementsEqual(baseline.utf8) else { return nil }
            return (field, text)
        }
    }

    func syncLiveDraftEditors(only ending: NSTextField? = nil) {
        guard !draftEditFenceActive else { return }
        if ending == nil || ending === renameField, let text = renameField?.currentEditor()?.string { sessionRenameDraft?.text = text }
        if let field = directoryRenameSheet?.input, ending == nil || ending === field, let editor = field.currentEditor(),
           (editor as? NSTextInputClient)?.hasMarkedText() != true, !editor.string.utf8.elementsEqual(field.stringValue.utf8) {
            field.stringValue = editor.string
        }
        if let field = composerInputField, ending == nil || ending === field, let editor = field.currentEditor(),
           (editor as? NSTextInputClient)?.hasMarkedText() != true, !editor.string.utf8.elementsEqual(field.stringValue.utf8) {
            field.stringValue = editor.string
            reconcileComposerDraftEdit()
        }
        for (field, text) in liveSettingsDrafts where ending == nil || ending === field {
            guard let id = field.identifier?.rawValue else { continue }
            switch id {
            case "host_name": editHostName(text); refreshMountedHostNameFeedback()
            case "host_hub_port": editHostPort(text)
            default:
                if let key = HubFormState.fieldKeys[id] { editHubField(key, text) }
                else if let view = field.delegate as? ChannelsSettingsView, let (channel, schema) = view.channelField(id) {
                    view.updateDraft(text, channel: channel, schema: schema, in: self)
                }
            }
        }
    }

    var hasUnsavedDrafts: Bool {
        sessionRenameDraft.map { !(renameField?.currentEditor()?.string ?? $0.text).utf8.elementsEqual($0.initialTitle.utf8) } == true ||
            (renameField?.currentEditor() as? NSTextInputClient)?.hasMarkedText() == true ||
            directoryRenameSheet.map { rename in
                let editor = rename.input.currentEditor()
                return !(editor?.string ?? rename.input.stringValue).utf8.elementsEqual(rename.peer.title.utf8) ||
                    (editor as? NSTextInputClient)?.hasMarkedText() == true
            } == true ||
            hasUnsavedComposerText ||
            !liveSettingsDrafts.isEmpty || hubForm.hasUnsavedDraft ||
            hostNameEditor.draft != nil || hostPort.draft.map { $0 != settings?.host_hub.port.description } == true ||
            settingsChannels.editors.values.contains { !$0.drafts.isEmpty || $0.deliveryModeDraft != nil }
    }

    func openHubSettings(hub name: String, edit: Bool) {
        guard !draftEditFenceActive || !edit else { return }
        if !settingsVisible || activeSettingsTab != .hubs || mountedUpdates != nil {
            openSettingsPanel(tab: .hubs)
        } else if !headless, let window = settingsPanel, !window.isKeyWindow {
            presentPanel(window)
        }
        guard activeSettingsTab == .hubs,
              let window = settingsPanel, let root = window.contentView else { return }
        if (!edit || hubForm.initialHub?.name != name),
           !allowReplacingHubDraft("opening settings for \(name)") { return }
        let hub = resolvedSettingsHubs.first { $0.name == name }
        if edit, let hub {
            if hubForm.initialHub?.name != name {
                guard window.makeFirstResponder(nil) else { return }
                hubForm = HubFormState(editing: hub)
            }
            rebuildSettingsPanel(preservingEditor: false, revealAddHub: true, syncFields: false, tabs: [.hubs])
            let readiness = hub.readiness
            let tokenField = readiness == .tokenMissing || readiness == .tokenRejected
                ? settingsFieldControls["settings_hub_token"] : nil
            if let field = tokenField ?? hubFormFocusTarget() {
                field.scrollToVisible(field.bounds)
                window.makeFirstResponder(field)
            }
        } else if !edit {
            if hubForm.isOpen || hub?.enabled == false {
                guard window.makeFirstResponder(nil) else { return }
                hubForm = HubFormState()
                if hub?.enabled == false {
                    // Enable lives in the row's options, not in the edit form.
                    settingsRoot?.hubMenu = name
                    repaintHubOptions(focus: "toggle_hub:\(name)")
                    return
                }
                rebuildSettingsPanel(preservingEditor: false, syncFields: false, tabs: [.hubs])
            }
            if let row: NSView = findView(in: root, id: "settings_hub:\(name)") {
                row.scrollToVisible(row.bounds)
            }
        }
    }

    func configureHumanChannels(on hub: String) {
        closeStatusPopover()
        openSettingsPanel(tab: .channels, channelHub: hub.isEmpty ? nil : hub)
    }

    func normalizeHubName(_ raw: String) -> String {
        // Match Rust's Unicode White_Space trim and preserve valid explicit names.
        let name = raw.replacingOccurrences(of: #"\A\p{White_Space}+|\p{White_Space}+\z"#,
                                            with: "", options: .regularExpression)
        if name == "local" || (name.lowercased() != "local" &&
            name.range(of: #"\A[A-Za-z0-9][A-Za-z0-9_-]{0,31}\z"#, options: .regularExpression) != nil) {
            return name
        }
        let ascii = name.replacingOccurrences(of: "[^A-Za-z0-9]+", with: "-", options: .regularExpression)
        let normalized = String(ascii.drop(while: { $0 == "-" }).prefix(32))
        let slug = normalized.hasSuffix("-") ? String(normalized.dropLast()) : normalized
        return slug.lowercased() == "local" ? "" : slug
    }

    @discardableResult
    func settleHostName(_ frame: ReceiptEnvelope) -> Bool {
        guard case let .pending(owner, submitted) = hostNameEditor.settlement,
              frame.request_id == owner.requestID, frame.operation == owner.op,
              frame.failed || frame.committed == true else { return false }
        if hostNameEditor.draft?.unicodeScalars.elementsEqual(submitted.unicodeScalars) != true { hostNameEditor.settlement = .idle }
        else if frame.failed && frame.committed != true {
            hostNameEditor.settlement = .error(frame.error ?? "Could not save the host name.")
        } else {
            hostNameEditor.settlement = .saved
            reconcileHostName(hostNameSettings)
        }
        if frame.committed == true, let warning = frame.warning, !warning.isEmpty {
            updateActionBanner(warning, owner: owner, advisory: true)
        }
        return true
    }

    func reconcileHostName(_ projection: HostNameSettings?) {
        guard hostNameEditor.settlement == .saved, let projection, let draft = hostNameEditor.draft else { return }
        if (projection.configured ?? "").unicodeScalars.elementsEqual(draft.unicodeScalars) { hostNameEditor.draft = nil }
    }

    func controlTextDidEndEditing(_ obj: Notification) {
        if let field = obj.object as? NSTextField { syncLiveDraftEditors(only: field) }
        if let field = obj.object as? NSTextField, field === settingsFieldControls["settings_hub_url"] {
            let endpoint = hubForm.knownEndpoint(knownHubs: settings?.hubs ?? hubs)
            hubForm.resolveToken(endpoint: endpoint, commit: true)
            hubForm.resolveTrust(endpoint: endpoint, commit: true)
            refreshMountedHubTrust()
        }
        // Wait until AppKit releases the shared field editor before replacing views.
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.flushDeferredSettings()
            if self.menuState.rebuildDeferred { self.rebuild(preservingEditor: true) }
        }
    }

    func control(_ control: NSControl, textShouldBeginEditing fieldEditor: NSText) -> Bool {
        !draftEditFenceActive || control === directorySearchField
    }

    func controlTextDidChange(_ obj: Notification) {
        if let field = obj.object as? NSSearchField, field === directorySearchField {
            updateDirectoryQuery(field.stringValue)
            return
        }
        guard !draftEditFenceActive else { return }
        if let field = obj.object as? NSTextField, field === renameField {
            sessionRenameDraft?.text = field.stringValue
            return
        }
        if let field = obj.object as? NSTextField, field === directoryRenameSheet?.input {
            if directoryRenameSheet?.validationError != nil {
                directoryRenameSheet?.validationError = nil
                refreshDirectoryRenameSheet()
            }
            return
        }
        if let field = obj.object as? NSTextField, field === composerInputField { reconcileComposerDraftEdit() }
        if let field = obj.object as? NSTextField, field.identifier?.rawValue == "host_hub_port" {
            editHostPort(field.stringValue)
        }
        if let field = obj.object as? NSTextField, let id = field.identifier?.rawValue, let key = HubFormState.fieldKeys[id] {
            editHubField(key, field.stringValue)
        }
    }

    private func editHostPort(_ text: String) {
        hostPort.draft = text
        feedback.expire(.init(.hostPort))
        hostPort.error = nil
        refreshMountedHostPortFeedback()
    }

    private func editHubField(_ key: WritableKeyPath<HubFormState, String>, _ text: String) {
        let wasReviewing = hubForm.reviewingInvite
        hubForm.draft.generation += 1
        let editingURL = key == \.url
        if editingURL { hubForm.draft.urlEdited = true }
        hubForm[keyPath: key] = text
        if hubForm.error?.owner != nil {
            hubForm.error = nil
            refreshMountedHubFormFeedback()
        }
        refreshMountedOIDCDisclosure()
        if hubForm.isInviteDraft || hubForm.join != nil { hubForm.parseRequest = "" }
        if editingURL || (key == \.draft.name && hubForm.draft.name.trimmedWhitespace.isEmpty && hubForm.draft.proposedName == nil) {
            requestHubPreview()
        }
        settingsFieldControls["settings_hub_name"]?.setEntryPlaceholder(hubNamePlaceholder)
        if wasReviewing != hubForm.reviewingInvite {
            refreshMountedHubFormFeedback()
            refreshMountedHubInviteFeedback()
        }
    }

    func requestHubPreview() {
        guard hubForm.parseRequest.isEmpty else { return }
        // Preview requests trim authored text. For an untouched saved URL,
        // preserve significant trailing path whitespace via its canonical endpoint.
        let url = hubForm.urlChanged ? hubForm.effectiveURL : (hubForm.initialHub?.endpoint ?? hubForm.effectiveURL)
        let scheme = url.lowercased()
        if hubForm.isInviteDraft || url == "local" || url == "local://" ||
            ["http://", "https://"].contains(where: { scheme.hasPrefix($0) && url.count > $0.count }) {
            hubForm.parseRequest = UUID().uuidString
            var action: [String: Any] = ["op":"paste_hub_invite", "invite":url, "parse_only":true, "request_id":hubForm.parseRequest]
            if hubForm.isEditing { action["original_name"] = hubForm.originalName }
            emit(action)
        }
    }

}
