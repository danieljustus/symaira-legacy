#!/usr/bin/env python3
"""Drive the offscreen WebKit helper of issue #1561 from Python.

The helper is the Swift executable in ``brain/browse/webkit-helper``. It owns
one ``WKWebView`` offscreen and speaks line-delimited JSON over one UNIX socket.
This module is the harness-side client: the bot-detection run uses it to drive
the helper directly (no ``symbrowse`` daemon, no engine registration), and its
``main`` measures what the spike report needs — per search source challenge
status and the helper's memory.

    python3 port/bench/webkit_helper_driver.py \\
        --helper brain/browse/webkit-helper/.build/release/symbrowse-webkit-helper \\
        --mode memory

Nothing here needs a desktop, a Safari automation slot or a signing identity.
"""
from __future__ import annotations

import argparse
import json
import os
import socket
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Sequence

# `sun_path` is 104 bytes on Darwin; keep the socket short even when the
# caller's TMPDIR is deep (the gate runner's TMPDIR is long by design).
DEFAULT_SOCKET = Path("/tmp/symbrowse-webkit-helper-harness.sock")
DEFAULT_STARTUP_TIMEOUT = 20.0
DEFAULT_COMMAND_TIMEOUT = 30.0

# Challenge markers of the sources this spike queries, mirroring
# `crates/symbrowse-fetch/src/search/challenge.rs`. The Rust file stays the
# source of truth; `test_bot_detection.py` asserts every marker here is present
# there, so this copy cannot drift silently.
CHALLENGE_FAMILIES: tuple[tuple[str, tuple[str, ...]], ...] = (
    ("duckduckgo_anomaly", (
        'data-testid="anomaly-modal"',
        "anomaly-modal__title",
        "anomaly-modal__puzzle",
        "bots use DuckDuckGo too",
    )),
    ("cloudflare_challenge", (
        "cf-browser-verification",
        "/cdn-cgi/challenge-platform",
        "cf_chl_opt",
    )),
    ("google_unusual_traffic", (
        "Our systems have detected unusual traffic",
        "/sorry/index?",
    )),
    ("mojeek_automated_queries", (
        "appears to be sending automated queries",
        "process your search at this time",
    )),
    ("mojeek_captcha", (
        "captcha-wrap",
        "JavaScript is required to complete this challenge",
    )),
)


def detect_challenge(body: str) -> dict[str, str] | None:
    """First matching challenge family for a fetched search-source page."""
    for kind, markers in CHALLENGE_FAMILIES:
        for marker in markers:
            if marker in body:
                return {"family": kind, "marker": marker}
    return None


class HelperUnavailable(Exception):
    """The helper could not be started or never opened its socket."""


class HelperError(Exception):
    """The helper answered with a typed error."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(f"{code}: {message}")
        self.code = code
        self.message = message


class HelperTimeout(Exception):
    """No answer before the deadline."""


class WebKitHelperDriver:
    """One helper process and its socket connection."""

    def __init__(
        self,
        helper: Path,
        socket_path: Path = DEFAULT_SOCKET,
        *,
        width: int = 1440,
        height: int = 900,
        startup_timeout: float = DEFAULT_STARTUP_TIMEOUT,
        command_timeout: float = DEFAULT_COMMAND_TIMEOUT,
        user_agent: str | None = None,
        env: dict[str, str] | None = None,
    ) -> None:
        self.helper = Path(helper)
        self.socket_path = Path(socket_path)
        self.width = width
        self.height = height
        self.startup_timeout = startup_timeout
        self.command_timeout = command_timeout
        self.user_agent = user_agent
        self.env = env
        self.process: subprocess.Popen | None = None
        self.info: dict[str, Any] = {}
        self._socket: socket.socket | None = None
        self._buffer = b""
        self._next_id = 0

    # ------------------------------------------------------------ lifecycle

    def start(self) -> dict[str, Any]:
        if not self.helper.is_file():
            raise HelperUnavailable(f"helper not found: {self.helper}")
        if len(str(self.socket_path).encode()) > 103:
            raise HelperUnavailable(
                f"socket path is longer than the 104-byte sun_path limit: {self.socket_path}")
        _unlink(self.socket_path)
        argv = [str(self.helper), "--socket", str(self.socket_path),
                "--width", str(self.width), "--height", str(self.height),
                "--timeout-ms", str(int(self.command_timeout * 1000))]
        if self.user_agent:
            argv.extend(["--user-agent", self.user_agent])
        self.process = subprocess.Popen(
            argv,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            env=self.env,
            text=True,
        )
        deadline = time.monotonic() + self.startup_timeout
        while time.monotonic() < deadline:
            if self.socket_path.exists():
                try:
                    connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    connection.connect(str(self.socket_path))
                except OSError:
                    connection.close()
                else:
                    self._socket = connection
                    break
            if self.process.poll() is not None:
                raise HelperUnavailable(
                    f"helper exited with {self.process.returncode}: {self._stderr()}")
            time.sleep(0.025)
        if self._socket is None:
            raise HelperUnavailable(f"helper opened no socket: {self._stderr()}")
        self.info = self.call("info")
        return self.info

    def close(self) -> None:
        if self._socket is not None:
            try:
                self.call_with_timeout("shutdown", 5.0)
            except (HelperError, HelperTimeout, OSError):
                pass
            self._socket.close()
            self._socket = None
        if self.process is not None:
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=10)
            self.process = None
        _unlink(self.socket_path)

    def __enter__(self) -> WebKitHelperDriver:
        self.start()
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    # ------------------------------------------------------------ protocol

    def call(self, command: str, **fields: Any) -> Any:
        """Send one command and return its ``result``."""
        return self.call_with_timeout(command, self.command_timeout, **fields)

    def call_with_timeout(self, command: str, timeout: float, **fields: Any) -> Any:
        if self._socket is None:
            raise HelperUnavailable("helper is not connected")
        self._next_id += 1
        request = {"id": self._next_id, "cmd": command, **fields}
        try:
            self._socket.sendall((json.dumps(request) + "\n").encode("utf-8"))
        except OSError as error:
            raise HelperUnavailable(f"write failed: {error}") from error
        line = self._read_line(timeout)
        try:
            response = json.loads(line)
        except json.JSONDecodeError as error:
            raise HelperUnavailable(f"helper sent non-JSON: {line[:200]!r}") from error
        if response.get("id") not in (None, self._next_id):
            raise HelperUnavailable(f"answered id {response['id']} for request {self._next_id}")
        if not response.get("ok"):
            error = response.get("error") or {}
            raise HelperError(str(error.get("code", "unknown")),
                              str(error.get("message", "no message")))
        return response.get("result")

    def _read_line(self, timeout: float) -> str:
        connection = self._socket
        if connection is None:
            raise HelperUnavailable("helper is not connected")
        deadline = time.monotonic() + timeout
        while b"\n" not in self._buffer:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise HelperTimeout(f"no answer within {timeout:.1f}s")
            connection.settimeout(remaining)
            try:
                chunk = connection.recv(65536)
            except socket.timeout as error:
                raise HelperTimeout(f"no answer within {timeout:.1f}s") from error
            if not chunk:
                raise HelperUnavailable("helper closed the socket")
            self._buffer += chunk
        line, _, self._buffer = self._buffer.partition(b"\n")
        return line.decode("utf-8", "replace")

    # ------------------------------------------------------------ commands

    def navigate(self, url: str, timeout: float | None = None) -> dict[str, Any]:
        deadline = self.command_timeout if timeout is None else timeout
        return self.call_with_timeout("navigate", deadline, url=url,
                                      timeout_ms=int(deadline * 1000))

    def evaluate(self, script: str) -> Any:
        result = self.call("evaluate", script=script)
        return (result or {}).get("value")

    def cookies(self) -> list[dict[str, Any]]:
        return (self.call("cookies.get") or {}).get("cookies") or []

    def set_cookies(self, cookies: list[dict[str, Any]]) -> int:
        return int((self.call("cookies.set", cookies=cookies) or {}).get("stored") or 0)

    def screenshot(self, path: Path) -> dict[str, Any]:
        return self.call("screenshot", path=str(path))

    def document_text(self) -> str:
        """The current document's rendered text (used for CreepJS)."""
        return str(self.evaluate("return document.body ? document.body.innerText : '';") or "")

    def body_html(self) -> str:
        return str(self.evaluate("return document.documentElement ? "
                                 "document.documentElement.outerHTML : '';") or "")

    # ------------------------------------------------------------ diagnosis

    def pid(self) -> int | None:
        return None if self.process is None else self.process.pid

    def rss_kb(self) -> int | None:
        """Resident set size of the helper process itself."""
        pid = self.pid()
        if pid is None:
            return None
        try:
            output = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                                    capture_output=True, text=True, timeout=10).stdout.strip()
        except (OSError, subprocess.SubprocessError):
            return None
        return int(output) if output.isdigit() else None

    def _stderr(self) -> str:
        """Everything the helper has written to stderr so far.

        The pipe is read without blocking: the helper keeps it open for its
        whole lifetime, so a blocking read would deadlock the harness on a
        helper that is still alive but silent.
        """
        if self.process is None or self.process.stderr is None:
            return ""
        fd = self.process.stderr.fileno()
        try:
            os.set_blocking(fd, False)
            chunks: list[bytes] = []
            while True:
                chunk = os.read(fd, 65536)
                if not chunk:
                    break
                chunks.append(chunk)
        except (BlockingIOError, OSError):
            pass
        finally:
            try:
                os.set_blocking(fd, True)
            except OSError:
                pass
        return b"".join(chunks).decode("utf-8", "replace").strip()


def _unlink(path: Path) -> None:
    try:
        path.unlink()
    except FileNotFoundError:
        pass


# ---------------------------------------------------------------- host facts


def host_identity() -> dict[str, Any]:
    import platform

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


SEARCH_SOURCES: tuple[tuple[str, str], ...] = (
    ("duckduckgo", "https://html.duckduckgo.com/html/?q=symbrowse+webkit+helper"),
    ("mojeek", "https://www.mojeek.com/search?q=symbrowse+webkit+helper"),
    ("wikipedia",
     "https://en.wikipedia.org/w/api.php?action=query&list=search&srsearch=symbrowse&format=json"),
)


def measure_search_sources(helper: Path, socket_path: Path) -> list[dict[str, Any]]:
    """Load each search source once through the helper and classify the answer."""
    observations: list[dict[str, Any]] = []
    with WebKitHelperDriver(helper, socket_path, command_timeout=45.0) as driver:
        for name, url in SEARCH_SOURCES:
            entry: dict[str, Any] = {"source": name, "url": url}
            try:
                navigation = driver.navigate(url, timeout=45.0)
            except (HelperError, HelperTimeout, HelperUnavailable) as error:
                entry.update(status="error", error=str(error))
                observations.append(entry)
                continue
            body = driver.body_html()
            challenge = detect_challenge(body)
            entry.update(
                status=str(navigation.get("status")),
                title=navigation.get("title"),
                final_url=navigation.get("url"),
                body_bytes=len(body.encode("utf-8")),
                challenge=challenge,
                verdict="challenge" if challenge else "ok",
            )
            observations.append(entry)
    return observations


def measure_memory(helper: Path, socket_path: Path, page_url: str) -> dict[str, Any]:
    """Helper RSS before and after loading a page, plus the binary size."""
    with WebKitHelperDriver(helper, socket_path) as driver:
        idle = driver.rss_kb()
        driver.navigate(page_url, timeout=30.0)
        time.sleep(0.5)
        loaded = driver.rss_kb()
        info = dict(driver.info)
    return {
        "helper": str(helper),
        "helper_bytes": helper.stat().st_size,
        "rss_idle_kb": idle,
        "rss_loaded_kb": loaded,
        "user_agent": info.get("user_agent"),
        "default_user_agent": info.get("default_user_agent"),
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--helper", type=Path, required=True,
                        help="path to symbrowse-webkit-helper")
    parser.add_argument("--socket", type=Path, default=DEFAULT_SOCKET)
    parser.add_argument("--mode", choices=("memory", "search-sources"), required=True)
    parser.add_argument("--page-url", default="data:text/html,<title>memory</title><h1>memory</h1>",
                        help="page the memory mode loads (default: a small data: document)")
    parser.add_argument("--output", type=Path, help="write the JSON result here")
    args = parser.parse_args(argv)

    if args.mode == "memory":
        result: dict[str, Any] = measure_memory(args.helper, args.socket, args.page_url)
    else:
        result = {"sources": measure_search_sources(args.helper, args.socket),
                  "host": host_identity()}
    text = json.dumps(result, indent=2) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(text, encoding="utf-8")
    sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
