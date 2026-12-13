#!/usr/bin/env python3
"""Measure what a symbrowse engine leaks to bot detection (issue #1557).

The harness serves a loopback fixture (our own probe page plus optional pinned
third-party libraries), drives one engine through the `symbrowse` CLI, and
writes one JSON report per engine and date under ``docs/bot-detection/``.

It is a native, opt-in measurement, never part of `cargo test`:

    export SYMBROWSE_BOT_DETECTION=1
    python3 port/bench/bot_detection.py --engine chrome --engine firefox \\
        --binary <path>/symbrowse

Chrome runs headless by default. ``--mode headed`` and both Safari engines touch
the real desktop or the person's Safari, so they additionally require
``SYMBROWSE_BOT_DETECTION_HEADED=1`` (chrome headed) or
``SYMBROWSE_BOT_DETECTION_OWNER=1`` (safari-attach, safari-bidi).

``--engine webkit-helper --mode offscreen`` measures the offscreen WKWebView
helper of issue #1561. With ``--binary`` it drives the shipped engine through
the daemon (``--engine webkit-helper``, #1570) like every other engine; without
one it spawns the helper directly over its own UNIX socket
(``webkit_helper_driver.py``) and touches no Safari session either way.

Every run uses a throwaway HOME/XDG root under a short temp path; no profile,
cookie or key from the person's environment is reused.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Callable, Sequence

from bot_detection_libraries import (
    LibraryUnavailable,
    botd_bundle,
    creepjs_extract_expression,
    fetch_verified,
    load_pins,
    parse_creepjs_report,
    render_botd_page,
    verify_creepjs,
)
from bot_probe_page import PROBE_VERSION, classify, render_probe_html, summarize
from webkit_helper_driver import (
    HelperError,
    HelperTimeout,
    HelperUnavailable,
    WebKitHelperDriver,
)

HARNESS_VERSION = "bot-detection/v1"
SCHEMA_VERSION = 1
DEFAULT_TIMEOUT = 60.0
ENABLE_ENV = "SYMBROWSE_BOT_DETECTION"
HEADED_ENV = "SYMBROWSE_BOT_DETECTION_HEADED"
OWNER_ENV = "SYMBROWSE_BOT_DETECTION_OWNER"
ENGINES = ("chrome", "firefox", "safari-attach", "safari-bidi", "webkit-helper")
MODES_BY_ENGINE = {
    "chrome": ("headless", "headed"),
    "firefox": ("headless",),
    "safari-attach": ("attached",),
    "safari-bidi": ("attached",),
    "webkit-helper": ("offscreen",),
}
DEFAULT_MODE = {"chrome": "headless", "firefox": "headless",
                "safari-attach": "attached", "safari-bidi": "attached",
                "webkit-helper": "offscreen"}
DEFAULT_EXECUTABLES = {
    "chrome": "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "firefox": "/Applications/Firefox.app/Contents/MacOS/Firefox",
}
# The helper is built outside the Rust workspace; the Swift package's release
# product is the default so a fresh checkout only needs `swift build -c release`.
DEFAULT_HELPER = (
    Path(__file__).resolve().parents[2] / "webkit-helper" / ".build" / "release"
    / "symbrowse-webkit-helper"
)
CLIENT_HINT_HEADERS = ("sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform", "user-agent")

# CreepJS prints 0% placeholders and an empty `chromium:` row until it has
# computed the fingerprint; reading then would record a false `clean`.
CREEPJS_CHROMIUM_ROW = re.compile(r"(?mi)^chromium:[ \t]*(?:true|false)[ \t]*$")


def creepjs_verdict_ready(text: str) -> bool:
    """True once CreepJS has filled its headless-resistance block."""
    return "fp id: computing" not in text.lower() and CREEPJS_CHROMIUM_ROW.search(text) is not None


class HarnessRefused(Exception):
    """The host rules forbid this run (no opt-in, headed without consent)."""


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def git_revision(directory: Path) -> str:
    try:
        return subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=directory, capture_output=True,
            text=True, check=True, timeout=15,
        ).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return "unknown"


# ---------------------------------------------------------------- fixture


class FixtureState:
    """Payloads collected from the page, guarded by a lock."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.probe: dict | None = None
        self.probe_headers: dict[str, str] = {}
        self.botd: dict | None = None
        self.creepjs: dict | None = None
        self.requests: list[str] = []

    def set_probe(self, payload: dict, headers: dict[str, str]) -> None:
        with self.lock:
            self.probe = payload
            self.probe_headers = headers

    def set_botd(self, payload: dict) -> None:
        with self.lock:
            self.botd = payload


class FixtureHandler(BaseHTTPRequestHandler):
    state: FixtureState
    probe_html: bytes
    botd_html: bytes | None
    botd_bundle: Path | None
    extra_files: dict[str, tuple[bytes, str]]

    def _send(self, status: int, body: bytes, content_type: str) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802 - stdlib callback
        self.state.requests.append("GET " + self.path.split("?", 1)[0])
        route = self.path.split("?", 1)[0]
        if route in ("/probe.html", "/"):
            self._send(200, self.probe_html, "text/html; charset=utf-8")
        elif route == "/botd.html" and self.botd_html is not None:
            self._send(200, self.botd_html, "text/html; charset=utf-8")
        elif route == "/lib/botd.esm.js" and self.botd_bundle is not None:
            self._send(200, self.botd_bundle.read_bytes(), "text/javascript; charset=utf-8")
        elif route in self.extra_files:
            body, content_type = self.extra_files[route]
            self._send(200, body, content_type)
        else:
            self._send(404, b"not found", "text/plain; charset=utf-8")

    def do_POST(self) -> None:  # noqa: N802 - stdlib callback
        length = int(self.headers.get("Content-Length", "0") or 0)
        raw = self.rfile.read(min(length, 1 << 20)) if length else b"{}"
        route = self.path.split("?", 1)[0]
        try:
            payload = json.loads(raw or b"{}")
        except json.JSONDecodeError:
            payload = {"parse_error": raw[:512].decode("utf-8", "replace")}
        if route == "/collect":
            self.state.set_probe(payload, {key: self.headers.get(key, "") for key in CLIENT_HINT_HEADERS})
            self._send(204, b"", "text/plain; charset=utf-8")
        elif route == "/collect/botd":
            self.state.set_botd(payload)
            self._send(204, b"", "text/plain; charset=utf-8")
        else:
            self._send(404, b"not found", "text/plain; charset=utf-8")

    def log_message(self, format: str, *args: object) -> None:
        return


def serve_fixture(probe_html: str, botd_html: str | None, botd_path: Path | None,
                  extra_files: dict[str, tuple[bytes, str]] | None = None) -> tuple[ThreadingHTTPServer, FixtureState]:
    state = FixtureState()
    handler = type("BoundFixtureHandler", (FixtureHandler,), {
        "state": state,
        "probe_html": probe_html.encode(),
        "botd_html": botd_html.encode() if botd_html else None,
        "botd_bundle": botd_path,
        "extra_files": extra_files or {},
    })
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, state


# ---------------------------------------------------------------- engine env


# Signals a shipped engine cannot avoid, accepted by an owner decision. They are
# recorded next to the leaks so an accepted value is never read as a regression
# (#1570: the offscreen WKWebView's outer window geometry).
ACCEPTED_SIGNALS: dict[str, dict[str, str]] = {
    "webkit-helper": {
        "window.outer_size": (
            "an offscreen WKWebView reports window.outerWidth/outerHeight of 0; "
            "patching them to innerWidth is itself detectable, so the value stays "
            "(owner decision 2026-12-13, docs/engines.md)"
        ),
    },
}


def engine_environment(engine: str, mode: str, root: Path, executables: dict[str, str]) -> dict[str, str]:
    """Throwaway environment for one engine run.

    Chrome and Firefox get an isolated HOME/XDG root so no personal profile,
    cookie or state key is touched. The state key is a per-run random value that
    is never written to the report. Safari engines deliberately keep the real
    environment: they attach to the person's running Safari and are owner-only.
    """
    if engine.startswith("safari"):
        env = dict(os.environ)
        for key in list(env):
            if key.startswith("SYMBROWSE_"):
                env.pop(key)
        env.update({
            "SYMBROWSE_MODE": "browser",
            "SYMBROWSE_ENGINE": engine,
            "SYMBROWSE_ALLOW_PRIVATE": "true",
            "SYMBROWSE_CHECK_UPDATES": "0",
            "SYMBROWSE_SYMGUARD": "off",
            "NO_COLOR": "1",
        })
        return env

    home = root / "home"
    for path in (home, root / "tmp", root / "runtime", root / "cache"):
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
    env = {key: value for key, value in os.environ.items() if not key.startswith("SYMBROWSE_")}
    for key in ("PATH", "USER", "SHELL", "SYSTEMROOT"):
        if key in os.environ:
            env[key] = os.environ[key]
    env.update({
        "HOME": str(home),
        "USERPROFILE": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_CACHE_HOME": str(root / "cache"),
        "XDG_RUNTIME_DIR": str(root / "runtime"),
        "TMPDIR": str(root / "tmp"),
        "TMP": str(root / "tmp"),
        "TEMP": str(root / "tmp"),
        "SYMBROWSE_MODE": "browser",
        "SYMBROWSE_ENGINE": engine,
        "SYMBROWSE_ALLOW_PRIVATE": "true",
        "SYMBROWSE_CHECK_UPDATES": "0",
        "SYMBROWSE_SYMGUARD": "off",
        "SYMBROWSE_KEY_SOURCE": "env",
        "SYMBROWSE_ENCRYPTION_KEY": secrets.token_hex(32),
        "NO_COLOR": "1",
        "TZ": "UTC",
    })
    if engine == "chrome":
        env["SYMBROWSE_EXECUTABLE_PATH"] = executables["chrome"]
        env["SYMBROWSE_CHROME_EXECUTABLE"] = executables["chrome"]
        env["SYMBROWSE_HEADLESS"] = "1" if mode == "headless" else "0"
    elif engine == "webkit-helper":
        # Pins the exact helper build under measurement; the daemon would
        # otherwise look for the sibling of the symbrowse binary.
        env["SYMBROWSE_WEBKIT_HELPER"] = executables["webkit-helper"]
    else:
        env["SYMBROWSE_FIREFOX_EXECUTABLE"] = executables["firefox"]
    return env


def approval_policy(hosts: Sequence[str]) -> str:
    """A throwaway ``policy.toml`` body that allows ``eval`` for these hosts.

    The CreepJS verdict is read with ``symbrowse eval``, which is ``confirm`` by
    default; an unanswered approval ends the command with ``approval_timeout``.
    This rule is scoped to the hosts the measurement visits and only ever lives
    inside the run's throwaway root.
    """
    lines = [
        "# Throwaway bot-detection profile: allow eval only for the hosts this",
        "# measurement visits. Never installed into a real state directory.",
    ]
    for host in dict.fromkeys(item for item in hosts if item):
        lines.extend([
            "[[rules]]",
            'class = "eval"',
            f'domain = "{host}"',
            'decision = "allow"',
        ])
    return "\n".join(lines) + "\n"


def write_approval_policy(root: Path, hosts: Sequence[str]) -> Path:
    """Write the throwaway profile into this run's isolated state directory."""
    state = root / "home" / ".local" / "state" / "symbrowse"
    state.mkdir(mode=0o700, parents=True, exist_ok=True)
    target = state / "policy.toml"
    target.write_text(approval_policy(hosts), encoding="utf-8")
    return target


def run_cli(binary: Path, args: list[str], session: str, env: dict[str, str],
            cwd: Path, timeout: float) -> tuple[int, str, str]:
    argv = [str(binary), *args, "--json", "--session", session]
    completed = subprocess.run(argv, cwd=cwd, env=env, capture_output=True,
                               text=True, timeout=timeout)
    return completed.returncode, completed.stdout, completed.stderr


def cli_error(stdout: str) -> dict[str, str]:
    try:
        error = json.loads(stdout).get("error") or {}
    except (json.JSONDecodeError, AttributeError):
        return {}
    if not isinstance(error, dict):
        return {}
    return {"code": str(error.get("code", ""))[:64],
            "message": str(error.get("message", ""))[:300]}


def browser_identity(engine: str, executable: str | None) -> dict[str, Any]:
    identity: dict[str, Any] = {"name": engine.split("-")[0], "version": None,
                                "executable": executable, "sha256": None}
    if engine == "webkit-helper" and executable:
        # The helper is a WKWebView host with no `--version` surface; its
        # identity is the installed Safari version plus its own bytes.
        path = Path(executable)
        identity["name"] = "Safari (WKWebView helper)"
        if path.is_file():
            identity["sha256"] = sha256_file(path)
            identity["bytes"] = path.stat().st_size
        identity["version_source"] = "installed Safari via the helper's `info`"
        return identity
    if not executable:
        identity["version"] = "attached (no owned executable)"
        identity["name"] = "Safari" if engine.startswith("safari") else identity["name"]
        return identity
    path = Path(executable)
    if not path.is_file():
        identity["error"] = "executable not found"
        return identity
    identity["sha256"] = sha256_file(path)
    try:
        version = subprocess.run([executable, "--version"], capture_output=True,
                                 text=True, timeout=20).stdout.strip()
        identity["version"] = version or None
    except (OSError, subprocess.SubprocessError) as error:
        identity["error"] = f"{type(error).__name__}: {error}"
    return identity


def host_identity() -> dict[str, Any]:
    """Host facts. `sw_vers` is authoritative; platform.mac_ver() is the fallback."""
    def sw_vers(flag: str) -> str | None:
        try:
            value = subprocess.run(["sw_vers", flag], capture_output=True,
                                   text=True, timeout=10).stdout.strip()
            return value or None
        except (OSError, subprocess.SubprocessError):
            return None

    return {
        "system": platform.system(),
        "machine": platform.machine(),
        "macos_version": sw_vers("-productVersion") or (platform.mac_ver()[0] or None),
        "macos_build": sw_vers("-buildVersion"),
        "python": platform.python_version(),
    }


# ---------------------------------------------------------------- one run


def wait_for(read: Callable[[], Any], timeout: float, poll: float = 0.2) -> Any:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(poll)
    return None


def prepare_libraries(libraries: list[str], pins: dict[str, Any], cache_dir: Path
                      ) -> tuple[dict[str, Any], dict[str, Any] | None, str | None,
                                 dict[str, tuple[bytes, str]]]:
    """Resolve the detection libraries for one run.

    Returns the report's ``libraries`` block, the verified BotD bundle, its page
    and the CreepJS files to serve. Both engine families (CLI engines and the
    WebKit helper) measure the same pinned bytes, so this is shared instead of
    duplicated.
    """
    library_findings: dict[str, Any] = {}
    botd_ready = None
    botd_page = None
    if "botd" in libraries:
        try:
            botd_ready = botd_bundle(pins, cache_dir)
            botd_page = render_botd_page(pins)
            library_findings["botd"] = {"status": "ready", "version": botd_ready["version"],
                                        "license": botd_ready["license"],
                                        "url": botd_ready["url"], "sha256": botd_ready["sha256"]}
        except LibraryUnavailable as error:
            library_findings["botd"] = {"status": "unavailable", "reason": str(error)}
    else:
        library_findings["botd"] = {"status": "skipped", "reason": "--libraries excludes botd"}

    if "creepjs" in libraries:
        try:
            library_findings["creepjs"] = verify_creepjs(pins, cache_dir)
        except LibraryUnavailable as error:
            library_findings["creepjs"] = {"status": "unavailable", "reason": str(error)}
    else:
        library_findings["creepjs"] = {"status": "skipped", "reason": "--libraries excludes creepjs"}

    # CreepJS is a multi-file site. jsdelivr serves its HTML as text/plain, so a
    # browser renders the source instead of running it; the harness therefore
    # serves the hash-verified pinned bytes from the loopback fixture.
    creepjs_files: dict[str, tuple[bytes, str]] = {}
    if library_findings.get("creepjs", {}).get("status") == "verified":
        try:
            artifacts = pins["libraries"]["creepjs"]["artifacts"]
            page_path = fetch_verified(artifacts[0]["url"], artifacts[0]["sha256"], cache_dir)
            script_path = fetch_verified(artifacts[1]["url"], artifacts[1]["sha256"], cache_dir)
        except (LibraryUnavailable, KeyError, IndexError) as error:
            library_findings["creepjs"].update(status="unavailable", reason=str(error))
        else:
            creepjs_files = {
                "/creepjs/index.html": (page_path.read_bytes(), "text/html; charset=utf-8"),
                "/creepjs/creep.js": (script_path.read_bytes(), "text/javascript; charset=utf-8"),
            }
    return library_findings, botd_ready, botd_page, creepjs_files


def measure_engine(engine: str, mode: str, binary: Path | None, executables: dict[str, str],
                   libraries: list[str], timeout: float, cache_dir: Path,
                   testdata: dict[str, Any], creepjs_timeout: float,
                   helper: Path | None = None) -> dict[str, Any]:
    if engine == "webkit-helper":
        resolved = helper or DEFAULT_HELPER
        if binary is None:
            return measure_webkit_helper(mode, resolved, libraries, timeout,
                                         cache_dir, testdata, creepjs_timeout)
        # Through the daemon: since #1570 the helper is a registered engine, so
        # the same CLI path drives it as every other engine, with the run's
        # helper pinned through the environment.
        executables = {**executables, "webkit-helper": str(resolved)}
    if binary is None:
        raise HarnessRefused(f"{engine} needs a symbrowse binary")
    pins = testdata["pins"]
    probe_html = render_probe_html()
    library_findings, botd_ready, botd_page, creepjs_files = prepare_libraries(
        libraries, pins, cache_dir)

    server, state = serve_fixture(
        probe_html,
        botd_page if botd_ready else None,
        Path(botd_ready["path"]) if botd_ready else None,
        creepjs_files,
    )
    base_url = f"http://127.0.0.1:{server.server_port}"
    creepjs_url = base_url + "/creepjs/index.html" if creepjs_files else None
    session = f"bd-{engine.replace('-', '')[:8]}-{os.getpid()}"
    root = Path(tempfile.mkdtemp(prefix=f"bd-{engine[:6]}-", dir="/tmp"))
    env = engine_environment(engine, mode, root, executables)

    # The CreepJS verdict is read with `symbrowse eval`, which is confirm by
    # default (issue #1567). A throwaway policy profile allows eval for the
    # loopback fixture host, which also serves the pinned CreepJS page; it only
    # ever exists inside the run's throwaway root.
    approval_hosts = {"127.0.0.1"}
    approval_profile: dict[str, Any] = {
        "rules": [{"class": "eval", "domain": host, "decision": "allow"}
                  for host in sorted(approval_hosts)],
    }
    if engine.startswith("safari"):
        approval_profile.update(
            status="skipped",
            reason="Safari engines keep the real environment; no throwaway profile is written")
    else:
        write_approval_policy(root, sorted(approval_hosts))
        approval_profile.update(status="written", scope="throwaway HOME/XDG root")

    run_state: dict[str, Any] = {"status": "error", "errors": [], "requests": []}
    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "report_version": HARNESS_VERSION,
        "generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "probe_version": PROBE_VERSION,
        "engine": engine,
        "engine_mode": mode,
        "browser": browser_identity(engine, executables.get(engine)),
        "host": testdata["host"],
        "symbrowse": testdata["symbrowse"],
        "fixture": {"url": base_url + "/probe.html", "routes": [base_url + "/probe.html"]},
        "libraries": library_findings,
        "approval_profile": approval_profile,
        "accepted_signals": ACCEPTED_SIGNALS.get(engine, {}),
        "signals": [],
        "summary": {},
        "transport": {},
        "observations": {},
        "creepjs": None,
        "run": run_state,
    }

    if engine == "webkit-helper":
        # Record the engine's own identity (Safari version, measured user agent,
        # store) next to the signals the daemon-driven instance produced.
        info, helper_block = webkit_helper_identity(Path(executables["webkit-helper"]))
        report["helper"] = helper_block
        if info is not None:
            report["browser"] = webkit_browser_identity(
                Path(executables["webkit-helper"]), info)

    started = time.monotonic()
    try:
        code, stdout, stderr = run_cli(binary, ["open", report["fixture"]["url"]],
                                       session, env, root, timeout)
        if code != 0:
            run_state.update(status="error", phase="open", exit_code=code,
                             error=cli_error(stdout), stderr=stderr[-500:])
        else:
            probe = wait_for(lambda: state.probe, timeout)
            if probe is None:
                run_state.update(status="error", phase="collect",
                                 errors=["probe page never posted its payload"])
            else:
                report["observations"] = probe
                report["transport"] = {"request_user_agent": state.probe_headers.get("user-agent") or None,
                                       "request_client_hints": {
                                           key: state.probe_headers.get(key) or None
                                           for key in ("sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform")}}
                report["signals"] = classify(probe)
                report["summary"] = summarize(report["signals"])
                run_state["status"] = "measured"

                if botd_ready:
                    code, stdout, _ = run_cli(binary, ["open", base_url + "/botd.html"],
                                              session, env, root, timeout)
                    if code == 0:
                        botd = wait_for(lambda: state.botd, timeout)
                        if botd is None:
                            library_findings["botd"].update(status="error",
                                                            reason="BotD page never posted a verdict")
                        else:
                            library_findings["botd"].update(status="ran", verdict=botd)
                    else:
                        library_findings["botd"].update(status="error", phase="open",
                                                        error=cli_error(stdout))

                if creepjs_url and library_findings.get("creepjs", {}).get("status") == "verified":
                    library_findings["creepjs"]["served_url"] = creepjs_url
                    code, stdout, _ = run_cli(binary, ["open", creepjs_url], session, env, root, creepjs_timeout)
                    if code != 0:
                        library_findings["creepjs"].update(status="error", phase="open",
                                                           error=cli_error(stdout))
                    else:
                        text = wait_for_creepjs(binary, session, env, root, creepjs_timeout)
                        if text is None:
                            library_findings["creepjs"].update(
                                status="error", reason="CreepJS verdict text never appeared")
                        else:
                            parsed = parse_creepjs_report(text)
                            report["creepjs"] = parsed
                            library_findings["creepjs"].update(status="ran", verdict=parsed["verdict"],
                                                               ratios=parsed["ratios"])
    except subprocess.TimeoutExpired as error:
        run_state.update(status="error", phase="timeout",
                         errors=[f"timeout after {error.timeout}s"])
    except OSError as error:
        run_state.update(status="error", phase="spawn",
                         errors=[f"{type(error).__name__}: {error}"])
    finally:
        try:
            run_cli(binary, ["daemon", "stop"], session, env, root, 30)
        except (OSError, subprocess.TimeoutExpired):
            run_state["errors"].append("daemon stop failed")
        run_state["requests"] = sorted(set(state.requests))[:20]
        run_state["duration_ms"] = int((time.monotonic() - started) * 1000)
        server.shutdown()
        server.server_close()
        shutil.rmtree(root, ignore_errors=True)
    return report


def webkit_browser_identity(helper: Path, info: dict[str, Any]) -> dict[str, Any]:
    """Browser block for the helper: installed Safari's version, the helper's own bytes."""
    identity: dict[str, Any] = {
        "name": "Safari (WKWebView helper)",
        "version": None,
        "executable": str(helper),
        "sha256": None,
        "bytes": None,
        "safari_version": info.get("safari_version"),
        "safari_build": info.get("safari_build"),
        "user_agent": info.get("user_agent"),
        "default_user_agent": info.get("default_user_agent"),
    }
    if helper.is_file():
        identity["sha256"] = sha256_file(helper)
        identity["bytes"] = helper.stat().st_size
    version = info.get("safari_version")
    if version:
        build = info.get("safari_build")
        identity["version"] = f"{version} (WebKit {build})" if build else str(version)
    return identity


def capture_helper_screenshot(driver: WebKitHelperDriver, timeout: float) -> dict[str, Any] | None:
    """One PNG through the protocol; it is measured, then deleted, never committed."""
    target = Path(f"/tmp/bdh-shot-{os.getpid()}.png")
    try:
        shot = driver.screenshot(target)
    except (HelperError, HelperTimeout, HelperUnavailable, OSError):
        return None
    size = target.stat().st_size if target.exists() else 0
    magic = target.read_bytes()[:8] if target.exists() else b""
    target.unlink(missing_ok=True)
    return {"format": "png" if magic == b"\x89PNG\r\n\x1a\n" else "unknown",
            "bytes": size, "width": shot.get("width"), "height": shot.get("height")}


def webkit_helper_identity(helper: Path) -> tuple[dict[str, Any] | None, dict[str, Any]]:
    """Identity block for a daemon-driven helper run.

    The engine that serves the probe is the daemon's own child; this second,
    throwaway instance only answers `info` (installed Safari version, measured
    user agent, data store, activation policy) and is shut down again without
    loading a page. Two helpers cannot see each other: each has its own
    non-persistent store and socket.
    """
    block: dict[str, Any] = {
        "binary": str(helper),
        "protocol": "line-delimited JSON over a UNIX socket",
        "launched_by": "the symbrowse daemon (--engine webkit-helper)",
        "socket": "owned by the daemon session (sbw-<pid>-<n>.sock under TMPDIR)",
    }
    socket_path = Path(f"/tmp/bdi-{os.getpid()}.sock")
    driver = WebKitHelperDriver(helper, socket_path, command_timeout=20.0)
    try:
        info = driver.start()
    except (HelperUnavailable, HelperError, HelperTimeout, OSError) as error:
        block["status"] = "unavailable"
        block["reason"] = f"{type(error).__name__}: {error}"
        return None, block
    try:
        block.update(
            status="measured",
            activation_policy=info.get("activation_policy"),
            data_store=info.get("data_store"),
            window=info.get("window"),
            viewport=info.get("viewport"),
            user_agent=info.get("user_agent"),
            default_user_agent=info.get("default_user_agent"),
            safari_version=info.get("safari_version"),
            safari_build=info.get("safari_build"),
            rss_idle_kb=driver.rss_kb(),
        )
    finally:
        driver.close()
    return info, block


def wait_for_helper_creepjs(driver: WebKitHelperDriver, timeout: float) -> str | None:
    """Poll CreepJS' rendered text until its headless block has numbers."""
    expression = "return (" + creepjs_extract_expression() + ");"
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            value = driver.evaluate(expression)
        except (HelperError, HelperTimeout, HelperUnavailable, OSError):
            return None
        if isinstance(value, str) and value:
            try:
                text = json.loads(value).get("text", "")
            except (json.JSONDecodeError, AttributeError):
                text = ""
            if creepjs_verdict_ready(text):
                return text
        time.sleep(2.0)
    return None


def measure_webkit_helper(mode: str, helper: Path, libraries: list[str], timeout: float,
                          cache_dir: Path, testdata: dict[str, Any],
                          creepjs_timeout: float) -> dict[str, Any]:
    """Measure the offscreen WKWebView helper of issue #1561.

    The helper is driven over its own socket instead of the `symbrowse` CLI: the
    spike deliberately does not register a daemon engine, so the harness talks
    to the same protocol the Rust prototype uses.
    """
    pins = testdata["pins"]
    library_findings, botd_ready, botd_page, creepjs_files = prepare_libraries(
        libraries, pins, cache_dir)
    server, state = serve_fixture(
        render_probe_html(),
        botd_page if botd_ready else None,
        Path(botd_ready["path"]) if botd_ready else None,
        creepjs_files,
    )
    base_url = f"http://127.0.0.1:{server.server_port}"
    creepjs_url = base_url + "/creepjs/index.html" if creepjs_files else None
    socket_path = Path(f"/tmp/bdh-{os.getpid()}.sock")
    run_state: dict[str, Any] = {"status": "error", "errors": [], "requests": []}
    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "report_version": HARNESS_VERSION,
        "generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "probe_version": PROBE_VERSION,
        "engine": "webkit-helper",
        "engine_mode": mode,
        "browser": {"name": "Safari (WKWebView helper)", "version": None,
                    "executable": str(helper)},
        "host": testdata["host"],
        "symbrowse": testdata["symbrowse"],
        "fixture": {"url": base_url + "/probe.html", "routes": [base_url + "/probe.html"]},
        "libraries": library_findings,
        # The helper drives its own WKWebView, so no `symbrowse eval` approval is
        # involved and no throwaway policy profile is written.
        "approval_profile": {
            "status": "not_applicable",
            "reason": "the helper speaks its own socket protocol; no symbrowse eval approval",
        },
        "helper": {},
        "signals": [],
        "summary": {},
        "transport": {},
        "observations": {},
        "creepjs": None,
        "run": run_state,
    }

    driver = WebKitHelperDriver(helper, socket_path, command_timeout=timeout)
    started = time.monotonic()
    try:
        info = driver.start()
        report["browser"] = webkit_browser_identity(helper, info)
        report["helper"] = {
            "binary": str(helper),
            "protocol": "line-delimited JSON over a UNIX socket",
            "activation_policy": info.get("activation_policy"),
            "data_store": info.get("data_store"),
            "window": info.get("window"),
            "viewport": info.get("viewport"),
            "socket": str(socket_path),
            "rss_idle_kb": driver.rss_kb(),
            "rss_loaded_kb": None,
            "screenshot": None,
        }

        driver.navigate(report["fixture"]["url"], timeout)
        probe = wait_for(lambda: state.probe, timeout)
        if probe is None:
            run_state.update(status="error", phase="collect",
                             errors=["probe page never posted its payload"])
        else:
            report["observations"] = probe
            report["transport"] = {
                "request_user_agent": state.probe_headers.get("user-agent") or None,
                "request_client_hints": {
                    key: state.probe_headers.get(key) or None
                    for key in ("sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform")},
            }
            report["signals"] = classify(probe)
            report["summary"] = summarize(report["signals"])
            report["helper"]["rss_loaded_kb"] = driver.rss_kb()
            report["helper"]["screenshot"] = capture_helper_screenshot(driver, timeout)
            run_state["status"] = "measured"

            if botd_ready:
                driver.navigate(base_url + "/botd.html", timeout)
                botd = wait_for(lambda: state.botd, timeout)
                if botd is None:
                    library_findings["botd"].update(status="error",
                                                    reason="BotD page never posted a verdict")
                else:
                    library_findings["botd"].update(status="ran", verdict=botd)

            if creepjs_url and library_findings.get("creepjs", {}).get("status") == "verified":
                library_findings["creepjs"]["served_url"] = creepjs_url
                driver.navigate(creepjs_url, creepjs_timeout)
                text = wait_for_helper_creepjs(driver, creepjs_timeout)
                if text is None:
                    library_findings["creepjs"].update(
                        status="error", reason="CreepJS verdict text never appeared")
                else:
                    parsed = parse_creepjs_report(text)
                    report["creepjs"] = parsed
                    library_findings["creepjs"].update(status="ran", verdict=parsed["verdict"],
                                                       ratios=parsed["ratios"])
    except (HelperUnavailable, HelperTimeout, HelperError) as error:
        run_state.update(status="error", phase="helper",
                         errors=[f"{type(error).__name__}: {error}"])
    except OSError as error:
        run_state.update(status="error", phase="spawn",
                         errors=[f"{type(error).__name__}: {error}"])
    finally:
        driver.close()
        run_state["requests"] = sorted(set(state.requests))[:20]
        run_state["duration_ms"] = int((time.monotonic() - started) * 1000)
        server.shutdown()
        server.server_close()
    return report


def wait_for_creepjs(binary: Path, session: str, env: dict[str, str], root: Path,
                     timeout: float) -> str | None:
    """Poll CreepJS' rendered text until the headless block has numbers."""
    expression = creepjs_extract_expression()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            code, stdout, _ = run_cli(binary, ["eval", expression], session, env, root, 30)
        except (OSError, subprocess.TimeoutExpired):
            return None
        if code == 0:
            try:
                envelope = json.loads(stdout)
                payload = envelope.get("data") or {}
                raw = payload.get("value") if isinstance(payload, dict) else None
                if isinstance(raw, str) and raw:
                    text = json.loads(raw).get("text", "")
                    if creepjs_verdict_ready(text):
                        return text
            except (json.JSONDecodeError, AttributeError, TypeError):
                pass
        time.sleep(2.0)
    return None


# ---------------------------------------------------------------- cli


def check_gates(engines: list[str], mode: str) -> None:
    if os.environ.get(ENABLE_ENV) != "1":
        raise HarnessRefused(
            f"{ENABLE_ENV}=1 is required; this harness starts real browsers and is never "
            "part of `cargo test`")
    if mode == "headed" and os.environ.get(HEADED_ENV) != "1":
        raise HarnessRefused(
            f"chrome headed opens a window on the desktop; set {HEADED_ENV}=1 to allow it")
    if any(engine.startswith("safari") for engine in engines) and os.environ.get(OWNER_ENV) != "1":
        raise HarnessRefused(
            f"Safari engines drive the person's own Safari; set {OWNER_ENV}=1 to allow it")


def default_output(reports_dir: Path, engine: str, mode: str) -> Path:
    stamp = datetime.now(timezone.utc).strftime("%Y-%m-%d")
    return reports_dir / f"{stamp}-{engine}-{mode}.json"


def main(argv: Sequence[str] | None = None) -> int:
    here = Path(__file__).resolve()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--engine", action="append", choices=ENGINES,
                        help="engine to measure; repeat for several (default: chrome)")
    parser.add_argument("--mode", choices=("headless", "headed", "attached", "offscreen"),
                        help="engine mode; chrome supports headed, the webkit helper offscreen")
    parser.add_argument("--binary", type=Path,
                        help="symbrowse binary to drive (required for CLI engines)")
    parser.add_argument("--webkit-helper", type=Path,
                        help="symbrowse-webkit-helper executable (default: "
                             "$SYMBROWSE_WEBKIT_HELPER or the Swift release build)")
    parser.add_argument("--chrome", help="Chrome executable (default: /Applications/Google Chrome.app)")
    parser.add_argument("--firefox", help="Firefox executable (default: /Applications/Firefox.app)")
    parser.add_argument("--libraries", default="botd",
                        help="comma separated detection libraries: botd,creepjs,none (default: botd)")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT,
                        help=f"per-command timeout in seconds (default: {DEFAULT_TIMEOUT})")
    parser.add_argument("--creepjs-timeout", type=float, default=120.0,
                        help="extra time for CreepJS to finish its own tests (default: 120)")
    parser.add_argument("--cache-dir", type=Path,
                        default=here.parents[2] / ".cache" / "bot-detection",
                        help="where verified library downloads are cached")
    parser.add_argument("--reports-dir", type=Path,
                        default=here.parents[2] / "docs" / "bot-detection")
    parser.add_argument("--output", type=Path, help="write a single report here instead of per engine")
    args = parser.parse_args(argv)

    engines = args.engine or ["chrome"]
    mode = args.mode or DEFAULT_MODE[engines[0]]
    try:
        check_gates(engines, mode)
    except HarnessRefused as error:
        print(f"refused: {error}", file=sys.stderr)
        return 2
    for engine in engines:
        if mode not in MODES_BY_ENGINE[engine]:
            print(f"refused: {engine} has no {mode!r} mode (expected {MODES_BY_ENGINE[engine]})",
                  file=sys.stderr)
            return 2

    if args.output and len(engines) > 1:
        print("refused: --output writes one report; pass a single --engine", file=sys.stderr)
        return 2

    binary = args.binary.resolve() if args.binary else None
    cli_engines = [engine for engine in engines if engine != "webkit-helper"]
    if cli_engines and binary is None:
        print(f"refused: --binary is required for {', '.join(cli_engines)}", file=sys.stderr)
        return 2
    if binary is not None and not binary.is_file():
        print(f"refused: {binary} is not a file", file=sys.stderr)
        return 2
    webkit_helper = (args.webkit_helper
                     or Path(os.environ.get("SYMBROWSE_WEBKIT_HELPER", ""))
                     or DEFAULT_HELPER).resolve()
    if "webkit-helper" in engines and not webkit_helper.is_file():
        print(f"refused: webkit helper {webkit_helper} is not a file; build it with "
              f"`swift build -c release` in brain/browse/webkit-helper", file=sys.stderr)
        return 2
    libraries = [] if args.libraries.strip().lower() == "none" else [
        item.strip() for item in args.libraries.split(",") if item.strip()]
    unknown = [item for item in libraries if item not in ("botd", "creepjs")]
    if unknown:
        print(f"refused: unknown libraries {unknown}", file=sys.stderr)
        return 2

    executables = {
        "chrome": args.chrome or DEFAULT_EXECUTABLES["chrome"],
        "firefox": args.firefox or DEFAULT_EXECUTABLES["firefox"],
    }
    testdata = {
        "pins": load_pins(),
        "host": host_identity(),
        "symbrowse": {
            "commit": git_revision(here.parents[2]),
            "binary_sha256": sha256_file(binary) if binary is not None else None,
            "binary_bytes": binary.stat().st_size if binary is not None else None,
            "version": symbrowse_version(binary) if binary is not None else None,
        },
    }
    status = 0
    for engine in engines:
        report = measure_engine(engine, mode, binary, executables, libraries,
                                args.timeout, args.cache_dir, testdata, args.creepjs_timeout,
                                webkit_helper)
        target = args.output or default_output(args.reports_dir, engine, mode)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(report, indent=2, sort_keys=False) + "\n", encoding="utf-8")
        print(json.dumps({
            "report": str(target),
            "engine": engine,
            "mode": mode,
            "status": report["run"]["status"],
            "leaks": report["summary"].get("leaks", []),
            "libraries": {name: record.get("status") for name, record in report["libraries"].items()},
        }, indent=2))
        if report["run"]["status"] != "measured":
            status = 1
    return status


def symbrowse_version(binary: Path) -> str | None:
    try:
        output = subprocess.run([str(binary), "version", "--json"], capture_output=True,
                                text=True, timeout=20).stdout
        return json.loads(output).get("version")
    except (OSError, subprocess.SubprocessError, json.JSONDecodeError):
        return None


if __name__ == "__main__":
    raise SystemExit(main())
