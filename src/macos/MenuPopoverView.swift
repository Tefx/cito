import SwiftUI

@MainActor
struct MenuPopoverView: View {
    @ObservedObject var store: MenuStore
    let openDirectory: () -> Void
    let openInbox: () -> Void
    let openSettings: () -> Void
    let quit: () -> Void

    var body: some View {
        VStack(alignment: .leading) {
            Text("Cito").font(.headline)
            HStack {
                Button("Directory", action: openDirectory)
                Button("Inbox", action: openInbox)
                Spacer()
                Button("Settings", action: openSettings)
            }
            Divider()
            Text(store.currentHub?.name ?? "Waiting for Cito…")
            Button("Quit Cito", action: quit)
        }
        .padding()
    }
}
