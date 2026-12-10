"""Read-only relation observation between bodies of one revision.

Each requested body pair reports its minimum distance, overlap volume and the
relation they imply (interference, contact or clearance), and evaluates an
optional condition into a check status (GLOSSARY.md 검사 상태). The worker reads
staged, hash-verified BREP inputs only and never persists results.
"""

from __future__ import annotations

import hashlib
import json
import math
from pathlib import Path
import stat
import sys
import traceback
from typing import Any

import cadquery as cq
from OCP.BRep import BRep_Tool
from OCP.BRepAlgoAPI import BRepAlgoAPI_Common
from OCP.BRepBndLib import BRepBndLib
from OCP.BRepExtrema import BRepExtrema_DistShapeShape
from OCP.Bnd import Bnd_Box
from OCP.TopTools import TopTools_ListOfShape


PROTOCOL_VERSION = 1
REQUEST_NAME = "request.json"
RESPONSE_NAME = "response.json"
EXACT_BREP_NAME = "model.brep"
BODY_BREP_DIRECTORY = "bodies"
MAX_REQUEST_BYTES = 256 * 1024
MAX_BREP_BYTES = 64 * 1024 * 1024
MAX_BODIES = 64
MAX_BODY_PAIRS = 256
MAX_CAUSE_CHARS = 512
# Kernel-scale bounds for classifying exact geometry. They are neither
# manufacturing tolerances nor display tessellation deflections.
DISTANCE_TOLERANCE_MM = 1e-7
VOLUME_TOLERANCE_MM3 = 1e-9
GEOMETRY_SOURCES = {"bodyBrep", "exactBrep"}
CONDITION_KINDS = {"minClearance", "contact", "noInterference"}


class RelationError(ValueError):
    """A request-level failure that stops the whole observation."""

    def __init__(self, kind: str, message: str):
        super().__init__(message)
        self.kind = kind
        self.message = message
        self.request_id: str | None = None


def classify(min_distance_mm: float, overlap_volume_mm3: float) -> tuple[str | None, str | None]:
    """Relation implied by a minimum distance and an overlap volume."""
    if overlap_volume_mm3 > VOLUME_TOLERANCE_MM3:
        return "interference", None
    if overlap_volume_mm3 > 0:
        return None, (
            f"The overlap volume {overlap_volume_mm3!r} mm^3 is within the "
            f"{VOLUME_TOLERANCE_MM3!r} mm^3 volume tolerance; contact and "
            "interference cannot be distinguished."
        )
    if min_distance_mm <= DISTANCE_TOLERANCE_MM:
        return "contact", None
    return "clearance", None


def _bounds(shape: cq.Shape) -> Bnd_Box:
    box = Bnd_Box()
    BRepBndLib.AddOptimal_s(shape.wrapped, box, False, False)
    if box.IsVoid() or box.IsWhole() or box.IsOpen():
        raise RuntimeError("Body bounds are void or infinite.")
    box.Enlarge(DISTANCE_TOLERANCE_MM)
    return box


def minimum_distance(left: cq.Shape, right: cq.Shape) -> float:
    solver = BRepExtrema_DistShapeShape(left.wrapped, right.wrapped, DISTANCE_TOLERANCE_MM)
    if not solver.IsDone():
        raise RuntimeError("Exact minimum-distance solver did not complete.")
    distance = float(solver.Value())
    if not math.isfinite(distance) or distance < 0:
        raise RuntimeError("Exact minimum-distance result is invalid.")
    return distance


def common_solids(left: cq.Shape, right: cq.Shape) -> list[cq.Solid]:
    """Solids of the exact Boolean common of two shapes."""
    arguments = TopTools_ListOfShape()
    arguments.Append(left.wrapped)
    tools = TopTools_ListOfShape()
    tools.Append(right.wrapped)
    common = BRepAlgoAPI_Common()
    common.SetArguments(arguments)
    common.SetTools(tools)
    common.SetRunParallel(False)
    common.SetNonDestructive(True)
    common.Build()
    # OCP does not expose the error report; a failed build is never done.
    if not common.IsDone():
        raise RuntimeError("Boolean common did not complete.")
    return cq.Shape.cast(common.Shape()).Solids()


def overlap_volume(left: cq.Shape, right: cq.Shape) -> float:
    """Volume shared by two solids; disjoint bounding boxes share none."""
    if _bounds(left).IsOut(_bounds(right)):
        return 0.0
    volume = math.fsum(solid.Volume() for solid in common_solids(left, right))
    if not math.isfinite(volume) or volume < -VOLUME_TOLERANCE_MM3:
        raise RuntimeError("Boolean common volume is invalid.")
    return max(volume, 0.0)


def _single_solid(shape: cq.Shape) -> cq.Shape | None:
    """The one valid closed solid a body consists of, or None."""
    if shape is None or shape.isNull():
        return None
    solids = shape.Solids()
    if len(solids) != 1:
        return None
    solid = solids[0]
    if len(shape.Faces()) != len(solid.Faces()) or not solid.isValid():
        return None
    shells = solid.Shells()
    if not shells or not all(BRep_Tool.IsClosed_s(shell.wrapped) for shell in shells):
        return None
    if not solid.Volume() > VOLUME_TOLERANCE_MM3:
        return None
    return solid


def _cause(error: Exception) -> str:
    message = str(error).strip() or type(error).__name__
    return message[:MAX_CAUSE_CHARS]


def _condition_status(condition: dict[str, Any], relation: str, distance: float) -> tuple[str, str | None]:
    kind = condition["kind"]
    if kind == "minClearance":
        if relation == "interference":
            return "fail", None
        required = condition["mm"]
        if abs(distance - required) <= DISTANCE_TOLERANCE_MM:
            return "unverified", (
                f"Minimum distance {distance!r} mm is within the {DISTANCE_TOLERANCE_MM!r} mm "
                f"distance tolerance of the required {required!r} mm clearance."
            )
        return ("pass" if distance >= required else "fail"), None
    if kind == "contact":
        return ("pass" if relation == "contact" else "fail"), None
    if kind == "noInterference":
        return ("fail" if relation == "interference" else "pass"), None
    raise ValueError(f"Relation condition kind {kind!r} is unsupported.")


def evaluate_pair(left: cq.Shape, right: cq.Shape, condition: dict[str, Any] | None) -> dict[str, Any]:
    """Observe one body pair and evaluate its optional condition.

    An algorithm failure becomes an ``error`` status for this pair only.
    """
    if condition is not None and condition.get("kind") not in CONDITION_KINDS:
        raise ValueError("Relation condition kind is unsupported.")
    try:
        left_solid, right_solid = _single_solid(left), _single_solid(right)
        if left_solid is None or right_solid is None:
            side = "left" if left_solid is None else "right"
            # Distance does not need an interior, so it is still reported.
            distance = minimum_distance(left, right)
            overlap, relation = None, None
            cause = (
                f"The {side} body is not a single valid closed solid; overlap volume "
                "and relation are undefined."
            )
        else:
            distance = minimum_distance(left_solid, right_solid)
            overlap = overlap_volume(left_solid, right_solid)
            relation, cause = classify(distance, overlap)
    except Exception as error:  # noqa: BLE001 - reported per pair, others continue
        return {
            "status": "error",
            "relation": None,
            "minDistanceMm": None,
            "overlapVolumeMm3": None,
            "cause": _cause(error),
        }
    if condition is None:
        status = "not_checked"
    elif relation is None:
        status = "unverified"
    else:
        status, cause = _condition_status(condition, relation, distance)
    return {
        "status": status,
        "relation": relation,
        "minDistanceMm": distance,
        "overlapVolumeMm3": overlap,
        "cause": cause,
    }


def load_brep(path: Path | str, sha256: str) -> cq.Shape:
    """Load a staged BREP after verifying its exact content hash."""
    path = Path(path)
    try:
        metadata = path.lstat()
    except OSError as error:
        raise RelationError("query_failed", "Staged BREP is missing or unreadable.") from error
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size < 1 or metadata.st_size > MAX_BREP_BYTES:
        raise RelationError("query_failed", "Staged BREP file is invalid.")
    try:
        contents = path.read_bytes()
    except OSError as error:
        raise RelationError("query_failed", "Staged BREP cannot be read.") from error
    if hashlib.sha256(contents).hexdigest() != sha256:
        raise RelationError("hash_mismatch", "Staged BREP sha256 does not match the request.")
    try:
        shape = cq.Shape.importBrep(str(path))
    except Exception as error:
        raise RelationError("query_failed", "Staged BREP cannot be loaded.") from error
    if shape is None or shape.isNull():
        raise RelationError("query_failed", "Staged BREP is empty or invalid.")
    return shape


def _invalid(message: str) -> RelationError:
    return RelationError("invalid_request", message)


def _require_object(value: Any, keys: set[str], label: str) -> dict[str, Any]:
    if not isinstance(value, dict) or set(value) != keys:
        raise _invalid(f"{label} has an invalid contract.")
    return value


def _body_number(value: Any, label: str) -> int:
    if type(value) is not int or value < 1:
        raise _invalid(f"{label} must be a positive integer.")
    return value


def _sha256(value: Any) -> str:
    if (not isinstance(value, str) or len(value) != 64
            or any(character not in "0123456789abcdef" for character in value)):
        raise _invalid("BREP hash is invalid.")
    return value


def _parse_condition(value: Any) -> dict[str, Any] | None:
    if value is None:
        return None
    if not isinstance(value, dict) or value.get("kind") not in CONDITION_KINDS:
        raise _invalid("Relation condition kind is unsupported.")
    if value["kind"] != "minClearance":
        _require_object(value, {"kind"}, "Relation condition")
        return {"kind": value["kind"]}
    _require_object(value, {"kind", "mm"}, "Minimum clearance condition")
    required = value["mm"]
    if type(required) not in (int, float) or not math.isfinite(required) or required < 0:
        raise _invalid("Minimum clearance mm must be a finite, nonnegative distance.")
    return {"kind": "minClearance", "mm": float(required)}


def _parse_request(path: Path) -> dict[str, Any]:
    try:
        metadata = path.lstat()
    except OSError as error:
        raise _invalid("Relation request cannot be read.") from error
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size < 1 or metadata.st_size > MAX_REQUEST_BYTES:
        raise _invalid("Relation request file is invalid.")
    try:
        request = json.loads(path.read_bytes())
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise _invalid("Relation request is not valid JSON.") from error
    request_id = request.get("requestId") if isinstance(request, dict) else None
    if not isinstance(request_id, str) or not request_id or len(request_id.encode("utf-8")) > 256:
        raise _invalid("Relation request ID is invalid.")
    try:
        _require_object(
            request,
            {"protocolVersion", "requestId", "geometrySource", "exactBrep", "bodies", "pairs"},
            "Relation request",
        )
        if type(request["protocolVersion"]) is not int or request["protocolVersion"] != PROTOCOL_VERSION:
            raise _invalid("Relation protocol version is unsupported.")
        source = request["geometrySource"]
        if source not in GEOMETRY_SOURCES:
            raise _invalid("Relation geometry source is unsupported.")
        exact = request["exactBrep"]
        if source == "exactBrep":
            _require_object(exact, {"path", "sha256", "bodyCount"}, "Exact BREP")
            if exact["path"] != EXACT_BREP_NAME:
                raise _invalid("Exact BREP path must use the private input name.")
            exact = {
                "path": EXACT_BREP_NAME,
                "sha256": _sha256(exact["sha256"]),
                "bodyCount": _body_number(exact["bodyCount"], "Exact BREP body count"),
            }
        elif exact is not None:
            raise _invalid("Body BREP observations take no exact BREP.")
        bodies = request["bodies"]
        if not isinstance(bodies, list) or not 2 <= len(bodies) <= MAX_BODIES:
            raise _invalid(f"Relation requests need 2 to {MAX_BODIES} bodies.")
        parsed_bodies: dict[int, dict[str, Any]] = {}
        for body in bodies:
            _require_object(body, {"bodyNumber", "path", "sha256"}, "Relation body")
            number = _body_number(body["bodyNumber"], "Body number")
            if number in parsed_bodies:
                raise _invalid(f"Body {number} is listed more than once.")
            if source == "exactBrep":
                if body["path"] is not None or body["sha256"] is not None:
                    raise _invalid("Exact BREP bodies take no separate BREP.")
                if number > exact["bodyCount"]:
                    raise _invalid(
                        f"Body number {number} does not exist; the exact BREP has "
                        f"{exact['bodyCount']} bodies."
                    )
                parsed_bodies[number] = {"bodyNumber": number}
            else:
                expected = f"{BODY_BREP_DIRECTORY}/body-{number:04d}.brep"
                if body["path"] != expected:
                    raise _invalid("Body BREP path must use the private input name.")
                parsed_bodies[number] = {
                    "bodyNumber": number, "path": expected, "sha256": _sha256(body["sha256"]),
                }
        pairs = request["pairs"]
        if not isinstance(pairs, list) or not 1 <= len(pairs) <= MAX_BODY_PAIRS:
            raise _invalid(f"Relation requests need 1 to {MAX_BODY_PAIRS} body pairs.")
        parsed_pairs = []
        for pair in pairs:
            _require_object(pair, {"left", "right", "condition"}, "Relation pair")
            left = _body_number(pair["left"], "Left body number")
            right = _body_number(pair["right"], "Right body number")
            if left == right or left not in parsed_bodies or right not in parsed_bodies:
                raise _invalid("Relation pairs must name two different listed bodies.")
            parsed_pairs.append({
                "left": left, "right": right, "condition": _parse_condition(pair["condition"]),
            })
        return {
            "requestId": request_id,
            "geometrySource": source,
            "exactBrep": exact,
            "bodies": parsed_bodies,
            "pairs": parsed_pairs,
        }
    except RelationError as error:
        error.request_id = request_id
        raise


def _load_bodies(request: dict[str, Any]) -> dict[int, cq.Shape]:
    if request["geometrySource"] == "bodyBrep":
        return {
            number: load_brep(Path(body["path"]), body["sha256"])
            for number, body in request["bodies"].items()
        }
    exact = request["exactBrep"]
    solids = load_brep(Path(exact["path"]), exact["sha256"]).Solids()
    if len(solids) != exact["bodyCount"]:
        raise RelationError(
            "query_failed",
            f"Exact BREP contains {len(solids)} bodies; the recorded execution lists "
            f"{exact['bodyCount']}.",
        )
    return {number: solids[number - 1] for number in request["bodies"]}


def _write_response(response: dict[str, Any]) -> None:
    Path(RESPONSE_NAME).write_text(
        json.dumps(response, allow_nan=False, separators=(",", ":")), encoding="utf-8"
    )


def _error_response(request_id: str, kind: str, message: str) -> dict[str, Any]:
    return {
        "protocolVersion": PROTOCOL_VERSION,
        "requestId": request_id,
        "status": "error",
        "error": {"kind": kind, "message": message[:MAX_CAUSE_CHARS]},
    }


def main() -> int:
    request_id = "unknown"
    try:
        if len(sys.argv) != 2 or sys.argv[1] != REQUEST_NAME:
            raise _invalid("Relation worker requires the private request name.")
        request = _parse_request(Path(REQUEST_NAME))
        request_id = request["requestId"]
        bodies = _load_bodies(request)
        results = []
        for pair in request["pairs"]:
            result = evaluate_pair(bodies[pair["left"]], bodies[pair["right"]], pair["condition"])
            results.append({"left": pair["left"], "right": pair["right"], **result})
        _write_response({
            "protocolVersion": PROTOCOL_VERSION,
            "requestId": request_id,
            "status": "success",
            "geometrySource": request["geometrySource"],
            "tolerances": {
                "distanceMm": DISTANCE_TOLERANCE_MM,
                "volumeMm3": VOLUME_TOLERANCE_MM3,
            },
            "results": results,
        })
        return 0
    except RelationError as error:
        _write_response(_error_response(error.request_id or request_id, error.kind, error.message))
        return 1
    except Exception:
        # Full exception context stays in the private bounded stderr log. The
        # response remains sanitized because it crosses the application boundary.
        traceback.print_exc(file=sys.stderr)
        _write_response(_error_response(
            request_id, "query_failed", "Body relation observation failed unexpectedly."
        ))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
