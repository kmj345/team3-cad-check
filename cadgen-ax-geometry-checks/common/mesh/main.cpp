#include "mesh_check.h"
#include "utf8.h"

#include <exception>
#include <iomanip>
#include <iostream>
#include <sstream>
#include <stdexcept>
#include <vector>

namespace {

#include "json_escape.inc"

int run(const std::vector<std::string>& args) {
    if (args.size() == 2 && args[1] == "--help") {
        std::cout << "Usage: " << check_name << " <input.stl>\n";
        return 0;
    }
    try {
        if (args.size() != 2) {
            throw std::invalid_argument("Provide one STL path.");
        }
        const auto mesh = load_stl(cadgen_ax::utf8::path_from_utf8(args[1]));
        const MeshResult result = evaluate(mesh);
        std::cout << "{\"check\":\"" << check_name << "\",\"status\":\""
                  << (result.passed ? "pass" : "fail") << "\",\"details\":{";
        const char* separator = "";
        for (const auto& [name, value] : result.details) {
            std::cout << separator << '"' << name << "\":" << (value ? "true" : "false");
            separator = ",";
        }
        std::cout << "}}\n";
        return 0;
    } catch (const std::exception& error) {
        std::cout << "{\"check\":\"" << check_name
                  << "\",\"status\":\"error\",\"details\":{\"message\":\""
                  << escape_json_string(error.what()) << "\"}}\n";
        return 2;
    }
}

}  // namespace

#ifdef _WIN32
int wmain(int argc, wchar_t** argv) {
#else
int main(int argc, char** argv) {
#endif
    return run(cadgen_ax::utf8::argv_to_utf8(argc, argv));
}
