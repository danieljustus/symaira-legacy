#!/usr/bin/env python3
"""Socket-root selection for the Browse harness daemon sandboxes (#1571).

The daemon derives its Unix socket from `$HOME` and macOS caps the whole
`sun_path` at 103 bytes, so a direct macOS run has to own its socket-bearing
sandbox under a short private temp root. These tests pin that selection, the
unchanged CI parent and the fail-fast message that names the limit and the
variable to set.

CI runs the daemon suites themselves; run this file directly:
`python3 -B port/harness/test_daemon_socket_root.py`.
"""
from __future__ import annotations

import importlib.util
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location(
    "browse_harness_socket_root", ROOT / "browse/port/harness/run.py"
)
assert SPEC and SPEC.loader
run = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = run
SPEC.loader.exec_module(run)

# The resolved external runtime root that produced a 114-byte socket on the
# maintainer's Mac before #1571.
DEEP_RUNTIME = Path(
    "/Volumes/1TB_NVMe_SN850X/Dev/tmp/Altbestand-Volume/sb-b9_uile0"
    "/home/Library/Caches/symbrowse/run"
)


class SocketRootSelectionTests(unittest.TestCase):
    # The default short root is the macOS `/private/tmp`; the Linux CI legs of
    # brain-browse-daemon-native.yml run this file too and have no such path.
    @unittest.skipUnless(run.DEFAULT_SHORT_TEMP_ROOT.is_dir(), "the macOS default short root is absent")
    def test_direct_macos_sandbox_is_short_private_and_removed(self) -> None:
        with patch.object(run.sys, "platform", "darwin"):
            parent = run.daemon_sandbox_parent({"CI": ""})
        self.assertEqual(parent, str(run.DEFAULT_SHORT_TEMP_ROOT.resolve()))
        with tempfile.TemporaryDirectory(prefix="sb-", dir=parent) as directory:
            self.assertEqual(stat.S_IMODE(os.stat(directory).st_mode), 0o700)
            socket_path = run.daemon_socket_path(
                Path(directory) / "home/Library/Caches/symbrowse/run", "contract-one"
            )
            self.assertLessEqual(len(os.fsencode(str(socket_path))), run.socket_path_limit())
        self.assertFalse(Path(directory).exists())

    def test_ci_and_linux_keep_the_previous_sandbox_parent(self) -> None:
        with patch.object(run.sys, "platform", "darwin"):
            self.assertIsNone(run.daemon_sandbox_parent({"CI": "1"}))
        with patch.object(run.sys, "platform", "linux"):
            self.assertIsNone(run.daemon_sandbox_parent({}))

    def test_short_root_override_is_honoured_and_validated(self) -> None:
        with tempfile.TemporaryDirectory() as configured:
            with patch.object(run.sys, "platform", "darwin"):
                self.assertEqual(
                    run.short_temporary_root({run.SHORT_TEMP_ENV: configured}),
                    str(Path(configured).resolve()),
                )
        for value in ("relative/root", "/nonexistent/browse-socket-root"):
            with self.subTest(value=value), patch.object(run.sys, "platform", "darwin"):
                with self.assertRaises(RuntimeError) as caught:
                    run.short_temporary_root({run.SHORT_TEMP_ENV: value})
                message = str(caught.exception)
                self.assertIn("103-byte Unix socket path limit", message)
                self.assertIn(run.SHORT_TEMP_ENV, message)

    def test_socket_over_the_limit_names_the_limit_and_the_variable(self) -> None:
        self.assertEqual(len(os.fsencode(str(DEEP_RUNTIME / "contract-one.sock"))), 114)
        with patch.object(run.sys, "platform", "darwin"):
            with self.assertRaises(RuntimeError) as caught:
                run.daemon_socket_path(DEEP_RUNTIME, "contract-one")
        message = str(caught.exception)
        self.assertIn("114 bytes", message)
        self.assertIn("103-byte Unix socket path limit", message)
        self.assertIn(run.SHORT_TEMP_ENV, message)
        with patch.object(run.sys, "platform", "darwin"):
            self.assertEqual(
                run.daemon_socket_path(
                    Path("/private/tmp/sb-abcdefgh/home/Library/Caches/symbrowse/run"),
                    "contract-one",
                ).name,
                "contract-one.sock",
            )


if __name__ == "__main__":
    unittest.main()
