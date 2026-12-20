import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { labProfile } from "./lab-artifact.mjs";

const root = join(homedir(), labProfile("dev").fixtures);
const [command, ...args] = process.argv.slice(2);

// Keep the optional, private Windows toolchain local to this child process.
if (process.platform === "win32" && process.env.LOCALAPPDATA) {
  const tools = join(process.env.LOCALAPPDATA, "MemoryForge-Lab", "tools");
  const cargo = join(tools, "cargo");
  if (
    !(process.env.CARGO_HOME || process.env.RUSTUP_HOME) &&
    existsSync(join(cargo, "bin", "cargo.exe"))
  ) {
    process.env.CARGO_HOME = cargo;
    process.env.RUSTUP_HOME = join(tools, "rustup");
    process.env.PATH = `${join(cargo, "bin")};${process.env.PATH}`;
  }
}

function initialize(destination) {
  // Exclusive creation. Never seed an existing directory or follow a link.
  mkdirSync(destination, { mode: 0o700 });
  const sessions = join(destination, "sessions");
  mkdirSync(sessions, { mode: 0o700 });
  for (const [name, question, answer] of [
    ["garden", "如何给薄荷浇水？", "先检查表土是否干燥。"],
    ["library", "今天读什么？", "试试一本短篇小说集。"],
  ]) {
    const rows = [
      {
        type: "session_meta",
        payload: { id: `lab-${name}`, cwd: `/lab/${name}` },
      },
      {
        type: "event_msg",
        payload: { type: "user_message", message: question },
      },
      {
        type: "event_msg",
        payload: { type: "agent_message", message: answer },
      },
    ];
    writeFileSync(
      join(sessions, `${name}.jsonl`),
      `${rows.map((row) => JSON.stringify(row)).join("\n")}\n`,
      { flag: "wx", mode: 0o600 }
    );
  }
  console.log("Synthetic Codex sessions created in", destination);
}

if (command === "package:personal") {
  const { packagePersonal } = await import("./personal-package.mjs");
  await packagePersonal();
} else if (command === "init") {
  initialize(root);
} else if (command === "build:helper" || command === "package:helper") {
  const target = "x86_64-unknown-linux-musl";
  const result = spawnSync(
    "cargo",
    [
      "build",
      "--manifest-path",
      "src-tauri/crates/remote-helper/Cargo.toml",
      "--target-dir",
      "src-tauri/crates/remote-helper/target",
      "--release",
      "--locked",
      "--offline",
      "--target",
      target,
    ],
    {
      stdio: "inherit",
      env: {
        ...process.env,
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS:
          "-Clinker=rust-lld -Clink-self-contained=yes",
      },
    }
  );
  if (result.error) {
    throw result.error;
  }
  process.exitCode = result.status ?? 1;
  if (result.status === 0 && command === "package:helper") {
    const metadata = spawnSync(
      "cargo",
      [
        "metadata",
        "--no-deps",
        "--format-version=1",
        "--locked",
        "--offline",
        "--manifest-path",
        "src-tauri/crates/remote-helper/Cargo.toml",
      ],
      { encoding: "utf8" }
    );
    if (metadata.status !== 0) {
      throw new Error("Cannot read Helper package metadata");
    }
    const helper = JSON.parse(metadata.stdout).packages.find(
      (pkg) => pkg.name === "memory-forge-remote-helper"
    );
    const packed = spawnSync(
      "cargo",
      [
        "run",
        "--locked",
        "--offline",
        "--manifest-path",
        "src-tauri/crates/helper-package/Cargo.toml",
        "--",
        helper.version,
      ],
      { stdio: "inherit" }
    );
    if (packed.error) {
      throw packed.error;
    }
    process.exitCode = packed.status ?? 1;
  }
} else if (
  [
    "test",
    "test:ssh",
    "test:cache",
    "test:protocol",
    "test:helper",
    "test:helper-client",
    "test:helper-package",
  ].includes(command)
) {
  const ssh = command === "test:ssh" || command === "test:helper-client";
  const manifest = {
    test: "src-tauri/Cargo.toml",
    "test:helper-package": "src-tauri/crates/helper-package/Cargo.toml",
    "test:helper-client": "src-tauri/crates/helper-client/Cargo.toml",
    "test:helper": "src-tauri/crates/remote-helper/Cargo.toml",
    "test:protocol": "src-tauri/crates/remote-protocol/Cargo.toml",
    "test:cache": "src-tauri/crates/remote-cache/Cargo.toml",
    "test:ssh": "src-tauri/crates/ssh-transport/Cargo.toml",
  }[command];
  const flags = command === "test" ? ["--locked"] : ["--locked", "--offline"];
  const env = ssh
    ? { ...process.env, MF_TEST_NODE: process.execPath }
    : process.env;
  const result = spawnSync(
    "cargo",
    ["test", ...flags, "--manifest-path", manifest, ...args],
    { stdio: "inherit", env }
  );
  if (result.error) {
    throw result.error;
  }
  process.exitCode = result.status ?? 1;
} else if (command === "test:ssh-direct-live") {
  const { buildLab } = await import("./lab-build.mjs");
  await buildLab("ssh", true, true);
} else if (command === "test:candidate" || command === "test:personal") {
  const { checkCandidate } = await import("./lab-build.mjs");
  await checkCandidate(initialize, command === "test:personal");
} else if (command === "test:ssh-lab") {
  const { buildLab } = await import("./lab-build.mjs");
  await buildLab("ssh", true);
} else if (command === "build" || command === "build:ssh") {
  const { buildLab } = await import("./lab-build.mjs");
  const fixtures = join(homedir(), labProfile("ssh").fixtures);
  if (!existsSync(fixtures)) {
    initialize(fixtures);
  }
  await buildLab("ssh");
} else if (command === "dev") {
  if (!existsSync(root)) {
    throw new Error("Run npm run lab:init first");
  }
  const { default: cli } = await import("@tauri-apps/cli");
  await cli.run(
    ["dev", "--config", "src-tauri/tauri.lab.conf.json", ...args],
    "npm run lab"
  );
} else {
  throw new Error(
    "Expected init, package:personal, test:personal, test:candidate, test, test:ssh, test:cache, test:protocol, test:helper, test:helper-client, test:helper-package, test:ssh-lab, test:ssh-direct-live, build, build:ssh, build:helper, package:helper or dev"
  );
}
