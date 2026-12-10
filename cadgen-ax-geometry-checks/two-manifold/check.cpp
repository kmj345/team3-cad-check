#include "mesh_check.h"

const char* const check_name = "two-manifold";

MeshResult evaluate(const cadgen_ax::mesh::TriangleMeshValidator& mesh) {
    const bool closed_edges = mesh.IsEdgeManifold(false);
    const bool manifold_vertices = mesh.IsVertexManifold();
    return {closed_edges && manifold_vertices, {
        {"edgeManifoldClosed", closed_edges},
        {"vertexManifold", manifold_vertices},
    }};
}
