#!/usr/bin/env python3
"""Exercise the installed CAD commands with the reference files beside this project."""

import argparse
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import platform
import shlex
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SAMPLES = Path("cad-samples")
FIXTURES = Path("ci/fixtures")
GEOMETRY_FIXTURES = Path("cadgen-ax-geometry-checks/fixtures")
CUBE = GEOMETRY_FIXTURES / "cube.stl"
CONTACT = SAMPLES / "pass-contact/result"
OVERLAP = SAMPLES / "fail-overlap/result"
MULTI_ROOT = FIXTURES / "two-roots-overlap.step"


def run_case(name, command, expected, exit_code, *, legacy_report=None,
             body_count=None, overlap_mm3=None):
    command = list(map(str, command))
    row = {"case": name, "command": shlex.join(command), "expected": expected,
           "expectedExit": exit_code, "ok": False}
    try:
        result = subprocess.run(command, cwd=ROOT, capture_output=True, text=True,
                                encoding="utf-8", errors="replace", timeout=180)
        row["exit"] = result.returncode
        if legacy_report is not None:
            report = json.loads(legacy_report.read_bytes())
            if report["contractType"] != "cadgen-ax.structural_report.v1":
                raise ValueError("Unexpected legacy report format")
            status = {True: "pass", False: "fail"}[report["passed"]]
            checks = {check["name"]: check for check in report["checks"]}
            details = dict(checks["body_interference"], bodyCount=checks["solid_validity"]["bodyCount"])
            row["report"] = legacy_report.relative_to(legacy_report.parent.parent).as_posix()
        else:
            report = json.loads(result.stdout)
            status, details = report["status"], report["details"]
        row.update(actual=status, details=details)
        ok = status == expected and result.returncode == exit_code
        if body_count is not None:
            ok = ok and details.get("bodyCount") == body_count
        if overlap_mm3 is not None:
            hits = details.get("interferences", [])
            ok = ok and len(hits) == 1 and math.isclose(hits[0]["overlapVolumeMm3"], overlap_mm3,
                                                       rel_tol=0, abs_tol=1e-6)
        row["ok"] = ok
        if not ok:
            row["diagnostics"] = result.stderr[-1600:]
    except (OSError, subprocess.TimeoutExpired, ValueError, KeyError, TypeError) as error:
        row["diagnostics"] = str(error)
    mark = "OK" if row["ok"] else "MISMATCH"
    print(f"[{mark}] {name}: {row.get('actual', '?')}, exit {row.get('exit', '?')} "
          f"(expected {expected}, {exit_code})", flush=True)
    return row


def verify(work):
    rows = []
    for sample, status, code in (("pass-contact", "pass", 0), ("fail-overlap", "fail", 1)):
        output = work / sample
        rows.append(run_case("legacy/" + sample,
                             ["cad-check", SAMPLES / sample / "model.py", "--plan", SAMPLES / "plan.json",
                              "--output", output], status, code, legacy_report=output / "structural_report.json",
                             body_count=2, overlap_mm3=200 if status == "fail" else None))

    def geometry(name, args, expected, code, **metrics):
        rows.append(run_case(name, ["cad-geometry", *args], expected, code, **metrics))

    for check, bad_file in (("self-intersection", "crossing.stl"), ("watertight", "open-cube.stl"),
                            ("two-manifold", "open-cube.stl"), ("orientability", "mobius.stl"),
                            ("positive-volume", "open-cube.stl")):
        geometry(check + "/cube", [check, CUBE], "pass", 0)
        geometry(check + "/defect", [check, FIXTURES / bad_file], "fail", 1)

    solid = "exact-solid-validity"
    interference = "body-interference"
    face = FIXTURES / "single-face.brep"
    geometry("solid/contact", [solid, CONTACT / "assembly.step"], "pass", 0, body_count=2)
    geometry("solid/loose-face", [solid, face], "fail", 1, body_count=0)
    geometry("solid/multiple-step-roots", [solid, MULTI_ROOT], "pass", 0, body_count=2)
    geometry("interference/contact", [interference, "all", CONTACT / "assembly.step"], "pass", 0, body_count=2)
    geometry("interference/overlap", [interference, "all", OVERLAP / "assembly.step"], "fail", 1,
             body_count=2, overlap_mm3=200)
    geometry("interference/multiple-step-roots", [interference, "all", MULTI_ROOT], "fail", 1,
             body_count=2, overlap_mm3=200)
    for sample, directory, status, code in (("contact", CONTACT, "pass", 0), ("overlap", OVERLAP, "fail", 1)):
        bodies = directory / "bodies"
        geometry("interference/pair-" + sample, [interference, "pair", bodies / "body-0001.brep",
                                                  bodies / "body-0002.brep"], status, code)

    geometry("ci/expected-defect", ["--expect", "fail", interference, "all", MULTI_ROOT], "fail", 0,
             body_count=2, overlap_mm3=200)
    geometry("ci/unexpected-pass", ["--expect", "fail", "watertight", CUBE], "pass", 1)
    geometry("ci/missing-input", ["--expect", "fail", "watertight", work / "missing.stl"], "error", 2)
    geometry("ci/unverified", ["--expect", "fail", interference, "pair",
                               CONTACT / "bodies/body-0001.brep", face], "unverified", 2)
    output_stl = work / "converted.stl"
    geometry("convert/cadquery", ["cadquery-to-stl", GEOMETRY_FIXTURES / "cadquery_box.py", output_stl], "pass", 0)
    geometry("convert/check-output", ["watertight", output_stl], "pass", 0)
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, help="parent directory for a new run and its JSON reports")
    args = parser.parse_args()
    parent = args.output.resolve() if args.output else None
    if parent:
        parent.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="cad-suite-", dir=parent))
    rows = verify(work)
    passed = sum(row["ok"] for row in rows)
    summary = {"finishedUtc": datetime.now(timezone.utc).isoformat(), "platform": platform.machine(),
               "matched": passed, "total": len(rows), "cases": rows}
    path = work / "verification.json"
    path.write_text(json.dumps(summary, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    print(f"{passed}/{len(rows)} matched. Report: {path}", flush=True)
    return 0 if passed == len(rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
