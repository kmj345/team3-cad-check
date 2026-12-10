# BREP·STEP 바디 간섭

고정된 배치에서 BREP 솔리드의 불리언 공통 부피를 계산한다. 면으로 맞닿고 부피가 겹치지 않으면 통과한다.

- `all <assembly.brep|assembly.step>`은 한 파일에 있는 모든 바디를 검사한다. `body_interference.py::scan`의 원본 기준인 **1 mm³ 초과**를 적용한다. 실패 결과에는 바디 번호, 겹침 부피, 겹친 영역의 중심과 경계 상자가 나온다. 한 파일당 최대 1,024바디다.
- `pair <left.brep|left.step> <right.brep|right.step>`는 파일마다 하나씩 들어 있는 솔리드를 비교한다. `body_relations.py::evaluate_pair`의 `noInterference` 조건을 사용해 겹침 부피가 **1e-9 mm³ 초과**면 실패한다. 겹침이 양수지만 허용오차 이내면 `unverified`다.

```sh
.venv/bin/python body-interference/check.py all assembly.brep
.venv/bin/python body-interference/check.py pair left.brep right.brep
```

[공통 Python 환경 및 JSON 계약](../README.md)
