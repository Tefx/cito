import SwiftUI

@MainActor
struct InboxView: View {
    @ObservedObject var store: WorkspaceStore
    @ObservedObject var app: AppStore

    var body: some View {
        VStack(alignment: .leading) {
            Text("Inbox").font(.title2)
            if let unread = store.unreadCount { Text("Unread across all Hubs: \(unread)") }
            if !app.pendingApprovals.isEmpty { Text("Pending approvals: \(app.pendingApprovals.count)") }
            Spacer()
        }
        .padding()
    }
}
