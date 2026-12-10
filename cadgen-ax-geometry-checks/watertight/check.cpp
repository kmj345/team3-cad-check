#include "mesh_check.h"

const char* const check_name = "watertight";

MeshResult evaluate(const cadgen_ax::mesh::TriangleMeshValidator& mesh) {
    const bool closed_edges = mesh.IsEdgeManifold(false);
    const bool manifold_vertices = mesh.IsVertexManifold();
    const bool intersects = mesh.IsSelfIntersecting();
    const bool watertight = closed_edges && manifold_vertices && !intersects;
    return {watertight, {
        {"edgeManifoldClosed", closed_edges},
        {"vertexManifold", manifold_vertices},
        {"selfIntersecting", intersects},
        {"watertight", watertight},
    }};
}
