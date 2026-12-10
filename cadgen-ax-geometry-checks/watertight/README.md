# STL 폐쇄 메시 검사

`watertight <input.stl>`은 모든 모서리가 닫혀 있고 각 꼭짓점 주변의 면이 manifold이며 삼각형 자기교차가 없을 때 `pass`다. 세 개의 판정 근거와 `details.watertight`을 반환한다. CADGen-AX `mesh_stats.inc.cpp`의 위상 판정과 같은 조건이다.

```sh
cmake --build build --target watertight
./build/bin/watertight fixtures/cube.stl
```

[공통 빌드 및 JSON 계약](../README.md)
