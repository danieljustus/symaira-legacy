#!/usr/bin/env python3
"""Run affected tests with owned absence providers and no operator key material."""
from __future__ import annotations
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import fixture_programs  # noqa: E402

def build_provider(root: Path) -> Path:
    return fixture_programs.install("provider", root / "key-provider")

def absent_providers(root: Path) -> Path:
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    provider = build_provider(root)
    owned_bin = root / "bin"
    owned_bin.mkdir(mode=0o700)
    for name in ("symvault", "security"):
        target = owned_bin / (name + (".exe" if os.name == "nt" else ""))
        shutil.copyfile(provider, target)
        target.chmod(0o700)
    return owned_bin

def test_environment(root: Path) -> dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith("SYMBROWSE_")}
    # Preserve toolchain identity and the external Go caches while state, browser
    # profiles, and providers are scoped to an owned root. Owned names precede
    # every inherited command. GOCACHE/GOMODCACHE must be pinned here: the owned
    # HOME is short (issue #1571) and their defaults follow $HOME.
    env["CARGO_HOME"] = os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))
    env["RUSTUP_HOME"] = os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup"))
    env["GOCACHE"] = os.environ.get("GOCACHE", str(Path.home() / "Library" / "Caches" / "go-build"))
    env["GOMODCACHE"] = os.environ.get("GOMODCACHE", str(Path.home() / "go" / "pkg" / "mod"))
    owned_bin = absent_providers(root / "providers")
    home = root / "home"; home.mkdir(mode=0o700)
    for key, suffix in (("XDG_CONFIG_HOME", "config"), ("XDG_CACHE_HOME", "cache"),
                        ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"),
                        ("XDG_RUNTIME_DIR", "run"), ("LOCALAPPDATA", "Local")):
        env[key] = str(root / suffix)
    env.update(HOME=str(home), USERPROFILE=str(home),
               PATH=str(owned_bin) + os.pathsep + env.get("PATH", ""),
               # In-process daemon tests must not consult a host-installed guard
               # (`symbrain` on PATH): every other daemon test already runs with
               # it off, and CI has none. Without this the same run flips between
               # pass and `peer_denied` depending on the operator's machine.
               SYMBROWSE_SYMGUARD="off",
               SYMBROWSE_KEY_PROBE_MODE="3", SYMBROWSE_KEYCHAIN_PROBE_MODE="44")
    return env

def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command: parser.error("a test command is required")
    # Darwin direct execution uses the existing external-volume policy for
    # TMPDIR and caches; the owned sandbox root itself is short so the daemon
    # can bind `$HOME/Library/Caches/symbrowse/run/<session>.sock` (#1571).
    import daemon_process
    with tempfile.TemporaryDirectory(prefix="bk-test-", dir=daemon_process.private_temporary_parent()) as owned:
        root = Path(owned)
        if sys.platform == "darwin":
            # Name the socket-length limit before cargo starts (tests/lifecycle.rs).
            daemon_process.harness.check_socket_path(
                root / "home" / "Library" / "Caches" / "symbrowse" / "run" / "default.sock")
        return subprocess.run(command, env=test_environment(root)).returncode

if __name__ == "__main__":
    raise SystemExit(main())
