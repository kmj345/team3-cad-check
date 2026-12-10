FROM python:3.12-slim-bookworm AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake g++ make \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY cadgen-ax-structural-check/src-tauri/sidecars/common/ common/
COPY cadgen-ax-structural-check/src-tauri/sidecars/structural-anchor/ structural-anchor/
RUN cmake -S structural-anchor -B /build -DCMAKE_BUILD_TYPE=Release \
    && cmake --build /build --parallel 2 \
    && ctest --test-dir /build --output-on-failure
COPY cadgen-ax-geometry-checks/ geometry/
RUN cmake -S geometry -B /geometry-build -DCMAKE_BUILD_TYPE=Release \
    && cmake --build /geometry-build --parallel 2

FROM python:3.12-slim-bookworm
ENV HOME=/tmp PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libgl1 libglu1-mesa libglib2.0-0 libgomp1 libxrender1 libsm6 libxt6 \
    && rm -rf /var/lib/apt/lists/*
COPY cadgen-ax-structural-check/src-tauri/sidecars/cadquery/requirements.txt /opt/cad-check/requirements.txt
COPY cadgen-ax-geometry-checks/common/python/requirements.txt /tmp/geometry-requirements.txt
RUN python -m pip install --no-cache-dir -r /opt/cad-check/requirements.txt -r /tmp/geometry-requirements.txt \
    && python -c "import cadquery"
COPY --from=build /build/cadgen-ax-structural-anchor /usr/local/bin/
COPY --from=build /src/structural-anchor/THIRD_PARTY_NOTICES.txt /opt/cad-check/
COPY cadgen-ax-structural-check/src-tauri/sidecars/cadquery/body_*.py /opt/cad-check/cadgen-ax-structural-check/src-tauri/sidecars/cadquery/
COPY cad-samples/ /opt/cad-check/cad-samples/
COPY --from=build /geometry-build/bin/ /opt/cad-check/geometry-bin/
WORKDIR /opt/cad-check/cadgen-ax-geometry-checks
COPY cadgen-ax-geometry-checks/common/python/ common/python/
COPY cadgen-ax-geometry-checks/exact-solid-validity/ exact-solid-validity/
COPY cadgen-ax-geometry-checks/body-interference/ body-interference/
COPY cadgen-ax-geometry-checks/cadquery-to-stl/ cadquery-to-stl/
COPY cadgen-ax-geometry-checks/fixtures/ fixtures/
COPY cadgen-ax-geometry-checks/tests/smoke.py tests/smoke.py
COPY cadgen-ax-geometry-checks/THIRD_PARTY_NOTICES.txt ./
COPY ci/ /opt/cad-check/ci/
RUN chmod 755 /opt/cad-check/cad-samples/run_sample.py \
              /opt/cad-check/ci/cad_geometry.py /opt/cad-check/ci/verify_suite.py \
    && ln -s /opt/cad-check/cad-samples/run_sample.py /usr/local/bin/cad-check \
    && ln -s /opt/cad-check/ci/cad_geometry.py /usr/local/bin/cad-geometry \
    && ln -s /opt/cad-check/ci/verify_suite.py /usr/local/bin/cad-verify
# Install API dependencies
COPY api/requirements.txt /opt/cad-check/api/requirements.txt
RUN python -m pip install --no-cache-dir -r /opt/cad-check/api/requirements.txt \
    && python -m pip check

# Copy API application
COPY api/ /opt/cad-check/api/

WORKDIR /work
USER 10001:0

EXPOSE 8080

CMD ["python", "-m", "uvicorn", "api.main:app", "--app-dir", "/opt/cad-check", "--host", "0.0.0.0", "--port", "8080"]
