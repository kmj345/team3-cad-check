from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "common" / "python"))

from check_cli import CheckParser, run_check
from geometry import load_shape, validate_solids


def evaluate(args):
    valid, _, details = validate_solids(load_shape(args.geometry))
    return ("pass" if valid else "fail"), details


if __name__ == "__main__":
    parser = CheckParser(description="Check exact CAD solid validity.")
    parser.add_argument("geometry", help="Input BREP or STEP file.")
    raise SystemExit(run_check("exact-solid-validity", parser, evaluate))
