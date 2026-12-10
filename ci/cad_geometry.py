#!/usr/bin/env python3
"""Run one geometry checker and expose its verdict as a CI exit code."""

import argparse
import json
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
GEOMETRY = ROOT / "cadgen-ax-geometry-checks"
MESH = ("self-intersection", "watertight", "two-manifold", "orientability", "positive-volume")
EXACT = ("exact-solid-validity", "body-interference")
CONVERTER = "cadquery-to-stl"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--expect", choices=("pass", "fail"), default="pass",
                        help="expected geometric verdict (default: pass)")
    parser.add_argument("check", choices=(*MESH, *EXACT, CONVERTER))
    parser.add_argument("arguments", nargs=argparse.REMAINDER, help="arguments for this checker")
    args = parser.parse_args()
    if args.check in MESH:
        command = [ROOT / "geometry-bin" / args.check]
    else:
        script = "convert.py" if args.check == CONVERTER else "check.py"
        command = [sys.executable, GEOMETRY / args.check / script]

    try:
        result = subprocess.run([*command, *args.arguments], stdout=subprocess.PIPE)
    except OSError as exc:
        print(exc, file=sys.stderr)
        return 2
    sys.stdout.buffer.write(result.stdout)
    if result.returncode:
        return 2
    if args.arguments == ["--help"]:
        return 0
    try:
        report = json.loads(result.stdout)
    except (ValueError, UnicodeDecodeError):
        print("Checker did not return a JSON report.", file=sys.stderr)
        return 2
    field = "operation" if args.check == CONVERTER else "check"
    if not isinstance(report, dict) or report.get(field) != args.check:
        print("Unexpected checker report.", file=sys.stderr)
        return 2
    status = report.get("status")
    if status not in ("pass", "fail"):
        print(f"{args.check}: could not verify geometry ({status}).", file=sys.stderr)
        return 2
    if status != args.expect:
        print(f"{args.check}: expected {args.expect}, got {status}.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
