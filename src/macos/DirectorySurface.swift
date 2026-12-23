import AppKit

final class DirectoryCopyField: EntryField {
    override var acceptsFirstResponder: Bool { isEnabled && isSelectable && !isHiddenOrHasHiddenAncestor }
    override var canBecomeKeyView: Bool { acceptsFirstResponder }
}

private final class DirectoryShortcutsLabel: NSTextField {
    override func accessibilityValue() -> String? { toolTip ?? stringValue }
}

private final class DirectorySearchField: NSSearchField {
    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        drawEntryOutline()
    }

    var searchShortcut: (() -> Void)?

    func focusForSearch() {
        if window?.makeFirstResponder(self) == true { selectText(nil) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection([.command, .shift, .control, .option])
        // Fall back to the ANSI F position on input sources without a Latin F.
        if flags == [.command], event.charactersIgnoringModifiers?.lowercased() == "f" ||
            panelShortcutCharacter(event) == "k" || (panelShortcutCharacter(event) == nil && event.keyCode == 3) {
            searchShortcut?()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

private final class DirectoryTableView: NSTableView {
    var openClickedMessage: ((Int) -> Void)?
    var inspectClickedSession: ((Int) -> Void)?
    var menuForRow: ((SessionActionBuilder.Invocation, Int, Int) -> NSMenu?)?
    var reportKeyboardMenu: ((NSMenu) -> Bool)?

    override var menu: NSMenu? {
        get { menuForRow?(.keyboard, -1, selectedRow) }
        set { super.menu = newValue }
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        menuForRow?(.pointer, row(at: convert(event.locationInWindow, from: nil)), selectedRow)
    }

    override func mouseDown(with event: NSEvent) {
        let clicked = row(at: convert(event.locationInWindow, from: nil))
        super.mouseDown(with: event)
        guard clicked >= 0, clicked == selectedRow else { return }
        if event.clickCount == 1 { openClickedMessage?(clicked) }
        if event.clickCount == 2 { inspectClickedSession?(clicked) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let modifiers = event.modifierFlags.intersection([.command, .shift, .control, .option])
        if window?.firstResponder === self, modifiers == [.shift],
           event.charactersIgnoringModifiers?.unicodeScalars.first?.value == UInt32(NSF10FunctionKey), let menu {
            if reportKeyboardMenu?(menu) != true {
                scrollRowToVisible(selectedRow)
                let row = rect(ofRow: selectedRow)
                menu.popUp(positioning: nil, at: NSPoint(x: row.minX, y: row.maxY), in: self)
            }
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

extension Companion {
    func layoutWorkspaceChrome(reconcileEmptyState: Bool = true) {
        guard let root = workspaceView, let searchBar = directorySearchField?.superview, let facets = directoryFacetBar else { return }
        let width = root.bounds.width
        directorySearchField?.setEntryPlaceholder(directorySearchPlaceholder)
        searchBar.frame = NSRect(x: 0, y: root.bounds.height - 46, width: width, height: 46)
        searchBar.subviews.first(where: { $0 is SurfaceView })?.frame.size.width = width
        if let track = searchBar.subviews.first(where: { $0 is SegmentBar }), let field = directorySearchField {
            layoutBar(in: searchBar, insetLeft: 78, insetRight: 14, y: 9, height: 28, leading: [track], flexible: field)
        }
        let reading = showingCompactReader || showingCompactInspector
        let hub = facets.subviews.first { $0.identifier?.rawValue == "directory_hub_picker" } as? InventoryPicker
        let trailing: [NSView] = [hub as NSView?, directoryFacetControls["activity_list_actions"]].compactMap { $0 }
        let height: CGFloat = reading ? 0 : Self.facetRowHeight
        facets.isHidden = height == 0
        facets.frame = NSRect(x: 0, y: searchBar.frame.minY - height, width: width, height: height)
        layoutBar(in: facets, insetRight: 16, y: 5, height: 22, spacing: 4, trailing: trailing)
        if let warning = directoryWarningLabel?.superview { warning.frame.size.width = width }
        if let picker = facets.subviews.first(where: { $0.identifier?.rawValue == "directory_type_picker" }) as? InventoryPicker {
            let right = hub.flatMap { $0.isHidden ? nil : $0.frame.minX - 6 } ?? width - 16
            let available = right - picker.frame.minX
            picker.frame.size.width = min(250, max(0, available))
        }
        updateDirectoryShortcuts()
        updateDirectoryWarnings(reconcileEmptyState: reconcileEmptyState)
    }

    private func resizeWorkspace() {
        if let root = workspaceView {
            if root.compact, !root.reader.isHidden, root.reader.ownsFocus { root.reading = true }
            let focus = directoryPanel?.firstResponder as? NSView
            let field = (focus as? NSTextView)?.delegate as? NSTextField
            if root.compactDirectory, (field ?? focus)?.isDescendant(of: root.inspector) == true { root.inspecting = true }
            if !root.compactDirectory, focus === root.inspector.back { directoryPanel?.focusIfAvailable(directoryTableView) }
        }
        layoutWorkspaceChrome(reconcileEmptyState: false)
    }

    private func layoutWorkspaceContent(in scroll: NSScrollView, top: CGFloat) {
        guard let root = workspaceView else { return }
        let activity = activeDirectoryMode == .activity
        let reading = showingCompactReader, inspecting = showingCompactInspector
        let inboxSplit = activity && !root.compact && !activityFilteredItems.isEmpty && matchesActivityProjection
        let directorySplit = !activity && !root.compactDirectory && selectedDirectoryPeer != nil
        let split = inboxSplit || directorySplit
        let width = root.bounds.width
        let listWidth = split ? root.listWidth : width
        let detailX = split ? listWidth + 1 : 0
        let composerX = inboxSplit && composerRepliesToSelection ? detailX : 0
        let footer: CGFloat = 28
        layoutComposerDock(x: composerX, y: footer, width: width - composerX, cap: min(150, max(0, top - footer) * 0.44))
        let composerTop = root.composerScroll.isHidden ? footer : root.composerScroll.frame.maxY
        let contentTop = layoutInboxApprovals(in: root, top: top, bottom: composerTop)
        let listBottom = composerX > 0 ? footer : composerTop
        scroll.isHidden = reading || inspecting || workspaceListIsEmpty
        root.emptyState.isHidden = !showsWorkspaceEmptyState
        if !root.emptyState.isHidden { layoutDirectoryEmptyState(root.emptyState, in: root.bounds, bottom: listBottom, top: contentTop) }
        scroll.frame = NSRect(x: 0, y: listBottom, width: listWidth, height: max(0, contentTop - listBottom))
        let detailFrame = NSRect(x: detailX, y: composerTop, width: width - detailX, height: max(0, contentTop - composerTop))
        if !inspecting && !directorySplit, !root.inspector.isHidden {
            let focus = directoryPanel?.firstResponder as? NSView
            let field = (focus as? NSTextView)?.delegate as? NSTextField
            if (field ?? focus)?.isDescendant(of: root.inspector) == true {
                directoryPanel?.focusIfAvailable(scroll.isHidden ? directorySearchField : directoryTableView)
            }
        }
        root.inspector.isHidden = !(inspecting || directorySplit)
        root.inspector.back.isHidden = !inspecting
        updateDirectoryInspector()
        if !root.inspector.isHidden {
            root.inspector.frame = detailFrame
            root.inspector.layoutContent()
        }
        let readerWasHidden = root.reader.isHidden
        root.reader.isHidden = !(reading || inboxSplit)
        root.reader.back.isHidden = !reading
        root.reader.frame = detailFrame
        root.reader.layoutReader()
        root.readerDivider.isHidden = !split
        root.readerDivider.frame = NSRect(x: listWidth, y: listBottom, width: 1, height: max(0, contentTop - listBottom))
        if root.reader.isHidden { root.attemptedActivityBody = nil }
        else if readerWasHidden { loadVisibleActivityBody() }
    }

    func updateDirectoryWarnings(reconcileEmptyState: Bool = true) {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        guard let label = directoryWarningLabel, let warning = label.superview, let scroll = directoryScrollView,
              let retry = warning.subviews.first(where: { $0.identifier?.rawValue == "directory_query_retry" }) else { return }
        let queryNotice = currentDirectoryQueryNotice
        guard let actionLabel = warning.subviews.first(where: { $0.identifier?.rawValue == "directory_action_notice" }) as? NSTextField else { return }
        let network = networkCoverage
        let coverage = queryNotice == nil ? ((directoryQueryState.coverage != nil || !directoryWarnings.isEmpty) ? network.flatMap(networkTitle) : nil) :
            "Cannot refresh \(activeDirectoryMode == .activity ? "Activity" : "Directory"). Previous results are stale."
        retry.isHidden = queryNotice == nil
        if let retry = retry as? MenuControl, let request = directoryQueryState.owner?.requestID {
            retry.isEnabled = !directoryQueryState.attempt.isPending(request)
        }
        let action = directoryActionNotice.flatMap { notice -> Diagnostic? in
            guard let owner = notice.owner else { return notice }
            return owner.scope == .directory(activeDirectoryMode, hub: directoryHub, visit: directoryVisitGeneration) ? notice : nil
        }
        let top = directoryFacetBar?.frame.minY ?? 362
        let composer = workspaceView?.composerScroll
        let bottom = composer?.isHidden == false ? composer?.frame.maxY ?? 28 : 28
        var height: CGFloat = 0
        if let field = workspaceView?.addressFallback, !field.isHidden {
            field.frame = NSRect(x: 16, y: 4, width: max(0, warning.bounds.width - 32), height: 24)
            height += 32
        }
        for (field, text, tooltip, color, controls) in [
            (actionLabel, coverage == nil ? nil : action?.message, action?.message,
             action?.advisory == true ? CitoPalette.Status.warning : .danger, [] as [NSView]),
            (label, coverage ?? action?.message, coverage != nil ? queryNotice?.message ?? network?.detail : action?.message,
             (queryNotice != nil || (coverage == nil && action?.advisory == false)) ? CitoPalette.Status.danger : .warning, [retry])
        ] {
            field.isHidden = text == nil
            if let text {
                field.stringValue = text
                field.toolTip = tooltip
                field.textColor = color.textColor
            }
            let available = min(34, max(22, top - bottom - height - 8))
            let details = layoutWorkspaceDiagnostic(field, text: tooltip ?? text ?? "", in: warning,
                                                    y: height, height: available, trailing: controls)
            guard !field.isHidden else { continue }
            let buttons = (controls + [details].compactMap { $0 }).filter { !$0.isHidden }
            let row = max(buttons.isEmpty ? 20 : 22, field.frame.height) + 8
            let shift = (row - available) / 2
            field.frame.origin.y += shift
            for button in buttons { button.frame.origin.y += shift }
            height += row
        }
        warning.isHidden = height == 0
        warning.frame.origin.y = top - height
        warning.frame.size.height = height
        layoutWorkspaceContent(in: scroll, top: warning.frame.minY)
        updateDirectorySummary()
        if reconcileEmptyState {
            updateDirectoryEmptyState()
        }
    }

    // Keep the workspace usable even for diagnostics with many lines. The
    // inline label is a summary; the details sheet owns the entire text.
    @discardableResult
    func layoutWorkspaceDiagnostic(_ field: NSTextField, text: String, in container: NSView,
                                           y: CGFloat, height: CGFloat, trailing: [NSView]) -> MenuControl? {
        let id = (field.identifier?.rawValue ?? "diagnostic") + "_details"
        let existing = container.subviews.first { $0.identifier?.rawValue == id } as? MenuControl
        existing?.isHidden = true
        guard !field.isHidden else { return nil }
        layoutBar(in: container, insetLeft: 16, insetRight: 16, y: y, height: height, flexible: field, trailing: trailing)
        let font = field.font ?? .systemFont(ofSize: 11)
        guard field.measuredHeight(forWidth: field.frame.width) > height ||
              measureWrappedHeight(text, width: field.frame.width, font: font) > height else { return nil }
        let details = existing ?? MenuControl("Details…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
        if existing == nil {
            details.identifier = NSUserInterfaceItemIdentifier(id)
            container.addSubview(details)
        }
        details.isHidden = false
        details.pressed = { [weak self] in self?.showWorkspaceText(title: "Diagnostic Details", text: text) }
        layoutBar(in: container, insetLeft: 16, insetRight: 16, y: y, height: height, flexible: field, trailing: [details] + trailing)
        if field.measuredHeight(forWidth: field.frame.width) > height {
            let firstLine = field.stringValue.singleLineActivityText
            field.stringValue = measureWrappedHeight(firstLine, width: field.frame.width, font: font) <= height ? firstLine :
                "Open Details for the full diagnostic."
            layoutBar(in: container, insetLeft: 16, insetRight: 16, y: y, height: height, flexible: field, trailing: [details] + trailing)
        }
        return details
    }

    // MARK: - Surface 2: Network Directory & Activity Window

    private static let directoryWidth: CGFloat = 736
    private static let facetRowHeight: CGFloat = 32

    private var directorySearchPlaceholder: String {
        if workspaceView?.bounds.width ?? Self.directoryWidth < 520 {
            return activeDirectoryMode == .activity ? "Search messages…" : "Search Directory…"
        }
        return activeDirectoryMode == .activity ? "Search messages, people, or sessions…" : "Search by user, repo, title, host, or #id…"
    }

    func ensureDirectoryPanel(width: CGFloat = Companion.directoryWidth) {
        ensureEditMainMenu()
        if directoryPanel != nil { return }
        let window = makeKeyWindow(title: "Directory & Activity", width: width, height: 440, headerHeight: 46, appearance: testAppearance)
        window.delegate = self

        let root = WorkspaceView(frame: NSRect(x: 0, y: 0, width: width, height: 440))
        root.identifier = NSUserInterfaceItemIdentifier("directory_panel")

        let effect = NSVisualEffectView(frame: root.bounds)
        effect.material = .windowBackground
        effect.blendingMode = .behindWindow
        effect.state = .followsWindowActiveState
        root.addSubview(effect)

        window.onKey = { [weak self] key in self?.handleDirectoryKey(key) }
        window.handlesNativeShortcuts = headless

        // Top Search Bar
        let searchBar = NSView(frame: NSRect(x: 0, y: 394, width: width, height: 46))
        searchBar.identifier = NSUserInterfaceItemIdentifier("directory_search_bar")
        let searchField = DirectorySearchField(frame: NSRect(x: 256, y: 9, width: width - 270, height: 28))
        searchField.identifier = NSUserInterfaceItemIdentifier("directory_search")
        searchField.setAccessibilityLabel("Search directory and activity")
        searchField.focusRingType = .none
        searchField.font = .systemFont(ofSize: CitoMetrics.rowText)
        searchField.setEntryPlaceholder(directorySearchPlaceholder)
        searchField.delegate = self
        searchField.stringValue = directoryQuery
        searchField.searchShortcut = { [weak self] in self?.focusDirectorySearch() }
        searchBar.addSubview(searchField)
        directorySearchField = searchField

        searchBar.addSubview(roundedView(NSRect(x: 0, y: 0, width: width, height: 1), radius: 0, color: .labelColor.withAppearanceAlpha(0.08)))
        root.addSubview(searchBar)

        // Facet Bar
        let facetBar = NSView(frame: NSRect(x: 0, y: searchBar.frame.minY - Self.facetRowHeight,
                                           width: width, height: Self.facetRowHeight))
        facetBar.identifier = NSUserInterfaceItemIdentifier("directory_facet_bar")
        let facetFrame = NSRect(x: 16, y: 3, width: width - 32, height: 26)
        let scopePills = [(DirectoryScopeFilter.all, "All Nodes"), (.mine, "Mine")].map { value, title in
            directoryFacetPill(title, id: "dir_scope:\(value.rawValue)") { [weak self] in
                guard let self else { return }
                self.activeDirectoryScope = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let scopeTrack = SegmentBar.mount(in: facetBar, frame: facetFrame, id: "directory_scope_track",
                                                  segments: scopePills,
                                                  selected: directoryFacetControls["dir_scope:\(activeDirectoryScope.rawValue)"])
        let facetSeparator = separator(NSRect(x: scopeTrack.frame.maxX + 6, y: 9, width: 1, height: 14))
        facetSeparator.identifier = NSUserInterfaceItemIdentifier("directory_facet_separator")
        facetBar.addSubview(facetSeparator)

        let actPills = [(ActivityFilter.me, "For Me"), (.unread, "Unread"), (.all, "All Activity")].map { value, title in
            directoryFacetPill(title, id: "act_filter:\(value.rawValue)") { [weak self] in
                guard let self else { return }
                self.activeActivityFilter = value
                self.updateDirectoryFacetStyles()
                self.updateDirectoryEmptyState()
                self.queryDirectory()
            }
        }
        let activityTrack = SegmentBar.mount(in: facetBar, frame: facetFrame, id: "activity_filter_track",
                                                     segments: actPills,
                                                     selected: directoryFacetControls["act_filter:\(activeActivityFilter.rawValue)"])
        activityTrack.isHidden = true
        let hubPicker = InventoryPicker(frame: NSRect(x: width - 136, y: 4, width: 120, height: 24),
            id: "directory_hub_picker", label: "Directory Hub", choices: [], selected: directoryHub) { [weak self] in
            self?.setDirectoryHub($0)
        }
        facetBar.addSubview(hubPicker)
        let listActions = MenuControl("List Actions…", frame: NSRect(x: 0, y: 0, width: 0, height: 22))
        listActions.identifier = NSUserInterfaceItemIdentifier("activity_list_actions")
        listActions.isHidden = true
        listActions.pressed = { [weak listActions] in
            guard let listActions else { return }
            if let menu = listActions.menu { listActions.popUpActionMenu(menu) }
        }
        facetBar.addSubview(listActions)
        directoryFacetControls["activity_list_actions"] = listActions

        let facetDivider = roundedView(NSRect(x: 0, y: 0, width: width, height: 1), radius: 0, color: .separatorColor)
        facetDivider.autoresizingMask = [.width]
        facetBar.addSubview(facetDivider)
        directoryFacetBar = facetBar
        root.addSubview(facetBar)
        updateDirectoryModePills()
        rebuildDirectoryFacetBar()

        // Virtualized Result List
        let scroll = NSScrollView(frame: NSRect(x: 0, y: 28, width: width, height: 334))
        scroll.identifier = NSUserInterfaceItemIdentifier("directory_scroll")
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        let table = DirectoryTableView(frame: NSRect(origin: .zero, size: scroll.contentSize))
        table.autoresizingMask = [.width]
        table.columnAutoresizingStyle = .lastColumnOnlyAutoresizingStyle
        table.identifier = NSUserInterfaceItemIdentifier("directory_table")
        if #available(macOS 11.0, *) { table.style = .plain }
        table.rowHeight = 52
        table.intercellSpacing = .zero
        table.headerView = nil
        table.backgroundColor = .clear
        table.selectionHighlightStyle = .regular
        table.allowsEmptySelection = false
        let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("peer"))
        col.width = scroll.contentSize.width
        table.addTableColumn(col)
        table.delegate = self
        table.dataSource = self
        table.openClickedMessage = { [weak self] row in self?.openActivitySelection(row, editing: false) }
        table.inspectClickedSession = { [weak self] _ in self?.openDirectoryInspector() }
        table.menuForRow = { [weak self] invocation, clicked, selected in
            self?.directoryMenu(invocation, clickedRow: clicked, selectedRow: selected)
        }
        #if CITO_HEADLESS_ORACLE
        if headless {
            table.reportKeyboardMenu = { [weak self] menu in
                guard let self else { return false }
                let id = selectedActivity?.activityIdentity.controlID ?? selectedDirectoryPeer?.directoryControlID ?? ""
                diagnostic("directory-selection-menu \(id) \(menu.items.map(\.title).joined(separator: ", "))")
                return true
            }
        }
        #endif
        scroll.documentView = table
        directoryTableView = table
        directoryScrollView = scroll
        hubPicker.scrollReceiver = scroll
        root.addSubview(scroll)
        let warning = NSView(frame: NSRect(x: 0, y: 362, width: root.bounds.width, height: 0))
        warning.identifier = NSUserInterfaceItemIdentifier("directory_warning")
        warning.isHidden = true
        let warningLabel = textLabel("", .zero, size: 11, color: CitoPalette.secondaryText)
        warningLabel.identifier = NSUserInterfaceItemIdentifier("directory_warning_label")
        warningLabel.isHidden = true
        warningLabel.maximumNumberOfLines = 0
        warningLabel.lineBreakMode = .byWordWrapping
        warning.addSubview(warningLabel)
        directoryWarningLabel = warningLabel
        let actionLabel = textLabel("", .zero, size: 11, color: CitoPalette.dangerText)
        actionLabel.identifier = NSUserInterfaceItemIdentifier("directory_action_notice")
        actionLabel.maximumNumberOfLines = 0
        actionLabel.lineBreakMode = .byWordWrapping
        actionLabel.isHidden = true
        warning.addSubview(actionLabel)
        let retry = MenuControl("Retry", frame: NSRect(x: 0, y: 0, width: MenuControl.intrinsicWidth("Retry"), height: 22))
        retry.identifier = NSUserInterfaceItemIdentifier("directory_query_retry")
        retry.toolTip = "Retry the current search"
        retry.setAccessibilityLabel("Retry search")
        retry.isHidden = true
        retry.pressed = { [weak self] in
            guard let self, self.currentDirectoryQueryNotice != nil else { return }
            self.queryDirectory()
        }
        warning.addSubview(retry)
        let fallback = root.addressFallback
        fallback.identifier = .init("directory_copy_fallback")
        fallback.isEditable = false
        fallback.isSelectable = true
        fallback.cell?.usesSingleLineMode = true
        fallback.cell?.isScrollable = true
        fallback.isHidden = true
        fallback.delegate = self
        fallback.setAccessibilityLabel("Could not copy automatically. Select and copy this address manually.")
        warning.addSubview(fallback)
        root.addSubview(warning)

        // Bottom composer bar
        let composer = SurfaceView(frame: NSRect(x: 0, y: 28, width: width, height: 44), radius: 0,
            color: .windowBackgroundColor.withAppearanceAlpha(0.92))
        composer.isHidden = true
        let divider = roundedView(NSRect(x: 0, y: 43, width: width, height: 1), radius: 0, color: .separatorColor)
        divider.autoresizingMask = [.width, .minYMargin]
        divider.identifier = NSUserInterfaceItemIdentifier("composer_divider")
        composer.addSubview(divider)

        let targetPill = roundedView(NSRect(x:12,y:10,width:120,height:24),radius:6,color:.labelColor.withAppearanceAlpha(0.08),border:.labelColor.withAppearanceAlpha(0.14))
        targetPill.identifier = NSUserInterfaceItemIdentifier("composer_target")
        let targetLabel = textLabel("", .zero, size: CitoMetrics.sectionFont.pointSize, weight: .semibold)
        targetPill.addSubview(targetLabel); composerTargetLabel=targetLabel
        let destination = NSView()
        destination.identifier = NSUserInterfaceItemIdentifier("composer_destination")
        destination.addSubview(targetPill)
        composer.addSubview(destination)
        composerTargetPill = targetPill

        let inputField = DirectoryComposerField(frame: NSRect(x: 138, y: 10, width: 274, height: 24))
        inputField.identifier = NSUserInterfaceItemIdentifier("composer_input")
        inputField.setAccessibilityLabel("Message")
        inputField.isEditable = !draftEditFenceActive
        inputField.isSelectable = true
        inputField.isBezeled = true
        inputField.bezelStyle = .roundedBezel
        inputField.focusRingType = .none
        inputField.font = .systemFont(ofSize: CitoMetrics.rowText)
        inputField.setEntryPlaceholder("Write a message…")
        inputField.cell?.usesSingleLineMode = false
        inputField.cell?.wraps = true
        inputField.lineBreakMode = .byWordWrapping
        inputField.delegate = inputField
        inputField.onChange = { [weak self] in self?.controlTextDidChange($0) }
        inputField.onLayout = { [weak self] in
            guard let self else { return }
            if case .accepted = self.composerState.draft?.intent.publication { self.composerDraftEdited() }
            self.layoutComposer()
            self.updateDirectoryShortcuts()
            self.updateDirectoryWarnings()
        }
        inputField.onSubmit = { [weak self] in
            guard let self else { return }
            if activeDirectoryMode == .directory { handleDirectorySearchReturn(shift: false) }
            else { submitComposer() }
        }
        inputField.onCancel = { [weak self] in self?.handleDirectoryKey("escape") }
        composer.addSubview(inputField)
        composerInputField = inputField

        let sendBtn = MenuControl("Send ⏎", frame: NSRect(x: 410, y: 10, width: max(MenuControl.intrinsicWidth("Send ⏎"),MenuControl.intrinsicWidth("Sending…")), height: 24), radius: 6)
        sendBtn.reservedTitles = [("Send ⏎", nil), ("Sending…", nil), ("✓ Sent", nil)]
        sendBtn.identifier = NSUserInterfaceItemIdentifier("composer_send")
        sendBtn.style = .prominent
        sendBtn.pressed = { [weak self] in self?.submitComposer() }
        composer.addSubview(sendBtn); composerSendButton=sendBtn

        let cancelComposerBtn = root.cancelComposer
        cancelComposerBtn.identifier = NSUserInterfaceItemIdentifier("composer_cancel")
        cancelComposerBtn.pressed = { [weak self] in self?.requestComposerDiscard() }
        destination.addSubview(cancelComposerBtn)
        let compose = root.focusComposer
        compose.toolTip = "Focus message composer (Shift-Return)"
        compose.pressed = { [weak self] in self?.focusDirectoryComposer() }
        destination.addSubview(compose)

        let composerError = textLabel("", .zero, size: CitoMetrics.supportingText, color: CitoPalette.dangerText)
        composerError.identifier = NSUserInterfaceItemIdentifier("composer_error")
        composerError.maximumNumberOfLines = 0
        composerError.lineBreakMode = .byWordWrapping
        composer.addSubview(composerError)
        composerErrorLabel = composerError
        directoryComposerBar = composer
        root.composerScroll.documentView = composer
        root.composerScroll.isHidden = true
        root.addSubview(root.composerScroll)

        // Footer Shortcut Bar
        let footerBar = NSView(frame: NSRect(x: 0, y: 0, width: width, height: 28))
        footerBar.identifier = NSUserInterfaceItemIdentifier("directory_footer")
        footerBar.autoresizingMask = [.width]
        let footerDivider = roundedView(NSRect(x: 0, y: 27, width: width, height: 1), radius: 0, color: .separatorColor)
        footerDivider.autoresizingMask = [.width]
        footerBar.addSubview(footerDivider)
        let shortcuts = DirectoryShortcutsLabel(labelWithString: "")
        shortcuts.frame = NSRect(x: 16, y: 6, width: 0, height: 16)
        shortcuts.font = .systemFont(ofSize: 11)
        shortcuts.textColor = CitoPalette.secondaryText
        shortcuts.lineBreakMode = .byTruncatingTail
        shortcuts.maximumNumberOfLines = 1
        shortcuts.identifier = NSUserInterfaceItemIdentifier("directory_shortcuts")
        directoryShortcutsLabel = shortcuts
        footerBar.addSubview(shortcuts)
        let summary = textLabel("", NSRect(x: 0, y: 6, width: 0, height: 16), size: 11, color: CitoPalette.secondaryText)
        summary.alignment = .right
        summary.identifier = NSUserInterfaceItemIdentifier("directory_summary")
        footerBar.addSubview(summary)
        directorySummaryLabel = summary
        let historyHelp = MenuControl("History Help…", frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 6)
        historyHelp.identifier = NSUserInterfaceItemIdentifier("activity_history_help")
        historyHelp.isHidden = true
        historyHelp.pressed = { [weak self] in
            guard let self, let help = activityClearHistoryHelp else { return }
            showWorkspaceText(title: "Clear History", text: help)
        }
        footerBar.addSubview(historyHelp)
        for (id, title) in [("activity_first_page", "First"), ("activity_next_page", "Next")] {
            let button = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 0, height: 22), paddingX: 6)
            button.identifier = NSUserInterfaceItemIdentifier(id)
            button.setHelp("\(title) Activity page")
            button.isHidden = true
            button.pressed = { [weak self] in self?.navigateActivityPage(first: id == "activity_first_page") }
            footerBar.addSubview(button)
        }
        updateDirectoryShortcuts()
        root.addSubview(footerBar)

        root.readerDivider.isHidden = true
        root.reader.isHidden = true
        root.addSubview(root.emptyState)
        root.addSubview(root.readerDivider)
        root.addSubview(root.reader)
        root.reader.back.pressed = { [weak self] in self?.backToActivityList() }
        root.reader.onEscape = { [weak self] in self?.handleDirectoryKey("escape") }
        root.addSubview(root.approvals)
        root.addSubview(root.inspector)
        root.inspector.title.delegate = self
        root.inspector.back.pressed = { [weak self] in self?.backToDirectoryList() }
        root.inspect.identifier = .init("directory_inspect")
        root.inspect.toolTip = "Open Directory Inspector (⌘I)"
        root.inspect.setAccessibilityHelp("Open Directory Inspector. Shortcut: Command-I.")
        root.inspect.pressed = { [weak self] in self?.openDirectoryInspector() }
        footerBar.addSubview(root.inspect)
        root.onInspectShortcut = { [weak self] in self?.openDirectoryInspector() ?? false }
        root.managementObservation = NotificationCenter.default.addObserver(forName: Self.managementDidChange,
            object: self, queue: nil) { [weak self] _ in self?.updateDirectoryWarnings() }
        root.onWindowUpdate = { [weak self] in self?.updateDirectoryShortcuts() }
        window.contentView = root
        window.contentMinSize = NSSize(width: 480, height: 420)
        root.onResize = { [weak self] in self?.resizeWorkspace() }
        if let style = testScrollerStyleOverride, scroll.scrollerStyle != style {
            scroll.scrollerStyle = style
            scroll.tile()
        }
        if !headless { window.restorePlacement(named: "CitoDirectoryWindow") }
        window.layoutWindowButtons()
        directoryPanel = window
        layoutWorkspaceChrome()
        updateDirectoryFacetStyles()
    }

    private var hasDirectorySearch: Bool {
        let text = directorySearchField?.currentEditor()?.string ?? directorySearchField?.stringValue
        return text?.isEmpty == false || !directoryQuery.isEmpty
    }

    private func directoryFocusIs(_ field: NSTextField?) -> Bool {
        guard let field, let focus = directoryPanel?.firstResponder else { return false }
        return focus === field || focus === field.currentEditor()
    }

    private var focusedDirectoryButton: NSControl? {
        guard let control = directoryPanel?.firstResponder as? NSControl,
              control is MenuControl || control is NSButton,
              !control.isHiddenOrHasHiddenAncestor, !control.visibleRect.isEmpty else { return nil }
        return control
    }

    private enum WorkspaceEscape: String {
        case dismissAddress = "Dismiss Address", clearSearch = "Clear Search", closeDraft = "Close Draft"
        case cancelReply = "Cancel Reply", back = "Back to Inbox", backToDirectory = "Back to Directory", close = "Close"
    }

    private var workspaceEscape: WorkspaceEscape {
        let fallback = workspaceView?.addressFallback
        if directoryFocusIs(fallback) { return .dismissAddress }
        if directoryFocusIs(directorySearchField), hasDirectorySearch { return .clearSearch }
        if composerState.draft != nil { return composerReplySignalId == nil ? .closeDraft : .cancelReply }
        if showingCompactReader { return .back }
        if showingCompactInspector { return .backToDirectory }
        return hasDirectorySearch ? .clearSearch : .close
    }

    func updateDirectoryShortcuts() {
        guard let label = directoryShortcutsLabel else { return }
        let hasDraft = composerState.draft != nil
        let escape = "⎋ \(workspaceEscape.rawValue)"

        let enter: String?
        if activeDirectoryMode == .activity {
            if hasDraft {
                enter = composerSendButton?.isEnabled == true &&
                    (directoryFocusIs(composerInputField) || focusedDirectoryButton === composerSendButton) ?
                    (checkingComposerSendStatus ? "↵ Check Send Status" : "↵ Send") : nil
            } else if focusedDirectoryButton != nil || (directoryPanel?.firstResponder is NSTextView && !directoryFocusIs(directorySearchField)) {
                enter = nil
            } else {
                enter = matchesActivityProjection && selectedActivity != nil ? "↵ Read" : nil
            }
        } else {
            switch directoryResultsUsable ? selectedDirectoryResult : nil {
            case .peer(let peer):
                let copy = previousFrontmostApp == nil ? "↵ Copy" : "↵ Copy & Return"
                let message = canMessageDirectoryPeer(peer) ? "⇧↵ Message" : nil
                enter = [peer.directoryCopyAddress.isEmpty ? nil : copy, message].compactMap { $0 }.joined(separator: "   ")
            case .candidate(let candidate) where canListenToDirectoryCandidate(candidate):
                enter = "↵ Listen   ⇧↵ Listen & Message"
            default:
                enter = nil
            }
        }
        let gap = activeDirectoryMode == .directory ? "   " : "    "
        let text = [enter, escape].compactMap { $0 }.filter { !$0.isEmpty }.joined(separator: gap)
        layoutDirectoryFooter()
        let compact = enter ?? escape
        let font = label.font ?? .systemFont(ofSize: 11)
        let choices = [text, compact, activeDirectoryMode == .directory && selectedDirectoryPeer != nil ? "↵ Copy" : escape]
        let budget = min(272, label.frame.width)
        let visible = choices.first { ($0 as NSString).size(withAttributes: [.font: font]).width + 4 <= budget } ?? ""
        if label.stringValue != visible { label.stringValue = visible }
        label.frame.size.width = min(budget, ceil(label.requiredSingleLineWidth) + 4)
        if label.toolTip != text { label.toolTip = text }
    }

    private func layoutDirectoryFooter() {
        guard let shortcuts = directoryShortcutsLabel, let summary = directorySummaryLabel,
              let footer = shortcuts.superview,
              let historyHelp = footer.subviews.first(where: { $0.identifier?.rawValue == "activity_history_help" }) as? MenuControl else { return }
        let help = showingCompactReader ? nil : activityClearHistoryHelp
        let window = historyHelp.window
        let losingFocus = help == nil && window?.firstResponder === historyHelp
        if let help, historyHelp.toolTip != help { historyHelp.setHelp(help) }
        historyHelp.isHidden = help == nil
        let paging = activeDirectoryMode == .activity && matchesActivityProjection && !showingCompactReader
        let pageControls = [("activity_first_page", paging && (activityProjection.activityOffset ?? 0) > 0),
                            ("activity_next_page", paging && activityProjection.activityNextOffset != nil)].compactMap { id, visible -> MenuControl? in
            guard let button = footer.subviews.first(where: { $0.identifier?.rawValue == id }) as? MenuControl else { return nil }
            if !visible && window?.firstResponder === button { window?.focusIfAvailable(directoryTableView) }
            button.isHidden = !visible
            button.isEnabled = visible && canNavigateActivityPages
            return visible ? button : nil
        }
        let inspect = workspaceView?.inspect
        inspect?.isHidden = activeDirectoryMode != .directory || selectedDirectoryPeer == nil || showingCompactInspector
        inspect?.isEnabled = selectedDirectoryPeer != nil
        summary.frame.size.width = ceil(summary.requiredSingleLineWidth) + 4
        layoutBar(in: footer, insetLeft: 16, insetRight: 16, y: 6, height: 16,
                  flexible: shortcuts, trailing: [summary] + pageControls + [historyHelp] + [inspect].compactMap { $0 })
        if losingFocus, window?.focusIfAvailable(directoryFacetControls["activity_list_actions"]) != true {
            window?.focusIfAvailable(directorySearchField)
        }
    }

    private func directoryFacetPill(_ title: String, id: String, action: @escaping () -> Void) -> MenuControl {
        let font = NSFont.systemFont(ofSize: CitoMetrics.supportingBodyText, weight: .medium)
        let width = MenuControl.intrinsicWidth(title, font: font, paddingX: CitoMetrics.relatedGap)
        let segment = MenuControl(title, frame: NSRect(x: 0, y: 0, width: width, height: 26), radius: 7, paddingX: 8)
        segment.identifier = NSUserInterfaceItemIdentifier(id)
        segment.label.font = font
        segment.layoutContents()
        segment.pressed = action
        directoryFacetControls[id] = segment
        return segment
    }

    func updateDirectoryModePills() {
        guard directoryVisible || renderingForInspection else { directoryDirty = true; return }
        updateDirectoryShortcuts()
        guard let search = directorySearchField, let bar = search.superview else { return }
        search.setEntryPlaceholder(directorySearchPlaceholder)
        let actTitle = unreadCount > 0 ? "Inbox · \(min(unreadCount, 99))\(unreadCount > 99 ? "+" : "")" : "Inbox"
        let track: SegmentBar
        if let existing: SegmentBar = findView(in: bar, id: "directory_mode_track") {
            track = existing
        } else {
            let segments = [(DirectoryMode.directory, "Directory"), (.activity, "Inbox")].map { mode, title in
                let segment = MenuControl(title, frame: NSRect(x: 0, y: 0, width: 84, height: 28), radius: 7)
                segment.identifier = NSUserInterfaceItemIdentifier("dir_mode:\(mode.rawValue)")
                segment.pressed = { [weak self] in self?.switchDirectoryMode(mode) }
                return segment
            }
            track = SegmentBar.mount(in: bar, frame: NSRect(x: 78, y: 9, width: 168, height: 28),
                                     id: "directory_mode_track", segments: segments, selected: nil)
        }
        if let inbox: MenuControl = findView(in: track, id: "dir_mode:activity"), inbox.label.stringValue != actTitle {
            inbox.clearFeedback(title: actTitle, accessibilityLabel: actTitle)
        }
        track.select(findView(in: track, id: "dir_mode:\(activeDirectoryMode.rawValue)"))
        layoutBar(in: bar, insetLeft: 78, insetRight: 14, y: 9, height: 28, spacing: 4, leading: [track], flexible: search)
    }

    func switchDirectoryMode(_ mode: DirectoryMode, configure: (inout WorkspaceNavigation.Scope) -> Void = { _ in }) {
        enterWorkspace(mode, operation: "query_directory", configure: configure)
    }

    func openAvailableDirectory(hub: String) {
        openDirectoryPanel(resetViewport: true) {
            $0.directory = .init(hub: hub)
            $0.directoryHarnessFilter = .all
            $0.activeDirectoryScope = .all
        }
    }

    func focusDirectorySearch() {
        enterWorkspace(activeDirectoryMode, operation: nil, focusSearch: true)
    }

    func openDirectoryPanel(mode: DirectoryMode = .directory, returningTo application: NSRunningApplication? = nil,
                            focusSearch: Bool = false, resetViewport: Bool = false, firstActivityPage: Bool = false,
                            configure: (inout WorkspaceNavigation.Scope) -> Void = { _ in }) {
        enterWorkspace(mode, operation: "open_directory", returningTo: application, focusSearch: focusSearch,
                       resetViewport: resetViewport, firstActivityPage: firstActivityPage, configure: configure)
    }

    private func enterWorkspace(_ mode: DirectoryMode, operation: String?, returningTo application: NSRunningApplication? = nil,
                                focusSearch: Bool = false, resetViewport: Bool = false, firstActivityPage: Bool = false,
                                configure: (inout WorkspaceNavigation.Scope) -> Void = { _ in }) {
        guard !activityClearConfirm, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        let opening = operation == "open_directory"
        if opening || focusSearch { previousFrontmostApp = application }
        var scope = workspaceNavigation.scope
        let previousMode = scope.activeDirectoryMode
        let revision = workspaceNavigation.scopeRevision
        scope.activeDirectoryMode = mode
        configure(&scope)
        ensureDirectoryPanel()
        if previousMode != mode || !scope.search.query.utf8.elementsEqual(directoryQuery.utf8) {
            if directorySearchField?.currentEditor() != nil { directoryPanel?.makeFirstResponder(nil) }
            directorySearchField?.stringValue = scope.search.query
        }
        selectWorkspace(scope)
        if !directoryVisible || revision != workspaceNavigation.scopeRevision || resetViewport {
            directoryVisible = true
            if resetViewport { directoryViewports[mode] = nil }
            refreshDirectoryViews(resetDirectoryViewport: resetViewport)
        }
        if let operation { queryDirectory(op: operation, activityOffset: firstActivityPage ? 0 : nil) }
        if opening && !headless, let window = directoryPanel {
            presentPanel(window) { [weak self] in
                guard let self else { return nil }
                return focusSearch || composerState.draft == nil ? directorySearchField : composerInputField
            }
        }
        if focusSearch {
            workspaceView?.inspecting = false
            exitActivityReader()
            (directorySearchField as? DirectorySearchField)?.focusForSearch()
            layoutWorkspaceChrome()
        }
    }

    func closeDirectoryPanel() {
        directoryVisible = false
        dismissDirectorySheet()
        MenuControl.clearHoverWhere { $0.window === self.directoryPanel }
        previousFrontmostApp = nil
        directoryDirty = true
        endDirectoryVisit()
        directoryPanel?.orderOut(nil)
        restoreAccessoryPolicyIfNoWindows()
        emit(["op": "close_directory"])
    }

    func handleDirectorySearchReturn(shift: Bool) {
        let editor = directorySearchField?.currentEditor() as? NSTextView
        guard directoryVisible, !activityClearConfirm, matchesCurrentProjection,
              editor?.hasMarkedText() != true, (directoryPanel?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true,
              (editor?.string ?? directorySearchField?.stringValue ?? directoryQuery).utf8.elementsEqual(directoryQuery.utf8) else { return }
        if activeDirectoryMode == .activity {
            if let row = selectedDirectoryTableRow { openActivitySelection(row, editing: shift) }
            return
        }
        guard directoryResultsUsable else { return }
        switch selectedDirectoryResult {
        case .peer where shift:
            focusDirectoryComposer()
        case .peer(let peer):
            if directoryScrollView?.isHidden == false { directoryTableView?.scrollRowToVisible(directorySelectedIndex) }
            let control = workspaceView?.inspector.copy
            guard copyPeer(peer, control: control?.isHiddenOrHasHiddenAncestor == false ? control : nil) else { return }
            if let previous = previousFrontmostApp {
                closeDirectoryPanel()
                if !previous.isTerminated {
                    previous.activate(options: [])
                    #if CITO_HEADLESS_ORACLE
                    if headless { lastReactivatedPID = previous.processIdentifier }
                    #endif
                }
            }
        case .candidate(let candidate) where composerState.draft == nil:
            listenToCandidate(candidate, compose: shift)
        default: break
        }
    }

    func handleDirectoryKey(_ key: String) {
        let key = key.lowercased()
        guard !activityClearConfirm else { return }
        guard allowPanelKey(key, in: directoryPanel), !handleTextEditShortcut(key, in: directoryPanel) else { return }
        if (key == "up" || key == "down"), let editor = composerInputField?.currentEditor(),
           directoryPanel?.firstResponder === editor { return }
        let searchFocused = directoryFocusIs(directorySearchField)
        if (key == "return" || key == "shift-return"), searchFocused {
            handleDirectorySearchReturn(shift: key == "shift-return")
            return
        }
        switch key {
        case "up", "down":
            if let picker = directoryPanel?.firstResponder as? InventoryPicker {
                if let event = NSApp.currentEvent, event.type == .keyDown,
                   event.keyCode == (key == "up" ? 126 : 125) { picker.keyDown(with: event) }
                return
            }
            guard let table = directoryTableView, let selected = selectedDirectoryTableRow else { return }
            let step = key == "up" ? -1 : 1
            for row in stride(from: selected + step, to: step < 0 ? -1 : table.numberOfRows, by: step)
                where self.tableView(table, shouldSelectRow: row) {
                table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
                table.scrollRowToVisible(row)
                table.layoutSubtreeIfNeeded()
                break
            }
        case "return":
            if activeDirectoryMode == .directory, selectedDirectoryPeer != nil {
                handleDirectorySearchReturn(shift: false)
                return
            }
            if let focused = focusedDirectoryButton {
                if focused.isEnabled { focused.performClick(nil) }
                return
            }
            if composerState.draft != nil, directoryFocusIs(composerInputField) {
                submitComposer()
                return
            }
            handleDirectorySearchReturn(shift: false)
        case "shift-return": handleDirectorySearchReturn(shift: true)
        case "command-i": openDirectoryInspector()
        case "command-comma": openSettingsPanel()
        case "command-f", "command-k": focusDirectorySearch()
        case "command-1": switchDirectoryMode(.directory)
        case "command-2": switchDirectoryMode(.activity)
        case "delete", "backspace":
            guard activeDirectoryMode == .activity, !activityClearConfirm, let window = directoryPanel, window.isKeyWindow,
                  let table = directoryTableView, window.firstResponder === table,
                  activityFilteredItems.indices.contains(directorySelectedIndex) else { return }
            deleteActivity(activityFilteredItems[directorySelectedIndex])
        case "command-w": if headless && directoryVisible { directoryPanel?.performClose(nil) }
        case "escape":
            switch workspaceEscape {
            case .dismissAddress:
                directoryPanel?.makeFirstResponder(directoryTableView)
                removeAddressFallback()
                layoutWorkspaceChrome()
            case .clearSearch:
                directorySearchField?.stringValue = ""
                if searchFocused, let editor = directorySearchField?.currentEditor() as? NSTextView, !editor.string.isEmpty {
                    editor.insertText("", replacementRange: NSRange(location: 0, length: editor.string.utf16.count))
                }
                if !directoryQuery.isEmpty { updateDirectoryQuery("") }
                else { updateDirectoryShortcuts() }
            case .closeDraft, .cancelReply: requestComposerDiscard()
            case .back: backToActivityList()
            case .backToDirectory: backToDirectoryList()
            case .close: closeDirectoryPanel()
            }
        default:
            break
        }
    }
}
