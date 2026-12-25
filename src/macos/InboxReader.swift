import SwiftUI

struct InboxActivityExcerpt: View {
    let source: OpaqueString
    @State private var excerpt = ActivityExcerpt()
    @State private var display = ""

    var body: some View {
        Text(verbatim: display).lineLimit(2)
            .onAppear { display = excerpt.display(source.wrappedValue) }
            .onChange(of: source) { value in display = excerpt.display(value.wrappedValue) }
    }
}

@MainActor
struct InboxReader: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    @ObservedObject var copyFeedback: CopyFeedback
    let item: ActivityItem
    let reply: () -> Void
    @Binding var details: Bool

    private var source: String { store.selectedMessageBody ?? item.message }
    private var preview: Bool { item.message_truncated == true && store.selectedMessageBody == nil }
    private var hasSnapshot: Bool { store.hasActivitySnapshot }
    private var canAct: Bool { !store.queryPending && store.selectedActivity == WorkspaceStore.ActivityRowID(item) }
    private var canCopy: Bool { store.canCopyMessage(item) }
    private var copyResult: CopyFeedback.Result? {
        guard store.readerFailure == nil, !store.copyingOriginal else { return nil }
        let key: CopyFeedbackKey = WorkspaceStore.messageCopyKey(.init(item))
        return copyFeedback.result(for: key)
    }
    private func copyRaw() { store.copyMessage(item) }
    private var replyDraft: ComposerAttempts.Draft? {
        guard let draft = store.draft, draft.pin.reply == item.activityIdentity else { return nil }
        return draft
    }

    var body: some View {
        let eagerTarget = store.eagerBodyTarget(for: item)
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            header
            actions.controlSize(.small)
            if let failure = store.readerFailure {
                let retry = failure.action == .loadOriginal
                    ? CitoBanner.Action(title: "Retry Load Original") { store.loadMessageBody(item) }
                    : CitoBanner.Action(title: "Retry Copy", perform: copyRaw)
                CitoBanner(tone: .warning, message: failure.message, primary: canAct && hasSnapshot ? retry : nil)
            } else if copyResult == .failed {
                Text(preview ? "Could not write to the clipboard. Copy again or load the original to select it manually."
                     : "Could not copy. Select the original text in Details to copy it manually.")
                    .font(CitoTokens.meta).foregroundStyle(NativeSurfaceTokens.secondary)
            }
            if let reason = item.activityHeldReason {
                CitoBanner(tone: .warning, message: "Held: \(reason). Check the destination before requesting a resend.")
                    .fixedSize(horizontal: false, vertical: true)
            }
            if details {
                detailView
            } else {
                if preview { Text("Message preview").font(.caption.weight(.semibold)).foregroundStyle(NativeSurfaceTokens.secondary) }
                SelectableAttributedText(source: source, truncated: preview, canCopyRaw: canCopy, onCopyRaw: copyRaw)
                    .frame(maxWidth: .infinity, minHeight: 44, maxHeight: .infinity)
            }
        }
        .padding(CitoTokens.Spacing.small)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onAppear { store.loadVisibleMessageBody(eagerTarget) }
        .onChange(of: eagerTarget) { store.loadVisibleMessageBody($0) }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            let route = "\(singleLineDisplayText(item.readerSender)) → \(singleLineDisplayText(item.readerDestination))"
            Text(verbatim: route).font(CitoTokens.title).lineLimit(2).help(route)
                .accessibilityAddTraits(.isHeader)
            let context = [store.query.hub.isEmpty ? item.hub : "", item.from_host_name, activityDateLabel(item.created_at)]
                .map(singleLineDisplayText).filter { !$0.isEmpty }.joined(separator: " · ")
            metadataLine(context)
            if let parent = item.reply_preview, !parent.isEmpty { metadataLine("In reply to: \(singleLineDisplayText(parent))") }
        }
    }

    private func metadataLine(_ value: String) -> some View {
        Text(verbatim: value).font(CitoTokens.tabular(CitoTokens.secondary))
            .foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(value)
    }

    private var actions: some View {
        CitoActionBar(leading: {
            HStack(spacing: CitoTokens.Spacing.tiny) {
                ViewThatFits(in: .horizontal) {
                    secondaryActions(compact: false).fixedSize(horizontal: true, vertical: false)
                    secondaryActions(compact: true)
                }
                CitoOverflowMenu(label: "Message actions") {
                    Button(details ? "Back to Message" : "Details…") { details.toggle() }
                        .disabled(!details && !canAct)
                    if preview {
                        Button("Load Original") { store.loadMessageBody(item) }.disabled(!canAct || !hasSnapshot || store.loadingOriginal)
                    }
                    Divider()
                    Button("Remove…", role: .destructive) { store.removeMessage(item) }.disabled(!store.canRemove(item))
                }.help("Message actions")
            }
        }, trailing: {
            if item.isIncomingHuman && replyDraft == nil {
                Button("Reply", action: reply).buttonStyle(.borderedProminent)
                    .keyboardShortcut(.return, modifiers: .shift)
                    .disabled(!canAct || !store.canReply(item))
                    .help(item.replyUnavailable ? "The sender is not available for replies." : "Reply to this message")
            }
        })
    }

    private func secondaryActions(compact: Bool) -> some View {
        HStack(spacing: CitoTokens.Spacing.tiny) {
            if store.loadingOriginal {
                ProgressView().controlSize(.small).accessibilityLabel("Loading original")
            }
            if item.isUnreadHuman {
                if store.markReadPending(item) {
                    ProgressView().controlSize(.small).accessibilityLabel("Marking message read")
                } else {
                    Button { store.markRead(item) } label: { actionLabel("Mark Read", symbol: "envelope.open", compact: compact) }
                        .disabled(!store.canMarkRead(item))
                        .help(store.isRemoving(item) ? "Removing this message…" : "Mark this message read")
                }
            }
            if store.copyingOriginal {
                ProgressView().controlSize(.small).accessibilityLabel("Copying original")
            } else {
                Button(action: copyRaw) {
                    actionLabel(copyResult == .copied ? "Copied" : "Copy", symbol: copyResult == .copied ? "checkmark" : "doc.on.doc", compact: compact)
                }.disabled(!canCopy).help("Copy the original message without Markdown formatting")
            }
        }
    }

    @ViewBuilder private func actionLabel(_ title: String, symbol: String, compact: Bool) -> some View {
        if compact { Label(title, systemImage: symbol).labelStyle(.iconOnly) }
        else { Text(verbatim: title) }
    }

    private var detailView: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                metadata("Hub", item.hub)
                metadata("Signal ID", item.signal_id)
                if let seq = item.seq { metadata("Sequence", String(seq)) }
                metadata("From", item.from_scoped_id ?? item.readerSender)
                let destination = item.target_display_address.flatMap { $0.isEmpty ? nil : $0 }
                    ?? item.target_scoped_id ?? item.readerDestination
                metadata("To", destination)
                if let id = item.target_scoped_id, !id.isEmpty, !id.utf8.elementsEqual(destination.utf8) {
                    metadata("Target ID", id)
                }
                if !item.from_host_name.isEmpty { metadata("From device", item.from_host_name) }
                metadata("Time", item.created_at)
                if let parent = item.in_reply_to { metadata("Parent", parent.wrappedValue) }
                if let reason = item.activityHeldReason { metadata("Held", reason) }
                Divider()
                Text(preview ? "Message preview" : "Original").font(.headline)
                Text(verbatim: source).font(.system(.body, design: .monospaced))
            }
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
        }.frame(minHeight: 44, maxHeight: .infinity)
    }

    private func metadata(_ label: String, _ value: String) -> some View {
        Text(verbatim: "\(label): \(singleLineDisplayText(value))")
    }
}
