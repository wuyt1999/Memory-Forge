"use strict";
// Synthetic directory tree served exclusively over the test child's stdio pipes.
const assert = require("node:assert/strict");
const CHUNK = 32_768;
const record = (payload) => `${JSON.stringify({ payload })}\n`;
const header = (cwd) =>
  record({ id: "same-thread", cwd, type: "session_meta" });
const user = (message) => record({ type: "user_message", message });
const normal = (cwd, label) => header(cwd) + user(label);

function tree(mode) {
  const rows = [];
  function add(path, text, modified, size) {
    const data = Buffer.from(text);
    rows.push({ path, data, modified, size: size ?? data.length });
  }
  switch (mode) {
    case "rollout-eager":
    case "rollout-catalog":
      for (let n = 0; n < 1000; n++) {
        const id = "019f5a65-18c9-7bfc-aefa-" + String(n).padStart(12, "0");
        const suffix = n % 2 ? ".jsonl.zst" : ".jsonl";
        const path = Math.floor(n / 50) + "/rollout-2026-07-28T10-22-55-" + id + suffix;
        const data = normal("/workspace", "message").replace("same-thread", id);
        add(path, n % 2 ? require("node:zlib").zstdCompressSync(data) : data, 2000 - n);
      }
      break;
    case "rollout-projection":
      add("2026/12/16/会话.jsonl", process.env.MF_SYNTHETIC_RECORD);
      break;
    case "rollout-partial-tree":
      add("private/a.jsonl", normal("/private", "denied"), 100);
      add("gone/b.jsonl", normal("/gone", "gone"), 101);
      add("ok/c.jsonl", normal("/ok", "visible"), 102);
      break;
    case "rollout-active":
    case "rollout-busy":
      add("recent/one.jsonl", normal("/work", "one"), 99);
      add("recent/two.jsonl", normal("/work", "two"), 98);
      break;
    case "rollout-pages":
    case "rollout-revoke":
    case "rollout-denied":
    case "rollout-lazy":
      add("2026/12/z.jsonl", normal("/乙/团队/演示", "third"), 50);
      add("2026/12/a.jsonl", normal("/甲/团队/演示", "second"), 50);
      add(
        "2025/01/老会话.jsonl",
        normal("/甲/团队/演示", "first") + user("x".repeat(90_000)),
        99
      );
      add("2026/12/a.jsonl.zst", "skipped", 100);
      add("auth.json", "skipped", 101);
      break;
    case "rollout-projects":
      add("p.jsonl", header("/work") + user("x".repeat(100000)), 101);
      add("c.jsonl.zst", require("node:zlib").zstdCompressSync(normal("/packed","hidden")), 100);
      add("missing.jsonl", user("ignore"), 99);
      break;
    case "rollout-stream":
      add("packed.jsonl.zst", require("node:zlib").zstdCompressSync(normal("/packed","compressed")), 103);
      add("bad.jsonl.zst","invalid",102);
      const turn = JSON.stringify({
        type: "turn_context",
        payload: { id: "turn-not-thread", padding: "y".repeat(600000) },
      });
      add("plain.jsonl", normal("/large", "first") + turn + "\n" + user("last"), 101);
      break;
    case "rollout-invalid":
      add("incomplete.jsonl", `${normal("/project", "partial")}{"payload":`);
      break;
    case "rollout-huge":
      add(
        "huge.jsonl",
        header("/wide") + user("h".repeat(300_000)),
        42,
        50_000_000
      );
      break;
    default: {
      const prefix = `${header("/workspace")}{"payload":{"type":"user_message","message":"`;
      // A four-byte character starts at the last byte of a 32 KiB packet.
      const data = `${prefix + "x".repeat(CHUNK - Buffer.byteLength(prefix) - 1)}🌱"}}\r\n${user("尾".repeat(32_000))}`;
      add("长记录.jsonl", data);
    }
  }
  return rows;
}

module.exports = function create({
  mode,
  root,
  send,
  field,
  u32,
  u64,
  dir,
  file,
  handle,
}) {
  const files = tree(mode);
  const dirs = new Set([root]);
  for (const entry of files) {
    entry.path = `${root}/${entry.path}`;
    let parent = entry.path.slice(0, entry.path.lastIndexOf("/"));
    while (parent !== root) {
      dirs.add(parent);
      parent = parent.slice(0, parent.lastIndexOf("/"));
    }
  }
  if (mode === "rollout-catalog" || mode === "rollout-eager") {
    const data = Buffer.from('{"id":"019f5a65-18c9-7bfc-aefa-000000000000","thread_name":"Indexed"}');
    files.push({ path: root.slice(0,-9)+"/session_index.jsonl", data, size: data.length, modified: 109 });
  }
  if(mode==="rollout-titles"){
    const data=Buffer.from('{"id":"same-thread","thread_name":"索引标题"}');
    files.push({path:root.slice(0,-9)+"/session_index.jsonl",data,size:data.length,modified:109});
  }
  const attrs = (entry, changed = false) =>
    Buffer.concat([
      u32(13),
      u64(entry?.size ?? 0),
      u32(entry ? file : dir),
      u32(0),
      u32((entry?.modified ?? 0) + Number(changed)),
    ]);
  const name = (text, entry) =>
    Buffer.concat([field(text), field(""), attrs(entry)]);
  let active;
  let opens = 0;
  let protectedOpens = 0;
  let closed = false;

  function directoryError(path) {
    if (mode === "rollout-root-denied" && path === root) {
      return 3;
    }
    if (mode === "rollout-partial-tree") {
      if (path.endsWith("/private")) {
        return 3;
      }
      if (path.endsWith("/gone")) {
        return 2;
      }
    }
    return 0;
  }
  function denied(path) {
    if (!path.endsWith("/a.jsonl")) {
      return false;
    }
    if (mode === "rollout-revoke") {
      protectedOpens++;
      return protectedOpens === 2 || protectedOpens === 3;
    }
    return mode === "rollout-denied";
  }
  function open({ path, type, packet, end, id, status }) {
    assert(!active, "handles must be closed before reuse");
    const entry = files.find((f) => f.path === path);
    if (type === 3) {
      assert(entry && /\.jsonl(?:\.zst)?$/.test(entry.path));
      assert.equal(packet.readUInt32BE(end), 1);
      if (denied(path)) {
        return status(3);
      }
      opens++;
      if (mode === "rollout-lazy") {
        assert(opens <= 2, "unexpected extra open");
        assert(path.endsWith("/老会话.jsonl"));
      }
    } else {
      assert(dirs.has(path));
      const failure = directoryError(path);
      if (failure) {
        return status(failure);
      }
    }
    if (mode === "rollout-same-size" && opens === 2 && entry) {
      const index = entry.data.indexOf("same-thread");
      assert(index >= 0);
      entry.data[index] = 83;
    }
    active = { path, entry, offset: 0, listed: false };
    return send(102, id, field(handle));
  }
  function listing({ id, status }) {
    if (active.listed) {
      return status(1);
    }
    active.listed = true;
    const names = [];
    const child = (path, entry) => {
      const parent = path.slice(0, path.lastIndexOf("/"));
      if (parent === active.path) {
        names.push(name(path.slice(parent.length + 1), entry));
      }
    };
    for (const path of dirs) {
      child(path);
    }
    for (const entry of files) {
      child(entry.path, entry);
    }
    return send(104, id, u32(names.length), ...names);
  }
  function read({ id, packet, end, status }) {
    if (mode === "rollout-catalog") {
      assert(active.path.endsWith("/session_index.jsonl") ||
        active.path.endsWith("000000000000.jsonl"), "unselected file was read");
    }
    const offset = Number(packet.readBigUInt64BE(end));
    const length = packet.readUInt32BE(end + 8);
    if (mode === "rollout-projects" && active.path.endsWith("/p.jsonl")) {
      assert(offset + length <= 4096, "project header should finish in one small read");
    }
    if (mode !== "rollout-stream") assert.equal(offset, active.offset);
    assert(length > 0 && length <= CHUNK);
    if (mode === "rollout-lazy") {
      assert.equal(opens, 1, "verification must not read the body again");
      assert(offset + length <= CHUNK);
    }
    if (mode === "rollout-huge") {
      assert(offset + length <= 8 * CHUNK);
    }
    if (mode === "rollout-eof" && offset >= CHUNK) {
      return status(1);
    }
    const limit = mode === "rollout-short" ? 2003 : CHUNK;
    const part = active.entry.data.subarray(
      offset,
      offset + Math.min(length, limit)
    );
    active.offset += part.length;
    return send(103, id, field(part));
  }
  function byHandle(request) {
    const { id, type, arg, status } = request;
    assert(active);
    assert.deepEqual(arg, handle);
    switch (type) {
      case 12:
        return listing(request);
      case 8:
        return send(
          105,
          id,
          attrs(
            active.entry,
            mode === "rollout-change" && active.offset > CHUNK
          )
        );
      case 5:
        return read(request);
      case 4:
        if (active.entry) {
          closed = true;
        }
        active = undefined;
        return status(0);
      default:
        throw new Error("Unexpected SFTP request");
    }
  }
  return (request) => {
    const { id, path, type } = request;
    switch (type) {
      case 16:
        return send(104, id, u32(1), name(path === "." ? "/home/dev" : path));
      case 7: {
        const entry = files.find((f) => f.path === path);
        if (entry && (mode === "rollout-busy" ||
            (mode === "rollout-active" && entry.modified < 100))) {
          entry.data = Buffer.concat([entry.data, Buffer.from(user("appended"))]);
          entry.size = entry.data.length;
          entry.modified += 10;
        }
        return send(
          105,
          id,
          attrs(
            entry,
            mode === "rollout-stale" || (closed && mode === "rollout-replace")
          )
        );
      }
      case 11:
      case 3:
        return open(request);
      default:
        return byHandle(request);
    }
  };
};
