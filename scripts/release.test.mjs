import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import {
  copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync,
  rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { stageRelease } from "./stage-release.mjs";

const windows = [
  "bundle/msi/Easy Read_1.2.3_x64_en-US.msi",
  "bundle/nsis/Easy Read_1.2.3_x64-setup.exe",
  "easy-read.exe",
];
const linux = [
  "bundle/deb/Easy Read_1.2.3_amd64.deb",
  "bundle/rpm/Easy Read-1.2.3-1.x86_64.rpm",
  "bundle/appimage/Easy Read_1.2.3_amd64.AppImage",
];
const macArm = ["bundle/dmg/Easy Read_1.2.3_aarch64.dmg"];
const macX64 = ["bundle/dmg/Easy Read_1.2.3_x64.dmg"];

function write(path, content = "synthetic artifact") {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function fixture(t, paths = []) {
  const projectRoot = mkdtempSync(join(tmpdir(), "easy-read-release-test-"));
  t.after(() => rmSync(projectRoot, { recursive: true, force: true }));
  const releaseDir = join(projectRoot, "src-tauri", "target", "release");
  write(join(projectRoot, "package.json"), '{"version":"1.2.3"}');
  write(join(projectRoot, "src-tauri", "tauri.conf.json"), '{"version":"1.2.3"}');
  write(join(projectRoot, "releases", "windows", "portable", "old.exe"), "old release");
  for (const path of paths) write(join(releaseDir, path), path);
  return { projectRoot, releaseDir };
}

test("Windows stages all three files and never replaces a prior set", (t) => {
  const options = { ...fixture(t, windows), platform: "win32", arch: "x64" };
  const first = stageRelease(options);
  const second = stageRelease(options);
  assert.notEqual(first.destination, second.destination);
  for (const set of [first, second]) {
    assert.equal(set.count, 3);
    assert.equal(
      readFileSync(join(set.destination, "portable", "easy-read_1.2.3_x64.exe"), "utf8"),
      "easy-read.exe",
    );
    assert.equal(readdirSync(join(set.destination, "installers")).length, 2);
  }
  assert.equal(
    readFileSync(join(options.projectRoot, "releases", "windows", "portable", "old.exe"), "utf8"),
    "old release",
  );
});

test("Linux and each currently supported macOS architecture stage their intended artifacts", (t) => {
  const linuxResult = stageRelease({ ...fixture(t, linux), platform: "linux", arch: "x64" });
  assert.equal(linuxResult.count, 3);
  assert.match(readdirSync(join(linuxResult.destination, "portable"))[0], /\.AppImage$/);
  for (const [arch, files] of [["arm64", macArm], ["x64", macX64]]) {
    const result = stageRelease({ ...fixture(t, files), platform: "darwin", arch });
    assert.equal(result.count, 1);
    assert.match(readdirSync(join(result.destination, "installers"))[0], /\.dmg$/);
  }
});

test("partial, empty, stale, wrong-architecture and ambiguous artifacts fail without staging", (t) => {
  for (const [paths, error] of [
    [windows.slice(0, 2), /Missing, empty, or non-regular/],
    [[...windows.slice(0, 1), "bundle/nsis/Easy Read_0.1.0_x64-setup.exe", windows[2]], /found 0/],
    [[...windows.slice(0, 1), "bundle/nsis/Easy Read_1.2.3_arm64-setup.exe", windows[2]], /found 0/],
    [[...windows, "bundle/msi/Alt_1.2.3_x64_en-US.msi"], /found 2/],
    [windows.slice(), /Missing, empty, or non-regular/],
  ]) {
    const options = { ...fixture(t, paths), platform: "win32", arch: "x64" };
    if (paths.length === 3 && paths.every((path, i) => path === windows[i])) {
      write(join(options.releaseDir, windows[2]), "");
    }
    assert.throws(() => stageRelease(options), error);
    assert.equal(existsSync(join(options.projectRoot, "release-artifacts")), false);
    assert.equal(
      readFileSync(join(options.projectRoot, "releases", "windows", "portable", "old.exe"), "utf8"),
      "old release",
    );
  }
});

test("version mismatches and unsupported platforms fail before staging", (t) => {
  const options = fixture(t, windows);
  write(join(options.projectRoot, "src-tauri", "tauri.conf.json"), '{"version":"1.2.4"}');
  assert.throws(() => stageRelease({ ...options, platform: "win32", arch: "x64" }), /same release version/);
  assert.throws(() => stageRelease({ ...options, platform: "win32", arch: "arm64" }), /Unsupported release/);
  assert.equal(existsSync(join(options.projectRoot, "release-artifacts")), false);
});

const native = {
  win32: { x64: windows },
  linux: { x64: linux },
  darwin: { arm64: macArm, x64: macX64 },
}[process.platform]?.[process.arch];

test("release CLI runs the local JS entry point and only stages on success", { skip: !native }, (t) => {
  const { projectRoot } = fixture(t, []);
  const scripts = join(projectRoot, "scripts");
  mkdirSync(scripts);
  for (const name of ["release.mjs", "clean-bundle.mjs", "stage-release.mjs"]) {
    copyFileSync(fileURLToPath(new URL(name, import.meta.url)), join(scripts, name));
  }

  const release = () => spawnSync(process.execPath, [join(scripts, "release.mjs")], {
    cwd: projectRoot,
    encoding: "utf8",
  });
  let result = release();
  assert.equal(result.status, 1);
  assert.match(result.stderr, /npm ci/);
  const cli = join(projectRoot, "node_modules", "@tauri-apps", "cli", "tauri.js");
  write(cli, 'process.exit(9)');
  result = release();
  assert.equal(result.status, 1);
  assert.match(result.stderr, /exit code 9/);
  assert.equal(existsSync(join(projectRoot, "release-artifacts")), false);

  write(cli, [
    "const fs = require('node:fs');",
    "const path = require('node:path');",
    "if (process.argv[2] !== 'build' || process.env.NO_STRIP !== '1') process.exit(2);",
    "if (process.env.CARGO_TARGET_DIR !== path.join(process.cwd(), 'src-tauri', 'target')) process.exit(3);",
    "for (const name of " + JSON.stringify(native) + ") {",
    "  const dest = path.join(process.env.CARGO_TARGET_DIR, 'release', name);",
    "  fs.mkdirSync(path.dirname(dest), { recursive: true });",
    "  fs.writeFileSync(dest, name);",
    "}",
  ].join("\n"));
  result = release();
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /Staged [13] release artifacts/);
  assert.equal(existsSync(join(projectRoot, "release-artifacts")), true);
});
