# =============================================================================
# 테스트 케이스
# =============================================================================
# 테스트 함수                    검증 내용                  기대 결과
# -----------------------------------------------------------------------------
# test_health                   API 정상 응답              HTTP 200
# test_pass_contact             정상 모델 검사              PASS
# test_fail_overlap             불량 모델 검사              FAIL
# test_invalid_extension        잘못된 파일 확장자           HTTP 400
# test_invalid_json             잘못된 설계 계획 JSON        HTTP 400
# test_missing_files            필수 파일 누락              HTTP 422
# test_missing_api_key          API 인증키 누락             HTTP 401
# test_invalid_api_key          잘못된 API 인증키            HTTP 401
# test_missing_auth_config      서버 인증 설정 누락          HTTP 503
# =============================================================================

import os
import unittest
from pathlib import Path
from unittest.mock import patch

from fastapi.testclient import TestClient
from api.main import app

SAMPLES = Path(__file__).resolve().parents[1] / "cad-samples"
TEST_TOKEN = "test-only-token"


class TestCADAPI(unittest.TestCase):

    def setUp(self):
        token_patch = patch.dict(
            os.environ,
            {"CAD_API_TOKEN": TEST_TOKEN}
        )

        token_patch.start()
        self.addCleanup(token_patch.stop)

        self.client = TestClient(
            app,
            headers={"X-API-Key": TEST_TOKEN}
        )

    def tearDown(self):
        self.client.close()

    def inspect_model(self, sample):
        model_path = SAMPLES / sample / "model.py"
        plan_path = SAMPLES / "plan.json"

        with model_path.open("rb") as model, plan_path.open("rb") as plan:
            return self.client.post(
                "/check",
                files={
                    "model": ("model.py", model, "text/x-python"),
                    "plan": ("plan.json", plan, "application/json")
                }
            )

    def test_health(self):
        with TestClient(app) as client:
            response = client.get("/health")

        self.assertEqual(response.status_code, 200)
        self.assertEqual(response.json()["status"], "ok")

    def test_pass_contact(self):
        response = self.inspect_model("pass-contact")

        self.assertEqual(response.status_code, 200)

        data = response.json()
        self.assertEqual(data["status"], "PASS")
        self.assertIs(data["passed"], True)
        self.assertEqual(data["exit_code"], 0)
        self.assertIsInstance(data["report"], dict)
        self.assertTrue(data["report"])

    def test_fail_overlap(self):
        response = self.inspect_model("fail-overlap")

        self.assertEqual(response.status_code, 200)

        data = response.json()
        self.assertEqual(data["status"], "FAIL")
        self.assertIs(data["passed"], False)
        self.assertEqual(data["exit_code"], 1)
        self.assertIsInstance(data["report"], dict)
        self.assertTrue(data["report"])

    def test_lid_policy(self):
        import json
        from api.main import RULES, RULE_VERSION
        self.assertEqual(self.client.get("/health").json()["version"], RULE_VERSION)
        plan = json.loads((SAMPLES / "plan.json").read_text())
        plan["mainComponent"]["name"] = "housing"
        plan["runtimeConstraints"]["mainComponentAnnotation"] = "# @main_component housing"
        plan["expectedAspectRatio"] = {"x": 10, "y": 10, "z": 20, "tolerance": 0.3}
        plan["requireLidContact"] = False  # client cannot override server rules
        for z in (11, 10):
            with self.subTest(z=z):
                source = f"""import cadquery as cq
# @main_component housing
assembly = cq.Assembly(name="case")
body = cq.Solid.makeBox(10, 10, 10)
assembly.add(body, name="housing")
assembly.add(body.translate((0, 0, {z})), name="lid")
"""
                response = self.client.post("/check", files={
                    "model": ("model.py", source.encode()),
                    "plan": ("plan.json", json.dumps(plan).encode())
                })
                self.assertEqual(response.status_code, 200, response.text)
                data = response.json()
                self.assertEqual(data["ruleVersion"], RULE_VERSION)
                self.assertEqual(data["passed"], z == 10 or not RULES["requireLidContact"])
                checks = [c for c in data["report"]["checks"] if c["name"] == "lid_contact"]
                if RULES["requireLidContact"]:
                    self.assertEqual(checks[0]["signedGapMm"], z - 10)
                    self.assertEqual(checks[0]["reason"], "CONTACT" if z == 10 else "GAP")
                else:
                    self.assertFalse(checks)

    def test_invalid_extension(self):
        response = self.client.post(
            "/check",
            files={
                "model": ("model.txt", b"invalid model"),
                "plan": ("plan.json", b"{}")
            }
        )

        self.assertEqual(response.status_code, 400)

    def test_invalid_json(self):
        response = self.client.post(
            "/check",
            files={
                "model": ("model.py", b""),
                "plan": ("plan.json", b"invalid json")
            }
        )

        self.assertEqual(response.status_code, 400)

    def test_missing_files(self):
        response = self.client.post("/check")

        self.assertEqual(response.status_code, 422)

    def test_missing_api_key(self):
        with TestClient(app) as client:
            response = client.post("/check")

        self.assertEqual(response.status_code, 401)

    def test_invalid_api_key(self):
        response = self.client.post(
            "/check",
            headers={"X-API-Key": "wrong-token"}
        )

        self.assertEqual(response.status_code, 401)

    def test_missing_auth_config(self):
        with patch.dict(os.environ, {"CAD_API_TOKEN": ""}):
            response = self.client.post("/check")

        self.assertEqual(response.status_code, 503)


if __name__ == "__main__":
    unittest.main()