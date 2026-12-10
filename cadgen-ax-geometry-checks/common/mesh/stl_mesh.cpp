#include "mesh_check.h"
#include "utf8.h"

#include <cmath>
#include <cstdint>
#include <cstring>
#include <fstream>
#include <iterator>
#include <map>
#include <sstream>
#include <stdexcept>
#include <utility>
#include <vector>

namespace {

using cadgen_ax::mesh::TriangleMeshValidator;
using cadgen_ax::mesh::Vec3;

#include "stl_parsing.inc"

}  // namespace

cadgen_ax::mesh::TriangleMeshValidator load_stl(const std::filesystem::path& path) {
    if (!std::filesystem::is_regular_file(path)) {
        throw std::runtime_error("STL input must be a regular file.");
    }
    std::ifstream input(path, std::ios::binary);
    if (!input) {
        throw std::runtime_error("Cannot read STL: " + cadgen_ax::utf8::path_to_utf8(path));
    }
    const std::vector<std::uint8_t> bytes((std::istreambuf_iterator<char>(input)), {});
    std::vector<TriangleFacet> facets;
    if (bytes.size() >= 84 && 84ULL + 50ULL * read_u32_le(bytes, 80) == bytes.size()) {
        facets = parse_binary_stl(bytes);
    } else {
        facets = parse_ascii_stl(std::string(bytes.begin(), bytes.end()));
    }
    if (facets.empty()) {
        throw std::runtime_error("STL contains no triangles.");
    }

    auto mesh = index_triangle_soup(facets);
    mesh.MergeCloseVertices(1e-6);
    mesh.RemoveDegenerateTriangles();
    mesh.RemoveUnreferencedVertices();
    if (mesh.triangles().empty()) {
        throw std::runtime_error("STL contains no triangles after mesh cleanup.");
    }
    return mesh;
}
