"""CADGen-AX all-pairs body interference algorithm (ADR-0005)."""

from __future__ import annotations

import math
from typing import Any

import cadquery as cq

import body_relations as relations
from body_relations import RelationError


# Overlaps at or below this volume count as contact (ADR-0005).
INTERFERENCE_VOLUME_MM3 = 1.0
# Covers the 1000-body label manifest limit with headroom.
MAX_BODIES = 1024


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
