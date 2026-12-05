#!/usr/bin/env python3
"""Capture NeoLint's static baseline for the checked-in runtime compatibility corpus.

This runner does not connect to a viewer or simulator. Its output must never be
reported as evidence that a real target compiler/runtime accepted a fixture.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parents[1]
MATRIX_PATH = ROOT / "compatibility/target-profiles/matrix.json"
DEFAULT_OUTPUT = ROOT / "target/target-compatibility/neolint-baseline.json"


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def resolve_binary(value: str | None) -> Path:
    if value:
        candidate = Path(value)
        if candidate.is_file():
            return candidate.resolve()
        found = shutil.which(value)
        if found:
            return Path(found).resolve()
        raise FileNotFoundError(f"NeoLint binary not found: {value}")

    local = ROOT / "target/debug/neolint"
    if local.is_file():
        return local.resolve()

    found = shutil.which("neolint")
    if found:
        return Path(found).resolve()

    raise FileNotFoundError(
        "NeoLint binary not found; build it with "
        "'cargo build --locked --bin neolint' or pass --binary"
    )


def run_text(command: list[str], *, cwd: Path = ROOT) -> str:
    completed = subprocess.run(
        command,
        cwd=cwd,
        check=True,
        capture_output=True,
        text=True,
        timeout=30,
    )
    return completed.stdout.strip()


def load_matrix() -> dict[str, Any]:
    matrix = json.loads(MATRIX_PATH.read_text(encoding="utf-8"))
    if matrix.get("schema_version") != 1:
        raise ValueError(f"unsupported matrix schema in {MATRIX_PATH}")
    return matrix


def select_entries(
    entries: list[dict[str, Any]], requested: list[str], key: str
) -> list[dict[str, Any]]:
    if not requested:
        return entries

    known = {item[key] for item in entries}
    unknown = sorted(set(requested) - known)
    if unknown:
        raise ValueError(f"unknown {key}(s): {', '.join(unknown)}")
    selected = set(requested)
    return [item for item in entries if item[key] in selected]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        help="NeoLint executable (default: target/debug/neolint, then PATH)",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=DEFAULT_OUTPUT,
        help=f"JSON report path (default: {DEFAULT_OUTPUT.relative_to(ROOT)})",
    )
    parser.add_argument(
        "--profile",
        action="append",
        default=[],
        help="target selector to include; repeat to select multiple profiles",
    )
    parser.add_argument(
        "--case",
        action="append",
        default=[],
        help="fixture case id to include; repeat to select multiple cases",
    )
    args = parser.parse_args()

    try:
        binary = resolve_binary(args.binary)
        matrix = load_matrix()
        targets = select_entries(matrix["targets"], args.profile, "profile")
        cases = select_entries(matrix["cases"], args.case, "id")
        version = run_text([str(binary), "--version"])
        commit = run_text(["git", "rev-parse", "HEAD"])
    except (OSError, ValueError, subprocess.SubprocessError, KeyError) as error:
        print(f"target compatibility: {error}", file=sys.stderr)
        return 2

    results: list[dict[str, Any]] = []
    failures: list[str] = []

    for target in targets:
        for case in cases:
            fixture = ROOT / case["path"]
            if not fixture.is_file():
                failures.append(f"missing fixture: {case['path']}")
                continue

            command = [
                str(binary),
                "--engine",
                "ast",
                "--target",
                target["profile"],
            ]
            if target["target_version"] is not None:
                command.extend(["--target-version", target["target_version"]])
            command.extend(["--format", "json", str(fixture)])

            try:
                completed = subprocess.run(
                    command,
                    cwd=ROOT,
                    check=False,
                    capture_output=True,
                    text=True,
                    timeout=30,
                )
                if completed.returncode not in (0, 1):
                    failures.append(
                        f"{target['profile']} {target['target_version'] or ''} / "
                        f"{case['id']}: NeoLint exited {completed.returncode}: "
                        f"{completed.stderr.strip()}"
                    )
                    continue

                diagnostics = json.loads(completed.stdout)
                if not isinstance(diagnostics, list):
                    raise ValueError("NeoLint JSON output is not an array")
            except (
                OSError,
                subprocess.SubprocessError,
                json.JSONDecodeError,
                ValueError,
            ) as error:
                failures.append(
                    f"{target['profile']} {target['target_version'] or ''} / "
                    f"{case['id']}: {error}"
                )
                continue

            results.append(
                {
                    "profile": target["profile"],
                    "target_version": target["target_version"],
                    "catalogue_snapshot": target["catalogue_snapshot"],
                    "catalogue_source_revision": target["catalogue_source_revision"],
                    "case_id": case["id"],
                    "command": command[1:],
                    "fixture": case["path"],
                    "fixture_sha256": sha256_file(fixture),
                    "exit_code": completed.returncode,
                    "diagnostics": diagnostics,
                }
            )

    if failures:
        for failure in failures:
            print(f"ERROR: {failure}", file=sys.stderr)
        return 1

    report = {
        "schema_version": 1,
        "report_kind": "neolint-static-baseline",
        "analysis_engine": "ast",
        "runtime_validation_performed": False,
        "generated_at_utc": datetime.now(timezone.utc).isoformat(),
        "neolint_version": version,
        "neolint_commit": commit,
        "matrix_sha256": sha256_file(MATRIX_PATH),
        "targets_included": len(targets),
        "cases_included": len(cases),
        "result_count": len(results),
        "results": results,
        "notice": (
            "Static NeoLint diagnostics only. This report is not evidence that "
            "a live Second Life or OpenSimulator compiler/runtime accepted or "
            "executed any fixture."
        ),
    }

    output = args.output if args.output.is_absolute() else ROOT / args.output
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    try:
        display_path = output.relative_to(ROOT)
    except ValueError:
        display_path = output
    print(
        f"Wrote {len(results)} static baseline results "
        f"({len(targets)} target rows × {len(cases)} cases) to {display_path}"
    )
    print("No live compiler/runtime checks were performed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
