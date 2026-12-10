# 두 부품의 조립 간섭 검사

한 변이 10 mm인 정육면체 두 개에 같은 설계 계획과 검사기를 적용했다. 두 CAD 소스에서 다른 줄은 `MOVING_X_MM`의 값이다. 고정 부품은 X축의 0~10 mm 구간을 차지한다.

| 샘플 | 이동 부품의 X 범위 | 실제 판정 | 파일 |
| --- | --- | --- | --- |
| 면 접촉 | 10~20 mm | 간섭 0건, 7개 항목 통과 | [CAD 코드](pass-contact/model.py) · [STEP](pass-contact/result/assembly.step) · [보고서](pass-contact/result/structural_report.json) |
| 2 mm 겹침 | 8~18 mm | 간섭 1건, 부품 간섭 항목만 실패 | [CAD 코드](fail-overlap/model.py) · [STEP](fail-overlap/result/assembly.step) · [보고서](fail-overlap/result/structural_report.json) |

실패 샘플에서 `fixed_block`과 `moving_block`이 공유하는 공간은 2 × 10 × 10 mm다. 검사기가 계산한 부피는 **200.0 mm³**(소수점 첫째 자리 반올림), 중심은 **(9, 5, 5) mm**다. 기본 판정 기준은 겹침 부피 **1 mm³ 초과**다.

[발표용 비교 이미지](inspection-comparison.png)는 검사에 사용한 BREP 형상을 같은 축척으로 그린 것이다. 빨간색은 두 형상의 교집합이고 수치는 C++ 보고서에서 읽었다.

## 검사 근거

각 샘플의 `result/`에는 CAD에서 내보낸 조립품 STEP·STL과 부품별 BREP가 있다. 전달받은 `body_interference.py`가 `request.json`에 기록된 두 BREP의 해시를 확인하고 `response.json`에 간섭 결과를 썼다. C++ 판정기는 이 결과와 같은 모델의 STL·소스·설계 계획을 담은 `structural_input.json`을 읽어 `structural_report.json`을 출력했다.

## 이 PC에서 다시 실행하기

프로젝트 루트에서 PowerShell로 실행한다. 필요한 CadQuery 2.6.1 환경과 C++ 실행 파일은 이 PC에 준비되어 있다. 매번 새 결과 폴더가 생기며 경로가 콘솔에 표시된다.

```powershell
$runtime = Join-Path $env:LOCALAPPDATA 'IoT_TermProject/cad-samples'
$python = Join-Path $runtime 'py312/Scripts/python.exe'
$anchor = Join-Path $runtime 'anchor-build/Release/cadgen-ax-structural-anchor.exe'
& $python cad-samples/run_sample.py pass-contact --anchor $anchor
& $python cad-samples/run_sample.py fail-overlap --anchor $anchor
```

`run_sample.py`는 통과 시 `0`, 설계 불합격 시 `1`, 검사 실행 오류 시 `2`를 반환한다. 다른 PC나 검사 컨테이너에서는 [원본 설치·빌드 안내](../cadgen-ax-structural-check/README.md)에 따라 준비한 Python과 C++ 실행 파일 경로를 사용한다.
