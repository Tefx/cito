import AppKit
import Darwin

signal(SIGPIPE, SIG_IGN)
let invocation = URL(fileURLWithPath: CommandLine.arguments[0])
let executable = invocation.resolvingSymlinksInPath()
let arguments = CommandLine.arguments.dropFirst()

// Keep the flat helper alias for existing daemon and release consumers.
// AppKit locates the app bundle from argv[0], not from the symlink target.
if invocation.path.hasSuffix("/Helpers/cito-ui"),
   executable.path.hasSuffix("/Helpers/Cito.app/Contents/MacOS/cito-ui") {
    let argv = CommandLine.unsafeArgv
    let original = argv[0]
    executable.withUnsafeFileSystemRepresentation { path in
        guard let path else { return }
        argv[0] = UnsafeMutablePointer(mutating: path)
        _ = execv(path, argv)
        argv[0] = original
    }
    fputs("Cito could not start its bundled companion.\n", stderr)
    exit(EXIT_FAILURE)
}

let icon = Bundle.main.url(forResource: "AppIcon", withExtension: "icns")
    ?? executable.deletingLastPathComponent().appendingPathComponent("AppIcon.icns")
if arguments.first == "--relocation-alert" { runRelocationAlert(arguments.dropFirst(), icon: icon) }

// LaunchServices opens the nested app without inherited daemon pipes. Route
// that entry through the outer launcher before AppKit acquires any state.
if !arguments.contains("--daemon-stdio"), executable.path.hasSuffix("/Contents/Helpers/Cito.app/Contents/MacOS/cito-ui") {
    let launcher = executable.deletingLastPathComponent()
        .appendingPathComponent("../../../../MacOS/Cito").standardizedFileURL
    launcher.withUnsafeFileSystemRepresentation { path in
        guard let path else { return }
        "setup".withCString { setup in
            "--open-app".withCString { reopen in
                let argv = [path, setup, reopen, nil].map { UnsafeMutablePointer(mutating: $0) }
                _ = execv(path, argv)
            }
        }
    }
    perror("Cito could not reopen its outer application")
    exit(EXIT_FAILURE)
}

guard arguments.contains("--daemon-stdio") else {
    diagnostic("Expected --daemon-stdio or --relocation-alert.")
    exit(EXIT_FAILURE)
}
MainActor.assumeIsolated {
    let app = NSApplication.shared
    let shell = AppShell(store: AppStore())
    app.delegate = shell
    app.setActivationPolicy(.accessory)
    if let image = NSImage(contentsOf: icon) { app.applicationIconImage = image }
    withExtendedLifetime(shell) { app.run() }
}
