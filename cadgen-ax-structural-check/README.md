# CADGen-AX 구조 검사(Structural check) 전달 자료

CADGen-AX가 생성한 CAD 모델을 최종화할 때 실행하는 세 검사(Structural·DFM·VLM) 가운데 **구조 검사**의 소스와 설명입니다.

- 원본 저장소: `cadgen-ax` (GitHub `cadgen-ax/cadgen-ax`), `main` 커밋 `b511779` 기준
- 이 폴더의 파일은 원본 저장소와 **같은 상대 경로**로 복사했습니다. 원본에서 같은 경로로 찾으면 됩니다.
- 이 폴더만으로 실행할 수 있는 부분은 C++ sidecar와 Python 간섭 스캔입니다. Rust 코드와 TypeScript 테스트는 원본 저장소의 다른 모듈에 의존하므로 읽기용으로 넣었습니다(5장 참고).

---

## 1. 한눈에 보기

구조 검사는 "생성된 모델이 조립품으로서 형상이 성립하고, 계획(Plan)과 산출물 기록에 맞는가"를 판정합니다. 판정 항목은 7개이고, **모두 통과해야** 구조 검사가 통과합니다.

| 순서 | 검사 이름 | 무엇을 보나 | 실패 조건 |
| --- | --- | --- | --- |
| 1 | `main_component` | 최종 소스가 계획의 주 구성요소 주석을 선언했는가 | 소스에 `runtimeConstraints.mainComponentAnnotation`(없으면 `// @main_component <이름>`)이 없음 |
| 2 | `runtime_diagnostics` | 미리보기·내보내기 실행 진단이 깨끗한가 | `ok=false`이거나 `severity: "error"` 항목이 있음 |
| 3 | `artifact_manifest` | STL 파일이 존재하고 기록된 크기·SHA-256과 같은가 | 파일 없음, 바이트 수 또는 해시 불일치 |
| 4 | `stl_load` | STL을 읽을 수 있는가(binary/ASCII) | 파싱 실패 |
| 5 | `solid_validity` | 솔리드 유효성(정보 표시용) | **항상 통과**. source-apply 단계에서 이미 검증한 바디 수만 옮겨 적음 |
| 6 | `body_interference` | 바디끼리 부피가 겹치는가 | 어떤 바디 쌍이든 겹친 부피가 **1 mm³ 초과** |
| 7 | `aspect_ratio` | 모델의 경계 상자 비율이 계획과 맞는가 | 가장 긴 축으로 정규화한 x·y·z 비율의 축별 차이 최댓값 > `tolerance`(기본 0.3) |

실패하면 보고서에 `failureReport`가 붙고, `reason`은 **처음 실패한 검사 이름 + `_failed`**(예: `body_interference_failed`)입니다. 이 보고서는 다음 모델링 턴에 전달되어 AI가 소스를 고칩니다.

### 왜 이렇게 판정하나 (ADR-0005 요약)

예전에는 모든 바디를 합친 화면용 STL(0.1 mm 편차로 테셀레이션)의 watertight·orientable·자기교차를 판정했습니다. 실사용 세션(바디 110개 유압 파워 유닛)에서 두 번 실패했는데 둘 다 실제 결함이 아니었습니다.

1. 면으로 맞닿은 별도 솔리드가 STL 하나로 합쳐지며 non-manifold로 판정됨 → 에이전트가 통과하려고 모든 접합부에 0.8~0.9 mm 틈을 넣어 계획의 "접촉"이 "틈"으로 바뀜
2. BREP에서는 유효한 loft가 테셀레이션에서만 자기교차함

그래서 다음과 같이 바꿨습니다(2026-11-19 채택).

- **STL 위상은 판정하지 않는다.** STL은 읽기(`stl_load`)와 경계 상자 비율(`aspect_ratio`)에만 씁니다. 출력용 메시 결함은 DFM(슬라이서)이 판단합니다.
- **정확 형상(BREP)에서 바디 간섭을 판정한다.** 면 접촉과 1 mm³ 이하의 겹침은 통과입니다.
- **솔리드 유효성은 다시 계산하지 않는다.** source-apply가 닫힌 솔리드만 허용하고, 솔리드마다 `isValid()`를 확인하고, BREP·STEP 왕복 후 부피·경계가 같은지 이미 확인합니다.
- **보고서 조립은 C++ sidecar 한 곳에서 한다.** Rust는 간섭 스캔 결과를 sidecar 입력 `bodyInterference`로 넘기기만 합니다.
- **간섭 스캔은 건너뛰지 않는다.** 바디 수 상한(1024)을 넘거나 불리언 연산이 하나라도 실패하면 "통과"가 아니라 운영 오류로 끝납니다.

---

## 2. 구성 요소

구조 검사는 언어가 다른 세 계층으로 나뉩니다.

```mermaid
flowchart TD
    F["cadgen-ax-finalize (Rust CLI)<br/>workflow_commands.rs"] -->|"검증 배치 생성<br/>structural_check_input.v1 고정"| C["검증 코디네이터 (Rust)<br/>validation_plane/coordinator.rs"]
    C -->|"Structural·DFM·VLM 병렬 실행"| S["evaluate_structural_for_revision<br/>cli/structural.rs"]
    S --> I["scan_body_interference<br/>session_service/body_interference.rs"]
    I --> R["runtime::body_interference::scan<br/>runtime/body_interference.rs"]
    R -->|"격리된 작업 폴더 + Python -I"| P["body_interference.py<br/>(CadQuery / OCCT)"]
    P -->|"response.json: scan"| R
    S -->|"stdin JSON (bodyInterference 포함)"| X["cadgen-ax-structural-anchor<br/>(C++ sidecar)"]
    X -->|"stdout: structural_report.v1"| S
    S --> C
    C -->|"실패 시 failure_report → 다음 모델링 턴"| M[모델링 에이전트]
```

| 계층 | 역할 | 파일 |
| --- | --- | --- |
| C++ sidecar `cadgen-ax-structural-anchor` | 입력 JSON을 읽어 7개 검사를 수행하고 `cadgen-ax.structural_report.v1`을 출력 | `src-tauri/sidecars/structural-anchor/` |
| Python 간섭 스캔 worker | 정확 형상의 모든 바디 쌍에 대해 겹친 부피를 계산 | `src-tauri/sidecars/cadquery/body_interference.py`, `body_relations.py` |
| Rust 백엔드 | 입력 고정, 간섭 스캔 실행, sidecar 호출, 보고서 검증, 결과 집계와 재수정 루프 | `src-tauri/src/...` (아래 표) |

### 2.1. C++ sidecar (`structural-anchor`)

외부 라이브러리 없이 C++17 표준 라이브러리만 씁니다. 원래 Open3D의 메시 검증을 쓰던 부분을 독립 구현으로 옮겼고(MIT, `THIRD_PARTY_NOTICES.txt`), 지금 보고서 경로는 메시의 경계 상자만 읽습니다.

| 파일 | 내용 |
| --- | --- |
| `src/main.cpp` | CLI 진입점. `--input <json>`, 표준 입력, `--input-stl <stl>`(개발용), `--pretty`. 여러 `.inc.cpp`를 한 번역 단위로 include |
| `src/evaluate.inc.cpp` | **핵심 판정 로직.** `evaluate()`가 7개 검사와 `failureReport`를 만듦. `parse_body_interference()`가 간섭 입력을 엄격히 검증 |
| `src/mesh_stats.inc.cpp` | STL 읽기(binary/ASCII 자동 판별), SHA-256·바이트 수, 경계 상자. 개발용 모드에서는 위상 통계도 계산 |
| `src/json_support.inc.cpp` | 내장 JSON 파서·직렬화(키 정렬로 출력이 결정적), 경로 해석 |
| `src/sha256.inc.cpp` | SHA-256 구현 |
| `src/cli_support.inc.cpp` | `--help`, 파일·stdin 읽기 |
| `src/mesh_validator.{h,cpp}` | 메시 manifold·orientable·watertight·부피 검사(Open3D 0.19 동작 재현). `--input-stl` 모드에서만 사용 |
| `src/mesh_intersection_fixed.{h,cpp}` | 삼각형-삼각형 교차 판정(Möller 알고리즘) |
| `../common/utf8.h` | Windows 포함 UTF-8 경로·인자 처리(한글·공백·이모지 경로 지원) |
| `tests/*.cpp` | 메시 검증기·교차 판정 단위 테스트(CTest) |

**입력 계약**(`fixtures/structural-anchor/cube_input.v1.json` 참고)

| 필드 | 필수 | 설명 |
| --- | --- | --- |
| `runId`, `revisionId`, `artifactId` | | 보고서에 그대로 되돌려 씀. Rust가 일치 여부를 다시 확인 |
| `plan` 또는 `planPath` | 예 | `cad_model_plan.v1`. `mainComponent.name`, `expectedAspectRatio{x,y,z,tolerance}` 필수 |
| `stlPath` | 예 | 판정할 STL. 상대 경로는 `--input` 파일 폴더 기준(stdin이면 현재 폴더) |
| `artifactManifest` 또는 `artifactManifestPath` | | `bytes`, `sha256`(최상위 또는 `metadata` 안). 없으면 해당 비교 생략 |
| `runtimeDiagnostics` 또는 `runtimeDiagnosticsPath` | | `{ok, elapsedMs, items[]}` |
| `sourceText` / `sourcePath` | | 주 구성요소 주석을 찾을 소스. 없으면 manifest의 `metadata.sourceText` → `mainComponentAnnotation` → `mainComponent` 순으로 대체 |
| `bodyInterference` | 예 | Python 간섭 스캔 결과. 형식이 어긋나면 판정하지 않고 오류로 종료 |

`bodyInterference` 검증 규칙: `thresholdMm3 > 0`, `bodyCount`·`candidatePairs`는 0 이상 정수, 각 간섭 항목의 `overlapVolumeMm3 > thresholdMm3`, `centroid`·`bounds.min/max`는 유한한 숫자 3개, `passed`는 간섭 목록이 비었을 때만 `true`. 잘못된 스캔이 "통과"로 보고되는 일을 막기 위한 장치입니다.

**출력과 종료 코드**

| 경우 | 종료 코드 | 출력 |
| --- | --- | --- |
| 판정 완료(통과·실패 모두) | 0 | stdout에 `cadgen-ax.structural_report.v1` JSON |
| 입력 오류·실행 오류 | 2 | stderr에 `{"contractType":"cadgen-ax.structural_anchor_error.v1","error":"..."}` |

"검사 실패"(판정 결과 `passed:false`)와 "실행 실패"(종료 코드 2)는 다릅니다. 실행 실패는 AI 재수정 루프로 가지 않고 운영 오류로 기록됩니다.

### 2.2. Python 간섭 스캔 (`body_interference.py`)

CadQuery 2.6.1 / OCP 7.8.1(OCCT)을 씁니다. `body_relations.py`의 불리언·경계 상자·BREP 로딩 함수를 재사용합니다.

1. 입력 형상을 정합니다. 바디 라벨이 있는 실행이면 바디별 BREP(`bodies/body-0001.brep` …), 없으면 `model.brep`의 솔리드를 순서대로 1번, 2번… 바디로 봅니다. 모든 BREP은 SHA-256을 확인한 뒤 읽습니다.
2. **후보 쌍 선별**: 경계 상자를 x축 기준으로 정렬해 sweep하고, 상자가 실제로 만나는(`IsOut`이 아닌) 쌍만 후보로 둡니다.
3. **정확 겹침 계산**: 후보 쌍마다 OCCT 불리언 공통(`common_solids`)을 구하고 부피를 더합니다.
4. 겹친 부피가 `INTERFERENCE_VOLUME_MM3 = 1.0`을 넘으면 간섭입니다. 바디 번호·라벨, 겹친 부피, 겹친 영역의 무게중심과 경계 상자를 기록합니다.
5. 한 쌍이라도 불리언이 실패하거나 바디가 `MAX_BODIES = 1024`를 넘으면 스캔 전체를 오류로 끝냅니다(일부 쌍을 건너뛰고 통과시키지 않음).

worker는 작업 폴더의 `request.json`을 읽고 `response.json`을 씁니다(`protocolVersion: 1`, `status: success|error`). 오류 메시지는 앱 경계를 넘으므로 정리된 문구만 내보내고, 상세 traceback은 stderr 로그에 남깁니다.

### 2.3. Rust 백엔드

| 파일 | 주요 함수 | 역할 |
| --- | --- | --- |
| `src-tauri/src/cli/workflow_commands.rs` | `finalize` (15행) | 최종 STL을 내보내고 해시를 확인한 뒤, sidecar 경로와 **sidecar 실행 파일의 SHA-256**을 `cadgen-ax.structural_check_input.v1`에 고정하여 검증 배치(Structural·DFM·VLM)를 생성 |
| `src-tauri/src/validation_plane/coordinator.rs` | `execute_batch` (245행) | 세 검사를 `tokio::join!`으로 병렬 실행 |
| 〃 | `run_blocking_check` (833행) | STL 해시와 sidecar 해시가 큐에 넣을 때와 같은지 확인하고 구조 검사를 호출한 뒤 보고서를 검증 |
| 〃 | `build_aggregate` (1099행), `collect_issues` (1159행) | 세 결과를 `finalization_report.v2`로 합치고, 실패한 검사 항목(`passed:false`)을 `issues`로 뽑아 실패 보고서 생성 |
| 〃 | `apply_settled_effects` (516행) | 통과면 에이전트 실행 완료, 실패면 재수정(outer loop) 요청 |
| `src-tauri/src/cli/structural.rs` | `evaluate_structural_for_revision` (16행) | 리비전의 STL 산출물을 찾고 간섭 스캔을 실행한 뒤 sidecar 입력 JSON을 만들어 호출 |
| 〃 | `invoke_structural_sidecar` (117행) | sidecar를 띄워 stdin으로 JSON을 보내고 stdout JSON을 받음. 0이 아닌 종료는 오류 |
| 〃 | `resolve_structural_sidecar` (176행) | sidecar 위치 결정(아래 3.3 참고) |
| 〃 | `validate_structural_report` (211행), `structural_failure_report` (248행) | `contractType`·`runId`·`revisionId` 일치 확인, 실패 보고서 형식 확인 |
| `src-tauri/src/session_service/body_interference.rs` | `scan_body_interference` (19행) | 리비전의 마지막 성공 CadQuery 실행에서 BREP을 찾음(라벨 있으면 바디별, 없으면 `model.brep`). 바디 수 1~1024, BREP 총량 상한 확인 |
| `src-tauri/src/session_service/body_relations.rs` | `relation_receipt`, `relation_exact_brep`, `relation_body_breps` | 실행 기록(receipt)과 저장된 BREP 위치·해시 조회. relation 측정 도구와 공유 |
| `src-tauri/src/runtime/body_interference.rs` | `scan` (118행), `validate_response` (245행) | Python worker 요청 작성, 실행, 응답 계약의 엄격한 검증(`deny_unknown_fields`, requestId·geometrySource·바디 수 일치) |
| `src-tauri/src/runtime/exact_query.rs` | `execute_verified_worker` (238행) | 입력 해시 재확인 → 비공개 작업 폴더에 파일 배치 → 격리 모드 Python 실행 → 시간 제한(간섭 스캔 600초)·응답 크기 제한(16 MiB) |

참고로 구조 검사 입력 중 STL과 sidecar 실행 파일은 배치를 만들 때 해시로 고정되고, 간섭 스캔은 검사를 실행할 때 리비전에 기록된 BREP(해시 확인)으로 수행됩니다.

### 2.4. 테스트와 fixture

| 파일 | 내용 | 이 폴더만으로 실행 |
| --- | --- | --- |
| `src-tauri/sidecars/structural-anchor/tests/*.cpp` | 메시 검증기·삼각형 교차 단위 테스트 | 가능 (CTest) |
| `src-tauri/sidecars/cadquery/test_body_interference.py` | 간섭 임계값, 면 접촉 통과, 겹침 보고 내용, 후보 선별, 64바디 초과 스캔, 상한 초과 오류 (8개) | 가능 (CadQuery 필요) |
| `fixtures/structural-anchor/` | 단위 정육면체 입력·계획·STL·기대 보고서. `cube.stl`은 해시가 고정되어 있으므로 줄바꿈 변환 등으로 바이트가 바뀌면 안 됨 | 가능 |
| `tests/structural-anchor.test.ts` | sidecar 빌드 후 fixture 보고서 일치, stdin 입력, 유니코드 경로, 비-watertight 메시 미판정, 간섭 실패 보고, `bodyInterference` 누락 오류 등 | 원본 저장소 필요(`ui/src` 의존) |
| `tests/structuralFixtureCheckout.test.ts` | fixture 바이트·해시 고정, Git 줄바꿈 변환 회귀 | 원본 저장소 필요 |
| `src-tauri/src/cli/tests/structural_interference.rs` | 면 접촉 통과, 겹침 보고, 라벨 없는 리비전 스캔, 없는 리비전은 오류 | 원본 저장소 필요(Cargo) |

---

## 3. 실행 방법

### 3.1. C++ sidecar 단독 실행 (CMake 3.20+, C++17 컴파일러)

이 폴더 루트에서 실행합니다.

```sh
# 빌드와 단위 테스트
cmake -S src-tauri/sidecars/structural-anchor -B build/structural -DCMAKE_BUILD_TYPE=Release
cmake --build build/structural
(cd build/structural && ctest)            # 2개 테스트

# fixture 입력으로 판정 (passed: true)
build/structural/cadgen-ax-structural-anchor \
  --input fixtures/structural-anchor/cube_input.v1.json --pretty

# stdin 입력도 같은 계약입니다. 이때 상대 경로는 현재 폴더 기준입니다.
build/structural/cadgen-ax-structural-anchor < my_input.json

# 개발용: STL 하나의 메시 위상만 출력 (보고서 판정과 무관)
build/structural/cadgen-ax-structural-anchor \
  --input-stl fixtures/structural-anchor/cube.stl --pretty
# → {"hasVolume": true, "orientable": true, "watertight": true}
```

fixture 보고서의 `artifact_manifest.stlPath`는 실행 위치에 따라 절대 경로로 나옵니다. 원본 테스트는 이 값을 `<fixture>/cube.stl`로 바꾼 뒤 `cube_report.v1.json`과 비교합니다.

### 3.2. Python 간섭 스캔 단독 실행 (Python 3.12, CadQuery 2.6.1)

```sh
uv venv --python 3.12 .venv
uv pip install --python .venv -r src-tauri/sidecars/cadquery/requirements.txt

# 단위 테스트 (8개)
(cd src-tauri/sidecars/cadquery && ../../../.venv/bin/python -m unittest test_body_interference)
```

worker를 앱 없이 직접 돌리고, 그 결과를 sidecar에 넣어 실패 보고서까지 확인하는 예입니다. 상자 3개 중 1·2번은 2 mm 겹치고(200 mm³), 1·3번은 면으로만 맞닿습니다.

```sh
ROOT=$PWD
mkdir -p build/job && cd build/job
cp $ROOT/src-tauri/sidecars/cadquery/body_interference.py $ROOT/src-tauri/sidecars/cadquery/body_relations.py .

$ROOT/.venv/bin/python - <<'EOF'
import cadquery as cq, hashlib, json
a = cq.Workplane().box(10, 10, 10, centered=False).val()
b = cq.Workplane().box(10, 10, 10, centered=False).translate((8, 0, 0)).val()   # a와 200 mm^3 겹침
c = cq.Workplane().box(10, 10, 10, centered=False).translate((0, 10, 0)).val()  # a와 면 접촉
cq.Compound.makeCompound([a, b, c]).exportBrep("model.brep")
sha = hashlib.sha256(open("model.brep", "rb").read()).hexdigest()
json.dump({"protocolVersion": 1, "requestId": "demo-1", "geometrySource": "exactBrep",
           "exactBrep": {"path": "model.brep", "sha256": sha, "bodyCount": 3}, "bodies": []},
          open("request.json", "w"))
EOF

$ROOT/.venv/bin/python body_interference.py request.json   # response.json 생성
# scan: candidatePairs 3, passed false, 간섭 1건(body 1 ↔ body 2, 약 200 mm^3, 중심 (9, 5, 5))

# 스캔 결과를 fixture 입력의 bodyInterference 자리에 넣어 sidecar 실행
python3 - "$ROOT/fixtures/structural-anchor" <<'EOF'
import json, sys
fx = sys.argv[1]
inp = json.load(open(f"{fx}/cube_input.v1.json"))
inp["planPath"], inp["stlPath"] = f"{fx}/cube_plan.v1.json", f"{fx}/cube.stl"
inp["bodyInterference"] = json.load(open("response.json"))["scan"]
json.dump(inp, open("structural_input.json", "w"))
EOF
$ROOT/build/structural/cadgen-ax-structural-anchor --input structural_input.json --pretty
# passed: false, failureReport.reason: "body_interference_failed"
# message: "Bodies overlap by more than 1.0 mm^3: body 1 and body 2 overlap by 200.0 mm^3 around (9.0, 5.0, 5.0)."
```

앱 안에서는 Rust(`exact_query.rs`)가 같은 일을 합니다. 비공개 작업 폴더에 BREP과 두 Python 파일을 배치하고, 격리 모드(`-I`) Python으로 `request.json`을 넘겨 실행합니다.

### 3.3. 앱 안에서의 실행 (원본 저장소)

```sh
npm install
node scripts/setup-cadquery.mjs        # .cadgen-ax/cadquery-venv 생성
npm run build:sidecar                  # debug sidecar 빌드
npm run dev:tauri                      # release sidecar 리소스 준비 + CLI·sidecar debug 빌드 + 개발 서버
```

`scripts/build-structural-sidecar.mjs`(→ `scripts/lib/sidecar-build.mjs`)는 CMake로 빌드한 실행 파일을 `src-tauri/target/<profile>/cadgen-ax-structural-anchor`와 Tauri 번들용 이름(타깃 triple 접미사)으로 복사합니다.

sidecar 위치 결정 순서:

| 빌드 | 순서 |
| --- | --- |
| debug | `--sidecar` 인자 → 환경 변수 `CADGEN_AX_STRUCTURAL_ANCHOR_PATH` → 현재 실행 파일과 같은 폴더 → `PATH` |
| release | `--sidecar` 인자 → 설치본 런타임 디렉터리의 `cadgen-ax-structural-anchor` |

실제 사용 흐름은 다음과 같습니다.

1. 모델링 에이전트가 CadQuery 소스를 적용(source-apply)하면 바디별 솔리드 유효성 검증과 BREP·STEP·STL 산출물이 만들어집니다.
2. 에이전트가 `cadgen-ax-finalize`를 호출하면 검증 배치가 생기고, 코디네이터가 Structural·DFM·VLM을 병렬로 실행합니다.
3. 구조 검사는 간섭 스캔 → sidecar 순으로 실행되고 보고서가 SQLite에 저장됩니다. UI 작업 흐름의 "구조검사" 단계(`ui/src/components/WorkspacePanel.tsx`, `AgentWorkflow.tsx`, 이 폴더에는 없음)에 상태가 표시됩니다.
4. 세 검사가 모두 통과하면 실행이 완료됩니다. 하나라도 실패하면 실패 항목을 모은 `failure_report.v1`(`nextAction: outer_loop_refine_source`)이 다음 모델링 턴에 전달됩니다. 실패한 `body_interference` 검사 객체에 `interferences` 상세가 들어 있으므로 에이전트는 어느 바디가 어디서 얼마나 겹치는지 그대로 받습니다.

원본 저장소의 테스트:

```sh
npm test -- tests/structural-anchor.test.ts tests/structuralFixtureCheckout.test.ts
cargo test --manifest-path src-tauri/Cargo.toml structural_interference
```

---

## 4. 확인한 내용 (2026-11-28, macOS arm64)

| 항목 | 결과 |
| --- | --- |
| CMake 빌드 + CTest | 통과 (2/2) |
| `cube_input.v1.json` 판정 | `passed: true`, 7개 검사 모두 통과 |
| `--input-stl cube.stl` | watertight·orientable·hasVolume 모두 `true` |
| `bodyInterference` 누락 입력 | 종료 코드 2, `structural_anchor_error.v1` |
| `test_body_interference.py` | 통과 (8/8), CadQuery 2.6.1 / Python 3.12.13 |
| 3.2의 worker → sidecar 예제 | 간섭 1건 검출, `body_interference_failed` |

Python 환경은 원본 저장소에서 이미 만든 `.cadgen-ax/cadquery-venv`로 확인했습니다. 3.2의 `uv pip install -r requirements.txt`로 새 환경을 만드는 과정은 따로 확인하지 않았습니다. Rust·TypeScript 테스트는 이번에 다시 실행하지 않았습니다.

---

## 5. 이 폴더에 넣지 않은 것

- **원본의 다른 Rust 모듈**: `protocol`, `storage`, `session_service`의 나머지, `validation_plane/contract.rs`(검사 입력의 공개 계약 검증) 등. 포함한 Rust 파일은 이 모듈들에 의존하므로 이 폴더에서는 컴파일되지 않습니다.
- **원본 문서**: `docs/adr/0005-structural-check-on-exact-bodies.md`, `src-tauri/sidecars/structural-anchor/MESH_VALIDATOR.md`, `PACKAGING.md`. 핵심 내용은 이 README에 옮겼습니다. 플랫폼별 패키징 점검표(macOS 서명·공증, Windows MSVC 런타임, Linux glibc 기준)는 `PACKAGING.md`에 있습니다.
- **CadQuery 실행 worker**(`worker.py`)와 source-apply 단계의 솔리드 유효성 검증 코드. 구조 검사는 그 결과(바디 수)만 받습니다.
- **UI 코드**(`ui/src/components/WorkspacePanel.tsx`, `AgentWorkflow.tsx`).

## 6. 파일 목록

```text
.
├── README.md
├── fixtures/structural-anchor/          # 입력·계획·STL·기대 보고서
├── scripts/
│   ├── build-structural-sidecar.mjs
│   └── lib/sidecar-build.mjs
├── src-tauri/
│   ├── sidecars/
│   │   ├── common/utf8.h
│   │   ├── structural-anchor/           # C++ sidecar (CMakeLists, src, tests, notices)
│   │   └── cadquery/                    # body_interference.py, body_relations.py, 테스트, requirements
│   └── src/
│       ├── cli/structural.rs
│       ├── cli/workflow_commands.rs
│       ├── cli/tests/structural_interference.rs
│       ├── session_service/body_interference.rs
│       ├── session_service/body_relations.rs
│       ├── runtime/body_interference.rs
│       ├── runtime/exact_query.rs
│       └── validation_plane/coordinator.rs
└── tests/
    ├── structural-anchor.test.ts
    └── structuralFixtureCheckout.test.ts
```
