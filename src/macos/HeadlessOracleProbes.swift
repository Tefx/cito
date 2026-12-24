import AppKit

#if CITO_HEADLESS_ORACLE
class OracleScrollView: NSScrollView {
    weak var oracleCompanion: Companion?

    private func pinScrollerStyle() {
        // AppKit may reset a scroll view to the host's preference on mount or retile.
        if let style = oracleCompanion?.testScrollerStyleOverride, scrollerStyle != style {
            scrollerStyle = style
        }
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        pinScrollerStyle()
    }

    override func tile() {
        pinScrollerStyle()
        super.tile()
    }
}

extension Companion {
    func handleOracleInspection(_ op: String, _ object: [String: Any]) -> Bool {
        if op == "test_render_state" {
            func containsRename(_ view: NSView) -> Bool {
                view.identifier?.rawValue.hasPrefix("rename_field:") == true || view.subviews.contains(where: containsRename)
            }
            let windows = [settingsPanel, directoryPanel].compactMap { $0 }
            let effects = windows.flatMap { $0.contentView?.subviews.compactMap { $0 as? NSVisualEffectView } ?? [] }
            let snapshot: [String: Any] = [
                "menu_open": menuState.isOpen, "menu_dirty": menuState.dirty, "menu_rebuilds": rebuildCount,
                "mounted_rename": containsRename(menuPopover.rows),
                "directory_open": directoryVisible, "directory_dirty": directoryDirty, "directory_reloads": directoryReloadCount,
                "quick_select_return_pid": previousFrontmostApp.map { Int($0.processIdentifier) } ?? 0,
                "last_reactivated_pid": lastReactivatedPID,
                "composer_reference": currentComposerReference.map { ["hub": $0.hub, "signal_id": $0.scopedID] as Any } ?? NSNull(),
                "settings_open": settingsVisible, "settings_dirty": settingsDirty, "settings_rebuilds": settingsRebuildCount,
                "status_updates": statusUpdateCount, "unread_count": unreadCount,
                "status_image": (status?.button ?? headlessStatusButton)?.image.map { String(describing: ObjectIdentifier($0)) } ?? "",
                "button_tooltip": (status?.button ?? headlessStatusButton)?.toolTip ?? "",
                "listeners": listeners.count, "directory_peers": directoryAllPeers.count,
                "collection_counts": [
                    "activity": activityAllItems.count, "available": available.count, "discovery": discovery.count,
                    "fleet": fleet.count, "hubs": hubs.count,
                    "settings.apps": settings?.apps.count ?? 0, "settings.hubs": settings?.hubs.count ?? 0,
                    "settings.channels": settings?.channels?.count ?? 0
                ],
                "settings_launch_at_login": settings?.launch_at_login ?? false,
                "channel_inventory_status": settingsChannels.inventoryStatus.mapValues(\.rawValue),
                "directory_coverage": directoryQueryState.coverage.map { coverage in
                    ["constraint": coverage.scope.constraint.rawValue, "hubs": coverage.scope.hubs,
                     "searched_hubs": coverage.scope.searched_hubs, "status": coverage.outcome.status.rawValue,
                     "hub_outcomes": coverage.hubs.map { ["hub": $0.hub, "status": $0.status.rawValue] }] as Any
                } ?? NSNull(),
                "onboarding_checked": hasCheckedFirstLaunchOnboarding,
                "hovered": MenuControl.activeHovered?.identifier?.rawValue ?? "",
                "panel_effect_states": effects.map { $0.state.rawValue },
                "panel_uses_window_background": effects.map { $0.material == .windowBackground },
                "panel_uses_normal_level": windows.map { $0.level == .normal }
            ]
            diagnostic("render-state " + String(data: try! JSONSerialization.data(withJSONObject: snapshot, options: [.sortedKeys]), encoding: .utf8)!)
            return true
        }
        if op == "test_text_metrics" {
            let strings = object["strings"] as? [String] ?? []
            let widths = [CGFloat(10.5), 11, 12, 13, 15].flatMap { size in
                [NSFont.Weight.regular, .medium, .semibold, .bold].flatMap { weight in
                    strings.map { text -> [String: Any] in
                        let font = NSFont.systemFont(ofSize: size, weight: weight)
                        let reference = NSTextField(labelWithString: text); reference.font = font
                        return ["text": text, "size": size, "expected": ceil(reference.fittingSize.width), "actual": measureTextWidth(text, font: font)]
                    }
                }
            }
            let dates = (object["timestamps"] as? [String] ?? []).map { timestamp -> [String: Any] in
                let reference = ISO8601DateFormatter()
                reference.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
                let date = reference.date(from: timestamp) ?? {
                    reference.formatOptions = [.withInternetDateTime]
                    return reference.date(from: timestamp)
                }()
                return ["timestamp": timestamp, "expected": date?.timeIntervalSince1970 as Any? ?? NSNull(), "actual": activityDate(timestamp)?.timeIntervalSince1970 as Any? ?? NSNull(), "relative": relativeTime(timestamp)]
            }
            diagnostic("text-metrics " + String(data: try! JSONSerialization.data(withJSONObject: ["widths": widths, "dates": dates], options: [.sortedKeys]), encoding: .utf8)!)
            return true
        }
        if op == "test_attachment_display", let items = object["attachments"] as? [[String: Any]],
           let json = try? JSONSerialization.data(withJSONObject: items),
           let attachments = try? JSONDecoder().decode([ChannelAttachment].self, from: json) {
            let ids = displayAttachments(attachments).compactMap(\.channel_id)
            diagnostic("attachment-display " + String(decoding: try! JSONEncoder().encode(ids), as: UTF8.self))
            return true
        }
        if op == "test_hover_exit" {
            if let control = MenuControl.activeHovered,
               let event = NSEvent.enterExitEvent(with: .mouseExited, location: .zero, modifierFlags: [], timestamp: 0,
                   windowNumber: control.window?.windowNumber ?? 0, context: nil, eventNumber: 0, trackingNumber: 0, userData: nil) {
                control.mouseExited(with: event)
            }
            return true
        }
        if op == "test_panel_resign_key" {
            (object["surface"] as? String == "directory" ? directoryPanel : settingsPanel)?.resignKey()
            return true
        }
        if op == "test_tile_scroll_views" {
            let style: NSScroller.Style = object["style"] as? String == "overlay" ? .overlay : .legacy
            // Save the override before any dirty or not-yet-open surface mounts.
            testScrollerStyleOverride = style
            func retile(_ scroll: NSScrollView) {
                scroll.tile()
                scroll.layoutSubtreeIfNeeded()
            }
            menuPopover.scroll.oracleCompanion = self
            retile(menuPopover.scroll)
            if object["surface"] as? String == "menu" { return true }
            if let root = workspaceView {
                for scroll in root.detailScrollViews { retile(scroll) }
            }
            if let scroll = directoryScrollView { retile(scroll) }
            layoutWorkspaceChrome(reconcileEmptyState: false)
            rebuildSettingsPanel(preservingEditor: true, scrollerStyle: style)
            renderingForInspection = true
            defer { renderingForInspection = false }
            rebuild(preservingEditor: true)
            return true
        }
        if op == "test_inspect" || op == "test_inspect_menu" || op == "test_inspect_mounted" {
            let appearance = requestedAppearance(object)
            // Observe after previously enqueued AppKit delegate work, just as
            // the next user event would. Do not flush deferred rendering here.
            DispatchQueue.main.async { [weak self] in
                self?.observe(in: appearance) { self?.inspectMenu() }
            }
            return true
        }
        if op == "test_inspect_placeholder", let id = object["id"] as? String,
           let field = settingsFieldControls[id], let original = field.placeholderAttributedString {
            defer { field.placeholderAttributedString = original }
            let attributes: [NSAttributedString.Key: Any] = object["faint"] as? Bool == true ? [.foregroundColor: NSColor.clear] : [:]
            field.placeholderAttributedString = NSAttributedString(string: String(repeating: original.string, count: 4), attributes: attributes)
            observe(in: requestedAppearance(object)) { inspectMenu() }
            return true
        }
        if op == "test_inspect_status", let id = object["id"] as? String,
           let root = mountedChannelsSettings, let picker: InventoryPicker = findView(in: root, id: id),
           let choice = object["choice"] as? String {
            let original = picker.selectedItem
            defer { picker.select(original) }
            picker.select(picker.itemArray.first { $0.identifier?.rawValue == choice })
            observe(in: requestedAppearance(object)) { inspectMenu() }
            return true
        }
        if op == "test_inspect_status", let id = object["id"] as? String,
           let root = mountedChannelsSettings, let label: NSTextField = findView(in: root, id: id) {
            let text = label.stringValue, color = label.textColor
            defer { label.stringValue = text; label.textColor = color }
            if let replacement = object["text"] as? String { label.stringValue = replacement }
            if object["green"] as? Bool == true { label.textColor = CitoPalette.successText }
            observe(in: requestedAppearance(object)) { inspectMenu() }
            return true
        }
        if op == "test_inspect_label_height",
           let root = object["surface"] as? String == "menu" ? menuPopover.rows : settingsPanel?.contentView,
           let id = object["id"] as? String, let height = object["height"] as? CGFloat,
           let label: NSTextField = findView(in: root, id: id) {
            // Explicit fault injection, not part of normal observation. Keep the
            // mounted instance and frame center; change only its line capacity.
            let original = label.frame
            defer { label.frame = original }
            label.frame = NSRect(x: original.minX, y: original.midY - height / 2,
                                 width: original.width, height: height)
            inspectMenu()
            return true
        }
        if op == "test_render_png", let surface = object["surface"] as? String, let path = object["path"] as? String {
            let appearance = requestedAppearance(object)
            observe(in: appearance) { renderPNG(surface: surface, path: path) }
            return true
        }
        if op == "test_render_social_card", let path = object["path"] as? String,
           let logo = object["logo"] as? String {
            renderSocialCard(path: path, logo: logo)
            return true
        }
        return false
    }
}
#else
typealias OracleScrollView = NSScrollView
#endif
