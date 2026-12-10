# 닫힌 STL 2-manifold

`two-manifold <input.stl>`은 `details.edgeManifoldClosed`와 `details.vertexManifold`를 반환한다. 닫힌 물체 표면을 기준으로 하므로 모든 모서리에 삼각형이 두 개씩 붙어야 한다. 각 꼭짓점 주변의 면 집합도 서로 연결되어야 한다. 원본 `IsEdgeManifold(false)`와 `IsVertexManifold()`를 사용한다.

```sh
cmake --build build --target two-manifold
./build/bin/two-manifold fixtures/cube.stl
```

[공통 빌드 및 JSON 계약](../README.md)
