from pathlib import Path


def load_shape(filename):
    import cadquery as cq

    path = Path(filename)
    if not path.is_file():
        raise ValueError(f"Geometry input must be a regular file: {path}")
    suffix = path.suffix.lower()
    if suffix == ".brep":
        # A file object keeps path decoding on the Python side.
        from io import BytesIO

        shape = cq.Shape.importBrep(BytesIO(path.read_bytes()))
    elif suffix in (".step", ".stp"):
        roots = cq.importers.importStep(str(path)).vals()
        if not roots:
            raise ValueError("STEP file did not contain a readable shape.")
        # Independent STEP roots are separate workplane entries, including loose faces.
        shape = roots[0] if len(roots) == 1 else cq.Compound.makeCompound(roots)
    else:
        raise ValueError("Expected a .brep, .step or .stp file.")
    if not isinstance(shape, cq.Shape) or shape.isNull():
        raise ValueError("Geometry file did not contain a readable shape.")
    return shape


def contains_only_solids(candidate):
    """Check direct children, as in worker.py's exact export validation."""
    import cadquery as cq
    from OCP.TopoDS import TopoDS_Iterator

    if candidate.ShapeType() == "Solid":
        return True
    if candidate.ShapeType() != "Compound":
        return False
    children = TopoDS_Iterator(candidate.wrapped)
    found = False
    while children.More():
        found = True
        if not contains_only_solids(cq.Shape.cast(children.Value())):
            return False
        children.Next()
    return found


def validate_solids(shape):
    from body_relations import VOLUME_TOLERANCE_MM3, _single_solid

    solids = shape.Solids()
    invalid_bodies = [
        number for number, solid in enumerate(solids, start=1) if _single_solid(solid) is None
    ]
    only_solids = bool(solids) and contains_only_solids(shape)
    if only_solids:
        only_solids = all(
            len(getattr(shape, kind)()) == sum(len(getattr(solid, kind)()) for solid in solids)
            for kind in ("Faces", "Wires", "Edges", "Vertices")
        )
    occt_valid = shape.isValid()
    valid = only_solids and not invalid_bodies and occt_valid
    return valid, solids, {
        "bodyCount": len(solids),
        "containsOnlySolids": only_solids,
        "invalidBodyNumbers": invalid_bodies,
        "occtValid": occt_valid,
        "volumeToleranceMm3": VOLUME_TOLERANCE_MM3,
    }
