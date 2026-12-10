# Build for linux/amd64, which has wheels for the pinned OCCT version.
FROM python:3.12-slim-bookworm

ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1

RUN apt-get update \
    && apt-get install -y --no-install-recommends libgl1 libglib2.0-0 libxext6 libxrender1 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY common/python/requirements.txt /tmp/cadquery-requirements.txt
RUN python -m pip install --only-binary=:all: --no-cache-dir -r /tmp/cadquery-requirements.txt \
    && python -c "import cadquery"

COPY common/python/check_cli.py common/python/
COPY cadquery-to-stl/convert.py cadquery-to-stl/compose_result.py cadquery-to-stl/

USER 10001:10001
ENTRYPOINT ["python", "/app/cadquery-to-stl/convert.py"]
