import AppKit
import Combine
import SwiftUI

/// A return caller belongs to the window opening, not to later activations.
struct DirectoryVisit<Caller> {
    private(set) var caller: Caller?

    mutating func open(reusing: Bool, returnTo: Caller?) {
        if !reusing { caller = returnTo }
    }

    func completeCopy(_ copied: Bool, closePicker: () -> Void) -> Bool {
        guard copied else { return false }
        if caller != nil { closePicker() }
        return true
    }

    mutating func close() { caller = nil }
}

@MainActor
private final class DirectoryPanel: NSPanel {
    var onEscape: (() -> Void)?

    override func sendEvent(_ event: NSEvent) {
        // A native field editor can consume Escape before SwiftUI sees
        // cancelOperation. Give marked-text composition and sheets priority.
        if event.type == .keyDown, event.keyCode == 53, attachedSheet == nil,
           event.modifierFlags.intersection([.shift, .option, .command, .control]).isEmpty,
           (firstResponder as? NSTextInputClient)?.hasMarkedText() != true, let onEscape {
            if !event.isARepeat { onEscape() }
        } else { super.sendEvent(event) }
    }

    override func cancelOperation(_ sender: Any?) {
        if attachedSheet == nil, (firstResponder as? NSTextInputClient)?.hasMarkedText() != true, let onEscape { onEscape() }
        else { super.cancelOperation(sender) }
    }
}

@MainActor
private final class MenuPopoverHost: NSHostingController<MenuPopoverView> {
    var onLayout: (() -> Void)?

    override func viewDidLayout() {
        super.viewDidLayout()
        onLayout?()
    }
}

@MainActor
final class AppShell: NSObject, NSApplicationDelegate, NSWindowDelegate, NSPopoverDelegate, NSMenuItemValidation {
    let store: AppStore
    private lazy var status = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
    private var appliedStatus: StatusItemPresentation?
    private let popover = NSPopover()
    private var popoverHost: NSHostingController<MenuPopoverView>?
    private weak var popoverAnchor: NSView?
    private var mouseOpenedPopover = false
    private var menuSubscriptionOpen = false
    private var windows: [ConfirmationRequest.Surface: NSWindow] = [:]
    private var approvalTimer: Timer?
    private var hotKey: GlobalHotKey.Registration?
    private var lastShortcut: GlobalHotKey.Preference?
    private var directoryVisit = DirectoryVisit<NSRunningApplication>()
    private var subscriptions = Set<AnyCancellable>()
    private var activeSheet: ActiveSheet?
    private enum ActiveSheet { case confirmation, update(NSWindow), guide(NSWindow), notice, dismissing }
    private var reopenPending: DispatchTime?
    private var activationRequest = UUID()
    private var activateAfterPopover: (() -> Void)?
    private var terminating = false
    private var exitingFromEOF = false

    init(store: AppStore) {
        self.store = store
        super.init()
        store.onReopen = { [weak self] deadline in self?.reopen(before: deadline) }
        store.onQuitCancelled = { [weak self] in
            guard let self, terminating, !exitingFromEOF else { return }
            NSApp.reply(toApplicationShouldTerminate: false)
            terminating = false
            updateApprovalTimer()
            presentNextConfirmation()
        }
        store.onExit = { [weak self] nativeQuit in
            guard let self else { exit(EXIT_SUCCESS) }
            terminating = true
            exitingFromEOF = true
            updateApprovalTimer()
            if nativeQuit { NSApp.reply(toApplicationShouldTerminate: true) }
            else { NSApp.terminate(nil) }
        }
        store.onReviewApproval = { [weak self] in self?.openInbox() }
        store.captureEditors = { [weak self] in self?.captureEditors() == true }
        store.onShowSettings = { [weak self] in self?.openSettings() }
        store.onFirstRunSettings = { [weak self] in self?.show(.settings, settingsTab: .apps) }
        store.workspace.showSettings = store.onShowSettings
        for surface in [store.workspace, store.inbox] {
            surface.copyText = { copyToPasteboard($0) }
            surface.clipboardRevision = { NSPasteboard.general.changeCount }
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        store.loadLocalPreferences(.standard)
        installMainMenu()
        status.button?.target = self
        status.button?.action = #selector(toggleStatusPopover)
        hotKey = .init { [weak self] in MainActor.assumeIsolated { self?.openQuickSearch() } }
        store.settings.bindShortcut = { [weak self] in self?.bindGlobalShortcut($0) == true }
        store.$shortcut.sink { [weak self] preference in
            DispatchQueue.main.async {
                guard let self, let preference, !self.store.settings.shortcutChanging, self.lastShortcut != preference else { return }
                self.lastShortcut = preference
                if !self.bindGlobalShortcut(preference.binding) { self.store.settings.shortcutRegistrationFailed() }
            }
        }.store(in: &subscriptions)
        store.$confirmation.sink { [weak self] _ in
            // @Published sends before the new value is readable.
            DispatchQueue.main.async { self?.presentNextConfirmation() }
        }.store(in: &subscriptions)
        store.$alert.sink { [weak self] _ in
            DispatchQueue.main.async { self?.presentNextConfirmation() }
        }.store(in: &subscriptions)
        NotificationCenter.default.publisher(for: NSWindow.didChangeOcclusionStateNotification).sink { [weak self] note in
            guard let self, let window = note.object as? NSWindow, window === popoverHost?.view.window else { return }
            updateApprovalTimer()
        }.store(in: &subscriptions)
        NotificationCenter.default.publisher(for: NSWindow.didEndSheetNotification).sink { [weak self] note in
            guard let self, let parent = note.object as? NSWindow, windows.values.contains(where: { $0 === parent }) else { return }
            DispatchQueue.main.async { self.presentNextConfirmation() }
        }.store(in: &subscriptions)
        store.$approvals.sink { [weak self] _ in
            DispatchQueue.main.async { self?.updateApprovalTimer() }
        }.store(in: &subscriptions)
        store.$statusItemPresentation.sink { [weak self] presentation in
            guard let self else { return }
            CitoStatusIcon.apply(presentation, to: status.button, dockTile: NSApp.dockTile, previous: appliedStatus)
            appliedStatus = presentation
        }.store(in: &subscriptions)
        store.start()
    }

    private func bindGlobalShortcut(_ binding: GlobalHotKey.Binding?) -> Bool {
        guard hotKey?.bind(binding) == true else { return false }
        store.menu.setRegisteredGlobalShortcut(binding)
        return true
    }

    private func installMainMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem()
        let appMenu = NSMenu(title: "Cito")
        appMenu.addItem(withTitle: "About Cito", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)), keyEquivalent: "").target = NSApp
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Settings…", action: #selector(openSettingsShortcut), keyEquivalent: ",").target = self
        appMenu.addItem(withTitle: "Directory…", action: #selector(openDirectoryShortcut), keyEquivalent: "k").target = self
        appMenu.addItem(withTitle: "Inbox", action: #selector(openInboxShortcut), keyEquivalent: "2").target = self
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Hide Cito", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h").target = NSApp
        appMenu.addItem(withTitle: "Show All", action: #selector(NSApplication.unhideAllApplications(_:)), keyEquivalent: "").target = NSApp
        appMenu.addItem(.separator())
        appMenu.addItem(withTitle: "Quit Cito", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q").target = NSApp
        appItem.submenu = appMenu
        main.addItem(appItem)

        let edit = NSMenu(title: "Edit")
        for (title, action, key) in [("Undo", "undo:", "z"), ("Redo", "redo:", "z"), ("Cut", "cut:", "x"),
                                     ("Copy", "copy:", "c"), ("Paste", "paste:", "v"), ("Select All", "selectAll:", "a")] {
            let item = edit.addItem(withTitle: title, action: NSSelectorFromString(action), keyEquivalent: key)
            if title == "Redo" { item.keyEquivalentModifierMask = [.command, .shift] }
        }
        let editItem = NSMenuItem(); editItem.submenu = edit; main.addItem(editItem)
        let window = NSMenu(title: "Window")
        window.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        window.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        window.addItem(.separator())
        window.addItem(withTitle: "Last Sent Message…", action: #selector(showLastSent), keyEquivalent: "").target = self
        let windowItem = NSMenuItem(); windowItem.submenu = window; main.addItem(windowItem)
        let help = NSMenu(title: "Help")
        let guide = help.addItem(withTitle: HowCitoWorksView.menuTitle, action: #selector(openHowCitoWorks), keyEquivalent: "?")
        guide.target = self
        guide.keyEquivalentModifierMask = .command
        let helpItem = NSMenuItem(); helpItem.submenu = help; main.addItem(helpItem)
        NSApp.mainMenu = main
        NSApp.windowsMenu = window
        NSApp.helpMenu = help
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(showLastSent) { return lastSentWorkspace.lastSent != nil }
        if menuItem.action == #selector(openInboxShortcut) {
            menuItem.title = settingsIsKey ? "Channels" : "Inbox"
        }
        return true
    }

    private func installPopover() {
        let host = MenuPopoverHost(rootView: MenuPopoverView(store: store.menu,
            openDirectory: { [weak self] device in self?.openDirectory(device: device) }, openInbox: { [weak self] in self?.openInbox() },
            openSettings: { [weak self] in self?.openSettings() }, quit: { NSApp.terminate(nil) },
            openHowCitoWorks: { [weak self] in self?.openHowCitoWorks() }))
        host.sizingOptions = []
        host.onLayout = { [weak self] in
            guard let self, popover.isShown else { return }
            sizePopover()
        }
        popoverHost = host
        popover.contentViewController = host
        popover.delegate = self
        popover.behavior = .transient
        // AppKit and SwiftUI must resize together, not animate to separate heights.
        popover.animates = false
    }

    @objc private func toggleStatusPopover() {
        guard !terminating, let button = status.button else { return }
        togglePopover(relativeTo: button)
    }

    func togglePopover(relativeTo anchor: NSView) {
        guard !terminating else { return }
        if popover.isShown { popover.close(); return }
        store.noteExplicitNavigation()
        if popoverHost == nil { installPopover() }
        mouseOpenedPopover = NSApp.currentEvent?.type == .leftMouseUp || NSApp.currentEvent?.type == .leftMouseDown
        if !menuSubscriptionOpen { store.menu.open(); menuSubscriptionOpen = true }
        popoverAnchor = anchor
        popoverHost?.view.layoutSubtreeIfNeeded()
        sizePopover()
        popover.show(relativeTo: anchor.bounds, of: anchor, preferredEdge: .minY)
    }

    private func sizePopover() {
        guard let host = popoverHost else { return }
        let availableHeight = popoverAnchor?.window?.screen?.visibleFrame.height ?? activeScreen()?.visibleFrame.height ?? 480
        let size = Self.popoverContentSize(host, visibleHeight: availableHeight)
        if popover.contentSize != size { popover.contentSize = size }
    }

    static func popoverContentSize(_ host: NSHostingController<MenuPopoverView>, visibleHeight: CGFloat) -> NSSize {
        CitoContentSizing.fittedSize(of: host, width: MenuPopoverView.width, maxHeight: max(1, visibleHeight - 28))
    }

    func popoverDidShow(_ notification: Notification) {
        if mouseOpenedPopover { popoverHost?.view.window?.makeFirstResponder(nil) }
        updateApprovalTimer()
    }

    func popoverDidClose(_ notification: Notification) {
        popoverAnchor = nil
        if menuSubscriptionOpen { store.menu.close(); menuSubscriptionOpen = false }
        let activate = activateAfterPopover
        activateAfterPopover = nil
        activate?()
        updateApprovalTimer()
    }

    @objc private func openDirectoryShortcut() { openDirectory() }
    private var settingsIsKey: Bool { windows[.settings]?.isKeyWindow == true }

    @objc private func openInboxShortcut() {
        guard !terminating else { return }
        if settingsIsKey { store.settings.open(tab: .channels) }
        else { openInbox() }
    }
    @objc private func openSettingsShortcut() { openSettings() }

    private func openQuickSearch() {
        let front = NSWorkspace.shared.frontmostApplication
        let returnTo = front?.processIdentifier == ProcessInfo.processInfo.processIdentifier ? nil : front
        openDirectory(returnTo: returnTo)
    }

    private func openDirectory(device: MenuStore.DirectoryDevice? = nil, returnTo: NSRunningApplication? = nil) {
        guard !terminating else { return }
        let existing = windows[.directory]
        directoryVisit.open(reusing: existing?.isVisible == true || existing?.isMiniaturized == true, returnTo: returnTo)
        if let device { store.workspace.openDeviceDirectory(device) }
        show(.directory)
        store.workspace.focusSearch()
    }

    private func openInbox() { show(.inbox) }
    private func openSettings() { show(.settings) }

    private func copyAndRestore(_ peer: RemotePeer) -> Bool {
        directoryVisit.completeCopy(store.workspace.copyAddress(peer)) { closeDirectory(restoringCaller: true) }
    }

    private func closeDirectory(restoringCaller: Bool) {
        guard let window = windows[.directory], windowShouldClose(window) else { return }
        let previous = directoryVisit.caller
        window.performClose(nil)
        if restoringCaller, previous?.isTerminated == false { previous?.activate(options: [.activateIgnoringOtherApps]) }
    }

    func show(_ surface: ConfirmationRequest.Surface, settingsTab: SettingsStore.Tab? = nil, before deadline: DispatchTime? = nil) {
        guard canPresent(before: deadline) else { return }
        let window = window(for: surface)
        guard canPresent(before: deadline) else { return }
        store.noteExplicitNavigation()
        if !window.isVisible, !window.isMiniaturized, let screen = activeScreen() {
            window.setFrame(upperThirdWindowFrame(size: window.frame.size, visibleFrame: screen.visibleFrame), display: false)
        }
        switch surface {
        case .directory: store.workspace.open(mode: .directory)
        case .inbox: store.inbox.open(mode: .activity)
        case .settings: store.settings.open(tab: settingsTab)
        }
        activateSurface(window, before: deadline)
        updateApprovalTimer()
    }

    private func canPresent(before deadline: DispatchTime?) -> Bool {
        !terminating && (deadline.map { DispatchTime.now() < $0 } ?? true)
    }

    private func activateSurface(_ window: NSWindow, before deadline: DispatchTime? = nil) {
        guard canPresent(before: deadline) else { return }
        let request = UUID()
        activationRequest = request
        NSApp.setActivationPolicy(.regular)
        if window.isMiniaturized { window.deminiaturize(nil) }
        // Give AppKit a regular window before dismissing the transient popover.
        window.orderFrontRegardless()
        let deferActivation = { [weak self, weak window] in
            DispatchQueue.main.async {
                // Only the latest, still-visible surface may take focus back.
                guard let self, let window, self.activationRequest == request, self.canPresent(before: deadline),
                      window.isVisible, !window.isMiniaturized, !NSApp.isHidden else { return }
                let target = window.attachedSheet ?? window
                if !NSApp.isActive || NSApp.keyWindow !== target || !target.isKeyWindow {
                    Self.makeSurfaceKey(window)
                }
            }
        }
        if popover.isShown || activateAfterPopover != nil {
            // Transient dismissal can restore AppKit focus after the opening turn.
            activateAfterPopover = deferActivation
            popover.close()
        } else { deferActivation() }
        if canPresent(before: deadline) { Self.makeSurfaceKey(window) }
    }

    private static func makeSurfaceKey(_ window: NSWindow) {
        NSApp.activate(ignoringOtherApps: true)
        window.orderFront(nil)
        // A floating panel can remain above a normal window without retaining
        // keyboard ownership. Set the main window explicitly before handing off
        // key focus, including after AppKit restores the parent of a closing sheet.
        if window.canBecomeMain { window.makeMain() }
        (window.attachedSheet ?? window).makeKey()
    }

    private func activeScreen() -> NSScreen? {
        if let screen = NSScreen.screens.first(where: { $0.frame.contains(NSEvent.mouseLocation) }) { return screen }
        if let screen = NSApp.keyWindow?.screen { return screen }
        return NSScreen.main
    }

    func window(for surface: ConfirmationRequest.Surface) -> NSWindow {
        if let window = windows[surface] { return window }
        let window: NSWindow
        switch surface {
        case .directory:
            let size = NSSize(width: 760, height: 510)
            let panel = DirectoryPanel(contentRect: .init(origin: .zero, size: size),
                                       styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: true)
            panel.level = .floating
            panel.hidesOnDeactivate = false
            panel.title = "Directory"
            let host = NSHostingController(rootView: QuickSearchView(store: store.workspace,
                copyAddress: { [weak self] in self?.copyAndRestore($0) ?? false },
                close: { [weak self] in self?.closeDirectory(restoringCaller: true) },
                installEscape: { [weak panel] in panel?.onEscape = $0 }))
            host.sizingOptions = []
            panel.contentViewController = host
            panel.setContentSize(size)
            panel.collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary]
            window = panel
        case .inbox:
            window = makeWindow(title: "Inbox", width: 840, height: 590,
                                root: InboxView(store: store.inbox, app: store))
        case .settings:
            window = makeWindow(title: "Cito Settings", width: 800, height: 600,
                                root: SettingsAndUpdateView(store: store.settings, app: store,
                                    openUpdates: { [weak self] in self?.openUpdateSheet() },
                                    openHowCitoWorks: { [weak self] in self?.openHowCitoWorks() })
                                    .environment(\.settingsScrollStore, store.settings))
        }
        // The window backing is opaque in both appearances, also under Reduce Transparency.
        window.backgroundColor = CitoPalette.canvas
        window.delegate = self
        window.isReleasedWhenClosed = false
        window.contentMinSize = .init(width: 320, height: 240)
        windows[surface] = window
        return window
    }

    private func makeWindow<Root: View>(title: String, width: CGFloat, height: CGFloat, root: Root) -> NSWindow {
        let window = NSWindow(contentRect: .init(x: 0, y: 0, width: width, height: height),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable], backing: .buffered, defer: true)
        window.title = title
        let host = NSHostingController(rootView: root)
        // AppKit owns window sizing, including before SwiftUI's first layout.
        host.sizingOptions = []
        window.contentViewController = host
        window.setContentSize(.init(width: width, height: height))
        window.collectionBehavior = [.moveToActiveSpace]
        return window
    }

    func windowDidBecomeKey(_ notification: Notification) {
        guard !terminating, let window = notification.object as? NSWindow else { return }
        if window === windows[.directory] { store.workspace.open(mode: .directory) }
        else if window === windows[.inbox] { store.inbox.open(mode: .activity) }
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        sender.attachedSheet == nil
    }

    func windowWillClose(_ notification: Notification) {
        guard let window = notification.object as? NSWindow else { return }
        if window === windows[.settings] { store.settings.close() }
        if window === windows[.directory] {
            directoryVisit.close()
            store.workspace.close()
        }
        if window === windows[.inbox] { store.inbox.close() }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if !terminating, !windows.values.contains(where: { $0.isVisible || $0.isMiniaturized }) {
                NSApp.setActivationPolicy(.accessory)
            }
            updateApprovalTimer()
        }
    }

    func windowDidChangeOcclusionState(_ notification: Notification) { updateApprovalTimer() }

    static func needsApprovalTimer(visible: Bool, approvals: ApprovalProjection, now: Date) -> Bool {
        visible && approvals.offers.contains { $0.settlement.expiresAt > now }
    }

    private func updateApprovalTimer() {
        if !terminating { store.refreshApprovals() }
        let instant = store.now()
        let expiry = terminating ? nil : store.approvals.offers.lazy.map(\.settlement.expiresAt).filter { $0 > instant }.min()
        let visible = windows.values.contains { !$0.isMiniaturized && $0.occlusionState.contains(.visible) } || popover.isShown
        let wake = expiry.map { visible ? min($0, instant + 1) : $0 }
        if let wake, let current = approvalTimer?.fireDate, visible ? current <= wake : current == wake { return }
        approvalTimer?.invalidate()
        approvalTimer = nil
        guard let wake else { return }
        // Visible clocks need ticks; background badges need only the next real expiry.
        let timer = Timer(fire: wake, interval: 0, repeats: false) { [weak self] timer in
            MainActor.assumeIsolated {
                guard let self, self.approvalTimer === timer else { return }
                self.approvalTimer = nil
                self.updateApprovalTimer()
            }
        }
        approvalTimer = timer
        RunLoop.main.add(timer, forMode: .common)
        RunLoop.main.add(timer, forMode: .eventTracking)
    }

    private func captureEditors() -> Bool {
        let visible = windows.values.filter(\.isVisible) + [popoverHost?.view.window].compactMap { $0 }
        guard !visible.contains(where: { ($0.firstResponder as? NSTextInputClient)?.hasMarkedText() == true }) else { return false }
        // Editors write through on change; end live native editing before freezing
        // the draft ledger, including field editors that defer their final write.
        for window in visible where window.firstResponder is NSTextInputClient {
            guard window.makeFirstResponder(nil) else { return false }
        }
        return true
    }

    private var canPresentSheet: Bool { !terminating && activeSheet == nil }

    private var frontSurface: NSWindow? {
        let ordered = [NSApp.keyWindow?.sheetParent ?? NSApp.keyWindow].compactMap { $0 } + NSApp.orderedWindows
        return ordered.first { window in
            window.isVisible && !window.isMiniaturized && windows.values.contains { $0 === window }
        }
    }

    private func sheetParent(fallback: ConfirmationRequest.Surface) -> NSWindow? {
        guard canPresentSheet else { return nil }
        if let parent = frontSurface {
            guard parent.attachedSheet == nil else { return nil }
            activateSurface(parent)
            return parent
        }
        return showSheetParent(fallback)
    }

    private func showSheetParent(_ surface: ConfirmationRequest.Surface) -> NSWindow? {
        let parent = window(for: surface)
        guard canPresentSheet, parent.attachedSheet == nil else { return nil }
        show(surface)
        return parent.isVisible && !parent.isMiniaturized && parent.attachedSheet == nil ? parent : nil
    }

    private func presentNextConfirmation() {
        guard canPresentSheet else { return }
        guard let request = store.confirmation else { presentNotice(); return }
        guard request.isCurrent() else { store.resolveConfirmation(request.id, accepted: false); return }
        guard let parent = showSheetParent(request.surface) else { return }
        let (alert, primary, cancel) = Self.makeConfirmationAlert(request)
        let responder = parent.firstResponder
        activeSheet = .confirmation
        let confirmationKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak alert, weak cancel] event in
            guard let alert, event.window === alert.window, event.keyCode == 53,
                  event.modifierFlags.intersection([.shift, .option, .command, .control]).isEmpty else { return event }
            cancel?.performClick(nil)
            return nil
        }
        alert.beginSheetModal(for: parent) { [weak self, weak parent, weak responder] result in
            MainActor.assumeIsolated {
                if let confirmationKeyMonitor { NSEvent.removeMonitor(confirmationKeyMonitor) }
                self?.finishSheetPresentation { shell in
                    guard !shell.terminating else { return }
                    if let parent, let responder, parent.isVisible, !parent.isMiniaturized, parent.attachedSheet == nil {
                        parent.makeFirstResponder(responder)
                    }
                    let canAccept = parent?.isVisible == true && parent?.isMiniaturized == false && parent?.attachedSheet == nil
                    let choice = Self.confirmationChoice(for: result, request: request, canAccept: canAccept)
                    shell.store.resolveConfirmation(request.id, choice: choice)
                }
            }
        }
        alert.window.defaultButtonCell = primary.cell as? NSButtonCell
        alert.window.initialFirstResponder = primary
        alert.window.makeFirstResponder(primary)
    }

    static func confirmationChoice(for response: NSApplication.ModalResponse, request: ConfirmationRequest,
                                   canAccept: Bool) -> ConfirmationRequest.Choice {
        guard canAccept else { return .cancel }
        let acceptResponse: NSApplication.ModalResponse = request.defaultAction == .accept ? .alertFirstButtonReturn : .alertSecondButtonReturn
        return switch response {
        case acceptResponse: .accept
        case .alertThirdButtonReturn where request.destructiveAlternative != nil: .alternative
        default: .cancel
        }
    }

    static func makeConfirmationAlert(_ request: ConfirmationRequest) -> (NSAlert, NSButton, NSButton) {
        let alert = NSAlert()
        alert.messageText = request.title
        attachDetail(request.detail, to: alert)
        alert.alertStyle = request.destructive ? .warning : .informational
        let acceptFirst = request.defaultAction == .accept
        let primary = alert.addButton(withTitle: acceptFirst ? request.acceptTitle : "Cancel")
        let secondary = alert.addButton(withTitle: acceptFirst ? "Cancel" : request.acceptTitle)
        let cancel = acceptFirst ? secondary : primary
        // The warning alert and explicit verb describe the consequence. The
        // system's red-on-red destructive button is illegible in light appearance.
        primary.keyEquivalent = "\r"
        secondary.keyEquivalent = acceptFirst ? "\u{1b}" : ""
        if let alternative = request.destructiveAlternative {
            let button = alert.addButton(withTitle: alternative.title)
            button.hasDestructiveAction = true
            button.keyEquivalent = ""
        }
        return (alert, primary, cancel)
    }

    private static func attachDetail(_ detail: String, to alert: NSAlert) {
        let font = NSFont.systemFont(ofSize: NSFont.systemFontSize)
        let size = (detail as NSString).boundingRect(with: NSSize(width: 370, height: CGFloat.greatestFiniteMagnitude),
                                                      options: .usesLineFragmentOrigin, attributes: [.font: font])
        if size.height > 200 {
            let scroll = NSTextView.scrollableTextView()
            scroll.frame = NSRect(x: 0, y: 0, width: 390, height: 200)
            if let text = scroll.documentView as? NSTextView {
                text.string = detail
                text.font = font
                text.isEditable = false
                text.setAccessibilityLabel("Confirmation scope")
            }
            alert.accessoryView = scroll
        } else { alert.informativeText = detail }
    }

    private func presentNotice() {
        guard let notice = store.alert, let parent = sheetParent(fallback: .settings) else { return }
        let alert = NSAlert()
        alert.messageText = notice.title
        Self.attachDetail(notice.detail, to: alert)
        alert.addButton(withTitle: "OK")
        activeSheet = .notice
        alert.beginSheetModal(for: parent) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.finishSheetPresentation { shell in
                    if shell.store.alert?.id == notice.id { shell.store.dismissAlert() }
                }
            }
        }
    }

    @objc func openHowCitoWorks() {
        guard store.confirmation == nil, let parent = sheetParent(fallback: .settings) else { return }
        store.noteExplicitNavigation()
        let sheet = makeHowCitoWorksSheet()
        activeSheet = .guide(sheet)
        parent.beginSheet(sheet) { [weak self] _ in
            MainActor.assumeIsolated { self?.finishSheetPresentation() }
        }
    }

    func makeHowCitoWorksSheet() -> NSWindow {
        let host = NSHostingController(rootView: HowCitoWorksView { [weak self] in
            if case .guide(let sheet) = self?.activeSheet { sheet.sheetParent?.endSheet(sheet) }
        })
        host.sizingOptions = []
        let sheet = NSWindow(contentViewController: host)
        // The read-only guide stays modal to its parent without vetoing native Quit.
        sheet.preventsApplicationTerminationWhenModal = false
        sheet.backgroundColor = CitoPalette.canvas
        sheet.setContentSize(CitoContentSizing.fittedSize(of: host, width: HowCitoWorksView.width, maxHeight: .infinity))
        return sheet
    }

    private func openUpdateSheet() {
        guard canPresentSheet, store.confirmation == nil, let parent = windows[.settings],
              parent.isVisible, !parent.isMiniaturized, parent.attachedSheet == nil else { return }
        let sheet = makeUpdateSheet()
        activeSheet = .update(sheet)
        let owner = store.settings.openDiagnosticSheet(.updates)
        parent.beginSheet(sheet) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.finishSheetPresentation { $0.store.settings.dismissDiagnosticSheet(owner) }
            }
        }
    }

    func makeUpdateSheet() -> NSWindow {
        let host = NSHostingController(rootView: UpdateSheetView(store: store.settings, app: store,
            close: { [weak self] in self?.closeUpdateSheet() }))
        host.sizingOptions = []
        let sheet = NSWindow(contentViewController: host)
        sheet.backgroundColor = CitoPalette.canvas
        let fitted = host.sizeThatFits(in: NSSize(width: UpdateSheetView.width, height: .greatestFiniteMagnitude))
        sheet.setContentSize(NSSize(width: UpdateSheetView.width, height: ceil(fitted.height)))
        return sheet
    }

    private func closeUpdateSheet() {
        if case .update(let sheet) = activeSheet { sheet.sheetParent?.endSheet(sheet) }
    }

    private func finishSheetPresentation(_ settle: @escaping (AppShell) -> Void = { _ in }) {
        activeSheet = .dismissing
        // AppKit restores the parent responder as part of closing a sheet.
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            settle(self)
            activeSheet = nil
            if let deadline = reopenPending {
                reopenPending = nil
                reopen(before: deadline)
            }
            presentNextConfirmation()
        }
    }

    private var lastSentWorkspace: WorkspaceStore {
        windows[.inbox]?.isKeyWindow == true ? store.inbox : store.workspace
    }

    @objc private func showLastSent() { if !terminating { lastSentWorkspace.reviewLastSent() } }

    private func reopen(before deadline: DispatchTime? = nil) {
        guard canPresent(before: deadline) else { return }
        if case .dismissing = activeSheet, let deadline {
            reopenPending = deadline
            return
        }
        let visible = frontSurface
        if let visible, visible !== windows[.settings] { activateSurface(visible, before: deadline) }
        else if let inbox = windows[.inbox], inbox.isMiniaturized { activateSurface(inbox, before: deadline) }
        else if let visible { activateSurface(visible, before: deadline) }
        else if let directory = windows[.directory], directory.isMiniaturized { activateSurface(directory, before: deadline) }
        else { show(.settings, before: deadline) }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        reopen()
        return false
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if exitingFromEOF { return .terminateNow }
        if !terminating {
            terminating = true
            reopenPending = nil
            activationRequest = UUID()
            activateAfterPopover = nil
            updateApprovalTimer()
            popover.close()
            store.quit()
        }
        return .terminateLater
    }
}
