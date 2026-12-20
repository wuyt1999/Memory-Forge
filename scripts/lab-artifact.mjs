import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  constants,
  copyFileSync,
  mkdirSync,
  renameSync,
  rmSync,
} from "node:fs";
import { join } from "node:path";

const profiles = {
  dev: {
    productName: "Memory Forge Debug",
    identifier: "dev.memoryforge.lab",
    feature: "lab-standalone",
    verifyArg: "--verify-lab",
    fixtures: ".memory-forge-lab-v1",
  },
  ssh: {
    productName: "Memory Forge Dev",
    identifier: "dev.memoryforge.sshlab",
    feature: "ssh-lab",
    verifyArg: "--verify-ssh-lab",
    fixtures: ".memory-forge-ssh-lab-v1",
  },
};

export function labProfile(name) {
  if (name !== "dev" && name !== "ssh") {
    throw new Error("Unknown lab profile");
  }
  return profiles[name];
}

// The dev profile is reserved for offline hot reload. Never publish it.
function standaloneProfile(name) {
  if (name !== "ssh") {
    throw new Error(
      "Only the unified SSH-enabled standalone build can be published"
    );
  }
  return labProfile(name);
}

export function standaloneConfig(lab, dist, name = "ssh") {
  const { productName, identifier } = standaloneProfile(name);
  if (
    lab.identifier !== "dev.memoryforge.lab" ||
    lab.productName !== "Memory Forge Debug" ||
    lab.bundle?.active !== false ||
    lab.app?.security?.capabilities?.length !== 1 ||
    lab.app.security.capabilities[0].identifier !== "lab-window"
  ) {
    throw new Error("Missing isolated Memory Forge Debug configuration");
  }
  // Tauri merges this patch with tauri.conf.json. Remove the dev server URL.
  // A bare Windows drive path parses as a URL in Tauri. The path-list form
  // embeds the temporary directory recursively, even on a different drive.
  return {
    ...lab,
    productName,
    identifier,
    build: { devUrl: null, frontendDist: [dist] },
  };
}

function verify(exe, verifyArg) {
  const result = spawnSync(exe, [verifyArg], {
    timeout: 30_000,
    windowsHide: true,
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 42) {
    throw new Error(
      `Lab self-check failed (${result.status}). Check synthetic fixtures, lab identity and embedded UI. ${result.stderr?.toString().trim() ?? ""}`
    );
  }
}

export function publish(source, bin, name, check = verify) {
  const { productName, verifyArg } = standaloneProfile(name);
  mkdirSync(bin, { recursive: true });
  const destination = join(bin, `${productName}.exe`);
  const pending = join(bin, `pending-${randomUUID()}.exe`);
  copyFileSync(source, pending, constants.COPYFILE_EXCL);
  try {
    check(pending, verifyArg);
    replaceExecutable(pending, destination);
    return destination;
  } finally {
    rmSync(pending, { force: true });
  }
}

// Windows can deny replacement of a running image but allow a same-volume
// rename. Keep that process alive and move only its file out of the way.
export function replaceExecutable(pending, destination, move = renameSync) {
  try {
    move(pending, destination);
    return;
  } catch (error) {
    if (!["EBUSY", "EPERM", "EACCES"].includes(error.code)) {
      throw error;
    }
  }

  const previous = `${destination}.previous`;
  move(destination, previous);
  try {
    move(pending, destination);
  } catch (error) {
    move(previous, destination);
    throw error;
  }
}
