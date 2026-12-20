"use strict";
// SFTP v3 fixtures over stdio only. No SSH, sockets or filesystem access.
const assert = require("node:assert/strict");
const mode = process.argv[2];
const root =
  mode === "custom" ? "/data/测试 空间/sessions" : "/home/dev/.codex/sessions";
const payload =
  mode === "block"
    ? Buffer.alloc(32_768, 0xff)
    : Buffer.from("1\n中文🌱\r\n\0\x1a尾");
const handle = Buffer.from([0, 255, 13, 10, 26]);
const u32 = (n) => {
  const buf = Buffer.alloc(4);
  buf.writeUInt32BE(n);
  return buf;
};
const u64 = (n) => {
  const buf = Buffer.alloc(8);
  buf.writeBigUInt64BE(BigInt(n));
  return buf;
};
function field(value) {
  const buf = Buffer.from(value);
  return Buffer.concat([u32(buf.length), buf]);
}
const dir = 0o04_0755;
const file = 0o10_0600;
const link = 0o12_0777;
const attrs = (type, mtime = 42) =>
  Buffer.concat([u32(13), u64(payload.length), u32(type), u32(0), u32(mtime)]);
const name = (text, type) =>
  Buffer.concat([field(text), field(""), attrs(type)]);
function send(type, id, ...fields) {
  const packet = Buffer.concat([Buffer.from([type]), u32(id), ...fields]);
  process.stdout.write(u32(packet.length));
  process.stdout.write(packet);
}

const failures = new Map([
  ["auth", "PRIVATE_FIXTURE_TEXT: Permission denied (publickey)."],
  [
    "unknown",
    "No ED25519 host key is known for PRIVATE_FIXTURE_TEXT\nHost key verification failed.",
  ],
  [
    "changed-key",
    "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.",
  ],
  ["verification", "Host key verification failed."],
  ["subsystem", "subsystem request failed on channel 0"],
  [
    "refused",
    "connect to host PRIVATE_FIXTURE_TEXT port 22: Connection refused",
  ],
  ["dns", "Could not resolve hostname PRIVATE_FIXTURE_TEXT"],
  ["timed-out", "Connection timed out"],
  ["unclassified", "PRIVATE_FIXTURE_TEXT"],
]);
const rollouts = mode.startsWith("rollout-")
  ? require("./rollouts.cjs")({
      mode,
      root,
      send,
      field,
      u32,
      u64,
      dir,
      file,
      handle,
    })
  : null;
let opened = false;
let listed = false;
let stats = 0;
function reply(packet) {
  const type = packet[0];
  const id = packet.readUInt32BE(1);
  const status = (code) =>
    send(101, id, u32(code), field("PRIVATE_FIXTURE_TEXT"), field(""));
  if (type === 1) {
    return init(id);
  }
  return dispatch(packet, type, id, status);
}
function init(id) {
  assert.equal(id, 3);
  const message = failures.get(mode);
  if (message) {
    // Exercise draining, length limits, split writes and the last line without LF.
    process.stderr.write(`${"x".repeat(131_072)}\n`);
    process.stderr.write(message.slice(0, 5));
    return process.stderr.write(message.slice(5), () => process.exit(255));
  }
  if (mode === "stall-init") {
    return;
  }
  if (mode === "oversize") {
    return process.stdout.write(u32(99_999_999));
  }
  return send(2, mode === "version" ? 6 : 3);
}
function realPath(id, path) {
  if (mode === "idle-exit" && path === root) {
    setTimeout(() => process.exit(1), 300);
  }
  const actual = path === "." ? "/home/dev" : path;
  return send(
    104,
    id,
    u32(1),
    name(mode === "escape" && path === root ? "/other" : actual, dir)
  );
}
function dispatch(packet, type, id, status) {
  const end = 9 + packet.readUInt32BE(5);
  const arg = packet.subarray(9, end);
  const path = arg.toString();
  if (rollouts) {
    return rollouts({ packet, type, id, status, end, arg, path });
  }
  if (mode === "stall-root") {
    return;
  }
  if (mode === "missing-root") {
    return status(2);
  }
  switch (type) {
    case 16: // REALPATH
      return realPath(id, path);
    case 7: // LSTAT
      if (path.endsWith("/link")) {
        return send(105, id, attrs(link));
      }
      if (path.endsWith("/missing.jsonl")) {
        return status(2);
      }
      if (path.endsWith("/alias.jsonl")) {
        return send(105, id, attrs(link));
      }
      return send(105, id, attrs(path.endsWith(".jsonl") ? file : dir));
    case 11: // OPENDIR
    case 3: // OPEN
      assert.equal(opened, false, "an earlier handle leaked");
      if (type === 3) {
        assert.equal(path, `${root}/2026/会话.jsonl`);
        assert.equal(
          packet.readUInt32BE(end),
          1,
          "only SSH_FXF_READ is allowed"
        );
        assert.equal(packet.readUInt32BE(end + 4), 0);
      } else {
        assert.equal(path, root);
      }
      opened = true;
      listed = false;
      stats = 0;
      return send(102, id, field(handle));
    default:
      assert(opened);
      assert.deepEqual(arg, handle);
  }
  return onHandle(type, id, status, packet, end);
}
function onHandle(type, id, status, packet, end) {
  switch (type) {
    case 12: // READDIR
      if (mode === "too-many") {
        const largePage = Array.from({ length: 512 }, () =>
          name("a.jsonl", file)
        );
        return send(104, id, u32(largePage.length), ...largePage);
      }
      if (listed) {
        return status(1);
      }
      listed = true;
      return send(
        104,
        id,
        u32(7),
        name(".", dir),
        name("..", dir),
        name("2026", dir),
        name("会话.jsonl", file),
        name("alias.jsonl", link),
        name("auth.json", file),
        name("../bad.jsonl", file)
      );
    case 8: // FSTAT
      stats++;
      return send(
        105,
        id,
        attrs(file, mode === "changed" && stats === 2 ? 43 : 42)
      );
    case 5:
      return read(id, status, packet, end);
    case 4: // CLOSE
      opened = false;
      return status(mode === "close-failed" ? 4 : 0);
    default:
      throw new Error(`unexpected request type ${type}`);
  }
}
function read(id, status, packet, end) {
  if (mode === "stall") {
    return;
  }
  if (mode === "disconnect") {
    return process.exit(0);
  }
  if (mode === "denied") {
    return status(3);
  }
  if (mode === "early-eof") {
    return status(1);
  }
  const offset = Number(packet.readBigUInt64BE(end));
  const length = packet.readUInt32BE(end + 8);
  assert(length > 0 && length <= 32_768);
  if (mode === "slow-read") {
    return setTimeout(
      () => send(103, id, field(payload.subarray(offset, offset + length))),
      400
    );
  }
  if (mode === "block") {
    return send(103, id, field(payload));
  }
  if (mode === "overrun") {
    return send(103, id, field(Buffer.alloc(length + 1)));
  }
  if (mode === "empty") {
    return send(103, id, field(""));
  }
  // Short reads deliberately split UTF-8 and CRLF sequences.
  return send(
    103,
    id,
    field(payload.subarray(offset, offset + Math.min(length, 3)))
  );
}

let pending = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  pending = Buffer.concat([pending, chunk]);
  while (pending.length >= 4) {
    const end = pending.readUInt32BE(0) + 4;
    if (end > pending.length) {
      return;
    }
    reply(pending.subarray(4, end));
    pending = pending.subarray(end);
  }
});
