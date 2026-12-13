#!/usr/bin/env python3
"""Unit tests for the bot-detection harness. No browser, no network.

Run: python3 port/bench/test_bot_detection.py
"""
from __future__ import annotations

import json
import os
import socket
import sys
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path
from typing import Any
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import bot_detection  # noqa: E402
import bot_detection_libraries as libraries  # noqa: E402
import bot_probe_page  # noqa: E402
import webkit_helper_driver  # noqa: E402

HEADLESS_CHROME_UA = (
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 "
    "(KHTML, like Gecko) HeadlessChrome/158.0.0.0 Safari/537.36"
)
HEADED_CHROME_UA = HEADLESS_CHROME_UA.replace("HeadlessChrome", "Chrome")
FIREFOX_UA = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:161.0) Gecko/20100101 Firefox/161.0"
# What the offscreen WKWebView helper reports (`docs/webkit-helper-spike.md`).
SAFARI_UA = (
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 "
    "(KHTML, like Gecko) Version/27.2 Safari/605.1.15"
)


def observations(**overrides):
    """A complete observation payload; overrides are merged two levels deep."""
    base: dict[str, Any] = {
        "probe": {"version": 1},
        "navigator": {
            "webdriver": False, "user_agent": HEADED_CHROME_UA, "platform": "MacIntel",
            "vendor": "Google Inc.", "languages": ["de-DE", "de", "en-US", "en"],
            "language": "de-DE", "hardware_concurrency": 12, "device_memory": 8,
            "pdf_viewer_enabled": True, "max_touch_points": 0, "oscpu": None,
            "has_user_agent_data": True,
        },
        "ua_data": {
            "brands": [{"brand": "Chromium", "version": "158"},
                       {"brand": "Google Chrome", "version": "158"},
                       {"brand": "Not?A_Brand", "version": "24"}],
            "mobile": False, "platform": "macOS",
            "high_entropy": {"fullVersionList": [{"brand": "Chromium", "version": "158.0.8127.37"},
                                                 {"brand": "Google Chrome", "version": "158.0.8127.37"}]},
        },
        "window": {
            "outer_width": 1440, "outer_height": 900, "inner_width": 1440, "inner_height": 780,
            "screen_x": 0, "screen_y": 25, "device_pixel_ratio": 2, "has_focus": True,
            "has_chrome_object": "object", "chrome_keys": ["app", "csi", "loadTimes"],
            "origin": "http://127.0.0.1:1234",
        },
        "screen": {"width": 1728, "height": 1117, "avail_width": 1728, "avail_height": 1058,
                   "color_depth": 30, "pixel_depth": 30},
        "plugins": {"count": 5, "names": ["PDF Viewer"], "mime_type_count": 2,
                    "mime_types_with_plugin": 2, "plugins_is_array": False},
        "permissions": {"static_notification": "default", "query_notification": "default",
                        "consistent": True, "error": None},
        "webgl": {"context": "webgl2", "vendor": "Google Inc. (Apple)",
                  "renderer": "ANGLE (Apple, ANGLE Metal Renderer: Apple M4 Pro, Unspecified Version)",
                  "unmasked_supported": True, "caveat_refused": False},
        "media": {"device_count": 3, "kinds": ["audioinput", "videoinput"], "error": None},
        "automation": {"markers": []},
        "cdp": {"console_getter_invoked": False},
        "errors": [],
    }
    for key, value in overrides.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            base[key].update(value)
        else:
            base[key] = value
    return base


def verdicts(signals):
    return {signal["id"]: signal["verdict"] for signal in signals}


class ProbePageTests(unittest.TestCase):
    def test_page_is_self_contained_and_posts_to_the_loopback_fixture(self):
        html = bot_probe_page.render_probe_html()
        self.assertIn('fetch("/collect"', html)
        self.assertIn("navigator.webdriver", html)
        self.assertIn("getHighEntropyValues", html)
        self.assertIn("WEBGL_debug_renderer_info", html)
        self.assertIn("permissions.query", html)
        self.assertIn("enumerateDevices", html)
        # A probe page that reached a third-party host would leak the engine's
        # identity to the internet during a measurement.
        self.assertNotIn("http://", html.replace("http://127.0.0.1", ""))
        self.assertNotIn("https://", html)

    def test_page_embeds_the_recorded_probe_version(self):
        html = bot_probe_page.render_probe_html(version=7)
        self.assertIn("version: 7", html)

    def test_automation_prefixes_are_rendered_as_javascript_array(self):
        html = bot_probe_page.render_probe_html()
        self.assertIn('"__webdriver', html)
        self.assertIn("cdc_", html)


class ClassificationTests(unittest.TestCase):
    def test_headed_chrome_with_no_traces_has_no_leaks(self):
        signals = bot_probe_page.classify(observations())
        self.assertEqual(verdicts(signals)["navigator.webdriver"], "clean")
        self.assertEqual(bot_probe_page.summarize(signals)["leaks"], [])

    def test_headless_chrome_leaks_are_named_individually(self):
        payload = observations()
        payload["navigator"].update(webdriver=True, user_agent=HEADLESS_CHROME_UA)
        payload["cdp"].update(console_getter_invoked=True)
        payload["webgl"].update(renderer="ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero)))")
        payload["window"].update(outer_height=0)
        leaks = bot_probe_page.summarize(bot_probe_page.classify(payload))["leaks"]
        self.assertEqual(leaks, [
            "navigator.webdriver", "ua.headless_marker", "webgl.renderer_software",
            "window.outer_size", "cdp.console_serialization",
        ])

    def test_automation_globals_are_a_leak_with_evidence(self):
        payload = observations(automation={"markers": ["window.cdc_adoQpoasnfa76pfcZLmcfl_Array"]})
        signal = next(item for item in bot_probe_page.classify(payload)
                      if item["id"] == "automation.globals")
        self.assertEqual(signal["verdict"], "leak")
        self.assertIn("cdc_adoQpoasnfa76pfcZLmcfl_Array", signal["detail"])

    def test_plugin_and_mime_mismatch_is_a_leak(self):
        payload = observations(plugins={"count": 3, "mime_type_count": 2,
                                        "mime_types_with_plugin": 1})
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["plugins.mime_consistency"], "leak")

    def test_repeated_plugin_mime_declarations_are_not_a_leak(self):
        # Real Chrome: five plugin entries each declare the two MIME types, so a
        # count comparison would flag every honest browser.
        payload = observations(plugins={"count": 5, "mime_type_count": 2,
                                        "mime_types_with_plugin": 2})
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["plugins.mime_consistency"], "clean")

    def test_empty_mime_type_list_is_a_leak(self):
        payload = observations(plugins={"count": 2, "mime_type_count": 0,
                                        "mime_types_with_plugin": 0})
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["plugins.mime_consistency"], "leak")

    def test_empty_plugin_list_is_a_leak(self):
        payload = observations(plugins={"count": 0, "mime_type_count": 0,
                                        "mime_types_with_plugin": 0})
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["plugins.count"], "leak")

    def test_notification_permission_contradiction_is_a_leak(self):
        payload = observations(permissions={"static_notification": "denied",
                                            "query_notification": "prompt"})
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["permissions.notifications"], "leak")

    def test_firefox_permission_wording_is_not_a_leak(self):
        # Firefox: Notification.permission "default", permissions.query "prompt".
        payload = observations(permissions={"static_notification": "default",
                                            "query_notification": "prompt"})
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["permissions.notifications"], "clean")

    def test_language_absence_from_languages_is_a_leak(self):
        payload = observations()
        payload["navigator"].update(language="fr-FR", languages=["de-DE", "en-US"])
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["languages.consistency"], "leak")

    def test_ua_and_client_hint_version_disagreement_is_a_leak(self):
        payload = observations()
        payload["ua_data"]["high_entropy"]["fullVersionList"] = [{"brand": "Google Chrome",
                                                                  "version": "157.0.1.1"}]
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["ua.version_consistency"], "leak")

    def test_ua_platform_contradiction_is_a_leak(self):
        payload = observations()
        payload["navigator"].update(platform="Win32")
        self.assertEqual(verdicts(bot_probe_page.classify(payload))["ua.platform_consistency"], "leak")

    def test_firefox_has_no_client_hints_and_no_chrome_object(self):
        payload = observations()
        payload["navigator"].update(user_agent=FIREFOX_UA, platform="MacIntel",
                                    has_user_agent_data=False, pdf_viewer_enabled=None)
        payload["ua_data"] = None
        payload["window"].update(has_chrome_object="undefined")
        result = verdicts(bot_probe_page.classify(payload))
        self.assertEqual(result["ua.client_hint_brands"], "not_applicable")
        self.assertEqual(result["window.chrome_object"], "not_applicable")
        self.assertEqual(result["navigator.pdf_viewer"], "not_applicable")

    def test_safari_family_has_no_chrome_object_and_is_not_flagged(self):
        # Real Safari has no window.chrome either, so the row is
        # not_applicable there — it flagged every Safari before #1570.
        payload = observations()
        payload["navigator"].update(user_agent=SAFARI_UA, platform="MacIntel",
                                    has_user_agent_data=False, pdf_viewer_enabled=True)
        payload["ua_data"] = None
        payload["window"].update(has_chrome_object="undefined")
        result = verdicts(bot_probe_page.classify(payload))
        self.assertEqual(result["window.chrome_object"], "not_applicable")
        self.assertTrue(bot_probe_page.safari_family(SAFARI_UA))
        self.assertFalse(bot_probe_page.safari_family(HEADED_CHROME_UA))
        self.assertFalse(bot_probe_page.safari_family(HEADLESS_CHROME_UA))
        self.assertFalse(bot_probe_page.safari_family(FIREFOX_UA))

    def test_a_chromium_user_agent_without_the_object_stays_a_leak(self):
        payload = observations()
        payload["window"].update(has_chrome_object="undefined")
        result = verdicts(bot_probe_page.classify(payload))
        self.assertEqual(result["window.chrome_object"], "leak")

    def test_missing_values_are_unknown_never_clean(self):
        payload = observations()
        payload["navigator"].update(webdriver=None)
        payload["permissions"] = {"static_notification": None, "query_notification": None}
        result = verdicts(bot_probe_page.classify(payload))
        self.assertEqual(result["navigator.webdriver"], "unknown")
        self.assertEqual(result["permissions.notifications"], "unknown")
        self.assertNotIn("navigator.webdriver", bot_probe_page.summarize(
            bot_probe_page.classify(payload))["clean"])

    def test_summary_counts_every_verdict(self):
        payload = observations()
        payload["navigator"].update(webdriver=True)
        summary = bot_probe_page.summarize(bot_probe_page.classify(payload))
        self.assertEqual(sum(summary["counts"].values()), len(bot_probe_page.classify(payload)))
        self.assertIn("navigator.webdriver", summary["leaks"])


class PinsTests(unittest.TestCase):
    def test_repository_pins_are_valid_and_record_licenses(self):
        pins = libraries.load_pins()
        self.assertEqual(pins["libraries"]["botd"]["license"], "MIT")
        self.assertEqual(pins["libraries"]["creepjs"]["license"], "MIT")
        self.assertEqual(len(pins["libraries"]["botd"]["artifact"]["sha256"]), 64)

    def test_pin_without_sha256_is_rejected(self):
        document = {"libraries": {"botd": {"license": "MIT", "artifact": {"url": "https://e/x.js"}}}}
        with tempfile.TemporaryDirectory() as raw:
            path = Path(raw) / "pins.json"
            path.write_text(json.dumps(document))
            with self.assertRaisesRegex(ValueError, "sha256"):
                libraries.load_pins(path)

    def test_pin_without_license_is_rejected(self):
        document = {"libraries": {"botd": {"artifact": {"url": "https://e/x.js", "sha256": "0" * 64}}}}
        with tempfile.TemporaryDirectory() as raw:
            path = Path(raw) / "pins.json"
            path.write_text(json.dumps(document))
            with self.assertRaisesRegex(ValueError, "license"):
                libraries.load_pins(path)


class FetchTests(unittest.TestCase):
    def test_substituted_artifact_is_refused(self):
        with tempfile.TemporaryDirectory() as raw:
            with patch.object(libraries, "_download", return_value=b"tampered"):
                with self.assertRaisesRegex(libraries.LibraryUnavailable, "pin mismatch"):
                    libraries.fetch_verified("https://example.test/botd.js", "a" * 64, Path(raw))

    def test_poisoned_cache_entry_is_refetched(self):
        payload = b"verified bytes"
        digest = libraries.sha256_bytes(payload)
        with tempfile.TemporaryDirectory() as raw:
            cache = Path(raw)
            (cache / f"{digest[:12]}-botd.js").write_bytes(b"stale")
            with patch.object(libraries, "_download", return_value=payload):
                path = libraries.fetch_verified("https://example.test/botd.js", digest, cache)
            self.assertEqual(path.read_bytes(), payload)

    def test_tls_failure_falls_back_to_curl_and_still_verifies(self):
        payload = b"curl bytes"
        digest = libraries.sha256_bytes(payload)
        with tempfile.TemporaryDirectory() as raw:
            completed = type("Result", (), {"returncode": 0, "stdout": payload, "stderr": b""})()
            with patch.object(libraries.urllib.request, "urlopen",
                              side_effect=libraries.ssl.SSLError("no CA bundle")):
                with patch.object(libraries.shutil, "which", return_value="/usr/bin/curl"):
                    with patch.object(libraries.subprocess, "run", return_value=completed):
                        path = libraries.fetch_verified("https://example.test/x.js", digest, Path(raw))
            self.assertEqual(path.read_bytes(), payload)

    def test_curl_failure_is_a_typed_unavailable(self):
        with tempfile.TemporaryDirectory() as raw:
            completed = type("Result", (), {"returncode": 60, "stdout": b"", "stderr": b"cert"})()
            with patch.object(libraries.urllib.request, "urlopen",
                              side_effect=libraries.ssl.SSLError("no CA bundle")):
                with patch.object(libraries.shutil, "which", return_value="/usr/bin/curl"):
                    with patch.object(libraries.subprocess, "run", return_value=completed):
                        with self.assertRaisesRegex(libraries.LibraryUnavailable, "curl exited 60"):
                            libraries.fetch_verified("https://example.test/x.js", "c" * 64, Path(raw))

    def test_download_failure_is_a_typed_unavailable(self):
        with tempfile.TemporaryDirectory() as raw:
            with patch.object(libraries, "_download", side_effect=libraries.LibraryUnavailable("offline")):
                with self.assertRaises(libraries.LibraryUnavailable):
                    libraries.fetch_verified("https://example.test/x.js", "b" * 64, Path(raw))

    def test_botd_page_imports_the_local_bundle_only(self):
        html = libraries.render_botd_page(libraries.load_pins())
        self.assertIn('from "/lib/botd.esm.js"', html)
        self.assertIn("collect(sources)", html)
        self.assertIn("detect(components, detectors)", html)
        self.assertNotIn("https://", html)


class CreepjsTests(unittest.TestCase):
    def test_ratios_and_verdict_are_parsed(self):
        text = ("FP ID: 1234\nchromium: 1\n0% like headless:\n37.5% headless:\n"
                "12% stealth:\nplatform hints: macOS")
        parsed = libraries.parse_creepjs_report(text)
        self.assertEqual(parsed["verdict"], "leak")
        self.assertEqual(parsed["ratios"]["headless_percent"], 37.5)
        self.assertEqual(parsed["ratios"]["stealth_percent"], 12.0)

    def test_zero_ratios_are_clean(self):
        text = "0% like headless:\n0% headless:\n0% stealth:"
        self.assertEqual(libraries.parse_creepjs_report(text)["verdict"], "clean")

    def test_absent_ratios_are_unknown(self):
        parsed = libraries.parse_creepjs_report("FP ID: Computing...")
        self.assertEqual(parsed["verdict"], "unknown")
        self.assertEqual(parsed["ratios"], {})


class GateTests(unittest.TestCase):
    def clean_env(self, **extra):
        base = {key: value for key, value in os.environ.items()
                if key not in (bot_detection.ENABLE_ENV, bot_detection.HEADED_ENV,
                               bot_detection.OWNER_ENV)}
        base.update(extra)
        return patch.dict(os.environ, base, clear=True)

    def test_no_opt_in_refuses_to_run(self):
        with self.clean_env():
            with self.assertRaisesRegex(bot_detection.HarnessRefused, "SYMBROWSE_BOT_DETECTION=1"):
                bot_detection.check_gates(["chrome"], "headless")

    def test_headless_chrome_runs_with_opt_in_only(self):
        with self.clean_env(**{bot_detection.ENABLE_ENV: "1"}):
            bot_detection.check_gates(["chrome", "firefox"], "headless")

    def test_headed_chrome_needs_its_own_consent(self):
        with self.clean_env(**{bot_detection.ENABLE_ENV: "1"}):
            with self.assertRaisesRegex(bot_detection.HarnessRefused, "opens a window"):
                bot_detection.check_gates(["chrome"], "headed")

    def test_safari_engines_need_owner_consent(self):
        with self.clean_env(**{bot_detection.ENABLE_ENV: "1"}):
            with self.assertRaisesRegex(bot_detection.HarnessRefused, "person's own Safari"):
                bot_detection.check_gates(["safari-attach"], "attached")

    def test_default_modes_match_the_engine_matrix(self):
        self.assertEqual(bot_detection.DEFAULT_MODE["chrome"], "headless")
        self.assertEqual(bot_detection.MODES_BY_ENGINE["firefox"], ("headless",))
        self.assertNotIn("attached", bot_detection.MODES_BY_ENGINE["chrome"])

    def test_webkit_helper_runs_unattended_with_the_shared_opt_in(self):
        # The helper spawns its own offscreen WKWebView: no Safari session, no
        # desktop window, so it needs no extra consent flag.
        with self.clean_env(**{bot_detection.ENABLE_ENV: "1"}):
            bot_detection.check_gates(["webkit-helper"], "offscreen")

    def test_webkit_helper_mode_is_offscreen(self):
        self.assertEqual(bot_detection.MODES_BY_ENGINE["webkit-helper"], ("offscreen",))
        self.assertEqual(bot_detection.DEFAULT_MODE["webkit-helper"], "offscreen")
        self.assertNotIn("webkit-helper", bot_detection.DEFAULT_EXECUTABLES)


class EnvironmentTests(unittest.TestCase):
    def test_chrome_environment_is_isolated_and_headless(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            env = bot_detection.engine_environment(
                "chrome", "headless", root, {"chrome": "/bin/echo", "firefox": "/bin/echo"})
        self.assertEqual(env["SYMBROWSE_HEADLESS"], "1")
        self.assertEqual(env["SYMBROWSE_ENGINE"], "chrome")
        self.assertEqual(env["TMPDIR"], str(root / "tmp"))
        self.assertEqual(env["SYMBROWSE_KEY_SOURCE"], "env")
        self.assertEqual(len(env["SYMBROWSE_ENCRYPTION_KEY"]), 64)
        self.assertTrue(env["HOME"].startswith(str(root)))

    def test_headed_chrome_disables_the_headless_flag(self):
        with tempfile.TemporaryDirectory() as raw:
            env = bot_detection.engine_environment(
                "chrome", "headed", Path(raw), {"chrome": "/bin/echo", "firefox": "/bin/echo"})
        self.assertEqual(env["SYMBROWSE_HEADLESS"], "0")

    def test_firefox_environment_points_at_firefox(self):
        with tempfile.TemporaryDirectory() as raw:
            env = bot_detection.engine_environment(
                "firefox", "headless", Path(raw), {"chrome": "/bin/echo", "firefox": "/opt/ff"})
        self.assertEqual(env["SYMBROWSE_ENGINE"], "firefox")
        self.assertEqual(env["SYMBROWSE_FIREFOX_EXECUTABLE"], "/opt/ff")
        self.assertNotIn("SYMBROWSE_HEADLESS", env)

    def test_safari_engine_keeps_the_real_environment(self):
        with tempfile.TemporaryDirectory() as raw:
            env = bot_detection.engine_environment(
                "safari-attach", "attached", Path(raw), {"chrome": "/bin/echo", "firefox": "/bin/echo"})
        self.assertEqual(env["SYMBROWSE_ENGINE"], "safari-attach")
        self.assertEqual(env["HOME"], os.environ.get("HOME"))

    def test_state_key_is_unique_per_run(self):
        with tempfile.TemporaryDirectory() as raw:
            first = bot_detection.engine_environment(
                "chrome", "headless", Path(raw) / "a", {"chrome": "/bin/echo", "firefox": "/bin/echo"})
            second = bot_detection.engine_environment(
                "chrome", "headless", Path(raw) / "b", {"chrome": "/bin/echo", "firefox": "/bin/echo"})
        self.assertNotEqual(first["SYMBROWSE_ENCRYPTION_KEY"], second["SYMBROWSE_ENCRYPTION_KEY"])


class FixtureRoutingTests(unittest.TestCase):
    def test_extra_files_are_served_with_their_content_types(self):
        server, _ = bot_detection.serve_fixture(
            "<html></html>", None, None,
            {"/creepjs/index.html": (b"<html>creep</html>", "text/html; charset=utf-8"),
             "/creepjs/creep.js": (b"// creep", "text/javascript; charset=utf-8")})
        try:
            base = f"http://127.0.0.1:{server.server_port}"
            with urllib.request.urlopen(base + "/creepjs/index.html", timeout=10) as response:
                self.assertEqual(response.headers.get_content_type(), "text/html")
                self.assertEqual(response.read(), b"<html>creep</html>")
            with urllib.request.urlopen(base + "/creepjs/creep.js", timeout=10) as response:
                self.assertEqual(response.headers.get_content_type(), "text/javascript")
        finally:
            server.shutdown()
            server.server_close()


class CreepjsReadinessTests(unittest.TestCase):
    PENDING = ("FP ID: Computing...\nFuzzy: 0\nWebRTC\nHeadless\nchromium:\n"
               "0% like headless:\n0% headless:\n0% stealth:\n")
    COMPUTED = ("FP ID: af43c3c4c491fc46\nchromium: true\n38% like headless:  78026f15\n"
                "100% headless:  44172120\n0% stealth:  0c019315\n")

    def test_pending_placeholders_are_not_a_verdict(self):
        self.assertFalse(bot_detection.creepjs_verdict_ready(self.PENDING))

    def test_computed_headless_block_is_a_verdict(self):
        self.assertTrue(bot_detection.creepjs_verdict_ready(self.COMPUTED))


class ApprovalProfileTests(unittest.TestCase):
    def test_policy_allows_eval_for_the_named_hosts_only(self):
        body = bot_detection.approval_policy(["127.0.0.1", "cdn.jsdelivr.net"])
        self.assertIn('class = "eval"', body)
        self.assertIn('domain = "127.0.0.1"', body)
        self.assertIn('domain = "cdn.jsdelivr.net"', body)
        self.assertIn('decision = "allow"', body)
        self.assertEqual(body.count("[[rules]]"), 2)
        self.assertNotIn('"*"', body)

    def test_policy_is_written_into_the_isolated_state_dir(self):
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            path = bot_detection.write_approval_policy(root, ["127.0.0.1"])
            self.assertEqual(path, root / "home/.local/state/symbrowse/policy.toml")
            self.assertEqual(path.read_text(encoding="utf-8"),
                             bot_detection.approval_policy(["127.0.0.1"]))

    def test_empty_host_list_yields_a_profile_without_rules(self):
        body = bot_detection.approval_policy([])
        self.assertNotIn("[[rules]]", body)


class ReportTests(unittest.TestCase):
    def test_default_output_names_engine_and_mode(self):
        target = bot_detection.default_output(Path("/reports"), "chrome", "headless")
        self.assertEqual(target.parent, Path("/reports"))
        self.assertTrue(target.name.endswith("-chrome-headless.json"))
        self.assertRegex(target.name, r"^\d{4}-\d{2}-\d{2}-")

    def test_cli_error_is_extracted_from_the_envelope(self):
        envelope = json.dumps({"success": False, "error": {"code": "safari_automation_busy",
                                                         "message": "held by another driver"}})
        self.assertEqual(bot_detection.cli_error(envelope)["code"], "safari_automation_busy")

    def test_cli_error_tolerates_plain_text(self):
        self.assertEqual(bot_detection.cli_error("not json"), {})

    def test_report_never_contains_the_state_key(self):
        with tempfile.TemporaryDirectory() as raw:
            env = bot_detection.engine_environment(
                "chrome", "headless", Path(raw), {"chrome": "/bin/echo", "firefox": "/bin/echo"})
            key = env["SYMBROWSE_ENCRYPTION_KEY"]
            report = json.dumps({"engine": "chrome", "observations": observations()})
        self.assertNotIn(key, report)


class WebKitHelperDriverTests(unittest.TestCase):
    """Protocol framing of the helper client, without starting the helper."""

    def pair(self, command_timeout: float = 5.0):
        left, right = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        driver = webkit_helper_driver.WebKitHelperDriver(
            Path("/nonexistent"), Path("/tmp/unused.sock"), command_timeout=command_timeout)
        driver._socket = left
        self.addCleanup(left.close)
        self.addCleanup(right.close)
        return driver, right

    def test_two_responses_in_one_read_keep_their_order(self):
        driver, peer = self.pair()
        peer.sendall(b'{"id":1,"ok":true,"result":{"value":1}}\n'
                     b'{"id":2,"ok":true,"result":{"value":2}}\n')
        self.assertEqual(driver.call("ping"), {"value": 1})
        self.assertEqual(driver.call("ping"), {"value": 2})

    def test_a_partial_line_waits_for_its_newline(self):
        driver, peer = self.pair()
        peer.sendall(b'{"id":1,"ok":true,')
        time.sleep(0.02)
        peer.sendall(b'"result":{"value":"framed"}}\n')
        self.assertEqual(driver.call("ping"), {"value": "framed"})

    def test_helper_error_keeps_its_code(self):
        driver, peer = self.pair()
        peer.sendall(b'{"id":1,"ok":false,"error":{"code":"navigation_timeout","message":"too slow"}}\n')
        with self.assertRaises(webkit_helper_driver.HelperError) as caught:
            driver.call("navigate", url="http://127.0.0.1/")
        self.assertEqual(caught.exception.code, "navigation_timeout")

    def test_mismatched_id_is_refused(self):
        driver, peer = self.pair()
        peer.sendall(b'{"id":9,"ok":true,"result":{}}\n')
        with self.assertRaises(webkit_helper_driver.HelperUnavailable):
            driver.call("ping")

    def test_silence_becomes_a_timeout(self):
        driver, _peer = self.pair(command_timeout=0.05)
        with self.assertRaises(webkit_helper_driver.HelperTimeout):
            driver.call("ping")

    def test_a_closed_socket_is_reported(self):
        driver, peer = self.pair()
        peer.close()
        with self.assertRaises(webkit_helper_driver.HelperUnavailable):
            driver.call("ping")

    def test_long_socket_paths_are_refused_before_spawning(self):
        driver = webkit_helper_driver.WebKitHelperDriver(
            Path("/bin/echo"), Path("/tmp/" + "s" * 120 + ".sock"))
        with self.assertRaises(webkit_helper_driver.HelperUnavailable):
            driver.start()


def threading_delay(_peer: socket.socket) -> None:
    """Give the reader a moment to see the incomplete line."""
    time.sleep(0.02)


class SearchSourceChallengeTests(unittest.TestCase):
    def test_markers_exist_in_the_rust_classifier(self):
        # The Python copy exists because the spike queries three sources from
        # Python; the Rust file stays the source of truth, so every marker here
        # must be present there and a rename cannot drift silently.
        rust = (HERE.parents[1] / "crates" / "symbrowse-fetch" / "src" / "search"
                / "challenge.rs").read_text(encoding="utf-8")
        for family, markers in webkit_helper_driver.CHALLENGE_FAMILIES:
            self.assertIn(f'"{family}"', rust, family)
            for marker in markers:
                self.assertIn(marker.replace('"', '\\"'), rust, f"{family}: {marker}")

    def test_detects_the_families_the_spike_queries(self):
        self.assertEqual(
            (webkit_helper_driver.detect_challenge('<div data-testid="anomaly-modal">')
             or {}).get("family"), "duckduckgo_anomaly")
        self.assertEqual(
            (webkit_helper_driver.detect_challenge('class="captcha-wrap"') or {}).get("family"),
            "mojeek_captcha")
        self.assertIsNone(webkit_helper_driver.detect_challenge('{"query": {"search": []}}'))


class BaselineReportTests(unittest.TestCase):
    """A committed report is evidence, so its shape is part of the contract."""

    reports = sorted((HERE.parents[1] / "docs" / "bot-detection").glob("*.json"))

    def test_baselines_exist_for_the_owner_runnable_engines(self):
        names = {path.name for path in self.reports}
        self.assertTrue(names, "no baseline report committed under docs/bot-detection/")
        self.assertIn("2026-12-11-chrome-headless.json", names)
        self.assertIn("2026-12-11-firefox-headless.json", names)
        self.assertIn("2026-12-12-webkit-helper-offscreen.json", names)

    def test_every_report_is_complete_and_consistent(self):
        required = {"schema_version", "report_version", "generated_at", "engine", "engine_mode",
                    "browser", "host", "symbrowse", "fixture", "libraries", "approval_profile",
                    "signals", "summary", "transport", "observations", "run"}
        vocabulary = {"clean", "leak", "info", "not_applicable", "unknown"}
        for path in self.reports:
            with self.subTest(report=path.name):
                report = json.loads(path.read_text(encoding="utf-8"))
                self.assertTrue(required.issubset(report), required - set(report))
                self.assertIn(report["engine"], bot_detection.ENGINES)
                self.assertIn(report["engine_mode"], bot_detection.MODES_BY_ENGINE[report["engine"]])
                self.assertTrue(report["browser"]["version"], "browser version is required")
                self.assertRegex(report["symbrowse"]["commit"], r"^[0-9a-f]{40}$")
                self.assertEqual(report["run"]["status"], "measured")
                for signal in report["signals"]:
                    self.assertIn(signal["verdict"], vocabulary, signal["id"])
                    self.assertIn(signal["category"], bot_probe_page.CATEGORIES)
                counted = sum(report["summary"]["counts"].values())
                self.assertEqual(counted, len(report["signals"]))
                self.assertEqual(sorted(report["summary"]["leaks"]),
                                 sorted(s["id"] for s in report["signals"] if s["verdict"] == "leak"))
                profile = report["approval_profile"]
                for accepted in report.get("accepted_signals", {}):
                    self.assertIn(accepted, report["summary"]["leaks"],
                                  f"{accepted} is accepted but not a leak")
                if report["engine"] == "webkit-helper":
                    helper = report["helper"]
                    if helper.get("launched_by", "").startswith("the symbrowse daemon"):
                        # Since #1570 the helper is a daemon engine: the
                        # measurement drives `symbrowse eval`, so the same
                        # throwaway approval profile as Chrome/Firefox exists.
                        self.assertEqual(profile["status"], "written")
                    else:
                        # The #1561 spike spoke the helper's own socket protocol
                        # with no symbrowse eval, so no profile was needed.
                        self.assertEqual(profile["status"], "not_applicable")
                    self.assertEqual(helper["activation_policy"], "prohibited")
                    self.assertEqual(helper["data_store"], "non-persistent")
                    self.assertFalse(helper["window"]["ordered_front"])
                    self.assertGreater(helper["rss_idle_kb"], 0)
                    self.assertGreater(report["browser"]["bytes"], 0)
                    self.assertRegex(report["browser"]["sha256"], r"^[0-9a-f]{64}$")
                elif report["engine"].startswith("safari"):
                    self.assertEqual(profile["status"], "skipped")
                else:
                    self.assertEqual(profile["status"], "written")
                    self.assertIn({"class": "eval", "domain": "127.0.0.1",
                                   "decision": "allow"}, profile["rules"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
