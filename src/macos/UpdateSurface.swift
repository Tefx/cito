import AppKit

struct UpdateCandidate: Equatable {
    let version: String
    let homebrew: Bool
    let major: Bool

    init?(_ state: UpdateState?) {
        guard let state, let version = state.latest_version, !version.isEmpty else { return nil }
        switch (state.install_ownership, state.state) {
        case (.homebrewManaged, .homebrewAvailable): homebrew = true
        case (.standaloneManaged, .available), (.standaloneManaged, .confirmationRequired): homebrew = false
        default: return nil
        }
        self.version = version
        major = state.major_jump || state.state == .confirmationRequired
    }

    var versionLabel: String { "v\(version)" }
    var installsFromMenu: Bool { !homebrew && !major }
}

extension Companion {
    var pendingUpdateProgress: UpdateState.Progress? {
        if isPending("install_update") { return .installing }
        if isPending("check_for_updates") { return .checking }
        return nil
    }

    var updateBusy: Bool {
        pendingUpdateProgress != nil || [.checking, .installing, .verifying, .staged].contains(updateState?.progress)
    }

    var mountedUpdates: UpdateSurface? {
        settingsPanel?.contentView?.subviews.compactMap { $0 as? UpdateSurface }.first
    }

    func showUpdates(openSettings: Bool = false, confirmingDraftsFor candidate: UpdateCandidate? = nil) {
        if openSettings { ensureSettingsPanel() }
        guard let window = settingsPanel, let root = window.contentView, confirmationSheet == nil else { return }
        syncLiveDraftEditors()
        guard window.makeFirstResponder(nil) else { return }
        let wasRecording = recordingGlobalHotKey
        recordingGlobalHotKey = false
        let surface = mountedUpdates ?? UpdateSurface(companion: self)
        if surface.superview == nil {
            disarmSettingsConfirmations()
            root.addSubview(surface)
            rebuild(preservingEditor: true)
        }
        rebuildSettingsPanel(tabs: wasRecording ? [.apps] : [])
        // The menu made its draft decision before the field editor resigned.
        if let candidate { surface.requestInstall(candidate, hasDrafts: true) }
        // Present only after the prompt owns the draft: activation can close a tracking menu.
        if openSettings { openSettingsPanel() }
        surface.focusPrimary()
    }

    func closeUpdates(restoringFocus: Bool = true) {
        guard let surface = mountedUpdates else { return }
        // Back allows edits in Settings; only an explicit cancel or window dismissal
        // rejects the daemon's staged restart request.
        MenuControl.clearHoverWhere { $0.isDescendant(of: surface) }
        surface.removeFromSuperview()
        rebuild(preservingEditor: true)
        rebuildSettingsPanel(tabs: [])
        if restoringFocus, let root = settingsPanel?.contentView, let button: MenuControl = findView(in: root, id: "open_updates") {
            settingsPanel?.makeFirstResponder(button)
        }
    }

    func runMenuUpdate(_ candidate: UpdateCandidate) {
        guard UpdateCandidate(updateState) == candidate else { return }
        if !candidate.installsFromMenu { showUpdates(openSettings: true) }
        else if !updateBusy {
            if hasUnsavedDrafts { showUpdates(openSettings: true, confirmingDraftsFor: candidate) }
            else { installUpdate(version: candidate.version, confirmMajor: false, from: .menu) }
        }
    }
}

/// An in-window destination; the three tab documents stay mounted underneath it.
final class UpdateSurface: NSView {
    private enum Confirmation: Equatable {
        case major(UpdateCandidate)
        case drafts(UpdateCandidate)

        var candidate: UpdateCandidate {
            switch self { case .major(let candidate), .drafts(let candidate): candidate }
        }
    }

    private struct Presentation: Equatable {
        let update: UpdateState?
        let pending: UpdateState.Progress?
        let error: String?
        let confirmation: Confirmation?
        let restart: String?
        let retryInstall: Bool
    }

    private static let releases = URL(string: "https://github.com/Tefx/cito/releases")!
    private weak var companion: Companion?
    private var confirmation: Confirmation?
    var isConfirmingInstall: Bool { confirmation != nil }
    private var rendered: Presentation?
    private weak var primary: MenuControl?

    init(companion: Companion) {
        self.companion = companion
        super.init(frame: .zero)
        identifier = NSUserInterfaceItemIdentifier("settings_updates")
    }
    required init?(coder: NSCoder) { fatalError("init(coder:) is unavailable") }

    func focusPrimary() {
        if let primary { window?.makeFirstResponder(primary) }
    }

    func requestInstall(_ candidate: UpdateCandidate, hasDrafts: Bool) {
        guard let companion, !companion.updateBusy, !candidate.homebrew,
              UpdateCandidate(companion.updateState) == candidate else { return }
        companion.syncLiveDraftEditors()
        if candidate.major { confirmation = .major(candidate) }
        else if hasDrafts || companion.hasUnsavedDrafts { confirmation = .drafts(candidate) }
        else { companion.installUpdate(version: candidate.version, confirmMajor: false, from: .settings) }
        refresh()
        focusPrimary()
    }

    private func confirmInstall() {
        guard let companion, let confirmation, !companion.updateBusy,
              UpdateCandidate(companion.updateState) == confirmation.candidate else { return }
        let candidate = confirmation.candidate
        let hasDrafts = companion.hasUnsavedDrafts
        companion.syncLiveDraftEditors()
        if case .major = confirmation, hasDrafts {
            self.confirmation = .drafts(candidate)
        } else {
            self.confirmation = nil
            companion.installUpdate(version: candidate.version, confirmMajor: candidate.major, from: .settings)
        }
        refresh()
        focusPrimary()
    }

    @discardableResult
    func cancelConfirmation() -> Bool {
        guard let companion, confirmation != nil || companion.draftRestartRequest != nil else { return false }
        confirmation = nil
        if let request = companion.draftRestartRequest { companion.decideRestart(request, confirm: false) }
        refresh()
        focusPrimary()
        return true
    }

    private static func validatedReleaseURL(_ raw: String?) -> URL {
        guard let raw, let url = URL(string: raw),
              url.scheme == "https",
              url.host == Self.releases.host,
              url.path.hasPrefix(Self.releases.path + "/"),
              url.user == nil,
              url.password == nil else {
            return Self.releases
        }
        return url
    }

    func refresh() {
        guard let companion, !bounds.isEmpty else { return }
        let state = companion.updateState
        let candidate = UpdateCandidate(state)
        if let confirmation, confirmation.candidate != candidate || companion.updateBusy { self.confirmation = nil }
        let view = Presentation(update: state, pending: companion.pendingUpdateProgress,
                                error: companion.updateOperationError ?? state?.error, confirmation: confirmation,
                                restart: companion.draftRestartRequest, retryInstall: companion.updateInstallFailed)
        guard rendered != view else { return }
        rendered = view
        let priorFocus = (window?.firstResponder as? MenuControl).flatMap { $0.isDescendant(of: self) ? $0.identifier?.rawValue : nil }
        MenuControl.clearHoverWhere { $0.isDescendant(of: self) }
        subviews.forEach { $0.removeFromSuperview() }

        let inset = CitoMetrics.settingsInset
        let width = bounds.width - 2 * inset
        let top = bounds.height
        func label(_ title: String, _ id: String, down: CGFloat, height: CGFloat, size: CGFloat = 12,
                   weight: NSFont.Weight = .regular, color: NSColor = .labelColor) -> NSTextField {
            let label = textLabel(title, NSRect(x: inset, y: top - down - height, width: width, height: height), size: size, weight: weight, color: color)
            label.identifier = NSUserInterfaceItemIdentifier(id)
            label.autoresizingMask = [.width, .minYMargin]
            addSubview(label)
            return label
        }
        func button(_ title: String, _ id: String, action: @escaping () -> Void) -> MenuControl {
            let button = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 24))
            button.identifier = NSUserInterfaceItemIdentifier(id)
            button.autoresizingMask = [.minYMargin]
            button.pressed = action
            addSubview(button)
            return button
        }
        let installed = state.map { "Installed version: v\($0.current_version)" } ?? "Installed version unavailable"
        let back = button("Back to Settings", "close_updates") { [weak companion] in companion?.closeUpdates() }
        let title = label("Updates", "updates_title", down: 14, height: 24, size: 17, weight: .semibold)
        layoutBar(in: self, insetLeft: inset, insetRight: inset, y: top - 38, height: 24, flexible: title, trailing: [back])
        _ = label(installed, "updates_installed_version", down: 47, height: 16, color: CitoPalette.secondaryText)

        let release: URL = Self.validatedReleaseURL(state?.release_url)
        let checkForUpdates = { [weak self, weak companion] in
            guard let companion, !companion.updateBusy else { return }
            companion.checkForUpdates()
            self?.refresh()
        }
        let check = button("Check for Updates", "check_for_updates", action: checkForUpdates)
        let notes = button("Release Notes ↗", "update_release_notes") { [weak companion] in
            companion?.openExternalHTTPS(release.absoluteString)
        }
        notes.setAccessibilityRole(.link)
        notes.toolTip = release.absoluteString
        check.isEnabled = !companion.updateBusy && confirmation == nil && view.restart == nil
        layoutBar(in: self, insetLeft: inset, y: top - 101, height: 24, leading: [check, notes])

        let progress: UpdateState.Progress
        switch state?.progress {
        case .staged: progress = .staged
        case .verifying: progress = .verifying
        case .installing: progress = .installing
        default: progress = view.pending ?? (view.error != nil ? .failed : state?.progress ?? .idle)
        }
        let available = candidate.map { "Update available (\($0.versionLabel))" } ?? "No update has been checked yet."
        let status: String
        switch progress {
        case .checking: status = "Checking for updates…"
        case .installing: status = "Downloading and installing…"
        case .verifying: status = "Verifying update…"
        case .staged: status = view.restart == nil
            ? "Update staged. Cito is preparing to restart…"
            : "Update verified. Waiting for restart approval."
        case .failed: status = "Update failed"
        case .idle:
            switch state?.state {
            case .current: status = "Cito is up to date."
            case .unmanaged: status = "This installation is not managed by Cito."
            default: status = available
            }
        }
        _ = label(status, "update_status", down: 123, height: 18, weight: .semibold,
                  color: progress == .failed ? CitoPalette.dangerText : .labelColor)
        primary = check.isEnabled ? check : back
        let restart = view.restart
        var recovery: [MenuControl] = []
        if confirmation != nil || restart != nil {
            let message: String
            let action: String
            switch confirmation {
            case .major(let candidate):
                message = "\(candidate.versionLabel) is a major update and may include breaking changes. Review the release notes before continuing."
                action = "Continue with Major Update"
            case .drafts, nil:
                message = "You have unsaved drafts. Updating will restart Cito and may discard them."
                action = "Update & Restart Anyway"
            }
            let prompt = label(message, "update_confirmation", down: 150, height: 44)
            prompt.maximumNumberOfLines = 2
            prompt.lineBreakMode = .byWordWrapping
            let cancel = button(restart == nil ? "Cancel" : "Cancel Update", "cancel_update_confirmation") {}
            cancel.pressed = { [weak self, weak cancel] in
                guard let self, cancel?.superview === self, rendered == view else { return }
                cancelConfirmation()
            }
            let accept = button(action, "confirm_update") {}
            accept.pressed = { [weak self, weak accept] in
                guard let self, accept?.superview === self, rendered == view else { return }
                if let restart {
                    guard companion.draftRestartRequest == restart else { return }
                    companion.decideRestart(restart, confirm: true)
                } else { confirmInstall() }
            }
            accept.style = .prominent
            layoutBar(in: self, insetLeft: inset, y: top - 229, height: 24, leading: [cancel, accept])
            primary = cancel
        } else if progress == .failed {
            let error = view.error ?? "Cito could not complete the update operation."
            let detail = label(error, "update_error", down: 150, height: 55, color: CitoPalette.dangerText)
            detail.maximumNumberOfLines = 3
            detail.lineBreakMode = .byWordWrapping
            detail.cell?.truncatesLastVisibleLine = true
            detail.toolTip = error
            let retry: MenuControl
            if view.retryInstall, let candidate, !candidate.homebrew {
                retry = button("Retry Install", "retry_update") { [weak self] in
                    self?.requestInstall(candidate, hasDrafts: false)
                }
            } else {
                retry = button("Check Again", "retry_update", action: checkForUpdates)
            }
            retry.isEnabled = !companion.updateBusy
            recovery.append(retry)
            if state?.install_ownership != .homebrewManaged {
                let manualURL = Self.releases.appendingPathComponent("latest/download/Cito-macos-arm64.dmg")
                let manual = button("Download Manually", "download_update_manually") { [weak companion] in
                    companion?.openExternalHTTPS(manualURL.absoluteString)
                }
                manual.setAccessibilityRole(.link)
                manual.toolTip = manualURL.absoluteString
                recovery.append(manual)
            }
            primary = retry
        } else if let candidate, !candidate.homebrew, progress == .idle {
            let install = button(candidate.major ? "Review Major Update…" : "Update & Restart", "install_update") { [weak self, weak companion] in
                guard let companion else { return }
                self?.requestInstall(candidate, hasDrafts: companion.hasUnsavedDrafts)
            }
            install.style = .prominent
            layoutBar(in: self, insetLeft: inset, y: top - 181, height: 24, leading: [install])
            primary = install
        }
        if state?.install_ownership == .homebrewManaged {
            // Share the recovery row with Retry, leaving the Settings footer clear
            // even at the minimum 268 pt content height.
            let down: CGFloat = progress == .failed ? 208 : 155
            _ = label("Update Cito with Homebrew", "update_homebrew_title", down: down, height: 18, weight: .semibold)
            let command = "brew upgrade --cask tefx/tap/cito"
            let copy = button(command, "copy_update_homebrew_command") {}
            copy.reservedTitles = [(command, nil), ("✓ Copied", nil)]
            copy.pressed = { [weak companion, weak copy] in companion?.copyText(command, control: copy) }
            copy.label.font = .monospacedSystemFont(ofSize: 11, weight: .medium)
            copy.setAccessibilityLabel("Copy Homebrew upgrade command: \(command)")
            copy.toolTip = "Copy \(command)"
            recovery.append(copy)
            layoutBar(in: self, insetLeft: inset, y: top - down - 48, height: 24, leading: recovery)
        } else if !recovery.isEmpty {
            layoutBar(in: self, insetLeft: inset, y: top - 240, height: 24, leading: recovery)
        }
        window?.recalculateKeyViewLoop()
        if let priorFocus {
            if let same: MenuControl = companion.findView(in: self, id: priorFocus), same.canBecomeKeyView {
                window?.makeFirstResponder(same)
            } else { focusPrimary() }
        }
    }
}
