#pragma once

#include <cstdint>
#include <filesystem>
#include <stdexcept>
#include <string>
#include <vector>

namespace cadgen_ax::utf8 {

inline std::filesystem::path path_from_utf8(const std::string& value) {
    return std::filesystem::u8path(value);
}

inline std::string path_to_utf8(const std::filesystem::path& value) {
    return value.u8string();
}

inline std::vector<std::string> argv_to_utf8(int argc, char** argv) {
    std::vector<std::string> result;
    result.reserve(static_cast<std::size_t>(argc));
    for (int index = 0; index < argc; ++index) {
        result.emplace_back(argv[index]);
    }
    return result;
}

#ifdef _WIN32
inline std::vector<std::string> argv_to_utf8(int argc, wchar_t** argv) {
    std::vector<std::string> result;
    result.reserve(static_cast<std::size_t>(argc));
    for (int index = 0; index < argc; ++index) {
        result.push_back(path_to_utf8(std::filesystem::path(argv[index])));
    }
    return result;
}
#endif

inline std::uint16_t parse_json_hex_quad(const std::string& input, std::size_t& position) {
    if (position + 4 > input.size()) {
        throw std::runtime_error("short JSON unicode escape");
    }
    std::uint16_t value = 0;
    for (int offset = 0; offset < 4; ++offset) {
        const char digit = input[position++];
        value = static_cast<std::uint16_t>(value << 4);
        if (digit >= '0' && digit <= '9') {
            value = static_cast<std::uint16_t>(value + digit - '0');
        } else if (digit >= 'a' && digit <= 'f') {
            value = static_cast<std::uint16_t>(value + digit - 'a' + 10);
        } else if (digit >= 'A' && digit <= 'F') {
            value = static_cast<std::uint16_t>(value + digit - 'A' + 10);
        } else {
            throw std::runtime_error("invalid JSON unicode escape");
        }
    }
    return value;
}

inline void append_utf8_code_point(std::string& output, std::uint32_t code_point) {
    if (code_point <= 0x7f) {
        output.push_back(static_cast<char>(code_point));
    } else if (code_point <= 0x7ff) {
        output.push_back(static_cast<char>(0xc0 | (code_point >> 6)));
        output.push_back(static_cast<char>(0x80 | (code_point & 0x3f)));
    } else if (code_point <= 0xffff) {
        output.push_back(static_cast<char>(0xe0 | (code_point >> 12)));
        output.push_back(static_cast<char>(0x80 | ((code_point >> 6) & 0x3f)));
        output.push_back(static_cast<char>(0x80 | (code_point & 0x3f)));
    } else if (code_point <= 0x10ffff) {
        output.push_back(static_cast<char>(0xf0 | (code_point >> 18)));
        output.push_back(static_cast<char>(0x80 | ((code_point >> 12) & 0x3f)));
        output.push_back(static_cast<char>(0x80 | ((code_point >> 6) & 0x3f)));
        output.push_back(static_cast<char>(0x80 | (code_point & 0x3f)));
    } else {
        throw std::runtime_error("JSON unicode code point is out of range");
    }
}

inline void decode_json_unicode_escape(
    const std::string& input,
    std::size_t& position,
    std::string& output
) {
    const std::uint16_t first = parse_json_hex_quad(input, position);
    std::uint32_t code_point = first;
    if (first >= 0xd800 && first <= 0xdbff) {
        if (position + 2 > input.size() || input[position] != '\\' || input[position + 1] != 'u') {
            throw std::runtime_error("JSON unicode high surrogate is not followed by a low surrogate");
        }
        position += 2;
        const std::uint16_t second = parse_json_hex_quad(input, position);
        if (second < 0xdc00 || second > 0xdfff) {
            throw std::runtime_error("JSON unicode high surrogate is not followed by a low surrogate");
        }
        code_point = 0x10000u
            + ((static_cast<std::uint32_t>(first) - 0xd800u) << 10)
            + (static_cast<std::uint32_t>(second) - 0xdc00u);
    } else if (first >= 0xdc00 && first <= 0xdfff) {
        throw std::runtime_error("JSON unicode low surrogate has no preceding high surrogate");
    }
    append_utf8_code_point(output, code_point);
}

}  // namespace cadgen_ax::utf8
