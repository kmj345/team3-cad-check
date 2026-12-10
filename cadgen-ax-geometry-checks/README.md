# CADGen-AX 형상 검사 소스

CADGen-AX `b5117790a189f5e37b5b2dfd8a9885c94089fa42`에서 물체의 형상 성립과 부품 간 공간 침범을 검사하는 코드를 꺼냈다. 표의 각 폴더가 독립 실행 단위다. 컨테이너를 만들 때는 이 디렉터리를 빌드 컨텍스트로 사용하고 해당 폴더의 CMake 타깃 또는 Python 진입점을 지정하면 된다.

| 폴더 | 입력 | 통과 조건 |
|---|---|---|
| [self-intersection](self-intersection/) | STL 1개 | 메시 삼각형의 자기교차가 없음 |
| [watertight](watertight/) | STL 1개 | 닫힌 모서리와 manifold 꼭짓점 조건을 만족하고 자기교차가 없음 |
| [two-manifold](two-manifold/) | STL 1개 | 모든 모서리에 면이 두 개 붙고 각 꼭짓점의 면들이 연결됨 |
| [orientability](orientability/) | STL 1개 | 메시 전체에서 면 방향을 일관되게 정할 수 있음 |
| [positive-volume](positive-volume/) | STL 1개 | 닫혀 있고 방향을 정할 수 있으며 계산한 부피가 유한한 양수임 |
| [exact-solid-validity](exact-solid-validity/) | BREP 또는 STEP 1개 | 모든 바디가 OCCT에서 유효한 닫힌 솔리드이고 바디별 부피가 커널 오차보다 큼 |
| [body-interference](body-interference/) | 조립품 BREP·STEP 1개 또는 바디 파일 2개 | 고정된 위치에서 바디가 허용 기준을 넘겨 겹치지 않음 |

| 폴더 | 역할 |
|---|---|
| [cadquery-to-stl](cadquery-to-stl/) | CadQuery `.py`를 STL 검사에 사용할 binary STL로 변환하는 컨테이너와 CLI |
| `common/` | 검사기와 변환기가 쓰는 공용 코드 및 Python 의존성 |
| `fixtures/` | 정육면체 STL과 변환 예제용 CadQuery 소스 |
| `tests/` | 검사기와 변환기의 통합 실행 테스트 |

메시가 닫혀 있는지 판정하려면 `watertight`를 사용한다. 이 검사는 `two-manifold`와 `self-intersection`의 조건을 포함한다. `positive-volume`도 부피 계산 전에 watertight와 orientability 조건을 검사한다. 합쳐진 STL에서는 맞닿은 부품이나 테셀레이션 때문에 메시 결함이 보고될 수 있다. 정확 형상이 있다면 바디의 성립은 `exact-solid-validity`, 바디 사이 겹침은 `body-interference`로 확인한다. 조립 경로, 하중, 재료, 제조 공정 조건은 이 묶음의 입력 범위 밖이다.

## C++ 검사 실행

CMake 3.20 이상과 C++17 컴파일러가 필요하다. 실행 파일은 STL의 ASCII와 binary 형식을 읽는다.

```sh
cmake -S . -B build
cmake --build build --target self-intersection
./build/bin/self-intersection fixtures/cube.stl
```

타깃 이름은 검사 폴더 이름과 같다. 모든 타깃을 빌드하려면 `cmake --build build`를 실행한다. Visual Studio 등 다중 구성 생성기는 `--config Release`를 사용하고 `build/bin/Release`에서 실행 파일을 찾는다.

## Python 검사 실행

Python 3.12와 `common/python/requirements.txt`가 필요하다. CadQuery 2.6.1과 OCCT 바인딩을 프로젝트와 같은 버전으로 고정했다.

```sh
python3.12 -m venv .venv
.venv/bin/python -m pip install -r common/python/requirements.txt
.venv/bin/python exact-solid-validity/check.py part.step
.venv/bin/python body-interference/check.py all assembly.brep
.venv/bin/python body-interference/check.py pair left.brep right.brep
```

설치에 필요한 wheel은 대상 Linux 아키텍처와 Python 버전에 맞아야 한다. 각 Python 실행 단위에는 검사 폴더와 `common/python/`을 같은 상대 위치에 둔다. C++은 빌드한 타깃 하나를 실행 단위로 사용한다.

## 출력 계약

실행 결과는 stdout의 JSON 객체 한 줄이다. `check`는 검사 이름이고 `details`는 검사별 결과다. 진단 로그는 stderr로 보낸다. `--help`는 사용법을 출력한다.

```json
{"check":"self-intersection","status":"pass","details":{"selfIntersecting":false}}
```

| `status` | 의미 | 종료 코드 |
|---|---|---|
| `pass` | 형상이 검사 조건을 만족함 | 0 |
| `fail` | 판정했고 형상이 검사 조건을 위반함 | 0 |
| `unverified` | 간섭 판정에 필요한 솔리드가 없거나 커널 오차 안이어서 판정할 수 없음 | 0 |
| `error` | 경로·포맷 오류 또는 검사 실행 오류 | 2 |

호출하는 쪽에서는 종료 코드와 `status`를 함께 확인한다. 파일 단위 STL 검사에서 삼각형이 없거나 전처리 후 전부 사라진 입력은 `error`다. OCCT가 파일은 읽었지만 솔리드 성립 조건을 만족하지 않으면 `exact-solid-validity`가 `fail`을 반환한다.

## 원본 코드와 검증

- `common/mesh/`의 검증기, 삼각형 교차 및 경로 처리 코드는 원본 `src-tauri/sidecars/`에서 가져왔다. STL 파싱과 정점 병합·정리 순서는 원본 `structural-anchor/src/mesh_stats.inc.cpp`를 따르며 정점 병합 허용오차는 좌표 단위 기준 `1e-6`이다. 메시의 퇴화 삼각형 제거는 원본과 같이 반복 정점 인덱스를 기준으로 한다. [원본 고지](THIRD_PARTY_NOTICES.txt)
- `body-interference/body_interference.py`와 `common/python/body_relations.py`는 원본 `src-tauri/sidecars/cadquery/`에서 검사 알고리즘을 꺼낸 파일이다. BREP·STEP 입력과 검사별 결과를 연결하는 CLI 코드를 추가했다. 솔리드 전용 형상 제한은 `worker.py`의 정확 형상 내보내기 규칙에서 가져왔다.
- `body-interference all`은 원본 최종화 기준인 **1 mm³ 초과**를 적용한다. `pair`는 원본 조립 관계 도구의 `noInterference` 조건과 **1e-9 mm³** 커널 허용오차를 적용한다. 두 기준의 차이는 0.5 mm³ 겹침 테스트로 확인할 수 있다.

```sh
cmake --build build
.venv/bin/python tests/smoke.py build/bin
```

`tests/smoke.py`가 STL·BREP·STEP의 정상 입력, 검사별 불통과, 읽기 오류를 검증한다. CadQuery 소스를 STL로 바꾼 결과도 검사기에 직접 입력한다. 검사와 변환은 CADGen-AX 앱, Rust 백엔드, SQLite 없이 실행한다.
