import SwiftUI

@MainActor
struct InboxView: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    @State private var reading = false
    @State private var detailsRow: ActivityRowID?
    @State private var composerFocusRequest: UUID?
    @State private var dismissedReview: UUID?
    @FocusState private var listFocused: Bool

    private var active: Bool { store.isOpen && store.query.mode == .activity }
    private var selection: Binding<ActivityRowID?> {
        Binding(get: { store.selectedActivity }, set: { id in
            if id != store.selectedActivity { detailsRow = nil }
            store.selectActivity(id)
        })
    }

    var body: some View {
        GeometryReader { geometry in
            let selected = store.selectedActivity.flatMap { id in store.activityRows.first { $0.inboxRowID == id } }
            let split = geometry.size.width >= 720
            let drilledIn = !split && reading && selected != nil
            let review = store.approvalReview.flatMap { $0.id == dismissedReview ? nil : $0 }
            activityContent(split: split, drilledIn: drilledIn, size: geometry.size, selected: selected, review: review)
                .onExitCommand {
                    if active, let review { dismiss(review) }
                    else if active && drilledIn { backToActivity() }
                }
        }
        .background(Color(nsColor: CitoPalette.canvas))
        .onAppear {
            if let id = store.selectedActivity, store.draft?.pin.origin.belongs(to: id) == true {
                reading = true
            }
        }
        .onChange(of: store.query) { _ in reading = false; detailsRow = nil }
        .onChange(of: active) { if !$0 { reading = false; detailsRow = nil } }
        .onChange(of: store.selectedActivity) { if $0 == nil { reading = false; detailsRow = nil } }
    }

    private func activityContent(split: Bool, drilledIn: Bool, size: CGSize, selected: ActivityItem?,
                                 review: WorkspaceStore.ApprovalReview?) -> some View {
        VStack(spacing: 0) {
            // Changing the layout must not replace either native editor.
            toolbar(wide: split).padding(CitoTokens.Spacing.small)
            hairline
            if active {
                SendAdvisory(store: store)
                if let error = store.error {
                    CitoBanner(tone: .warning, message: singleLineDisplayText(error),
                               secondary: .init(title: "Refresh", perform: store.refresh))
                }
                HStack(spacing: 0) {
                    if split {
                        activityList(compact: false, selected: selected).frame(width: floor(size.width * 0.35))
                        Rectangle().fill(Color(nsColor: CitoPalette.hairline)).frame(width: 1).accessibilityHidden(true)
                    }
                    VStack(spacing: 0) {
                        GeometryReader { pane in
                            VStack(spacing: 0) {
                                let height = pane.size.height
                                if let review {
                                    ApprovalsView(app: app, hub: "", heightLimit: min(height * 0.70, size.height * 0.52), review: review) {
                                        dismiss(review)
                                    }.id(review.id)
                                } else if !drilledIn {
                                    ApprovalsView(app: app, hub: store.query.hub,
                                                  heightLimit: min(height * 0.55, size.height * (split ? 0.44 : 0.40)))
                                }
                                if drilledIn && review == nil {
                                    Button(action: backToActivity) { Label("Back to Activity", systemImage: "chevron.left") }
                                        .frame(maxWidth: .infinity, alignment: .leading).padding(CitoTokens.Spacing.tiny)
                                }
                                if split || drilledIn {
                                    if let selected { reader(selected) }
                                    else if !store.activityRows.isEmpty { CitoPlaceholder("Select a message to read it.") }
                                } else {
                                    activityList(compact: true, selected: selected)
                                }
                            }
                        }
                        activityComposer(viewing: split || drilledIn ? selected : nil, height: size.height)
                    }
                }
            } else {
                CitoPlaceholder("Activate Inbox to review Activity.")
            }
        }
    }

    private func dismiss(_ review: WorkspaceStore.ApprovalReview) {
        dismissedReview = review.id
        backToActivity()
    }

    private func backToActivity() {
        reading = false
        listFocused = true
    }

    @ViewBuilder private func activityComposer(viewing item: ActivityItem?, height: CGFloat) -> some View {
        if let draft = store.draft, draft.pin.origin.mode == .activity {
            hairline
            QuickSearchComposer(store: store, app: app, draft: draft,
                browsingAway: item.map { draft.pin.origin.belongs(to: $0.inboxRowID) } != true,
                windowHeight: height, focusRequest: composerFocusRequest, onEscape: store.requestComposerDismissal)
        }
    }

    private func beginCompose(_ item: ActivityItem, action: WorkspaceStore.ActivityMenuAction) {
        if store.composeFromActivity(item, action: action) { focusActivityComposer() }
    }

    private func focusActivityComposer() {
        reading = true
        composerFocusRequest = UUID()
    }

    private var hairline: some View {
        Rectangle().fill(Color(nsColor: CitoPalette.hairline)).frame(height: 1).accessibilityHidden(true)
    }

    private func toolbar(wide: Bool) -> some View {
        let spacing = CitoTokens.Spacing.small
        let layout = wide ? AnyLayout(HStackLayout(spacing: spacing)) : AnyLayout(VStackLayout(spacing: spacing))
        return layout {
            HStack(spacing: spacing) {
                activityFilter.fixedSize(horizontal: true, vertical: false)
                hubFilter.layoutPriority(-1)
                if !wide { Spacer(minLength: 0) }
            }
            HStack(spacing: spacing) {
                CitoSearchField(title: "Search Activity…", text: Binding(get: { active ? store.query.text.wrappedValue : "" }, set: { text in
                    change { $0.text = .init(wrappedValue: text) }
                })).disabled(!active)
                unreadCount
                bulkMenu
            }
        }.controlSize(.small).frame(maxWidth: .infinity)
    }

    private var activityFilter: some View {
        CitoSegmentedPicker(label: "Activity view", options: store.activityViews,
                            selection: Binding(get: { store.query.filter }, set: { filter in change { $0.filter = filter } }),
                            title: \.title).disabled(!active)
    }

    private var hubFilter: some View {
        WorkspaceFilterMenu(model: store.hubFilterMenu, selected: store.query.hub, accessibilityTitle: "Hub filter",
                            unlistedTitle: singleLineDisplayText(store.query.hub), compressTitle: true) { hub in
            change { $0.hub = hub }
        }.disabled(!active)
    }

    private var bulkMenu: some View {
        HStack(spacing: CitoTokens.Spacing.tiny) {
            let mark = active ? store.bulkReview(.markRead) : nil
            let clear = active ? store.bulkReview(.clearHistory) : nil
            if store.bulkPending { ProgressView().controlSize(.small).accessibilityLabel("Activity action pending") }
            CitoOverflowMenu(label: "Activity bulk actions") {
                Button("Mark All Read…") { if let mark { store.confirmBulk(mark) } }.disabled(mark == nil)
                Divider()
                Button("Clear History…", role: .destructive) { if let clear { store.confirmBulk(clear) } }.disabled(clear == nil)
            }
            .disabled(mark == nil && clear == nil)
            .help(mark == nil && clear == nil ? "No unread messages or history to act on in this view." : "Activity bulk actions")
        }.controlSize(.small).disabled(!active)
    }

    private var unreadCount: some View {
        CitoStatusPill(tone: app.unreadCount.map { $0 > 0 ? .accent : .muted } ?? .muted,
                       text: app.unreadCount.map { "\($0) unread" } ?? "Unread unavailable")
            .fixedSize().accessibilityLabel(store.unreadSummary).help(store.unreadSummary)
    }

    private var emptyActivity: some View {
        ScrollView {
            if store.queryPending {
                ProgressView("Loading Activity…").frame(maxWidth: .infinity).padding(CitoTokens.Spacing.medium)
            } else if store.activity == nil || store.error != nil {
                CitoEmptyState(icon: "tray", title: "Activity unavailable", description: "Refresh to check for messages.",
                               action: store.error == nil ? .init(title: "Refresh", perform: store.refresh) : nil)
            } else if store.hasActivityFilters {
                CitoEmptyState(icon: "magnifyingglass", title: "No matching messages", description: "Change the search or reset the filters.",
                               action: .init(title: "Reset Filters", perform: store.resetActivityFilters))
            } else {
                let empty = store.query.filter.emptyState
                CitoEmptyState(icon: "tray", title: empty.title, description: empty.guidance)
            }
        }
    }

    private func activityList(compact: Bool, selected: ActivityItem?) -> some View {
        let rows = store.activityRows
        let selectedID = store.selectedActivity
        let discriminators = store.recipientDiscriminators
        let recipientCollisions = ActivityItem.recipientAliasCollisions(in: rows)
        let harnesses = Dictionary(app.menu.harnesses.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
        let hubNames = Set(app.hubs.lazy.filter(\.enabled).map(\.name))
        let showAllHubs = hubNames.count > 1
        return VStack(spacing: 0) {
            if rows.isEmpty {
                emptyActivity
            } else {
                List(selection: selection) {
                    ForEach(rows, id: \.inboxRowID) { item in
                        let id = item.inboxRowID
                        let meta = item.activitySenderIconID.flatMap { harnesses[$0] }
                        let showHub = item.sent_by_me == true || (store.query.hub.isEmpty && (showAllHubs || !hubNames.contains(item.hub)))
                        let selected = selectedID == id
                        activityRow(item, meta: meta, showHub: showHub, discriminator: discriminators[id],
                                    recipientCollisions: recipientCollisions, selected: selected)
                            .background {
                                if selected {
                                    InboxListAppearance()
                                    if listFocused {
                                        KeyboardRowMenu(onShiftReturn: compact ? { beginRowCompose(item) } : nil) {
                                            store.activityMenu(for: item).map(keyboardCommands) ?? []
                                        }
                                    }
                                }
                            }
                            .tag(id)
                            .listRowSeparator(.hidden)
                            .listRowBackground(Group { if selected { selectionBackground } })
                    }
                }.listStyle(.plain).scrollContentBackground(.hidden).focused($listFocused)
                    .onAppear {
                        // Only a mounted split list has a visible reader on first load.
                        if !compact, store.selectedActivity == nil, let first = store.activityRows.first {
                            selection.wrappedValue = first.inboxRowID
                        }
                    }
                    .contextMenu(forSelectionType: ActivityRowID.self) { items in
                        if items.count == 1, let id = items.first, let item = store.activityRows.first(where: { $0.inboxRowID == id }),
                           let menu = store.activityMenu(for: item) {
                            ForEach(menu.commands, id: \.action) { command in
                                if command.action == .remove { Divider() }
                                Button(command.action.title, role: command.action == .remove ? .destructive : nil) {
                                    perform(menu, command.action)
                                }.disabled(!command.enabled)
                            }
                        }
                    } primaryAction: { items in
                        guard compact, !store.queryPending, items.count == 1, let id = items.first else { return }
                        selection.wrappedValue = id
                        reading = true
                    }
                    .onDeleteCommand(perform: selected.flatMap { row in
                        store.canRemove(row) ? { store.removeMessage(row) } : nil
                    })
            }
            if let page = store.activity {
                hairline
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    let offset = page.activity_offset ?? 0
                    let count = store.activityRows.count
                    if let total = page.activity_total, let end = UInt64(exactly: total), count > 0,
                       offset < end, UInt64(count) <= end - offset {
                        Text("\(offset + 1)–\(offset + UInt64(count)) of \(total)")
                    } else {
                        Text("\(page.activity_total ?? count) messages")
                    }
                    Spacer(minLength: 2)
                    if store.queryPending { ProgressView().controlSize(.small).accessibilityLabel("Loading Activity") }
                    if compact, selected != nil {
                        Button("Open Message") { reading = true }.disabled(store.queryPending)
                            .keyboardShortcut(listFocused ? .init(.return, modifiers: []) : nil)
                    }
                    if offset > 0 || page.activity_next_offset != nil {
                        Button("Previous") { store.moveActivityPage(forward: false) }
                            .disabled(offset == 0 || !store.hasActivitySnapshot)
                        Button("Next") { store.moveActivityPage(forward: true) }
                            .disabled(store.queryPending || page.activity_snapshot?.isEmpty != false || (page.activity_next_offset ?? 0) <= offset)
                    }
                }.font(CitoTokens.tabular()).controlSize(.small).padding(CitoTokens.Spacing.tiny)
            }
        }.background(Color(nsColor: CitoPalette.inset))
    }

    private var selectionBackground: some View {
        let shape = RoundedRectangle(cornerRadius: 8)
        return shape.fill(CitoTokens.background(.muted))
            .overlay { shape.strokeBorder(listFocused ? CitoTokens.border(.accent) : Color(nsColor: CitoPalette.hairline)) }
            .padding(CitoTokens.Spacing.tiny)
    }

    private func activityRow(_ item: ActivityItem, meta: HarnessMeta?, showHub: Bool, discriminator: String?,
                             recipientCollisions: Set<String>, selected: Bool) -> some View {
        let sent = item.sent_by_me == true
        let sender = item.inboxSender
        let title = sent ? "To \(item.inboxDestination)" : sender
        let fullTitle = sent ? "To \(item.fullRecipient(disambiguating: recipientCollisions))" : sender
        let subtitle = [sent ? "" : item.inboxDestination, showHub ? item.hub : "", activityDateLabel(item.created_at)]
            .map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
        return HStack(alignment: .top, spacing: CitoTokens.Spacing.small) {
            CitoEntityIcon(iconPath: meta?.icon_path, title: sender, tint: meta?.tint, systemImage: meta?.sf_symbol, size: 20)
            VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
                HStack(spacing: CitoTokens.Spacing.tiny) {
                    if item.unread {
                        Circle().fill(CitoTokens.foreground(.accent))
                            .frame(width: 7, height: 7).accessibilityHidden(true)
                    }
                    HStack(spacing: CitoTokens.Spacing.tiny) {
                        Text(verbatim: title).font(CitoTokens.body.weight(item.unread ? .bold : .medium)).lineLimit(1)
                        if let discriminator {
                            Text(verbatim: "· \(discriminator)").font(CitoTokens.secondary)
                                .foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1)
                                .minimumScaleFactor(0.8).frame(maxWidth: 96, alignment: .leading)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                    }.accessibilityElement(children: .ignore)
                        .accessibilityLabel(item.unread ? "Unread, \(fullTitle)" : fullTitle)
                        .help(fullTitle)
                }
                Text(verbatim: subtitle).font(CitoTokens.tabular()).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(subtitle)
                InboxActivityExcerpt(source: .init(wrappedValue: item.message)).font(CitoTokens.body)
                if let reason = item.activityHeldReason {
                    CitoStatusPill(tone: .warning, text: "Held").help(reason).accessibilityLabel("Held: \(reason)")
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
        }.foregroundStyle(Color(nsColor: .labelColor))
            .padding(.vertical, CitoTokens.Spacing.small)
            .overlay(alignment: .bottom) { if !selected { hairline.allowsHitTesting(false) } }
    }

    private func beginRowCompose(_ item: ActivityItem) -> Bool {
        guard store.draft == nil, let command = store.activityPrimaryAction(for: item), command.enabled else { return false }
        beginCompose(item, action: command.action)
        return true
    }

    private func perform(_ menu: WorkspaceStore.ActivityMenu, _ action: WorkspaceStore.ActivityMenuAction) {
        store.performActivityMenu(menu.target, action: action, onCompose: focusActivityComposer) { id in
            detailsRow = id
            reading = true
        }
    }

    private func keyboardCommands(_ menu: WorkspaceStore.ActivityMenu) -> [KeyboardRowMenu.Command] {
        menu.commands.map { command in
            .init(title: command.action.title, enabled: command.enabled, separates: command.action == .remove) {
                perform(menu, command.action)
            }
        }
    }

    private func reader(_ item: ActivityItem) -> some View {
        InboxReader(store: store, app: app, copyFeedback: app.copyFeedback, item: item, compose: { action in
            beginCompose(item, action: action)
        }, details: Binding(get: { detailsRow == item.inboxRowID }, set: { detailsRow = $0 ? item.inboxRowID : nil }))
            .id(item.inboxRowID)
    }

    private func change(_ edit: (inout WorkspaceStore.Query) -> Void) {
        guard active else { return }
        var query = store.query
        edit(&query)
        store.changeQuery(query)
    }

}

/// Use custom row ink without replacing AppKit's selection, focus or scrolling.
private struct InboxListAppearance: NSViewRepresentable {
    final class Anchor: NSView {
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            guard window != nil, let scroll = enclosingScrollView, let table = scroll.documentView as? NSTableView else { return }
            table.selectionHighlightStyle = .none
            // An overlay scroller doesn't reserve an asymmetric gutter beside the row.
            scroll.scrollerStyle = .overlay
        }
    }

    func makeNSView(context: Context) -> Anchor { Anchor() }
    func updateNSView(_ view: Anchor, context: Context) {}
}

private extension ActivityItem {
    var inboxRowID: ActivityRowID { .init(self) }
}
