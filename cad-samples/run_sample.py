#!/usr/bin/env python3
"""Check a CadQuery model that exports an assembly named 'assembly'."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

from joint_policy import lid_contact


ROOT = Path(__file__).resolve().parent
WORKER = (ROOT.parent / "cadgen-ax-structural-check" / "src-tauri" / "sidecars"
          / "cadquery" / "body_interference.py")


def write_json(path, data):
    path.write_text(json.dumps(data, indent=2, allow_nan=False) + "\n", encoding="utf-8")


def check_model(source_path, plan_path, anchor, output):
    start = time.perf_counter()
    source = source_path.read_bytes()
    plan = json.loads(plan_path.read_bytes())
    sample = source_path.parent.name if source_path.name == "model.py" else source_path.stem
    try:
        assembly = runpy.run_path(str(source_path))["assembly"]
    except SystemExit as error:
        raise ValueError("CAD model exited before returning its assembly") from error
    assembly.export(str(output / "assembly.step"))
    stl_path = output / "assembly.stl"
    if not assembly.toCompound().exportStl(str(stl_path)):
        raise RuntimeError("Assembly STL export failed")

    parts = {}
    bodies = []
    (output / "bodies").mkdir()
    for number, (shape, name, placement, _) in enumerate(assembly, start=1):
        body = shape.moved(placement)
        if len(body.Solids()) != 1 or not body.isValid():
            raise ValueError(f"{name} must be one valid solid")
        relative = f"bodies/body-{number:04d}.brep"
        path = output / relative
        if not body.exportBrep(str(path)):
            raise RuntimeError(f"BREP export failed for {name}")
        parts.setdefault(name.rsplit("/", 1)[-1], []).append(body)
        bodies.append({
            "bodyNumber": number, "label": name.rsplit("/", 1)[-1],
            "path": relative, "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        })
    export_ms = round(1000 * (time.perf_counter() - start))
    run_id = str(uuid.uuid4())
    write_json(output / "request.json", {
        "protocolVersion": 1, "requestId": run_id, "geometrySource": "bodyBrep",
        "exactBrep": None, "bodies": bodies,
    })
    subprocess.run([sys.executable, "-B", str(WORKER), "request.json"], cwd=output, check=True)
    response = json.loads((output / "response.json").read_bytes())
    if response["requestId"] != run_id or response["status"] != "success":
        raise RuntimeError("Missing successful interference scan for this run")

    stl = stl_path.read_bytes()
    write_json(output / "structural_input.json", {
        "runId": run_id, "revisionId": hashlib.sha256(source).hexdigest(),
        "artifactId": f"{sample}-stl", "plan": plan,
        "stlPath": stl_path.name, "sourceText": source.decode("utf-8"),
        "artifactManifest": {"bytes": len(stl), "sha256": hashlib.sha256(stl).hexdigest()},
        "runtimeDiagnostics": {"ok": True, "elapsedMs": export_ms, "items": []},
        "bodyInterference": response["scan"],
    })
    result = subprocess.run(
        [str(anchor), "--input", "structural_input.json", "--pretty"],
        cwd=output, stdout=subprocess.PIPE, check=True,
    )
    report = json.loads(result.stdout)
    if report["contractType"] != "cadgen-ax.structural_report.v1" or report["runId"] != run_id:
        raise RuntimeError("Unexpected structural report")
    rules = json.loads((ROOT.parent / "api" / "rules.json").read_bytes())
    if rules["requireLidContact"]:
        joint = lid_contact(parts, plan)
        if joint is not None:
            report["checks"].append(joint)
            report["passed"] = report["passed"] and joint["passed"]
    report["ruleVersion"] = "v2" if rules["requireLidContact"] else "v1"
    report_path = output / "structural_report.json"
    write_json(report_path, report)
    status = "PASS" if report["passed"] else "FAIL"
    print(f"{status}  {sample}")
    for check in report["checks"]:
        if check["name"] == "body_interference" or not check["passed"]:
            print(f"  {check['name']}  {check['message']}")
    print(report_path)
    return 0 if report["passed"] else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", help="CadQuery .py file, or a local sample name")
    parser.add_argument("--plan", type=Path, help="CAD model plan JSON (required for a model file)")
    parser.add_argument("--anchor", type=Path, default=shutil.which("cadgen-ax-structural-anchor"),
                        help="Built C++ checker executable (default: look up on PATH)")
    parser.add_argument("--output", type=Path, help="New result directory (default: temporary)")
    args = parser.parse_args()
    if args.anchor is None:
        parser.error("the C++ checker must be on PATH or supplied with --anchor")
    if args.model in ("pass-contact", "fail-overlap"):
        source_path = ROOT / args.model / "model.py"
        plan_path = args.plan or ROOT / "plan.json"
    else:
        source_path = Path(args.model).resolve()
        if args.plan is None:
            parser.error("--plan is required when checking a model file")
        plan_path = args.plan
    if args.output is None:
        output = Path(tempfile.mkdtemp(prefix="cad-check-"))
    else:
        output = args.output.resolve()
        output.mkdir(parents=True)
    return check_model(source_path, plan_path, args.anchor.resolve(), output)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as error:
        print(f"Sample could not be checked: {error}", file=sys.stderr)
        sys.exit(2)
