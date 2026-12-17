"""Team policy for one horizontal housing rim and the underside of its lid."""
import math

EPS_MM = 1e-6  # CAD kernel noise, not a manufacturing tolerance


def lid_contact(parts, plan):
    """Use measured geometry. A submitted plan cannot relax the team rule."""
    intent = plan.get("assemblyIntent")
    main = plan.get("mainComponent")
    target = {"housing", "lid"}
    if not (target.intersection(parts)
            or (isinstance(main, dict) and main.get("name") == "housing")
            or (isinstance(intent, dict) and intent.get("joint") == "rim_to_lid")):
        return None

    def result(reason, message, **metrics):
        ok = reason == "CONTACT"
        return dict(name="lid_contact", passed=ok, reason=reason,
                    severity="info" if ok else "error", message=message,
                    reference="housing", moving="lid", axis="+Z", **metrics)

    if any(len(parts.get(label, [])) != 1 for label in target):
        return result("PARTS_REQUIRED", "Expected exactly one housing and one lid.")

    import cadquery as cq
    top = cq.Workplane(obj=parts["housing"][0]).faces(">Z").vals()
    base = cq.Workplane(obj=parts["lid"][0]).faces("<Z").vals()
    if (len(top) != 1 or len(base) != 1
            or any(face.geomType() != "PLANE" for face in top + base)
            or top[0].normalAt().z < 0.999999 or base[0].normalAt().z > -0.999999):
        return result("INVALID_FACES", "Expected one horizontal rim and one lid underside.")

    rim, underside = top[0], base[0]
    gap = underside.Center().z - rim.Center().z
    if not math.isfinite(gap):
        raise ValueError("Invalid separation")
    metrics = dict(signedGapMm=round(gap, 8), contactAreaMm2=0.0)
    if abs(gap) > EPS_MM:
        reason = "GAP" if gap > 0 else "OVERLAP"
        return result(reason, f"Housing to lid: {gap:+.6g} mm along Z, expected 0 mm.", **metrics)
    area = math.fsum(face.Area() for face in rim.intersect(underside).Faces())
    if not math.isfinite(area) or area <= 1e-4:
        return result("NO_FACE_CONTACT", "No shared planar contact area.", **metrics)
    metrics["contactAreaMm2"] = round(area, 6)
    return result("CONTACT", "Housing and lid share a planar contact area.", **metrics)
