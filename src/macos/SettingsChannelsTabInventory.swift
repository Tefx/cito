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
        if let owned = root.pairingClipboard {
            let pairing = settingsChannels.editors[owned.editor]?.pairing
            if (pairing?.command ?? pairing?.instruction) != owned.text {
                if appPasteboard.changeCount == owned.changeCount { appPasteboard.clearContents() }
                root.pairingClipboard = nil
            }
        }
        guard let receivedChannel else { return }
        let editor = channelEditorKey(hub: effectiveChannelHub, channel: receivedChannel)
        guard let pairing = settingsChannels.editors[editor]?.pairing, case .displayed = pairing.origin,
              let command = pairing.command, feedback.contains(.init(.channelPair, editor)),
              readPasteboardString().utf8.elementsEqual(command.utf8) else { return }
        root.pairingClipboard = .init(editor: editor, text: command, changeCount: appPasteboard.changeCount)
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

    private func normalizedChannelFieldValue(_ raw: String?, type: String) -> String {
        let value = raw ?? ""
        guard type == "boolean" else { return value }
        return value.trimmedWhitespace.lowercased() == "true" ? "true" : "false"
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
            var acknowledged: (scope: String, values: [String: String], unchanged: Bool)?
            if previousChannels != nil, let pending = channelSave, pending.target == channel.id, pending.hub == target,
               let entry = pending.channelSave {
                let unchanged = channel.fields.filter { $0.scope == entry.scope }.allSatisfy { field in
                    let draft = ui.drafts[channelDraftKey(scope: field.scope, key: field.key)]
                    let current = normalizedChannelFieldValue(draft ?? field.value, type: field.type)
                    if let sent = entry.values[field.key] {
                        return current == normalizedChannelFieldValue(sent, type: field.type)
                    }
                    return draft == nil || current == normalizedChannelFieldValue(field.value, type: field.type)
                }
                let modeUnchanged = ui.deliveryModeDraft == nil || ui.deliveryModeDraft == entry.deliveryMode
                if entry.scope == "hub", modeUnchanged { ui.deliveryModeDraft = nil }
                acknowledged = (scope: entry.scope, values: entry.values, unchanged: unchanged && (entry.scope != "hub" || modeUnchanged))
            }
            for field in channel.fields {
                let draftKey = channelDraftKey(scope: field.scope, key: field.key)
                let submitted = acknowledged?.scope == field.scope ? acknowledged?.values[field.key] : nil
                if let sent = submitted, let draft = ui.drafts[draftKey],
                   normalizedChannelFieldValue(draft, type: field.type) == normalizedChannelFieldValue(sent, type: field.type) {
                    ui.drafts.removeValue(forKey: draftKey)
                } else if submitted == nil && field.type != "secret" &&
                            ui.drafts[draftKey] != nil &&
                            normalizedChannelFieldValue(ui.drafts[draftKey], type: field.type) == normalizedChannelFieldValue(field.value, type: field.type) {
                    ui.drafts.removeValue(forKey: draftKey)
                }
            }
            let personalSave = acknowledged?.scope == "user"
            if channel.configured && channel.status != "pairing_pending" && (personalSave || (!preservePairing &&
                (previous?.configured == false || (!ui.pairingInstruction.isEmpty && (channel.pairing_instruction ?? "").isEmpty)))) {
                if channel.fields.contains(where: { $0.scope == "user" && ui.drafts[channelDraftKey(scope: $0.scope, key: $0.key)] != nil }) || (personalSave && acknowledged?.unchanged == false) {
                    ui.editingPersonal = true
                } else {
                    ui.resetPersonal(preservePendingPair: ui.waitingForPairCode)
                    feedback.expire(.init(.channelPair, key))
                    feedback.expire(channelSaveFeedbackKey(key, scope: "user"))
                }
            }
            if let acknowledged, acknowledged.scope == "hub" {
                ui.editingGateway = !acknowledged.unchanged || channel.hub_ready != true
            }
            if !preservePairing, let instruction = channel.pairing_instruction, !instruction.isEmpty {
                ui.pairing = .init(origin: ui.pairing?.origin ?? .inventory, instruction: instruction,
                                   command: channel.pairing_command ?? channel.pairing_code, url: channel.pairing_url)
            } else if !preservePairing && channel.status != "pairing_pending" && !ui.waitingForPairCode {
                ui.pairing = nil
                feedback.expire(.init(.channelPair, key))
            }
            settingsChannels.editors[key] = ui
            if let acknowledged {
                let gateway = acknowledged.scope == "hub"
                let collapsed = gateway ? channel.hub_ready == true && !ui.editingGateway :
                    isPersonalChannelCollapsed(channel, ui: ui)
                if !gateway || !collapsed {
                    feedback.set(channelSaveFeedbackKey(key, scope: acknowledged.scope),
                                 until: acknowledged.unchanged ? Date().addingTimeInterval(1.5) : nil)
                }
                if acknowledged.unchanged && collapsed, settingsVisible, activeSettingsTab == .channels,
                   let mounted = mountedChannelsSettings, mounted.hub == target, mounted.ownsAuthority(in: self) {
                    mounted.settleFocus(channel: channel.id, scope: acknowledged.scope)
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
                    cancelChannelEditing(in: view, channel: row, scope: scope)
                    return true
                }
            }
            ancestor = node.superview
        }
        return false
    }

    func cancelChannelEditing(in view: ChannelsSettingsView, channel: ChannelSetupItem, scope: String) {
        guard !draftEditFenceActive, let window = settingsPanel, view.ownsAuthority(in: self),
              allowPanelKey("escape", in: window) else { return }
        syncLiveDraftEditors()
        let hub = view.hub
        let key = channelEditorKey(hub: hub, channel: channel.id)
        let ui = settingsChannels.editors[key]
        let hasDraft = ui?.drafts.keys.contains { $0.hasPrefix(scope + "|") } == true ||
            (scope == "hub" && ui?.deliveryModeDraft != nil)
        guard hasDraft || (scope == "hub" ? ui?.editingGateway : ui?.editingPersonal) == true else { return }
        let discard = { [weak self, weak window] in
            guard let self, let window, settingsVisible, activeSettingsTab == .channels,
                  view.ownsAuthority(in: self), !draftEditFenceActive,
                  window.makeFirstResponder(nil) else { return }
            clearChannelDrafts(channel, scope: scope, hub: hub)
            if scope == "hub" { settingsChannels.editors[key]?.editingGateway = false }
            else { settingsChannels.editors[key]?.resetPersonal() }
            rebuildSettingsPanel(syncFields: false, tabs: [.channels])
        }
        if hasDraft {
            let target = scope == "hub" ? "shared service" : "personal destination"
            let alert = makeConfirmationAlert(title: "Discard \(target) draft?",
                detail: "Unsaved changes to \(channel.display_name) on \(hub) will be lost.",
                confirm: "Discard Draft", destructive: true)
            presentConfirmationSheet(alert, over: window) { if $0 { discard() } }
        } else { discard() }
    }

    func clearChannelDrafts(_ channel: ChannelSetupItem, scope: String, hub: String) {
        let key = channelEditorKey(hub: hub, channel: channel.id)
        if scope == "hub" { settingsChannels.editors[key]?.deliveryModeDraft = nil }
        if scope == "user" {
            feedback.expire(.init(.channelPair, key))
            feedback.expire(channelSaveFeedbackKey(key, scope: scope))
        }
        for field in channel.fields where field.scope == scope {
            settingsChannels.editors[key, default: ChannelUiState()].drafts.removeValue(forKey: channelDraftKey(scope: field.scope, key: field.key))
        }
    }
}
