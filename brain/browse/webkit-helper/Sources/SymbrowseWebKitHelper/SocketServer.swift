import Darwin
import Foundation

/// A single-client UNIX stream socket carrying line-delimited JSON.
///
/// Reading happens on its own queue and writing on a second one, because a
/// blocking `read` would otherwise stall the response to the request that is
/// being handled. Only one client is ever accepted: the helper belongs to the
/// daemon process that spawned it, and a second client would be a second owner
/// of the same web view.
final class SocketServer {
    enum SetupError: Error {
        case pathTooLong(String)
        case socketFailed(Int32)
        case bindFailed(Int32)
        case listenFailed(Int32)
    }

    private let path: String
    private let readQueue = DispatchQueue(label: "com.symaira.symbrowse.webkit.read")
    private let writeQueue = DispatchQueue(label: "com.symaira.symbrowse.webkit.write")
    private var listenFD: Int32 = -1
    private var clientFD: Int32 = -1
    private var buffer = Data()

    /// Called on the read queue with one request line and a reply sink.
    var onRequest: ((String, @escaping (Data) -> Void) -> Void)?
    /// Called once when the client goes away; the helper exits on it.
    var onDisconnect: (() -> Void)?

    init(path: String) {
        self.path = path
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
        listenFD = fd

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
        readQueue.async { [weak self] in self?.acceptLoop() }
    }

    func stop() {
        if clientFD >= 0 {
            close(clientFD)
            clientFD = -1
        }
        if listenFD >= 0 {
            close(listenFD)
            listenFD = -1
        }
        unlink(path)
    }

    private func acceptLoop() {
        let accepted = accept(listenFD, nil, nil)
        guard accepted >= 0 else {
            finish()
            return
        }
        clientFD = accepted
        readLoop(accepted)
    }

    private func readLoop(_ fd: Int32) {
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
                onRequest?(trimmed) { [weak self] data in self?.write(data) }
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

    private func finish() {
        if clientFD >= 0 {
            close(clientFD)
            clientFD = -1
        }
        unlink(path)
        onDisconnect?()
    }

    private func write(_ data: Data) {
        writeQueue.async { [weak self] in
            guard let self, self.clientFD >= 0 else { return }
            data.withUnsafeBytes { raw in
                guard let base = raw.baseAddress else { return }
                var offset = 0
                while offset < raw.count {
                    let written = Darwin.write(self.clientFD, base.advanced(by: offset), raw.count - offset)
                    if written <= 0 { return }
                    offset += written
                }
            }
        }
    }
}
