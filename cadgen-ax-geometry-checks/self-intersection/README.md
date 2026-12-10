# STL 자기교차

`self-intersection <input.stl>`은 `details.selfIntersecting`을 반환한다. 교차가 있으면 `fail`이다. CADGen-AX의 `TriangleMeshValidator::IsSelfIntersecting()`과 `mesh_intersection_fixed.cpp`를 사용한다. 원본 알고리즘은 정점 인덱스를 공유하는 삼각형 쌍을 건너뛴다.

```sh
cmake --build build --target self-intersection
./build/bin/self-intersection fixtures/cube.stl
```

[공통 빌드 및 JSON 계약](../README.md)
