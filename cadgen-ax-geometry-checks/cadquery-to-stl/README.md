# CadQuery에서 STL로 변환

CadQuery Python 소스를 실행해 `result`에 들어 있는 Workplane·Shape 또는 `bodies`에 이름을 붙인 형상들을 binary STL 하나로 내보낸다. CADGen-AX `worker.py`에서 쓰는 바디 구성 규칙과 메시 설정을 따른다. 선형 편차는 `0.1 mm`, 각 편차는 `0.3 rad`다. 생성한 STL을 상위 폴더의 STL 검사 5개에 입력할 수 있다.

## 컨테이너 실행

명령은 패키지 루트에서 실행한다. 예제는 `fixtures/cadquery_box.py`를 변환한다. 프로젝트가 고정한 OCCT 버전의 Linux wheel은 x86-64용이므로 `linux/amd64`를 지정한다. Apple Silicon에서는 Docker의 x86-64 에뮬레이션으로 실행한다.

```sh
docker build --platform linux/amd64 -f cadquery-to-stl/Dockerfile -t cadgen-cadquery-to-stl .
mkdir -p output
docker run --platform linux/amd64 --rm --network none --read-only --tmpfs /tmp \
  --user "$(id -u):$(id -g)" \
  --mount "type=bind,src=$PWD/fixtures,dst=/input,readonly" \
  --mount "type=bind,src=$PWD/output,dst=/output" \
  cadgen-cadquery-to-stl /input/cadquery_box.py /output/model.stl
```

STL 검사기를 빌드한 뒤 `./build/bin/watertight output/model.stl`로 생성한 메시를 검사할 수 있다.

변환기는 Python 소스를 실행하므로 예시에서는 입력을 읽기 전용으로 연결하고 쓰기가 필요한 출력만 별도로 연결한다. 출력 경로는 미리 만든 디렉터리에 있어야 하고 기존 파일을 덮어쓰지 않는다. STEP·BREP가 필요한 검사는 CAD 원본에서 해당 형식을 별도로 내보내 사용한다.

## Python으로 실행

```sh
mkdir -p output
.venv/bin/python cadquery-to-stl/convert.py fixtures/cadquery_box.py output/model.stl
```

stdout에는 변환 결과 JSON 한 줄이 나온다. 성공은 `status: pass`와 종료 코드 0을 반환하며 `details`에 출력 경로, 삼각형 수, 바이트 수, 메시 설정이 들어 있다. 입력 또는 변환 오류는 `status: error`와 종료 코드 2를 반환한다. 모델 실행 로그는 stderr에 나온다.
