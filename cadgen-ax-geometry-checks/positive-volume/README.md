# STL 양의 부피

`positive-volume <input.stl>`은 메시가 닫혀 있고 방향을 정할 수 있으며, 원본 `GetVolume()`으로 계산한 부피가 유한한 양수일 때 `details.hasVolume: true`를 반환한다. 원본처럼 메시 전체의 부호 있는 사면체 부피 합의 절댓값을 사용한다. 서로 떨어진 바디 각각의 부피를 확인하려면 정확 형상 검사를 사용한다.

```sh
cmake --build build --target positive-volume
./build/bin/positive-volume fixtures/cube.stl
```

[공통 빌드 및 JSON 계약](../README.md)
