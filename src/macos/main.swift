import AppKit
import Darwin

// The installer supplies the actual destination and includes Finder guidance
// only for permission failures. Do not infer either from the alert mode.
func relocationResultText(installed: Bool, detail: String) -> (title: String, detail: String) {
    (installed ? "Cito installed" : "Couldn’t move Cito to Applications", detail)
}

// A one-shot installer dialog: no status item, daemon transport or stdin reader.
func runRelocationAlert(_ arguments: ArraySlice<String>, icon: URL) -> Never {
    guard arguments.count == 3, let topic = arguments.last, let mode = arguments.first,
          ["readonly", "writable", "error", "installed"].contains(mode) else {
        exit(EXIT_FAILURE)
    }
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let alert = NSAlert()
    if let image = NSImage(contentsOf: icon) {
        app.applicationIconImage = image
        alert.icon = image
    }
    func button(_ title: String, key: String) {
        let item = alert.addButton(withTitle: title)
        item.keyEquivalent = key
        item.keyEquivalentModifierMask = []
        item.setAccessibilityLabel(title)
    }
    let moving = mode == "writable" || mode == "readonly"
    if moving {
        alert.messageText = "Move Cito to Applications?"
        alert.informativeText = mode == "readonly"
            ? "Cito runs a background service and command-line tools that require a permanent location. Move Cito to Applications to finish installation."
            : "Moving Cito to Applications keeps its background service and command-line tools working if your Downloads or Desktop folder is cleaned up."
        button("Move to Applications", key: "\r")
        if mode == "writable" { button("Open Without Moving", key: "") }
        button("Quit", key: "\u{1b}")
    } else {
        alert.alertStyle = .warning
        let result = relocationResultText(installed: mode == "installed", detail: arguments.dropFirst().first ?? "")
        alert.messageText = result.title
        alert.informativeText = result.detail
        button("OK", key: "\r")
    }
    // Darwin notifications arrive on the main run loop in its common modes.
    // Keep receiving while runModal owns that loop; the process exits with the alert.
    CFRunLoopAddCommonMode(CFRunLoopGetMain(), CFRunLoopMode(RunLoop.Mode.modalPanel.rawValue as CFString))
    CFNotificationCenterAddObserver(CFNotificationCenterGetDarwinNotifyCenter(), nil, { _, _, _, _, _ in
        NSApp.activate(ignoringOtherApps: true)
        NSApp.modalWindow?.makeKeyAndOrderFront(nil)
    }, topic as CFString, nil, .deliverImmediately)
    NSApp.activate(ignoringOtherApps: true)
    let response = alert.runModal()
    if moving && response == .alertFirstButtonReturn { print("move") }
    else if mode == "writable" && response == .alertSecondButtonReturn { print("open_here") }
    else { print("quit") }
    exit(EXIT_SUCCESS)
}

let arguments = CommandLine.arguments.dropFirst()
switch arguments.first {
case "--daemon-stdio":
    let transport = Transport()
    // Wave 1B mounts the application shell and connects its frame receiver.
    transport.start(receive: { _, _ in }, onEOF: { exit(EXIT_SUCCESS) })
    RunLoop.main.run()
case "--relocation-alert":
    let executable = URL(fileURLWithPath: CommandLine.arguments[0]).resolvingSymlinksInPath()
    let icon = Bundle.main.url(forResource: "AppIcon", withExtension: "icns")
        ?? executable.deletingLastPathComponent().appendingPathComponent("AppIcon.icns")
    runRelocationAlert(arguments.dropFirst(), icon: icon)
default:
    diagnostic("Expected --daemon-stdio or --relocation-alert.")
    exit(EXIT_FAILURE)
}
