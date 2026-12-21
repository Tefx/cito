import AppKit

func channelTestControlID(_ channel: String) -> String {
    #if CITO_HEADLESS_ORACLE
    return oracleChannelTestControlID(channel)
    #else
    return "channel_send_test:\(channel)"
    #endif
}

// Manifest copy can exceed a whole action row. Keep the complete title in
// accessibility and help, and use a short operation name at every width.
func channelActionTitle(_ title: String, fallback: String, symbol: String? = nil) -> String {
    MenuControl.intrinsicWidth(title, leadingSymbol: symbol) <= 130 ? title : fallback
}

func channelTestResult(_ channel: ChannelSetupItem, ui: ChannelUiState?) -> ChannelUiState.TestResult? {
    ui?.testEvidence?.visible(overWarning: channel.warning == true)
}

func channelDetailColor(_ channel: ChannelSetupItem?, result: ChannelUiState.TestResult?) -> NSColor {
    if result?.tone == .failure { return CitoPalette.dangerText }
    if result?.tone == .advisory || channel?.warning == true { return CitoPalette.warningText }
    return CitoPalette.secondaryText
}

func channelStatus(_ channel: ChannelSetupItem?, readiness: HubReadiness,
                           freshness: ChannelInventoryStatus) -> (String, CitoPalette.Status) {
    guard readiness == .connected else { return (readiness.availabilityLabel, .neutral) }
    guard freshness == .current, let channel else { return ("Status Unknown", .neutral) }
    if channel.has_hub_service == true, channel.hub_ready != true, channel.can_unpair == true {
        return ("Service Not Ready", .warning)
    }
    switch channel.status {
    case "ready": return ("Connected", .success)
    case "paused": return ("Paused", .warning)
    case "pairing_pending": return ("Pairing…", .information)
    case "error": return ("Error", .danger)
    default: return (channel.hub_provided || channel.status == "hub_ready" ? "Account Not Paired" : "Not Set Up", .neutral)
    }
}

func updateChannelStatus(_ label: NSTextField, _ text: String, _ status: CitoPalette.Status) {
    label.stringValue = text
    label.toolTip = text
    label.setAccessibilityLabel(text)
    label.textColor = status.textColor
    label.frame.size.width = label.requiredSingleLineWidth
}

enum HubServiceState {
    case hidden, readOnly, summary, editor

    init(_ channel: ChannelSetupItem, editing: Bool) {
        if channel.has_hub_service == true, channel.can_configure_hub == true {
            self = editing || channel.hub_ready != true ? .editor : .summary
        } else if channel.has_hub_service == true || channel.supports_outbound_only == true,
                  channel.hub_ready == true || channel.error_origin == "hub" {
            self = .readOnly
        } else {
            self = .hidden
        }
    }

    func title(_ channel: ChannelSetupItem) -> String {
        let name = channel.service_label.flatMap { $0.trimmedWhitespace.isEmpty ? nil : $0 } ?? channel.display_name
        guard channel.hub_ready == true else { return "\(channel.display_name) Service" }
        let delivery = channel.projectedDeliveryMode == .outboundOnly ? "Alerts only" : "Replies enabled"
        let editingMode = self == .editor && channel.supports_outbound_only == true
        return editingMode ? "\(name) · Current: \(delivery)" : "\(name) · \(delivery)"
    }

    func status(_ channel: ChannelSetupItem?, readiness: HubReadiness,
                freshness: ChannelInventoryStatus) -> (String, CitoPalette.Status)? {
        // Cached rows may keep an editor mounted, but do not prove service health.
        guard readiness == .connected, freshness == .current, let channel else { return nil }
        if channel.error_origin == "hub" { return ("Service needs attention", .danger) }
        guard self == .editor, channel.hub_ready != true else { return nil }
        let missing = channel.fields.filter {
            $0.scope == "hub" && $0.hidden != true && $0.required && !$0.configured && ($0.value ?? "").trimmedWhitespace.isEmpty
        }
        let label = missing.count == 1 ? missing.first?.label.trimmedWhitespace : nil
        return (label.flatMap { $0.isEmpty ? nil : "\($0) Required" } ?? "Service Setup Required", .neutral)
    }
}

enum ChannelDeliveryMode: String, CaseIterable {
    case primary
    case outboundOnly = "outbound_only"

    var title: String { self == .primary ? "Replies & Alerts (Primary)" : "Alerts Only (Shared Bot)" }
}

extension ChannelSetupItem {
    fileprivate var projectedDeliveryMode: ChannelDeliveryMode { inbound_mode.flatMap(ChannelDeliveryMode.init(rawValue:)) ?? .primary }

    func settingsFieldID(_ field: ChannelFieldItem) -> String {
        let prefix = "channel_field:\(id):"
        return fields.contains { $0.key == field.key && $0.scope != field.scope }
            ? prefix + field.scope + ":" + field.key : prefix + field.key
    }

    func editorDeliveryMode(_ ui: ChannelUiState?) -> ChannelDeliveryMode {
        ui?.deliveryModeDraft ?? projectedDeliveryMode
    }
}

extension Companion {
    func buildChannelsTab(in scroll: NSScrollView, renderedHub: String) {
        let inset = CitoMetrics.settingsInset
        let cardWidth = scroll.contentSize.width - 2 * inset
        let stratumWidth = cardWidth - 24
        let stratumTextWidth = stratumWidth - 24
        let allowance = settingsScrollerAllowance(scroll)
        let inbox = channelsPresentation(hub: renderedHub)
        let inventoryCurrent = inbox.freshness == .current
        let visibleChannels = inbox.visibleChannels
        let channelsView: ChannelsSettingsView
        let inboxBottom: CGFloat
        if let mounted = scroll.documentView as? ChannelsSettingsView, mounted.hub == renderedHub,
           !channelsAuthorityInvalidated, mounted.canRetainInbox(for: inbox, in: self) {
            guard let bottom = mounted.replaceDestinationsIfNeeded(inbox) else {
                // SettingsSurface clears the registry before delegating a tab build.
                for channel in mounted.channels {
                    let ids = channel.fields.map(channel.settingsFieldID) + ["pairing_instruction:\(channel.id)"]
                    for id in ids { settingsFieldControls[id] = findView(in: mounted, id: id, as: NSTextField.self) }
                }
                mounted.refreshMountedActions()
                mounted.refreshMountedInbox()
                return
            }
            channelsView = mounted
            inboxBottom = bottom
        } else {
            channelsView = ChannelsSettingsView(inbox: inbox, authority: channelHubMetadata(renderedHub), companion: self)
            channelsView.frame.size.width = scroll.contentSize.width
            channelsView.identifier = NSUserInterfaceItemIdentifier(SettingsTab.channels.scrollId)
            inboxBottom = mountInbox(inbox, in: channelsView, frame: NSRect(x: inset,
                y: channelsView.bounds.height - CitoMetrics.inlineGap, width: cardWidth, height: 0))
        }
        let section = textLabel("Personal Destinations", .zero, size: CitoMetrics.rowText, weight: .semibold)
        let headingHeight = section.measuredIntrinsicHeight
        section.frame = NSRect(x: inset, y: inboxBottom - CitoMetrics.groupGap - headingHeight, width: cardWidth, height: headingHeight)
        section.identifier = NSUserInterfaceItemIdentifier("external_channels_heading")
        makeAccessible(section, role: .staticText, name: section.stringValue)
        section.autoresizingMask = [.width]
        channelsView.addSubview(section)
        let retry = MenuControl("Retry", frame: NSRect(x: 0, y: section.frame.minY, width: 0, height: headingHeight + 2))
        retry.identifier = NSUserInterfaceItemIdentifier("retry_channel_inventory")
        retry.setAccessibilityLabel("Retry loading external channels")
        retry.frame.size.width = retry.reservedWidth
        retry.frame.origin.x = section.frame.maxX - retry.frame.width
        section.frame.size.width -= retry.frame.width + CitoMetrics.relatedGap
        retry.autoresizingMask = [.minXMargin, .minYMargin]
        retry.isHidden = true
        retry.pressed = { [weak self, weak channelsView] in
            guard let self, let channelsView, channelsView.ownsAuthority(in: self),
                  settingsChannels.subscription?.request == nil else { return }
            emit(["op": "open_settings", "hub": renderedHub], from: .settings)
            channelsView.refreshMountedInbox()
        }
        channelsView.addSubview(retry)
        var chCursorY = section.frame.minY - CitoMetrics.inlineGap
        var serviceRows: [NSView] = []
        for (index, ch) in visibleChannels.enumerated() {
            if index > 0 { chCursorY -= CitoMetrics.relatedGap }
            let visibleFields = ch.fields.filter { $0.hidden != true }
            let channelKey = channelEditorKey(hub: renderedHub, channel: ch.id)
            let channelUi = inbox.editors[channelKey] ?? ChannelUiState()
            let instruction = channelUi.pairingInstruction
            let instructionFont = NSFont.monospacedSystemFont(ofSize: CitoMetrics.supportingText, weight: .semibold)
            let instructionHeight = instruction.isEmpty ? 0 : max(16, measureWrappedHeight(instruction, width: stratumTextWidth - allowance, font: instructionFont))
            let guide = (ch.setup_guide ?? []).joined(separator:"\n")
            let hubFields = visibleFields.filter { $0.scope == "hub" && ch.can_configure_hub == true }
            let disclosure = ch.can_edit_personal == true && ch.pairing_supported && ch.can_pair == true && ch.pairing_manual_disclosure == true
            let manualExpanded = channelUi.manualEntry
            let userFields = visibleFields.filter { $0.scope != "hub" }
            let gatewayActive = ch.hub_ready == true
            let canUnpair = ch.can_unpair == true
            let formFields = !gatewayActive || ch.can_edit_personal != true || (disclosure && !manualExpanded) ? [] : userFields
            let service = HubServiceState(ch, editing: channelUi.editingGateway)
            let showHubStratum = service != .hidden
            let hubFieldsH = CGFloat(hubFields.count) * 26
            let userFieldsH = CGFloat(formFields.count) * 26 + (gatewayActive && disclosure ? 24 : 0)
            let hubGatewayExpanded = service == .editor
            let deliveryModeHeight: CGFloat = hubGatewayExpanded && ch.supports_outbound_only == true ? 30 : 0
            let personalCollapsed = isPersonalChannelCollapsed(ch, ui: channelUi)
            let reusableBinding = inventoryCurrent && !personalCollapsed && gatewayActive && instruction.isEmpty && !manualExpanded ? ch.reusable_binding : nil
            let showPersonalGuide = !hubGatewayExpanded && gatewayActive && !ch.configured
            let showGuide = hubGatewayExpanded || showPersonalGuide
            let guideH: CGFloat = showGuide && !guide.isEmpty ? measureWrappedHeight(guide, width: stratumTextWidth - allowance, font: .systemFont(ofSize: CitoMetrics.rowText)) : 0
            let guideURL = showGuide ? ch.setupGuideUrl : nil
            let guideLinkHeight: CGFloat = guideURL == nil ? 0 : 26
            let guideSpace = guideH + guideLinkHeight
            let personalGuideSpace = showPersonalGuide ? guideSpace : 0
            let currentUser = inbox.user
            let gatewayHasClear = ch.can_configure_hub == true && ch.can_clear_hub == true
            let hubTitleText = service.title(ch)
            let gatewayStatus = statusLabel("", frame: NSRect(x: 0, y: 0, width: stratumTextWidth, height: 16), status: .neutral, size: CitoMetrics.supportingText)
            let hubTitle = textLabel(hubTitleText, .zero, size: CitoMetrics.rowText, weight: .semibold)
            hubTitle.maximumNumberOfLines = 0
            hubTitle.cell?.wraps = true
            hubTitle.lineBreakMode = .byWordWrapping
            let manageWidth = service == .summary ? MenuControl.intrinsicWidth("Manage Service…", paddingX: 7) + CitoMetrics.inlineGap : 0
            let moreWidth = gatewayHasClear && !hubGatewayExpanded ? MenuControl.intrinsicWidth("More", paddingX: 8) + CitoMetrics.inlineGap : 0
            let statusWidth = service.status(ch, readiness: inbox.readiness, freshness: inbox.freshness).map {
                measureTextWidth($0.0, font: .systemFont(ofSize: CitoMetrics.supportingText, weight: .medium)) + CitoMetrics.relatedGap
            } ?? 0
            let titleWidth = stratumTextWidth - allowance - manageWidth - moreWidth - statusWidth - CitoMetrics.relatedGap
            let serviceHeaderHeight = max(22, hubTitle.measuredHeight(forWidth: titleWidth))
            // Mode-only rows use the compact summary spacing, without a Manage button.
            let serviceInset: CGFloat = service == .summary || ch.has_hub_service != true ? 4 : 7
            let hubStratumH: CGFloat = !showHubStratum ? 0 : hubGatewayExpanded
                ? 40 + serviceHeaderHeight + guideSpace + hubFieldsH + deliveryModeHeight : serviceHeaderHeight + 2 * serviceInset
            let collapsedSummary = ch.display_label ?? userFields.first?.value ?? "Paired"
            let confirmedSummary = collapsedSummary + " · ✓ Saved"
            let collapsedSummaryHeight = measureWrappedHeight(confirmedSummary, width: stratumTextWidth - allowance,
                                                               font: .systemFont(ofSize: CitoMetrics.supportingBodyText))
            // Only a configured account has header actions above the fields.
            let userHeaderHeight: CGFloat = ch.configured ? 60 : 28
            let collapsedActionsY: CGFloat = 2
            let collapsedSummaryY = collapsedActionsY + 24 + CitoMetrics.inlineGap
            let userStratumH: CGFloat = !gatewayActive ? 0 : (personalCollapsed ? collapsedSummaryY + collapsedSummaryHeight : userHeaderHeight + personalGuideSpace + userFieldsH + (instructionHeight > 0 ? instructionHeight + 34 : 0) + 34)
            let channelResult = channelTestResult(ch, ui: channelUi)
            let showDetail = ch.warning == true || channelResult != nil
            let detail = channelResult?.detail ?? ch.detail
            let detailHeight = showDetail ? measureWrappedHeight(detail, width: cardWidth - 56 - allowance, font: .systemFont(ofSize: CitoMetrics.supportingText)) : 0
            let headerHeight: CGFloat = 34 + detailHeight
            let personalInset = gatewayActive ? CitoMetrics.inlineGap : CitoMetrics.relatedGap
            let cardHeight = headerHeight + userStratumH + personalInset
            chCursorY -= cardHeight
            let chCard = roundedView(NSRect(x: inset, y: chCursorY, width: cardWidth, height: cardHeight), radius: 10,
                color: CitoPalette.channelCardFill, border: CitoPalette.channelCardBorder)
            chCard.autoresizingMask = [.width]
            chCard.identifier = NSUserInterfaceItemIdentifier("settings_channel:\(ch.id)")

            let chBadge = roundedView(NSRect(x: 12, y: cardHeight - 34, width: 24, height: 24), radius: 6,
                color: CitoPalette.badgeFill(ch.tint), border: .white.withAlphaComponent(0.18))
            let chIcon = NSImageView(frame: NSRect(x: 5, y: 5, width: 14, height: 14))
            configureBadge(chBadge,icon:chIcon,id:ch.id,iconPath:ch.icon_path,symbol:ch.sf_symbol,title:ch.display_name,tint:CitoPalette.badgeFill(ch.tint),inset:5)
            chBadge.identifier = NSUserInterfaceItemIdentifier("settings_channel_badge:\(ch.id)")
            chBadge.addSubview(chIcon)
            chCard.addSubview(chBadge)

            let chTitle = textLabel(ch.display_name, NSRect(x: 44, y: 0, width: 0, height: 0), size: CitoMetrics.rowText, weight: .semibold)
            chTitle.lineBreakMode = .byTruncatingMiddle; chTitle.toolTip = ch.display_name
            chTitle.identifier = NSUserInterfaceItemIdentifier("settings_channel_title")
            makeAccessible(chTitle, role: .staticText, name: ch.display_name)
            chCard.addSubview(chTitle)
            let chStatusLabel = statusLabel("", frame: NSRect(x: 0, y: 0, width: stratumTextWidth, height: 16), status: .neutral, size: CitoMetrics.supportingText)
            chStatusLabel.identifier = NSUserInterfaceItemIdentifier("settings_channel_status:\(ch.id)")
            chCard.addSubview(chStatusLabel)
            var headerActions: [NSView] = [chStatusLabel]

            let chDetail = textLabel("", NSRect(x: 0, y: 0, width: 0, height: detailHeight), size: CitoMetrics.supportingText)
            chDetail.maximumNumberOfLines = 0
            chDetail.cell?.wraps = true
            chDetail.lineBreakMode = .byWordWrapping
            chDetail.autoresizingMask = [.width]
            chDetail.identifier = NSUserInterfaceItemIdentifier("settings_channel_detail:\(ch.id)")
            channelsView.bindCard(chCard, detail: chDetail, channel: ch.id, allowance: allowance)
            let chId = ch.id

            let hubStratum = WidthRelayoutView(frame: NSRect(x: inset + 12, y: 0, width: stratumWidth, height: hubStratumH))
            hubStratum.autoresizingMask = [.width]
            hubStratum.identifier=NSUserInterfaceItemIdentifier("stratum_hub:\(ch.id)")
            var gatewayTop: [MenuControl] = [], gatewayLeading: [MenuControl] = [], gatewayTrailing: [MenuControl] = []
            var personalActions: [MenuControl] = [], pairingActions: [MenuControl] = []
            hubTitle.identifier=NSUserInterfaceItemIdentifier("stratum_hub_title:\(ch.id)")
            hubStratum.addSubview(hubTitle)
            gatewayStatus.identifier=NSUserInterfaceItemIdentifier("stratum_hub_status:\(ch.id)")
            gatewayStatus.isHidden = true
            hubStratum.addSubview(gatewayStatus)
            if gatewayHasClear {
                let more = channelsView.makeResetMenu(.clearService, for: ch, id: "more_channel_service:\(chId)")
                hubStratum.addSubview(more)
                if hubGatewayExpanded { gatewayLeading.append(more) }
                else { gatewayTop.append(more) }
            }
            let userStratum = NSView(frame: NSRect(x: 12, y: personalInset, width: stratumWidth, height: userStratumH))
            userStratum.autoresizingMask = [.width]
            userStratum.identifier=NSUserInterfaceItemIdentifier("stratum_user:\(ch.id)")
            let userTitle = textLabel("Personal Account (@\(currentUser))", NSRect(x: 12, y: userStratumH - 24, width: stratumTextWidth, height: 0),
                                      size: CitoMetrics.supportingBodyText, weight: .semibold, color: CitoPalette.secondaryText)
            userTitle.lineBreakMode = .byTruncatingMiddle; userTitle.toolTip = userTitle.stringValue
            userTitle.autoresizingMask = [.width]
            userTitle.identifier=NSUserInterfaceItemIdentifier("stratum_user_title:\(ch.id)")
            if !personalCollapsed { userStratum.addSubview(userTitle) }
            if showGuide {
                let container = showPersonalGuide ? userStratum : hubStratum
                let top = showPersonalGuide ? userStratumH - userHeaderHeight : hubStratumH - serviceHeaderHeight - 8
                if guideH > 0 {
                    let box = textLabel(guide, NSRect(x: 12, y: top - guideH, width: stratumTextWidth, height: guideH),
                        size: CitoMetrics.rowText, color: CitoPalette.secondaryText)
                    box.identifier = NSUserInterfaceItemIdentifier("channel_setup_guide:\(ch.id)")
                    box.maximumNumberOfLines = 0; box.lineBreakMode = .byWordWrapping
                    box.autoresizingMask = [.width]
                    container.addSubview(box)
                }
                if let guideURL {
                    let link = MenuControl("Setup Guide ↗", frame: NSRect(x: 12, y: top - guideH - 24, width: 104, height: 22))
                    link.identifier = NSUserInterfaceItemIdentifier("open_channel_setup_guide:\(ch.id)")
                    link.setAccessibilityRole(.link)
                    link.toolTip = guideURL
                    link.pressed = { [weak self] in self?.openExternalHTTPS(guideURL) }
                    container.addSubview(link)
                    layoutBar(in: container, y: top - guideH - 24, height: 22, trailing: [link])
                }
            }
            // Keep manual fields near Save even when the pairing instructions exceed the viewport.
            let manualBelowInstruction = disclosure && manualExpanded && !instruction.isEmpty && !formFields.isEmpty
            let personalFieldsTop = userStratumH - userHeaderHeight - personalGuideSpace - (manualBelowInstruction ? instructionHeight + 4 : 0)
            for (container, fields, top) in [(hubStratum,hubGatewayExpanded ? hubFields : [],hubStratumH-serviceHeaderHeight-12-guideSpace),(userStratum,gatewayActive && !personalCollapsed ? formFields : [],personalFieldsTop)] {
                let fieldFont = NSFont.systemFont(ofSize: CitoMetrics.rowText, weight: .medium)
                let labelW = max(56, min(134, (fields.map { ceil(measureTextWidth($0.label, font: fieldFont)) }.max() ?? 56) + CitoMetrics.inlineGap))
                let inputX = 12 + labelW + 10
                let inputW = container.bounds.width - 12 - inputX
                var fieldY=top-22
                for f in fields {
                    let fieldId = ch.settingsFieldID(f)
                    let labelView = textLabel(f.label, NSRect(x: 12, y: fieldY + 2, width: labelW, height: 0), size: CitoMetrics.rowText, weight: .medium)
                    labelView.toolTip=f.label; container.addSubview(labelView)
                    let initialVal = channelsView.fieldText(channel: ch, schema: f, in: self)
                    if f.type == "boolean" {
                        let toggle = SettingsCheckbox(title: "", target: channelsView, action: #selector(ChannelsSettingsView.toggleBooleanField(_:)))
                        toggle.frame = NSRect(x: inputX, y: fieldY + 2, width: 22, height: 18)
                        toggle.identifier = NSUserInterfaceItemIdentifier(fieldId)
                        toggle.setAccessibilityLabel(f.label)
                        toggle.toolTip = f.help_text
                        toggle.state = initialVal.trimmedWhitespace.lowercased() == "true" ? .on : .off
                        channelsView.bindInventoryControl(toggle, channel: chId) { row, app in
                            !app.draftEditFenceActive && (f.scope == "hub" ? row.can_configure_hub == true : row.can_edit_personal == true && row.hub_ready == true)
                        }
                        container.addSubview(toggle)
                    } else {
                        let inputField=makeEditableField(fieldId,frame:NSRect(x:inputX,y:fieldY,width:inputW,height:22),placeholder:f.type=="secret" && f.configured ? (f.configured_placeholder ?? "•••••••• (Saved — enter new value to replace)") : f.placeholder,value:initialVal,secret:f.type=="secret",accessibilityLabel:f.label)
                        inputField.autoresizingMask = [.width]
                        inputField.font = .systemFont(ofSize: CitoMetrics.rowText)
                        inputField.delegate = channelsView
                        inputField.toolTip=f.help_text; container.addSubview(inputField)
                    }
                    fieldY-=26
                }
            }
            if gatewayActive { chCard.addSubview(userStratum) }
            if showHubStratum {
                let rule = separator(NSRect(x: 12, y: hubStratumH - 2, width: stratumTextWidth, height: 2))
                rule.autoresizingMask = [.width]
                hubStratum.addSubview(rule)
                serviceRows.append(hubStratum)
            }
            if !instruction.isEmpty {
                let instructionTop = userStratumH - userHeaderHeight - personalGuideSpace - (manualBelowInstruction ? 0 : CGFloat(formFields.count) * 26)
                let instrLabel = textLabel(instruction, NSRect(x: 12, y: instructionTop - instructionHeight, width: stratumTextWidth, height: instructionHeight), size: 10.5, weight: .semibold, color: CitoPalette.infoText)
                instrLabel.autoresizingMask = [.width]
                instrLabel.maximumNumberOfLines = 0
                instrLabel.lineBreakMode = .byWordWrapping
                instrLabel.isSelectable = true
                instrLabel.toolTip = instruction
                instrLabel.font = instructionFont
                let instructionId = "pairing_instruction:\(ch.id)"
                instrLabel.identifier = NSUserInterfaceItemIdentifier(instructionId)
                instrLabel.delegate = self
                settingsFieldControls[instructionId] = instrLabel
                userStratum.addSubview(instrLabel)
            }

            if !hubFields.isEmpty || ch.supports_outbound_only == true || ch.can_clear_hub == true {
                if hubGatewayExpanded {
                    let title = channelActionTitle(ch.serviceSaveTitle, fallback: "Save Service")
                    let save = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 24))
                    save.identifier = NSUserInterfaceItemIdentifier("save_hub_service:\(ch.id)"); save.style = .prominent
                    save.reservedTitles = [title, "Saving…", "✓ Saved"].map { ($0, nil) }
                    save.pressed = { [weak channelsView] in channelsView?.submit(.saveGateway, channel: chId) }
                    if !hubFields.isEmpty || ch.supports_outbound_only == true {
                        hubStratum.addSubview(save); gatewayTrailing.append(save)
                    }
                    if gatewayActive {
                        let cancel=MenuControl("Cancel",frame:NSRect(x:232,y:6,width:66,height:24))
                        channelsView.bindLocalDraftAction(cancel)
                        cancel.identifier=NSUserInterfaceItemIdentifier("cancel_edit_hub_service:\(ch.id)")
                        cancel.pressed = { [weak self, weak channelsView] in
                            guard let channelsView else { return }
                            self?.cancelChannelEditing(in: channelsView, channel: ch, scope: "hub")
                        }
                        hubStratum.addSubview(cancel); gatewayTrailing.insert(cancel, at: 0)
                    }
                } else if service == .summary {
                    let edit=MenuControl("Manage Service…",frame:NSRect(x:0,y:7,width:0,height:22),paddingX:7)
                    edit.style = .neutral
                    edit.toolTip = ch.service_change_label ?? "Manage Service…"
                    edit.identifier=NSUserInterfaceItemIdentifier("edit_hub_service:\(ch.id)")
                    edit.pressed = { [weak self] in
                        guard let self else { return }
                        settingsChannels.editors[channelKey, default: ChannelUiState()].editingGateway = true
                        rebuildSettingsPanel(tabs: [.channels])
                        guard let document = mountedChannelsSettings,
                              let editor: NSView = findView(in: document, id: "stratum_hub:\(chId)") else { return }
                        // If the editor exceeds the viewport, keep Save reachable.
                        let height = editor.enclosingScrollView?.contentSize.height ?? editor.bounds.height
                        let target = NSRect(x: 0, y: 0, width: editor.bounds.width, height: min(height, editor.bounds.height))
                        editor.scrollToVisible(target)
                    }
                    channelsView.bindAction(edit, channel: chId) { row, ui in !ui.draftEditFenceActive && row.can_configure_hub == true }
                    hubStratum.addSubview(edit); gatewayTop.insert(edit, at: 0)
                }
            }
            if deliveryModeHeight > 0 {
                let selected = ch.editorDeliveryMode(channelUi)
                let picker = InventoryPicker(frame: NSRect(x: 12, y: 35, width: stratumTextWidth, height: 24),
                    id: "channel_delivery_mode:\(chId)", label: "Delivery Mode", values: ChannelDeliveryMode.allCases,
                    selected: selected, title: { $0.title }) { [weak self, weak channelsView] mode in
                    guard let self, let channelsView, let row = channelsView.currentChannel(chId, in: self),
                          channelsView.canEditDeliveryMode(row, in: self) else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].deliveryModeDraft = mode == row.projectedDeliveryMode ? nil : mode
                    feedback.expire(channelSaveFeedbackKey(channelKey, scope: "hub"))
                    channelsView.refreshSaveControl(channel: chId, scope: "hub")
                }
                picker.autoresizingMask = [.width]
                picker.scrollReceiver = scroll
                channelsView.bindDeliveryMode(picker, channel: chId)
                hubStratum.addSubview(picker)
            }
            if disclosure && !personalCollapsed && gatewayActive {
                let hideTitle = "▾ Hide manual entry"
                let fullTitle = "▸ Enter \(userFields.first?.label ?? "account") manually…"
                let enterTitle = channelActionTitle(fullTitle, fallback: "▸ Enter account manually…")
                let title = manualExpanded ? hideTitle : enterTitle
                let manual = MenuControl(title,frame:NSRect(x:12,y:instruction.isEmpty ? 38 : 66,width:0,height:22),paddingX:0)
                manual.reservedTitles = [(hideTitle, nil), (enterTitle, nil)]
                manual.frame.size.width = manual.reservedWidth + CitoMetrics.relatedGap
                manual.toolTip = manualExpanded ? hideTitle : fullTitle
                manual.setAccessibilityLabel(manual.toolTip)
                manual.label.alignment = .left; manual.layoutContents()
                manual.style = .subtleHeader; manual.identifier=NSUserInterfaceItemIdentifier("manual_channel:\(ch.id)")
                channelsView.bindLocalDraftAction(manual)
                manual.pressed = { [weak self, weak channelsView] in
                    guard let self, !draftEditFenceActive, channelsView?.ownsAuthority(in: self) == true else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].manualEntry.toggle()
                    rebuildSettingsPanel(revealChannel: ch.id, revealEditorScope: "user", tabs: [.channels])
                }
                userStratum.addSubview(manual)
            }
            let showPair = ch.can_pair == true && (!personalCollapsed || ch.can_edit_personal != true) && gatewayActive && instruction.isEmpty
            // A collapsed read-only binding can show Test, Re-pair, Pause and More on one row.
            let pairingActionPadding: CGFloat = personalCollapsed ? 8 : 11
            if showPair {
                let pairTitle = ch.configured ? "Re-pair…" : (ch.pairing_action_label ?? "Pair Account…")
                let pairSymbol = personalCollapsed ? nil : "link"
                let title = channelActionTitle(pairTitle, fallback: "Pair Account…", symbol: pairSymbol)
                let pairBtn = MenuControl(title, frame: NSRect(x: 12, y: 6, width: 0, height: 24), leadingSymbol: pairSymbol, radius: 6, paddingX: pairingActionPadding)
                pairBtn.reservedTitles = [(title, pairSymbol), ("Pairing…", nil)]
                pairBtn.toolTip = ch.pairing_help_text ?? pairTitle
                pairBtn.setAccessibilityLabel(pairTitle)
                pairBtn.identifier = NSUserInterfaceItemIdentifier("pair_channel:\(ch.id)")
                pairBtn.pressed = { [weak channelsView] in channelsView?.submit(.pair, channel: chId) }
                channelsView.bindAction(pairBtn, channel: chId, operation: "channel_pair", pendingTitle: "Pairing…") { row, _ in
                    row.hub_ready == true && row.can_pair == true
                }
                pairBtn.style = ch.configured || reusableBinding != nil ? .neutral : .prominent
                userStratum.addSubview(pairBtn); personalActions.append(pairBtn)
            }

            if !instruction.isEmpty {
                let copy=MenuControl("Copy Command",frame:NSRect(x:0,y:0,width:0,height:22),leadingSymbol:"doc.on.doc",radius:6)
                copy.identifier=NSUserInterfaceItemIdentifier("copy_pair_command:\(ch.id)")
                copy.reservedTitles = [("Copy Command", "doc.on.doc"), ("✓ Copied", nil)]
                let key = TransientFeedbackStore.Key(.channelPair, channelKey)
                copy.pressed = { [weak self, weak copy] in
                    guard let self, let live = settingsChannels.editors[channelKey],
                          live.pairing?.isExpired != true,
                          live.pairingInstruction == instruction, live.pairing?.command == channelUi.pairing?.command else { return }
                    let text = live.pairing?.command ?? instruction
                    if copyText(text, control: copy, key: key) {
                        settingsRoot?.pairingClipboard = .init(editor: channelKey, text: text, changeCount: appPasteboard.changeCount)
                    }
                }
                channelsView.bindAction(copy, channel: chId) { _, companion in
                    let pairing = companion.settingsChannels.editors[channelKey]?.pairing
                    return pairing?.isExpired == false && pairing?.instruction == instruction
                }
                copy.showFeedback(key: key)
                if let raw = channelUi.pairing?.url, safeHTTPSURL(raw) != nil {
                    let label = ch.pairing_open_url_label ?? "Open Pairing Link ↗"
                    let open = MenuControl(channelActionTitle(label, fallback: "Open Pairing Link ↗"), frame: NSRect(x: 0, y: 0, width: 0, height: 22))
                    open.toolTip = label
                    open.setAccessibilityLabel(label)
                    open.identifier=NSUserInterfaceItemIdentifier("open_pair_url:\(ch.id)"); open.style = .prominent
                    open.pressed = { [weak self] in self?.openExternalHTTPS(raw) }
                    channelsView.bindAction(open, channel: chId) { _, companion in
                        let pairing = companion.settingsChannels.editors[channelKey]?.pairing
                        return pairing?.isExpired == false && pairing?.url == raw
                    }
                    userStratum.addSubview(open); pairingActions.append(open)
                }
                userStratum.addSubview(copy); pairingActions.append(copy)
                let cancel=MenuControl("Cancel",frame:NSRect(x:386,y:42,width:0,height:22),radius:6)
                cancel.reservedTitles = [("Cancel", nil), ("Cancelling…", nil)]
                cancel.identifier=NSUserInterfaceItemIdentifier("cancel_pair_channel:\(ch.id)")
                cancel.pressed = { [weak self, weak channelsView] in
                    guard let self, let channelsView else { return }
                    emit(channelsView.channelAction("channel_cancel_pair", on: ch), from: .settings)
                }
                channelsView.bindAction(cancel, channel: chId, operation: "channel_cancel_pair", pendingTitle: "Cancelling…") { _, companion in
                    companion.settingsChannels.editors[channelKey]?.pairingInstruction == instruction
                }
                userStratum.addSubview(cancel); pairingActions.append(cancel)
            }
            if ch.configured || canUnpair {
                if ch.configured {
                    let pauseTitle = "Pause " + ch.display_name
                    let resumeTitle = "Resume " + ch.display_name
                    let pausingTitle = "Pausing…"
                    let resumingTitle = "Resuming…"
                    let toggleTitle = ch.enabled ? pauseTitle : resumeTitle
                    let toggle = MenuControl(ch.enabled ? "Pause" : "Resume", frame: NSRect(x: 0, y: 6, width: 0, height: 24),
                                             radius: 6, paddingX: personalCollapsed ? 6 : 11)
                    toggle.toolTip = "\(toggleTitle) for your personal destination only. Other channels and accounts are unchanged."
                    toggle.setAccessibilityLabel(toggleTitle)
                    toggle.reservedTitles = ["Pause", "Resume", pausingTitle, resumingTitle].map { ($0, nil) }
                    toggle.identifier=NSUserInterfaceItemIdentifier("toggle_channel:\(ch.id)")
                    toggle.style = ch.enabled ? .neutral : .prominent
                    toggle.pressed = { [weak self, weak channelsView] in
                        guard let self, let channelsView else { return }
                        var action = channelsView.channelAction("channel_toggle", on: ch)
                        action["enabled"] = !ch.enabled
                        emit(action, from: .settings)
                    }
                    channelsView.bindAction(toggle, channel: chId, operation: "channel_toggle", pendingTitle: ch.enabled ? pausingTitle : resumingTitle) { row, _ in
                        row.hub_ready == true && row.configured && row.enabled == ch.enabled
                    }
                    userStratum.addSubview(toggle); personalActions.append(toggle)
                }
                if canUnpair {
                    let more = channelsView.makeResetMenu(.unpair, for: ch, id: "more_channel:\(chId)")
                    if gatewayActive {
                        userStratum.addSubview(more); personalActions.append(more)
                    } else {
                        // A retained binding can be removed without mounting an unusable personal form.
                        chCard.addSubview(more); headerActions.append(more)
                    }
                }
            }
            for header in [chBadge, chTitle] + headerActions { header.autoresizingMask.insert(.minYMargin) }
            layoutBar(in: chCard, insetLeft: 44, insetRight: CitoMetrics.groupGap, y: cardHeight - 34, height: 24, flexible: chTitle, trailing: headerActions)
            let testBtn = MenuControl("Send Test", frame: NSRect(x: 290, y: 6, width: MenuControl.intrinsicWidth("Send Test"), height: 24), radius: 6)
            testBtn.identifier = NSUserInterfaceItemIdentifier(channelTestControlID(ch.id))
            testBtn.reservedTitles = [("Send Test", nil), ("Testing…", nil)]
            testBtn.pressed = { [weak channelsView] in channelsView?.submit(.test, channel: chId) }
            testBtn.isHidden = !gatewayActive || ch.can_test != true || (disclosure && !ch.configured && !manualExpanded)
            // Mounted refreshes find visible controls only. A newly built
            // hidden action must not start out enabled.
            testBtn.isEnabled = false
            (gatewayActive || !canUnpair ? userStratum : chCard).addSubview(testBtn)

            let saveBtn = MenuControl("Save", frame: NSRect(x: 376, y: 6, width: 68, height: 24), radius: 6)
            saveBtn.identifier = NSUserInterfaceItemIdentifier("save_channel:\(ch.id)")
            saveBtn.reservedTitles = ["Save", "Saving…", "✓ Saved"].map { ($0, nil) }
            saveBtn.style = .prominent
            saveBtn.pressed = { [weak channelsView] in channelsView?.submit(.savePersonal, channel: chId) }
            if ch.can_edit_personal == true && !personalCollapsed && gatewayActive && (!disclosure || manualExpanded) { userStratum.addSubview(saveBtn) } else { saveBtn.isHidden=true }

            if showHubStratum {
                let topActions = gatewayTop
                hubStratum.layoutForWidth = { container in
                    layoutBar(in: container, y: hubStratumH - serviceHeaderHeight - serviceInset, height: serviceHeaderHeight,
                              flexible: hubTitle, trailing: [gatewayStatus] + topActions)
                }
                channelsView.bindServiceStatus(gatewayStatus, title: hubTitle, channel: chId, state: service) { [weak hubStratum] canConfigure in
                    guard let hubStratum else { return }
                    let focused = hubStratum.window?.focusedView
                    for case let control as NSControl in hubStratum.subviews
                        where control !== hubTitle && control !== gatewayStatus && control !== focused {
                        control.isHidden = !canConfigure && service != .readOnly
                    }
                    hubStratum.layoutForWidth?(hubStratum)
                }
            }
            if hubGatewayExpanded {
                layoutBar(in: hubStratum, y: 8, height: 24, leading: gatewayLeading, trailing: gatewayTrailing)
            }
            if personalCollapsed {
                let key = channelSaveFeedbackKey(channelKey, scope: "user")
                let saved = feedback.deadline(key) != nil
                let summary = textLabel(saved ? confirmedSummary : collapsedSummary,
                    NSRect(x: 12, y: collapsedSummaryY, width: stratumTextWidth, height: collapsedSummaryHeight), size: CitoMetrics.supportingBodyText, color: CitoPalette.secondaryText)
                summary.identifier = NSUserInterfaceItemIdentifier("channel_summary:\(ch.id)")
                summary.toolTip = summary.stringValue; summary.lineBreakMode = .byWordWrapping; summary.maximumNumberOfLines = 0
                if saved {
                    feedback.observe(key) { [weak summary] in
                        summary?.stringValue = collapsedSummary
                        summary?.toolTip = collapsedSummary
                    }
                }
                summary.autoresizingMask = [.width]
                userStratum.addSubview(summary)
                let edit = MenuControl("Edit…",frame:NSRect(x:0,y:6,width:MenuControl.intrinsicWidth("Edit…"),height:24))
                edit.identifier = NSUserInterfaceItemIdentifier("edit_user_channel:\(ch.id)"); edit.style = .neutral
                edit.pressed = { [weak self] in
                    guard let self else { return }
                    settingsChannels.editors[channelKey, default: ChannelUiState()].editingPersonal = true
                    settingsChannels.editors[channelKey, default: ChannelUiState()].manualEntry = true
                    rebuildSettingsPanel(revealChannel: chId, revealEditorScope: "user", tabs: [.channels])
                }
                channelsView.bindAction(edit, channel: chId) { row, ui in !ui.draftEditFenceActive && row.hub_ready == true && row.can_edit_personal == true }
                edit.isHidden = ch.can_edit_personal != true
                userStratum.addSubview(edit)
                let actions = [testBtn, edit] + personalActions
                layoutBar(in: userStratum, y: collapsedActionsY, height: 24, spacing: CitoMetrics.relatedGap, trailing: actions)
            } else if gatewayActive {
                var topActions: [MenuControl] = []
                if ch.configured {
                    topActions = personalActions.filter { $0.identifier?.rawValue.hasPrefix("toggle_channel:") == true || $0.identifier?.rawValue.hasPrefix("more_channel:") == true }
                    personalActions.removeAll { view in topActions.contains { $0 === view } }
                    layoutBar(in:userStratum,y:userStratumH-54,height:24,trailing:topActions)
                }
                var trailing = [testBtn, saveBtn]
                if channelUi.editingPersonal && ch.configured {
                    let cancel=MenuControl("Cancel",frame:NSRect(x:0,y:8,width:62,height:24))
                    channelsView.bindLocalDraftAction(cancel)
                    cancel.identifier=NSUserInterfaceItemIdentifier("cancel_edit_user_channel:\(ch.id)")
                    cancel.pressed = { [weak self, weak channelsView] in
                        guard let channelsView else { return }
                        self?.cancelChannelEditing(in: channelsView, channel: ch, scope: "user")
                    }
                    userStratum.addSubview(cancel); trailing.insert(cancel,at:0)
                }
                if let reuse = reusableBinding, let serviceId = ch.service_identity, !serviceId.isEmpty {
                    let title = "Link \(reuse.display_label) (from '\(reuse.source_hub)')"
                    let link = MenuControl("Link…", frame: NSRect(x: 0, y: 8, width: 0, height: 24), leadingSymbol: "link")
                    link.identifier = NSUserInterfaceItemIdentifier("reuse_channel_binding:\(ch.id)")
                    link.style = .prominent; link.toolTip = title; link.setAccessibilityLabel(title)
                    link.reservedTitles = [("Link…", "link"), ("Linking…", nil)]
                    link.pressed = { [weak self, weak channelsView] in
                        guard let self, let channelsView, let source = reuse.source_authority else { return }
                        var action = channelsView.channelAction("channel_save", on: ch)
                        action["scope"] = "user"
                        action["enabled"] = true
                        action["values"] = reuse.values
                        action["display_label"] = reuse.display_label
                        action["expected_reuse_source"] = source.wireValue
                        emit(action, from: .settings)
                    }
                    channelsView.bindAction(link, channel: chId, operation: "channel_save", pendingTitle: "Linking…") { row, companion in
                        !companion.draftEditFenceActive && row.hub_ready == true && row.can_edit_personal == true && row.service_identity == serviceId && row.reusable_binding == reuse &&
                            companion.canReuseChannel(reuse)
                    }
                    userStratum.addSubview(link)
                    layoutBar(in: userStratum, y: 8, height: 24, leading: [link], trailing: personalActions + trailing)
                } else {
                    if trailing.allSatisfy(\.isHidden) {
                        layoutBar(in:userStratum,y:8,height:24,trailing:personalActions)
                    } else {
                        layoutBar(in:userStratum,y:8,height:24,leading:personalActions,trailing:trailing)
                    }
                }
                if !pairingActions.isEmpty {
                    layoutBar(in: userStratum, y: 40, height: 22, trailing: pairingActions)
                }
            }
            channelsView.addSubview(chCard)
        }
        if !serviceRows.isEmpty {
            chCursorY -= headingHeight + CitoMetrics.groupGap
            let heading = textLabel("Hub Services", NSRect(x: inset, y: chCursorY, width: cardWidth, height: headingHeight),
                                    size: CitoMetrics.rowText, weight: .semibold)
            heading.identifier = NSUserInterfaceItemIdentifier("hub_services_heading")
            makeAccessible(heading, role: .staticText, name: heading.stringValue)
            heading.autoresizingMask = [.width]
            channelsView.addSubview(heading)
            chCursorY -= CitoMetrics.inlineGap
            for row in serviceRows {
                chCursorY -= row.frame.height
                row.frame.origin.y = chCursorY
                channelsView.addSubview(row)
                chCursorY -= CitoMetrics.relatedGap
            }
        }
        channelsView.refreshMountedActions()
        channelsView.refreshInventoryDiagnostic(inbox, allowance: allowance)
        channelsView.isHidden = activeSettingsTab != .channels
        mountSettingsCards(channelsView, on: scroll)

    }
}
