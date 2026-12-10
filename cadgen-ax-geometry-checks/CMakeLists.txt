cmake_minimum_required(VERSION 3.20)
project(cadgen_ax_geometry_checks LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")

add_library(mesh_support STATIC
    common/mesh/stl_mesh.cpp
    common/mesh/mesh_validator.cpp
    common/mesh/mesh_intersection_fixed.cpp
)
target_include_directories(mesh_support PUBLIC common/mesh)

foreach(check IN ITEMS self-intersection watertight two-manifold orientability positive-volume)
    add_executable(${check} common/mesh/main.cpp ${check}/check.cpp)
    target_link_libraries(${check} PRIVATE mesh_support)
    if(MINGW)
        target_link_options(${check} PRIVATE -municode)
    endif()
endforeach()
