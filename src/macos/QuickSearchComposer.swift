import SwiftUI

/// The view presents the existing send intent; only WorkspaceStore may publish or reconcile it.
@MainActor
struct QuickSearchComposer: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    let draft: ComposerAttempts.Draft
    let browsingAway: Bool
    let windowHeight: CGFloat
    let onEscape: () -> Void
    @State private var editorWidth: CGFloat = 280

    private var lineLimit: Int { windowHeight < 270 ? 1 : (windowHeight < 330 ? 2 : 4) }
    private var address: String { store.composerDisplayTarget ?? draft.pin.target }
    private var sending: Bool { store.composerStatus == .sending }
    private var checking: Bool {
        store.composerStatus == .checkSendStatus || (store.composerStatus == .ready && store.sendProtectionDeadline != nil)
    }
    private var connected: Bool { app.hub(draft.pin.authority.hub)?.readiness == .connected }
    private var editable: Bool { !app.draftEditFenceActive && !sending && (!checking || store.sendProtectionExpired) }
    private var canSubmit: Bool {
        guard !app.draftEditFenceActive, connected, let live = store.draft, live.pin == draft.pin,
              !live.text.trimmedWhitespace.isEmpty else { return false }
        if checking { return !store.sendProtectionExpired }
        if case .retryable = store.composerStatus { return true }
        return store.composerStatus == .ready
    }

    var body: some View {
        TimelineView(.explicit([Date()] + (store.sendProtectionDeadline.map { [$0] } ?? []))) { _ in
            content
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            destinationBar
            ComposerField(editor: draft.pin.editor, text: Binding(get: { store.draft?.text ?? "" }, set: { text in
                guard store.draft?.pin == draft.pin, editable else { return }
                store.editComposer(text)
            }), isEditable: editable, onSubmit: submit, onCancel: onEscape)
            .frame(height: editorHeight(width: editorWidth))
            .background {
                GeometryReader { geometry in
                    Color.clear
                        .onAppear { editorWidth = geometry.size.width }
                        .onChange(of: geometry.size.width) { editorWidth = $0 }
                }
            }
            .overlay { Rectangle().strokeBorder(CitoTokens.border(.muted)).allowsHitTesting(false) }
            switch store.composerStatus {
            case .sending: HStack { ProgressView().controlSize(.small); Text("Sending…") }
            case .checkSendStatus: verificationDetail
            case .blocked(let detail), .retryable(let detail): Text(verbatim: detail).foregroundStyle(.primary).textSelection(.enabled)
            case .accepted: Text("Sent")
            case .ready:
                if checking { verificationDetail }
                else if !connected { Text("Hub unavailable").foregroundStyle(NativeSurfaceTokens.secondary) }
            }
            HStack(spacing: CitoTokens.Spacing.small) {
                Spacer(minLength: 0)
                Button(draft.pin.reply == nil ? "Close Draft" : "Cancel Reply", action: store.requestComposerDismissal)
                    .disabled(app.draftEditFenceActive || sending)
                Button(submitTitle, action: submit)
                    .buttonStyle(.borderedProminent)
                    .disabled(!canSubmit)
            }
        }
        .controlSize(lineLimit == 1 ? .small : .regular)
        .padding(lineLimit == 1 ? 5 : 8)
        .layoutPriority(1)
    }

    private var submitTitle: String {
        if checking { return "Check Send Status" }
        if case .retryable = store.composerStatus { return "Retry Send" }
        return "Send ↵"
    }

    private var verificationDetail: some View {
        Text(store.sendProtectionExpired ? "Send verification expired. Editing and sending may duplicate the message." : "Delivery is unconfirmed.")
            .foregroundStyle(NativeSurfaceTokens.secondary)
    }

    private var destinationBar: some View {
        HStack(alignment: .top, spacing: CitoTokens.Spacing.small) {
            ViewThatFits(in: .horizontal) {
                destination.fixedSize()
                ScrollView {
                    destination.frame(maxWidth: .infinity, alignment: .leading)
                }.frame(height: 36)
            }
            Spacer(minLength: 0)
            if browsingAway { CitoStatusPill(tone: .muted, text: "Pinned") }
        }
    }

    private var destination: some View {
        Text(verbatim: "To: \(address)").font(CitoTokens.secondary.monospaced())
            .textSelection(.enabled).help(address)
    }

    private func editorHeight(width: CGFloat) -> CGFloat {
        let font = ComposerField.font
        let line = ceil(font.ascender - font.descender + font.leading)
        let maxHeight = line * CGFloat(lineLimit)
        let bounds = (draft.text + " ").boundingRect(with: .init(width: max(1, width - 24), height: maxHeight),
            options: [.usesLineFragmentOrigin, .usesFontLeading], attributes: [.font: font])
        return min(maxHeight, max(line, ceil(bounds.height))) + 14
    }

    private func submit() {
        guard store.draft?.pin == draft.pin, canSubmit else { return }
        // A clicked button must not submit the previous model value while the IME owns marked text.
        guard (NSApp.keyWindow?.firstResponder as? NSTextInputClient)?.hasMarkedText() != true else { return }
        store.sendComposer()
    }
}

/// A publication can outlive its editor and still need local maintenance.
@MainActor
struct SendAdvisory: View {
    @ObservedObject var store: WorkspaceStore

    var body: some View {
        if let reference = store.lastSent, let advisory = reference.advisory {
            let banner = CitoBanner(tone: .warning, message: "Sent · \(reference.scopedID)\nMaintenance warning: \(advisory)",
                                    secondary: .init(title: "Dismiss", perform: { store.dismissSendAdvisory(reference) }))
            ViewThatFits(in: .vertical) {
                banner.fixedSize(horizontal: false, vertical: true)
                ScrollView { banner }
            }.frame(maxHeight: 104).padding(.horizontal, CitoTokens.Spacing.small)
        }
    }
}

@MainActor
struct QuickSearchHubMenu: View {
    let hubs: [Hub]
    let selected: String
    let select: (String) -> Void

    var body: some View {
        if hubs.count > 1 || !selected.isEmpty {
            Menu {
                Button { select("") } label: { choice("All Hubs", checked: selected.isEmpty) }
                ForEach(hubs, id: \.name) { hub in
                    Button { select(hub.name) } label: { choice(singleLineDisplayText(hub.name), checked: selected == hub.name) }
                }
            } label: {
                Text(verbatim: selected.isEmpty ? "All Hubs" : singleLineDisplayText(selected)).lineLimit(1)
            }
            .menuStyle(.borderlessButton)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityLabel("Hub filter")
        }
    }

    private func choice(_ title: String, checked: Bool) -> some View {
        Label { Text(verbatim: title) } icon: { if checked { Image(systemName: "checkmark") } }
    }
}
