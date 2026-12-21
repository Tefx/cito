import AppKit
import Darwin

extension Companion {
    func sendReopenAcknowledgement(_ id: String, before deadline: DispatchTime) {
        guard let data = try? JSONSerialization.data(withJSONObject: ["op":"reopen_ack", "reopen_id":id]) else { return }
        writeFrame(data + Data([10]), deadline: deadline)
    }

    func writeFrame(_ line: Data, directoryRequest: String? = nil, deadline: DispatchTime? = nil) {
        outputQueue.async { [weak self] in
            if let deadline, DispatchTime.now() >= deadline { return }
            do { try FileHandle.standardOutput.write(contentsOf: line) }
            catch {
                diagnostic("Could not write UI action: \(error.localizedDescription)")
                guard let request = directoryRequest else { return }
                DispatchQueue.main.async { [weak self] in
                    guard let self, awaitsReceipt(request) else { return }
                    receive(.init(op: "error", request_id: request, error: "Could not send the action to Cito.")) { nil }
                }
            }
        }
    }
    func startNDJSONReader(fd: Int32, onLine: @escaping (Companion, Data) -> Void) {
        startNDJSONReader(fd: fd, onTimedLine: { companion, data, _ in onLine(companion, data) })
    }

    func startNDJSONReader(
        fd: Int32,
        onTimedLine: @escaping (Companion, Data, DispatchTime) -> Void,
        onEOF: ((Companion) -> Void)? = nil
    ) {
        DispatchQueue.global().async { [weak self] in
            var buffer = Data()
            var bytes = [UInt8](repeating: 0, count: 8192)
            let delivered = DispatchSemaphore(value: 0)
            var lines: [(Data, DispatchTime)] = []
            // Keep one bounded batch in flight. The pipe provides backpressure,
            // and tracking-mode delivery preserves IPC order without flooding AppKit.
            func deliver() {
                guard !lines.isEmpty else { return }
                let batch = lines
                lines.removeAll(keepingCapacity: true)
                RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self] in
                    defer { delivered.signal() }
                    guard let self else { return }
                    for (line, receivedAt) in batch { onTimedLine(self, line, receivedAt) }
                }
                CFRunLoopWakeUp(CFRunLoopGetMain())
                delivered.wait()
            }
            while true {
                let n = Darwin.read(fd, &bytes, bytes.count)
                if n < 0 && errno == EINTR { continue }
                if n <= 0 {
                    if let onEOF {
                        RunLoop.main.perform(inModes: [.common, .eventTracking]) { [weak self] in
                            guard let self else { return }
                            onEOF(self)
                        }
                        CFRunLoopWakeUp(CFRunLoopGetMain())
                    }
                    return
                }
                var start = 0
                for end in 0..<n where bytes[end] == 10 {
                    buffer.append(contentsOf: bytes[start..<end])
                    lines.append((buffer, .now()))
                    buffer = Data()
                    start = end + 1
                    if lines.count == 16 { deliver() }
                }
                buffer.append(contentsOf: bytes[start..<n])
                deliver()
            }
        }
    }
}
