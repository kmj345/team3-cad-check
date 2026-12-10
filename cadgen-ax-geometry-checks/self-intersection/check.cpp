#include "mesh_check.h"

const char* const check_name = "self-intersection";

MeshResult evaluate(const cadgen_ax::mesh::TriangleMeshValidator& mesh) {
    const bool intersects = mesh.IsSelfIntersecting();
    return {!intersects, {{"selfIntersecting", intersects}}};
}
