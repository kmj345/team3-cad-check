#include "mesh_check.h"

const char* const check_name = "orientability";

MeshResult evaluate(const cadgen_ax::mesh::TriangleMeshValidator& mesh) {
    const bool orientable = mesh.IsOrientable();
    return {orientable, {{"orientable", orientable}}};
}
