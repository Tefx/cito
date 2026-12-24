// purpose: Locate real, visible WindowServer windows by owner PID and bounds.
// usage: Compile with swiftc; run with the PID of the gallery companion.
// effects: Read-only WindowServer queries; never requests permissions.
// requires: macOS GUI session with Screen Recording already authorized.
import AppKit
import CoreGraphics

struct Window: Encodable {
    let id: UInt32
    let title: String
    let layer: Int
    let bounds: CGRect
}

struct Display: Encodable {
    let bounds: CGRect
    let scale: CGFloat
}

struct Snapshot: Encodable {
    let windows: [Window]
    let displays: [Display]
    let cursor: CGPoint
    let reduceTransparency: Bool
    let legacyScrollbars: Bool
}

guard CommandLine.arguments.count == 2, let pid = Int(CommandLine.arguments[1]),
      let cursor = CGEvent(source: nil)?.location else { exit(2) }
guard CGPreflightScreenCaptureAccess() else {
    FileHandle.standardError.write(Data("Screen Recording access is required; no permission prompt was requested.\n".utf8))
    exit(3)
}
if (CGSessionCopyCurrentDictionary() as? [String: Any])?["CGSSessionScreenIsLocked"] as? Bool == true {
    FileHandle.standardError.write(Data("The console session is locked; live WindowServer capture is unavailable.\n".utf8))
    exit(4)
}
let windows = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
               as? [[String: Any]] ?? []).compactMap { row -> Window? in
    guard row[kCGWindowOwnerPID as String] as? Int == pid,
          let id = row[kCGWindowNumber as String] as? UInt32,
          let layer = row[kCGWindowLayer as String] as? Int,
          let raw = row[kCGWindowBounds as String] as? NSDictionary,
          let bounds = CGRect(dictionaryRepresentation: raw),
          (row[kCGWindowAlpha as String] as? Double ?? 0) > 0 else { return nil }
    return Window(id: id, title: row[kCGWindowName as String] as? String ?? "", layer: layer, bounds: bounds)
}
let displays = NSScreen.screens.compactMap { screen -> Display? in
    guard let id = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber else { return nil }
    return Display(bounds: CGDisplayBounds(id.uint32Value), scale: screen.backingScaleFactor)
}
let snapshot = Snapshot(windows: windows, displays: displays, cursor: cursor,
                        reduceTransparency: NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency,
                        legacyScrollbars: NSScroller.preferredScrollerStyle == .legacy)
try FileHandle.standardOutput.write(contentsOf: JSONEncoder().encode(snapshot))
