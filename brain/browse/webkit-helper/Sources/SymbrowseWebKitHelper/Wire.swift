import Foundation

/// A failure reported to the client with a stable machine-readable code.
///
/// The Rust client matches on `code`, so a code is a protocol contract: adding
/// one is compatible, renaming one is not.
struct HelperFailure: Error {
    var code: String
    var message: String

    static func timeout(_ operation: String, _ seconds: TimeInterval) -> HelperFailure {
        HelperFailure(code: "timeout",
                      message: "\(operation) timed out after \(String(format: "%.0f", seconds))s")
    }
}

/// One cookie as it crosses the socket.
///
/// `expires_at` is a POSIX timestamp because a JSON date format would make the
/// protocol depend on both ends agreeing about a calendar encoding.
struct WireCookie: Codable {
    var name: String
    var value: String
    var domain: String?
    var path: String?
    var secure: Bool?
    var http_only: Bool?
    var expires_at: Double?
}

/// One line of the request stream.
///
/// Every command names what it needs; unknown fields are ignored so a newer
/// client can talk to an older helper without a version negotiation round trip.
struct WireRequest: Decodable {
    var id: Int?
    var cmd: String
    var url: String?
    var timeout_ms: Int?
    var script: String?
    var path: String?
    var cookies: [WireCookie]?
    var user_script: String?
}

enum Wire {
    /// Longest accepted request line. A socket peer must not be able to grow
    /// this process' buffer without bound.
    static let maxLineBytes = 1 << 20

    static func encode(_ object: [String: Any]) -> Data {
        var payload: Data
        if JSONSerialization.isValidJSONObject(object),
           let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]) {
            payload = data
        } else {
            payload = Data(#"{"ok":false,"error":{"code":"internal","message":"unserializable response"}}"#.utf8)
        }
        payload.append(0x0A)
        return payload
    }

    static func success(id: Int?, result: [String: Any]) -> Data {
        var body: [String: Any] = ["ok": true, "result": result]
        if let id { body["id"] = id }
        return encode(body)
    }

    static func failure(id: Int?, _ failure: HelperFailure) -> Data {
        var body: [String: Any] = [
            "ok": false,
            "error": ["code": failure.code, "message": failure.message],
        ]
        if let id { body["id"] = id }
        return encode(body)
    }
}

/// Runs a completion exactly once, the first time either the work or its
/// deadline reports back on the main queue.
///
/// A late WebKit callback after a timeout must not write a second response for
/// one request, and must not resurrect a navigation the client already gave up.
@MainActor
final class Once {
    private var fired = false

    func call(_ body: () -> Void) {
        guard !fired else { return }
        fired = true
        body()
    }
}
