import SwiftUI

/// The view presents the existing send intent; only WorkspaceStore may publish or reconcile it.
@MainActor
struct QuickSearchComposer: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore
    let draft: ComposerAttempts.Draft
    let browsingAway: Bool
    let windowHeight: CGFloat
    var focusRequest: UUID? = nil
    var directoryRecipient: String? = nil
    let onEscape: () -> Void
    @State private var editorWidth: CGFloat = 280

    private var lineLimit: Int { windowHeight < 270 ? 1 : (windowHeight < 330 ? 2 : 4) }
    private var cancelTitle: String {
        switch draft.pin.origin {
        case .directory: "Close Draft"
        case .reply: "Cancel Reply"
        case .followUp: "Cancel"
        }
    }
    private var destinationPrefix: String {
        switch draft.pin.origin {
        case .directory, .reply: "To:"
        case .followUp: "Follow up to"
        }
    }
    private var address: String { store.composerDisplayTarget ?? draft.pin.target }
    private var sending: Bool { store.composerStatus == .sending }
    private var verificationNotice: String? { store.composerVerificationNotice }
    private var connected: Bool { app.hub(draft.pin.authority.hub)?.readiness == .connected }
    private var editable: Bool {
        store.draft?.pin == draft.pin && !app.draftEditFenceActive && !sending && (verificationNotice == nil || store.sendProtectionExpired)
    }
    private var canSubmit: Bool {
        guard !app.draftEditFenceActive, connected, verificationNotice == nil,
              let live = store.draft, live.pin == draft.pin, !live.text.trimmedWhitespace.isEmpty else { return false }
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
            ComposerField(editor: draft.pin.editor, text: Binding(get: {
                guard let live = store.draft, live.pin == draft.pin else { return "" }
                return live.text
            }, set: { text in
                guard store.draft?.pin == draft.pin, editable else { return }
                store.editComposer(text)
            }), isEditable: editable, onSubmit: submit, onCancel: onEscape)
            .frame(height: editorHeight(width: editorWidth))
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { editorWidth = $0 }
            .overlay {
                RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
                    .strokeBorder(CitoTokens.border(.muted), lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false)
            }
            .background { ComposerFocus(editor: draft.pin.editor, request: focusRequest) }
            status
            if let note = store.composerVisibilityNotice {
                WorkspaceWarningStrip(symbol: "lock", message: note.message, action: note.canSetEveryone
                    ? .init(title: "Set Everyone", perform: { store.setComposerVisibilityEveryone(note) }) : nil,
                    disabled: !editable)
            }
            actionBar
        }
        .controlSize(draft.pin.origin.mode == .activity || lineLimit == 1 ? .small : .regular)
        .padding(lineLimit == 1 ? CitoTokens.Spacing.tiny : CitoTokens.Spacing.small)
        .background(Color(nsColor: draft.pin.origin.mode == .activity ? CitoPalette.inset : CitoPalette.card))
        .layoutPriority(1)
    }

    private var actionBar: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            if editable, connected, store.composerStatus == .ready, verificationNotice == nil {
                ViewThatFits(in: .horizontal) {
                    Text("Return sends · ⇧↵ newline").fixedSize()
                    Text("↵ sends · ⇧↵ line").fixedSize()
                    EmptyView()
                }
                .font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
                .accessibilityLabel("Return sends. Shift-Return inserts a newline.")
            }
            Spacer(minLength: 0)
            HStack(spacing: CitoTokens.Spacing.small) {
                Button(cancelTitle, action: store.requestComposerDismissal)
                    .buttonStyle(CitoGhostActionStyle()).disabled(app.draftEditFenceActive || sending)
                Button(action: submit) {
                    HStack(spacing: CitoTokens.Spacing.tiny) {
                        Text(submitTitle)
                        Text("⌘↵").font(CitoTokens.tabular()).accessibilityHidden(true)
                    }
                }.keyboardShortcut(.return, modifiers: .command)
                    .buttonStyle(CitoPrimaryActionStyle()).disabled(!canSubmit)
            }.layoutPriority(1)
        }
    }

    private var submitTitle: String {
        if case .retryable = store.composerStatus { return "Retry Send" }
        return "Send"
    }

    @ViewBuilder private var status: some View {
        if let verificationNotice {
            statusDetail(verificationNotice)
        } else {
            switch store.composerStatus {
            case .sending: HStack { ProgressView().controlSize(.small); Text("Sending…") }
            case .blocked(let detail), .retryable(let detail): statusDetail(detail)
            case .accepted: Text("Sent")
            case .ready:
                if !connected { Text("Hub unavailable").foregroundStyle(CitoTokens.foreground(.muted)) }
            case .checkSendStatus: EmptyView()
            }
        }
    }

    private func statusDetail(_ detail: String) -> some View {
        let label = Text(verbatim: detail).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
            .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
        return ViewThatFits(in: .vertical) {
            label.fixedSize(horizontal: false, vertical: true)
            ScrollView { label }.frame(height: 36)
        }.frame(maxHeight: 36, alignment: .topLeading).fixedSize(horizontal: false, vertical: true)
    }

    private var destinationBar: some View {
        let directory = draft.pin.origin == .directory
        let label = directory ? directoryRecipient ?? "Session" : address
        let prefix = Text(verbatim: destinationPrefix).font(CitoTokens.secondary)
            .foregroundColor(CitoTokens.foreground(.muted))
        let targetFont: Font = switch draft.pin.origin {
        case .directory: CitoTokens.body.weight(.semibold)
        case .reply: CitoTokens.opaqueValue
        case .followUp: CitoTokens.secondary.weight(.medium)
        }
        let target = Text(verbatim: label).font(targetFont)
        return VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            HStack(spacing: CitoTokens.Spacing.small) {
                destinationLine(Text("\(prefix) \(target)"), help: "\(destinationPrefix) \(label)")
                if browsingAway {
                    let shape = Capsule(style: .circular)
                    Text("Draft target").font(CitoTokens.meta.weight(.semibold))
                        .foregroundStyle(CitoTokens.foreground(.muted))
                        .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
                        .background(CitoTokens.background(.muted), in: shape)
                        .overlay { shape.strokeBorder(CitoTokens.border(.muted), lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
                        .fixedSize()
                }
            }
            if directory && browsingAway {
                destinationLine(Text(verbatim: address).font(CitoTokens.opaqueValue)
                    .foregroundColor(CitoTokens.foreground(.muted)), help: address)
                    .padding(.leading, CitoTokens.Spacing.page)
            }
        }
    }

    private func destinationLine(_ text: Text, help: String) -> some View {
        let line = text.textSelection(.enabled).help(help).fixedSize()
        return ViewThatFits(in: .horizontal) {
            line
            ScrollView(.horizontal) { line }.frame(height: 20)
        }.frame(maxWidth: .infinity, alignment: .leading)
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
        submit(responder: NSApp.keyWindow?.firstResponder as? NSTextInputClient)
    }

    func submit(responder: NSTextInputClient?) {
        // A clicked button must not submit the previous model value while the IME owns marked text.
        guard canSubmit, responder?.hasMarkedText() != true else { return }
        store.sendComposer()
    }
}

/// Delivers an explicit focus request without recreating the native text view or touching its undo stack.
private struct ComposerFocus: NSViewRepresentable {
    let editor: UUID
    let request: UUID?

    final class Anchor: NSView {
        struct FocusIntent: Equatable {
            let editor: UUID
            let request: UUID
        }
        var intent: FocusIntent?
    }

    func makeNSView(context: Context) -> Anchor { Anchor(frame: .zero) }

    func updateNSView(_ anchor: Anchor, context: Context) {
        let intent = request.map { Anchor.FocusIntent(editor: editor, request: $0) }
        guard intent != anchor.intent else { return }
        anchor.intent = intent
        guard let intent else { return }
        DispatchQueue.main.async { [weak anchor] in
            guard let anchor, anchor.intent == intent, let window = anchor.window, window.attachedSheet == nil,
                  (window.firstResponder as? NSTextInputClient)?.hasMarkedText() != true,
                  let content = window.contentView, let field = textView(in: content), field.isEditable else { return }
            window.makeFirstResponder(field)
        }
    }

    private func textView(in view: NSView) -> ComposerField.TextView? {
        if let field = view as? ComposerField.TextView, field.editor == editor { return field }
        return view.subviews.lazy.compactMap(textView).first
    }
}

@MainActor
struct WorkspaceAuthRecoveryStrip: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var settings: SettingsStore
    let disabled: Bool

    var body: some View {
        if let banner = store.authRecoveryBanner {
            WorkspaceWarningStrip(symbol: "exclamationmark.triangle", message: banner.message,
                                  action: .init(title: banner.action.title(in: settings), perform: { store.recoverAuthentication(banner) }),
                                  disabled: disabled)
                .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
        }
    }
}

private struct WorkspaceWarningStrip: View {
    let symbol: String
    let message: String
    let action: CitoBanner.Action?
    let disabled: Bool

    var body: some View {
        let palette = CitoTokens.palette(.warning)
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
        HStack(alignment: .center, spacing: CitoTokens.Spacing.small) {
            Image(systemName: symbol).accessibilityHidden(true)
            Text(verbatim: message).frame(maxWidth: .infinity, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
            if let action {
                Button(action.title, action: action.perform)
                    .buttonStyle(WarningStripActionStyle()).fixedSize().disabled(disabled)
            }
        }.font(CitoTokens.secondary).foregroundStyle(palette.foreground).controlSize(.small)
            .padding(CitoTokens.Spacing.small).background(palette.background, in: shape)
            .overlay { shape.strokeBorder(palette.border, lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
    }
}

private struct WarningStripActionStyle: ButtonStyle {
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        let palette = CitoTokens.palette(.warning)
        let shape = RoundedRectangle(cornerRadius: CitoTokens.Radius.field)
        return configuration.label.font(CitoTokens.secondary.weight(.semibold))
            .padding(.horizontal, CitoTokens.Spacing.small).padding(.vertical, CitoTokens.Spacing.tiny)
            .foregroundStyle(palette.foreground)
            .background(palette.foreground.opacity(configuration.isPressed ? 0.20 : 0.08), in: shape)
            .overlay { shape.strokeBorder(palette.border, lineWidth: CitoTokens.strokeWidth).allowsHitTesting(false) }
            .contentShape(Rectangle())
            .opacity(enabled ? 1 : 0.55)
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
struct WorkspaceFilterMenu<Value: Hashable>: View {
    let model: CitoFilterMenuModel<Value>
    let selected: Value
    let accessibilityTitle: String
    var unlistedTitle: String? = nil
    var compressTitle = false
    let select: (Value) -> Void

    var isActive: Bool { selected != model.reset.id }

    private var title: String {
        guard isActive else { return model.reset.title }
        return model.sections.lazy.flatMap(\.choices).first { $0.id == selected }?.title
            ?? unlistedTitle ?? model.reset.title
    }

    var body: some View {
        let sections = model.sections.filter { !$0.choices.isEmpty }
        Group {
            if sections.contains(where: { $0.title != nil }) {
                CitoSectionedFilterMenu(title: title, accessibilityTitle: accessibilityTitle, isActive: isActive,
                                        reset: model.reset, sections: sections, selected: selected, select: select)
                    .background(isActive ? CitoTokens.background(.accent) : .clear,
                                in: RoundedRectangle(cornerRadius: CitoTokens.Radius.field))
            } else {
                CitoFilterMenu(title: title, accessibilityTitle: accessibilityTitle, isActive: isActive,
                               showsActiveBackground: true) {
                    choice(model.reset)
                    ForEach(Array(sections.enumerated()), id: \.offset) { _, section in
                        Divider()
                        ForEach(section.choices, content: choice)
                    }
                }
            }
        }
        .fixedSize(horizontal: !isActive && !compressTitle, vertical: true)
        // Preserve the native title's width budget inside the padded pill.
        .frame(maxWidth: isActive ? 124 + 2 * CitoTokens.Spacing.tiny : nil)
        .help(title)
    }

    private func choice(_ choice: CitoFilterMenuModel<Value>.Choice) -> some View {
        Button { select(choice.id) } label: {
            Label { Text(verbatim: choice.title) } icon: {
                if selected == choice.id { Image(systemName: "checkmark") }
            }
        }
    }
}
