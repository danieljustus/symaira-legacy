import Darwin
import Foundation
import Synchronization

/// A single-client UNIX stream socket carrying line-delimited JSON.
///
/// Reading happens on its own queue and writing on a second one, because a
/// blocking `read` would otherwise stall the response to the request that is
/// being handled. Only one client is ever accepted: the helper belongs to the
/// daemon process that spawned it, and a second client would be a second owner
/// of the same web view.
///
/// The server is `Sendable`: every file descriptor and callback shared between
/// those queues lives in one `Mutex`, so a stop from the main queue cannot race
/// the reader or the writer. Callbacks are `@MainActor` because the command
/// handler owns a `WKWebView`; the socket queues hop to the main queue before
/// invoking them.
final class SocketServer: Sendable {
    enum SetupError: Error, Sendable {
        case pathTooLong(String)
        case socketFailed(Int32)
        case bindFailed(Int32)
        case listenFailed(Int32)
    }

    typealias RequestHandler = @MainActor @Sendable (String, @escaping @Sendable (Data) -> Void) -> Void
    typealias DisconnectHandler = @MainActor @Sendable () -> Void

    private struct State: Sendable {
        var listenFD: Int32 = -1
        var clientFD: Int32 = -1
        var onRequest: RequestHandler?
        var onDisconnect: DisconnectHandler?
    }

    private let path: String
    private let readQueue = DispatchQueue(label: "com.symaira.symbrowse.webkit.read")
    private let writeQueue = DispatchQueue(label: "com.symaira.symbrowse.webkit.write")
    private let state = Mutex(State())

    init(path: String) {
        self.path = path
    }

    /// Installs the callbacks before `start()`.
    func configure(
        onRequest: @escaping RequestHandler,
        onDisconnect: @escaping DisconnectHandler
    ) {
        state.withLock { state in
            state.onRequest = onRequest
            state.onDisconnect = onDisconnect
        }
    }

    func start() throws {
        var address = sockaddr_un()
        address.sun_family = sa_family_t(AF_UNIX)
        let capacity = MemoryLayout.size(ofValue: address.sun_path)
        let bytes = Array(path.utf8)
        guard bytes.count < capacity else {
            throw SetupError.pathTooLong(path)
        }
        withUnsafeMutableBytes(of: &address.sun_path) { raw in
            raw.copyBytes(from: bytes)
            raw[bytes.count] = 0
        }

        unlink(path)
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw SetupError.socketFailed(errno) }
        state.withLock { $0.listenFD = fd }

        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let bound = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, size) }
        }
        guard bound == 0 else {
            throw SetupError.bindFailed(errno)
        }
        guard listen(fd, 1) == 0 else {
            throw SetupError.listenFailed(errno)
        }
        readQueue.async { self.acceptLoop() }
    }

    func stop() {
        let (listener, client) = state.withLock { state -> (Int32, Int32) in
            defer {
                state.listenFD = -1
                state.clientFD = -1
            }
            return (state.listenFD, state.clientFD)
        }
        if client >= 0 {
            close(client)
        }
        if listener >= 0 {
            close(listener)
        }
        unlink(path)
    }

    private func acceptLoop() {
        let listener = state.withLock { $0.listenFD }
        let accepted = accept(listener, nil, nil)
        guard accepted >= 0 else {
            finish()
            return
        }
        state.withLock { $0.clientFD = accepted }
        readLoop(accepted)
    }

    private func readLoop(_ fd: Int32) {
        var buffer = Data()
        var chunk = [UInt8](repeating: 0, count: 16 * 1024)
        while true {
            let count = read(fd, &chunk, chunk.count)
            if count <= 0 { break }
            buffer.append(contentsOf: chunk[0..<count])
            while let newline = buffer.firstIndex(of: 0x0A) {
                let lineData = buffer[buffer.startIndex..<newline]
                buffer.removeSubrange(buffer.startIndex...newline)
                guard let line = String(data: lineData, encoding: .utf8) else { continue }
                let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.isEmpty { continue }
                deliver(trimmed)
            }
            if buffer.count > Wire.maxLineBytes {
                // A peer that never sends a newline is not a client of this
                // protocol; drop it rather than grow the buffer.
                buffer.removeAll(keepingCapacity: false)
                break
            }
        }
        finish()
    }

    /// Hands one request line to the main actor, where the web view lives.
    ///
    /// The socket reader is a plain thread, so the hop names the main queue
    /// (FIFO, preserving request order) and runtime-checks the main actor.
    private func deliver(_ line: String) {
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                let handler = self.state.withLock { $0.onRequest }
                handler?(line) { data in self.write(data) }
            }
        }
    }

    private func finish() {
        let client = state.withLock { state -> Int32 in
            defer { state.clientFD = -1 }
            return state.clientFD
        }
        if client >= 0 {
            close(client)
        }
        unlink(path)
        let onDisconnect = state.withLock { $0.onDisconnect }
        DispatchQueue.main.async {
            MainActor.assumeIsolated {
                onDisconnect?()
            }
        }
    }

    private func write(_ data: Data) {
        writeQueue.async { [self] in
            // Holding the lock across the write keeps `stop()`/`finish()` from
            // closing the descriptor under a reply in flight.
            state.withLock { state in
                guard state.clientFD >= 0 else { return }
                data.withUnsafeBytes { raw in
                    guard let base = raw.baseAddress else { return }
                    var offset = 0
                    while offset < raw.count {
                        let written = Darwin.write(state.clientFD, base.advanced(by: offset),
                                                   raw.count - offset)
                        if written <= 0 { return }
                        offset += written
                    }
                }
            }
        }
    }
}
