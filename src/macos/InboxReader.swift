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
    let item: ActivityItem
    let reply: () -> Void
    @State private var details = false

    private var source: String { store.selectedMessageBody ?? item.message }
    private var preview: Bool { item.message_truncated == true && store.selectedMessageBody == nil }
    private var hasSnapshot: Bool { store.activity?.activity_snapshot?.isEmpty == false }
    private var canAct: Bool { !store.queryPending && store.selectedActivity == WorkspaceStore.ActivityRowID(item) }
    private var canCopy: Bool { canAct && (item.message_truncated != true || hasSnapshot) }
    private func copyRaw() { store.copyMessage(item) }
    private var replyDraft: ComposerAttempts.Draft? {
        guard let draft = store.draft, draft.pin.reply == item.activityIdentity else { return nil }
        return draft
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            header
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 4) { actions }.fixedSize(horizontal: true, vertical: false)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 4) { readActions }
                    HStack(spacing: 4) { messageActions }
                }
            }.controlSize(.small)
            if details {
                detailView
            } else {
                if preview { Text("Message preview").font(.caption.weight(.semibold)).foregroundStyle(NativeSurfaceTokens.secondary) }
                SelectableAttributedText(source: source, truncated: preview, canCopyRaw: canCopy, onCopyRaw: copyRaw)
                    .frame(maxWidth: .infinity, minHeight: 44, maxHeight: .infinity)
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack {
                let sender = singleLineDisplayText(item.readerSender)
                Text(verbatim: sender).font(.headline).lineLimit(1).help(sender)
                if let reason = item.activityHeldReason {
                    Label("Held", systemImage: "pause.fill").font(.caption.weight(.semibold))
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .overlay(Capsule().strokeBorder(NativeSurfaceTokens.secondary))
                        .help(reason).accessibilityHint(reason)
                }
                Spacer(minLength: 0)
            }
            let route = "To: \(singleLineDisplayText(item.readerDestination)) · \(singleLineDisplayText(activityDateLabel(item.created_at)))"
            Text(verbatim: route).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(route)
            if let parent = item.reply_preview, !parent.isEmpty {
                let summary = "In reply to: \(singleLineDisplayText(parent))"
                Text(verbatim: summary).font(.caption).foregroundStyle(NativeSurfaceTokens.secondary).lineLimit(1).help(summary)
            }
        }
    }

    @ViewBuilder private var actions: some View { readActions; messageActions }

    @ViewBuilder private var readActions: some View {
        if item.isIncomingHuman && replyDraft == nil {
            Button("Reply…", action: reply)
                .keyboardShortcut(.return, modifiers: .shift)
                .disabled(!canAct || item.replyTarget == nil || app.draftEditFenceActive)
                .help(item.replyUnavailable ? "The sender is not available for replies." : "Reply to this message")
        }
        if item.isUnreadHuman {
            Button("Mark Read") { store.markRead(item) }.disabled(!canAct || item.unreadAcknowledgement == nil)
        }
        Button(item.isUnreadHuman ? "Remove…" : "Remove", role: .destructive) { store.removeMessage(item) }
            .foregroundStyle(.primary).searchFieldOutline().disabled(!canAct || !hasSnapshot)
            .help("Remove this message from local history")
    }

    @ViewBuilder private var messageActions: some View {
        Button("Copy", action: copyRaw)
            .disabled(!canCopy)
            .help("Copy the original message without Markdown formatting")
        Button(details ? "Back to Message" : "Details…") { details.toggle() }
        if preview {
            Button("Load Original") { store.loadMessageBody(item) }.disabled(!canAct || !hasSnapshot)
        }
    }

    private var detailView: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 4) {
                metadata("Hub", item.hub)
                metadata("Signal ID", item.signal_id)
                if let seq = item.seq { metadata("Sequence", String(seq)) }
                metadata("From", item.from_scoped_id ?? item.readerSender)
                metadata("To", item.target_display_address ?? item.target_scoped_id ?? item.readerDestination)
                if let id = item.target_scoped_id, id != item.target_display_address { metadata("Target ID", id) }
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
