import assert from "node:assert/strict";
import {
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  labProfile,
  publish,
  replaceExecutable,
  standaloneConfig,
} from "./lab-artifact.mjs";

const invalidProfile = /isolated/;
const invalidBuild = /bad lab/;
const swapFailure = /swap failed/;

const lab = JSON.parse(
  readFileSync(
    new URL("../src-tauri/tauri.lab.conf.json", import.meta.url),
    "utf8"
  )
);

test("standalone embeds the frontend with the unified lab identity", () => {
  const ui = String.raw`C:\Temp\Lab UI`;
  const config = standaloneConfig(lab, ui);
  assert.equal(config.build.devUrl, null);
  assert.deepEqual(config.build.frontendDist, [ui]);
  assert.equal(config.identifier, "dev.memoryforge.sshlab");
  assert.deepEqual(
    config.app.security.capabilities,
    lab.app.security.capabilities
  );
  assert.equal(config.bundle.active, false);
});

test("SSH Lab inherits the lab permissions with separate paths and no dev server", () => {
  const dev = labProfile("dev");
  const ssh = labProfile("ssh");
  const config = standaloneConfig(lab, "temp-ui", "ssh");
  assert.equal(config.productName, "Memory Forge Dev");
  assert.equal(config.identifier, "dev.memoryforge.sshlab");
  assert.equal(config.build.devUrl, null);
  assert.equal(config.bundle.active, false);
  assert.deepEqual(
    config.app.security.capabilities,
    lab.app.security.capabilities
  );
  assert.notEqual(ssh.fixtures, dev.fixtures);
  assert.notEqual(ssh.feature, dev.feature);
  assert.notEqual(ssh.verifyArg, dev.verifyArg);
  assert.equal(lab.identifier, dev.identifier);
});

test("an unknown build target cannot fall back to Dev", () => {
  for (const target of [
    "dev",
    "ssh-lab",
    "production",
    "../dev",
    "constructor",
  ]) {
    assert.throws(() => standaloneConfig(lab, "temp-ui", target));
  }
});

test("offline debug cannot overwrite the unified executable", (t) => {
  const { dir, source, current } = fixture(t);
  assert.throws(() => publish(source, dir, "dev", () => undefined), {
    message: "Only the unified SSH-enabled standalone build can be published",
  });
  assert.equal(readFileSync(current, "utf8"), "last good");
});

test("stage publishes once and the old build alias uses the same command", () => {
  const { scripts } = JSON.parse(
    readFileSync(new URL("../package.json", import.meta.url), "utf8")
  );
  const steps = scripts["lab:stage"].split(" && ");
  assert.deepEqual(
    steps.filter((step) => step.endsWith("lab:build")),
    ["npm run lab:build"]
  );
  assert.equal(scripts["ssh-lab:build"], "npm run lab:build");
  assert.equal(labProfile("ssh").fixtures, ".memory-forge-ssh-lab-v1");
  assert.equal(labProfile("ssh").feature, "ssh-lab");
});

test("a production identity, bundling or missing lab capabilities block publishing", () => {
  for (const patch of [
    { identifier: "com.voidcraft.memoryforge" },
    { productName: "Memory Forge" },
    { bundle: { active: true } },
    { app: {} },
  ]) {
    assert.throws(
      () => standaloneConfig({ ...lab, ...patch }, "temp-ui"),
      invalidProfile
    );
  }
});

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "mf-exe-test-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const source = join(dir, "sample.bin");
  const current = join(dir, "Memory Forge Dev.exe");
  writeFileSync(source, "new");
  writeFileSync(current, "last good");
  return { dir, source, current };
}

test("the verified copy replaces the fixed target only after the check", (t) => {
  const { dir, source, current } = fixture(t);
  const result = publish(source, dir, "ssh", (candidate, arg) => {
    assert.equal(arg, "--verify-ssh-lab");
    assert.notEqual(candidate, current);
    assert.equal(readFileSync(candidate, "utf8"), "new");
    assert.equal(readFileSync(current, "utf8"), "last good");
  });
  assert.equal(result, current);
  assert.equal(readFileSync(current, "utf8"), "new");
});

test("a failed self-check leaves the working EXE untouched and no pending copy", (t) => {
  const { dir, source, current } = fixture(t);
  assert.throws(
    () =>
      publish(source, dir, "ssh", () => {
        throw new Error("bad lab");
      }),
    invalidBuild
  );
  assert.equal(readFileSync(current, "utf8"), "last good");
  assert.equal(readdirSync(dir).length, 2);
});

function lockedOnce(rejectUpdate) {
  let calls = 0;
  return (from, to) => {
    calls += 1;
    if (calls === 1) {
      throw Object.assign(new Error("in use"), { code: "EBUSY" });
    }
    if (calls === 3 && rejectUpdate) {
      throw new Error("swap failed");
    }
    renameSync(from, to);
  };
}

test("a running image can be set aside without closing the window", (t) => {
  const { source, current } = fixture(t);
  replaceExecutable(source, current, lockedOnce(false));
  assert.equal(readFileSync(current, "utf8"), "new");
  assert.equal(readFileSync(`${current}.previous`, "utf8"), "last good");
});

test("if the swap fails the previous path is restored", (t) => {
  const { source, current } = fixture(t);
  assert.throws(
    () => replaceExecutable(source, current, lockedOnce(true)),
    swapFailure
  );
  assert.equal(readFileSync(current, "utf8"), "last good");
});
