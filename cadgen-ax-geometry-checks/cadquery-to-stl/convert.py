from contextlib import chdir
import os
from pathlib import Path
import runpy
import struct
import sys
from tempfile import TemporaryDirectory

MODULE_DIR = Path(__file__).resolve().parent
sys.path[:0] = [str(MODULE_DIR), str(MODULE_DIR.parent / "common" / "python")]

from check_cli import CheckParser, run_check
from compose_result import compose_result


MAX_DISPLAY_TRIANGLES = 10_000_000
LINEAR_DEFLECTION_MM = 0.1
ANGULAR_DEFLECTION_RAD = 0.3


def load_model(cq, source):
    search_path = sys.path[:]
    sys.path.insert(0, str(source.parent))
    try:
        with chdir(source.parent):
            namespace = runpy.run_path(str(source), run_name="__cadquery__")
    except SystemExit as error:
        raise ValueError("CadQuery source exited before returning geometry.") from error
    finally:
        sys.path[:] = search_path

    result, _ = compose_result(cq, namespace)
    if isinstance(result, cq.Workplane):
        shapes = result.vals()
        if not shapes or not all(isinstance(shape, cq.Shape) for shape in shapes):
            raise ValueError("A result Workplane must contain CAD shapes.")
        result = cq.Compound.makeCompound(shapes)
    if not isinstance(result, cq.Shape) or result.isNull():
        raise ValueError("Define a CadQuery result or bodies in the source.")
    if not result.isValid() or not result.Faces():
        raise ValueError("STL export needs valid CAD geometry with faces.")
    return result


def export_stl(shape, output):
    # Stage and publish on the same filesystem without replacing an existing STL.
    with TemporaryDirectory(prefix=".cadquery-stl-", dir=output.parent) as temp:
        staged = Path(temp) / "model.stl"
        if not shape.exportStl(
            str(staged),
            tolerance=LINEAR_DEFLECTION_MM,
            angularTolerance=ANGULAR_DEFLECTION_RAD,
            ascii=False,
            relative=False,
            parallel=True,
        ):
            raise RuntimeError("OCCT STL export failed.")
        with staged.open("rb") as stream:
            header = stream.read(84)
        if len(header) != 84:
            raise RuntimeError("OCCT produced an incomplete binary STL header.")
        triangles = struct.unpack_from("<I", header, 80)[0]
        if not 1 <= triangles <= MAX_DISPLAY_TRIANGLES:
            raise RuntimeError("STL triangle count is outside the supported range.")
        size = staged.stat().st_size
        if size != 84 + 50 * triangles:
            raise RuntimeError("Binary STL size does not match its triangle count.")
        os.link(staged, output)
    return {
        "output": str(output),
        "triangles": triangles,
        "bytes": size,
        "linearDeflectionMm": LINEAR_DEFLECTION_MM,
        "angularDeflectionRad": ANGULAR_DEFLECTION_RAD,
    }


def convert(args):
    import cadquery as cq

    source = Path(args.source).resolve()
    output = Path(args.output).absolute()
    if source.suffix.lower() != ".py" or not source.is_file():
        raise ValueError("Input must be an existing CadQuery .py file.")
    if output.suffix.lower() != ".stl":
        raise ValueError("Output path must end in .stl.")
    if output.exists() or output.is_symlink():
        raise FileExistsError(f"Output already exists: {output}")
    if not output.parent.is_dir():
        raise ValueError(f"Output directory does not exist: {output.parent}")
    return "pass", export_stl(load_model(cq, source), output)


if __name__ == "__main__":
    parser = CheckParser(description="Convert a CadQuery model script to binary STL.")
    parser.add_argument("source", help="CadQuery .py file defining result or bodies.")
    parser.add_argument("output", help="New .stl file path.")
    raise SystemExit(run_check("cadquery-to-stl", parser, convert, name_field="operation"))
