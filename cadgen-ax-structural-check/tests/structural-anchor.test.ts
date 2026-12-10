// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import { Vector3 } from "three";
import { fileURLToPath } from "node:url";
import { parseStlToMesh } from "../ui/src/runtime/stl";
import { createStlPreviewGeometry } from "../ui/src/stlPreviewGeometry";
import { assertSameNativeFile } from "./helpers/nativePathAssertions";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const sidecarRoot = join(repoRoot, "src-tauri", "sidecars", "structural-anchor");
const fixtureRoot = join(repoRoot, "fixtures", "structural-anchor");
const nativeTestRoot = mkdtempSync(join(tmpdir(), "cadgen-ax-native-test-"));
test.after(() => rmSync(nativeTestRoot, { recursive: true, force: true }));
const buildRoot = join(nativeTestRoot, "structural");
const executableName = process.platform === "win32"
  ? "cadgen-ax-structural-anchor.exe"
  : "cadgen-ax-structural-anchor";
const executablePath = join(buildRoot, executableName);

test("structural anchor sidecar emits deterministic report for fixture STL", () => {
  const executable = buildSidecar();
  const output = execFileSync(executable, [
    "--input",
    join(fixtureRoot, "cube_input.v1.json")
  ], {
    cwd: repoRoot,
    encoding: "utf8"
  });

  const actual = normalizeReport(JSON.parse(output));
  const expected = JSON.parse(readFileSync(join(fixtureRoot, "cube_report.v1.json"), "utf8"));
  assert.deepEqual(actual, expected);
});

test("structural anchor sidecar accepts stdin input contract", () => {
  const executable = buildSidecar();
  const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
  input.planPath = join(fixtureRoot, "cube_plan.v1.json");
  input.stlPath = join(fixtureRoot, "cube.stl");

  const result = spawnSync(executable, [], {
    cwd: repoRoot,
    encoding: "utf8",
    input: JSON.stringify(input)
  });

  assert.equal(result.status, 0, result.stderr);
  const report = normalizeReport(JSON.parse(result.stdout));
  assert.equal(report.contractType, "cadgen-ax.structural_report.v1");
  assert.equal(report.passed, true);
  assert.deepEqual(
    report.checks.map((check: { name: string }) => check.name),
    [
      "main_component",
      "runtime_diagnostics",
      "artifact_manifest",
      "stl_load",
      "solid_validity",
      "body_interference",
      "aspect_ratio"
    ]
  );
});

test("structural anchor accepts a direct STL development input", () => {
  const executable = buildSidecar();
  const output = execFileSync(executable, [
    "--input-stl",
    join(fixtureRoot, "cube.stl"),
    "--pretty"
  ], {
    cwd: repoRoot,
    encoding: "utf8"
  });

  assert.deepEqual(JSON.parse(output), {
    hasVolume: true,
    orientable: true,
    watertight: true
  });
});

// A supplementary character ensures legacy Windows code pages cannot mask loss.
// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract,regression
test("Unicode structural CLI paths preserve Korean, spaces and supplementary characters", t => {
  const directory = mkdtempSync(join(tmpdir(), "CADGEN 배포 검증 🧩 "));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const stlPath = join(directory, "모델 🧩.stl");
  writeFileSync(stlPath, readFileSync(join(fixtureRoot, "cube.stl")));
  const executable = buildSidecar();
  for (const path of [stlPath, "모델 🧩.stl"]) {
    const result = spawnSync(executable, ["--input-stl", path], { cwd: directory, encoding: "utf8" });
    assert.equal(result.status, 0, result.stderr || String(result.error));
    assert.deepEqual(JSON.parse(result.stdout), { hasVolume: true, orientable: true, watertight: true });
  }
  const missing = join(directory, "없는 모델 🧩.stl");
  const failure = spawnSync(executable, ["--input-stl", missing], { encoding: "utf8" });
  assert.equal(failure.status, 2);
  assert.equal(JSON.parse(failure.stderr).error, `STL file does not exist: ${missing}`);
});

function escapeUnicodeJson(text: string) {
  return text.replace(/[\u0080-\uFFFF]/g, char => `\\u${char.charCodeAt(0).toString(16).padStart(4, "0")}`);
}

// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract,regression
test("Unicode structural JSON paths round-trip through CLI files and stdin", t => {
  const directory = mkdtempSync(join(tmpdir(), "CADGEN 구조 검증 🧩 "));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const stlPath = join(directory, "모델 🧩.stl");
  writeFileSync(stlPath, readFileSync(join(fixtureRoot, "cube.stl")));
  const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
  input.planPath = "계획 🧩.json";
  input.stlPath = "모델 🧩.stl";
  writeFileSync(join(directory, input.planPath), readFileSync(join(fixtureRoot, "cube_plan.v1.json")));
  const executable = buildSidecar();
  for (const serialize of [JSON.stringify, (value: unknown) => escapeUnicodeJson(JSON.stringify(value))]) {
    const text = serialize(input);
    const inputPath = join(directory, "입력 🧩.json");
    writeFileSync(inputPath, text);
    for (const args of [["--input", inputPath], []]) {
      const result = spawnSync(executable, args, { cwd: directory, encoding: "utf8", input: text });
      assert.equal(result.status, 0, result.stderr || String(result.error));
      const report = JSON.parse(result.stdout);
      assert.equal(report.passed, true, JSON.stringify(report));
      assertSameNativeFile(
        report.checks.find((check: { name: string }) => check.name === "artifact_manifest").stlPath,
        stlPath
      );
    }
  }
});

// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract,regression
test("Unicode malformed JSON escapes fail before native file access", () => {
  const executable = buildSidecar();
  for (const escape of ["\\uZZZZ", "\\uD800", "\\uDC00", "\\uD800\\u0041"]) {
    const result = spawnSync(executable, [], { encoding: "utf8", input: `{"stlPath":"${escape}"}` });
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, /unicode|surrogate|escape/i, "invalid Unicode must fail at JSON decoding");
    assert.doesNotMatch(result.stderr, /does not exist|failed to read file/);
  }
});

test("CadQuery main component convention preserves structural acceptance gates", () => {
  const executable = buildSidecar();
  const directory = mkdtempSync(join(tmpdir(), "cadquery-structural-"));
  const plan = JSON.parse(readFileSync(join(fixtureRoot, "cube_plan.v1.json"), "utf8"));
  plan.sourceLanguage = "cadquery";
  plan.runtimeConstraints.runtime = "cadquery-local";
  plan.runtimeConstraints.mainComponentAnnotation = "# @main_component unit_cube";
  const planPath = join(directory, "plan.json");
  writeFileSync(planPath, JSON.stringify(plan));
  const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
  input.planPath = planPath;
  input.stlPath = join(fixtureRoot, "cube.stl");
  for (const [sourceText, passed] of [
    ["# @main_component unit_cube\nimport cadquery as cq\nresult = cq.Workplane().box(1,1,1)", true],
    ["# @main_component wrong_body\nimport cadquery as cq\nresult = cq.Workplane().box(1,1,1)", false]
  ] as const) {
    const result = spawnSync(executable, [], { cwd: repoRoot, encoding: "utf8", input: JSON.stringify({ ...input, sourceText }) });
    assert.equal(result.status, 0, result.stderr);
    const report = JSON.parse(result.stdout);
    assert.equal(report.passed, passed);
    assert.equal(report.checks.find((check: { name: string }) => check.name === "main_component").passed, passed);
    assert.equal(report.checks.find((check: { name: string }) => check.name === "body_interference").passed, true);
  }
});

// ADR-0005 (#145): the merged display STL's topology no longer gates the
// Structural check; exact body interference does.
// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract,regression
test("structural anchor does not reject a non-watertight display mesh", () => {
  const executable = buildSidecar();
  const outputDir = mkdtempSync(join(tmpdir(), "cadgen-ax-open-mesh-"));
  const stlPath = join(outputDir, "open-cube.stl");
  const cube = readFileSync(join(fixtureRoot, "cube.stl"), "utf8");
  const stl = cube.replace(/  facet normal[\s\S]*?  endfacet\n/, "");
  writeFileSync(stlPath, stl);

  const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
  input.planPath = join(fixtureRoot, "cube_plan.v1.json");
  input.stlPath = stlPath;
  input.artifactManifest.bytes = Buffer.byteLength(stl);
  input.artifactManifest.sha256 = createHash("sha256").update(stl).digest("hex");

  const result = spawnSync(executable, [], {
    cwd: repoRoot,
    encoding: "utf8",
    input: JSON.stringify(input)
  });

  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.equal(report.passed, true, JSON.stringify(report));
  assert.equal(report.checks.find((check: { name: string }) => check.name === "topology"), undefined);
  assert.equal(report.failureReport, undefined);

  // The development mode still prints mesh statistics.
  const directResult = spawnSync(executable, ["--input-stl", stlPath], {
    cwd: repoRoot,
    encoding: "utf8"
  });
  assert.equal(directResult.status, 0, directResult.stderr);
  assert.deepEqual(JSON.parse(directResult.stdout), {
    failureReport: {
      edgeManifoldClosed: false,
      selfIntersecting: false,
      vertexManifold: true
    },
    hasVolume: false,
    orientable: true,
    watertight: false
  });
});

// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract,regression
test("structural anchor rejects body interference with its location", () => {
  const executable = buildSidecar();
  const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
  input.planPath = join(fixtureRoot, "cube_plan.v1.json");
  input.stlPath = join(fixtureRoot, "cube.stl");
  const found = {
    left: { bodyNumber: 1, label: "base.deck" },
    right: { bodyNumber: 2, label: "pump.motor" },
    overlapVolumeMm3: 200.123456789,
    centroid: [9.123456789, 5, 5],
    bounds: { min: [8, 0, 0], max: [10, 10, 10] }
  };
  input.bodyInterference = {
    thresholdMm3: 1.0, bodyCount: 2, candidatePairs: 1, passed: false, interferences: [found]
  };

  const result = spawnSync(executable, [], { cwd: repoRoot, encoding: "utf8", input: JSON.stringify(input) });

  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.equal(report.passed, false);
  const solids = report.checks.find((check: { name: string }) => check.name === "solid_validity");
  assert.equal(solids.passed, true);
  assert.equal(solids.bodyCount, 2);
  const check = report.checks.find((check: { name: string }) => check.name === "body_interference");
  assert.equal(check.passed, false);
  assert.equal(check.severity, "error");
  assert.equal(check.thresholdMm3, 1.0);
  assert.deepEqual(check.interferences, [found]);
  assert.match(check.message, /base\.deck/);
  assert.equal(report.failureReport.reason, "body_interference_failed");

  // Body numbers and counts stay integers and scan values are not rounded:
  // the interference list is copied as received (session c1b87436 review).
  const compact = result.stdout.replace(/\s+/g, "");
  assert.match(compact, /"bodyNumber":1[,}]/);
  assert.match(compact, /"bodyNumber":2[,}]/);
  assert.doesNotMatch(compact, /"bodyNumber":\d+\.\d/);
  assert.match(compact, /"bodyCount":2[,}]/);
  assert.match(compact, /"candidatePairs":1[,}]/);
  assert.match(compact, /200\.123456789/);
  assert.match(compact, /9\.123456789/);
});

// test-meta: level=unit; requires=filesystem,subprocess,cmake,cxx-toolchain; purpose=contract
test("structural anchor requires the body interference input", () => {
  const executable = buildSidecar();
  const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
  input.planPath = join(fixtureRoot, "cube_plan.v1.json");
  input.stlPath = join(fixtureRoot, "cube.stl");
  delete input.bodyInterference;
  const result = spawnSync(executable, [], { cwd: repoRoot, encoding: "utf8", input: JSON.stringify(input) });
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /bodyInterference/);
});

function buildSidecar() {
  mkdirSync(buildRoot, { recursive: true });
  execFileSync("cmake", [
    "-S",
    sidecarRoot,
    "-B",
    buildRoot,
    "-DCMAKE_BUILD_TYPE=Release",
    `-DCMAKE_RUNTIME_OUTPUT_DIRECTORY=${buildRoot}`,
    `-DCMAKE_RUNTIME_OUTPUT_DIRECTORY_RELEASE=${buildRoot}`,
    ...(process.platform === "win32" ? ["-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded"] : [])
  ], {
    cwd: repoRoot,
    stdio: "pipe"
  });
  execFileSync("cmake", ["--build", buildRoot, "--config", "Release"], {
    cwd: repoRoot,
    stdio: "pipe"
  });
  return executablePath;
}

function normalizeReport(report: any) {
  const manifestCheck = report.checks.find((check: { name: string }) => check.name === "artifact_manifest");
  if (manifestCheck) {
    manifestCheck.stlPath = "<fixture>/cube.stl";
  }
  return report;
}

// test-meta: level=integration; requires=filesystem,subprocess,cmake,cxx-toolchain,cadquery; purpose=contract
test("Phase 5 surface solids traverse the real worker, Three.js geometry and native validation", () => {
  const structural = buildSidecar();
  const python = process.env.CADGEN_CADQUERY_PYTHON ?? join(repoRoot, ".cadgen-ax", "cadquery-venv",
    process.platform === "win32" ? "Scripts/python.exe" : "bin/python");
  for (const name of ["bspline_sweep", "surface_thickening"]) {
    const directory = mkdtempSync(join(tmpdir(), `cadquery-${name}-`));
    try {
      writeFileSync(join(directory, "source.py"), readFileSync(join(repoRoot, "sample", "cadquery", `${name}.py`)));
      writeFileSync(join(directory, "request.json"), JSON.stringify({
        protocol_version: 1, request_id: name, source_path: "source.py", output_dir: ".",
        requested_outputs: ["preview_stl", "brep", "step"]
      }));
      const worker = spawnSync(python, ["-I", join(repoRoot, "src-tauri", "sidecars", "cadquery", "worker.py"), "request.json"],
        { cwd: directory, encoding: "utf8", timeout: 120_000 });
      assert.equal(worker.status, 0, worker.stderr || String(worker.error));
      const response = JSON.parse(readFileSync(join(directory, "response.json"), "utf8"));
      assert.equal(response.status, "success");
      const stlPath = join(directory, response.outputs.preview_stl);
      const bytes = readFileSync(stlPath);
      const mesh = parseStlToMesh(bytes);
      assert.ok(mesh.indices.length > 0);
      const geometry = createStlPreviewGeometry(mesh);
      const dimensions = new Vector3();
      try {
        assert.equal(geometry.getAttribute("position").count, mesh.indices.length);
        assert.ok(Array.from(geometry.getAttribute("normal").array).every(Number.isFinite));
        assert.ok(geometry.boundingBox && !geometry.boundingBox.isEmpty());
        geometry.boundingBox.getSize(dimensions);
        assert.ok((geometry.boundingSphere?.radius ?? 0) > 0);
      } finally {
        geometry.dispose();
      }
      const topology = spawnSync(structural, ["--input-stl", stlPath], { encoding: "utf8", timeout: 120_000 });
      assert.equal(topology.status, 0, topology.stderr);
      assert.deepEqual(JSON.parse(topology.stdout), { hasVolume: true, orientable: true, watertight: true });
      const sha256 = createHash("sha256").update(bytes).digest("hex");
      const plan = JSON.parse(readFileSync(join(fixtureRoot, "cube_plan.v1.json"), "utf8"));
      plan.mainComponent = { name, purpose: "curved closed solid", requiredFeatures: [] };
      plan.sourceLanguage = "cadquery";
      plan.expectedAspectRatio = { x: dimensions.x, y: dimensions.y, z: dimensions.z, tolerance: 0.01 };
      plan.runtimeConstraints = { runtime: "cadquery-local", requiredFeatures: [], forbiddenFeatures: [],
        mainComponentAnnotation: `# @main_component ${name}` };
      const planPath = join(directory, "plan.json");
      writeFileSync(planPath, JSON.stringify(plan));
      const input = JSON.parse(readFileSync(join(fixtureRoot, "cube_input.v1.json"), "utf8"));
      input.planPath = planPath;
      input.stlPath = stlPath;
      input.sourceText = readFileSync(join(directory, "source.py"), "utf8");
      input.artifactManifest.bytes = bytes.length;
      input.artifactManifest.sha256 = sha256;
      input.artifactManifest.metadata.mainComponent = name;
      const validation = spawnSync(structural, [], { encoding: "utf8", timeout: 120_000, input: JSON.stringify(input) });
      assert.equal(validation.status, 0, validation.stderr);
      const report = JSON.parse(validation.stdout);
      assert.equal(report.passed, true, JSON.stringify(report));
      assert.ok(report.checks.every((check: { passed: boolean }) => check.passed));
      assert.equal(createHash("sha256").update(readFileSync(stlPath)).digest("hex"), sha256);
    } finally {
      rmSync(directory, { recursive: true, force: true });
    }
  }
});
