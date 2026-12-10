"""Body composition extracted from the CADGen-AX CadQuery worker."""

import re


MAX_BODIES = 1000
BODY_LABEL_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}")


def compose_result(cq, namespace):
    """Return the value to export and, for a `bodies` source, its label plan.

    A `bodies` source is composed into one compound in label order, then list
    order, then each shape's depth-first order (ADR-0001). Body numbers are
    the composed result's `Solids()` order, so each label owns the
    consecutive numbers of its solids.
    """
    if "bodies" not in namespace:
        return namespace.get("result"), None
    if "result" in namespace:
        raise ValueError("Assign either result or bodies, not both")
    bodies = namespace["bodies"]
    if not isinstance(bodies, dict):
        raise TypeError("bodies must be a dict of body label to shapes")
    if not bodies:
        raise ValueError("bodies must name at least one body")
    from OCP.TopAbs import TopAbs_COMPOUND, TopAbs_COMPSOLID, TopAbs_SOLID
    from OCP.TopoDS import TopoDS_Iterator
    from OCP.TopTools import TopTools_IndexedMapOfShape

    unsupported = "must be a cq.Shape, cq.Workplane, or a list of them"
    registered = TopTools_IndexedMapOfShape()  # Its hasher is OCCT IsSame.
    shapes = []
    plan = []
    solid_count = 0

    def register(label, shape):
        # Walk containers with TopoDS_Iterator so repeated children are seen;
        # Solids() would silently merge them and break the label manifest.
        nonlocal solid_count
        found = 0
        pending = [shape.wrapped]
        while pending:
            native = pending.pop()
            kind = native.ShapeType()
            if kind in (TopAbs_COMPOUND, TopAbs_COMPSOLID):
                children = []
                iterator = TopoDS_Iterator(native)
                while iterator.More():
                    children.append(iterator.Value())
                    iterator.Next()
                pending.extend(reversed(children))
                continue
            if registered.Contains(native):
                raise ValueError(f"Body label {label!r}: a shape is registered more than once")
            registered.Add(native)
            if kind == TopAbs_SOLID:
                found += 1
                solid_count += 1
                if solid_count > MAX_BODIES:
                    raise ValueError(f"bodies exceeds the body limit of {MAX_BODIES}")
        return found

    for label, value in bodies.items():
        if not isinstance(label, str) or not BODY_LABEL_PATTERN.fullmatch(label):
            raise ValueError(f"Invalid body label {label!r}")
        items = list(value) if isinstance(value, (list, tuple)) else [value]
        if not items:
            raise ValueError(f"Body label {label!r} has no shapes")
        label_shapes = []
        for item in items:
            if isinstance(item, cq.Workplane):
                values = item.vals()
                if not values:
                    raise ValueError(f"Body label {label!r} has no shapes")
                if not all(isinstance(entry, cq.Shape) for entry in values):
                    raise TypeError(f"Body label {label!r} {unsupported}")
                label_shapes.extend(values)
            elif isinstance(item, cq.Shape):
                label_shapes.append(item)
            else:
                raise TypeError(f"Body label {label!r} {unsupported}")
        count = 0
        for shape in label_shapes:
            if shape.isNull():
                raise ValueError(f"Body label {label!r} has a null shape")
            count += register(label, shape)
        shapes.extend(label_shapes)
        plan.append((label, count))
    composed = cq.Compound.makeCompound(shapes)
    if len(composed.Solids()) != solid_count:
        raise RuntimeError("Composed result body count differs from the registered bodies")
    labels = []
    first = 1
    for label, count in plan:
        labels.append({"label": label, "bodyNumbers": list(range(first, first + count))})
        first += count
    return composed, labels
