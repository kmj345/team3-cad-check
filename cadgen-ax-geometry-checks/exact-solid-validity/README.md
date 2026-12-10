# BREP·STEP 솔리드 유효성

`check.py <part.brep|part.step>`은 입력이 닫힌 솔리드만 포함하는지와 전체 형상·바디의 OCCT 유효성을 검사한다. 각 바디의 셸 폐쇄 여부와 부피 `> 1e-9 mm³`도 확인한다. 솔리드와 독립 면·와이어가 섞인 compound도 거부한다. `details`에는 바디 수, 솔리드만 포함하는지 여부, 전체 형상의 OCCT 판정과 유효하지 않은 바디 번호가 나온다.

원본 `worker.py::export_result`의 형상 제한과 `body_relations.py::_single_solid`를 사용한다. 이 CLI는 입력 파일 하나의 형상을 판정한다. 저장 전 형상과 BREP·STEP 재로드 결과를 비교하는 원본 왕복 검증은 소스 등록 때 수행된다.

```sh
.venv/bin/python exact-solid-validity/check.py part.step
```

[공통 Python 환경 및 JSON 계약](../README.md)
