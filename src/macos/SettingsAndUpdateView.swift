import SwiftUI

@MainActor
struct SettingsAndUpdateView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let openUpdates: () -> Void

    var body: some View {
        Form {
            Picker("Settings", selection: Binding(get: { store.tab }, set: { store.open(tab: $0) })) {
                ForEach(SettingsStore.Tab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            if let error = store.error { Text(error) }
            Button(app.candidate.map { "Update Available: \($0.versionLabel)" } ?? "Software Update…", action: openUpdates)
        }
        .formStyle(.grouped)
    }
}

@MainActor
struct UpdateSheetView: View {
    @ObservedObject var store: SettingsStore
    @ObservedObject var app: AppStore
    let close: () -> Void

    var body: some View {
        Form {
            if let update = app.update {
                Text("Installed: v\(update.current_version)")
                if let candidate = app.candidate { Text("Available: \(candidate.versionLabel)") }
                if let error = update.error { Text(error) }
            }
            switch store.updateOwnership {
            case .homebrewManaged: Text("Updates are managed by Homebrew.")
            case .standaloneManaged: Button("Check for Updates", action: store.checkForUpdates)
            case .unmanaged: Text("This installation does not support automatic updates.")
            }
            Button("Done", action: close).keyboardShortcut(.cancelAction)
        }
        .formStyle(.grouped)
        .frame(width: 420, height: 270)
    }
}
