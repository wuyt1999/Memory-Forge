import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, relative, resolve } from "node:path";
import { build } from "vite";
import { buildWorker, personalConfig } from "./lab-build.mjs";

export async function packagePersonal() {
  // Cargo passes these flags to both the embedded worker and the desktop.
  // Encoded arguments preserve spaces in Windows user and checkout paths.
  const roots = [homedir(), process.cwd(), process.env.CARGO_HOME, process.env.RUSTUP_HOME, tmpdir()];
  const flags = ["-C", "link-arg=/PDBALTPATH:%_PDB%"];
  for (const [i, path] of roots.entries()) {
    if (!path) continue;
    for (const prefix of new Set([resolve(path), resolve(path).replaceAll("\\", "/")])) {
      flags.push(`--remap-path-prefix=${prefix}=/build/root${i}`);
    }
  }
  process.env.CARGO_ENCODED_RUSTFLAGS = flags.join("\x1f");
  const target = resolve("src-tauri/target/personal-win64");
  // Tauri embeds frontendDist verbatim in the PE, outside rustc's remapping.
  mkdirSync(target, { recursive: true });
  const temp = mkdtempSync(join(target, "assets-"));
  try {
    const dist = join(temp, "ui");
    const config = personalConfig(relative(resolve("src-tauri"), dist));
    const worker = buildWorker("live", { distribution: true });
    execFileSync(process.execPath, ["node_modules/typescript/bin/tsc", "--noEmit"], { stdio: "inherit" });
    await build({ build: { outDir: dist, emptyOutDir: false } });
    execFileSync("cargo", [
      "build", "--locked", "--offline", "--release", "--manifest-path",
      "src-tauri/Cargo.toml", "--features", "personal", "--target-dir", target,
    ], {
      stdio: "inherit",
      env: { ...process.env, TAURI_CONFIG: JSON.stringify(config), MF_SSH_WORKER: worker },
    });
    execFileSync("python", ["-B", "scripts/personal_package.py",
      join(target, "release", "memory-forge.exe"), worker], { stdio: "inherit" });
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}
