// test-meta: level=unit; requires=none; purpose=contract
#include "mesh_intersection_fixed.h"
#include "mesh_validator.h"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdlib>
#include <iostream>
#include <limits>
#include <random>
#include <stdexcept>
#include <string>
#include <vector>

namespace {

using cadgen_ax::mesh::TriangleMeshValidator;
using cadgen_ax::mesh::Vec3;
using cadgen_ax::mesh::Triangle;
namespace fixed = cadgen_ax::mesh::fixed;

void require(bool condition, const std::string& message) {
    if (!condition) {
        std::cerr << message << '\n';
        std::exit(1);
    }
}

Vec3 rotate_z_45(const Vec3& point) {
    const double value = std::sqrt(0.5);
    return {value * point.x - value * point.y,
            value * point.x + value * point.y,
            point.z};
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_vent_0_minimal_false_positive() {
    const Vec3 p0{4, 6.907261063532883, 19.302275553302263};
    const Vec3 p1{10, 6.907261063532883, 19.302275553302263};
    const Vec3 p2{10, 6.982303701729662, 19.354820974254790};
    const Vec3 q0{4, 7.150000000000000, 19.472243186433545};
    const Vec3 q1{124.4, 6.982303701729662, 19.354820974254790};
    const Vec3 q2{124.4, 7.150000000000000, 19.472243186433545};

    TriangleMeshValidator production({p0, p1, p2, q0, q1, q2},
                                     {{0, 1, 2}, {3, 4, 5}});
    require(!production.IsSelfIntersecting(),
            "the production validator must reject the vent_0 false positive");
    require(!fixed::TriangleTriangleIntersects(p0, p1, p2, q0, q1, q2),
            "the fixed predicate must reject the vent_0 false positive");

    require(!fixed::TriangleTriangleIntersects(p0, p1, p2, q1, q2, q0) &&
            !fixed::TriangleTriangleIntersects(p0, p1, p2, q2, q0, q1),
            "cyclic permutations must preserve the fixed result");
    require(!fixed::TriangleTriangleIntersects(
                rotate_z_45(p0), rotate_z_45(p1), rotate_z_45(p2),
                rotate_z_45(q0), rotate_z_45(q1), rotate_z_45(q2)),
            "rigid rotation must preserve the fixed result");
}

void test_coplanar_cases() {
    const Vec3 p0{0.0, 0.0, 0.0};
    const Vec3 p1{2.0, 0.0, 0.0};
    const Vec3 p2{0.0, 2.0, 0.0};

    require(fixed::TriangleTriangleIntersects(
                p0, p1, p2,
                {0.25, 0.25, 0.0}, {1.0, 0.25, 0.0}, {0.25, 1.0, 0.0}),
            "overlapping coplanar triangles must intersect");
    require(!fixed::TriangleTriangleIntersects(
                p0, p1, p2,
                {3.0, 3.0, 0.0}, {4.0, 3.0, 0.0}, {3.0, 4.0, 0.0}),
            "separated coplanar triangles must not intersect");
    require(fixed::TriangleTriangleIntersects(
                p0, p1, p2,
                {2.0, 0.0, 0.0}, {3.0, 0.0, 0.0}, {2.0, 1.0, 0.0}),
            "coplanar point contact must intersect");
}

void test_noncoplanar_cases() {
    const Vec3 p0{0.0, 0.0, 0.0};
    const Vec3 p1{2.0, 0.0, 0.0};
    const Vec3 p2{0.0, 2.0, 0.0};

    require(fixed::TriangleTriangleIntersects(
                p0, p1, p2,
                {0.5, 0.5, -1.0}, {0.5, 0.5, 1.0}, {1.0, 1.0, 1.0}),
            "a non-coplanar triangle piercing another triangle must intersect");
    require(!fixed::TriangleTriangleIntersects(
                p0, p1, p2,
                {0.0, 0.0, 3.0}, {2.0, 0.0, 3.0}, {0.0, 2.0, 3.0}),
            "parallel triangles on distinct planes must not intersect");
    require(fixed::TriangleTriangleIntersects(
                p0, p1, p2,
                {0.0, 0.0, 0.0}, {0.0, 0.0, 1.0}, {1.0, 0.0, 1.0}),
            "non-coplanar point contact must intersect");
}

void require_pair_permutations(const std::array<Vec3, 6>& vertices,
                               bool expected,
                               const std::string& message) {
    // Winding, starting vertex, and operand order cannot change intersection.
    const std::array<std::array<std::size_t, 3>, 6> permutations{{
        {0, 1, 2}, {1, 2, 0}, {2, 0, 1},
        {0, 2, 1}, {2, 1, 0}, {1, 0, 2}}};
    for (const auto& p : permutations) {
        for (const auto& q : permutations) {
            require(fixed::TriangleTriangleIntersects(
                        vertices[p[0]], vertices[p[1]], vertices[p[2]],
                        vertices[3 + q[0]], vertices[3 + q[1]], vertices[3 + q[2]])
                        == expected,
                    message);
            require(fixed::TriangleTriangleIntersects(
                        vertices[3 + q[0]], vertices[3 + q[1]], vertices[3 + q[2]],
                        vertices[p[0]], vertices[p[1]], vertices[p[2]]) == expected,
                    message + " (swapped triangles)");
        }
    }
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_universal_joint_float32_plane_slice_regression() {
    // Unmodified binary-STL coordinates of triangles 4065 and 4072 from the
    // output yoke's planar flare. Float32 rounding puts all P vertices within
    // Q's plane-distance band, while the normalized normal sine is just above
    // 1e-6. These separated triangles must be evaluated instead of throwing.
    const std::array<Vec3, 6> vertices{{
        {24.928203582763672, 18, 27.176914215087891},
        {28.889482498168945, 9.3179292678833008, 34.915061950683594},
        {29.45606803894043, 8.9442720413208008, 35.019405364990234},
        {11.071796417236328, 18, 35.176914215087891},
        {16.255437850952148, 10, 41.421741485595703},
        {27.744562149047852, 10, 34.788494110107422}}};
    require_pair_permutations(vertices, false,
                              "separated float32 yoke triangles must not intersect");
    TriangleMeshValidator production(
        std::vector<Vec3>(vertices.begin(), vertices.end()), {{0, 1, 2}, {3, 4, 5}});
    require(!production.IsSelfIntersecting(),
            "production mesh validation must complete for the yoke regression");
    require(fixed::GetSelfIntersectingTriangles(production.vertices(),
                                               production.triangles()).empty(),
            "pair enumeration must complete without inventing a yoke intersection");
    auto rotated = vertices;
    for (Vec3& vertex : rotated) vertex = rotate_z_45(vertex);
    require_pair_permutations(rotated, false,
                              "rigid rotation must preserve the yoke regression result");
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_tolerance_band_still_detects_real_intersection() {
    // The small triangle is in the large triangle's plane-distance band,
    // despite their distinct plane normals. The large triangle crosses the
    // small triangle along x=0. Rotation keeps axis normalization well-scaled.
    std::array<Vec3, 6> crossing{{
        {-0.1, -0.1, 0}, {0.1, -0.1, 0}, {0, 0.1, 0},
        {-1, -1, -2e-6}, {1, -1, 2e-6}, {0, 1, 0}}};
    const double value = std::sqrt(0.5);
    for (Vec3& vertex : crossing) {
        vertex = {value * vertex.x + value * vertex.z, vertex.y,
                  -value * vertex.x + value * vertex.z};
    }
    require_pair_permutations(crossing, true,
                              "a plane-distance band must not hide a real crossing");
    TriangleMeshValidator production(
        std::vector<Vec3>(crossing.begin(), crossing.end()), {{0, 1, 2}, {3, 4, 5}});
    require(production.IsSelfIntersecting(),
            "production validation must still flag a real tolerance-band crossing");
    const auto pairs = fixed::GetSelfIntersectingTriangles(production.vertices(),
                                                          production.triangles());
    require(pairs.size() == 1 && pairs[0] == fixed::TrianglePair{0, 1},
            "pair enumeration must retain the real tolerance-band crossing");
}

void test_mesh_pair_enumeration() {
    const std::vector<Vec3> vertices{
        {0.0, 0.0, 0.0}, {2.0, 0.0, 0.0}, {0.0, 2.0, 0.0},
        {0.5, 0.5, -1.0}, {0.5, 0.5, 1.0}, {1.0, 1.0, 1.0}};
    const std::vector<Triangle> triangles{{0, 1, 2}, {3, 4, 5}};
    const auto pairs = fixed::GetSelfIntersectingTriangles(vertices, triangles);
    require(pairs.size() == 1 && pairs[0] == fixed::TrianglePair{0, 1},
            "mesh enumeration must return the intersecting non-neighbor pair");

    const std::vector<Vec3> neighbor_vertices{
        {0.0, 0.0, 0.0}, {1.0, 0.0, 0.0}, {0.0, 1.0, 0.0},
        {0.0, 0.0, 1.0}, {1.0, 0.0, 1.0}};
    const std::vector<Triangle> neighbors{{0, 1, 2}, {0, 3, 4}};
    require(fixed::GetSelfIntersectingTriangles(neighbor_vertices, neighbors).empty(),
            "mesh enumeration must preserve the shared-index neighbor exclusion");
}

void test_fail_fast_inputs() {
    bool threw = false;
    try {
        fixed::TriangleTriangleIntersects(
            {0.0, 0.0, 0.0}, {1.0, 0.0, 0.0}, {2.0, 0.0, 0.0},
            {0.0, 0.0, 1.0}, {1.0, 0.0, 1.0}, {0.0, 1.0, 1.0});
    } catch (const std::domain_error&) {
        threw = true;
    }
    require(threw, "a zero-area triangle must fail fast");

    threw = false;
    try {
        fixed::IntersectionTolerance invalid;
        invalid.normal_sine = std::numeric_limits<double>::quiet_NaN();
        fixed::TriangleTriangleIntersects(
            {0.0, 0.0, 0.0}, {1.0, 0.0, 0.0}, {0.0, 1.0, 0.0},
            {0.0, 0.0, 1.0}, {1.0, 0.0, 1.0}, {0.0, 1.0, 1.0}, invalid);
    } catch (const std::invalid_argument&) {
        threw = true;
    }
    require(threw, "an invalid tolerance must fail fast");

    threw = false;
    try {
        fixed::GetSelfIntersectingTriangles(
            {{0.0, 0.0, 0.0}, {1.0, 0.0, 0.0}, {0.0, 1.0, 0.0}},
            {{0, 1, 3}});
    } catch (const std::invalid_argument&) {
        threw = true;
    }
    require(threw, "an out-of-range mesh index must fail fast");
}

// Keep the original broad-phase contract as a test-only oracle. The direct
// predicate alone can accept tolerance-band contacts outside the exact AABB.
std::vector<fixed::TrianglePair> brute_force_pairs(
        const std::vector<Vec3>& vertices,
        const std::vector<Triangle>& triangles,
        const fixed::IntersectionTolerance& tolerance) {
    std::vector<fixed::TrianglePair> pairs;
    for (std::size_t i = 0; i < triangles.size(); ++i) {
        const auto& p = triangles[i];
        for (std::size_t j = i + 1; j < triangles.size(); ++j) {
            const auto& q = triangles[j];
            bool neighbor = false;
            for (auto index : p) {
                neighbor = neighbor || std::find(q.begin(), q.end(), index) != q.end();
            }
            if (neighbor) continue;
            bool separated = false;
            for (int axis = 0; axis < 3; ++axis) {
                const auto coordinate = [axis](const Vec3& v) {
                    return axis == 0 ? v.x : axis == 1 ? v.y : v.z;
                };
                const auto p_range = std::minmax({coordinate(vertices[p[0]]),
                    coordinate(vertices[p[1]]), coordinate(vertices[p[2]])});
                const auto q_range = std::minmax({coordinate(vertices[q[0]]),
                    coordinate(vertices[q[1]]), coordinate(vertices[q[2]])});
                separated = separated || p_range.second < q_range.first ||
                    q_range.second < p_range.first;
            }
            if (!separated && fixed::TriangleTriangleIntersects(
                    vertices[p[0]], vertices[p[1]], vertices[p[2]],
                    vertices[q[0]], vertices[q[1]], vertices[q[2]], tolerance)) {
                pairs.push_back({i, j});
            }
        }
    }
    return pairs;
}

void require_matches_brute_force(const std::vector<Vec3>& vertices,
                                const std::vector<Triangle>& triangles,
                                const fixed::IntersectionTolerance& tolerance = {}) {
    const auto expected = brute_force_pairs(vertices, triangles, tolerance);
    require(fixed::GetSelfIntersectingTriangles(vertices, triangles, tolerance) == expected,
            "BVH enumeration must preserve every pair, lexicographic order and uniqueness");
    require(fixed::IsSelfIntersecting(vertices, triangles, tolerance) == !expected.empty(),
            "BVH boolean query must agree with the original all-pairs contract");
}

void append_facet(std::vector<Vec3>& vertices, std::vector<Triangle>& triangles,
                  const Vec3& a, const Vec3& b, const Vec3& c) {
    const auto first = vertices.size();
    vertices.insert(vertices.end(), {a, b, c});
    triangles.push_back({first, first + 1, first + 2});
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_bvh_equivalence() {
    require_matches_brute_force({}, {});
    require_matches_brute_force({{0, 0, 0}, {1, 0, 0}, {0, 1, 0}}, {{0, 1, 2}});
    std::mt19937 random(1729);
    const auto sample = [&]() { return static_cast<double>(random() % 2001) / 1000.0 - 1.0; };
    for (int scene = 0; scene < 12; ++scene) {
        std::vector<Vec3> vertices;
        std::vector<Triangle> triangles;
        for (int i = 0; i < 80; ++i) {
            const double offset = (scene % 3 == 0) ? (i % 8) * 5.0 : 0.0;
            const auto point = [&]() {
                return Vec3{offset + sample(), sample(), scene % 3 == 1 ? 0.0 : sample()};
            };
            const Vec3 a = point();
            const Vec3 b = point();
            const Vec3 c = point();
            append_facet(vertices, triangles, a, b, c);
        }
        // Indexed neighbors and duplicate geometry exercise exclusion rules.
        triangles.push_back({triangles[0][0], triangles[1][1], triangles[1][2]});
        triangles.push_back(triangles[0]);
        require_matches_brute_force(vertices, triangles);
        require_matches_brute_force(vertices, triangles, {1e-4, 1e-4});
        std::reverse(triangles.begin(), triangles.end());
        require_matches_brute_force(vertices, triangles);
    }
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_bvh_boundary_and_identical_bounds() {
    std::vector<Vec3> vertices;
    std::vector<Triangle> triangles;
    for (int i = 0; i < 24; ++i) {
        append_facet(vertices, triangles, {0, 0, 0}, {2, 0, 0}, {0, 2, 0});
    }
    // Inclusive AABB contact must survive pruning across tree branches.
    append_facet(vertices, triangles, {2, 0, 0}, {3, 0, 0}, {2, 1, 0});
    require_matches_brute_force(vertices, triangles);
    require(fixed::GetSelfIntersectingTriangles(vertices, triangles).size() == 300,
            "identical bounds and touching non-neighbor triangles must all be retained");
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_bvh_extreme_coordinates_and_aabb_separation() {
    std::vector<Vec3> vertices;
    std::vector<Triangle> triangles;
    for (int i = 0; i < 32; ++i) {
        const double x = (i - 16.0) * 1e307;
        append_facet(vertices, triangles, {x, 0, 0}, {x + 1e300, 0, 0}, {x, 1, 0});
    }
    require_matches_brute_force(vertices, triangles);
    // The narrow-phase tolerance accepts this near contact; the existing exact
    // AABB contract still excludes it and the BVH must retain that distinction.
    vertices.clear();
    triangles.clear();
    append_facet(vertices, triangles, {0, 0, 0}, {1, 0, 0}, {0, 1, 0});
    append_facet(vertices, triangles, {1 + 1e-8, 0, 0}, {2, 0, 0}, {1 + 1e-8, 1, 0});
    require(fixed::TriangleTriangleIntersects(vertices[0], vertices[1], vertices[2],
                                              vertices[3], vertices[4], vertices[5]),
            "the near-contact fixture must exercise the narrow-phase tolerance");
    require_matches_brute_force(vertices, triangles);
    require(!fixed::IsSelfIntersecting(vertices, triangles),
            "BVH pruning must retain exact AABB separation without tolerance expansion");
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_bvh_sparse_mesh() {
    std::vector<Vec3> vertices;
    std::vector<Triangle> triangles;
    for (std::size_t i = 0; i < 10000; ++i) {
        const double x = static_cast<double>(i) * 4.0;
        append_facet(vertices, triangles, {x, 0, 0}, {x + 1, 0, 0}, {x, 1, 0});
    }
    require(!fixed::IsSelfIntersecting(vertices, triangles),
            "a large spatially separated mesh must have no self-intersections");
    require(fixed::GetSelfIntersectingTriangles(vertices, triangles).empty(),
            "a large spatially separated mesh must enumerate no pairs");
    append_facet(vertices, triangles, {39996.25, 0.25, -1},
                 {39996.25, 0.25, 1}, {39996.5, 0.25, 1});
    require(fixed::IsSelfIntersecting(vertices, triangles),
            "a crossing at the end of a large sparse mesh must still be found");
    require(fixed::GetSelfIntersectingTriangles(vertices, triangles) ==
                std::vector<fixed::TrianglePair>{{9999, 10000}},
            "sparse pruning must preserve original triangle indices");
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_bvh_fail_fast_inputs() {
    for (bool enumerate : {false, true}) {
        const auto query = [enumerate](const std::vector<Vec3>& vertices,
                                       const std::vector<Triangle>& triangles,
                                       const fixed::IntersectionTolerance& tolerance) {
            if (enumerate) {
                fixed::GetSelfIntersectingTriangles(vertices, triangles, tolerance);
            } else {
                fixed::IsSelfIntersecting(vertices, triangles, tolerance);
            }
        };
        const auto require_invalid = [&](const std::vector<Vec3>& vertices,
                                         const std::vector<Triangle>& triangles,
                                         const fixed::IntersectionTolerance& tolerance) {
            bool threw = false;
            try { query(vertices, triangles, tolerance); }
            catch (const std::invalid_argument&) { threw = true; }
            require(threw, "both BVH queries must validate input even with fewer than two triangles");
        };
        require_invalid({{std::numeric_limits<double>::infinity(), 0, 0}}, {}, {});
        require_invalid({{0, 0, 0}}, {{0, 0, 1}}, {});
        require_invalid({}, {}, {0.0, 1e-6});
        bool threw = false;
        try {
            query({{0, 0, 0}, {1, 0, 0}, {2, 0, 0},
                   {0, -1, 0}, {2, -1, 0}, {0, 1, 0}},
                  {{0, 1, 2}, {3, 4, 5}}, {});
        } catch (const std::domain_error&) { threw = true; }
        require(threw, "an overlapping zero-area candidate must propagate the predicate error");
    }
}

// test-meta: level=unit; requires=none; purpose=contract,regression
void test_bvh_preserves_early_exit_and_error_order() {
    std::vector<Vec3> vertices;
    std::vector<Triangle> triangles;
    append_facet(vertices, triangles, {0, 0, 0}, {2, 0, 0}, {0, 2, 0});
    append_facet(vertices, triangles, {0.5, 0.5, -1}, {0.5, 0.5, 1}, {1, 1, 1});
    append_facet(vertices, triangles, {0, 0, 0}, {1, 0, 0}, {2, 0, 0});
    for (int i = 0; i < 24; ++i) {
        const double x = 10 + i * 4.0;
        append_facet(vertices, triangles, {x, 0, 0}, {x + 1, 0, 0}, {x, 1, 0});
    }
    require(fixed::IsSelfIntersecting(vertices, triangles),
            "boolean query must stop at the first crossing before later invalid candidates");
    bool threw = false;
    try { fixed::GetSelfIntersectingTriangles(vertices, triangles); }
    catch (const std::domain_error&) { threw = true; }
    require(threw, "enumeration must propagate a later invalid candidate without returning partial results");
    std::swap(triangles[1], triangles[2]);
    threw = false;
    try { fixed::IsSelfIntersecting(vertices, triangles); }
    catch (const std::domain_error&) { threw = true; }
    require(threw, "boolean query must preserve candidate index order for errors before a crossing");
}

}  // namespace

int main() {
    test_vent_0_minimal_false_positive();
    test_coplanar_cases();
    test_noncoplanar_cases();
    test_universal_joint_float32_plane_slice_regression();
    test_tolerance_band_still_detects_real_intersection();
    test_mesh_pair_enumeration();
    test_fail_fast_inputs();
    test_bvh_equivalence();
    test_bvh_boundary_and_identical_bounds();
    test_bvh_extreme_coordinates_and_aabb_separation();
    test_bvh_sparse_mesh();
    test_bvh_fail_fast_inputs();
    test_bvh_preserves_early_exit_and_error_order();
    return 0;
}
