import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { build } from "vite";
import { labProfile, publish, standaloneConfig } from "./lab-artifact.mjs";

function run(command, args, options = {}) {
  const result = spawnSync(command, args, { stdio: "inherit", ...options });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    throw new Error(`${command} failed (${result.status})`);
  }
}

if (process.platform !== "win32" || !process.env.LOCALAPPDATA) {
  throw new Error("The standalone lab requires Windows and LOCALAPPDATA");
}
// Keep russh-sftp on its independent Cargo.lock. The desktop ships one EXE
// with a private, content-checked stdio worker, never a PATH lookup.
const workers = {
  live: { target: "ssh-live-worker", feature: "live-only", identity: 46 },
  test: { target: "ssh-peer-test", feature: "offline-tests", identity: 45 },
  dev: { target: "ssh-worker", feature: "lab-b", identity: 44 },
};

export function buildWorker(mode, { distribution = false } = {}) {
  const live = mode === "live";
  const spec = workers[mode];
  // Keep the remapped distribution image intact when candidate checks run.
  if (distribution && !live) throw new Error("Only live workers can be packaged");
  const target = resolve("src-tauri/target", distribution ? "ssh-distribution" : spec.target);
  run(
    "cargo",
    [
      "build",
      "--locked",
      "--offline",
      "--manifest-path",
      "src-tauri/crates/ssh-transport/Cargo.toml",
      "--bin",
      "mf-ssh-lab",
      "--target-dir",
      target,
      "--features",
      spec.feature,
      ...(live ? ["--release"] : []),
    ],
    { env: { ...process.env, CARGO_PROFILE_DEV_DEBUG: "0" } }
  );
  const image = join(target, live ? "release" : "debug", "mf-ssh-lab.exe");
  const result = spawnSync(image, ["--identity"], {
    timeout: 10_000,
    windowsHide: true,
  });
  if (result.status !== spec.identity) {
    throw new Error("Unexpected SSH worker build");
  }
  return image;
}

export async function buildLab(name, test = false, directLive = false) {
  const { feature, productName } = labProfile(name);
  const target = resolve("src-tauri/target", feature);
  const bin = join(process.env.LOCALAPPDATA, "MemoryForge-Lab", "bin");
  const dist = mkdtempSync(join(tmpdir(), "memory-forge-lab-"));
  try {
    const config = standaloneConfig(
      JSON.parse(readFileSync("src-tauri/tauri.lab.conf.json", "utf8")),
      dist,
      name
    );
    if (test) {
      writeFileSync(
        join(dist, "index.html"),
        "<!doctype html><title>Offline test</title>"
      );
    } else {
      run(process.execPath, [
        resolve("node_modules/typescript/bin/tsc"),
        "--noEmit",
      ]);
      await build({ build: { outDir: dist, emptyOutDir: false } });
    }
    run(
      "cargo",
      [
        test ? "test" : "build",
        "--locked",
        "--offline",
        "--manifest-path",
        "src-tauri/Cargo.toml",
        "--features",
        feature,
        "--target-dir",
        target,
        ...(directLive ? ["ssh_lab::tests::managed_dynamic_live", "--", "--ignored", "--exact"] : []),
      ],
      {
        env: {
          ...process.env,
          MF_SSH_WORKER: buildWorker(test && !directLive ? "test" : "dev"),
          ...(directLive ? { MF_DIRECT_LIVE: "MemoryForge-Lab-A" } : {}),
          ...(test ? { MF_TEST_NODE: process.execPath } : {}),
          TAURI_CONFIG: JSON.stringify(config),
          CARGO_PROFILE_DEV_DEBUG: "0",
          CARGO_PROFILE_DEV_DEBUG_ASSERTIONS: "true",
        },
      }
    );
  } finally {
    rmSync(dist, { recursive: true, force: true });
  }

  if (test) {
    return;
  }
  const exe = publish(join(target, "debug", "memory-forge.exe"), bin, name);
  console.log(`${productName}:`, exe);
}

export function personalConfig(dist) {
  const config = standaloneConfig(
    JSON.parse(readFileSync("src-tauri/tauri.lab.conf.json", "utf8")), dist
  );
  Object.assign(config, JSON.parse(readFileSync("src-tauri/tauri.personal.conf.json", "utf8")));
  config.build.frontendDist = [dist];
  return config;
}

export async function checkCandidate(initialize, personal = false) {
  const root = mkdtempSync(join(tmpdir(), "mf-p91-"));
  try {
    initialize(join(root, "fixtures"));
    const index = join(root, "index.html");
    writeFileSync(index, "<!doctype html><title>Offline candidate</title>");
    const config = standaloneConfig(
      JSON.parse(readFileSync("src-tauri/tauri.lab.conf.json", "utf8")), index
    );
    config.productName = "Memory Forge Candidate";
    config.identifier = "dev.memoryforge.candidate";
    if (personal) {
      const dist = join(root, "ui");
      Object.assign(config, personalConfig(dist));
      await build({ build: { outDir: dist, emptyOutDir: false } });
    }
    const worker = buildWorker("live");
    for (const args of [["--stdio"], ["--stdio-offline"], ["--synthetic-sftp"],
      ["--stdio", "--profile-live", "extra"], ["--stdio", "--preview"],
      ["--stdio", "--profile-offline"], ["--stdio", "--direct-lab-a"]]) {
      if (spawnSync(worker, args, { timeout: 5000, windowsHide: true }).status !== 47) {
        throw new Error("Candidate worker accepted a laboratory entry");
      }
    }
    const live = spawnSync(worker, ["--stdio", "--profile-live"], {
      input: Buffer.alloc(0), timeout: 5000, windowsHide: true,
    });
    if (live.status !== 0) {
      throw new Error("Live worker did not accept its private stdio entry");
    }
    run("cargo", [
      "test", "--locked", "--offline", "--manifest-path", "src-tauri/Cargo.toml",
      "--features", personal ? "personal" : "ssh-live",
      "--target-dir", "src-tauri/target/ssh-lab", ...(personal ? ["--", "personal_", "local_release::tests"] : ["candidate_"]),
    ], { env: {
      ...process.env, MF_SSH_WORKER: worker, MF_CANDIDATE_ROOT: root,
      MF_TEST_NODE: process.execPath, TAURI_CONFIG: JSON.stringify(config),
      CARGO_PROFILE_DEV_DEBUG: "0", CARGO_PROFILE_DEV_DEBUG_ASSERTIONS: "true",
    } });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}
