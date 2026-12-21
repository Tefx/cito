import AppKit

struct DiagnosticBannerStore {
    var settingsBanner: Companion.Diagnostic?
    var menuBanner: Companion.Diagnostic?
    var updateFailure: Companion.Diagnostic? {
        didSet { if oldValue != updateFailure || updateFailure == nil { dismissedMenuUpdateFailure = false } }
    }
    var dismissedMenuUpdateFailure = false
    fileprivate var directoryNotice: Companion.Diagnostic?
    private var controls: [Companion.Diagnostic] = []
    private static let controlLimit = 128

    mutating func removeControls(where matches: (Companion.Diagnostic) -> Bool) { controls.removeAll(where: matches) }

    fileprivate func lastControl(where matches: (Companion.Diagnostic) -> Bool) -> Companion.Diagnostic? {
        controls.last(where: matches)
    }

    fileprivate mutating func record(_ message: String?, owner: Companion.DiagnosticOwner, advisory: Bool) {
        if let target = owner.control {
            removeControls { $0.owner?.control == target && $0.advisory == advisory }
        }
        guard let message else { return }
        controls.append(.init(message, owner: owner, advisory: advisory))
        if controls.count > Self.controlLimit { controls.removeFirst() }
    }
}

extension Companion {
    var directoryActionNotice: Diagnostic? {
        get { banners.directoryNotice ?? controlBanner(for: .directory, represents: { _ in false }) }
        set { banners.directoryNotice = newValue }
    }

    var settingsBannerError: String? {
        get { visibleSettingsBanner?.message }
        set { banners.settingsBanner = newValue.map { Diagnostic($0, owner: bannerOwner(surface: .settings)) } }
    }
    var menuBannerError: String? {
        get { visibleMenuBanner?.message }
        set {
            if newValue == nil, let visible = visibleMenuBanner {
                if visible == menuUpdateFailure { banners.dismissedMenuUpdateFailure = true }
                else if visible.owner?.control != nil {
                    banners.removeControls { $0.owner == visible.owner && $0.advisory == visible.advisory }
                } else { banners.menuBanner = nil }
            } else {
                banners.menuBanner = newValue.map { Diagnostic($0, owner: bannerOwner(surface: .menu)) }
            }
        }
    }
    var updateOperationError: String? { banners.updateFailure?.message }
    var updateInstallOperationFailed: Bool {
        let operation = banners.updateFailure?.owner?.op
        return operation == "install_update" || operation == "confirm_staged_restart"
    }
    var updateInstallFailed: Bool {
        if banners.updateFailure?.owner != nil { return updateInstallOperationFailed }
        return [.installing, .verifying, .staged].contains(failedUpdateStage)
    }

    func dismissSettingsBanner() {
        if let visible = visibleSettingsBanner, visible.owner?.control != nil {
            banners.removeControls { $0.owner == visible.owner && $0.advisory == visible.advisory }
        } else { banners.settingsBanner = nil }
    }

    func controlBanner(for surface: ActionSurface, represents: (Diagnostic) -> Bool) -> Diagnostic? {
        let scope = bannerScope(surface)
        return banners.lastControl { diagnostic in
            guard let owner = diagnostic.owner, let target = owner.control else { return false }
            let eligible: Bool
            switch (scope, owner.scope) {
            case let (.settings(tab, hub), .settings(origin, _)):
                eligible = tab == (SettingsTab.affected(by: owner.op) ?? origin) && (hub.isEmpty || target.hub == hub)
            case let (.menu(hub), .menu(originHub)):
                eligible = hub == (target.hub.isEmpty ? originHub : target.hub)
            case (.menu, .settings):
                eligible = diagnostic.advisory && !settingsVisible && (target.hub.isEmpty || target.hub == scope.hub)
            case let (.directory(mode, hub, _), .directory(originMode, originHub, _)):
                eligible = mode == originMode && (hub == (target.hub.isEmpty ? originHub : target.hub) ||
                    (hub.isEmpty && originHub.isEmpty))
            default: eligible = false
            }
            return eligible && !represents(diagnostic)
        }
    }

    var visibleSettingsBanner: Diagnostic? {
        controlBanner(for: .settings, represents: settingsProjectionRepresents) ??
            banners.settingsBanner.flatMap { settingsProjectionRepresents($0) ? nil : $0 }
    }
    private var menuUpdateFailure: Diagnostic? {
        guard !banners.dismissedMenuUpdateFailure, mountedUpdates == nil, let failure = banners.updateFailure,
              case .menu = failure.owner?.scope else { return nil }
        return failure
    }

    var visibleMenuBanner: Diagnostic? {
        controlBanner(for: .menu, represents: { _ in false }) ?? banners.menuBanner ?? menuUpdateFailure
    }

    func bannerScope(_ surface: ActionSurface) -> BannerScope {
        switch surface {
        case .menu: return .menu(hub: effectiveTargetHub)
        case .settings: return .settings(activeSettingsTab, hub: activeSettingsTab == .channels ? effectiveChannelHub : "")
        case .directory: return .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration)
        }
    }

    func bannerOwner(surface: ActionSurface, op: String = "", hub: String = "", target: String = "",
                     requestID: String? = nil, inlineTarget: InlineTarget = .banner) -> DiagnosticOwner {
        .init(requestID: requestID, scope: bannerScope(surface), op: op, hub: hub, target: target, inlineTarget: inlineTarget)
    }

    func discardOutOfScopeBanners() {
        if let owner = banners.settingsBanner?.owner, owner.scope != bannerScope(.settings) { banners.settingsBanner = nil }
        if let owner = banners.menuBanner?.owner, owner.scope != bannerScope(.menu) { banners.menuBanner = nil }
    }

    var activeBannerSurface: ActionSurface {
        settingsVisible && settingsPanel?.isMiniaturized != true ? .settings : .menu
    }

    func actionSurface(for operation: String) -> ActionSurface {
        if SettingsTab.affected(by: operation) != nil ||
            ["open_settings", "setup_save_hub", "paste_hub_invite", "set_launch_at_login"].contains(operation) { return .settings }
        return .menu
    }

    func showStandaloneBanner(_ message: String, surface: ActionSurface, op: String, hub: String?, advisory: Bool = false) {
        let owner = bannerOwner(surface: surface, op: op, hub: hub ?? "")
        if op == "open_settings", case .settings(.channels, let scopedHub) = owner.scope, let hub, hub != scopedHub { return }
        updateActionBanner(message, owner: owner, advisory: advisory)
    }

    func updateActionBanner(_ message: String?, owner: DiagnosticOwner, advisory: Bool = false) {
        let origin = owner.scope.surface
        if owner.control != nil, owner.inlineTarget == .banner {
            recordControlDiagnostic(message, owner: owner, advisory: advisory)
            if origin == .directory { updateDirectoryWarnings() }
            return
        }
        guard owner.scope == bannerScope(origin) else { return }
        // Warnings from a committed action still have an owner. Preserve the
        // status-menu notification when Settings was not presented at settlement.
        let surface: ActionSurface = advisory && origin == .settings && !settingsVisible ? .menu : origin
        if surface != origin, !owner.hub.isEmpty, owner.hub != effectiveTargetHub { return }
        let notice = message.map { Diagnostic($0, owner: owner, advisory: advisory) }
        switch owner.inlineTarget {
        case .hostPort: hostPort.error = notice
        case .hubForm where !advisory: hubForm.error = notice
        case .directoryQuery: directoryQueryState.notice = notice; updateDirectoryWarnings()
        case .directoryAction: directoryActionNotice = notice; updateDirectoryWarnings()
        default:
            switch surface {
            case .settings: if notice != nil || banners.settingsBanner?.owner == owner { banners.settingsBanner = notice }
            case .menu: if notice != nil || banners.menuBanner?.owner == owner { banners.menuBanner = notice }
            case .directory:
                if notice != nil || directoryActionNotice?.owner == owner {
                    directoryActionNotice = notice; updateDirectoryWarnings()
                }
            }
        }
    }

    func recordControlDiagnostic(_ message: String?, owner: DiagnosticOwner, advisory: Bool = false) {
        banners.record(message, owner: owner, advisory: advisory)
    }

    func clearBannerForRetry(_ owner: DiagnosticOwner) {
        func matches(_ diagnostic: Diagnostic?) -> Bool {
            guard let prior = diagnostic?.owner else { return false }
            return prior.scope == owner.scope && prior.hub == owner.hub && prior.op == owner.op && prior.target == owner.target
        }
        if let target = owner.control {
            banners.removeControls { $0.owner?.control == target }
            if owner.scope.surface == .directory { updateDirectoryWarnings() }
        }
        if matches(banners.settingsBanner) { banners.settingsBanner = nil }
        if matches(banners.menuBanner) { banners.menuBanner = nil }
        if matches(directoryActionNotice) { clearDirectoryActionError() }
    }
}
