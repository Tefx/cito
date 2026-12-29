import SwiftUI

struct HowCitoWorksView: View {
    static let width: CGFloat = 520
    static let menuTitle = "How Cito Works…"
    let close: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            Text("How Cito Works").font(CitoTokens.question)
                .accessibilityAddTraits(.isHeader)
            diagram
            Grid(alignment: .topLeading, horizontalSpacing: CitoTokens.Spacing.small, verticalSpacing: CitoTokens.Spacing.small) {
                GridRow {
                    topic("Auto vs Pin", "Auto listens to new local sessions. Pin keeps a session listening when Auto is off.")
                    topic("Quick Search ⌘K", "Press ⌘K in Cito to find people and sessions, copy addresses, or send a message.")
                }
                GridRow {
                    topic("Local vs Cloud MCP", "Set up apps on this Mac in Agent Apps. For apps elsewhere, use a Hub’s Remote MCP URL.")
                    topic("Incoming Message Safety", "Warn Agents flags unverified senders. Agent Management sets who can change sessions.")
                }
            }
            CitoTokens.Hairline()
            topic("Visibility (Only Me vs Everyone)",
                  "On team sign-in Hubs, Everyone lets teammates find you and start chats. Only Me hides you from the directory. Where supported, people you message can reply in-thread for up to 7 days.", wide: true)
            CitoActionBar(verticalPadding: 0) {
                Button("Done", action: close).keyboardShortcut(.defaultAction)
                    .buttonStyle(CitoPrimaryActionStyle())
            }
        }
        .padding(CitoTokens.Spacing.page)
        .frame(width: Self.width)
        .fixedSize(horizontal: false, vertical: true)
        .settingsSheetChrome()
        .onExitCommand(perform: close)
    }

    private var diagram: some View {
        HStack(spacing: CitoTokens.Spacing.small) {
            node("Your Devices & Cloud MCP", icon: "laptopcomputer")
            arrow
            node("Hub", icon: "point.3.connected.trianglepath.dotted")
            arrow
            node("Your Inbox", icon: "tray")
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Your Devices and Cloud MCP connect through a Hub to Your Inbox.")
    }

    private var arrow: some View {
        Image(systemName: "arrow.right").foregroundStyle(CitoTokens.foreground(.muted))
    }

    private func node(_ title: String, icon: String) -> some View {
        VStack(spacing: CitoTokens.Spacing.tiny) {
            Image(systemName: icon).font(.system(size: CitoTokens.primaryTextSize, weight: .medium))
            Text(verbatim: title).font(CitoTokens.secondary.weight(.semibold))
        }
        .foregroundStyle(CitoTokens.foreground(.accent))
        .multilineTextAlignment(.center)
        .padding(.vertical, CitoTokens.Spacing.small)
        .frame(maxWidth: .infinity, minHeight: 56)
        .background(CitoTokens.background(.accent), in: RoundedRectangle(cornerRadius: CitoTokens.Radius.card))
    }

    private func topic(_ title: String, _ detail: String, wide: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: CitoTokens.Spacing.tiny) {
            Text(verbatim: title).font(CitoTokens.body.weight(.semibold)).accessibilityAddTraits(.isHeader)
            Text(verbatim: detail).font(CitoTokens.secondary).foregroundStyle(CitoTokens.foreground(.muted))
        }
        .fixedSize(horizontal: false, vertical: true)
        .frame(width: wide ? Self.width - 2 * CitoTokens.Spacing.page :
               (Self.width - 2 * CitoTokens.Spacing.page - CitoTokens.Spacing.small) / 2, alignment: .leading)
    }
}
