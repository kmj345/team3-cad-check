import json
import os
import hmac
import hashlib
import subprocess
import tempfile
from pathlib import Path

from fastapi import FastAPI, File, HTTPException, UploadFile, Request
from fastapi.responses import JSONResponse

app = FastAPI(
    title="CAD Structural Check API",
    version="0.1.0"
)

MAX_FILE_SIZE = 5 * 1024 * 1024
CHECK_TIMEOUT = 120
RULES = json.loads(Path(__file__).with_name("rules.json").read_bytes())
if type(RULES["requireLidContact"]) is not bool:
    raise ValueError("requireLidContact must be a boolean")
RULE_VERSION = "v2" if RULES["requireLidContact"] else "v1"


# API Key authentication
@app.middleware("http")
async def authenticate(request: Request, call_next):
    # Allow health checks without authentication
    if request.method == "GET" and request.url.path == "/health":
        return await call_next(request)

    expected = os.environ.get("CAD_API_TOKEN")
    provided = request.headers.get("X-API-Key", "")

    if not expected:
        return JSONResponse(
            status_code=503,
            content={"detail": "API authentication not configured"}
        )

    if not hmac.compare_digest(
        expected.encode(), provided.encode()
    ):
        return JSONResponse(
            status_code=401,
            content={"detail": "Invalid API key"}
        )

    return await call_next(request)


@app.get("/health")
def health():
    return {
        "status": "ok",
        "version": RULE_VERSION,
        "requireLidContact": RULES["requireLidContact"]
    }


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

    # 2. Create a temporary working directory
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

        # Do not directly pass the API token to the CAD checker
        checker_env = os.environ.copy()
        checker_env.pop("CAD_API_TOKEN", None)

        try:
            result = subprocess.run(
                command,
                cwd=workdir,
                env=checker_env,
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

            if (not isinstance(report, dict)
                    or report.get("ruleVersion") != RULE_VERSION
                    or report.get("passed") is not (result.returncode == 0)
                    or report.get("revisionId") != hashlib.sha256(model_data).hexdigest()):
                raise ValueError("Invalid report")

        except (OSError, ValueError):
            raise HTTPException(500, "Invalid inspection report")

        # 6. Return the inspection result
        return {
            "status": "PASS" if result.returncode == 0 else "FAIL",
            "passed": result.returncode == 0,
            "exit_code": result.returncode,
            "ruleVersion": RULE_VERSION,
            "planSha256": hashlib.sha256(plan_data).hexdigest(),
            "report": report
        }
