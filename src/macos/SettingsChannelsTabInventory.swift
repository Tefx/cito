import AppKit

struct ChannelsPresentation: Equatable {
    let hub: String
    let enabledHubs: [String]
    let inventory: [ChannelSetupItem]
    struct Validity: Equatable {
        let readiness: HubReadiness
        let freshness: ChannelInventoryStatus
        var allowsActions: Bool { readiness == .connected && freshness == .current }
    }
    let validity: Validity
    var freshness: ChannelInventoryStatus { validity.freshness }
    var readiness: HubReadiness { validity.readiness }
    let readyReuseChannels: Set<String>
    let error: ChannelInventoryFailure?
    let refreshPending: Bool
    let editors: [String: ChannelUiState]
    let feedbackDeadlines: [TransientFeedbackStore.Key: Date]
    let user: String
    let principalID: String?
    let paused: Bool
    let ackOnDelivery: Bool
    let attachments: [ChannelAttachment]
    let actionAuthority: ChannelAuthority?
    let inboxNode: String?
    let thisMac: ThisMacHuman?
    let pendingThisMacAttach: Bool?
    let signingIn: Bool
    let inboxCurrent: Bool
    let scope: String
    let revision: Int
    let scopeListener: String?

    var visibleChannels: [ChannelSetupItem] {
        inventory.filter { $0.can_configure_hub == true || $0.hub_ready == true || $0.can_unpair == true }
    }

    var inventoryNotice: String? {
        switch freshness {
        case .unfetched: return "Loading external channels…"
        case .stale: return "Waiting for updated channel settings…"
        case .error: return error == nil ? "Could not load external channels." : nil
        case .current:
            if inventory.isEmpty { return "No external channel plugins are available on this Hub." }
            if !inventory.contains(where: { $0.can_configure_hub == true || $0.hub_ready == true }) {
                return "Not yet enabled by Hub administrator"
            }
            return nil
        }
    }

    var statusSummary: (text: String, tooltip: String, tone: CitoPalette.Status) {
        if inboxCurrent {
            let delivery = inboxDeliveryDetail(attachments)
            return (delivery.summary, delivery.tooltip, paused ? .warning : .success)
        }
        switch readiness {
        case .connected: return ("Waiting for inbox status…", "Waiting for inbox status…", .warning)
        case .offline(let detail):
            return (readiness.availabilityLabel, detail ?? readiness.availabilityLabel, .neutral)
        default:
            let text = readiness.availabilityLabel
            return (text, readiness.requiresAuthentication ? readiness.labelAndDetail : text, readiness.requiresAuthentication ? .warning : .neutral)
        }
    }
}

extension ChannelUiState.Pairing {
    var expiration: Date? { expiresAtMs.map { Date(timeIntervalSince1970: Double($0) / 1000) } }
    var isExpired: Bool { expiration.map { $0 <= Date() } ?? false }
}

struct PairingClipboard {
    let editor: String
    let text: String
    let changeCount: Int
}

// A target read can prove source recovery without turning it into a read of
// the source tab. Record that distinct evidence in local frame order, not by
// comparing revision counters or timestamps owned by different Hubs.
private final class ReuseRecoveryEvidence {
    nonisolated(unsafe) static var association: UInt8 = 0
    var recovered: [String: ChannelAuthority] = [:]
}

extension Companion {
    private var reuseRecovery: ReuseRecoveryEvidence {
        if let evidence = objc_getAssociatedObject(self, &ReuseRecoveryEvidence.association) as? ReuseRecoveryEvidence {
            return evidence
        }
        let evidence = ReuseRecoveryEvidence()
        objc_setAssociatedObject(self, &ReuseRecoveryEvidence.association, evidence, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
        return evidence
    }

    // Called before the visibility gate: a copied pairing command can outlive
    // the Settings window, but it must not outlive its account or code.
    func reconcilePairingClipboard(receivedChannel: String?) {
        guard let root = settingsRoot else { return }
        // Claim the synchronous receipt copy before checking for expiry.
        if let receivedChannel {
            let editor = channelEditorKey(hub: effectiveChannelHub, channel: receivedChannel)
            if let pairing = settingsChannels.editors[editor]?.pairing, case .displayed = pairing.origin,
               let command = pairing.command, feedback.contains(.init(.channelPair, editor)),
               readPasteboardString().utf8.elementsEqual(command.utf8) {
                root.pairingClipboard = .init(editor: editor, text: command, changeCount: appPasteboard.changeCount)
            }
        }
        let now = Date()
        var next: Date?
        for (key, ui) in settingsChannels.editors {
            guard let deadline = ui.pairing?.expiration else { continue }
            if deadline <= now {
                settingsChannels.editors[key]?.clearPairingInstructions()
                feedback.expire(.init(.channelPair, key))
            } else if next.map({ deadline < $0 }) ?? true { next = deadline }
        }
        if let owned = root.pairingClipboard {
            let pairing = settingsChannels.editors[owned.editor]?.pairing
            if appPasteboard.changeCount != owned.changeCount { root.pairingClipboard = nil }
            else if (pairing?.command ?? pairing?.instruction)?.utf8.elementsEqual(owned.text.utf8) != true {
                appPasteboard.clearContents()
                root.pairingClipboard = nil
            }
        }
        guard root.pairingExpiry?.fireDate != next else { return }
        root.pairingExpiry?.invalidate()
        root.pairingExpiry = next.map { deadline in
            let timer = Timer(fire: deadline, interval: 0, repeats: false) { [weak self] _ in
                self?.settingsRoot?.pairingExpiry = nil
                self?.rebuildSettingsPanel(preservingEditor: true, tabs: [.channels])
            }
            RunLoop.main.add(timer, forMode: .common)
            RunLoop.main.add(timer, forMode: .eventTracking)
            return timer
        }
    }

    func hubMatchesMountedChannels(_ action: [String: Any]) -> Bool {
        (action["hub"] as? String ?? effectiveChannelHub) == effectiveChannelHub
    }

    func channelHubMetadata(_ hub: String, in payload: SettingsPayload? = nil) -> Hub? {
        (payload ?? settings)?.hubs.first { $0.name == hub } ?? hubs.first { $0.name == hub }
    }

    func channelPrincipal(for hub: String, in payload: SettingsPayload? = nil) -> String {
        channelHubMetadata(hub, in: payload)?.channelEditorPrincipal ?? "local"
    }

    func channelEditorKey(hub: String, principal: String? = nil, channel: String) -> String {
        "\(hub)|\(principal ?? channelPrincipal(for: hub))|\(channel)"
    }

    func channelDraftKey(scope: String, key: String) -> String {
        "\(scope)|\(key)"
    }

    func channelHubReadiness(_ hub: String) -> HubReadiness {
        let config = settings?.hubs.first { $0.name == hub }
        let live = hubs.first { $0.name == hub }
        // A state-only loss of readiness must veto a cached Settings projection.
        if let config, !config.enabled { return config.readiness }
        if let live, live.readiness != .connected { return live.readiness }
        if let config, let live, config.action_authority != nil, live.action_authority != nil,
           !config.sharesChannelAuthority(with: live) { return .offline(nil) }
        if let config, let principal = live?.authenticatedPrincipal, config.authenticatedPrincipal != principal { return .offline(nil) }
        return (config ?? live)?.readiness ?? .offline(nil)
    }

    private func channelFieldBytes(_ raw: String?, type: String) -> Data {
        let value = raw ?? ""
        if type == "boolean" { return Data([value.trimmedWhitespace.lowercased() == "true" ? 1 : 0]) }
        return Data(value.utf8)
    }

    func channelFreshness(_ hub: String) -> ChannelInventoryStatus {
        settingsChannels.inventoryStatus[hub] ?? .unfetched
    }

    func channelValidity(_ hub: String) -> ChannelsPresentation.Validity {
        .init(readiness: channelHubReadiness(hub), freshness: channelFreshness(hub))
    }

    func canReuseChannel(_ binding: ReusableChannelBinding) -> Bool {
        let source = binding.source_hub
        guard let authority = binding.source_authority, channelHubReadiness(source) == .connected,
              authority.hub == source,
              channelHubMetadata(source)?.action_authority.map({ $0 == authority }) != false,
              hubs.first(where: { $0.name == source })?.action_authority.map({ $0 == authority }) != false else { return false }
        if reuseRecovery.recovered[source] == authority { return true }
        return settingsChannels.inventoryStatus[source].map { $0 == .current } ?? (settingsChannels.errors[source] == nil)
    }

    func channelsPresentation(hub target: String? = nil) -> ChannelsPresentation {
        let hub = target ?? effectiveChannelHub
        let metadata = channelHubMetadata(hub)
        let runtimeHub = hubs.first { $0.name == hub }
        let inventory = settingsChannels.inventory[hub] ?? []
        let user = metadata?.user ?? "local"
        let validity = channelValidity(hub)
        let readiness = validity.readiness
        let scopeEnabled = metadata?.supports_workspace_scope == true && metadata?.human_can_set_scope == true
        let editors = settingsChannels.editors.filter { $0.key.hasPrefix("\(hub)|\(channelPrincipal(for: hub))|") }
        var feedbackDeadlines: [TransientFeedbackStore.Key: Date] = [:]
        for editor in editors.keys {
            for key in [TransientFeedbackStore.Key(.channelPair, editor),
                        channelSaveFeedbackKey(editor, scope: "user"), channelSaveFeedbackKey(editor, scope: "hub")] {
                feedbackDeadlines[key] = feedback.deadline(key)
            }
        }
        let readyReuse = inventory.filter { $0.reusable_binding.map(canReuseChannel) == true }
        let subscription = settingsChannels.subscribedHub == hub ? settingsChannels.subscription : nil
        let failure = subscription?.error.map { ChannelInventoryFailure(message: $0, testRequestID: nil) } ?? settingsChannels.errors[hub]
        return ChannelsPresentation(hub: hub, enabledHubs: enabledChannelHubs, inventory: inventory,
            validity: validity, readyReuseChannels: Set(readyReuse.map(\.id)),
            error: failure, refreshPending: subscription?.request != nil, editors: editors, feedbackDeadlines: feedbackDeadlines,
            user: user, principalID: metadata?.principal_id, paused: metadata?.human_paused ?? false,
            ackOnDelivery: metadata?.human_ack_on_delivery ?? runtimeHub?.human_ack_on_delivery ?? true,
            attachments: metadata?.attachments ?? [], actionAuthority: metadata?.action_authority ?? runtimeHub?.action_authority,
            inboxNode: metadata?.human_listener_id ?? runtimeHub?.human_listener_id,
            thisMac: thisMacHumanHub(hub)?.this_mac_human,
            pendingThisMacAttach: pendingControls.values.first { $0.hub == hub && $0.op == "set_human_device" }?.submitted.attach,
            signingIn: hubSignInPending(hub),
            inboxCurrent: readiness == .connected && metadata?.human_state_status == "current" &&
                runtimeHub?.human_state_status != "stale" && runtimeHub?.human_state_status != "unknown",
            scope: metadata?.human_scope ?? "self", revision: metadata?.human_control_revision ?? 1,
            scopeListener: scopeEnabled ? metadata?.human_listener_id : nil)
    }

    func channelSaveFeedbackKey(_ editor: String, scope: String) -> TransientFeedbackStore.Key {
        // A gateway confirmation belongs only to the Save button when its editor survives.
        scope == "hub" ? .init(.control, "gateway-save", authority: editor) : .init(.channelSave, editor)
    }

    func reconcileChannelSettings(_ value: SettingsPayload, target: String, channelSave: PendingControl?, sourceOp: String?) {
        let previousChannels = settingsChannels.inventory[target]
        let readFailed = value.channel_inventory_status == .error
        let evidence = reuseRecovery
        evidence.recovered = evidence.recovered.filter { source, authority in
            enabledChannelHubs.contains(source) && channelHubMetadata(source)?.action_authority.map { $0 == authority } != false
        }
        if readFailed || value.channel_inventory_status == .stale { evidence.recovered[target] = nil }
        guard let channels = value.channels else { return }
        if !readFailed && channelFreshness(target) == .current {
            for row in channels {
                if let reuse = row.reusable_binding, let authority = reuse.source_authority, reuse.source_hub != target,
                   authority.hub == reuse.source_hub,
                   enabledChannelHubs.contains(reuse.source_hub) {
                    evidence.recovered[reuse.source_hub] = authority
                }
            }
        }
        settingsChannels.inventory[target] = channels
        let principal = channelPrincipal(for: target, in: value)
        for channel in channels {
            let key = channelEditorKey(hub: target, principal: principal, channel: channel.id)
            var ui = settingsChannels.editors[key] ?? ChannelUiState()
            let previous = previousChannels?.first { $0.id == channel.id }
            let preservePairing = sourceOp == "channel_pair" || value.channel_inventory_error != nil
            if sourceOp != "channel_test" && (previous?.status != channel.status || previous?.detail != channel.detail ||
                previous?.warning != channel.warning || previous?.error_origin != channel.error_origin || previous?.hub_ready != channel.hub_ready) {
                ui.testEvidence = nil
            }
            // An older acknowledgement cannot clear a newer draft or a failed
            // save, and test/pair result refreshes are not save acknowledgements.
            var saves = value.channel_inventory_status == .current ? settingsRoot?.committedChannelSaves.removeValue(forKey: key) ?? [:] : [:]
            if previousChannels != nil, let pending = channelSave, pending.channelEditor == key, let entry = pending.channelSave {
                saves[entry.scope] = entry
            }
            var acknowledged: [String: Bool] = [:]
            for (scope, entry) in saves {
                let recovering = channelSave?.channelEditor != key || channelSave?.channelSave?.scope != scope
                var unchanged = true
                for field in channel.fields where field.scope == scope {
                    let draftKey = channelDraftKey(scope: scope, key: field.key)
                    let draft = ui.drafts[draftKey]
                    let projected = channelFieldBytes(field.value, type: field.type)
                    let current = draft.map { channelFieldBytes($0, type: field.type) } ?? projected
                    if let sent = entry.values[field.key] {
                        let submitted = channelFieldBytes(sent, type: field.type)
                        if current == submitted && (!recovering || projected == submitted) {
                            ui.drafts.removeValue(forKey: draftKey)
                        } else { unchanged = false }
                    } else if current != projected { unchanged = false }
                }
                if scope == "hub", let mode = ui.deliveryModeDraft {
                    if mode == entry.deliveryMode && (!recovering || mode.rawValue == channel.inbound_mode) {
                        ui.deliveryModeDraft = nil
                    } else { unchanged = false }
                }
                acknowledged[scope] = unchanged
            }
            let personalSave = acknowledged["user"] != nil
            if channel.configured && channel.status != "pairing_pending" && (personalSave || (!preservePairing &&
                (previous?.configured == false || (!ui.pairingInstruction.isEmpty && (channel.pairing_instruction ?? "").isEmpty)))) {
                if channel.fields.contains(where: { $0.scope == "user" && ui.drafts[channelDraftKey(scope: $0.scope, key: $0.key)] != nil }) || acknowledged["user"] == false {
                    ui.editingPersonal = true
                } else {
                    ui.resetPersonal(preservePendingPair: ui.waitingForPairCode)
                    feedback.expire(.init(.channelPair, key))
                    feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
                }
            }
            if let unchanged = acknowledged["hub"] {
                ui.editingGateway = !unchanged || channel.hub_ready != true
            }
            let command = channel.pairing_command ?? channel.pairing_code
            let samePairing = command.map { ui.pairing?.command?.utf8.elementsEqual($0.utf8) == true } ??
                (channel.pairing_instruction.map { ui.pairing?.instruction.utf8.elementsEqual($0.utf8) == true } ?? false)
            if !preservePairing, let instruction = channel.pairing_instruction, !instruction.isEmpty {
                let expiresAt = channel.expires_at_ms ?? (samePairing ? ui.pairing?.expiresAtMs : nil)
                ui.pairing = .init(origin: ui.pairing?.origin ?? .inventory, instruction: instruction,
                                   command: command, url: channel.pairing_url, expiresAtMs: expiresAt)
            } else if preservePairing && samePairing, let expiresAt = channel.expires_at_ms {
                ui.pairing?.expiresAtMs = expiresAt
            } else if !preservePairing && channel.status != "pairing_pending" && !ui.waitingForPairCode {
                ui.pairing = nil
                feedback.expire(.init(.channelPair, key))
            }
            settingsChannels.editors[key] = ui
            for (scope, unchanged) in acknowledged {
                let gateway = scope == "hub"
                let collapsed = gateway ? channel.hub_ready == true && !ui.editingGateway :
                    isPersonalChannelCollapsed(channel, ui: ui)
                if !gateway || !collapsed {
                    feedback.set(channelSaveFeedbackKey(key, scope: scope),
                                 until: unchanged ? Date().addingTimeInterval(1.5) : nil)
                }
                if unchanged && collapsed, settingsVisible, activeSettingsTab == .channels,
                   let mounted = mountedChannelsSettings, mounted.hub == target, mounted.ownsAuthority(in: self) {
                    mounted.settleFocus(channel: channel.id, scope: scope)
                }
            }
        }
    }

    func isPersonalChannelCollapsed(_ channel: ChannelSetupItem, ui: ChannelUiState) -> Bool {
        channel.hub_ready == true && channel.configured && !ui.editingPersonal && ui.pairingInstruction.isEmpty
    }

    var enabledChannelHubs: [String] {
        settings?.hubs.filter(\.enabled).map(\.name) ?? hubs.filter { $0.enabled != false }.map(\.name)
    }
    var effectiveChannelHub: String {
        let inventory = enabledChannelHubs
        if !settingsChannels.selectedHub.isEmpty { return inventory.contains(settingsChannels.selectedHub) ? settingsChannels.selectedHub : inventory.first ?? "local" }
        return resolvedDefaultHub(requireEnabled: true) ?? inventory.first ?? "local"
    }
    var mountedChannelsSettings: ChannelsSettingsView? {
        settingsPanel?.contentView?.subviews.lazy.compactMap { ($0 as? NSScrollView)?.documentView as? ChannelsSettingsView }.first
    }
    func cancelChannelEditing(in view: ChannelsSettingsView, focused: NSView?) -> Bool {
        guard let focused, focused.isDescendant(of: view) else { return false }
        var ancestor: NSView? = focused
        while let node = ancestor, node !== view {
            for scope in ["hub", "user"] {
                if let row = view.channels.first(where: { node.identifier?.rawValue == "stratum_\(scope):\($0.id)" }) {
                    return cancelChannelEditing(in: view, channel: row, scope: scope)
                }
            }
            ancestor = node.superview
        }
        return false
    }

    @discardableResult
    func cancelChannelEditing(in view: ChannelsSettingsView, channel: ChannelSetupItem, scope: String) -> Bool {
        guard !draftEditFenceActive, let window = settingsPanel, view.ownsAuthority(in: self),
              allowPanelKey("escape", in: window) else { return false }
        syncLiveDraftEditors()
        let hub = view.hub
        let key = channelEditorKey(hub: hub, channel: channel.id)
        let ui = settingsChannels.editors[key]
        let hasDraft = ui?.drafts.keys.contains { $0.hasPrefix(scope + "|") } == true ||
            (scope == "hub" && ui?.deliveryModeDraft != nil)
        guard hasDraft || (scope == "hub" ? ui?.editingGateway : ui?.editingPersonal) == true else { return false }
        let discard = { [weak self, weak window] () -> Bool in
            guard let self, let window, settingsVisible, activeSettingsTab == .channels,
                  view.ownsAuthority(in: self), !draftEditFenceActive,
                  window.makeFirstResponder(nil) else { return false }
            clearChannelDrafts(channel, scope: scope, hub: hub)
            if scope == "hub" { settingsChannels.editors[key]?.editingGateway = false }
            else {
                settingsChannels.editors[key]?.editingPersonal = false
                settingsChannels.editors[key]?.manualEntry = false
            }
            rebuildSettingsPanel(syncFields: false, tabs: [.channels])
            return true
        }
        if hasDraft {
            let target = scope == "hub" ? "shared service" : "personal destination"
            let alert = makeConfirmationAlert(title: "Discard \(target) draft?",
                detail: "Unsaved changes to \(channel.display_name) on \(hub) will be lost.",
                confirm: "Discard Draft", destructive: true)
            presentConfirmationSheet(alert, over: window) { if $0 { _ = discard() } }
            return confirmationSheet?.alert === alert
        }
        return discard()
    }

    func clearChannelDrafts(_ channel: ChannelSetupItem, scope: String, hub: String) {
        let key = channelEditorKey(hub: hub, channel: channel.id)
        settingsRoot?.committedChannelSaves[key]?[scope] = nil
        if scope == "hub" { settingsChannels.editors[key]?.deliveryModeDraft = nil }
        feedback.expire(channelSaveFeedbackKey(key, scope: scope))
        let remaining = settingsChannels.editors[key]?.drafts.filter { !$0.key.hasPrefix(scope + "|") } ?? [:]
        settingsChannels.editors[key]?.drafts = remaining
    }
}
