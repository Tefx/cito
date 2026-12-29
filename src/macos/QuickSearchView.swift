import SwiftUI

@MainActor
struct QuickSearchView: View {
    @ObservedObject var store: WorkspaceStore
    let copyAddress: (RemotePeer) -> Bool
    let close: () -> Void
    var installEscape: ((() -> Void)?) -> Void = { _ in }

    static var searchHelp: CitoHelpButton {
        CitoHelpButton(title: "Search Directory",
            explanation: "Use Types to find People or Agent Apps. Use Devices to find sessions on a specific device or choose Cloud / Remote MCP for sessions hosted on a Hub.",
            consequence: "Press Return in search to copy an available address, Shift-Return to message, or Command-K to open or refocus search.")
    }

    var body: some View {
        if let app = store.app {
            QuickSearchContent(store: store, app: app, copyAddress: copyAddress, close: close, installEscape: installEscape)
        }
    }
}

@MainActor
private struct QuickSearchContent: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    let copyAddress: (RemotePeer) -> Bool
    let close: () -> Void
    let installEscape: ((() -> Void)?) -> Void
    @FocusState private var searches: Bool
    @FocusState private var resultsFocused: Bool
    @State private var inspecting = false
    @State private var coverageExpanded = false
    @State private var composerFocusRequest: UUID?
    @State private var composerRecipient: (editor: UUID, label: String)?
    @State private var actionError: (selection: WorkspaceStore.DirectorySelection, text: String)?
    @State private var rename: QuickSearchInspector.Rename?

    private var hubs: [Hub] { app.hubs.filter(\.enabled) }
    private var active: Bool { store.isOpen && store.query.mode == .directory }
    private var candidates: [DirectoryCandidate] { store.visibleCandidates }
    private var actionsAvailable: Bool { store.directoryActionsAvailable }
    private var selection: Binding<WorkspaceStore.DirectorySelection?> {
        Binding(get: { store.directorySelection }, set: { id in
            if id != nil || !store.queryPending { store.selectDirectory(id) }
        })
    }
    private var selectedPeer: RemotePeer? {
        store.visiblePeers.first { peerID($0) == store.directorySelection }
    }
    private var selectedCandidate: DirectoryCandidate? {
        candidates.first { candidateID($0) == store.directorySelection }
    }
    private var hasSelection: Bool { selectedPeer != nil || selectedCandidate != nil }

    var body: some View {
        GeometryReader { geometry in
            let split = geometry.size.width >= 600
            let drilledIn = !split && inspecting && hasSelection
            VStack(spacing: 0) {
                let compact = geometry.size.width < 500
                let short = geometry.size.height < 330
                let messageDraft = store.draft.flatMap { $0.pin.origin.mode == .directory ? $0 : nil }
                // One field and one scroll owner, even when the window has very little height.
                let chromeLimit = geometry.size.height * (short ? (compact ? 0.40 : 1 / 3) : 0.45)
                CitoFittedHeightLayout(maxHeight: chromeLimit) {
                    CitoFittedHeightLayout.flexible(ScrollView {
                        topContent(drilledIn: drilledIn, compact: compact, short: short)
                    })
                }
                if active {
                    let layout: AnyLayout = if split { AnyLayout(HStackLayout(spacing: 0)) }
                    else if drilledIn { AnyLayout(ZStackLayout(alignment: .topLeading)) }
                    else { AnyLayout(VStackLayout(spacing: 0)) }
                    layout {
                        // Keep the List mounted so AppKit retains its clip-view position.
                        results(showSectionHeaders: geometry.size.height >= 270 || messageDraft == nil)
                            .frame(width: split ? floor((geometry.size.width - 1) * 0.52) : nil)
                            .clipped().opacity(drilledIn ? 0 : 1).accessibilityHidden(drilledIn)
                            .allowsHitTesting(!drilledIn)
                        if split { Divider() }
                        VStack(spacing: 0) {
                            if drilledIn {
                                Button(action: back) { Label("Back to Results", systemImage: "chevron.left") }
                                    .buttonStyle(CitoGhostActionStyle())
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding([.top, .horizontal], CitoTokens.Spacing.small)
                            }
                            let inspectorVisible = split || drilledIn
                            inspector.frame(height: inspectorVisible ? nil : 0)
                                .clipped().opacity(inspectorVisible ? 1 : 0).accessibilityHidden(!inspectorVisible)
                                .allowsHitTesting(inspectorVisible).disabled(!inspectorVisible)
                            footer(split: split, drilledIn: drilledIn, showsHint: !short && messageDraft == nil)
                            if let draft = messageDraft {
                                Divider()
                                QuickSearchComposer(store: store, app: app, draft: draft,
                                    browsingAway: !isViewingRecipient(draft), windowHeight: geometry.size.height,
                                    focusRequest: composerFocusRequest, directoryRecipient: recipientLabel(for: draft),
                                    onEscape: { escape(split: split) })
                            }
                        }.frame(maxWidth: .infinity, maxHeight: split || drilledIn ? .infinity : nil)
                    }.frame(maxHeight: .infinity)
                } else {
                    CitoPlaceholder("Activate Directory to search.")
                }
            }
            .onExitCommand { escape(split: split) }
            .onAppear { installEscape { escape(split: split) } }
            .onChange(of: split) { value in
                if !value, !searches, let rename, selectedPeer.map(rename.owns) == true { inspecting = true }
                installEscape { escape(split: value) }
            }
            .onDisappear { installEscape(nil) }
        }
        .background(Color(nsColor: CitoPalette.canvas))
        .defaultFocus($searches, true)
        .onAppear { searches = true; rememberComposerRecipient() }
        .onChange(of: store.searchFocusRevision) { _ in inspecting = false; searches = true }
        .onChange(of: store.draft?.pin.editor) { editor in
            if editor != nil, store.draft?.pin.origin.mode == .directory { composerFocusRequest = UUID() }
            else { composerFocusRequest = nil }
            rememberComposerRecipient()
        }
        .onChange(of: store.directorySelection) { id in
            if actionError?.selection != id { actionError = nil }
        }
        .onChange(of: store.query) { _ in inspecting = false; actionError = nil }
        .onChange(of: store.peers) { peers in
            rememberComposerRecipient()
            guard let rename, let submitted = rename.submitted,
                  let hub = rename.peer.hub.flatMap(app.hub), rename.fence.sharesProfileAuthority(with: ControlFence(hub)),
                  peers.contains(where: { rename.owns($0) && $0.title?.utf8.elementsEqual(submitted.text.wrappedValue.utf8) == true }) else { return }
            app.commit(.rename, submitted: submitted)
            if app.drafts[.rename]?.dirty != true { self.rename = nil }
        }
        .onMoveCommand { direction in
            guard searches else { return }
            if direction == .down { move(by: 1) }
            if direction == .up { move(by: -1) }
        }
    }

    private func topContent(drilledIn: Bool, compact: Bool, short: Bool) -> some View {
        VStack(spacing: 0) {
            VStack(spacing: 0) {
                header(compact: compact, short: short)
                Divider()
            }.frame(height: drilledIn ? 0 : nil).clipped().opacity(drilledIn ? 0 : 1)
                .accessibilityHidden(drilledIn).allowsHitTesting(!drilledIn)
            if active {
                SendAdvisory(store: store)
                if let feedback = store.enrollmentFeedback {
                    CitoBanner(tone: feedback.confirmed ? .success : .warning, message: feedback.message,
                               primary: feedback.confirmed ? nil : .init(title: "Refresh", perform: store.refresh),
                               secondary: .init(title: "Dismiss", perform: store.dismissEnrollmentFeedback))
                        .padding(CitoTokens.Spacing.small)
                }
                if let actionError, actionError.selection == store.directorySelection {
                    CitoBanner(tone: .warning, message: actionError.text).padding(CitoTokens.Spacing.small)
                }
                if let rename, selectedPeer.map(rename.owns) != true {
                    strayRename(rename, compact: compact)
                }
            }
        }
    }

    private func header(compact: Bool, short: Bool) -> some View {
        VStack(alignment: .leading, spacing: short ? CitoTokens.Spacing.tiny : CitoTokens.Spacing.small) {
            searchField(short: short)
            VStack(alignment: .leading, spacing: short ? 0 : CitoTokens.Spacing.tiny) {
                if compact {
                    HStack(spacing: CitoTokens.Spacing.small) {
                        if store.showsDirectoryScopeFilter { scopeFilter }
                        Spacer(minLength: 0)
                        counts
                    }
                }
                filterBar(compact: compact)
            }.controlSize(.small).disabled(!active)
            if active, let coverage = store.directoryCoverage, let notice = coverage.notice {
                coverageDisclosure(coverage, notice: notice)
            }
        }.padding(.horizontal, CitoTokens.Spacing.medium)
            .padding(.vertical, short ? CitoTokens.Spacing.tiny : CitoTokens.Spacing.medium)
    }

    private func searchField(short: Bool) -> some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            Image(systemName: "magnifyingglass").accessibilityHidden(true)
            TextField("Search Directory", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                change { $0.text = .init(wrappedValue: text) }
            }), prompt: CitoTokens.fieldPrompt("Search Directory"))
            .textFieldStyle(.plain).foregroundStyle(.primary)
            .focused($searches)
            .onSubmit(copyOrInspect)
            if store.queryPending && active { ProgressView().controlSize(.small).accessibilityLabel("Searching") }
            Text("⌘K").font(CitoTokens.tabular()).accessibilityHidden(true)
        }
        .font(CitoTokens.body).foregroundStyle(CitoTokens.foreground(.muted))
        .padding(.horizontal, CitoTokens.Spacing.medium).frame(height: short ? 28 : 34)
        .citoSearchFieldChrome(focused: searches)
    }

    private var scopeFilter: some View {
        CitoSegmentedPicker(label: "Scope", options: [.all, .mine],
                            selection: Binding(get: { store.query.scope }, set: { scope in change { $0.scope = scope } }),
                            title: { $0 == .all ? "All" : "Mine" })
    }

    private func filterBar(compact: Bool) -> some View {
        HStack(spacing: CitoTokens.Spacing.tiny) {
            if !compact && store.showsDirectoryScopeFilter {
                scopeFilter.fixedSize()
                filterDivider
            }
            typeMenu
            filterDivider
            deviceMenu
            WorkspaceFilterMenu(model: store.hubFilterMenu, selected: store.query.hub, accessibilityTitle: "Hub filter",
                                unlistedTitle: singleLineDisplayText(store.query.hub)) { hub in
                change { $0.hub = hub }
            }
            Spacer(minLength: 0)
            if !compact {
                ViewThatFits(in: .horizontal) { counts; EmptyView() }
            }
            QuickSearchView.searchHelp
        }
    }

    private var filterDivider: some View {
        CitoTokens.Hairline(axis: .vertical).frame(height: 14)
    }

    private var counts: some View {
        Text(verbatim: summary).font(CitoTokens.tabular()).foregroundStyle(CitoTokens.foreground(.muted))
            .fixedSize().help(countDetail)
    }

    private func coverageDisclosure(_ coverage: DirectoryFrame.Page.Coverage, notice: String) -> some View {
        CitoDisclosureRow(isExpanded: $coverageExpanded) {
            ScrollView {
                VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                    Text(verbatim: notice)
                    ForEach(Array(store.directoryRecoveries.enumerated()), id: \.offset) { _, recovery in
                        Button(recovery.title) { store.recoverDirectory(recovery) }
                            .disabled(app.draftEditFenceActive)
                    }
                    ForEach(coverage.details.indices, id: \.self) { index in
                        Text(verbatim: singleLineDisplayText(coverage.details[index])).textSelection(.enabled)
                    }
                    if !store.visiblePeers.isEmpty || !candidates.isEmpty { Button("Retry", action: store.refresh) }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }.frame(maxHeight: 72).font(CitoTokens.secondary)
        } label: {
            Label("Directory coverage", systemImage: "exclamationmark.triangle")
                .font(CitoTokens.secondary.weight(.medium)).foregroundStyle(CitoTokens.foreground(.warning))
                .help(notice)
        }
    }

    private var typeMenu: some View {
        WorkspaceFilterMenu(model: store.directoryTypeMenu, selected: store.selectedDirectoryType,
                            accessibilityTitle: "Type filter", unlistedTitle: singleLineDisplayText(store.query.harness),
                            select: store.selectDirectoryType)
    }

    private var deviceMenu: some View {
        WorkspaceFilterMenu(model: store.deviceFilterMenu, selected: store.selectedDeviceScope,
                            accessibilityTitle: "Device filter") { scope in
            store.selectDeviceScope(scope)
            if !hasSelection { store.selectDirectory(nil); inspecting = false }
        }
    }

    private func results(showSectionHeaders: Bool) -> some View {
        let peers = store.visiblePeers
        let local = candidates
        let empty = peers.isEmpty && local.isEmpty
        let peerLabels = peers.map { SessionPresentation.directoryLabel($0, harnessDisplayName: app.menu.harness($0.harness)?.display_name) }
        let localLabels = local.map {
            SessionPresentation.Label(title: candidateTitle($0), about: nil, branch: $0.branch, address: "", listenerID: $0.session_id)
        }
        let details = SessionPresentation.disambiguations(peerLabels + localLabels)
        return resultList(peers, local: local, details: details, showSectionHeaders: showSectionHeaders)
            .opacity(empty ? 0 : 1).accessibilityHidden(empty).allowsHitTesting(!empty)
            .overlay {
                if empty {
                    if store.queryPending { CitoPlaceholder("Searching…") }
                    else { ScrollView { emptyState.padding(CitoTokens.Spacing.medium) } }
                }
            }
    }

    private func resultList(_ peers: [RemotePeer], local: [DirectoryCandidate], details: [String?],
                            showSectionHeaders: Bool) -> some View {
        ScrollViewReader { proxy in
            List(selection: selection) {
                if !peers.isEmpty {
                    Section {
                        ForEach(Array(peers.enumerated()), id: \.element.directoryRowKey) { index, peer in
                            peerRow(peer, detail: details[index]).tag(peerID(peer)).id(peerID(peer))
                        }
                    } header: {
                        if showSectionHeaders { resultHeader("In Network") }
                    }
                }
                if !local.isEmpty {
                    Section {
                        ForEach(Array(local.enumerated()), id: \.element.directoryRowKey) { index, candidate in
                            candidateRow(candidate, detail: details[peers.count + index]).tag(candidateID(candidate)).id(candidateID(candidate))
                        }
                    } header: {
                        if showSectionHeaders { resultHeader("Available on This Mac") }
                    }
                }
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            .clipped()
            .focused($resultsFocused)
            .contextMenu(forSelectionType: WorkspaceStore.DirectorySelection.self) { items in
                if let id = items.first, items.count == 1 {
                    if let peer = store.visiblePeers.first(where: { peerID($0) == id }) {
                        peerInspector(peer).rowActions(activate: {
                            store.visiblePeers.contains(peer) && selectResult(id)
                        }, inspect: inspectSelection)
                    } else if let candidate = candidates.first(where: { candidateID($0) == id }) {
                        Button("Inspect…") { if selectResult(id) { inspectSelection() } }.disabled(!actionsAvailable)
                        if candidate.listenReadiness == .ready {
                            Button("Listen") { listen(candidate) }.disabled(!listenEnabled(candidate))
                        }
                    }
                }
            } primaryAction: { items in
                if let id = items.first, items.count == 1, selectResult(id) { inspectSelection() }
            }
            .onAppear { if let id = store.directorySelection { proxy.scrollTo(id) } }
            .onChange(of: store.directorySelection) { id in if let id { proxy.scrollTo(id) } }
        }
    }

    private func resultHeader(_ title: LocalizedStringKey) -> some View {
        Text(title).font(CitoTokens.secondary.weight(.semibold)).foregroundStyle(CitoTokens.foreground(.muted))
            .accessibilityAddTraits(.isHeader)
    }

    private var emptyState: CitoEmptyState {
        if store.error != nil || store.directoryCoverage?.status != .ok {
            return CitoEmptyState(icon: "exclamationmark.triangle", title: "Search Coverage",
                description: singleLineDisplayText(store.error ?? store.directoryEmptyText),
                action: .init(title: "Retry", perform: store.refresh))
        }
        let reason: String? = switch store.localDiscoveryReason {
        case .checkingSetup: "Checking Agent App setup on this Mac."
        case .scanning: "Looking for sessions on this Mac."
        case .discoveryUnavailable: "Local session discovery is unavailable."
        case .discoveryFailed: "Could not discover sessions on this Mac."
        case .noEligibleHub: "No Hub in this view is available for local sessions."
        case .noMatches: "No available sessions on this Mac match this view."
        case .notApplicable, .notConfigured, nil: nil
        }
        if hasFilters {
            return CitoEmptyState(icon: "magnifyingglass", title: "No Results in This View",
                description: reason ?? store.directoryEmptyText, action: .init(title: "Reset Filters", perform: resetFilters))
        }
        if let reason {
            return CitoEmptyState(icon: "person.2", title: "No Sessions or People", description: reason,
                                  action: .init(title: "Refresh", perform: store.refresh))
        }
        if store.localDiscoveryReason == .notApplicable ||
            (store.localDiscoveryReason == nil && app.settings.apps.contains(where: \.isConfigured)) {
            return CitoEmptyState(icon: "person.2", title: "No Sessions or People",
                                  description: store.directoryEmptyText, action: .init(title: "Refresh", perform: store.refresh))
        }
        return CitoEmptyState(icon: "person.2", title: "No Sessions or People",
            description: "Connect an Agent App to make local sessions available to listen.",
            action: .init(title: "Set Up Agent Apps", perform: {
                app.settings.open(tab: .apps)
                store.showSettings()
            }))
    }

    private var hasFilters: Bool {
        !store.query.text.wrappedValue.isEmpty || !store.query.hub.isEmpty || store.query.scope != .all ||
            store.selectedDirectoryType != .all || store.selectedDeviceScope != .all
    }

    private func resetFilters() {
        store.selectDeviceScope(.all)
        store.changeQuery(.init())
        searches = true
    }

    @ViewBuilder private var inspector: some View {
        if let peer = selectedPeer {
            peerInspector(peer)
        } else if let candidate = selectedCandidate {
            candidateInspector(candidate)
        } else {
            CitoPlaceholder("Select a result to inspect it.")
        }
    }

    private func peerInspector(_ peer: RemotePeer) -> QuickSearchInspector {
        QuickSearchInspector(store: store, app: app, peer: peer, title: displayTitle(peer), rename: $rename,
                             message: { compose(to: peer) }, copy: copyAddress)
    }

    private func escape(split: Bool) {
        if store.handleDirectoryEscape(searchFocused: searches, cancelRename: {
            guard rename != nil else { return false }
            cancelRename()
            return true
        }) { return }
        if !split && inspecting { back() } else { close() }
    }

    private func cancelRename() {
        guard let rename, !app.draftEditFenceActive, rename.request.map(app.isPending) != true else { return }
        if app.drafts[.rename]?.generation == rename.generation { app.discard(.rename) }
        self.rename = nil
    }

    private func strayRename(_ rename: QuickSearchInspector.Rename, compact: Bool) -> some View {
        let layout = compact ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
        let destination = store.visiblePeers.first(where: rename.owns)
        return layout {
            Text("Rename draft for \(displayTitle(rename.peer))")
                .lineLimit(1).help(displayTitle(rename.peer))
                .frame(maxWidth: .infinity, alignment: .leading)
            HStack(spacing: CitoTokens.Spacing.small) {
                Button("Return to Session") {
                    if let destination { store.selectDirectory(peerID(destination)); inspecting = true }
                }.disabled(destination == nil)
                Button("Cancel Rename", action: cancelRename)
                    .disabled(app.draftEditFenceActive || rename.request.map(app.isPending) == true)
            }.fixedSize()
        }.font(CitoTokens.secondary).controlSize(.small).padding(CitoTokens.Spacing.small)
    }

    @ViewBuilder private func footer(split: Bool, drilledIn: Bool, showsHint: Bool) -> some View {
        let compactSelection = !split && !drilledIn && hasSelection
        let peer = compactSelection || !hasSelection ? actionablePeer : nil
        let showsActions = compactSelection || peer?.canMessage == true
        if showsHint || showsActions {
            HStack(spacing: CitoTokens.Spacing.small) {
                if compactSelection {
                    Button("Inspect…", action: inspectSelection).keyboardShortcut("i", modifiers: .command)
                    if let candidate = selectedCandidate, candidate.listenReadiness == .ready {
                        Button("Listen and Compose") { compose(candidate) }.keyboardShortcut(.return, modifiers: .shift)
                            .disabled(!listenEnabled(candidate))
                    }
                }
                Spacer(minLength: 0)
                if showsHint {
                    ViewThatFits(in: .horizontal) {
                        Text(drilledIn || selectedCandidate != nil ? "⌘K Search" : "↵ Copy · ⇧↵ Message · ⌘K Search")
                            .font(CitoTokens.tabular()).foregroundStyle(CitoTokens.foreground(.muted))
                            .padding(.vertical, showsActions ? 0 : CitoTokens.Spacing.tiny)
                            .fixedSize().accessibilityHidden(true)
                        EmptyView()
                    }
                }
                if let peer, peer.canMessage {
                    Button { compose(to: peer) } label: { Label("Message…", systemImage: "envelope") }
                        .keyboardShortcut(.return, modifiers: .shift).disabled(!store.canMessage(peer))
                }
            }.buttonStyle(CitoGhostActionStyle()).controlSize(.small)
                .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, showsActions ? CitoTokens.Spacing.tiny : 0)
        }
    }

    private var summary: String {
        guard let page = store.directory else { return "" }
        let allDevices = store.selectedDeviceScope == .all
        let local = allDevices ? page.local_candidate_total ?? candidates.count : 0
        let network = (allDevices ? page.online_count : nil).map { "\($0) online" } ?? "\(store.visiblePeers.count) shown"
        return "\(network) · \(local) local"
    }

    private var countDetail: String {
        let shown = store.visiblePeers.count
        let matches = store.directory?.matched_count.map { "\(shown) shown of \($0) matched" } ?? "\(shown) shown"
        return [summary, matches].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func isViewingRecipient(_ draft: ComposerAttempts.Draft) -> Bool {
        selectedPeer.map { matchesRecipient($0, draft) } == true
    }

    private func matchesRecipient(_ peer: RemotePeer, _ draft: ComposerAttempts.Draft) -> Bool {
        peer.hub == draft.pin.authority.hub && draft.pin.target.utf8.elementsEqual(peer.routeID.utf8)
    }

    private func recipientLabel(for draft: ComposerAttempts.Draft) -> String? {
        if let composerRecipient, composerRecipient.editor == draft.pin.editor { return composerRecipient.label }
        guard let peer = store.peers.first(where: { matchesRecipient($0, draft) }) else { return nil }
        let harness = singleLineDisplayText(app.menu.harness(peer.harness)?.display_name ?? "")
        let device = store.deviceName(for: peer)
        let title = displayTitle(peer)
        let identity = harness.isEmpty || harness == title ? title : "\(title) · \(harness)"
        return device.isEmpty ? identity : "\(identity) (\(device))"
    }

    private func rememberComposerRecipient() {
        // Keep the label if filtering removes the recipient from the current page.
        guard let draft = store.draft, draft.pin.origin == .directory, let label = recipientLabel(for: draft) else {
            composerRecipient = nil
            return
        }
        if composerRecipient?.editor != draft.pin.editor { composerRecipient = (draft.pin.editor, label) }
    }

    private var actionablePeer: RemotePeer? { store.directoryActionPeer }

    private func listenEnabled(_ candidate: DirectoryCandidate) -> Bool {
        guard actionsAvailable, !store.enrollmentPending, !app.draftEditFenceActive,
              candidate.listenReadiness == .ready, let hub = app.hub(candidate.hub) else { return false }
        return hub.readiness == .connected && hub.action_authority != nil
    }

    private func listen(_ candidate: DirectoryCandidate) {
        guard listenEnabled(candidate) else { return }
        store.listen(candidate)
    }

    private func compose(_ candidate: DirectoryCandidate) {
        guard listenEnabled(candidate), selectedCandidate == candidate else { return }
        guard store.draft?.text.isEmpty != false else {
            actionError = (candidateID(candidate), "Finish or cancel the pinned draft before listening and composing.")
            return
        }
        actionError = nil
        store.listen(candidate, compose: true)
        searches = false
    }

    private func compose(to peer: RemotePeer) {
        guard store.canMessage(peer), store.visiblePeers.contains(peer), let hub = peer.hub,
              selectResult(peerID(peer)) else { return }
        if store.openComposer(hub: hub, target: peer.routeID, display: peer.directoryCopyAddress) {
            rememberComposerRecipient()
            composerFocusRequest = UUID()
        } else {
            actionError = (peerID(peer), "Finish or cancel the pinned draft before composing to a different address.")
        }
        searches = false
    }

    private func copyOrInspect() {
        guard actionsAvailable else { return }
        if let peer = actionablePeer, !peer.directoryCopyAddress.isEmpty {
            store.selectDirectory(peerID(peer))
            if !copyAddress(peer) {
                inspecting = true
                searches = false
            }
        } else if hasSelection {
            inspecting = true
            searches = false
        }
    }

    private func change(_ update: (inout WorkspaceStore.Query) -> Void) {
        guard active else { return }
        var query = store.query
        update(&query)
        store.changeQuery(query)
    }

    private func back() { inspecting = false; resultsFocused = true }

    private func inspectSelection() { inspecting = true; searches = false }

    private func selectResult(_ id: WorkspaceStore.DirectorySelection) -> Bool {
        guard actionsAvailable else { return false }
        switch id {
        case .peer: guard store.visiblePeers.contains(where: { peerID($0) == id }) else { return false }
        case .candidate: guard candidates.contains(where: { candidateID($0) == id }) else { return false }
        }
        store.selectDirectory(id)
        return true
    }

    private func move(by step: Int) {
        guard actionsAvailable else { return }
        let ids = store.visiblePeers.map(peerID) + candidates.map(candidateID)
        guard !ids.isEmpty else { return }
        let previous = store.directorySelection.flatMap { ids.firstIndex(of: $0) } ?? (step > 0 ? -1 : ids.count)
        store.selectDirectory(ids[min(ids.count - 1, max(0, previous + step))])
    }

    private func peerID(_ peer: RemotePeer) -> WorkspaceStore.DirectorySelection { .peer(peer.directoryRowKey) }
    private func candidateID(_ candidate: DirectoryCandidate) -> WorkspaceStore.DirectorySelection { candidate.directoryRowKey }

    private func displayTitle(_ peer: RemotePeer) -> String {
        peer.directoryTitle(harnessDisplayName: app.menu.harness(peer.harness)?.display_name)
    }

    private func peerRow(_ peer: RemotePeer, detail: String?) -> some View {
        let title = displayTitle(peer)
        let user = singleLineDisplayText(peer.user)
        let handle = peer.is_self_principal == false && !user.isEmpty && user.lowercased() != title.lowercased() ? "@\(user)" : ""
        let device = if case .device = store.selectedDeviceScope { "" } else { store.deviceName(for: peer) }
        let path = workspaceLocation(repo: peer.repo, branch: peer.branch, cwd: peer.cwd)
        let hub = showHubInContext ? peer.hub ?? "" : ""
        let branchInPath = !path.isEmpty && detail == peer.branch.map(singleLineDisplayText)
        let contexts = [branchInPath ? "" : detail ?? "", path, handle, device, hub]
        return resultRow(title: title, harness: peer.harness, contexts: contexts) {
            if !peer.directoryCopyAddress.isEmpty {
                SessionAddressCopyButton(style: .row, key: WorkspaceStore.addressCopyKey(peer.routeID), feedback: app.copyFeedback) {
                    if selectResult(peerID(peer)), !copyAddress(peer) { inspectSelection() }
                }.disabled(!actionsAvailable)
            }
        }
    }

    private func candidateRow(_ candidate: DirectoryCandidate, detail: String?) -> some View {
        let title = candidateTitle(candidate)
        let reason = candidateReadinessText(candidate)
        return resultRow(title: title, harness: candidate.harness,
                         contexts: [detail ?? "", reason ?? ""] + candidateContext(candidate)) {
            if store.isEnrolling(candidateID(candidate)) {
                ProgressView().controlSize(.small).accessibilityLabel("Listening request pending")
            } else if candidate.needs_reload, let command = reloadCommand(candidate) {
                DirectoryReloadButton(command: command, hub: candidate.hub, harness: candidate.harness,
                                      session: candidate.session_id, feedback: app.copyFeedback, copy: { text in
                    guard actionsAvailable, store.visibleCandidates.contains(candidate) else { return false }
                    return store.copyText(text)
                }).disabled(!actionsAvailable)
            } else if candidate.listenReadiness == .ready {
                Button("Listen") { listen(candidate) }.buttonStyle(CitoGhostActionStyle(tone: .accent))
                    .controlSize(.small).disabled(!listenEnabled(candidate))
                    .help("Listen on \(singleLineDisplayText(candidate.hub))")
            }
        }
    }

    private func candidateInspector(_ candidate: DirectoryCandidate) -> some View {
        let title = candidateTitle(candidate)
        let context = contextParts([showHubInContext ? candidate.hub : ""], excluding: title)
            .joined(separator: " · ")
        return ScrollView {
            CitoCard(header: {
                HStack(spacing: CitoTokens.Spacing.small) {
                    entityIcon(title: title, harness: candidate.harness, size: 32)
                    Text(verbatim: title).font(CitoTokens.title).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }) {
                if !context.isEmpty {
                    Text(verbatim: context).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                        .textSelection(.enabled)
                }
                DirectorySessionFacts(about: nil, repository: candidate.repo, branch: candidate.branch,
                                      directory: candidate.cwd, device: "This Mac")
                if store.isEnrolling(candidateID(candidate)) {
                    ProgressView("Listening request pending…").controlSize(.small)
                } else if candidate.needs_reload {
                    if let blocked = candidate.blockedRoute(app.hub(candidate.hub)?.readiness) {
                        CitoInlineRow(title: "Listen Mode", subtitle: blocked.label)
                    }
                    CitoSection(title: "Reload Needed") {
                        Text("Reload this session before listening.").font(CitoTokens.secondary)
                        if let command = reloadCommand(candidate) {
                            CitoCopyableValue(value: command,
                                key: DirectoryReloadButton.key(hub: candidate.hub, harness: candidate.harness, session: candidate.session_id),
                                feedback: app.copyFeedback, copy: {
                                    actionsAvailable && store.visibleCandidates.contains(candidate) && store.copyText(command)
                                })
                                .disabled(!actionsAvailable)
                        }
                    }
                } else if let reason = candidateReadinessText(candidate) {
                    CitoInlineRow(title: "Listen Mode", subtitle: reason)
                } else {
                    CitoActionBar {
                        Button("Listen") { listen(candidate) }.buttonStyle(CitoGhostActionStyle())
                            .disabled(!listenEnabled(candidate))
                    } trailing: {
                        Button("Listen and Compose") { compose(candidate) }
                            .buttonStyle(CitoPrimaryActionStyle()).keyboardShortcut(.return, modifiers: .shift)
                            .disabled(!listenEnabled(candidate))
                    }
                }
            }.padding(CitoTokens.Spacing.medium)
        }
    }

    private func resultRow<Trailing: View>(title: String, harness: String, contexts: [String],
                                           @ViewBuilder trailing: () -> Trailing) -> some View {
        let context = contextParts(contexts, excluding: title).joined(separator: " · ")
        return HStack(spacing: CitoTokens.Spacing.small) {
            entityIcon(title: title, harness: harness, size: 20)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: title).font(CitoTokens.sessionTitle).lineLimit(1).help(title)
                if !context.isEmpty {
                    Text(verbatim: context).lineLimit(1).font(CitoTokens.secondary)
                        .foregroundStyle(CitoTokens.foreground(.muted)).help(context)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            trailing().fixedSize()
        }.frame(minHeight: 38)
        .contentShape(Rectangle())
        .overlay(alignment: .bottom) {
            CitoTokens.Hairline().padding(.leading, 20 + CitoTokens.Spacing.small).allowsHitTesting(false)
        }
        .listRowSeparator(.hidden)
        .listRowBackground(Color.clear)
    }

    private func entityIcon(title: String, harness: String, size: CGFloat) -> CitoEntityIcon {
        let meta = app.menu.harness(harness)
        return CitoEntityIcon(iconPath: meta?.icon_path, title: title, tint: meta?.tint,
                              systemImage: meta?.sf_symbol, size: size)
    }

    private var showHubInContext: Bool { store.query.hub.isEmpty && hubs.count > 1 }

    private func candidateTitle(_ candidate: DirectoryCandidate) -> String {
        SessionPresentation.sessionTitle(raw: candidate.title, appName: candidate.harness_label,
                                         harness: candidate.harness, id: candidate.session_id, custom: candidate.custom_title)
    }

    private func candidateContext(_ candidate: DirectoryCandidate) -> [String] {
        [workspaceLocation(repo: candidate.repo, branch: candidate.branch, cwd: candidate.cwd), showHubInContext ? candidate.hub : ""]
    }

    private func candidateReadinessText(_ candidate: DirectoryCandidate) -> String? {
        let hub = app.hub(candidate.hub)
        if let blocked = candidate.blockedRoute(hub?.readiness) { return blocked.label }
        switch candidate.listenReadiness {
        case .ready:
            if hub?.readiness != .connected { return "Hub unavailable" }
            return hub?.action_authority == nil ? "Hub access could not be verified." : nil
        case .hubUnavailable: return "Hub unavailable"
        case .needsReload: return "Reload needed"
        case .endpointUnavailable: return "Open this session in its Agent App to listen."
        }
    }

    private func reloadCommand(_ candidate: DirectoryCandidate) -> String? {
        // Directory and menu candidates carry the same manifest projection.
        app.menu.reloadCommand(Candidate(harness: candidate.harness, title: candidate.title, cwd: candidate.cwd,
            session_id: candidate.session_id, branch: candidate.branch, endpoint_pid: candidate.endpoint_pid.flatMap(Int.init(exactly:)),
            listening_hubs: nil, custom_title: candidate.custom_title, needs_reload: candidate.needs_reload,
            reload_hint: nil, reload_command: candidate.reload_command))
    }

    private func contextParts(_ values: [String], excluding title: String) -> [String] {
        var seen = Set(["", title.lowercased()])
        return values.map(singleLineDisplayText).filter { seen.insert($0.lowercased()).inserted }
    }

}

@MainActor
struct DirectoryReloadButton: View {
    let command: String
    let hub: String
    let harness: String
    let session: String
    @ObservedObject var feedback: CopyFeedback
    let copy: (String) -> Bool

    static func key(hub: String, harness: String, session: String) -> CopyFeedbackKey {
        // Plugin IDs are canonical; preserve the session's byte identity through String equality.
        .init(endpoint: .channel(hub: hub, id: harness), action: .field(Data(session.utf8).base64EncodedString()))
    }

    var body: some View {
        let key = Self.key(hub: hub, harness: harness, session: session)
        let result = feedback.result(for: key)
        Button {
            feedback.perform(key) { copy(command) }
        } label: {
            Label {
                Text(verbatim: singleLineDisplayText(command)).lineLimit(1).truncationMode(.middle)
            } icon: {
                Image(systemName: result == .copied ? "checkmark" : result == .failed ? "exclamationmark.circle" : "doc.on.doc")
            }.font(CitoTokens.opaqueValue).foregroundStyle(CitoTokens.foreground(.warning))
                .frame(maxWidth: 116, alignment: .trailing)
                .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                .background(CitoTokens.background(.warning), in: Capsule())
        }
        .buttonStyle(.borderless).controlSize(.small)
        .accessibilityLabel("Copy reload command: \(singleLineDisplayText(command))")
        .accessibilityValue(result == .copied ? "Copied" : result == .failed ? "Copy failed" : "")
        .help(result == .failed ? "Could not copy. Inspect the session to select the command." : "Reload Needed · \(command)")
    }
}

extension WorkspaceStore.DirectorySelection: Hashable {
    func hash(into hasher: inout Hasher) {
        switch self {
        case .peer(let id): hasher.combine(0); hasher.combine(id)
        case .candidate(let hub, let harness, let session):
            hasher.combine(1); hasher.combine(hub); hasher.combine(harness); hasher.combine(session)
        }
    }
}

private extension RemotePeer {
    var directoryRowKey: OpaqueString { .init(wrappedValue: routeID) }
}

private extension DirectoryCandidate {
    var directoryRowKey: WorkspaceStore.DirectorySelection {
        .candidate(hub: hub, harness: harness, session: .init(wrappedValue: session_id))
    }
}
