#if CITO_HEADLESS_ORACLE
import AppKit

extension Companion {
    // These literal patterns are shared across all mounted-view inspections.
    private static let rawWireTokenRegex = try! NSRegularExpression(pattern: #"(?i:\bbearer\s+token\s+required\b|\binvalid_grant\b)"#)
    private static let sessionSuffixRegex = try! NSRegularExpression(pattern: #"#[a-zA-Z0-9]{4,}"#)
    private static let jargonRegexes = [false, true].map { singleHub in
        try! NSRegularExpression(pattern: #"(?i:\bhandle\b|human nodes?|every human|each human|\breceive wakes\b|\bwake banners?\b|\bcito_listen\b|\bhub service:|\bchannel inventory\b|\bui action exceeds\b)"# + (singleHub ? "|on 'local'" : "") + #"|local://|Human Node|Human listening|Human receiver|All Harnesses|\bSession\b|· (none|token|oidc|auth_required|disconnected)\b|\bPassive\b|\[Passive\]|\b(?:[A-Z][A-Z0-9_]{2,}|[0-9]{3,}):(?:\s+|$)|\b(?:ACTIVE|UNLISTENED|EXPIRED|CONFLICT|FORBIDDEN|UNAUTHORIZED|UNAVAILABLE|OFFLINE|[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+)\b|"error_code"|(?i:SQLITE_|sqlite3|\(SQLite\b|unable to open database|database is locked|database disk image is malformed|no such table:)"#)
    }

    static func matches(_ regex: NSRegularExpression, in text: String) -> Bool {
        regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    func inspectMenu() {
        var truncatedLabels: [String] = []
        var overlappingSiblings: [String] = []
        var clippedViews: [String] = []
        var tightPadding: [String] = []
        var nonAnchoredActionBars: [String] = []
        var lowContrastLabels: [String] = []
        var jargonLeaks: [String] = []
        var addressMismatches: [String] = []
        var semanticViolations: [String] = []
        let rawWireTokenRegex = Self.rawWireTokenRegex
        let settingsHubRows = resolvedSettingsHubs
        let channels = mountedChannelsSettings.map { channelsPresentation(hub: $0.hub) }
        func stripPrefix(_ prefix: String, from value: String) -> String? {
            value.hasPrefix(prefix) ? String(value.dropFirst(prefix.count)) : nil
        }
        let jargonRegex = Self.jargonRegexes[hubs.count <= 1 ? 1 : 0]
        func name(_ view: NSView) -> String {
            view.identifier?.rawValue ?? (view as? NSTextField)?.stringValue ?? String(describing:type(of:view))
        }
        func isDataRow(_ view: NSView) -> Bool {
            var ancestor: NSView? = view
            while let current = ancestor {
                let id = current.identifier?.rawValue ?? ""
                if id.hasPrefix("act_held:") || id.hasPrefix("candidate_hint:") { return false }
                if ["host_hub_endpoint", "hub_mcp_url", "remote_mcp_endpoint"].contains(id) || ["dir_row:", "msg_dir:", "copy_dir:", "act_", "session:", "candidate:", "remote:"].contains(where: { id.hasPrefix($0) }) || current is DirectoryPeerCellView { return true }
                ancestor = current.superview
            }
            return false
        }
        // Return the top-aligned text cell's center in its parent's coordinates.
        // The parent may be flipped, even though the cell sizes are unsigned.
        func inkCenterY(_ view: NSView, measuredHeight: CGFloat) -> CGFloat {
            let offset = min(view.bounds.height, measuredHeight) / 2
            return view.superview?.isFlipped == true ? view.frame.minY + offset : view.frame.maxY - offset
        }
        func alignmentPeers(for label: NSTextField, in parent: NSView) -> [NSView] {
            switch name(label) {
            case "global_shortcut_status", "host_name_override_value", "host_name_error":
                return parent.subviews.filter { $0 !== label }
            case "add_hub_error" where label.maximumNumberOfLines == 2:
                return parent.subviews.filter { ["cancel_add_hub", "submit_add_hub"].contains(name($0)) }
            case "settings_error_label":
                return parent.subviews.filter { $0 is MenuControl }
            default:
                return name(parent) == "menu_error_row" ? parent.subviews.filter { $0 is MenuControl } : []
            }
        }
        // Read-only inputs retain their input bezel, placeholder and cell geometry.
        func isTextInput(_ field: NSTextField) -> Bool { field.isEditable || field.isBezeled }

        func peerCenterY(_ peer: NSView, in parent: NSView) -> CGFloat? {
            if let title = peer as? NSTextField, !isTextInput(title) {
                return inkCenterY(title, measuredHeight: title.measuredHeight(forWidth: title.bounds.width))
            }
            guard let button = peer as? MenuControl else { return nil }
            let title = button.label
            if !title.isHidden, !title.stringValue.isEmpty {
                let center = inkCenterY(title, measuredHeight: title.measuredHeight(forWidth: title.bounds.width))
                return button.convert(NSPoint(x: 0, y: center), to: parent).y
            }
            return button.frame.midY
        }
        func intentionallyTruncatedLabel(_ label: NSTextField) -> Bool {
            let hasTooltip = !(label.toolTip ?? "").isEmpty
            if label.maximumNumberOfLines > 1 {
                return hasTooltip && label.cell?.truncatesLastVisibleLine == true
            }
            guard !(label.toolTip ?? label.superview?.toolTip ?? "").isEmpty,
                  label.lineBreakMode == .byTruncatingMiddle || label.lineBreakMode == .byTruncatingTail else { return false }
            let id = name(label)
            if label.maximumNumberOfLines == 1, label.lineBreakMode == .byTruncatingTail,
               id.hasPrefix("settings_channel_detail:") || id == "host_hub_error" || id == "inbox_control_summary" { return hasTooltip }
            if id.hasPrefix("fleet_device_name:") {
                return label.lineBreakMode == .byTruncatingMiddle && label.toolTip == label.stringValue
            }
            if id == "inbox_control_title" || isDataRow(label) || id == "hub_oidc_discovery_summary" { return hasTooltip }
            let title = label.stringValue
            return label.identifier?.rawValue == "settings_hub_name:\(title)" &&
                settingsHubRows.contains(where: { $0.name == title }) && label.toolTip == title
        }
        func components(_ color: NSColor?) -> [CGFloat] {
            guard let rgb = color?.usingColorSpace(.deviceRGB) else { return [] }
            return [rgb.redComponent, rgb.greenComponent, rgb.blueComponent, rgb.alphaComponent]
        }
        func resolved(_ color: NSColor, in appearance: NSAppearance) -> NSColor {
            var rgb = NSColor.black
            appearance.performAsCurrentDrawingAppearance { rgb = color.usingColorSpace(.sRGB) ?? .black }
            return rgb
        }
        func blended(_ foreground: NSColor, over background: NSColor, opacity: CGFloat = 1) -> NSColor {
            let a = foreground.alphaComponent * opacity
            return NSColor(srgbRed: foreground.redComponent * a + background.redComponent * (1-a),
                green: foreground.greenComponent * a + background.greenComponent * (1-a),
                blue: foreground.blueComponent * a + background.blueComponent * (1-a), alpha: 1)
        }
        func luminance(_ color: NSColor) -> CGFloat {
            func linear(_ c: CGFloat) -> CGFloat { c <= 0.04045 ? c/12.92 : pow((c+0.055)/1.055, 2.4) }
            return 0.2126 * linear(color.redComponent) + 0.7152 * linear(color.greenComponent) + 0.0722 * linear(color.blueComponent)
        }
        func contrastRatio(_ color: NSColor, over surface: NSColor, opacity: CGFloat, in appearance: NSAppearance) -> CGFloat {
            let foreground = blended(resolved(color, in: appearance), over: surface, opacity: opacity)
            let a = luminance(foreground), b = luminance(surface)
            return (max(a,b)+0.05)/(min(a,b)+0.05)
        }
        func isChannelStatus(_ id: String) -> Bool {
            id == "inbox_control_summary" || id.hasPrefix("settings_channel_status:") || id.hasPrefix("stratum_hub_status:")
        }
        func isGreenStatus(_ color: NSColor?, in appearance: NSAppearance) -> Bool {
            guard let color else { return false }
            let c = resolved(color, in: appearance)
            return c.alphaComponent > 0.5 && c.greenComponent > c.redComponent + 0.1 && c.greenComponent > c.blueComponent + 0.1
        }
        let knownHubNames = Set(hubs.map(\.name) + (settings?.hubs.map(\.name) ?? []))
        let visibleFleet = fleet.filter { $0.hub == effectiveTargetHub }
        let fleetLocalIDs = menuLocalSessionIDs(for: effectiveTargetHub)
        func fleetEntry(for controlID: String) -> FleetEntry? {
            visibleFleet.first { entry in
                (entry.is_local ? fleetLocalIDs[entry.listener_id] ?? entry.scoped_id : "\(entry.host_id):\(entry.scoped_id)") == controlID
            }
        }
        func withoutHubSpan(_ value: String, in view: NSView) -> String {
            let owner = (view.superview as? MenuControl) ?? view
            let id = name(owner)
            for prefix in ["settings_hub_name:"] where id.hasPrefix(prefix) {
                let hub = String(id.dropFirst(prefix.count))
                guard knownHubNames.contains(hub) else { break }
                if value == hub { return "" }
                if value.hasPrefix(hub + " · ") { return String(value.dropFirst(hub.count)) }
            }
            if let row = stripPrefix("more:", from: id), let entry = fleetEntry(for: row) {
                let prefix = "Manage \(menuFleetTitle(entry, harnesses: harnessMap)) on "
                if let device = stripPrefix(prefix, from: value) ?? stripPrefix("…\n" + prefix, from: value) {
                    return "Manage on " + device
                }
            }
            if id == "directory_warning_label", value == directoryWarnings.joined(separator: "\n"), let coverage = directoryQueryState.coverage {
                return (coverage.hubs.compactMap(\.detail) + [coverage.outcome.detail].compactMap { $0 }).joined(separator: "\n")
            }
            return value
        }
        func project(_ view: NSView, visible: Bool = true, background: NSColor? = nil, opacity: CGFloat = 1, enabled: Bool = true) -> [String: Any] {
            let visible = visible && !view.isHidden
            let opacity = opacity * view.alphaValue
            let enabled = enabled && ((view as? NSControl)?.isEnabled ?? true)
            let base = background ?? resolved(CitoPalette.surfaceBackground, in: view.effectiveAppearance)
            var surface = base
            let tableRow = (view as? NSTableCellView)?.superview as? NSTableRowView
            let fill: NSColor?
            if let tableRow, tableRow.isSelected, tableRow.selectionHighlightStyle != .none {
                fill = resolved(tableRow.isEmphasized ? .selectedContentBackgroundColor : .unemphasizedSelectedContentBackgroundColor,
                                in: view.effectiveAppearance)
            } else if let scroll = view as? NSScrollView {
                fill = scroll.drawsBackground ? resolved(scroll.backgroundColor, in: view.effectiveAppearance) : nil
            } else {
                fill = view.layer?.backgroundColor.flatMap { NSColor(cgColor: $0) }
            }
            let textBackground = (view as? NSTextField).flatMap { $0.drawsBackground ? $0.backgroundColor : nil }
            if let fill = fill {
                surface = blended(resolved(fill, in: view.effectiveAppearance), over: base, opacity: opacity)
            }
            if let fill = textBackground {
                surface = blended(resolved(fill, in: view.effectiveAppearance), over: surface, opacity: opacity)
            }
            var contrast: CGFloat?
            var placeholderContrast: CGFloat?
            var focusContrast: CGFloat?
            var controlBorderContrast: CGFloat?
            if visible, enabled, let control = view as? MenuControl, control.superview is ApprovalCardView {
                controlBorderContrast = control.layer.flatMap { layer in
                    guard layer.borderWidth > 0, let color = layer.borderColor.flatMap(NSColor.init(cgColor:)) else { return nil }
                    return contrastRatio(color, over: base, opacity: opacity, in: control.effectiveAppearance)
                }
                if (controlBorderContrast ?? 0) < 3 {
                    lowContrastLabels.append("\(name(control)): approval control outline \(controlBorderContrast ?? 0)")
                }
            }
            if visible, enabled, let control = view as? MenuControl, let ring = control.exteriorFocusRing,
               let color = ring.borderColor.flatMap(NSColor.init(cgColor:)), ring.frame.insetBy(dx: ring.borderWidth, dy: ring.borderWidth).contains(control.bounds) {
                focusContrast = contrastRatio(color, over: base, opacity: opacity, in: view.effectiveAppearance)
                if let focusContrast, focusContrast < 3 { lowContrastLabels.append("\(name(control)): exterior focus ring \(focusContrast)") }
            }
            if visible, enabled, opacity > 0.6, let label = view as? NSTextField,
               !label.stringValue.isEmpty, let color = label.textColor {
                let ratio = contrastRatio(color, over: surface, opacity: opacity, in: view.effectiveAppearance)
                contrast = ratio
                let control = label.superview as? MenuControl
                let large = (label.font?.pointSize ?? 0) >= 24
                if ratio < (large ? 3.0 : 4.5) {
                    let labelName = control.map(name) ?? name(label)
                    lowContrastLabels.append("\(labelName): \(String(format: "%.2f", Double(ratio)))")
                }
            }
            if visible, enabled, opacity > 0.6, let image = view as? NSImageView, image.image != nil, let tint = image.contentTintColor {
                let ratio = contrastRatio(tint, over: surface, opacity: opacity, in: view.effectiveAppearance)
                contrast = ratio
                if ratio < 3 { lowContrastLabels.append("\(name(image)): \(String(format: "%.2f", Double(ratio)))") }
            }
            if visible, opacity > 0.01, let parent = view.superview {
                let text = (view as? NSTextField).map { !$0.stringValue.isEmpty } ?? false
                let minimum: CGFloat = view is NSTextField ? (text ? 12 : 0) : view is NSControl && !(view is NSImageView) ? 10 : 0
                let size = min(view.frame.width, view.frame.height)
                let emptyLabel = view is NSTextField && !text && (view as? NSTextField).map(isTextInput) == false
                if (size <= 0 && !emptyLabel) || size < minimum {
                    clippedViews.append("\(name(parent)) > \(name(view)): zero-area or crushed view (\(view.frame.size))")
                }
            }
            if visible, let label = view as? NSTextField, isTextInput(label) {
                let placeholder = label.placeholderAttributedString
                let title = placeholder?.string ?? label.placeholderString ?? ""
                if label.frame.width < 48 || measureTextWidth(title, font: label.font ?? .systemFont(ofSize: 12)) > label.frame.width - 8 {
                    truncatedLabels.append(name(label))
                }
                if enabled, !title.isEmpty, (label.currentEditor()?.string ?? label.stringValue).isEmpty {
                    if let color = placeholder?.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor {
                        let ratio = contrastRatio(color, over: surface, opacity: opacity, in: view.effectiveAppearance)
                        placeholderContrast = ratio
                        if ratio < 4.5 { lowContrastLabels.append("\(name(label)) placeholder: \(String(format: "%.2f", Double(ratio)))") }
                    } else {
                        lowContrastLabels.append("\(name(label)) placeholder: missing explicit foreground")
                    }
                }
            }
            if visible, let label = view as? NSTextField, !isTextInput(label), let cell = label.cell {
                let measuredHeight = label.measuredHeight(forWidth: label.bounds.width)
                let multiline = label.maximumNumberOfLines != 1
                // A tooltip can explain omitted extra lines, not a clipped admitted line.
                let underHeight = multiline && !label.stringValue.isEmpty && measuredHeight > label.bounds.height
                let tooWide = !cell.wraps && label.requiredSingleLineWidth > cell.drawingRect(forBounds: label.bounds).width
                if underHeight || (tooWide && !intentionallyTruncatedLabel(label)) {
                    truncatedLabels.append((label.superview as? MenuControl).map { name($0) } ?? name(label))
                }
                if !label.stringValue.isEmpty, let parent = label.superview {
                    let center = inkCenterY(label, measuredHeight: measuredHeight)
                    for peer in alignmentPeers(for: label, in: parent) where !peer.isHidden && !peer.frame.isEmpty {
                        guard let peerCenter = peerCenterY(peer, in: parent), abs(center - peerCenter) > 1.5 else { continue }
                        nonAnchoredActionBars.append("\(name(parent)) > \(name(label)) / \(name(peer)): rendered centers \(center) and \(peerCenter) pt")
                    }
                }
            }
            func hasJargon(_ text: String) -> Bool {
                let id = name(view)
                let accountHub = stripPrefix("settings_hub_status:", from: id).flatMap { hub in
                    settingsHubRows.first(where: { $0.name == hub && $0.enabled })
                } ?? (id == "menu_account_status" ? hubs.first(where: { $0.name == effectiveTargetHub }) : nil)
                var text = withoutHubSpan(text, in: view)
                let owner = (view.superview as? MenuControl) ?? view
                switch (name(owner), text) {
                case ("directory_pin", "Pin Session"), ("directory_pin", "Unpin Session"),
                     ("directory_stop", "Stop Session"), ("directory_check_trust", "Check Trusted Manager Status"):
                    return false
                default: break
                }
                if id == "directory_trusted_manager", let details = stripPrefix("Trusted Manager\n", from: text) {
                    text = details
                }
                if view is NSTextField, view.superview is ApprovalCardView, text.hasPrefix("Session: ") {
                    // This field identifies the requested target, not a control or error code.
                    return false
                }
                if id == "host_name_env_override" {
                    // An actionable setting name, not an error code.
                    text = text.replacingOccurrences(of: "CITO_HOST_NAME", with: "Host Name")
                }
                if let accountHub, accountHub.auth_mode != "oidc", let user = accountHub.user, !user.isEmpty {
                    text = text.components(separatedBy: " · ").filter { $0 != "Handle: @\(user)" }.joined(separator: " · ")
                }
                return Self.matches(jargonRegex, in: text)
            }
            func generatedActivityText(_ text: String, item: ActivityItem, reader: Bool) -> String {
                let prefix = item.senderPrefix
                let separator = reader ? "\n" : " · "
                let human = item.target_harness == "human"
                let title = item.target_title.singleLineActivityText
                let address = item.target_display_address?.singleLineActivityText ?? ""
                let scoped = item.target_scoped_id?.trimmedWhitespace ?? ""
                let readableHumanAddress = human && !address.isEmpty && address != scoped &&
                    (address.hasPrefix("@") || address.contains(":@"))
                // Derive the allowed destination independently of the renderer. Only
                // the following Hub field may repeat a route as the Hub name.
                let expected: String
                if !human {
                    expected = title.isEmpty ? "Agent" : title
                } else if readableHumanAddress {
                    expected = address
                } else if item.outbound == true {
                    expected = !title.isEmpty && title != address && title != scoped ? title : "Human"
                } else {
                    expected = "You"
                }
                func scrub(_ raw: String) -> String {
                    var generated = raw
                    if let target = stripPrefix(prefix, from: raw) {
                        generated = target
                        if !reader, target == expected + separator + item.hub {
                            // The row's last field is the Hub name. Time is a separate label.
                            generated = ""
                        } else if target.hasPrefix(expected + separator) {
                            generated.removeFirst(expected.count)
                            if reader, let suffix = stripPrefix(separator + item.hub + " · ", from: generated) {
                                generated = separator + " · " + suffix
                            }
                        }
                    }
                    return generated
                }
                var routes: [String] = []
                if !readableHumanAddress && !address.isEmpty { routes.append(address) }
                if !scoped.isEmpty && !["You", "Human", "Agent"].contains(scoped) { routes.append(scoped) }
                let scrubbedText = scrub(text)
                let scrubbedAlternate = [view.toolTip, view.accessibilityLabel(), view.accessibilityValue() as? String]
                    .compactMap { $0 }.filter { $0 != (reader ? (view as? NSTextView)?.string : text) }.map(scrub)
                if ([scrubbedText] + scrubbedAlternate).contains(where: { value in
                    routes.contains(where: { value.contains($0) }) ||
                        (!human && Self.matches(Self.sessionSuffixRegex, in: value))
                }) {
                    semanticViolations.append("activity_route_leak: \(name(view))")
                }
                return scrubbedText
            }
            if visible, let reader = view as? NSTextView, name(reader) == "reader_text", let item = selectedActivity {
                // Slice the live text storage in UTF-16. Anything the renderer did
                // not append as user text is audited, even if it duplicates the body.
                let raw = reader.string as NSString
                let ranges = workspaceView?.reader.userTextRanges ?? []
                var offset = 0
                var chrome: [String] = []
                for range in ranges {
                    guard range.location >= offset, NSMaxRange(range) <= raw.length else {
                        semanticViolations.append("invalid_reader_user_range: \(name(reader))")
                        break
                    }
                    chrome.append(raw.substring(with: NSRange(location: offset, length: range.location - offset)))
                    offset = NSMaxRange(range)
                }
                chrome.append(raw.substring(from: offset))
                _ = generatedActivityText(chrome.joined(separator: "\n"), item: item, reader: true)
            }
            if visible, let label = view as? NSTextField, !isTextInput(label) {
                let id = name(label)
                let data = isDataRow(label) && !(label.superview is MenuControl) && !id.hasPrefix("dir_user:")
                var generatedText = label.stringValue
                if id.hasPrefix("act_title:"), let item = (label.superview as? DirectoryPeerCellView)?.activityItem {
                    generatedText = generatedActivityText(generatedText, item: item, reader: false)
                }
                if id == "activity_clear_confirm_label" {
                    // Account identities and search terms are user data. Keep the fixed
                    // prefixes and consequence sentence in the audit.
                    generatedText = generatedText.components(separatedBy: "\n").map { line in
                        if line.hasPrefix("Hub and account: ") { return "Hub and account:" }
                        if let search = line.range(of: " · Search: "), line.hasPrefix("Filter: ") {
                            return String(line[..<search.upperBound])
                        }
                        return line
                    }.joined(separator: "\n")
                }
                if id == "hub_oidc_discovery_summary", generatedText.hasPrefix("OIDC: ") {
                    // The issuer is server metadata, not UI copy.
                    generatedText = "OIDC · Auto-discovered"
                }
                if id == "remote_mcp_instructions" {
                    generatedText = generatedText.replacingOccurrences(of: "Run cito_listen in the chat.", with: "")
                }
                let nonDataText = data && !id.hasPrefix("act_title:") ? "" : generatedText
                if hasJargon(nonDataText) { jargonLeaks.append(id) }
                if Self.matches(rawWireTokenRegex, in: withoutHubSpan(nonDataText, in: view)) {
                    semanticViolations.append("raw_wire_token_leak: \(id)")
                }
            }
            if visible, let button = view as? NSButton {
                if hasJargon(button.title) { jargonLeaks.append(name(button)) }
                if Self.matches(rawWireTokenRegex, in: button.title) {
                    semanticViolations.append("raw_wire_token_leak: \(name(button))")
                }
            }
            if visible {
                for (source, value) in [("tooltip",view.toolTip),("accessibility label",view.accessibilityLabel())] {
                    guard let value else { continue }
                    // A data label's repeated payload follows the same provenance as its visible text.
                    if let label = view as? NSTextField, !isTextInput(label) {
                        if value == label.stringValue { continue }
                        // These tooltips contain only the session's projected data, not UI copy.
                        if source == "tooltip", ["session_title:", "session_detail:"].contains(where: { name(label).hasPrefix($0) }) { continue }
                        if name(label).hasPrefix("act_msg:"),
                           value == (label.superview as? DirectoryPeerCellView)?.activityItem?.message { continue }
                    }
                    if hasJargon(value) { jargonLeaks.append("\(name(view)): \(source)") }
                    if Self.matches(rawWireTokenRegex, in: withoutHubSpan(value, in: view)) {
                        semanticViolations.append("raw_wire_token_leak: \(name(view)): \(source)")
                    }
                }
                let viewID = name(view)
                if let hubName = stripPrefix("settings_hub_status_dot:", from: viewID), let surface = view as? SurfaceView {
                    if let hub = settingsHubRows.first(where: { $0.name == hubName }),
                       (!hub.enabled || hub.status != "connected"),
                       isGreenStatus(surface.fillColor, in: surface.effectiveAppearance) {
                        semanticViolations.append("nonconnected_green_status: \(viewID)")
                    }
                }
                if let channels, let label = view as? NSTextField, isChannelStatus(viewID) {
                    let text = label.stringValue
                    let green = isGreenStatus(label.textColor, in: label.effectiveAppearance)
                    let current = channels.readiness == .connected && channels.freshness == .current
                    let valid: Bool
                    if viewID == "inbox_control_summary" {
                        valid = text == channels.statusSummary.text && green == (channels.inboxCurrent && !channels.paused)
                    } else if let id = stripPrefix("settings_channel_status:", from: viewID) {
                        let unavailable = channels.readiness == .connected ? "Status Unknown" : channels.readiness.availabilityLabel
                        let row = channels.inventory.first { $0.id == id }
                        let ready = current && row?.status == "ready"
                        valid = (current || text == unavailable) && (text != "Connected" || ready) && green == (text == "Connected")
                        if let row, row.has_hub_service == true || row.supports_outbound_only == true,
                           row.hub_ready == true, let root = mountedChannelsSettings {
                            let title: NSTextField? = findView(in: root, id: "stratum_hub_title:\(id)")
                            let picker: InventoryPicker? = findView(in: root, id: "channel_delivery_mode:\(id)")
                            let mode = row.inbound_mode == "outbound_only" ? "Alerts only" : "Replies enabled"
                            let suffix = picker == nil ? " · \(mode)" : " · Current: \(mode)"
                            if title?.isHiddenOrHasHiddenAncestor != false || title?.stringValue.hasSuffix(suffix) != true ||
                                title?.accessibilityLabel()?.hasSuffix(suffix) != true || title?.accessibilityRole() != .staticText ||
                                text.contains("Outbound Only") || text.contains(mode) {
                                semanticViolations.append("channel_delivery: \(id)(\(channels.hub))")
                            }
                        }
                    } else {
                        // Service labels are visible only for actionable diagnostics.
                        valid = current && !green && (text.hasSuffix(" Required") || text == "Service needs attention")
                    }
                    if !valid { semanticViolations.append("channel_status: \(viewID)(\(channels.hub))") }
                }
            }
            if visible, let picker = view as? InventoryPicker, let id = stripPrefix("channel_delivery_mode:", from: name(picker)),
               let channels, let row = channels.inventory.first(where: { $0.id == id }) {
                let ui = channels.editors[channelEditorKey(hub: channels.hub, channel: id)]
                let expected = row.editorDeliveryMode(ui)
                if picker.selectedItem?.identifier?.rawValue != expected.rawValue || picker.titleOfSelectedItem != expected.title ||
                    picker.accessibilityValue() as? String != expected.title {
                    semanticViolations.append("channel_delivery_picker: \(id)(\(channels.hub))")
                }
            }
            if visible, let picker = view as? InventoryPicker, let row = stripPrefix("more:", from: name(picker)),
               let entry = fleetEntry(for: row) {
                let copy = picker.menu?.items.first { $0.identifier?.rawValue == "copy" }
                let nondefault = entry.hub != (resolvedDefaultHub() ?? hubs.first?.name)
                if copy?.toolTip != entry.display_address || entry.display_address.isEmpty ||
                   (nondefault && !entry.display_address.hasPrefix("\(entry.hub):")) {
                    addressMismatches.append(name(picker) + ": Copy Address")
                }
            }
            if visible, let control = view as? MenuControl {
                let id = control.identifier?.rawValue ?? ""
                if let scoped = stripPrefix("copy_dir:", from: id) {
                    let peer = directoryAllPeers.first { $0.scoped_id == scoped }
                    let showingFeedback = control.feedbackKey.map(feedback.contains) == true
                    let label = showingFeedback ? (control.restingTitle ?? "") : control.label.stringValue
                    if showingFeedback && control.accessibilityLabel() != control.label.stringValue { addressMismatches.append(id + ": stale accessibility label") }
                    let addressMatches = peer.map { peer in
                        let full = peer.directoryCopyAddress
                        let hub = peer.hub ?? ""
                        let defaultHub = resolvedDefaultHub() ?? hubs.first?.name ?? ""
                        let presentation = showDirectoryRowHub ? full : peer.display_address
                        return control.toolTip == full && (peer.harness != "human" || full.contains("@")) &&
                            (hub.isEmpty || hub == defaultHub || full.hasPrefix("\(hub):")) &&
                            (label == presentation || label == compactAddressLabel(presentation,
                                maxWidth: control.frame.width, font: control.label.font ?? .systemFont(ofSize:11), paddingX: control.paddingX))
                    } ?? false
                    if label.isEmpty || !addressMatches { addressMismatches.append(id) }
                }
            }
            if visible, let scroll = view as? NSScrollView {
                let defaultLayout: Bool
                switch name(scroll) {
                case "settings_apps_tab":
                    defaultLayout = false // The connector card follows the local app cards below the fold.
                    if let doc = scroll.documentView, let shortcut: NSView = findView(in: doc, id: "global_shortcut_row") {
                        let viewport = scroll.documentVisibleRect
                        if abs(viewport.maxY - doc.bounds.maxY) < 1, !viewport.contains(shortcut.frame) {
                            clippedViews.append(name(scroll) + ": Global Shortcut is not above the fold")
                        }
                    }
                case "settings_channels_tab":
                    let mounted = scroll.documentView as? ChannelsSettingsView
                    let hub = mounted?.hub ?? effectiveChannelHub
                    let channels = mounted?.channels ?? []
                    defaultLayout = channelHubReadiness(hub) == .connected && settingsChannels.errors[hub] == nil && channels.count == 1 && channels.allSatisfy { channel in
                        let ui = settingsChannels.editors[channelEditorKey(hub: hub, channel: channel.id)] ?? ChannelUiState()
                        // A ready gateway can show setup guidance in the unconfigured personal stratum.
                        let hasPersonalGuide = channel.hub_ready == true && !channel.configured &&
                            (!(channel.setup_guide ?? []).joined(separator: "\n").isEmpty || channel.setupGuideUrl != nil)
                        return !ui.editingGateway && !ui.editingPersonal && !ui.manualEntry && ui.pairingInstruction.isEmpty &&
                            channel.status != "error" && channel.warning != true && ui.testEvidence == nil && channel.fields.count <= 2 &&
                            (channel.can_configure_hub != true || channel.hub_ready == true) &&
                            (channel.configured || channel.reusable_binding == nil) && !hasPersonalGuide
                    }
                case "settings_hubs_tab":
                    defaultLayout = !hostExpanded && !hubForm.isOpen && settingsRoot?.hubMenu == nil && settingsHubRows.count <= 2 &&
                        settingsHubRows.allSatisfy { $0.enabled && $0.status == "connected" && $0.error == nil }
                default: defaultLayout = false
                }
                // Settings uses a full-size content view; contentLayoutRect excludes the title bar.
                if defaultLayout && settingsBannerError == nil && (settingsScrollOffsets[name(scroll)] ?? 0) == 0,
                   let size = settingsPanel?.contentView?.bounds.size,
                   size.width >= Self.settingsDefaultSize.width - 0.5,
                   size.height >= Self.settingsDefaultSize.height - 0.5,
                   let doc = scroll.documentView, doc.frame.height > scroll.contentSize.height + 0.75 {
                    clippedViews.append("\(name(scroll)): default viewport needs scrolling (\(doc.frame.height) pt in \(scroll.contentSize.height) pt)")
                }
                if scroll.hasHorizontalScroller && scroll.frame.height < 34 { overlappingSiblings.append(name(scroll)+": scroller geometry") }
                if let doc = scroll.documentView {
                    if scroll.hasVerticalScroller && !scroll.hasHorizontalScroller && doc.frame.width > scroll.contentSize.width + 0.5 {
                        clippedViews.append(name(scroll) + ": document exceeds the viewport width")
                    }
                }
            }
            let childViews: [NSView]
            // Native text/image internals are AppKit rendering layers, not layout
            // siblings authored by this UI (TextKit 2 overlays selection and content).
            if view is NSTextField || view is NSTextView || view is NSImageView || view is NSButton {
                childViews = []
            } else if let table = view as? NSTableView {
                let count = min(table.numberOfRows, 100)
                childViews = (0..<count).compactMap { table.view(atColumn: 0, row: $0, makeIfNecessary: false) }
            } else if let scroll = view as? NSScrollView, let doc = scroll.documentView {
                if doc is NSTableView || doc is NSTextView {
                    childViews = [doc]
                } else {
                    childViews = doc.subviews
                }
            } else {
                childViews = view.subviews.filter { !($0 is DirectoryActionHitView) }
            }
            if visible {
                let children = childViews.filter { !$0.isHidden && !($0 is NSVisualEffectView) }
                let parentBounds = (view as? NSScrollView)?.documentView?.bounds ?? view.bounds
                func frame(_ child: NSView) -> NSRect {
                    // Table cells live in separate row views; their local origins
                    // are all zero. Compare them in the table's coordinate space.
                    view is NSTableView ? child.convert(child.bounds,to:view) : child.frame
                }
                let edgeItems = children.filter { child in child.frame.height > 5 && (child is NSControl || ["settings_app_tier:","stratum_hub_status:","settings_channel_status:","settings_channel_badge:"].contains { child.identifier?.rawValue.hasPrefix($0) == true }) }
                let id = name(view)
                if view is SegmentBar {
                    var x = parentBounds.minX
                    for segment in children {
                        if segment.frame.minX != x || segment.frame.minY != parentBounds.minY ||
                           segment.frame.height != parentBounds.height || !parentBounds.contains(segment.frame) {
                            clippedViews.append(id + ": segment does not fill its slice: " + name(segment))
                        }
                        x = segment.frame.maxX
                    }
                }
                if id == "settings_channel_hub_bar" {
                    let scroll: NSScrollView? = view.superview.flatMap { findView(in: $0, id: "settings_channels_tab") }
                    if parentBounds.height != 38 || scroll?.frame.maxY != view.frame.minY {
                        clippedViews.append(id + ": bar must be pinned above the channel viewport")
                    }
                }
                if id == "inbox_control_bar", let detail: NSTextField = findView(in: view, id: "inbox_control_summary") {
                    if parentBounds.height != 50 || detail.maximumNumberOfLines != 1 ||
                       detail.cell?.wraps != false || detail.lineBreakMode != .byTruncatingTail {
                        clippedViews.append(id + ": expected a 50pt card with a single-line summary")
                    }
                }
                if id == "directory_warning" {
                    let retry = children.first { name($0) == "directory_query_retry" }
                    if parentBounds.isEmpty || !view.visibleRect.contains(parentBounds) ||
                       (directoryQueryState.notice?.message != nil && retry == nil) || (retry.map { control in
                        control.bounds.isEmpty || !parentBounds.contains(control.frame) ||
                        !control.visibleRect.contains(control.bounds) || view.hitTest(control.convert(
                            NSPoint(x: control.bounds.midX, y: control.bounds.midY), to: view.superview)) !== control
                    } ?? false) {
                        clippedViews.append(id + ": warning or Retry is clipped or occluded")
                    }
                }
                if let channels, let channelID = stripPrefix("stratum_hub:", from: id),
                   let row = channels.inventory.first(where: { $0.id == channelID }), row.can_configure_hub != true,
                   children.contains(where: { $0 is MenuControl || $0 is NSButton || ($0 as? NSTextField)?.isEditable == true }) {
                    semanticViolations.append("channel_service_controls: \(channelID)(\(channels.hub))")
                }
                let stratum = ["stratum_hub:","stratum_user:"].contains(where: { id.hasPrefix($0) })
                func checkActionRow(_ row: String, items: [NSView], midY: CGFloat, rightInset: CGFloat) {
                    guard !items.isEmpty else { return }
                    if let right = items.map({ $0.frame.maxX }).max(), abs(right - (parentBounds.maxX - rightInset)) > 1.5 {
                        let issue = id + ": " + row + " row is not edge anchored"
                        nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                    }
                    if items.contains(where: { abs($0.frame.midY - midY) > 1.5 }) {
                        let issue = id + ": " + row + " row controls are not vertically centered"
                        nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                    }
                }
                func actionItems(_ ids: Set<String>) -> [NSView] { children.filter { ids.contains(name($0)) } }
                switch id {
                case "host_hub_card":
                    let header: NSView? = findView(in: view, id: "host_hub_header")
                    let toggle: MenuControl? = findView(in: view, id: "toggle_host_hub")
                    let sharing = settings?.host_hub
                    let addressExpected = sharing.map { $0.enabled || $0.running } ?? false
                    let nameRow: NSView? = view.superview.flatMap { findView(in: $0, id: "host_name_row") }
                    let hostNameAbove = nameRow.map { $0.frame.minY >= view.frame.maxY + 6 } ?? false
                    if header == nil || toggle == nil || actionItems(["host_hub_options"]).count != 1 ||
                        actionItems(["host_hub_address_bar"]).count != (addressExpected ? 1 : 0) ||
                        actionItems(["host_hub_options_pane"]).count != (hostOptionsVisible ? 1 : 0) ||
                        (hostNameSettings != nil && !hostNameAbove) {
                        clippedViews.append(id + ": expected Host Name above sharing, with address and options mounted only when applicable")
                    }
                case "host_hub_header":
                    checkActionRow("sharing", items: actionItems(["host_hub_title", "host_hub_status", "toggle_host_hub"]),
                                   midY: 14, rightInset: 14)
                case "host_hub_address_bar":
                    checkActionRow("invite", items: actionItems(["host_hub_endpoint", "copy_hub_invite"]), midY: 14, rightInset: 14)
                    let endpoint = actionItems(["host_hub_endpoint"]).first
                    let invite = actionItems(["copy_hub_invite"]).first
                    let sharing = settings?.host_hub
                    let selectorExpected = sharing.map { $0.lan_url != nil && $0.tailscale_url != nil && $0.lan_url != $0.tailscale_url } ?? false
                    if endpoint == nil || invite == nil || (endpoint?.frame.maxX ?? .infinity) >= (invite?.frame.minX ?? 0) ||
                        actionItems(["host_hub_addr_track"]).count != (selectorExpected ? 1 : 0) {
                        clippedViews.append(id + ": expected address selector when available, then address and Copy Invite Code")
                    }
                case "host_hub_options_pane":
                    let port = actionItems(["Port:", "host_hub_port", "apply_host_hub_port"])
                    if port.count != 3 || port.contains(where: { abs($0.frame.midY - 50) > 1.5 }) || port.first?.frame.minX != 14 {
                        nonAnchoredActionBars.append(id + ": Port controls are not leading anchored and vertically centered")
                    }
                    checkActionRow("copy", items: actionItems(["copy_host_hub_token", "copy_host_hub_mcp_url"]),
                                   midY: 20, rightInset: 14)
                    let access: SegmentBar? = findView(in: view, id: "host_hub_auth_track")
                    let authTitles = access?.subviews.compactMap { ($0 as? MenuControl)?.label.stringValue }
                    if authTitles != ["No Auth", "Token"] || actionItems(["host_hub_trust_track"]).count != 1 ||
                        actionItems(["host_hub_port", "apply_host_hub_port", "copy_host_hub_mcp_url"]).count != 3 {
                        clippedViews.append(id + ": expected Port, No Auth / Token, Prompt Guard and Copy MCP URL")
                    }
                case "directory_composer":
                    let actions = actionItems(["composer_target", "composer_send", "composer_cancel"])
                    if let send = actions.first(where: { name($0) == "composer_send" }) {
                        checkActionRow("compose", items: actions, midY: send.frame.midY, rightInset: 12)
                    }
                case "settings_updates":
                    let header = actionItems(["updates_title", "close_updates"])
                    checkActionRow("header", items: header, midY: parentBounds.height - 26, rightInset: CitoMetrics.settingsInset)
                    for ids: Set<String> in [["check_for_updates", "update_release_notes"],
                                            ["cancel_update_confirmation", "confirm_update"],
                                            ["retry_update", "download_update_manually"]] {
                        let row = actionItems(ids)
                        if let first = row.first, let left = row.map(\.frame.minX).min(),
                           abs(left - CitoMetrics.settingsInset) > 1.5 || row.contains(where: { abs($0.frame.midY - first.frame.midY) > 1.5 }) {
                            nonAnchoredActionBars.append(id + ": update controls are not leading anchored and vertically centered")
                        }
                    }
                case "remote_mcp_connectors":
                    checkActionRow("onboarding", items: actionItems(["configure_remote_mcp_hub", "open_remote_mcp_guide"]),
                                   midY: 20, rightInset: 14)
                    checkActionRow("endpoint", items: actionItems(["remote_mcp_endpoint", "copy_connector_mcp_url"]),
                                   midY: parentBounds.height - 39, rightInset: 14)
                case "hub_mcp_row":
                    checkActionRow("MCP URL", items: actionItems(["hub_mcp_url", "copy_remote_hub_mcp_url"]), midY: 12, rightInset: 14)
                case "add_hub_form":
                    checkActionRow("submit", items: actionItems(["cancel_add_hub", "submit_add_hub"]), midY: 22, rightInset: 14)
                default: break
                }
                if view is DirectoryCandidateCellView, let action = edgeItems.first(where: { $0 is MenuControl }) {
                    checkActionRow("candidate", items: [action], midY: parentBounds.midY, rightInset: 16)
                }
                let pairingActions = id.hasPrefix("stratum_user:") ? edgeItems.filter { item in
                    ["copy_pair_command:", "open_pair_url:", "cancel_pair_channel:"].contains { name(item).hasPrefix($0) }
                } : []
                checkActionRow("pairing", items: pairingActions, midY: 51, rightInset: CitoMetrics.cardInset)
                if ["inbox_control_bar","footer","settings_footer","directory_footer"].contains(id) || stratum || ["settings_channel:","settings_hub:","settings_app:"].contains(where: { id.hasPrefix($0) }) || id == "directory_facet_bar" {
                    let barItems = edgeItems.filter { item in
                        if id == "inbox_control_bar" { return item is MenuControl }
                        if id == "directory_facet_bar", item.identifier?.rawValue == "directory_type_picker" { return false }
                        return (item as? NSTextField).map(isTextInput) != true && name(item) != "manual_hub_oidc" && !name(item).hasPrefix("manual_channel:") && !pairingActions.contains { $0 === item }
                    }
                    if id == "inbox_control_bar", barItems.contains(where: { abs($0.frame.midY-parentBounds.midY)>1.5 }) {
                        let issue = id + ": controls are not centered in the bar"
                        nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                    }
                    var rows: [(String,CGFloat)] = []
                    if let top = barItems.map({ $0.frame.midY }).max() { rows.append(("top",top)) }
                    let wrappedFacets = id == "directory_facet_bar" && view.bounds.height == 2 * 32
                    if stratum || wrappedFacets, let bottom = barItems.map({ $0.frame.midY }).min(), bottom != rows.first?.1 { rows.append(("bottom",bottom)) }
                    for (row,y) in rows {
                        // Cards contain authored title, field, and action rows.
                        // Single-row bars/footers must retain every sibling,
                        // including controls displaced beyond a row tolerance.
                        let singleRow = !wrappedFacets && ["inbox_control_bar","footer","settings_footer","directory_footer","directory_facet_bar"].contains(id)
                        let items = singleRow ? barItems : barItems.filter { abs($0.frame.midY-y) <= 8 }
                        let leadingClearOnly = id.hasPrefix("stratum_hub:") && row == "bottom" && items.count == 1 && name(items[0]).hasPrefix("more_channel_service:")
                        let unanchored = leadingClearOnly ? abs(items[0].frame.minX - CitoMetrics.cardInset) > 1.5 :
                            (items.map { $0.frame.maxX }.max() ?? 0) < parentBounds.width - 20.5
                        if unanchored {
                            let issue = id + ": " + row + " row is not edge anchored"
                            nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                        }
                        if let minY = items.map({ $0.frame.midY }).min(), let maxY = items.map({ $0.frame.midY }).max(), maxY-minY > 1.5 {
                            let issue = id + ": " + row + " row controls are not vertically centered"
                            nonAnchoredActionBars.append(issue); clippedViews.append(issue)
                        }
                    }
                }
                // Compare authored leaf labels with controls even through nested
                // layout groups, including rounded text/status containers.
                if view is SurfaceView || view is DirectoryResultCellView || view.identifier != nil {
                    func leaves(_ parent: NSView) -> [NSView] {
                        parent.subviews.filter { !$0.isHidden }.flatMap { child -> [NSView] in
                            if child is NSTextField || child is MenuControl || child is NSButton || child is NSSegmentedControl || child is NSSwitch { return [child] }
                            if child is DirectoryResultCellView || child is NSScrollView { return [] }
                            return leaves(child)
                        }
                    }
                    let descendants = leaves(view)
                    let labels = descendants.compactMap { $0 as? NSTextField }.filter { !isTextInput($0) }
                    let controls = descendants.filter { $0 is MenuControl || $0 is NSButton || $0 is NSSegmentedControl || $0 is NSSwitch }
                    for label in labels {
                        let labelFrame = label.convert(label.bounds,to:view).insetBy(dx:0.5,dy:0.5)
                        for control in controls where labelFrame.intersects(control.convert(control.bounds,to:view).insetBy(dx:0.5,dy:0.5)) {
                            overlappingSiblings.append("\(id): \(name(label)) / \(name(control)) (nested)")
                        }
                    }
                }
                let paddedSurface = (view as? SurfaceView).map { $0.fillColor.alphaComponent > 0 || ($0.layer?.borderWidth ?? 0)>0 } ?? false
                if (paddedSurface || view is DirectoryResultCellView || view is UpdateSurface) && view.frame.width >= 60 && view.frame.height >= 32
                   && !["settings_panel","directory_panel"].contains(id) {
                    func checkPadding(_ child: NSView) {
                        // A scroll view is a separate viewport; its AppKit chrome
                        // is not authored card content. Its document is audited separately.
                        guard !child.isHidden, !(child is NSVisualEffectView), !(child is NSScrollView) else { return }
                        let terminal = child is NSControl || child is NSImageView || child.subviews.isEmpty
                        let painted = (child as? SurfaceView).map { $0.fillColor.alphaComponent > 0 || ($0.layer?.borderWidth ?? 0) > 0 } ?? false
                        if terminal || painted {
                            let f = child.convert(child.bounds,to:view)
                            if f.width > 5 && f.height > 5, !parentBounds.insetBy(dx:6,dy:6).contains(f) {
                                let issue = "\(id) > \(name(child)): card padding < 6pt"
                                tightPadding.append(issue); clippedViews.append(issue)
                            }
                        }
                        if !terminal { child.subviews.forEach(checkPadding) }
                    }
                    children.forEach(checkPadding)
                }
                // Private AppKit alert containers can have invalid bounds and button frames before presentation.
                if !NSStringFromClass(type(of: view)).hasPrefix("_NSAlert") {
                    for (index, child) in children.enumerated() {
                        let f = frame(child)
                        if f.minX < -0.5 || f.minY < -0.5 || f.maxX > parentBounds.width + 0.5 || f.maxY > parentBounds.height + 0.5 {
                            clippedViews.append("\(name(view)) > \(name(child))")
                        }
                        // AppKit aligns native controls without their bezel and shadow margins.
                        let alignment = child.alignmentRect(forFrame: f).insetBy(dx: 0.5, dy: 0.5)
                        for other in children.dropFirst(index+1)
                        where alignment.intersects(other.alignmentRect(forFrame: frame(other)).insetBy(dx: 0.5, dy: 0.5)) {
                            overlappingSiblings.append("\(name(view)): \(name(child)) / \(name(other))")
                        }
                    }
                }
            }
            var result: [String: Any] = ["instance": String(describing:ObjectIdentifier(view)), "id": (view as? DirectoryPeerCellView)?.inspectionId ?? view.identifier?.rawValue ?? "", "width": view.frame.width,
                "height": view.frame.height, "x": view.frame.origin.x, "y": view.frame.origin.y,
                "radius": view.layer?.cornerRadius ?? 0, "hidden": !visible,
                "children": childViews.map { project($0, visible: visible, background: surface, opacity: opacity, enabled: enabled) }]
            if view is ApprovalCardView {
                result["in_viewport"] = !view.visibleRect.isEmpty
                result["window_visible"] = view.window?.isVisible == true
                result["window_unoccluded"] = view.window?.occlusionState.contains(.visible) == true
            }
            if let effect=view as? NSVisualEffectView { result["material"]=effect.material.rawValue }
            if let focusContrast { result["focus_contrast"] = focusContrast }
            result["control_border_contrast"] = controlBorderContrast
            result["contrast"] = contrast
            result["placeholder_contrast"] = placeholderContrast
            if let hubName = stripPrefix("settings_hub_status_dot:", from: name(view)), let dot = view as? SurfaceView,
               let hub = hubs.first(where: { $0.name == hubName }) {
                let status = hub.enabled ? hub.status : "disabled"
                let expected = resolved(statusColor(status), in: dot.effectiveAppearance)
                result["matches_live_status"] = resolved(dot.fillColor, in: dot.effectiveAppearance) == expected
            }
            result["background"] = components(textBackground ?? fill)
            result["border"] = components(view.layer?.borderColor.flatMap { NSColor(cgColor: $0) })
            result["border_width"] = view.layer?.borderWidth ?? 0
            if let tooltip=view.toolTip { result["tooltip"]=tooltip }
            if view is SurfaceView, view.accessibilityRole() == .staticText || view.identifier?.rawValue == "composer_target", let label=view.subviews.compactMap({$0 as? NSTextField}).first {
                result["text"]=label.stringValue; result["tooltip"]=view.toolTip ?? ""
                result["accessibility_role"]=view.accessibilityRole()?.rawValue ?? ""
            }
            if let image = view as? NSImageView {
                view.effectiveAppearance.performAsCurrentDrawingAppearance { result["tint"] = components(image.contentTintColor) }
            }
            if let scroll = view as? NSScrollView {
                result["scroller_style"] = scroll.scrollerStyle.rawValue
                result["content_width"] = scroll.contentSize.width
                result["content_height"] = scroll.contentSize.height
                result["document_width"] = scroll.documentView?.frame.width
                result["document_height"] = scroll.documentView?.frame.height
                result["scroll_required"] = (scroll.documentView?.frame.height ?? 0) > scroll.contentSize.height + 0.75
                result["draws_background"] = scroll.drawsBackground
                result["content_x"] = scroll.contentView.bounds.origin.x
                result["content_y"] = scroll.contentView.bounds.origin.y
                if (name(scroll) == "active_scroll" || SettingsTab.allCases.contains { $0.scrollId == name(scroll) }), let doc = scroll.documentView {
                    let viewport = scroll.documentVisibleRect
                    result["fully_visible_rows"] = doc.subviews.filter { viewport.contains($0.frame) }.map(name)
                }
            }
            if let bar = view as? SegmentBar {
                result["selected_id"] = bar.selected?.identifier?.rawValue
            }
            if view is InventoryPicker || view is MenuControl || view is DirectoryPeerCellView, let menu = view.menu {
                func options(_ menu: NSMenu) -> [[String: Any]] {
                    menu.items.map { item in
                        var option: [String: Any] = ["id": item.identifier?.rawValue ?? item.title, "title": item.title, "tooltip": item.toolTip ?? "",
                            "accessibility_help": item.accessibilityHelp() ?? "", "enabled": item.isEnabled, "state": item.state.rawValue]
                        option["options"] = item.submenu.map(options)
                        return option
                    }
                }
                result["options"] = options(menu)
            }
            if let picker = view as? InventoryPicker {
                result["kind"] = "popup"
                result["text"] = picker.titleOfSelectedItem
                result["selected_id"] = picker.selectedItem?.identifier?.rawValue
                result["window_y"] = picker.convert(picker.bounds, to: nil).minY
                result["accessibility_role"] = picker.accessibilityRole()?.rawValue
            }
            if let table = view as? NSTableView, table === directoryTableView {
                result["column_width"] = table.tableColumns.first?.width
            }
            if let cell = view as? DirectoryPeerCellView {
                result["reuse_identifier"] = cell.identifier?.rawValue ?? ""
                if let item = cell.activityItem { result["activity"] = ["hub": item.hub, "signal_id": item.signal_id] }
            }
            if let tableRow {
                result["selected"] = tableRow.isSelected
                result["selection_emphasized"] = tableRow.isSelected && tableRow.isEmphasized
                result["row_height"] = tableRow.frame.height
            }
            if ["reader_text", "directory_summary", "directory_shortcuts"].contains(name(view)) || name(view).hasPrefix("act_title:") {
                result["accessibility_value"] = view.accessibilityValue() as? String
                result["accessibility_label"] = view.accessibilityLabel() ?? ""
                result["tooltip"] = view.toolTip ?? ""
            }
            if let reader = view as? NSTextView, ["reader_text", "details_text"].contains(name(view)) {
                result["text"] = reader.string
                result["selectable"] = reader.isSelectable
                result["editable"] = reader.isEditable
                result["rich_text"] = reader.isRichText
                result["selection_length"] = reader.selectedRange().length
                if name(view) == "reader_text", let storage = reader.textStorage {
                    if let layout = reader.layoutManager, let container = reader.textContainer {
                        let visible = reader.visibleRect.offsetBy(dx: -reader.textContainerOrigin.x, dy: -reader.textContainerOrigin.y)
                        let glyphs = layout.glyphRange(forBoundingRect: visible, in: container)
                        let characters = layout.characterRange(forGlyphRange: glyphs, actualGlyphRange: nil)
                        result["visible_text"] = (storage.string as NSString).substring(with: characters)
                    }
                    var runs: [[String: Any]] = []
                    storage.enumerateAttributes(in: NSRange(location: 0, length: storage.length)) { attributes, range, _ in
                        let font = attributes[.font] as? NSFont
                        var run: [String: Any] = ["text": (storage.string as NSString).substring(with: range),
                            "attachment": attributes[.attachment] != nil, "link": attributes[.link].map(String.init(describing:)) ?? ""]
                        run["size"] = font?.pointSize
                        run["bold"] = font?.fontDescriptor.symbolicTraits.contains(.bold)
                        run["monospace"] = font?.isFixedPitch
                        runs.append(run)
                    }
                    result["runs"] = runs
                }
            }
            if let label = view as? NSTextField {
                if ["settings_error_label", "host_hub_error", "directory_warning_label", "channel_inventory_error"].contains(name(label)) ||
                    name(label).hasPrefix("settings_channel_detail:") || label.superview?.identifier?.rawValue == "menu_error_row" {
                    result["diagnostic_tone"] = label.textColor == CitoPalette.warningText ? "advisory"
                        : label.textColor == CitoPalette.dangerText ? "error" : "neutral"
                }
                result["text"] = label is NSSecureTextField ? "••••" : label.stringValue
                if name(label).hasPrefix("settings_app_status:") || isChannelStatus(name(label)) {
                    result["foreground"] = label.textColor.map { components(resolved($0, in: label.effectiveAppearance)) }
                }
                result["font_size"] = label.font?.pointSize
                if isTextInput(label), let cell = label.cell, let font = label.font,
                   cell.usesSingleLineMode || label.maximumNumberOfLines == 1 || !cell.wraps {
                    let lineHeight = NSLayoutManager().defaultLineHeight(for: font)
                    let drawingHeight = cell.drawingRect(forBounds: label.bounds).height
                    let visibleHeight = label.bounds.intersection(label.visibleRect).height
                    result["line_height"] = lineHeight
                    result["drawing_height"] = drawingHeight
                    result["visible_height"] = visibleHeight
                    if visible, drawingHeight < lineHeight {
                        clippedViews.append("\(name(label)): cell clips single-line text (\(drawingHeight) < \(lineHeight) pt)")
                    }
                    if let editor = label.currentEditor() as? NSTextView, editor.superview != nil {
                        let clipHeight = editor.bounds.intersection(editor.visibleRect).height
                        result["editor_clip_height"] = clipHeight
                        // A scrolled-out field is not an intrinsic editor clipping defect.
                        if visible, visibleHeight >= label.bounds.height, clipHeight < lineHeight {
                            clippedViews.append("\(name(label)): field editor clips single-line text (\(clipHeight) < \(lineHeight) pt)")
                        }
                    }
                }
                result["secure"] = label is NSSecureTextField
                result["editable"] = label.isEditable
                result["wraps"] = label.cell?.wraps ?? false
                result["truncates_tail"] = label.lineBreakMode == .byTruncatingTail
                result["truncates_last_visible_line"] = label.cell?.truncatesLastVisibleLine
                result["maximum_lines"] = label.maximumNumberOfLines
                result["placeholder"] = label.placeholderAttributedString?.string ?? label.placeholderString ?? ""
                result["tooltip"] = label.toolTip ?? ""
                result["label_width"] = label.cell?.drawingRect(forBounds: label.bounds).width ?? label.bounds.width
                result["label_measured_width"] = label.cell?.cellSize.width ?? label.attributedStringValue.size().width
            }
            if let control = view as? NSControl {
                result["enabled"] = control.isEnabled; result["alpha"] = control.alphaValue
                result["accessibility_label"] = control.accessibilityLabel() ?? ""
                result["accessibility_help"] = control.accessibilityHelp() ?? ""
                result["accessibility_element"] = control.isAccessibilityElement()
                // NSButton's native cell supplies the role and value in offscreen windows.
                let cell = (control as? NSButton)?.cell
                result["accessibility_role"] = (cell?.accessibilityRole() ?? control.accessibilityRole())?.rawValue ?? ""
                if let picker = control as? InventoryPicker {
                    result["accessibility_value"] = picker.accessibilityValue() as? String
                } else if let value = (cell?.accessibilityValue() ?? control.accessibilityValue()) as? NSNumber {
                    result["accessibility_value"] = value
                }
                if name(control) == "open_remote_mcp_guide" {
                    result["opens_external_url"] = remoteMCPGuideDestination != nil
                }
                result["can_become_key_view"] = control.canBecomeKeyView
                result["focused"] = control.window?.firstResponder === control
                result["accepts_first_mouse"] = control.acceptsFirstMouse(for: nil)
            }
            if let button = view as? NSButton {
                let title = button.attributedTitle
                let titleFont = title.length > 0 ? title.attribute(.font, at: 0, effectiveRange: nil) as? NSFont : nil
                result["text"] = (button as? InventoryPicker)?.titleOfSelectedItem ?? button.title
                result["native_button"] = true
                result["control_size"] = button.controlSize.rawValue
                result["font_size"] = (titleFont ?? button.font)?.pointSize
                if let cell = button.cell {
                    let requiredWidth = cell.cellSize.width
                    result["intrinsic_width"] = requiredWidth
                    if visible, !(button is InventoryPicker), title.length > 0, requiredWidth > button.bounds.width {
                        // AppKit can intentionally lay an alert's title out on multiple lines.
                        let titleRect = cell.titleRect(forBounds: button.bounds)
                        let wrapped = title.boundingRect(with: NSSize(width: titleRect.width, height: .greatestFiniteMagnitude),
                            options: [.usesLineFragmentOrigin, .usesFontLeading])
                        if !cell.wraps || wrapped.width > titleRect.width || wrapped.height > titleRect.height {
                            clippedViews.append("\(name(button)): native button title does not fit")
                        }
                    }
                    if button is SettingsCheckbox {
                        let mark = cell.imageRect(forBounds: button.bounds)
                        result["switch_fits"] = !mark.isEmpty && button.bounds.contains(mark)
                    }
                }
            }
            if let control = view as? MenuControl {
                result["text"] = control.label.stringValue; result["tooltip"] = control.toolTip ?? ""
                if name(control).hasPrefix("app_maintenance:") { result["menu_titles"] = control.menu?.items.map(\.title) }
                result["accessibility_label"] = control.accessibilityLabel() ?? ""
                result["label_width"] = control.label.frame.width
                result["label_measured_width"] = measureTextWidth(control.label.stringValue,font:control.label.font ?? .systemFont(ofSize:12))
                result["green"] = control.label.textColor == CitoPalette.successText
                result["hovered"] = control.isHovered
                result["pressed"] = control.isPressed
                control.effectiveAppearance.performAsCurrentDrawingAppearance { result["foreground"] = components(control.label.textColor) }
                if let symbol = control.symbolName { result["symbol"] = symbol }
                if let menu = control.menu, control.identifier?.rawValue.hasPrefix("scope:") == true {
                    result["choices"] = menu.items.map { item -> [String: Any] in
                        let detail: String?
                        if #available(macOS 14.4, *) { detail = item.subtitle }
                        else { detail = item.toolTip }
                        return ["value": item.representedObject as? String ?? "", "title": item.title,
                                "detail": detail ?? "", "selected": item.state == .on] as [String: Any]
                    }
                }
            }
            return result
        }
        func checkHitTests(_ view: NSView, root: NSView, surface: String, visible: Bool = true) {
            let visible = visible && !view.isHidden && view.alphaValue > 0.01
            guard visible else { return }
            let field = view as? NSTextField
            if let control = view as? NSControl, control.isEnabled,
               (control as? MenuControl)?.pressed != nil || control is NSButton || field?.isEditable == true {
                // Sample the visible interior in the root's superview coordinates.
                let bounds = control.bounds.intersection(control.visibleRect)
                if control.superview is UpdateSurface && !bounds.contains(control.bounds) {
                    clippedViews.append("\(name(control)): outside the Updates hit region")
                }
                if !bounds.isEmpty {
                    let editor = field?.currentEditor()
                    let occluded = [0.15, 0.5, 0.85].contains { fraction in
                        let point = control.convert(NSPoint(x:bounds.minX+bounds.width*fraction,y:bounds.midY),to:root.superview)
                        let hit = root.hitTest(point)
                        // AppKit may delegate a native control's hit to one of its subviews.
                        let nativeControlHit = (control is NSSearchField || control is NSButton) && hit?.isDescendant(of: control) == true
                        let rowActionHit = (hit as? DirectoryActionHitView).map {
                            guard let parent = $0.superview else { return false }
                            return $0.control(at: parent.convert(point, from: root.superview)) === control
                        } ?? false
                        return hit !== control && (editor == nil || hit !== editor) && !nativeControlHit && !rowActionHit
                    }
                    if occluded {
                        overlappingSiblings.append("\(surface) > \(name(control)): occluded in hitTest")
                    }
                }
            }
            if field != nil || view is NSButton { return }
            for child in view.subviews { checkHitTests(child,root:root,surface:surface,visible:visible) }
        }
        let menuRoot = menuPopover.rows
        checkHitTests(menuRoot, root: menuRoot, surface: "menu")
        if let root = settingsInteractionWindow?.contentView { checkHitTests(root,root:root,surface:"settings") }
        if let root = directoryInteractionWindow?.contentView { checkHitTests(root,root:root,surface:"directory") }
        let menuScroll = menuRoot.enclosingScrollView
        let menuTree = menuScroll.map { project($0) }
        let items = (menuTree?["children"] as? [[String: Any]]) ?? menuRoot.subviews.map { project($0) }
        let scrollState = menuTree?.filter { $0.key != "children" }
        func verticalScrollOwners(_ view: NSView) -> Int {
            guard !view.isHidden else { return 0 }
            let ownsScroll = (view as? NSScrollView)?.hasVerticalScroller == true
            return (ownsScroll ? 1 : 0) + view.subviews.reduce(0) { $0 + verticalScrollOwners($1) }
        }
        var directoryItems = directoryPanel?.contentView.map { [project($0)] } ?? []
        if let alert = testWorkspaceSheet?.alert, let rootView = alert.window.contentView {
            var root = project(rootView)
            root["informative_text"] = alert.informativeText
            directoryItems = [root]
        }
        var settingsItems = settingsPanel?.contentView.map { [project($0)] } ?? []
        if visibleSettingsBanner?.owner?.inlineTarget == .hostPort || visibleMenuBanner?.owner?.inlineTarget == .hostPort {
            semanticViolations.append("duplicate_error_banner: Port Apply belongs to the port control")
        }
        if let confirmation = confirmationSheet, let root = confirmation.alert.window.contentView {
            let alert = confirmation.alert
            var sheet = project(root)
            sheet["on_screen"] = alert.window.isVisible
            sheet["attached"] = alert.window.sheetParent != nil
            sheet["message_text"] = alert.messageText
            sheet["informative_text"] = ((alert.accessoryView as? NSScrollView)?.documentView as? NSTextView)?.string ?? alert.informativeText
            switch alert.alertStyle {
            case .informational: sheet["alert_style"] = "informational"
            case .warning: sheet["alert_style"] = "warning"
            case .critical: sheet["alert_style"] = "critical"
            @unknown default: sheet["alert_style"] = "unknown"
            }
            sheet["buttons"] = alert.buttons.map { $0.identifier?.rawValue ?? "" }
            sheet["default_id"] = alert.buttons.first { $0.cell === alert.window.defaultButtonCell }?.identifier?.rawValue
            if confirmation.parent === settingsPanel { settingsItems.append(sheet) }
            else { directoryItems.append(sheet) }
        }
        let selectedId: String
        if directoryMode == "activity" {
            selectedId = selectedActivity?.signal_id ?? ""
        } else if directoryRows.indices.contains(directorySelectedIndex) {
            switch directoryRows[directorySelectedIndex] {
            case .peer(let peer): selectedId = peer.scoped_id
            case .candidate(let c): selectedId = "candidate:\(c.hub):\(c.harness):\(c.session_id)"
            case .sectionHeader: selectedId = ""
            }
        } else {
            selectedId = directoryFilteredPeers.indices.contains(directorySelectedIndex)
                ? directoryFilteredPeers[directorySelectedIndex].scoped_id : ""
        }
        let button = status?.button ?? headlessStatusButton
        let image = button?.image
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 40, pixelsHigh: 40, bitsPerSample: 8,
            samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        NSGraphicsContext.current?.cgContext.scaleBy(x: 2, y: 2)
        image?.draw(in: NSRect(x: 0, y: 0, width: 20, height: 20))
        NSGraphicsContext.restoreGraphicsState()
        func alpha(_ x: CGFloat, _ y: CGFloat) -> CGFloat {
            // Bitmap rows start at the top; drawing coordinates start at the bottom.
            return bitmap.colorAt(x: Int(x * 2), y: 39 - Int(y * 2))?.alphaComponent ?? 0
        }
        let probes: [String: CGFloat] = ["arc": alpha(1.75, 10), "core": alpha(9.2, 10),
            "wave": alpha(18.75, 10), "arc_gap": alpha(15.2, 10), "warning_dot": alpha(15.7, 4.3),
            "warning_ring": alpha(12.5, 4.3), "outside_cutout": alpha(11.0, 4.3), "inside_dot": alpha(17.0, 4.3)]
        if let button = button {
            let title = button.title + button.attributedTitle.string
            if title.unicodeScalars.contains(where: { $0.value > 0x27BF && $0.properties.isEmoji }) {
                jargonLeaks.append("status_button: color emoji")
            }
        }
        if let button {
            for (source, value) in [("title", button.title), ("attributed title", button.attributedTitle.string),
                                    ("tooltip", button.toolTip), ("accessibility label", button.accessibilityLabel())] {
                if let value, Self.matches(rawWireTokenRegex, in: value) {
                    semanticViolations.append("raw_wire_token_leak: status_button: \(source)")
                }
            }
        }
        let font = button.flatMap { $0.attributedTitle.length > 0 ? $0.attributedTitle.attribute(.font, at: 0, effectiveRange: nil) as? NSFont : nil }
        let traits = font?.fontDescriptor.object(forKey: .traits) as? [NSFontDescriptor.TraitKey: Any]
        let effectiveClipboard = readPasteboardString()
        let now = Date()
        let snapshot: [String: Any] = ["items": items, "tight_padding": tightPadding, "non_anchored_action_bars": nonAnchoredActionBars, "truncated_labels": truncatedLabels, "overlapping_siblings": overlappingSiblings, "clipped_views": clippedViews, "icon_alpha": probes, "count": uniqueSessionCount(for: effectiveTargetHub),
            "home_basename": (NSHomeDirectory() as NSString).lastPathComponent,
            "rename_field_identity": renameField.map { String(describing:ObjectIdentifier($0)) } ?? "",
            "menu_scroll": scrollState as Any? ?? NSNull(),
            "menu_vertical_scroll_owners": menuScroll.map(verticalScrollOwners) ?? 0,
            "popover_shown": menuPopover.isShown,
            "popover_behavior": menuPopover.behavior.rawValue,
            "menu_responder": (menuRoot.window?.firstResponder as? NSView)?.identifier?.rawValue ?? "",
            "low_contrast_labels": lowContrastLabels, "jargon_leaks":jargonLeaks, "address_mismatches":addressMismatches, "semantic_violations": semanticViolations,
            "edit_menu": NSApp.mainMenu?.items.first(where: { $0.submenu?.title == "Edit" })?.submenu?.items.map { ["title": $0.title, "key": $0.keyEquivalent, "action": $0.action.map(NSStringFromSelector) ?? "", "shift": $0.keyEquivalentModifierMask.contains(.shift)] as [String: Any] } ?? [],
            "window_frames": [settingsPanel, directoryPanel].compactMap { window in
                window.map { [$0.frame.minX, $0.frame.minY, $0.frame.width, $0.frame.height] }
            },
            "key_panels": [settingsPanel, directoryPanel].compactMap { window -> [String: Any]? in
                guard let window = window else { return nil }
                return ["titled": window.styleMask.contains(.titled), "full_size_content": window.styleMask.contains(.fullSizeContentView),
                    "automatic_key_view_loop": window.autorecalculatesKeyViewLoop,
                    "hidden_title": window.titleVisibility == .hidden, "transparent_titlebar": window.titlebarAppearsTransparent,
                    "closable": window.styleMask.contains(.closable), "miniaturizable": window.styleMask.contains(.miniaturizable),
                    "visible_window_buttons": KeyWindow.chromeButtons.allSatisfy { window.standardWindowButton($0)?.isHidden == false },
                    "close_enabled": window.standardWindowButton(.closeButton)?.isEnabled == true,
                    "miniaturize_enabled": window.standardWindowButton(.miniaturizeButton)?.isEnabled == true,
                    "zoom_disabled": window.standardWindowButton(.zoomButton)?.isEnabled == false,
                    "close_and_minimize_hit_test": [NSWindow.ButtonType.closeButton, .miniaturizeButton].allSatisfy { type in
                        guard let frame = window.contentView?.superview, let button = window.standardWindowButton(type) else { return false }
                        let center = button.convert(NSPoint(x: button.bounds.midX, y: button.bounds.midY), to: frame.superview)
                        return frame.hitTest(center) === button
                    },
                    "window_button_positions": KeyWindow.chromeButtons.compactMap { type -> [CGFloat]? in
                        guard let content = window.contentView, let button = window.standardWindowButton(type) else { return nil }
                        let rect = content.convert(button.bounds, from: button)
                        return [rect.minX, content.bounds.maxY - rect.midY]
                    }]
            },
            "field_editors": [settingsPanel, directoryPanel, menuPopover.rows.window, testWorkspaceSheet?.alert.window].compactMap { window -> [String: Any]? in
                guard let editor = window?.firstResponder as? NSTextView else { return nil }
                return ["id": (editor.delegate as? NSTextField)?.identifier?.rawValue ?? "", "instance": String(describing:ObjectIdentifier(editor)),
                    "marked": editor.hasMarkedText(), "selection_length": editor.selectedRange().length,
                    "selection_location": editor.selectedRange().location, "editable": editor.isEditable,
                    "visible_x": (editor.superview as? NSClipView)?.bounds.origin.x ?? editor.visibleRect.origin.x,
                    "can_undo": editor.undoManager?.canUndo ?? false, "undo_groups": editor.undoManager?.groupingLevel ?? -1,
                    "automatic_groups": editor.undoManager?.groupsByEvent ?? false,
                    "attached": (editor.delegate as? NSTextField)?.currentEditor() === editor]
            },
            "directory_copy_remaining": feedback.deadlines(for: .directoryCopy).mapValues { $0.timeIntervalSince(now) },
            "activity_copy_remaining": feedback.deadlines(for: .activityCopy).mapValues { $0.timeIntervalSince(now) },
            "hub_attachment_counts": Dictionary(uniqueKeysWithValues: hubs.map { ($0.name, $0.attachments?.count ?? 0) }),
            "available_count": available.count, "rebuilds": rebuildCount,
            "directory_open": directoryVisible, "directory_mode": directoryMode, "activity_filter": activityFilter,
            "unread_count": unreadCount, "composer_open": !(directoryComposerBar?.isHidden ?? true),
            "composer_target": composerTarget, "composer_reply_signal_id": composerReplySignalId ?? "",
            "directory_hub": directoryHub,
            "network_online_count": networkOnlineCount, "directory_online_count": scopedDirectoryOnlineCount,
            "directory_matched_count": directoryMatchedCount, "directory_query": directoryQuery,
            "directory_scope": directoryScopeFilter, "directory_harness": directoryHarnessFilter.wireHarness,
            "directory_harness_mode": directoryHarnessFilter.wireMode,
            "directory_selected_id": selectedId,
            "directory_selected_activity": selectedActivity.map { ["hub": $0.hub, "signal_id": $0.signal_id] } as Any? ?? NSNull(),
            "directory_selected_index": directorySelectedIndex, "directory_items": directoryItems,
            "directory_selection_visible": directoryTableView.map { table in directorySelectedIndex >= 0 && directorySelectedIndex < table.numberOfRows && table.visibleRect.contains(table.rect(ofRow:directorySelectedIndex)) } ?? false,
            "settings_open": settingsVisible, "settings_tab": settingsActiveTab,
            "active_global_shortcut": activeGlobalHotKeyBinding?.title as Any? ?? NSNull(),
            "pending_hub_save": hubForm.draft.pendingSave?.requestId ?? "",
            "host_hub_port_pending": hostPort.pending,
            "pending_app_checks": pendingControls.filter { $0.value.appCheck }.keys.sorted(),
            "pending_channel_saves": pendingControls.filter { $0.value.channelSave != nil }.keys.sorted(),
            "pending_channel_resets": pendingControls.filter { $0.value.channelReset.map { $0.hub || $0.user } == true }.keys.sorted(),
            "pending_controls": pendingControls.keys.sorted(),
            "settings_rebuild_deferred": settingsRebuildDeferred,
            "settings_channel_hub": mountedChannelsSettings?.hub ?? "",
            "settings_launch_at_login": settings?.launch_at_login ?? false, "settings_items": settingsItems,
            "icon_template": image?.isTemplate ?? false, "icon_width": image?.size.width ?? 0,
            "icon_height": image?.size.height ?? 0, "clipboard": effectiveClipboard,
            "button_tooltip": button?.toolTip ?? "", "button_accessibility_label": button?.accessibilityLabel() ?? "",
            "button_title": button?.title ?? "", "button_image_position": button?.imagePosition.rawValue ?? -1,
            "button_font_size": font?.pointSize ?? 0, "button_font_weight": traits?[.weight] as? CGFloat ?? 0,
            "button_font_features": (font?.fontDescriptor.object(forKey: .featureSettings) as? [[NSFontDescriptor.FeatureKey: Any]] ?? []).map { feature in
                ["type": feature[.typeIdentifier] as? Int ?? -1, "selector": feature[.selectorIdentifier] as? Int ?? -1]
            },
            "button_digit_widths": font.map { font in ["11111111", "88888888"].map { ($0 as NSString).size(withAttributes: [.font: font]).width } } ?? []]
        diagnostic("menu " + String(data: try! JSONSerialization.data(withJSONObject: snapshot, options: [.sortedKeys]), encoding: .utf8)!)
    }
}
#endif
