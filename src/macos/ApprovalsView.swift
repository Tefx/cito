import SwiftUI

@MainActor
struct ApprovalsView: View {
    @ObservedObject var app: AppStore
    let hub: String
    let selected: ManagementApproval.ID?
    let heightLimit: CGFloat
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorScheme) private var colorScheme
    @State private var expanded: Bool?

    private var offers: [ManagementApproval] { app.approvals.offers.filter(inScope) }
    private var recent: [ManagementApproval] { app.approvals.recent.filter(inScope) }

    var body: some View {
        let cards = offers + recent
        if !cards.isEmpty {
            let pending = Dictionary(app.approvalCards.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            let urgent = offers.contains { pending[$0.id]?.urgent == true }
            DisclosureGroup(isExpanded: Binding(get: { expanded ?? (heightLimit >= 100 || selected != nil) }, set: { expanded = $0 })) {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 8) {
                            ForEach(cards, id: \.id) { offer in
                                card(offer, pending: pending[offer.id]).id(offer.id)
                            }
                        }.padding(2)
                    }
                    .scrollIndicators(.visible)
                    .frame(maxHeight: heightLimit)
                    .onAppear { if let selected { proxy.scrollTo(selected, anchor: .top) } }
                    .onChange(of: selected) { id in if let id { proxy.scrollTo(id, anchor: .top) } }
                }
            } label: {
                HStack {
                    Text("Management Approvals").font(.headline).accessibilityAddTraits(.isHeader)
                    Spacer(minLength: 0)
                    if urgent { Label("Urgent", systemImage: "exclamationmark.triangle.fill").font(.caption.weight(.semibold)) }
                }
            }
            .onChange(of: selected) { id in if id != nil { expanded = true } }
            .padding(.horizontal, 10).padding(.vertical, 6)
            Divider()
        }
    }

    private func inScope(_ approval: ManagementApproval) -> Bool { hub.isEmpty || hub == approval.hub }

    private func card(_ approval: ManagementApproval, pending: AppStore.ApprovalCard?) -> some View {
        let model = pending ?? AppStore.ApprovalCard(approval: approval, urgent: false)
        let outline: Color = model.urgent
            ? (colorScheme == .dark ? Color(red: 1, green: 0.67, blue: 0.7) : NativeSurfaceTokens.urgentBackground)
            : Color.secondary
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline) {
                metadata("Hub", approval.hub).font(.subheadline.weight(.semibold))
                Spacer(minLength: 4)
                status(approval, urgent: model.urgent)
            }
            if let requester = model.requester, !requester.isEmpty { metadata("Requester", requester) }
            if let id = approval.requester_listener_id { metadata("Requester ID", id) }
            if let id = approval.requester_host_id { metadata("Requester device", id) }
            switch approval.target {
            case .node(let listener, _): metadata("Session", listener)
            case .attachment(let listener, let device, _):
                metadata("Session", listener)
                metadata("Device", device)
            case .device(let device, _, _): metadata("Device", device)
            }
            if case .node(_, .rename(let title)) = approval.command { metadata("New title", title) }
            Text(verbatim: singleLineDisplayText(model.consequence))
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if approval.settlement.decision_status == .pending, approval.settlement.expiresAt > app.approvalClock {
                ViewThatFits(in: .horizontal) {
                    HStack { decisions(approval) }.fixedSize(horizontal: true, vertical: false)
                    VStack(alignment: .leading) { decisions(approval) }
                }.disabled(pending == nil || app.draftEditFenceActive || app.hub(approval.hub)?.can_manage_trust != true)
            }
            if let note = model.untrustedNote, !note.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Label("Untrusted note", systemImage: "exclamationmark.bubble").font(.caption.weight(.semibold))
                    Text(verbatim: note).fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
                }
                .padding(7).frame(maxWidth: .infinity, alignment: .leading)
                .background(NativeSurfaceTokens.opaqueSurface, in: RoundedRectangle(cornerRadius: 5))
                .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(Color.secondary))
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(NativeSurfaceTokens.background(reduceTransparency: reduceTransparency), in: RoundedRectangle(cornerRadius: 7))
        .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(outline, lineWidth: model.urgent ? 2 : 1))
    }

    private func metadata(_ label: String, _ raw: String) -> some View {
        let value = "\(label): \(singleLineDisplayText(raw))"
        return Text(verbatim: value).lineLimit(1).help(value).textSelection(.enabled)
    }

    @ViewBuilder private func status(_ approval: ManagementApproval, urgent: Bool) -> some View {
        switch approval.settlement.decision_status {
        case .pending:
            let remaining = max(0, ceil(approval.settlement.expiresAt.timeIntervalSince(app.approvalClock)))
            if remaining == 0 {
                Text("Expired").font(.caption.weight(.semibold))
            } else {
                let seconds = Int(remaining)
                let time = String(format: "%d:%02d", seconds / 60, seconds % 60)
                if urgent {
                    Label("Urgent · \(time)", systemImage: "exclamationmark.triangle.fill")
                        .font(.caption.weight(.semibold)).monospacedDigit()
                        .padding(.horizontal, 6).padding(.vertical, 3)
                        .foregroundStyle(NativeSurfaceTokens.urgentForeground)
                        .background(NativeSurfaceTokens.urgentBackground, in: Capsule())
                        .overlay(Capsule().strokeBorder(NativeSurfaceTokens.urgentForeground))
                } else {
                    Text("Expires in \(time)").font(.caption).monospacedDigit().foregroundStyle(.secondary)
                }
            }
        case .approved:
            Text(approval.settlement.grant_status == .granted ? "Approved & Trusted" : "Approved").font(.caption.weight(.semibold))
        case .denied: Text("Denied").font(.caption.weight(.semibold))
        case .expired: Text("Expired").font(.caption.weight(.semibold))
        case .notRequired: Text("No approval required").font(.caption.weight(.semibold))
        }
    }

    @ViewBuilder private func decisions(_ approval: ManagementApproval) -> some View {
        Button("Deny", role: .destructive) { app.decideApproval(approval, decision: .deny) }
        Button("Approve Once") { app.decideApproval(approval, decision: .approve) }
        Button("Approve & Trust") { app.decideApproval(approval, decision: .trust) }
    }
}
