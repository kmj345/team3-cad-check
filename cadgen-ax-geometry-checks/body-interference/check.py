from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "common" / "python"))

from check_cli import CheckParser, run_check
from geometry import load_shape, validate_solids


def evaluate(args):
    if args.mode == "pair":
        from body_relations import VOLUME_TOLERANCE_MM3, evaluate_pair

        left = load_shape(args.left)
        right = load_shape(args.right)
        for shape in (left, right):
            valid, solids, _ = validate_solids(shape)
            if not valid or len(solids) != 1:
                return "unverified", {
                    "mode": "pair",
                    "message": "Each pair input must contain exactly one valid closed solid.",
                }
        result = evaluate_pair(left, right, {"kind": "noInterference"})
        status = result.pop("status")
        return status, {
            "mode": "pair",
            "volumeToleranceMm3": VOLUME_TOLERANCE_MM3,
            **result,
        }

    from body_interference import scan

    valid, solids, details = validate_solids(load_shape(args.geometry))
    if not valid:
        return "unverified", {
            "mode": "all",
            "message": "The input must contain only valid closed solids.",
            **details,
        }
    bodies = [
        {"shape": solid, "bodyNumber": number, "label": None}
        for number, solid in enumerate(solids, start=1)
    ]
    result = scan(bodies)
    status = "pass" if result.pop("passed") else "fail"
    return status, {"mode": "all", **result}


if __name__ == "__main__":
    parser = CheckParser(description="Check exact CAD body interference.")
    modes = parser.add_subparsers(dest="mode", required=True)
    all_bodies = modes.add_parser("all", help="Scan an assembly using the 1 mm3 threshold.")
    all_bodies.add_argument("geometry", help="Assembly BREP or STEP file.")
    pair = modes.add_parser("pair", help="Check two solids using the OCCT volume tolerance.")
    pair.add_argument("left", help="First BREP or STEP file.")
    pair.add_argument("right", help="Second BREP or STEP file.")
    raise SystemExit(run_check("body-interference", parser, evaluate))
