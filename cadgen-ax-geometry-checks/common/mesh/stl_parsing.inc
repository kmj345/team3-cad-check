// Extracted from src-tauri/sidecars/structural-anchor/src/mesh_stats.inc.cpp.

struct TriangleFacet {
    Vec3 a;
    Vec3 b;
    Vec3 c;
};

struct Vec3Less {
    bool operator()(const Vec3& left, const Vec3& right) const {
        if (left.x != right.x) return left.x < right.x;
        if (left.y != right.y) return left.y < right.y;
        return left.z < right.z;
    }
};

TriangleMeshValidator index_triangle_soup(const std::vector<TriangleFacet>& facets) {
    std::vector<Vec3> vertices;
    std::vector<cadgen_ax::mesh::Triangle> triangles;
    std::map<Vec3, std::size_t, Vec3Less> vertex_indices;
    vertices.reserve(facets.size() * 3);
    triangles.reserve(facets.size());

    const auto get_index = [&](const Vec3& vertex) -> std::size_t {
        if (!std::isfinite(vertex.x) || !std::isfinite(vertex.y) ||
            !std::isfinite(vertex.z)) {
            throw std::runtime_error("STL contains a non-finite vertex coordinate");
        }
        const auto existing = vertex_indices.find(vertex);
        if (existing != vertex_indices.end()) return existing->second;
        const std::size_t index = vertices.size();
        vertices.push_back(vertex);
        vertex_indices.emplace(vertex, index);
        return index;
    };

    for (const TriangleFacet& facet : facets) {
        triangles.push_back({get_index(facet.a), get_index(facet.b), get_index(facet.c)});
    }
    return TriangleMeshValidator(std::move(vertices), std::move(triangles));
}

float read_float_le(const std::vector<std::uint8_t>& bytes, std::size_t offset) {
    std::uint32_t raw = static_cast<std::uint32_t>(bytes[offset])
        | (static_cast<std::uint32_t>(bytes[offset + 1]) << 8)
        | (static_cast<std::uint32_t>(bytes[offset + 2]) << 16)
        | (static_cast<std::uint32_t>(bytes[offset + 3]) << 24);
    float value = 0.0f;
    std::memcpy(&value, &raw, sizeof(float));
    return value;
}

std::uint32_t read_u32_le(const std::vector<std::uint8_t>& bytes, std::size_t offset) {
    return static_cast<std::uint32_t>(bytes[offset])
        | (static_cast<std::uint32_t>(bytes[offset + 1]) << 8)
        | (static_cast<std::uint32_t>(bytes[offset + 2]) << 16)
        | (static_cast<std::uint32_t>(bytes[offset + 3]) << 24);
}

std::vector<TriangleFacet> parse_binary_stl(const std::vector<std::uint8_t>& bytes) {
    const std::uint32_t triangle_count = read_u32_le(bytes, 80);
    std::vector<TriangleFacet> triangles;
    triangles.reserve(triangle_count);
    std::size_t offset = 84;
    for (std::uint32_t i = 0; i < triangle_count; ++i) {
        offset += 12;
        TriangleFacet triangle;
        triangle.a = {read_float_le(bytes, offset), read_float_le(bytes, offset + 4), read_float_le(bytes, offset + 8)};
        offset += 12;
        triangle.b = {read_float_le(bytes, offset), read_float_le(bytes, offset + 4), read_float_le(bytes, offset + 8)};
        offset += 12;
        triangle.c = {read_float_le(bytes, offset), read_float_le(bytes, offset + 4), read_float_le(bytes, offset + 8)};
        offset += 14;
        triangles.push_back(triangle);
    }
    return triangles;
}

std::vector<TriangleFacet> parse_ascii_stl(const std::string& text) {
    std::istringstream in(text);
    std::string line;
    std::vector<Vec3> pending_vertices;
    std::vector<TriangleFacet> triangles;
    while (std::getline(in, line)) {
        std::istringstream words(line);
        std::string token;
        words >> token;
        if (token != "vertex") continue;
        Vec3 vertex;
        if (!(words >> vertex.x >> vertex.y >> vertex.z)) {
            throw std::runtime_error("ASCII STL contains a malformed vertex");
        }
        pending_vertices.push_back(vertex);
        if (pending_vertices.size() == 3) {
            triangles.push_back({pending_vertices[0], pending_vertices[1], pending_vertices[2]});
            pending_vertices.clear();
        }
    }
    if (!pending_vertices.empty()) {
        throw std::runtime_error("ASCII STL contains an incomplete triangle facet");
    }
    return triangles;
}

