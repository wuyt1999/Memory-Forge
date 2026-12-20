"use strict";
// Framed synthetic Helper. No files, sockets, or SSH.
const { createHash } = require("node:crypto");
const mode = process.argv[2];
const hash = (v) => createHash("sha256").update(v).digest("hex");
const body = Buffer.from(
  mode === "desktop"
    ? '{"type":"event_msg","payload":{"type":"user_message","message":"synthetic"}}\n'
    : "fixture"
);
let generation = 0;
let batches = 0;
let detail = false;
let rows = [];

function reply(id, event) {
  const data = Buffer.from(JSON.stringify({ id, event }));
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length);
  process.stdout.write(Buffer.concat([len, data]));
}

function refreshRows(a) {
  if (mode === "revoked" && a.snapshotId && a.offset === 0) {
    rows[0] = {
      status: "unavailable",
      key: hash("0"),
      code: "PERMISSION_DENIED",
    };
  }
  if (a.offset === 0 && !a.snapshotId) {
    generation++;
    const n = mode === "delta" && generation > 1 ? 100 : 101;
    rows = Array.from({ length: n }, (_, i) => ({
      status: "available",
      key: hash(String(i)),
      relativePath: `${i}.jsonl`,
      revision: mode === "delta" && generation > 1 && i === 1 ? "r2" : "r1",
      size: body.length,
      modifiedNs: 123_456_789,
    }));
    if (mode === "rollout-pages") {
      rows[0].relativePath = "2025/01/老会话.jsonl";
    }
    if (mode === "partial" && generation > 1) {
      rows[0] = {
        status: "unavailable",
        key: hash("0"),
        code: "PERMISSION_DENIED",
      };
    }
  }
}
function threadId(path) {
  if (mode === "rollout-pages") {
    return "same-thread";
  }
  return mode === "desktop" ? path.slice(0, -6) : path;
}
function respond({ id, action: a }) {
  const send = (event) => reply(id, event);
  const fail = () => send({ type: "error", code: "INTERNAL" });
  switch (a.op) {
    case "hello":
      return send({
        type: "hello",
        protocol: 1,
        helperVersion: mode === "bad-version" ? "9.0.0" : "0.1.0",
        capabilities: { inventory: true, batchSummary: true, readDetail: true },
      });
    case "listSessions": {
      refreshRows(a);
      if (mode === "broken" && generation === 2 && a.offset) {
        return fail();
      }
      return send({
        type: "page",
        snapshotId: String(generation),
        total: rows.length,
        skippedDirectories: 0,
        items: rows.slice(a.offset, a.offset + a.limit),
      });
    }
    case "batchSummary": {
      batches++;
      if (
        a.keys.length > 16 ||
        (mode === "priority" && batches > 1 && !detail)
      ) {
        return fail();
      }
      if (mode === "cancel" && batches === 2) {
        return;
      }
      const items = a.keys.map((key, i) => {
        const row = rows.find((r) => r.key === key);
        if (mode === "skip" && key === hash("0")) {
          return { status: "unavailable", key, code: "INVALID_RECORDING" };
        }
        return {
          ...row,
          revision: mode === "wrong" && i === 1 ? "wrong" : row.revision,
          summary: {
            sessionId: threadId(row.relativePath),
            cwd: "/fixture",
            preview: `private-${mode}`,
            agent:
              mode === "visible" && key === hash("1") ? { depth: 1 } : null,
            prefixLength: body.length,
            prefixSha256: hash(body),
          },
        };
      });
      return send({ type: "summaries", snapshotId: a.snapshotId, items });
    }
    case "cancel":
      return send({ type: "error", code: "CANCELLED" });
    case "readSession":
      detail = true;
      send({
        type: "chunk",
        offset: 0,
        data: (mode === "corrupt" ? Buffer.from("changed") : body).toString(
          "base64"
        ),
      });
      return send({
        type: "complete",
        size: body.length,
        revision: a.expectedRevision,
      });
    default:
      return fail();
  }
}

let buf = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buf = Buffer.concat([buf, chunk]);
  while (buf.length >= 4) {
    const size = buf.readUInt32BE();
    if (buf.length < size + 4) {
      return;
    }
    respond(JSON.parse(buf.subarray(4, size + 4).toString()));
    buf = buf.subarray(4 + size);
  }
});
