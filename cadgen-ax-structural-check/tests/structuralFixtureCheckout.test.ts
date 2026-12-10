// test-meta: level=unit; requires=filesystem; purpose=contract
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const repoRoot = fileURLToPath(new URL("../", import.meta.url));
const fixturePath = "fixtures/structural-anchor/cube.stl";
const manifest = JSON.parse(readFileSync(join(repoRoot, "fixtures/structural-anchor/cube_input.v1.json"), "utf8")).artifactManifest;

test("structural fixture bytes match the versioned input and expected report", () => {
  const bytes = readFileSync(join(repoRoot, fixturePath));
  const expected = JSON.parse(readFileSync(join(repoRoot, "fixtures/structural-anchor/cube_report.v1.json"), "utf8"));
  const check = expected.checks.find((entry: { name: string }) => entry.name === "artifact_manifest");
  assert.equal(bytes.length, manifest.bytes);
  assert.equal(createHash("sha256").update(bytes).digest("hex"), manifest.sha256);
  assert.equal(check.actualBytes, manifest.bytes);
  assert.equal(check.expectedBytes, manifest.bytes);
  assert.equal(check.actualSha256, manifest.sha256);
  assert.equal(check.expectedSha256, manifest.sha256);
});

// test-meta: level=integration; requires=filesystem,subprocess,git; purpose=contract,regression
test("Git Windows newline conversion preserves the hash-pinned structural fixture bytes", t => {
  const directory = mkdtempSync(join(tmpdir(), "CADGEN fixture checkout "));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const runGit = (args: string[]) => execFileSync("git", ["-C", directory, ...args], {
    encoding: "utf8",
    env: { ...process.env, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: process.platform === "win32" ? "NUL" : "/dev/null" }
  });
  runGit(["init", "--quiet"]);
  const copiedFixture = join(directory, fixturePath);
  mkdirSync(dirname(copiedFixture), { recursive: true });
  writeFileSync(copiedFixture, readFileSync(join(repoRoot, fixturePath)));
  const controlPath = join(directory, "ordinary.txt");
  writeFileSync(controlPath, "ordinary text\nsecond line\n");
  const inputs = [fixturePath, "ordinary.txt"];
  // Copy the real policy when present; its absence reproduces the original Git
  // conversion defect rather than replacing it with a test-only attributes rule.
  if (existsSync(join(repoRoot, ".gitattributes"))) {
    writeFileSync(join(directory, ".gitattributes"), readFileSync(join(repoRoot, ".gitattributes")));
    inputs.push(".gitattributes");
  }
  runGit(["-c", "core.autocrlf=false", "add", "--", ...inputs]);
  rmSync(copiedFixture);
  rmSync(controlPath);
  runGit(["-c", "core.autocrlf=true", "-c", "core.eol=crlf", "checkout-index", "--all", "--force"]);
  assert.equal(readFileSync(controlPath, "utf8"), "ordinary text\r\nsecond line\r\n",
    "the regression must actually exercise Windows newline conversion");
  const bytes = readFileSync(copiedFixture);
  assert.equal(bytes.length, manifest.bytes, "checkout must preserve the fixture's pinned byte count");
  assert.equal(createHash("sha256").update(bytes).digest("hex"), manifest.sha256,
    "checkout must preserve the fixture's pinned digest");
});
