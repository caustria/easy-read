import {
  chmodSync,
  copyFileSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
} from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { pathToFileURL, fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

export function releaseVersion(projectRoot) {
  const { version } = JSON.parse(readFileSync(join(projectRoot, "package.json"), "utf8"));
  const tauri = JSON.parse(readFileSync(join(projectRoot, "src-tauri", "tauri.conf.json"), "utf8"));
  if (
    typeof version !== "string" ||
    !/^\d+\.\d+\.\d+(?:[-+][a-z0-9.+-]+)?$/i.test(version) ||
    tauri.version !== version
  ) {
    throw new Error("package.json and tauri.conf.json must specify the same release version.");
  }
  return version;
}

const platforms = {
  win32: {
    directory: "windows",
    architectures: ["x64"],
    bundles: [
      ["msi", /\.msi$/i],
      ["nsis", /-setup\.exe$/i],
    ],
    portableExe: "easy-read.exe",
  },
  linux: {
    directory: "linux",
    architectures: ["x64"],
    bundles: [
      ["deb", /\.deb$/i],
      ["rpm", /\.rpm$/i],
      ["appimage", /\.AppImage$/i, "portable"],
    ],
  },
  darwin: {
    directory: "macos",
    architectures: ["x64", "arm64"],
    bundles: [["dmg", /\.dmg$/i]],
  },
};

function artifactFile(path) {
  const stat = lstatSync(path, { throwIfNoEntry: false });
  if (!stat?.isFile() || stat.size === 0) {
    throw new Error("Missing, empty, or non-regular release artifact: " + path);
  }
  return { path, mode: stat.mode };
}

export function releasePlatform(platform, arch) {
  const config = platforms[platform];
  if (!config?.architectures?.includes(arch)) {
    throw new Error("Unsupported release platform or architecture: " + platform + "/" + arch);
  }
  return config;
}

export function stageRelease({
  projectRoot = root,
  releaseDir = join(projectRoot, "src-tauri", "target", "release"),
  platform = process.platform,
  arch = process.arch,
} = {}) {
  const config = releasePlatform(platform, arch);
  const version = releaseVersion(projectRoot);
  const versionPart = version.replace(/[.*+?^$\{\}()|[\]\\]/g, "\\$&");
  const versionToken = new RegExp("(?:_|-)" + versionPart + "(?:_|-)", "i");
  const archPattern = arch === "arm64" ? "(?:arm64|aarch64)" : "(?:x64|x86_64|amd64)";
  const archToken = new RegExp("(?:[_.-])" + archPattern + "(?:[_.-])", "i");
  const artifacts = config.bundles.map(([directory, pattern, kind = "installers"]) => {
    const sourceDir = join(releaseDir, "bundle", directory);
    const sourceStat = lstatSync(sourceDir, { throwIfNoEntry: false });
    const names = sourceStat?.isDirectory() ? readdirSync(sourceDir) : [];
    const candidates = names.filter(
      (name) => pattern.test(name) && versionToken.test(name) && archToken.test(name),
    );
    if (candidates.length !== 1) {
      throw new Error("Expected exactly one " + directory + " artifact for " + version +
        " (" + arch + "); found " + candidates.length + ".");
    }
    return { ...artifactFile(join(sourceDir, candidates[0])), kind, name: candidates[0] };
  });
  if (config.portableExe) {
    artifacts.push({
      ...artifactFile(join(releaseDir, config.portableExe)),
      kind: "portable",
      name: "easy-read_" + version + "_x64.exe",
    });
  }

  const output = join(projectRoot, "release-artifacts", config.directory);
  mkdirSync(output, { recursive: true });
  const pending = mkdtempSync(join(output, ".pending-"));
  const destination = join(output, version + "-" + basename(pending).slice(".pending-".length));
  try {
    for (const { path, mode, kind, name } of artifacts) {
      const dest = join(pending, kind, name);
      mkdirSync(dirname(dest), { recursive: true });
      copyFileSync(path, dest);
      if (process.platform !== "win32") chmodSync(dest, mode & 0o777);
    }
    // Publish a complete set with one rename. Never replace a prior release or its user data.
    renameSync(pending, destination);
  } catch (error) {
    rmSync(pending, { recursive: true, force: true });
    throw error;
  }
  return { destination, count: artifacts.length };
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    const { destination, count } = stageRelease();
    console.log("Staged " + count + " release artifacts in " + destination);
  } catch (error) {
    console.error("Release staging failed: " + error.message);
    process.exitCode = 1;
  }
}
