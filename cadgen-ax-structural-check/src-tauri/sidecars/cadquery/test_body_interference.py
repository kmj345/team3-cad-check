# test-meta: level=unit; requires=cadquery; purpose=contract,regression
"""All-pairs body interference scan for the Structural check (ADR-0005, #145).

Contract:
- scan(bodies) takes [{"bodyNumber": int, "label": str | None, "shape": cq.Shape}]
  and inspects every unordered body pair whose bounding boxes meet.
- A pair interferes when its exact overlap volume exceeds
  INTERFERENCE_VOLUME_MM3 (1 mm^3). Face contact and smaller overlaps pass.
- Each interference names both bodies (number and label), the overlap volume,
  and where it is: the centroid and axis-aligned bounds of the shared region.
- The scan is not bound by the relation tool's 64-body limit; above its own
  MAX_BODIES it raises instead of skipping pairs.
All geometry is synthetic. Regression source: session c1b87436, where touching
separate solids were rejected and a 110-body assembly exceeded relation limits.
"""
import unittest

import cadquery as cq

import body_interference as interference


def box(x=0.0, y=0.0, z=0.0, sx=10.0, sy=10.0, sz=10.0):
    """Axis-aligned box whose minimum corner is (x, y, z)."""
    return (
        cq.Workplane("XY")
        .box(sx, sy, sz, centered=(False, False, False))
        .translate((x, y, z))
        .val()
    )


def bodies(*shapes, labels=None):
    return [
        {"bodyNumber": index + 1,
         "label": None if labels is None else labels[index],
         "shape": shape}
        for index, shape in enumerate(shapes)
    ]


class ScanTests(unittest.TestCase):
    def test_threshold_is_one_cubic_millimeter(self):
        self.assertEqual(interference.INTERFERENCE_VOLUME_MM3, 1.0)
        self.assertGreater(interference.MAX_BODIES, 64)

    def test_face_contact_passes(self):
        result = interference.scan(bodies(box(), box(x=10.0), labels=["a.left", "a.right"]))
        self.assertTrue(result["passed"])
        self.assertEqual(result["bodyCount"], 2)
        self.assertEqual(result["interferences"], [])

    def test_overlap_above_threshold_fails_with_labels_volume_and_location(self):
        # Overlap region: x 8..10, y 0..10, z 0..10 -> 200 mm^3.
        result = interference.scan(
            bodies(box(), box(x=8.0), labels=["base.deck", "pump.motor"]))
        self.assertFalse(result["passed"])
        self.assertEqual(len(result["interferences"]), 1)
        found = result["interferences"][0]
        self.assertEqual(found["left"], {"bodyNumber": 1, "label": "base.deck"})
        self.assertEqual(found["right"], {"bodyNumber": 2, "label": "pump.motor"})
        self.assertAlmostEqual(found["overlapVolumeMm3"], 200.0, delta=1e-6)
        for actual, expected in zip(found["centroid"], (9.0, 5.0, 5.0)):
            self.assertAlmostEqual(actual, expected, delta=1e-6)
        for actual, expected in zip(found["bounds"]["min"], (8.0, 0.0, 0.0)):
            self.assertAlmostEqual(actual, expected, delta=1e-3)
        for actual, expected in zip(found["bounds"]["max"], (10.0, 10.0, 10.0)):
            self.assertAlmostEqual(actual, expected, delta=1e-3)

    def test_overlap_at_or_below_threshold_passes(self):
        # Overlap region: 0.05 x 10 x 1 = 0.5 mm^3.
        result = interference.scan(bodies(box(sz=1.0), box(x=9.95, sz=1.0)))
        self.assertTrue(result["passed"])
        self.assertEqual(result["interferences"], [])

    def test_unlabeled_bodies_report_null_labels(self):
        result = interference.scan(bodies(box(), box(x=5.0)))
        self.assertEqual(result["interferences"][0]["left"], {"bodyNumber": 1, "label": None})

    def test_only_pairs_with_meeting_bounds_are_candidates(self):
        result = interference.scan(bodies(box(), box(x=10.0), box(x=100.0)))
        self.assertEqual(result["candidatePairs"], 1)

    def test_more_bodies_than_the_relation_limit_are_scanned(self):
        # 110 touching 2 mm cubes in a row, plus one body that fully covers
        # cube 51 (8 mm^3 overlap) and only touches its neighbours' faces.
        shapes = [box(x=2.0 * i, sx=2.0, sy=2.0, sz=2.0) for i in range(110)]
        shapes.append(box(x=100.0, y=-0.5, sx=2.0, sy=10.0, sz=2.0))
        result = interference.scan(bodies(*shapes))
        self.assertEqual(result["bodyCount"], 111)
        self.assertFalse(result["passed"])
        pairs = {(f["left"]["bodyNumber"], f["right"]["bodyNumber"])
                 for f in result["interferences"]}
        self.assertEqual(pairs, {(51, 111)})

    def test_over_the_body_limit_raises_instead_of_skipping(self):
        shapes = [box(x=float(2 * i), sx=1.0, sy=1.0, sz=1.0)
                  for i in range(interference.MAX_BODIES + 1)]
        with self.assertRaises(ValueError):
            interference.scan(bodies(*shapes))


if __name__ == "__main__":
    unittest.main()
