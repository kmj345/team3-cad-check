#include "mesh_check.h"

#include <cmath>
#include <stdexcept>

const char* const check_name = "positive-volume";

MeshResult evaluate(const cadgen_ax::mesh::TriangleMeshValidator& mesh) {
    // The upstream GetVolume requires watertightness and orientability.
    try {
        const double volume = mesh.GetVolume();
        if (!std::isfinite(volume)) {
            throw std::runtime_error("Mesh volume is not finite.");
        }
        const bool has_volume = volume > 0.0;
        return {has_volume, {{"hasVolume", has_volume}}};
    } catch (const std::domain_error&) {
        return {false, {{"hasVolume", false}}};
    }
}
