import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { releasePlatform, releaseVersion, stageRelease } from "./stage-release.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..");
const cli = join(root, "node_modules", "@tauri-apps", "cli", "tauri.js");
const targetDir = join(root, "src-tauri", "target");

function run(args, env = process.env) {
  const result = spawnSync(process.execPath, args, { cwd: root, stdio: "inherit", env });

  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error("Subprocess failed " + (result.signal ?? "with exit code " + result.status));
  }
}

try {
  releasePlatform(process.platform, process.arch);
  releaseVersion(root);
  if (!existsSync(cli)) throw new Error("Run npm ci to install the local Tauri CLI first.");

  run([join(here, "clean-bundle.mjs")]);
  // Use Node directly rather than Windows' npm/npx .cmd wrappers or a shell.
  run([cli, "build"], {
    ...process.env,
    CARGO_TARGET_DIR: targetDir,
    NO_STRIP: "1",
  });
  const { destination, count } = stageRelease({ projectRoot: root });
  console.log("Staged " + count + " release artifacts in " + destination);
} catch (error) {
  console.error("Release failed: " + error.message);
  process.exitCode = 1;
}
