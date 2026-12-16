import AppKit
import Darwin
import Foundation

// ---------------------------------------------------------------------------
// symbrowse-webkit-helper
//
// An offscreen WKWebView host for the symbrowse daemon. It owns no Safari
// session, appears in no window list, and speaks line-delimited JSON over one
// UNIX socket. See ../../docs/webkit-helper-spike.md for the measurements.
// ---------------------------------------------------------------------------

signal(SIGPIPE, SIG_IGN)

struct HelperOptions {
    var socket: String?
    var width: CGFloat = 1440
    var height: CGFloat = 900
    var timeout: TimeInterval = 30
    var safariApp = "/Applications/Safari.app"
    var safariVersion: String?
    var safariBuild: String?
    var userAgent: String?
}

func parseOptions(_ arguments: [String]) -> HelperOptions {
    var options = HelperOptions()
    var index = 0
    func value(_ flag: String) -> String? {
        guard index + 1 < arguments.count else { return nil }
        index += 1
        return arguments[index]
    }
    while index < arguments.count {
        let flag = arguments[index]
        switch flag {
        case "--socket":
            options.socket = value(flag)
        case "--width":
            if let raw = value(flag), let width = Double(raw) { options.width = CGFloat(width) }
        case "--height":
            if let raw = value(flag), let height = Double(raw) { options.height = CGFloat(height) }
        case "--timeout-ms":
            if let raw = value(flag), let ms = Double(raw) { options.timeout = max(1, ms / 1000) }
        case "--safari-app":
            options.safariApp = value(flag) ?? options.safariApp
        case "--safari-version":
            options.safariVersion = value(flag)
        case "--user-agent":
            options.userAgent = value(flag)
        default:
            FileHandle.standardError.write(Data("helper: ignoring unknown argument \(flag)\n".utf8))
        }
        index += 1
    }
    return options
}

/// Safari's marketing version and WebKit build, read from the installed app.
///
/// The helper is a separate process from Safari, so this is the only way its
/// user agent can name the version the person actually browses with.
func installedSafari(appPath: String) -> (version: String, build: String)? {
    let plist = appPath + "/Contents/Info.plist"
    guard let data = FileManager.default.contents(atPath: plist),
          let parsed = try? PropertyListSerialization.propertyList(from: data, format: nil),
          let dictionary = parsed as? [String: Any],
          let version = dictionary["CFBundleShortVersionString"] as? String, !version.isEmpty else {
        return nil
    }
    return (version, (dictionary["CFBundleVersion"] as? String) ?? "")
}

enum CommandError: Error {
    case malformed(String)
}

@MainActor
final class CommandHandler {
    private let host: WebKitHost
    private let server: SocketServer
    private let defaultTimeout: TimeInterval

    init(host: WebKitHost, server: SocketServer, defaultTimeout: TimeInterval) {
        self.host = host
        self.server = server
        self.defaultTimeout = defaultTimeout
    }

    private func timeout(for request: WireRequest) -> TimeInterval {
        guard let milliseconds = request.timeout_ms, milliseconds > 0 else { return defaultTimeout }
        return min(max(Double(milliseconds) / 1000, 1), 120)
    }

    func handle(line: String, reply: @escaping @Sendable (Data) -> Void) {
        guard let data = line.data(using: .utf8),
              let request = try? JSONDecoder().decode(WireRequest.self, from: data) else {
            reply(Wire.failure(id: nil, HelperFailure(code: "malformed_request",
                                                      message: "request must be a JSON object with a cmd")))
            return
        }
        let id = request.id
        FileHandle.standardError.write(Data("helper: cmd \(request.cmd) id=\(id.map(String.init) ?? "-")\n".utf8))
        switch request.cmd {
        case "ping":
            reply(Wire.success(id: id, result: ["pong": true]))

        case "info":
            reply(Wire.success(id: id, result: host.info()))

        case "navigate":
            guard let raw = request.url, let url = URL(string: raw),
                  let scheme = url.scheme?.lowercased(),
                  ["http", "https", "about", "data"].contains(scheme) else {
                reply(Wire.failure(id: id, HelperFailure(code: "invalid_url",
                                                         message: "navigate needs an http(s) URL")))
                return
            }
            host.navigate(url: url, timeout: timeout(for: request)) { result in
                switch result {
                case .success(let payload):
                    FileHandle.standardError.write(Data("helper: navigated \(payload["url"] ?? "") status=\(payload["status"] ?? 0)\n".utf8))
                    reply(Wire.success(id: id, result: payload))
                case .failure(let failure):
                    FileHandle.standardError.write(Data("helper: navigate failed \(failure.code): \(failure.message)\n".utf8))
                    reply(Wire.failure(id: id, failure))
                }
            }

        case "evaluate":
            guard let script = request.script, !script.isEmpty else {
                reply(Wire.failure(id: id, HelperFailure(code: "malformed_request",
                                                         message: "evaluate needs a script")))
                return
            }
            host.evaluate(script: script, timeout: timeout(for: request)) { result in
                switch result {
                case .success(let value):
                    reply(Wire.success(id: id, result: ["value": value]))
                case .failure(let failure):
                    reply(Wire.failure(id: id, failure))
                }
            }

        case "cookies.get":
            host.cookies { result in
                switch result {
                case .success(let rows):
                    reply(Wire.success(id: id, result: ["cookies": rows]))
                case .failure(let failure):
                    reply(Wire.failure(id: id, failure))
                }
            }

        case "cookies.set":
            guard let rows = request.cookies else {
                reply(Wire.failure(id: id, HelperFailure(code: "malformed_request",
                                                         message: "cookies.set needs a cookies array")))
                return
            }
            host.setCookies(rows) { result in
                switch result {
                case .success(let count):
                    reply(Wire.success(id: id, result: ["stored": count]))
                case .failure(let failure):
                    reply(Wire.failure(id: id, failure))
                }
            }

        case "screenshot":
            guard let path = request.path, path.hasPrefix("/") else {
                reply(Wire.failure(id: id, HelperFailure(code: "malformed_request",
                                                         message: "screenshot needs an absolute path")))
                return
            }
            host.screenshot(path: path, timeout: timeout(for: request)) { result in
                switch result {
                case .success(let payload): reply(Wire.success(id: id, result: payload))
                case .failure(let failure): reply(Wire.failure(id: id, failure))
                }
            }

        case "inject_document_start":
            guard let script = request.user_script, !script.isEmpty else {
                reply(Wire.failure(id: id, HelperFailure(code: "malformed_request",
                                                         message: "inject_document_start needs user_script")))
                return
            }
            host.addDocumentScript(script)
            reply(Wire.success(id: id, result: ["installed": true]))

        case "shutdown":
            reply(Wire.success(id: id, result: ["shutdown": true]))
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.05) {
                MainActor.assumeIsolated {
                    self.server.stop()
                    exit(0)
                }
            }

        default:
            reply(Wire.failure(id: id, HelperFailure(code: "unknown_command",
                                                     message: "unknown command \(request.cmd)")))
        }
    }
}

// ---------------------------------------------------------------------------
// bootstrap
// ---------------------------------------------------------------------------

let arguments = Array(CommandLine.arguments.dropFirst())
// `version` answers before any AppKit or WebKit work, so the release smoke test
// can run the bundled helper like every other worker (#1570). The helper has no
// release version of its own; it reports the WebKit it would host.
if arguments == ["version"] || arguments == ["--version"] {
    let safari = installedSafari(appPath: HelperOptions().safariApp)
    print("symbrowse-webkit-helper (Safari \(safari?.version ?? "not installed"))")
    exit(0)
}

let options = parseOptions(arguments)
guard let socketPath = options.socket, !socketPath.isEmpty else {
    FileHandle.standardError.write(Data("usage: symbrowse-webkit-helper --socket <path> [--width N] [--height N] [--timeout-ms N] [--safari-app PATH] [--user-agent VALUE]\n".utf8))
    exit(2)
}

let safari = installedSafari(appPath: options.safariApp)
let hostOptions = WebKitHost.Options(
    width: options.width,
    height: options.height,
    commandTimeout: options.timeout,
    safariVersion: options.safariVersion ?? safari?.version,
    safariBuild: safari?.build,
    userAgentOverride: options.userAgent
)

let application = NSApplication.shared
// No dock icon, no menu bar, no activation: the window exists for layout and
// snapshot only and is never ordered in front of anything.
application.setActivationPolicy(.prohibited)

let host = WebKitHost(options: hostOptions)
let server = SocketServer(path: socketPath)
let handler = CommandHandler(host: host, server: server, defaultTimeout: options.timeout)

server.configure(
    onRequest: { line, reply in
        handler.handle(line: line, reply: reply)
    },
    onDisconnect: {
        FileHandle.standardError.write(Data("helper: client disconnected, exiting\n".utf8))
        server.stop()
        exit(0)
    }
)

host.prepare { result in
    switch result {
    case .failure(let failure):
        FileHandle.standardError.write(Data("helper: webkit initialisation failed: \(failure.code): \(failure.message)\n".utf8))
        exit(4)
    case .success:
        do {
            try server.start()
        } catch {
            FileHandle.standardError.write(Data("helper: cannot listen on \(socketPath): \(error)\n".utf8))
            exit(3)
        }
        let ready = "helper: ready pid=\(ProcessInfo.processInfo.processIdentifier) socket=\(socketPath) ua=\(host.userAgent ?? "")\n"
        FileHandle.standardError.write(Data(ready.utf8))
    }
}

application.run()
