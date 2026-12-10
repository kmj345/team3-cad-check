"""All-pairs body interference scan for the Structural check (ADR-0005).

Every unordered body pair whose bounding boxes meet is a candidate; its exact
overlap is the Boolean common of the two bodies. A pair interferes when that
volume exceeds INTERFERENCE_VOLUME_MM3, so face contact and kernel-scale
overlaps pass. Each interference reports where the bodies overlap: the
centroid and axis-aligned bounds of the shared region.

The scan is not bound by the relation tool's body and pair limits. Above its
own MAX_BODIES it fails instead of skipping pairs. A Boolean failure stops the
whole scan; no pair is assumed clear. The worker reads staged, hash-verified
BREP inputs only and never persists results.
"""

from __future__ import annotations

import json
import math
from pathlib import Path
import stat
import sys
import traceback
from typing import Any

import cadquery as cq

import body_relations as relations
from body_relations import RelationError


PROTOCOL_VERSION = 1
REQUEST_NAME = "request.json"
# Overlaps at or below this volume count as contact (ADR-0005).
INTERFERENCE_VOLUME_MM3 = 1.0
# Covers the 1000-body label manifest limit with headroom.
MAX_BODIES = 1024
MAX_REQUEST_BYTES = 1024 * 1024
GEOMETRY_SOURCES = {"bodyBrep", "exactBrep"}


def _point(values) -> list[float]:
    point = [float(value) for value in values]
    if not all(math.isfinite(value) for value in point):
        raise RuntimeError("Overlap region location is not finite.")
    return point


def _overlap(left: dict[str, Any], right: dict[str, Any]) -> dict[str, Any] | None:
    """The interference between two bodies, or None when they do not interfere."""
    try:
        solids = relations.common_solids(left["shape"], right["shape"])
        volume = math.fsum(solid.Volume() for solid in solids)
        if not math.isfinite(volume) or volume < -relations.VOLUME_TOLERANCE_MM3:
            raise RuntimeError("Boolean common volume is invalid.")
        if volume <= INTERFERENCE_VOLUME_MM3:
            return None
        region = cq.Compound.makeCompound(solids)
        centroid = _point(cq.Shape.centerOfMass(region).toTuple())
        low_x, low_y, low_z, high_x, high_y, high_z = relations._bounds(region).Get()
    except Exception as error:  # noqa: BLE001 - one failed pair fails the scan
        raise RelationError(
            "query_failed",
            f"Exact overlap of bodies {left['bodyNumber']} and {right['bodyNumber']} "
            f"could not be computed: {relations._cause(error)}",
        ) from error
    return {
        "left": {"bodyNumber": left["bodyNumber"], "label": left["label"]},
        "right": {"bodyNumber": right["bodyNumber"], "label": right["label"]},
        "overlapVolumeMm3": volume,
        "centroid": centroid,
        "bounds": {
            "min": _point((low_x, low_y, low_z)),
            "max": _point((high_x, high_y, high_z)),
        },
    }


def scan(bodies: list[dict[str, Any]]) -> dict[str, Any]:
    """Scans every body pair of ``bodies`` for interference.

    ``bodies`` is ``[{"bodyNumber": int, "label": str | None, "shape": cq.Shape}]``
    with distinct body numbers.
    """
    if len(bodies) > MAX_BODIES:
        raise RelationError(
            "invalid_request",
            f"Interference scan covers at most {MAX_BODIES} bodies; got {len(bodies)}.",
        )
    if len({body["bodyNumber"] for body in bodies}) != len(bodies):
        raise RelationError("invalid_request", "Interference scan body numbers repeat.")
    ordered = sorted(bodies, key=lambda body: body["bodyNumber"])
    boxes = [relations._bounds(body["shape"]) for body in ordered]
    # Sweep along x: a pair can only meet when its x ranges overlap.
    sweep = sorted(range(len(ordered)), key=lambda index: boxes[index].Get()[0])
    candidates = []
    for position, first in enumerate(sweep):
        high_x = boxes[first].Get()[3]
        for second in sweep[position + 1:]:
            if boxes[second].Get()[0] > high_x:
                break
            if not boxes[first].IsOut(boxes[second]):
                candidates.append((min(first, second), max(first, second)))
    candidates.sort()
    interferences = []
    for first, second in candidates:
        found = _overlap(ordered[first], ordered[second])
        if found is not None:
            interferences.append(found)
    return {
        "thresholdMm3": INTERFERENCE_VOLUME_MM3,
        "bodyCount": len(ordered),
        "candidatePairs": len(candidates),
        "passed": not interferences,
        "interferences": interferences,
    }


def _label(value: Any) -> str | None:
    if value is None or (isinstance(value, str) and value and len(value) <= 128):
        return value
    raise relations._invalid("Interference body label is invalid.")


def _parse_request(path: Path) -> dict[str, Any]:
    invalid = relations._invalid
    try:
        metadata = path.lstat()
    except OSError as error:
        raise invalid("Interference request cannot be read.") from error
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size < 1 or metadata.st_size > MAX_REQUEST_BYTES:
        raise invalid("Interference request file is invalid.")
    try:
        request = json.loads(path.read_bytes())
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise invalid("Interference request is not valid JSON.") from error
    request_id = request.get("requestId") if isinstance(request, dict) else None
    if not isinstance(request_id, str) or not request_id or len(request_id.encode("utf-8")) > 256:
        raise invalid("Interference request ID is invalid.")
    try:
        relations._require_object(
            request,
            {"protocolVersion", "requestId", "geometrySource", "exactBrep", "bodies"},
            "Interference request",
        )
        if type(request["protocolVersion"]) is not int or request["protocolVersion"] != PROTOCOL_VERSION:
            raise invalid("Interference protocol version is unsupported.")
        source = request["geometrySource"]
        if source not in GEOMETRY_SOURCES:
            raise invalid("Interference geometry source is unsupported.")
        bodies = request["bodies"]
        if not isinstance(bodies, list):
            raise invalid("Interference bodies must be a list.")
        if source == "exactBrep":
            exact = relations._require_object(
                request["exactBrep"], {"path", "sha256", "bodyCount"}, "Exact BREP")
            if exact["path"] != relations.EXACT_BREP_NAME:
                raise invalid("Exact BREP path must use the private input name.")
            count = relations._body_number(exact["bodyCount"], "Exact BREP body count")
            if count > MAX_BODIES or bodies:
                raise invalid(
                    f"Exact BREP scans list no bodies and cover at most {MAX_BODIES} bodies.")
            return {
                "requestId": request_id,
                "geometrySource": source,
                "exactBrep": {
                    "path": relations.EXACT_BREP_NAME,
                    "sha256": relations._sha256(exact["sha256"]),
                    "bodyCount": count,
                },
                "bodies": [],
            }
        if request["exactBrep"] is not None:
            raise invalid("Body BREP scans take no exact BREP.")
        if not 1 <= len(bodies) <= MAX_BODIES:
            raise invalid(f"Interference scans need 1 to {MAX_BODIES} bodies.")
        parsed = []
        for index, body in enumerate(bodies):
            relations._require_object(
                body, {"bodyNumber", "label", "path", "sha256"}, "Interference body")
            number = relations._body_number(body["bodyNumber"], "Body number")
            if number != index + 1:
                raise invalid("Interference bodies must be numbered 1 through the body count.")
            expected = f"{relations.BODY_BREP_DIRECTORY}/body-{number:04d}.brep"
            if body["path"] != expected:
                raise invalid("Body BREP path must use the private input name.")
            parsed.append({
                "bodyNumber": number,
                "label": _label(body["label"]),
                "path": expected,
                "sha256": relations._sha256(body["sha256"]),
            })
        return {
            "requestId": request_id,
            "geometrySource": source,
            "exactBrep": None,
            "bodies": parsed,
        }
    except RelationError as error:
        error.request_id = request_id
        raise


def _load_bodies(request: dict[str, Any]) -> list[dict[str, Any]]:
    if request["geometrySource"] == "bodyBrep":
        return [
            {
                "bodyNumber": body["bodyNumber"],
                "label": body["label"],
                "shape": relations.load_brep(Path(body["path"]), body["sha256"]),
            }
            for body in request["bodies"]
        ]
    exact = request["exactBrep"]
    solids = relations.load_brep(Path(exact["path"]), exact["sha256"]).Solids()
    if len(solids) != exact["bodyCount"]:
        raise RelationError(
            "query_failed",
            f"Exact BREP contains {len(solids)} bodies; the recorded execution lists "
            f"{exact['bodyCount']}.",
        )
    return [
        {"bodyNumber": index + 1, "label": None, "shape": solid}
        for index, solid in enumerate(solids)
    ]


def main() -> int:
    request_id = "unknown"
    try:
        if len(sys.argv) != 2 or sys.argv[1] != REQUEST_NAME:
            raise relations._invalid("Interference worker requires the private request name.")
        request = _parse_request(Path(REQUEST_NAME))
        request_id = request["requestId"]
        result = scan(_load_bodies(request))
        relations._write_response({
            "protocolVersion": PROTOCOL_VERSION,
            "requestId": request_id,
            "status": "success",
            "geometrySource": request["geometrySource"],
            "scan": result,
        })
        return 0
    except RelationError as error:
        relations._write_response(relations._error_response(
            error.request_id or request_id, error.kind, error.message))
        return 1
    except Exception:
        # Full exception context stays in the private bounded stderr log. The
        # response remains sanitized because it crosses the application boundary.
        traceback.print_exc(file=sys.stderr)
        relations._write_response(relations._error_response(
            request_id, "query_failed", "Body interference scan failed unexpectedly."
        ))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
