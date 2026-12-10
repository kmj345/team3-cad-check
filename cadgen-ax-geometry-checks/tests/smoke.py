"""Exercise each CLI through its public entry point with synthetic CAD geometry."""

import argparse
import json
import math
from pathlib import Path
import re
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory

import cadquery as cq


ROOT = Path(__file__).resolve().parent.parent
MESH_CHECKS = ("self-intersection", "watertight", "two-manifold", "orientability", "positive-volume")


def expect(command, check, status, *, name_field="check"):
    result = subprocess.run(
        [str(arg) for arg in command], capture_output=True, text=True, timeout=60
    )
    context = f"{command}: stdout={result.stdout!r}, stderr={result.stderr!r}"
    if result.returncode != (2 if status == "error" else 0):
        raise AssertionError(context)
    report = json.loads(result.stdout)
    if (report[name_field], report["status"]) != (check, status):
        raise AssertionError(context)
    print(f"{check} {Path(command[-1]).name}: {status}")
    return report["details"]


def write_stl(path, triangles):
    with path.open("w", encoding="ascii") as output:
        output.write("solid fixture\n")
        for triangle in triangles:
            output.write("facet normal 0 0 0\nouter loop\n")
            for x, y, z in triangle:
                output.write(f"vertex {x} {y} {z}\n")
            output.write("endloop\nendfacet\n")
        output.write("endsolid fixture\n")


def mobius_strip():
    segments = 9
    vertices = []
    for index in range(segments):
        angle = 2 * math.pi * index / segments
        for side in (-0.2, 0.2):
            radius = 1 + side * math.cos(angle / 2)
            vertices.append((radius * math.cos(angle), radius * math.sin(angle),
                             side * math.sin(angle / 2)))
    triangles = []
    for index in range(segments):
        a, b = 2 * index, 2 * index + 1
        c, d = (a + 2, b + 2) if index + 1 < segments else (1, 0)
        triangles.extend(((vertices[a], vertices[b], vertices[c]),
                          (vertices[b], vertices[d], vertices[c])))
    return triangles


def check_mesh_clis(bin_dir, work):
    cube = ROOT / "fixtures/cube.stl"
    suffix = ".exe" if sys.platform == "win32" else ""

    def mesh(check, path, status):
        return expect([bin_dir / (check + suffix), path], check, status)

    for check in MESH_CHECKS:
        mesh(check, cube, "pass")

    open_cube = work / "open.stl"
    open_data = re.sub(r"facet normal[^\n]*\n.*?endfacet", "", cube.read_text(),
                       count=1, flags=re.DOTALL)
    open_cube.write_text(open_data)
    assert not mesh("watertight", open_cube, "fail")["watertight"]
    assert not mesh("two-manifold", open_cube, "fail")["edgeManifoldClosed"]
    mesh("positive-volume", open_cube, "fail")
    mesh("self-intersection", open_cube, "pass")

    crossing = work / "crossing.stl"
    write_stl(crossing, [
        ((0, 0, 0), (2, 0, 0), (0, 2, 0)),
        ((0.5, 0.5, -1), (0.5, 0.5, 1), (0.5, 1.5, 0)),
    ])
    assert mesh("self-intersection", crossing, "fail")["selfIntersecting"]
    mobius = work / "mobius.stl"
    write_stl(mobius, mobius_strip())
    assert not mesh("orientability", mobius, "fail")["orientable"]

    # Binary STL with a non-finite coordinate and an ASCII input with no faces
    # left after welding catch input errors before the predicates run.
    nonfinite = work / "nonfinite.stl"
    nonfinite.write_bytes(bytes(80) + struct.pack("<I12fH", 1, *([float("nan")] * 12), 0))
    mesh("self-intersection", nonfinite, "error")
    collapsed = work / "collapsed.stl"
    write_stl(collapsed, [((0, 0, 0), (0, 0, 0), (0, 0, 0))])
    mesh("watertight", collapsed, "error")
    mesh("watertight", work / "missing.stl", "error")


def check_exact_clis(work):
    def cad(check, status, *args):
        return expect([sys.executable, ROOT / check / "check.py", *args], check, status)

    def brep(name, shape):
        path = work / f"{name}.brep"
        if not shape.exportBrep(str(path)):
            raise AssertionError(f"Cannot generate {path}")
        return path

    def cube_at(x):
        return cq.Workplane().box(2, 2, 2).translate((x, 0, 0)).val()

    box = cube_at(0)
    touching = cube_at(2)
    small_overlap = cube_at(1.875)
    large_overlap = cube_at(1)
    base_brep = brep("box", box)
    touching_brep = brep("touching", touching)
    small_brep = brep("small_overlap", small_overlap)
    sheet_brep = brep("sheet", cube_at(5).Faces()[0])
    mixed_brep = brep("mixed", cq.Compound.makeCompound([box, cube_at(5).Faces()[0]]))
    contact = brep("assembly_contact", cq.Compound.makeCompound([box, touching]))
    small = brep("assembly_small", cq.Compound.makeCompound([box, small_overlap]))
    large = brep("assembly_large", cq.Compound.makeCompound([box, large_overlap]))
    touching_details = cad("exact-solid-validity", "pass", contact)
    assert touching_details["bodyCount"] == 2

    step = work / "box.step"
    box.exportStep(str(step))
    cad("exact-solid-validity", "pass", base_brep)
    cad("exact-solid-validity", "pass", step)
    cad("exact-solid-validity", "fail", sheet_brep)
    cad("exact-solid-validity", "fail", mixed_brep)
    invalid_step = work / "invalid.step"
    invalid_step.write_text("this is not STEP")
    cad("exact-solid-validity", "error", invalid_step)

    cad("body-interference", "pass", "pair", base_brep, touching_brep)
    cad("body-interference", "unverified", "pair", base_brep, sheet_brep)
    strict = cad("body-interference", "fail", "pair", base_brep, small_brep)
    assert math.isclose(strict["overlapVolumeMm3"], 0.5)
    cad("body-interference", "pass", "all", contact)
    cad("body-interference", "pass", "all", small)
    report = cad("body-interference", "fail", "all", large)
    assert math.isclose(report["interferences"][0]["overlapVolumeMm3"], 4)
    cad("body-interference", "error", "all", work / "missing.brep")


def check_converter(bin_dir, work):
    name = "cadquery-to-stl"
    suffix = ".exe" if sys.platform == "win32" else ""

    def convert(source, output, status):
        return expect([sys.executable, ROOT / name / "convert.py", source, output],
                      name, status, name_field="operation")

    out = work / "정육면체.stl"
    source = ROOT / "fixtures" / "cadquery_box.py"
    details = convert(source, out, "pass")
    assert details["triangles"] == 12
    assert details["bytes"] == out.stat().st_size
    expect([bin_dir / ("watertight" + suffix), out], "watertight", "pass")
    payload = out.read_bytes()
    convert(source, out, "error")
    assert out.read_bytes() == payload

    assembly = work / "assembly.py"
    assembly.write_text(
        "import cadquery as cq\n"
        "print('model is running')\n"
        "box = cq.Workplane().box(1, 1, 1)\n"
        "bodies = {'left': box, 'right': box.translate((2, 0, 0))}\n"
    )
    assert convert(assembly, work / "assembly.stl", "pass")["triangles"] == 24

    open_surface = work / "surface.py"
    open_surface.write_text(
        "import cadquery as cq\n"
        "result = cq.Workplane().box(1, 1, 1).faces('>Z').val()\n"
    )
    sheet = work / "surface.stl"
    convert(open_surface, sheet, "pass")
    expect([bin_dir / ("watertight" + suffix), sheet], "watertight", "fail")

    invalid = work / "invalid.py"
    invalid.write_text("raise SystemExit(0)\n")
    invalid_output = work / "invalid.stl"
    convert(invalid, invalid_output, "error")
    assert not invalid_output.exists()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("bin_dir", type=Path, help="CMake runtime output directory")
    args = parser.parse_args()
    with TemporaryDirectory(prefix="cadgen-geometry-smoke-") as directory:
        check_mesh_clis(args.bin_dir.resolve(), Path(directory))
        check_exact_clis(Path(directory))
        check_converter(args.bin_dir.resolve(), Path(directory))
