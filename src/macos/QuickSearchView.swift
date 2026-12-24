import SwiftUI

@MainActor
struct QuickSearchView: View {
    @ObservedObject var store: WorkspaceStore
    let copyAddress: (RemotePeer) -> Void
    let close: () -> Void
    @FocusState private var searches: Bool

    init(store: WorkspaceStore, copyAddress: @escaping (RemotePeer) -> Void, close: @escaping () -> Void) {
        self.store = store
        self.copyAddress = copyAddress
        self.close = close
    }

    var body: some View {
        VStack(alignment: .leading) {
            TextField("Search Directory", text: Binding(get: { store.query.text.wrappedValue }, set: { text in
                var query = store.query
                query.text = .init(wrappedValue: text)
                query.mode = .directory
                store.changeQuery(query)
            }))
            .focused($searches)
            .onAppear { searches = true }
            .onChange(of: store.searchFocusRevision) { _ in searches = true }
            if store.queryPending { ProgressView("Searching…") }
            if let error = store.error { Text(error) }
            if let first = store.visiblePeers.first {
                Button("Copy Address") { copyAddress(first) }.help(first.directoryCopyAddress)
            }
            Spacer()
        }
        .padding()
        .defaultFocus($searches, true)
        .onExitCommand(perform: close)
    }
}
