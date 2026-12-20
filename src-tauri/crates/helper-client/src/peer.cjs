"use strict";
// Synthetic stdin/stdout peer only. No filesystem or network access.
const { createHash } = require("node:crypto");
const mode = process.argv[2];
const key = "a".repeat(64);
const body = Buffer.from('{"payload":{"message":"薄荷🌱"}}\n');
const row = {
  status: "available",
  key,
  revision: "r1",
  relativePath: "2026/a.jsonl",
  size: body.length,
  modifiedNs: 10,
  summary: {
    sessionId: "fixture",
    cwd: "/合成",
    preview: "薄荷🌱",
    prefixLength: body.length,
    prefixSha256: createHash("sha256").update(body).digest("hex"),
  },
};
function frame(id, event) {
  const bytes = Buffer.from(JSON.stringify({ id, event }));
  const header = Buffer.alloc(4);
  header.writeUInt32BE(bytes.length);
  return Buffer.concat([header, bytes]);
}
function send(id, event) {
  process.stdout.write(frame(id, event));
}
let held;
let detailSeen = false;
function respond({ id, action }) {
  switch (action.op) {
    case "hello":
      if (mode === "silent") {
        return;
      }
      send(id, {
        type: "hello",
        protocol: mode === "incompatible" ? 2 : 1,
        helperVersion: "0.1.0",
        capabilities: {
          inventory: true,
          batchSummary: true,
          readDetail: mode !== "limited",
        },
      });
      return;
    case "listSessions":
      send(id, {
        type: "page",
        snapshotId: "same",
        total: 1,
        skippedDirectories: 0,
        items: [row],
      });
      return;
    case "batchSummary":
      if (mode === "order" && !detailSeen) {
        send(id, { type: "error", code: "INTERNAL" });
        return;
      }
      send(id, { type: "summaries", snapshotId: "same", items: [row] });
      return;
    case "cancel":
      if (mode === "ignore") {
        return;
      }
      if (held) {
        process.stdout.write(held);
      }
      send(id, { type: "error", code: "CANCELLED" });
      return;
    case "readSession":
      return detail(id);
    default:
      process.exit(4);
  }
}
let buffer = Buffer.alloc(0);
process.stdin.on("data", (chunk) => {
  buffer = Buffer.concat([buffer, chunk]);
  while (buffer.length >= 4) {
    const size = buffer.readUInt32BE();
    if (buffer.length < size + 4) {
      return;
    }
    respond(JSON.parse(buffer.subarray(4, size + 4).toString()));
    buffer = buffer.subarray(4 + size);
  }
});
if (mode === "ignore") {
  setInterval(() => {
    /* Deliberately outlive stdin EOF. */
  }, 1000);
}

function detail(id) {
  detailSeen = true;
  if (mode === "oversize") {
    process.stdout.write(Buffer.from([255, 255, 255, 255]));
    return;
  }
  if (mode === "crash") {
    process.exit(9);
  }
  if (mode === "wrongId") {
    send(id + 1, { type: "error", code: "INTERNAL" });
    return;
  }
  const split = body.indexOf("🌱") + 1;
  const content = Buffer.from(body);
  if (mode === "changed") {
    content[2] = 120;
  }
  const first = frame(id, {
    type: "chunk",
    offset: 0,
    data: content.subarray(0, split).toString("base64"),
  });
  send(id, { type: "progress", done: 1, total: 2 });
  if (mode === "stall" || mode === "ignore") {
    return;
  }
  if (mode === "cancel") {
    process.stdout.write(first.subarray(0, 2));
    held = first.subarray(2);
    return;
  }
  if (mode === "truncated") {
    process.stdout.write(first, () => process.exit(0));
    return;
  }
  process.stdout.write(first);
  if (mode === "denied") {
    send(id, { type: "error", code: "PERMISSION_DENIED" });
    return;
  }
  send(id, {
    type: "chunk",
    offset: split,
    data: content.subarray(split).toString("base64"),
  });
  send(id, {
    type: "complete",
    size: body.length,
    revision: mode === "revision" ? "wrong" : "r1",
  });
  return;
}
