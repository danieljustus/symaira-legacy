import AppKit
import Foundation
import WebKit

/// Hosts one offscreen `WKWebView` and answers the protocol commands on the
/// main queue.
///
/// The view lives in a borderless window that is placed far outside every
/// display, kept fully transparent and only ever ordered *back*: AppKit needs a
/// window for layout, snapshot and screen facts, but nothing here may appear on
/// the person's desktop or take focus. `NSApplication` runs with the
/// `.prohibited` activation policy, so the process has no dock icon, no menu bar
/// and cannot be activated by the window server.
@MainActor
final class WebKitHost: NSObject, WKNavigationDelegate {
    struct Options {
        var width: CGFloat = 1440
        var height: CGFloat = 900
        var commandTimeout: TimeInterval = 30
        var safariVersion: String?
        var safariBuild: String?
        var userAgentOverride: String?
    }

    private let options: Options
    private let webView: WKWebView
    private let window: NSWindow

    /// What this WebKit build reports before any user-agent override; recorded
    /// so the report can show the measured WebKit token next to Safari's.
    private(set) var defaultUserAgent: String?
    /// The user agent the helper sends after preparation.
    private(set) var userAgent: String?

    private var navigationWaiter: (@MainActor @Sendable (Result<[String: Any], HelperFailure>) -> Void)?
    private var navigationStatus = 0
    private var navigationTimer: Timer?

    init(options: Options) {
        self.options = options
        let configuration = WKWebViewConfiguration()
        // Per-run, in-memory store: the helper never reads the person's Safari
        // cookies, and two runs cannot see each other's state.
        configuration.websiteDataStore = .nonPersistent()
        configuration.defaultWebpagePreferences.allowsContentJavaScript = true

        let frame = NSRect(x: 0, y: 0, width: options.width, height: options.height)
        self.webView = WKWebView(frame: frame, configuration: configuration)
        // The window exists because AppKit needs one for layout, snapshot and
        // screen facts. It is placed far outside every display, kept fully
        // transparent and never ordered in front, so no pixel of it can reach
        // the person's desktop (measured in docs/webkit-helper-spike.md).
        self.window = NSWindow(
            contentRect: NSRect(x: -20000, y: -20000, width: options.width, height: options.height),
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        super.init()

        webView.navigationDelegate = self
        window.isReleasedWhenClosed = false
        window.hasShadow = false
        window.alphaValue = 0
        window.isMovable = false
        window.ignoresMouseEvents = true
        window.contentView = webView
        window.orderBack(nil)
    }

    // MARK: - lifecycle

    /// Measures the shipped WebKit user agent, then adopts the Safari-shaped
    /// one on the real view *before its first load*. Runs once, before the
    /// socket starts listening, so no command can observe a half-configured
    /// view.
    ///
    /// A throwaway view does the measuring: assigning `customUserAgent` after a
    /// committed load left the next navigation waiting forever (measured in the
    /// spike — the second navigation after such a switch then works, so the
    /// view is not broken, only the pending load).
    func prepare(completion: @escaping @MainActor @Sendable (Result<Void, HelperFailure>) -> Void) {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        let probe = WKWebView(frame: NSRect(x: 0, y: 0, width: 16, height: 16),
                              configuration: configuration)
        probe.evaluateJavaScript("navigator.userAgent") { [weak self, probe] value, error in
            _ = probe
            guard let self else { return }
            if let error {
                completion(.failure(HelperFailure(code: "user_agent_unavailable",
                                                  message: error.localizedDescription)))
                return
            }
            let measured = (value as? String) ?? ""
            self.defaultUserAgent = measured
            let resolved: String
            if let override = self.options.userAgentOverride, !override.isEmpty {
                resolved = override
            } else if let version = self.options.safariVersion,
                      let derived = WebKitHost.safariStyleUserAgent(defaultUserAgent: measured,
                                                                   safariVersion: version) {
                resolved = derived
            } else {
                resolved = measured
            }
            self.userAgent = resolved
            if !resolved.isEmpty {
                self.webView.customUserAgent = resolved
            }
            completion(.success(()))
        }
    }

    /// Rebuilds Safari's user agent from this WebKit's own platform token.
    ///
    /// A `WKWebView` sends `… AppleWebKit/<its own build> (KHTML, like Gecko)`
    /// with no `Version/` and no `Safari/` token, which is exactly the string an
    /// embedded app is detected by. Safari keeps `AppleWebKit/605.1.15` frozen
    /// and appends `Version/<marketing version> Safari/605.1.15`; the platform
    /// token is taken from the measured default so the OS part stays truthful.
    static func safariStyleUserAgent(defaultUserAgent: String, safariVersion: String) -> String? {
        guard let open = defaultUserAgent.firstIndex(of: "("),
              let close = defaultUserAgent.range(of: ") AppleWebKit/") else { return nil }
        let platform = defaultUserAgent[defaultUserAgent.index(after: open)..<close.lowerBound]
        guard !platform.isEmpty, platform.count < 128 else { return nil }
        return "Mozilla/5.0 (\(platform)) AppleWebKit/605.1.15 (KHTML, like Gecko) "
            + "Version/\(safariVersion) Safari/605.1.15"
    }

    func info() -> [String: Any] {
        [
            "pid": Int(ProcessInfo.processInfo.processIdentifier),
            "safari_version": options.safariVersion ?? NSNull(),
            "safari_build": options.safariBuild ?? NSNull(),
            "default_user_agent": defaultUserAgent ?? NSNull(),
            "user_agent": userAgent ?? NSNull(),
            "viewport": [
                "width": Double(webView.bounds.width),
                "height": Double(webView.bounds.height),
            ],
            "data_store": "non-persistent",
            "activation_policy": "prohibited",
            "window": [
                "ordered_front": false,
                "origin_x": Double(window.frame.origin.x),
                "origin_y": Double(window.frame.origin.y),
                "alpha": Double(window.alphaValue),
            ],
        ]
    }

    // MARK: - commands

    func navigate(url: URL, timeout: TimeInterval,
                  completion: @escaping @MainActor @Sendable (Result<[String: Any], HelperFailure>) -> Void) {
        guard navigationWaiter == nil else {
            completion(.failure(HelperFailure(code: "busy", message: "another navigation is pending")))
            return
        }
        navigationStatus = 0
        navigationWaiter = completion
        let once = Once()
        let timer = Timer(timeInterval: timeout, repeats: false) { [weak self] _ in
            // The timer runs on the main run loop (see `add` below), which is
            // the main actor's thread; check it rather than assume it.
            MainActor.assumeIsolated {
                once.call {
                    guard let self else { return }
                    self.webView.stopLoading()
                    self.finishNavigation(.failure(HelperFailure.timeout("navigation", timeout)))
                }
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        navigationTimer = timer
        var request = URLRequest(url: url, cachePolicy: .useProtocolCachePolicy, timeoutInterval: timeout)
        // Safari-family engines send the usual accept header set; the default
        // URLRequest headers for a desktop navigation are the same set.
        request.setValue("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                         forHTTPHeaderField: "Accept")
        log("load \(url.absoluteString) timeout=\(Int(timeout))s")
        webView.load(request)
    }

    /// Runs `script` as an async function body in the page's own world and
    /// transports the result as JSON.
    ///
    /// `callAsyncJavaScript` only accepts JSON-serializable results and reports
    /// thrown errors as an opaque failure, so the body stringifies a typed
    /// envelope itself: `{ok, value}` or `{ok: false, error}`.
    func evaluate(script: String, timeout: TimeInterval,
                  completion: @escaping @MainActor @Sendable (Result<Any, HelperFailure>) -> Void) {
        let body = """
        const __envelope = (async () => {
          try {
            const __value = await (async function() {
        \(script)
            })();
            return JSON.stringify({ok: true, value: (__value === undefined ? null : __value)});
          } catch (__error) {
            return JSON.stringify({ok: false, error: String((__error && __error.message) || __error)});
          }
        })();
        return await __envelope;
        """
        let once = Once()
        let timer = Timer(timeInterval: timeout, repeats: false) { _ in
            // Added to the main run loop below; runtime-checked main actor.
            MainActor.assumeIsolated {
                once.call { completion(.failure(HelperFailure.timeout("evaluate", timeout))) }
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        webView.callAsyncJavaScript(body, arguments: [:], in: nil, in: .page) { result in
            timer.invalidate()
            once.call {
                switch result {
                case .failure(let error):
                    completion(.failure(HelperFailure(code: "evaluate_failed",
                                                      message: error.localizedDescription)))
                case .success(let raw):
                    guard let text = raw as? String, let data = text.data(using: .utf8),
                          let envelope = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                        completion(.failure(HelperFailure(code: "evaluate_unserializable",
                                                          message: "page returned no JSON envelope")))
                        return
                    }
                    if let ok = envelope["ok"] as? Bool, ok {
                        completion(.success(envelope["value"] ?? NSNull()))
                    } else {
                        completion(.failure(HelperFailure(code: "script_error",
                                                          message: (envelope["error"] as? String) ?? "script failed")))
                    }
                }
            }
        }
    }

    func cookies(completion: @escaping @MainActor @Sendable (Result<[[String: Any]], HelperFailure>) -> Void) {
        webView.configuration.websiteDataStore.httpCookieStore.getAllCookies { cookies in
            let rows: [[String: Any]] = cookies.map { cookie in
                [
                    "name": cookie.name,
                    "value": cookie.value,
                    "domain": cookie.domain,
                    "path": cookie.path,
                    "secure": cookie.isSecure,
                    "http_only": cookie.isHTTPOnly,
                    "expires_at": cookie.expiresDate.map { $0.timeIntervalSince1970 } ?? NSNull(),
                ]
            }
            completion(.success(rows))
        }
    }

    func setCookies(_ rows: [WireCookie],
                    completion: @escaping @MainActor @Sendable (Result<Int, HelperFailure>) -> Void) {
        guard !rows.isEmpty else {
            completion(.success(0))
            return
        }
        let store = webView.configuration.websiteDataStore.httpCookieStore
        let fallbackDomain = webView.url?.host
        var stored = 0
        var rejected: [String] = []
        var remaining = rows.count
        let once = Once()
        let finish = {
            once.call {
                if rejected.isEmpty {
                    completion(.success(stored))
                } else {
                    completion(.failure(HelperFailure(
                        code: "cookie_rejected",
                        message: "rejected \(rejected.count) cookie(s): \(rejected.joined(separator: ", "))")))
                }
            }
        }
        for row in rows {
            var properties: [HTTPCookiePropertyKey: Any] = [
                .name: row.name,
                .value: row.value,
                .path: row.path ?? "/",
            ]
            if let domain = row.domain ?? fallbackDomain {
                properties[.domain] = domain
            }
            if row.secure == true { properties[.secure] = "TRUE" }
            if row.http_only == true { properties[HTTPCookiePropertyKey("HttpOnly")] = "TRUE" }
            if let expires = row.expires_at {
                properties[.expires] = Date(timeIntervalSince1970: expires)
            }
            guard let cookie = HTTPCookie(properties: properties) else {
                rejected.append(row.name)
                remaining -= 1
                if remaining == 0 { finish() }
                continue
            }
            // `WKHTTPCookieStore.setCookie` has no error channel: a cookie is
            // either constructible from its properties or rejected here.
            store.setCookie(cookie) {
                stored += 1
                remaining -= 1
                if remaining == 0 { finish() }
            }
        }
    }

    func screenshot(path: String, timeout: TimeInterval,
                    completion: @escaping @MainActor @Sendable (Result<[String: Any], HelperFailure>) -> Void) {
        let configuration = WKSnapshotConfiguration()
        configuration.rect = webView.bounds
        configuration.afterScreenUpdates = true
        let once = Once()
        let timer = Timer(timeInterval: timeout, repeats: false) { _ in
            // Added to the main run loop below; runtime-checked main actor.
            MainActor.assumeIsolated {
                once.call { completion(.failure(HelperFailure.timeout("screenshot", timeout))) }
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        webView.takeSnapshot(with: configuration) { image, error in
            timer.invalidate()
            once.call {
                guard let image else {
                    completion(.failure(HelperFailure(
                        code: "screenshot_failed",
                        message: error?.localizedDescription ?? "no image")))
                    return
                }
                guard let tiff = image.tiffRepresentation,
                      let bitmap = NSBitmapImageRep(data: tiff),
                      let png = bitmap.representation(using: .png, properties: [:]) else {
                    completion(.failure(HelperFailure(code: "screenshot_encode_failed",
                                                      message: "NSImage did not encode as PNG")))
                    return
                }
                do {
                    try png.write(to: URL(fileURLWithPath: path), options: .atomic)
                } catch {
                    completion(.failure(HelperFailure(code: "screenshot_write_failed",
                                                      message: error.localizedDescription)))
                    return
                }
                completion(.success([
                    "path": path,
                    "bytes": png.count,
                    "width": Int(image.size.width),
                    "height": Int(image.size.height),
                ]))
            }
        }
    }

    /// Optional hardening hook: inject at document start.
    ///
    /// The measurement needs no injection — `navigator.webdriver` and the user
    /// agent are already correct without it — so this exists to prove the
    /// capability and to keep a future need from growing a second mechanism.
    func addDocumentScript(_ source: String) {
        let script = WKUserScript(source: source, injectionTime: .atDocumentStart,
                                  forMainFrameOnly: true)
        webView.configuration.userContentController.addUserScript(script)
    }

    // MARK: - WKNavigationDelegate

    func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        log("provisional start \(webView.url?.absoluteString ?? "")")
    }

    func webView(_ webView: WKWebView, didCommit navigation: WKNavigation!) {
        log("committed \(webView.url?.absoluteString ?? "")")
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void) {
        log("policy \(navigationAction.request.url?.absoluteString ?? "")")
        decisionHandler(.allow)
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        // `webView.title` is not populated at `didFinish` for every document
        // (measured: empty for a plain HTML page while `document.title` was
        // already set), so the page is asked instead.
        let url = webView.url?.absoluteString ?? ""
        let status = navigationStatus
        webView.evaluateJavaScript(
            "JSON.stringify({title: document.title, ready_state: document.readyState, "
            + "visibility: document.visibilityState})"
        ) { [weak self] value, _ in
            var facts: [String: Any] = [:]
            if let text = value as? String, let data = text.data(using: .utf8),
               let parsed = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
                facts = parsed
            }
            self?.finishNavigation(.success([
                "url": url,
                "title": (facts["title"] as? String) ?? "",
                "ready_state": facts["ready_state"] ?? NSNull(),
                "visibility": facts["visibility"] ?? NSNull(),
                "status": status,
            ]))
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error) {
        finishNavigation(.failure(HelperFailure(code: "navigation_failed",
                                                message: error.localizedDescription)))
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
                 withError error: any Error) {
        finishNavigation(.failure(HelperFailure(code: "navigation_failed",
                                                message: error.localizedDescription)))
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationResponse: WKNavigationResponse,
                 decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void) {
        if navigationResponse.isForMainFrame,
           let response = navigationResponse.response as? HTTPURLResponse {
            navigationStatus = response.statusCode
        }
        decisionHandler(.allow)
    }

    private func finishNavigation(_ result: Result<[String: Any], HelperFailure>) {
        navigationTimer?.invalidate()
        navigationTimer = nil
        guard let waiter = navigationWaiter else { return }
        navigationWaiter = nil
        waiter(result)
    }
}

/// One diagnostic line on stderr. The helper's stdout stays empty, so a caller
/// can never mistake a log line for protocol output.
func log(_ message: String) {
    FileHandle.standardError.write(Data("helper: \(message)\n".utf8))
}
