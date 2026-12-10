#pragma once

#include "mesh_validator.h"

#include <filesystem>
#include <map>
#include <string>

struct MeshResult {
    bool passed;
    std::map<std::string, bool> details;
};

cadgen_ax::mesh::TriangleMeshValidator load_stl(const std::filesystem::path& path);

// Each executable links exactly one check.cpp, which defines these symbols.
extern const char* const check_name;
MeshResult evaluate(const cadgen_ax::mesh::TriangleMeshValidator& mesh);
