# STL 면 방향 일관성

`orientability <input.stl>`은 삼각형 면의 방향을 일관되게 정할 수 있으면 `pass`와 `details.orientable: true`를 반환한다. 원본 `IsOrientable()`을 사용한다. 입력 STL에 저장된 법선이나 면 순서를 수정하지 않는다.

```sh
cmake --build build --target orientability
./build/bin/orientability fixtures/cube.stl
```

[공통 빌드 및 JSON 계약](../README.md)
