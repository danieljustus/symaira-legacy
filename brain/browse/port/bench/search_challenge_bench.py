#!/usr/bin/env python3
"""Count per-source challenges of `symbrowse search` over a fixed query set (#1558).

The bench runs one daemon session in a throwaway HOME/XDG root, asks every
query of a committed list through the real CLI (`symbrowse search <q> --json`)
and tallies the per-source `status` the daemon reports. Two runs of the same
list are the measurement: one with the binary built before the anti-bot layer,
one with the layer, same engine and same order.

This is real traffic to DuckDuckGo, Mojeek and Wikipedia. Run it once per
binary, never in a loop, and keep the query list fixed:

    python3 port/bench/search_challenge_bench.py \
        --binary /path/to/symbrowse-before --label without-layer \
        --out docs/search-bench/2026-12-12-without-layer.json

Every run uses a throwaway HOME/XDG root under a short temp path and a random
per-run state key; no profile, cookie or key from the person's environment is
reused.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import secrets
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable

HARNESS_VERSION = "search-challenge-bench/v1"
SCHEMA_VERSION = 1
DEFAULT_QUERIES = "port/bench/search_challenge_queries.txt"
DEFAULT_TIMEOUT = 120.0
STATUSES = ("ok", "challenge", "cool_down", "error", "timeout")
DEFAULT_CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"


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


def read_queries(path: Path) -> list[str]:
    """One query per line; blank lines and `#` comments are skipped."""
    queries = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        queries.append(line)
    return queries


def bench_environment(root: Path, engine: str, chrome: str | None) -> dict[str, str]:
    """Throwaway environment for one run; nothing personal is inherited."""
    home = root / "home"
    for path in (home, root / "tmp", root / "runtime", root / "cache"):
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
    env = {key: value for key, value in os.environ.items() if not key.startswith("SYMBROWSE_")}
    for key in ("PATH", "USER", "SHELL"):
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
        "SYMBROWSE_MODE": "browser",
        "SYMBROWSE_ENGINE": engine,
        "SYMBROWSE_HEADLESS": "1",
        "SYMBROWSE_CHECK_UPDATES": "0",
        "SYMBROWSE_SYMGUARD": "off",
        "SYMBROWSE_OOB_NOTIFY": "off",
        "SYMBROWSE_KEY_SOURCE": "env",
        # Random per run and never written to the report.
        "SYMBROWSE_ENCRYPTION_KEY": secrets.token_hex(32),
        "NO_COLOR": "1",
    })
    if chrome:
        env["SYMBROWSE_CHROME_EXECUTABLE"] = chrome
        env["SYMBROWSE_EXECUTABLE_PATH"] = chrome
    return env


def run_cli(binary: Path, args: list[str], env: dict[str, str], cwd: Path,
            timeout: float) -> tuple[int, str, str, float]:
    started = time.monotonic()
    completed = subprocess.run(
        [str(binary), *args], cwd=cwd, env=env, capture_output=True, text=True,
        timeout=timeout,
    )
    return completed.returncode, completed.stdout, completed.stderr, time.monotonic() - started


def parse_search(stdout: str) -> dict[str, Any] | None:
    try:
        payload = json.loads(stdout)
    except json.JSONDecodeError:
        return None
    return payload if isinstance(payload, dict) else None


def tally(row: dict[str, Any], totals: dict[str, dict[str, int]]) -> None:
    for source in row.get("sources", []):
        name = source.get("source", "?")
        status = source.get("status", "?")
        bucket = totals.setdefault(name, {status: 0 for status in STATUSES})
        bucket[status] = bucket.get(status, 0) + 1


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="symbrowse binary to measure")
    parser.add_argument("--queries", default=DEFAULT_QUERIES, help="query list (one per line)")
    parser.add_argument("--out", required=True, help="JSON report to write")
    parser.add_argument("--label", required=True, help="run label, e.g. without-layer")
    parser.add_argument("--engine", default="chrome", help="session engine (default: chrome)")
    parser.add_argument("--chrome", default=DEFAULT_CHROME, help="Chrome executable")
    parser.add_argument("--session", default="bench", help="session name")
    parser.add_argument("--limit", type=int, default=10, help="merged result limit")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT, help="per query timeout")
    args = parser.parse_args(list(argv) if argv is not None else None)

    binary = Path(args.binary).resolve()
    queries_path = Path(args.queries).resolve()
    if not binary.is_file():
        parser.error(f"binary not found: {binary}")
    if not queries_path.is_file():
        parser.error(f"query list not found: {queries_path}")
    queries = read_queries(queries_path)
    if not queries:
        parser.error(f"query list is empty: {queries_path}")
    chrome = args.chrome if args.engine == "chrome" else None
    if chrome and not Path(chrome).is_file():
        parser.error(f"Chrome executable not found: {chrome}")

    repo = Path(__file__).resolve().parents[2]
    root = Path("/tmp") / f"sbchallenge-{os.getpid()}-{secrets.token_hex(3)}"
    root.mkdir(mode=0o700)
    env = bench_environment(root, args.engine, chrome)
    totals: dict[str, dict[str, int]] = {}
    rows: list[dict[str, Any]] = []
    started = datetime.now(timezone.utc)
    aborted = None
    try:
        for index, query in enumerate(queries, start=1):
            code, stdout, stderr, elapsed = run_cli(
                binary,
                ["search", query, "--engine", args.engine, "--limit", str(args.limit),
                 "--session", args.session, "--json"],
                env, root, args.timeout,
            )
            payload = parse_search(stdout) if code == 0 else None
            data = (payload or {}).get("data") or {}
            row = {
                "index": index,
                "query": query,
                "exit_code": code,
                "elapsed_s": round(elapsed, 2),
                "sources": data.get("sources", []),
                "anti_bot": data.get("anti_bot"),
                "results": len(data.get("results", []) or []),
            }
            if payload is None:
                row["error"] = (stderr or stdout).strip().splitlines()[:3]
            rows.append(row)
            tally(row, totals)
            statuses = " ".join(
                "{0}={1}".format(source.get("source"), source.get("status"))
                for source in row["sources"]
            )
            print(
                f"[{index:>2}/{len(queries)}] {query!r} exit={code} "
                f"{row['elapsed_s']}s results={row['results']} {statuses}",
                file=sys.stderr, flush=True,
            )
        stop_code, _, stop_err, _ = run_cli(
            binary, ["daemon", "stop", "--session", args.session], env, root, 30.0)
        if stop_code != 0:
            print(f"daemon stop failed ({stop_code}): {stop_err}", file=sys.stderr)
    except subprocess.TimeoutExpired as error:
        # A hung query ends the run; the rows collected so far stay honest.
        aborted = f"timeout after {error.timeout}s"
    except KeyboardInterrupt:
        aborted = "interrupted"
    finally:
        summary = {source: {status: bucket.get(status, 0) for status in STATUSES}
                   for source, bucket in sorted(totals.items())}
        report = {
            "schema_version": SCHEMA_VERSION,
            "harness": HARNESS_VERSION,
            "label": args.label,
            "generated_at": started.isoformat(),
            "finished_at": datetime.now(timezone.utc).isoformat(),
            "engine": args.engine,
            "limit": args.limit,
            "query_list": str(queries_path.relative_to(repo)) if queries_path.is_relative_to(repo)
            else str(queries_path),
            "query_count": len(queries),
            "queries_asked": len(rows),
            "binary": str(binary),
            "binary_sha256": sha256_file(binary),
            "git_revision": git_revision(repo),
            "host": {"system": platform.system(), "release": platform.release(),
                     "machine": platform.machine()},
            "totals": summary,
            "challenges": sum(bucket.get("challenge", 0) for bucket in totals.values()),
            "cool_downs": sum(bucket.get("cool_down", 0) for bucket in totals.values()),
            "aborted": aborted,
            "rows": rows,
        }
        out = Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps({k: report[k] for k in (
            "label", "query_count", "queries_asked", "challenges", "cool_downs", "aborted")},
            ensure_ascii=False))
        shutil.rmtree(root, ignore_errors=True)
    return 1 if aborted else 0


if __name__ == "__main__":
    sys.exit(main())
