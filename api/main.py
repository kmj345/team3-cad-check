import json
import subprocess
import tempfile
from pathlib import Path

from fastapi import FastAPI, File, HTTPException, UploadFile

app = FastAPI(
    title="CAD Structural Check API",
    version="0.1.0"
)

MAX_FILE_SIZE = 5 * 1024 * 1024
CHECK_TIMEOUT = 120


@app.get("/health")
def health():
    return {"status": "ok"}


@app.post("/check")
def check(
    model: UploadFile = File(...),
    plan: UploadFile = File(...)
):
    # 1. Validate uploaded files
    if not (model.filename or "").lower().endswith(".py"):
        raise HTTPException(400, "Model must be a .py file")

    if not (plan.filename or "").lower().endswith(".json"):
        raise HTTPException(400, "Plan must be a .json file")

    model_data = model.file.read(MAX_FILE_SIZE + 1)
    plan_data = plan.file.read(MAX_FILE_SIZE + 1)

    if len(model_data) > MAX_FILE_SIZE:
        raise HTTPException(413, "Model file is too large")

    if len(plan_data) > MAX_FILE_SIZE:
        raise HTTPException(413, "Plan file is too large")

    try:
        plan_json = json.loads(plan_data)
        if not isinstance(plan_json, dict):
            raise ValueError("Plan must be a JSON object")
    except (ValueError, UnicodeError):
        raise HTTPException(400, "Invalid plan JSON")

    # 2. Create an isolated temporary working directory
    with tempfile.TemporaryDirectory(prefix="cad-api-") as temp:
        workdir = Path(temp)

        model_path = workdir / "model.py"
        plan_path = workdir / "plan.json"
        output_path = workdir / "result"

        model_path.write_bytes(model_data)
        plan_path.write_bytes(plan_data)

        # 3. Execute the existing CAD checker
        command = [
            "cad-check",
            str(model_path),
            "--plan", str(plan_path),
            "--output", str(output_path)
        ]

        try:
            result = subprocess.run(
                command,
                cwd=workdir,
                stdin=subprocess.DEVNULL,
                timeout=CHECK_TIMEOUT,
                check=False
            )
        except subprocess.TimeoutExpired:
            raise HTTPException(504, "CAD inspection timed out")
        except OSError:
            raise HTTPException(500, "CAD checker execution failed")

        # 4. Interpret the exit code
        if result.returncode not in (0, 1):
            raise HTTPException(500, "CAD inspection error")

        # 5. Read the inspection report
        report_path = output_path / "structural_report.json"

        try:
            report = json.loads(
                report_path.read_text(encoding="utf-8")
            )
            if not isinstance(report, dict):
                raise ValueError("Invalid report")
        except (OSError, ValueError):
            raise HTTPException(500, "Invalid inspection report")

        # 6. Return the inspection result
        return {
            "status": "PASS" if result.returncode == 0 else "FAIL",
            "passed": result.returncode == 0,
            "exit_code": result.returncode,
            "report": report
        }