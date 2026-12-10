"""CADGen-AX body relation predicates, extracted from the CadQuery worker."""

from __future__ import annotations

import math
from typing import Any

import cadquery as cq
from OCP.BRep import BRep_Tool
from OCP.BRepAlgoAPI import BRepAlgoAPI_Common
from OCP.BRepBndLib import BRepBndLib
from OCP.BRepExtrema import BRepExtrema_DistShapeShape
from OCP.Bnd import Bnd_Box
from OCP.TopTools import TopTools_ListOfShape


MAX_CAUSE_CHARS = 512
# Kernel-scale bounds for classifying exact geometry. They are neither
# manufacturing tolerances nor display tessellation deflections.
DISTANCE_TOLERANCE_MM = 1e-7
VOLUME_TOLERANCE_MM3 = 1e-9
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
