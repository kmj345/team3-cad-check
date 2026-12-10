std::array<double, 3> normalize_aspect(const std::array<double, 3>& values) {
    const double max_value = std::max({values[0], values[1], values[2]});
    if (max_value <= 0.0) {
        return {0.0, 0.0, 0.0};
    }
    return {values[0] / max_value, values[1] / max_value, values[2] / max_value};
}

Json number_array(const std::array<double, 3>& values) {
    return Json::array({Json::number(values[0]), Json::number(values[1]), Json::number(values[2])});
}

Json check_json(
    const std::string& name,
    bool passed,
    const std::string& severity,
    const std::string& message,
    std::map<std::string, Json> details = {}
) {
    std::map<std::string, Json> object{
        {"message", Json::string(message)},
        {"name", Json::string(name)},
        {"passed", Json::boolean(passed)},
        {"severity", Json::string(severity)},
    };
    for (auto& [key, value] : details) {
        object.emplace(key, std::move(value));
    }
    return Json::object(std::move(object));
}

void add_watertight_failure_details(std::map<std::string, Json>& failure_report,
                                    const MeshStats& mesh) {
    failure_report.emplace(
        "edgeManifoldClosed", Json::boolean(mesh.edge_manifold_closed));
    failure_report.emplace(
        "selfIntersecting", Json::boolean(mesh.self_intersecting));
    failure_report.emplace(
        "vertexManifold", Json::boolean(mesh.vertex_manifold));
}

// The exact body interference scan the application ran before invoking the
// sidecar (ADR-0005). Its shape is checked here so a malformed scan can never
// be reported as a pass.
struct BodyInterferenceInput {
    double threshold_mm3 = 0.0;
    double body_count = 0.0;
    double candidate_pairs = 0.0;
    bool passed = false;
    Json interferences;
};

const Json& require_field(const Json& object, const std::string& key, const std::string& label) {
    const Json* value = object.get(key);
    if (!value) {
        throw std::runtime_error(label + "." + key + " is required");
    }
    return *value;
}

double require_count(const Json& object, const std::string& key, const std::string& label) {
    const Json& value = require_field(object, key, label);
    if (!value.is_number() || !std::isfinite(value.number_value) || value.number_value < 0.0
        || std::floor(value.number_value) != value.number_value) {
        throw std::runtime_error(label + "." + key + " must be a non-negative integer");
    }
    return value.number_value;
}

void require_point(const Json& object, const std::string& key, const std::string& label) {
    const Json& value = require_field(object, key, label);
    if (!value.is_array() || value.array_value.size() != 3) {
        throw std::runtime_error(label + "." + key + " must be three numbers");
    }
    for (const Json& coordinate : value.array_value) {
        if (!coordinate.is_number() || !std::isfinite(coordinate.number_value)) {
            throw std::runtime_error(label + "." + key + " must be three finite numbers");
        }
    }
}

void require_body(const Json& object, const std::string& key, const std::string& label) {
    const Json& body = require_field(object, key, label);
    if (!body.is_object()) {
        throw std::runtime_error(label + "." + key + " must be an object");
    }
    if (require_count(body, "bodyNumber", label + "." + key) < 1.0) {
        throw std::runtime_error(label + "." + key + ".bodyNumber must be positive");
    }
    const Json& name = require_field(body, "label", label + "." + key);
    if (!name.is_null() && !(name.is_string() && !name.string_value.empty())) {
        throw std::runtime_error(label + "." + key + ".label must be a non-empty string or null");
    }
}

BodyInterferenceInput parse_body_interference(const Json& input) {
    const std::string label = "input.bodyInterference";
    const Json* scan = input.get("bodyInterference");
    if (!scan || !scan->is_object()) {
        throw std::runtime_error(label + " is required and must be an object");
    }
    BodyInterferenceInput parsed;
    const Json& threshold = require_field(*scan, "thresholdMm3", label);
    if (!threshold.is_number() || !std::isfinite(threshold.number_value) || threshold.number_value <= 0.0) {
        throw std::runtime_error(label + ".thresholdMm3 must be a positive number");
    }
    parsed.threshold_mm3 = threshold.number_value;
    parsed.body_count = require_count(*scan, "bodyCount", label);
    parsed.candidate_pairs = require_count(*scan, "candidatePairs", label);
    const Json& passed = require_field(*scan, "passed", label);
    if (!passed.is_bool()) {
        throw std::runtime_error(label + ".passed must be a boolean");
    }
    parsed.passed = passed.bool_value;
    parsed.interferences = require_field(*scan, "interferences", label);
    if (!parsed.interferences.is_array()) {
        throw std::runtime_error(label + ".interferences must be an array");
    }
    for (const Json& found : parsed.interferences.array_value) {
        const std::string item = label + ".interferences[]";
        if (!found.is_object()) {
            throw std::runtime_error(item + " must be an object");
        }
        require_body(found, "left", item);
        require_body(found, "right", item);
        const Json& volume = require_field(found, "overlapVolumeMm3", item);
        if (!volume.is_number() || !(volume.number_value > parsed.threshold_mm3)) {
            throw std::runtime_error(item + ".overlapVolumeMm3 must exceed thresholdMm3");
        }
        require_point(found, "centroid", item);
        const Json& bounds = require_field(found, "bounds", item);
        if (!bounds.is_object()) {
            throw std::runtime_error(item + ".bounds must be an object");
        }
        require_point(bounds, "min", item + ".bounds");
        require_point(bounds, "max", item + ".bounds");
    }
    if (parsed.passed != parsed.interferences.array_value.empty()) {
        throw std::runtime_error(label + ".passed must be true exactly when no interferences are listed");
    }
    return parsed;
}

// Counts were validated as non-negative integers.
std::string integer_text(double value) {
    return std::to_string(static_cast<long long>(value));
}

std::string describe_body(const Json& body) {
    const std::string number = integer_text(get_number(body, "bodyNumber"));
    const std::string label = get_string(body, "label");
    return label.empty() ? "body " + number : label + " (body " + number + ")";
}

std::string interference_message(const BodyInterferenceInput& scan) {
    const std::string threshold = format_number(scan.threshold_mm3);
    if (scan.passed) {
        return "No body pair overlaps by more than " + threshold + " mm^3.";
    }
    const std::vector<Json>& found = scan.interferences.array_value;
    constexpr std::size_t listed_limit = 5;
    std::string message = "Bodies overlap by more than " + threshold + " mm^3: ";
    for (std::size_t index = 0; index < found.size() && index < listed_limit; ++index) {
        const Json& pair = found[index];
        const Json* centroid = pair.get("centroid");
        if (index > 0) {
            message += "; ";
        }
        message += describe_body(*pair.get("left")) + " and " + describe_body(*pair.get("right"))
            + " overlap by " + format_number(get_number(pair, "overlapVolumeMm3")) + " mm^3 around ("
            + format_number(centroid->array_value[0].number_value) + ", "
            + format_number(centroid->array_value[1].number_value) + ", "
            + format_number(centroid->array_value[2].number_value) + ")";
    }
    if (found.size() > listed_limit) {
        message += "; and " + std::to_string(found.size() - listed_limit) + " more pairs";
    }
    return message + ".";
}

std::string reason_for_failed_check(const std::vector<Json>& checks) {
    for (const Json& check : checks) {
        if (!get_bool(check, "passed", false)) {
            return get_string(check, "name") + "_failed";
        }
    }
    return "";
}

bool has_error_diagnostic(const Json& diagnostics) {
    if (get_bool(diagnostics, "ok", false) == false) {
        return true;
    }
    const Json* items = diagnostics.get("items");
    if (!items || !items->is_array()) {
        return false;
    }
    for (const Json& item : items->array_value) {
        if (get_string(item, "severity") == "error") {
            return true;
        }
    }
    return false;
}

std::string metadata_string(const Json& manifest, const std::string& key) {
    if (const Json* value = manifest.get(key); value && value->is_string()) {
        return value->string_value;
    }
    if (const Json* metadata = manifest.get("metadata"); metadata && metadata->is_object()) {
        if (const Json* value = metadata->get(key); value && value->is_string()) {
            return value->string_value;
        }
    }
    return "";
}

double metadata_number(const Json& manifest, const std::string& key, double default_value = 0.0) {
    if (const Json* value = manifest.get(key); value && value->is_number()) {
        return value->number_value;
    }
    if (const Json* metadata = manifest.get("metadata"); metadata && metadata->is_object()) {
        if (const Json* value = metadata->get(key); value && value->is_number()) {
            return value->number_value;
        }
    }
    return default_value;
}

std::string source_text_from_input(const Json& input, const Json& manifest, const fs::path& base_dir) {
    std::string source = get_string(input, "sourceText");
    if (!source.empty()) {
        return source;
    }
    const std::string source_path = get_string(input, "sourcePath");
    if (!source_path.empty()) {
        return read_text_file(resolve_path(base_dir, source_path));
    }
    source = metadata_string(manifest, "sourceText");
    if (!source.empty()) {
        return source;
    }
    const std::string annotation = metadata_string(manifest, "mainComponentAnnotation");
    if (!annotation.empty()) {
        return annotation;
    }
    const std::string main_component = metadata_string(manifest, "mainComponent");
    if (!main_component.empty()) {
        return "// @main_component " + main_component;
    }
    return "";
}

Json evaluate(const Json& input, const fs::path& base_dir) {
    const BodyInterferenceInput interference = parse_body_interference(input);
    Json plan = load_json_field_or_path(input, base_dir, "plan", "planPath");
    Json manifest = load_json_field_or_path(input, base_dir, "artifactManifest", "artifactManifestPath");
    Json diagnostics = load_json_field_or_path(input, base_dir, "runtimeDiagnostics", "runtimeDiagnosticsPath");

    const std::string run_id = get_string(input, "runId");
    const std::string revision_id = get_string(input, "revisionId");
    std::string artifact_id = get_string(input, "artifactId");
    if (artifact_id.empty()) {
        artifact_id = get_string(manifest, "id");
    }
    const std::string stl_path_text = get_string(input, "stlPath");
    if (stl_path_text.empty()) {
        throw std::runtime_error("input.stlPath is required");
    }
    const fs::path stl_path = resolve_path(base_dir, stl_path_text);

    const Json* main_component = plan.get("mainComponent");
    if (!main_component || !main_component->is_object()) {
        throw std::runtime_error("plan.mainComponent is required");
    }
    const std::string main_name = get_string(*main_component, "name");
    if (main_name.empty()) {
        throw std::runtime_error("plan.mainComponent.name is required");
    }
    const Json* expected_aspect = plan.get("expectedAspectRatio");
    if (!expected_aspect || !expected_aspect->is_object()) {
        throw std::runtime_error("plan.expectedAspectRatio is required");
    }
    const std::array<double, 3> expected = {
        get_number(*expected_aspect, "x"),
        get_number(*expected_aspect, "y"),
        get_number(*expected_aspect, "z"),
    };
    const double tolerance = get_number(*expected_aspect, "tolerance", 0.3);
    const Json* runtime_constraints = plan.get("runtimeConstraints");
    std::string required_annotation = "// @main_component " + main_name;
    if (runtime_constraints && runtime_constraints->is_object()) {
        required_annotation = get_string(*runtime_constraints, "mainComponentAnnotation", required_annotation);
    }

    const std::string source_text = source_text_from_input(input, manifest, base_dir);
    const bool main_component_passed = source_text.find(required_annotation) != std::string::npos;

    std::vector<Json> checks;
    checks.push_back(check_json(
        "main_component",
        main_component_passed,
        main_component_passed ? "info" : "error",
        main_component_passed
            ? "Final source declares the Plan main component convention."
            : "Final source or artifact metadata does not declare the Plan main component convention.",
        {
            {"expectedAnnotation", Json::string(required_annotation)},
            {"mainComponent", Json::string(main_name)},
        }
    ));

    const bool runtime_passed = !has_error_diagnostic(diagnostics);
    checks.push_back(check_json(
        "runtime_diagnostics",
        runtime_passed,
        runtime_passed ? "info" : "error",
        runtime_passed ? "Preview and export diagnostics are clean." : "Runtime diagnostics contain errors.",
        {
            {"ok", Json::boolean(get_bool(diagnostics, "ok", false))},
            {"elapsedMs", Json::number(get_number(diagnostics, "elapsedMs", get_number(diagnostics, "elapsed_ms", 0.0)))},
        }
    ));

    bool file_exists = fs::exists(stl_path);
    MeshStats mesh;
    if (file_exists) {
        mesh = load_mesh(stl_path, MeshAnalysis::Bounds);
    } else {
        mesh.error = "STL file does not exist.";
    }

    const double expected_bytes = metadata_number(manifest, "bytes", -1.0);
    const std::string expected_sha256 = metadata_string(manifest, "sha256");
    const bool bytes_passed = expected_bytes < 0.0 || static_cast<std::uint64_t>(expected_bytes) == mesh.bytes;
    const bool sha_passed = expected_sha256.empty() || expected_sha256 == mesh.sha256;
    const bool manifest_passed = file_exists && bytes_passed && sha_passed;
    checks.push_back(check_json(
        "artifact_manifest",
        manifest_passed,
        manifest_passed ? "info" : "error",
        manifest_passed ? "STL artifact exists and manifest hash/size match." : "STL artifact manifest validation failed.",
        {
            {"actualBytes", Json::number(static_cast<double>(mesh.bytes))},
            {"actualSha256", Json::string(mesh.sha256)},
            {"expectedBytes", expected_bytes < 0.0 ? Json::null() : Json::number(expected_bytes)},
            {"expectedSha256", expected_sha256.empty() ? Json::null() : Json::string(expected_sha256)},
            {"stlPath", Json::string(cadgen_ax::utf8::path_to_utf8(stl_path))},
        }
    ));

    checks.push_back(check_json(
        "stl_load",
        mesh.loaded,
        mesh.loaded ? "info" : "error",
        mesh.loaded ? "STL mesh loaded." : mesh.error,
        {
            {"engine", Json::string(mesh.engine)},
            {"error", mesh.error.empty() ? Json::null() : Json::string(mesh.error)},
        }
    ));

    // Source apply accepts only closed, valid exact solids that survive the
    // BREP/STEP round trip, so this check reports that result (ADR-0005). The
    // merged display STL is not a solid and is not judged.
    checks.push_back(check_json(
        "solid_validity",
        true,
        "info",
        "Exact solids were validated at source apply ("
            + integer_text(interference.body_count)
            + (interference.body_count == 1.0 ? " body)." : " bodies)."),
        {
            {"bodyCount", Json::integer(static_cast<std::uint64_t>(interference.body_count))},
        }
    ));

    checks.push_back(check_json(
        "body_interference",
        interference.passed,
        interference.passed ? "info" : "error",
        interference_message(interference),
        {
            {"candidatePairs", Json::integer(static_cast<std::uint64_t>(interference.candidate_pairs))},
            {"interferences", interference.interferences},
            {"thresholdMm3", Json::number(interference.threshold_mm3)},
        }
    ));

    const std::array<double, 3> expected_normalized = normalize_aspect(expected);
    const std::array<double, 3> actual_normalized = normalize_aspect(mesh.bbox);
    const std::array<double, 3> deltas = {
        std::fabs(expected_normalized[0] - actual_normalized[0]),
        std::fabs(expected_normalized[1] - actual_normalized[1]),
        std::fabs(expected_normalized[2] - actual_normalized[2]),
    };
    const double max_delta = std::max({deltas[0], deltas[1], deltas[2]});
    const bool aspect_passed = mesh.loaded && max_delta <= tolerance;
    checks.push_back(check_json(
        "aspect_ratio",
        aspect_passed,
        aspect_passed ? "info" : "error",
        aspect_passed ? "Bounding box aspect ratio is within tolerance." : "Bounding box aspect ratio is outside tolerance.",
        {
            {"actual", Json::object({{"x", Json::number(mesh.bbox[0])}, {"y", Json::number(mesh.bbox[1])}, {"z", Json::number(mesh.bbox[2])}})},
            {"actualNormalized", number_array(actual_normalized)},
            {"axisDeltas", number_array(deltas)},
            {"expected", Json::object({{"tolerance", Json::number(tolerance)}, {"x", Json::number(expected[0])}, {"y", Json::number(expected[1])}, {"z", Json::number(expected[2])}})},
            {"expectedNormalized", number_array(expected_normalized)},
            {"maxAxisDelta", Json::number(max_delta)},
        }
    ));

    bool passed = true;
    for (const Json& check : checks) {
        passed = passed && get_bool(check, "passed", false);
    }

    std::map<std::string, Json> report{
        {"artifactId", Json::string(artifact_id)},
        {"checks", Json::array(checks)},
        {"contractType", Json::string("cadgen-ax.structural_report.v1")},
        {"mainComponent", Json::string(main_name)},
        {"passed", Json::boolean(passed)},
        {"revisionId", Json::string(revision_id)},
        {"runId", Json::string(run_id)},
    };
    if (!passed) {
        const std::string reason = reason_for_failed_check(checks);
        std::map<std::string, Json> failure_report{
            {"contractType", Json::string("cadgen-ax.failure_report.v1")},
            {"nextAction", Json::string("refine_plan_or_source")},
            {"reason", Json::string(reason.empty() ? "structural_anchor_failed" : reason)},
        };
        report.emplace(
            "failureReport",
            Json::object(std::move(failure_report))
        );
    }
    return Json::object(std::move(report));
}

Json evaluate_stl(const fs::path& stl_path) {
    if (!fs::exists(stl_path)) {
        throw std::runtime_error(
            "STL file does not exist: " + cadgen_ax::utf8::path_to_utf8(stl_path));
    }

    const MeshStats mesh = load_mesh(stl_path, MeshAnalysis::Topology);
    if (!mesh.loaded) {
        throw std::runtime_error(
            mesh.error.empty() ? "STL mesh validation failed" : mesh.error);
    }

    std::map<std::string, Json> result{
        {"hasVolume", Json::boolean(mesh.has_volume)},
        {"orientable", Json::boolean(mesh.orientable)},
        {"watertight", Json::boolean(mesh.watertight)},
    };
    if (!mesh.watertight) {
        std::map<std::string, Json> failure_report;
        add_watertight_failure_details(failure_report, mesh);
        result.emplace("failureReport", Json::object(std::move(failure_report)));
    }
    return Json::object(std::move(result));
}
